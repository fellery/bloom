//! Decoding still images into a common RGBA8 buffer, across roughly fifteen
//! container and codec families.
//!
//! Every loader here decodes the whole image into memory. That is the
//! remaining memory ceiling on the input side: export streams in bands, but
//! loading does not, so peak use scales with the source's full pixel count.
//!
//! Pixels sit behind a `Mutex<Arc<Vec<u8>>>` so a snapshot can be handed out
//! cheaply while the buffer stays replaceable. release_pixels drops the
//! backing store for an image that is no longer displayed, though it only runs
//! when selecting a different image, so it never lowers the peak for the image
//! being viewed.
//!
//! JPEG XL is read through its stream, whose channels follow pixel_format:
//! one for gray, two with alpha, and CMYK's black before any alpha. Indexing
//! three color channels regardless panicked on every grayscale file and read
//! the black channel of a CMYK one as alpha.
//!
//! Camera orientation is applied at load: the image crate's decode() and
//! rawler's develop both return sensor-oriented pixels, so a portrait photo
//! showed on its side. JPEG XL and HEIF decoders already apply it themselves.
//!
//! A KTX2 level with no Vulkan format holds raw UASTC blocks. They are
//! transcoded to BC7 and decoded like a DDS, because basis-universal's own
//! RGBA32 path sizes its buffer in blocks and writes past it. BasisLZ
//! (ETC1S) needs codebooks that crate cannot be given, so it is refused by
//! name. SVG is rendered premultiplied and divided back out to straight
//! alpha like every other loader.
//!
//! FITS is read for its first image HDU, not its primary, because a
//! tile-compressed file (.fits.fz) keeps the image in an extension behind an
//! empty primary. Values are physical (BSCALE and BZERO applied) and BLANK
//! pixels come back as NaN, so they stay out of the min/max stretch and draw
//! black. Only a flat image gets a stand-in range: a valid BSCALE can make
//! the whole span smaller than any fixed floor. FITS stores its bottom row
//! first, and every astronomy viewer draws it at the bottom, so rows are
//! reversed into this buffer's top-down order.

use std::fs::File;
use std::io::{BufReader, Error};
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use basis_universal::transcoding::{
    DecodeFlags, LowLevelUastcTranscoder, SliceParametersUastc, TranscoderBlockFormat,
};
use bytemuck::cast_slice;
use dds::{ColorFormat, Decoder as DdsDecoder, ImageViewMut};
use dicom_object::open_file as dicom_open_file;
use dicom_pixeldata::PixelDecoder;
use fitsio_pure::image::{Blank, Region, image_dimensions};
use fitsio_pure::stream::FitsReader;
use icns::{IconFamily, PixelFormat as IcnsPixelFormat};
use image::{
    AnimationDecoder, ColorType, ImageDecoder, ImageError, ImageReader, codecs::hdr::HdrDecoder,
    codecs::openexr::OpenExrDecoder, codecs::png::PngDecoder,
};
use jpeg2k::Image as Jp2Image;
use jxl_oxide::JxlImage;
use ktx2::{Reader as Ktx2Reader, SupercompressionScheme};
use resvg;
use rgb::ComponentBytes;
use tiny_skia::Pixmap;
use usvg::Options as SvgOptions;
use xcf_rs::data::xcf::Xcf;
use zip::ZipArchive;
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::result::DecodingResult;
use zune_psd::PSDDecoder;

use super::animation::{Animation, Frame};
use super::exif_data::ExifData;

#[derive(Debug, Clone)]
pub enum MediaData {
    Image(Box<ImageData>),
    Animation(Animation),
    #[cfg(feature = "av")]
    Video(Box<super::video::VideoInfo>),
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageId(u64);

#[derive(Debug)]
pub struct ImageData {
    pixels: Mutex<Arc<Vec<u8>>>,
    pub width: u32,
    pub height: u32,
    pub id: ImageId,
    pub exif: ExifData,
    pub bit_depth: u8,
    pub color_space: Option<&'static str>,
}

impl Clone for ImageData {
    fn clone(&self) -> Self {
        Self {
            pixels: Mutex::new(self.pixels_snapshot()),
            width: self.width,
            height: self.height,
            id: self.id,
            exif: self.exif.clone(),
            bit_depth: self.bit_depth,
            color_space: self.color_space,
        }
    }
}

impl ImageData {
    pub fn size_bytes(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    pub fn new(pixels: Vec<u8>, width: u32, height: u32) -> Self {
        let id = ImageId(NEXT_ID.fetch_add(1, Ordering::Relaxed));
        Self {
            pixels: Mutex::new(Arc::new(pixels)),
            width,
            height,
            id,
            exif: ExifData::default(),
            bit_depth: 8,
            color_space: None,
        }
    }

    pub fn pixels_snapshot(&self) -> Arc<Vec<u8>> {
        Arc::clone(&self.pixels.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn pixels_available(&self) -> bool {
        self.pixels_snapshot().len() >= self.size_bytes()
    }

    pub fn release_pixels(&self) {
        *self.pixels.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(Vec::new());
    }

    pub fn load(path: &Path) -> Result<Self, ImageError> {
        let mut reader = ImageReader::open(path)?.with_guessed_format()?;
        reader.no_limits();
        let mut decoder = reader.into_decoder()?;
        let orientation = decoder
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut dyn_img = image::DynamicImage::from_decoder(decoder)?;
        dyn_img.apply_orientation(orientation);
        let bit_depth = match dyn_img.color() {
            ColorType::L16 | ColorType::La16 | ColorType::Rgb16 | ColorType::Rgba16 => 16,
            ColorType::Rgb32F | ColorType::Rgba32F => 32,
            _ => 8,
        };
        let img = dyn_img.into_rgba8();
        let (width, height) = img.dimensions();
        let mut data = Self::new(img.into_raw(), width, height);
        data.bit_depth = bit_depth;
        Ok(data)
    }

    pub fn load_gif(path: &Path) -> Result<Animation, ImageError> {
        let file = File::open(path).map_err(ImageError::IoError)?;
        let mut gif_opts = gif::DecodeOptions::new();
        gif_opts.set_color_output(gif::ColorOutput::Indexed);
        let mut decoder = gif_opts
            .read_info(BufReader::new(file))
            .map_err(|e| ImageError::IoError(Error::other(e)))?;
        let mut screen = gif_dispose::Screen::new_decoder(&decoder);

        let mut frames = Vec::new();
        while let Some(frame) = decoder
            .read_next_frame()
            .map_err(|e| ImageError::IoError(Error::other(e)))?
        {
            let delay_ms = frame.delay as u64 * 10;
            let delay = Duration::from_millis(if delay_ms < 20 { 100 } else { delay_ms });
            screen
                .blit_frame(frame)
                .map_err(|e| ImageError::IoError(Error::other(e)))?;
            let img = screen.pixels_rgba();
            let (pixels_rgba, width, height) = img.to_contiguous_buf();
            let pixels = pixels_rgba.as_bytes().to_vec();
            frames.push(Frame {
                data: Arc::new(ImageData::new(pixels, width as u32, height as u32)),
                delay,
            });
        }

        Animation::new(frames)
    }

    fn tonemap_scale(r: f32, g: f32, b: f32) -> f32 {
        let peak = r.max(g).max(b);
        if peak > 1e-6 { 1.0 / (1.0 + peak) } else { 1.0 }
    }

    fn tonemap_channel(v: f32, scale: f32) -> u8 {
        ((v * scale).clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0) as u8
    }

    pub fn load_hdr(path: &Path) -> Result<Self, ImageError> {
        let file = File::open(path).map_err(ImageError::IoError)?;
        let decoder = HdrDecoder::new(BufReader::new(file))?;
        let meta = decoder.metadata();
        let width = meta.width;
        let height = meta.height;
        let pixel_count = width as usize * height as usize;
        let mut buf = vec![0u8; pixel_count * 12];
        decoder.read_image(&mut buf)?;

        let floats: &[f32] = cast_slice(&buf);
        let mut pixels = Vec::with_capacity(pixel_count * 4);
        for chunk in floats.chunks_exact(3) {
            let scale = Self::tonemap_scale(chunk[0], chunk[1], chunk[2]);
            pixels.push(Self::tonemap_channel(chunk[0], scale));
            pixels.push(Self::tonemap_channel(chunk[1], scale));
            pixels.push(Self::tonemap_channel(chunk[2], scale));
            pixels.push(255);
        }

        let mut data = Self::new(pixels, width, height);
        data.bit_depth = 32;
        data.color_space = Some("Linear");
        Ok(data)
    }

    pub fn load_exr(path: &Path) -> Result<Self, ImageError> {
        let file = File::open(path).map_err(ImageError::IoError)?;
        let decoder = OpenExrDecoder::new(BufReader::new(file))?;
        let (width, height) = decoder.dimensions();
        let color_type = decoder.color_type();
        let pixel_count = width as usize * height as usize;
        let mut pixels = Vec::with_capacity(pixel_count * 4);

        match color_type {
            ColorType::Rgb32F => {
                let mut buf = vec![0u8; pixel_count * 12];
                decoder.read_image(&mut buf)?;
                let floats: &[f32] = cast_slice(&buf);
                for chunk in floats.chunks_exact(3) {
                    let scale = Self::tonemap_scale(chunk[0], chunk[1], chunk[2]);
                    pixels.push(Self::tonemap_channel(chunk[0], scale));
                    pixels.push(Self::tonemap_channel(chunk[1], scale));
                    pixels.push(Self::tonemap_channel(chunk[2], scale));
                    pixels.push(255);
                }
            }
            ColorType::Rgba32F => {
                let mut buf = vec![0u8; pixel_count * 16];
                decoder.read_image(&mut buf)?;
                let floats: &[f32] = cast_slice(&buf);
                for chunk in floats.chunks_exact(4) {
                    // EXR color is premultiplied; everything after this is straight.
                    let a = chunk[3].clamp(0.0, 1.0);
                    let k = if a > 0.0 { 1.0 / a } else { 1.0 };
                    let (r, g, b) = (chunk[0] * k, chunk[1] * k, chunk[2] * k);
                    let scale = Self::tonemap_scale(r, g, b);
                    pixels.push(Self::tonemap_channel(r, scale));
                    pixels.push(Self::tonemap_channel(g, scale));
                    pixels.push(Self::tonemap_channel(b, scale));
                    pixels.push((a * 255.0) as u8);
                }
            }
            _ => return Self::load(path),
        }

        let mut data = Self::new(pixels, width, height);
        data.bit_depth = 32;
        data.color_space = Some("Linear");
        Ok(data)
    }

    pub fn load_jxl(path: &Path) -> Result<Self, ImageError> {
        use jxl_oxide::PixelFormat;
        let image =
            JxlImage::open_with_defaults(path).map_err(|e| ImageError::IoError(Error::other(e)))?;
        let format = image.pixel_format();
        let render = image
            .render_frame(0)
            .map_err(|e| ImageError::IoError(Error::other(e)))?;

        let mut stream = render.stream();
        let (width, height) = (stream.width(), stream.height());
        let channels = stream.channels() as usize;
        let mut buf = vec![0f32; width as usize * height as usize * channels];
        stream.write_to_buffer(&mut buf);

        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u8;
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
        for c in buf.chunks_exact(channels) {
            let (rgb, alpha) = match format {
                PixelFormat::Gray => ([c[0]; 3], None),
                PixelFormat::Graya => ([c[0]; 3], Some(c[1])),
                PixelFormat::Rgb | PixelFormat::Cmyk => ([c[0], c[1], c[2]], None),
                PixelFormat::Rgba => ([c[0], c[1], c[2]], Some(c[3])),
                PixelFormat::Cmyka => ([c[0], c[1], c[2]], Some(c[4])),
            };
            pixels.extend_from_slice(&[q(rgb[0]), q(rgb[1]), q(rgb[2]), alpha.map_or(255, q)]);
        }

        Ok(Self::new(pixels, width, height))
    }

    pub fn load_psd(path: &Path) -> Result<Self, ImageError> {
        let bytes = std::fs::read(path).map_err(ImageError::IoError)?;
        let mut decoder = PSDDecoder::new(ZCursor::new(&bytes));
        let pixels = decoder
            .decode()
            .map_err(|e| ImageError::IoError(Error::other(format!("{e:?}"))))?;
        let (width, height) = decoder
            .dimensions()
            .ok_or_else(|| ImageError::IoError(Error::other("psd: missing dimensions")))?;
        let channels = match decoder.colorspace() {
            Some(ColorSpace::RGBA) => 4,
            Some(ColorSpace::RGB) => 3,
            Some(ColorSpace::LumaA) => 2,
            Some(ColorSpace::Luma) => 1,
            other => {
                return Err(ImageError::IoError(Error::other(format!(
                    "psd: unsupported color mode {other:?}"
                ))));
            }
        };

        let samples: Vec<u8> = match pixels {
            DecodingResult::U8(v) => v,
            DecodingResult::U16(v) => v.into_iter().map(|s| (s >> 8) as u8).collect(),
            _ => {
                return Err(ImageError::IoError(Error::other(
                    "psd: unsupported sample type",
                )));
            }
        };

        let px_count = width * height;
        if samples.len() < px_count * channels {
            return Err(ImageError::IoError(Error::other(
                "psd: pixel data shorter than image dimensions",
            )));
        }
        let mut rgba = vec![0u8; px_count * 4];
        for i in 0..px_count {
            let s = i * channels;
            let (r, g, b, a) = match channels {
                1 => (samples[s], samples[s], samples[s], 255),
                2 => (samples[s], samples[s], samples[s], samples[s + 1]),
                3 => (samples[s], samples[s + 1], samples[s + 2], 255),
                _ => (samples[s], samples[s + 1], samples[s + 2], samples[s + 3]),
            };
            let d = i * 4;
            rgba[d] = r;
            rgba[d + 1] = g;
            rgba[d + 2] = b;
            rgba[d + 3] = a;
        }

        Ok(Self::new(rgba, width as u32, height as u32))
    }

    pub fn load_kra(path: &Path) -> Result<Self, ImageError> {
        let file = File::open(path).map_err(ImageError::IoError)?;
        let mut archive = ZipArchive::new(BufReader::new(file))
            .map_err(|e| ImageError::IoError(Error::other(e)))?;
        let mut entry = archive
            .by_name("mergedimage.png")
            .map_err(|e| ImageError::IoError(Error::other(e)))?;
        let mut png_bytes = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut png_bytes).map_err(ImageError::IoError)?;
        let img =
            image::load_from_memory_with_format(&png_bytes, image::ImageFormat::Png)?.into_rgba8();
        let (width, height) = img.dimensions();
        Ok(Self::new(img.into_raw(), width, height))
    }

    pub fn load_icns(path: &Path) -> Result<Self, ImageError> {
        let file = File::open(path).map_err(ImageError::IoError)?;
        let family = IconFamily::read(BufReader::new(file)).map_err(ImageError::IoError)?;
        let icon_type = family
            .available_icons()
            .into_iter()
            .max_by_key(|t| t.pixel_width() * t.pixel_height())
            .ok_or_else(|| ImageError::IoError(Error::other("no icons in ICNS file")))?;
        let image = family
            .get_icon_with_type(icon_type)
            .map_err(ImageError::IoError)?;
        Ok(Self::new(
            image
                .convert_to(IcnsPixelFormat::RGBA)
                .into_data()
                .into_vec(),
            image.width(),
            image.height(),
        ))
    }

    pub fn load_svg(path: &Path) -> Result<Self, ImageError> {
        let svg_data = std::fs::read(path).map_err(ImageError::IoError)?;
        let mut opt = SvgOptions {
            resources_dir: path.parent().map(|p| p.to_path_buf()),
            ..SvgOptions::default()
        };
        opt.fontdb_mut().load_system_fonts();
        let tree = usvg::Tree::from_data(&svg_data, &opt)
            .map_err(|e| ImageError::IoError(Error::other(e)))?;
        let size = tree.size().to_int_size();
        let width = size.width().max(1);
        let height = size.height().max(1);
        let mut pixmap = Pixmap::new(width, height)
            .ok_or_else(|| ImageError::IoError(Error::other("SVG dimensions too large")))?;
        resvg::render(&tree, tiny_skia::Transform::default(), &mut pixmap.as_mut());
        let mut pixels = pixmap.take();
        for px in pixels.chunks_exact_mut(4) {
            let a = px[3] as u32;
            if a > 0 && a < 255 {
                for c in &mut px[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        Ok(Self::new(pixels, width, height))
    }

    pub fn load_apng(path: &Path) -> Result<Animation, ImageError> {
        let file = File::open(path).map_err(ImageError::IoError)?;
        let decoder = PngDecoder::new(BufReader::new(file))?.apng()?;
        let mut frames = Vec::new();
        for frame_result in decoder.into_frames() {
            let frame = frame_result?;
            let (numer, denom) = frame.delay().numer_denom_ms();
            let delay_ms = (numer as u64) / (denom as u64).max(1);
            let delay = Duration::from_millis(if delay_ms < 20 { 100 } else { delay_ms });
            let rgba = frame.into_buffer();
            let (width, height) = rgba.dimensions();
            frames.push(Frame {
                data: Arc::new(ImageData::new(rgba.into_raw(), width, height)),
                delay,
            });
        }
        Animation::new(frames)
    }

    pub fn load_webp_animated(path: &Path) -> Result<Animation, ImageError> {
        let data = std::fs::read(path).map_err(ImageError::IoError)?;
        let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(&data))
            .map_err(|e| ImageError::IoError(Error::other(e)))?;
        let (width, height) = decoder.dimensions();
        let num_frames = decoder.num_frames();
        let has_alpha = decoder.has_alpha();
        let buf_size = decoder
            .output_buffer_size()
            .ok_or_else(|| ImageError::IoError(Error::other("unknown WebP buffer size")))?;
        let mut frames = Vec::new();
        let mut buf = vec![0u8; buf_size];
        for _ in 0..num_frames {
            let duration_ms = decoder
                .read_frame(&mut buf)
                .map_err(|e| ImageError::IoError(Error::other(e)))?;
            let delay = Duration::from_millis(if duration_ms < 20 {
                100
            } else {
                duration_ms as u64
            });
            let pixels = if has_alpha {
                buf.to_vec()
            } else {
                buf.chunks_exact(3)
                    .flat_map(|p| [p[0], p[1], p[2], 255])
                    .collect()
            };
            frames.push(Frame {
                data: Arc::new(ImageData::new(pixels, width, height)),
                delay,
            });
        }
        Animation::new(frames)
    }

    pub fn load_jp2(path: &Path) -> Result<Self, ImageError> {
        let bytes = std::fs::read(path).map_err(ImageError::IoError)?;
        let img = Jp2Image::from_bytes(&bytes).map_err(|e| ImageError::IoError(Error::other(e)))?;
        let img_data = img
            .get_pixels(Some(255))
            .map_err(|e| ImageError::IoError(Error::other(e)))?;
        let width = img_data.width;
        let height = img_data.height;
        let bit_depth = match &img_data.data {
            jpeg2k::ImagePixelData::Rgba16(_)
            | jpeg2k::ImagePixelData::Rgb16(_)
            | jpeg2k::ImagePixelData::La16(_)
            | jpeg2k::ImagePixelData::L16(_) => 16u8,
            _ => 8u8,
        };
        let pixels = match img_data.data {
            jpeg2k::ImagePixelData::Rgba8(p) => p,
            jpeg2k::ImagePixelData::Rgb8(p) => p
                .chunks_exact(3)
                .flat_map(|c| [c[0], c[1], c[2], 255])
                .collect(),
            jpeg2k::ImagePixelData::La8(p) => p
                .chunks_exact(2)
                .flat_map(|c| [c[0], c[0], c[0], c[1]])
                .collect(),
            jpeg2k::ImagePixelData::L8(p) => p.into_iter().flat_map(|v| [v, v, v, 255]).collect(),
            jpeg2k::ImagePixelData::Rgba16(p) => p
                .chunks_exact(4)
                .flat_map(|c| c.iter().map(|&v| (v >> 8) as u8))
                .collect(),
            jpeg2k::ImagePixelData::Rgb16(p) => p
                .chunks_exact(3)
                .flat_map(|c| [(c[0] >> 8) as u8, (c[1] >> 8) as u8, (c[2] >> 8) as u8, 255])
                .collect(),
            jpeg2k::ImagePixelData::La16(p) => p
                .chunks_exact(2)
                .flat_map(|c| {
                    let v = (c[0] >> 8) as u8;
                    [v, v, v, (c[1] >> 8) as u8]
                })
                .collect(),
            jpeg2k::ImagePixelData::L16(p) => p
                .into_iter()
                .flat_map(|v| {
                    let b = (v >> 8) as u8;
                    [b, b, b, 255]
                })
                .collect(),
        };
        let mut data = Self::new(pixels, width, height);
        data.bit_depth = bit_depth;
        Ok(data)
    }

    pub fn load_dicom(path: &Path) -> Result<Self, ImageError> {
        let obj = dicom_open_file(path).map_err(|e| ImageError::IoError(Error::other(e)))?;
        let pixel_data = obj
            .decode_pixel_data()
            .map_err(|e| ImageError::IoError(Error::other(e)))?;
        let img = pixel_data
            .to_dynamic_image(0)
            .map_err(|e| ImageError::IoError(Error::other(e)))?
            .into_rgba8();
        let (width, height) = img.dimensions();
        Ok(Self::new(img.into_raw(), width, height))
    }

    pub fn load_dds(path: &Path) -> Result<Self, ImageError> {
        let file = File::open(path).map_err(ImageError::IoError)?;
        let mut decoder = DdsDecoder::new(BufReader::new(file))
            .map_err(|e| ImageError::IoError(Error::other(e)))?;
        let size = decoder.main_size();
        let width = size.width;
        let height = size.height;
        let buf_len = ColorFormat::RGBA_U8
            .buffer_size(size)
            .ok_or_else(|| ImageError::IoError(Error::other("DDS dimensions overflow")))?;
        let mut pixels = vec![0u8; buf_len];
        let view = ImageViewMut::new(&mut pixels, size, ColorFormat::RGBA_U8)
            .ok_or_else(|| ImageError::IoError(Error::other("DDS buffer size mismatch")))?;
        decoder
            .read_surface(view)
            .map_err(|e| ImageError::IoError(Error::other(e)))?;
        Ok(Self::new(pixels, width, height))
    }

    pub fn load_ktx2(path: &Path) -> Result<Self, ImageError> {
        use ktx2::Format;

        let data = std::fs::read(path).map_err(ImageError::IoError)?;
        let reader = Ktx2Reader::new(&data)
            .map_err(|e| ImageError::IoError(Error::other(format!("{e:?}"))))?;
        let header = reader.header();
        let width = header.pixel_width;
        let height = header.pixel_height;
        let level = reader
            .levels()
            .next()
            .ok_or_else(|| ImageError::IoError(Error::other("KTX2 has no mip levels")))?;

        if header.supercompression_scheme == Some(SupercompressionScheme::BasisLZ) {
            return Err(ImageError::IoError(Error::other(
                "KTX2 with BasisLZ (ETC1S) compression is not supported",
            )));
        }

        let raw: Vec<u8> = match header.supercompression_scheme {
            Some(s) if s == SupercompressionScheme::Zstandard => {
                zstd::decode_all(level.data).map_err(|e| ImageError::IoError(Error::other(e)))?
            }
            _ => level.data.to_vec(),
        };

        let Some(fmt) = header.format else {
            let params = SliceParametersUastc {
                num_blocks_x: width.div_ceil(4),
                num_blocks_y: height.div_ceil(4),
                has_alpha: true,
                original_width: width,
                original_height: height,
            };
            let bc7 = LowLevelUastcTranscoder::new()
                .transcode_slice(
                    &raw,
                    params,
                    DecodeFlags::HIGH_QUALITY,
                    TranscoderBlockFormat::BC7,
                )
                .map_err(|e| ImageError::IoError(Error::other(format!("KTX2 UASTC: {e:?}"))))?;
            let size = dds::Size::new(width, height);
            let mut pixels = vec![
                0u8;
                ColorFormat::RGBA_U8.buffer_size(size).ok_or_else(|| {
                    ImageError::IoError(Error::other("KTX2 dimensions overflow"))
                })?
            ];
            let view = ImageViewMut::new(&mut pixels, size, ColorFormat::RGBA_U8)
                .ok_or_else(|| ImageError::IoError(Error::other("KTX2 buffer size mismatch")))?;
            dds::decode(
                &mut bc7.as_slice(),
                view,
                dds::Format::BC7_UNORM,
                &Default::default(),
            )
            .map_err(|e| ImageError::IoError(Error::other(e)))?;
            return Ok(Self::new(pixels, width, height));
        };
        let pixels: Vec<u8> = match fmt {
            f if f == Format::R8G8B8A8_UNORM || f == Format::R8G8B8A8_SRGB => raw,
            f if f == Format::B8G8R8A8_UNORM || f == Format::B8G8R8A8_SRGB => raw
                .chunks_exact(4)
                .flat_map(|p| [p[2], p[1], p[0], p[3]])
                .collect(),
            f if f == Format::R8G8B8_UNORM || f == Format::R8G8B8_SRGB => raw
                .chunks_exact(3)
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
            f if f == Format::B8G8R8_UNORM || f == Format::B8G8R8_SRGB => raw
                .chunks_exact(3)
                .flat_map(|p| [p[2], p[1], p[0], 255])
                .collect(),
            _ => {
                return Err(ImageError::IoError(Error::other(format!(
                    "KTX2: unsupported Vulkan format {:?}",
                    fmt.value()
                ))));
            }
        };

        Ok(Self::new(pixels, width, height))
    }

    pub fn load_raw(path: &Path) -> Result<Self, ImageError> {
        use rawler::imgop::develop::RawDevelop;

        let raw = rawler::decode_file(path).map_err(|e| ImageError::IoError(Error::other(e)))?;
        let intermediate = RawDevelop::default()
            .develop_intermediate(&raw)
            .map_err(|e| ImageError::IoError(Error::other(e)))?;
        let mut img = intermediate
            .to_dynamic_image()
            .ok_or_else(|| ImageError::IoError(Error::other("failed to convert RAW to image")))?;
        if let Some(o) = raw_orientation(raw.orientation) {
            img.apply_orientation(o);
        }
        let img = img.into_rgba8();
        let (width, height) = img.dimensions();
        let mut data = Self::new(img.into_raw(), width, height);
        data.bit_depth = 16;
        Ok(data)
    }

    #[cfg(feature = "heif")]
    pub fn load_heic(path: &Path) -> Result<Self, ImageError> {
        use libheif_rs::{ColorSpace, HeifContext, LibHeif, RgbChroma};

        let bytes = std::fs::read(path).map_err(ImageError::IoError)?;
        let lib_heif = LibHeif::new();
        let ctx = match HeifContext::read_from_bytes(&bytes) {
            Ok(ctx) => ctx,
            Err(_) => {
                let img = image::load_from_memory(&bytes)?.into_rgba8();
                let (width, height) = img.dimensions();
                return Ok(Self::new(img.into_raw(), width, height));
            }
        };
        let handle = ctx
            .primary_image_handle()
            .map_err(|e| ImageError::IoError(Error::other(e)))?;

        let has_alpha = handle.has_alpha_channel();
        let chroma = if has_alpha {
            RgbChroma::Rgba
        } else {
            RgbChroma::Rgb
        };

        let image = lib_heif
            .decode(&handle, ColorSpace::Rgb(chroma), None)
            .map_err(|e| ImageError::IoError(Error::other(e)))?;

        let plane = image
            .planes()
            .interleaved
            .ok_or_else(|| ImageError::IoError(Error::other("no interleaved plane in HEIC")))?;

        let width = plane.width as usize;
        let height = plane.height as usize;
        let stride = plane.stride;

        let mut pixels = Vec::with_capacity(width * height * 4);
        if has_alpha {
            for y in 0..height {
                pixels.extend_from_slice(&plane.data[y * stride..y * stride + width * 4]);
            }
        } else {
            for y in 0..height {
                for rgb in plane.data[y * stride..y * stride + width * 3].chunks_exact(3) {
                    pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                }
            }
        }

        Ok(Self::new(pixels, plane.width, plane.height))
    }

    pub fn load_xcf(path: &Path) -> Result<Self, ImageError> {
        let path_buf = path.to_path_buf();
        let xcf = std::panic::catch_unwind(|| Xcf::open(&path_buf))
            .map_err(|_| {
                ImageError::IoError(Error::other("xcf-rs panicked parsing XCF tile data"))
            })?
            .map_err(|e| ImageError::IoError(Error::other(e)))?;
        let (width, height) = xcf.dimensions();
        let mut canvas = vec![0u8; width as usize * height as usize * 4];

        for layer in xcf.layers.iter().rev() {
            let placement = XcfPlacement::of(&layer.properties);
            if !placement.visible || placement.opacity == 0 {
                continue;
            }
            let (lw, lh): (u32, u32) = layer.dimensions();
            let buf = layer.raw_rgba_buffer();
            for py in 0..lh {
                let y = py as i64 + placement.y as i64;
                if !(0..height as i64).contains(&y) {
                    continue;
                }
                for px in 0..lw {
                    let x = px as i64 + placement.x as i64;
                    if !(0..width as i64).contains(&x) {
                        continue;
                    }
                    let src = buf[py as usize * lw as usize + px as usize].0;
                    let dst = (y as usize * width as usize + x as usize) * 4;
                    let sa = (src[3] as u32 * placement.opacity + 127) / 255;
                    let da = canvas[dst + 3] as u32;
                    let out_a = sa + da * (255 - sa) / 255;
                    for c in 0..3 {
                        let num =
                            src[c] as u32 * sa + canvas[dst + c] as u32 * da * (255 - sa) / 255;
                        if let Some(v) = num.checked_div(out_a) {
                            canvas[dst + c] = v as u8;
                        }
                    }
                    if out_a > 0 {
                        canvas[dst + 3] = out_a as u8;
                    }
                }
            }
        }

        Ok(Self::new(canvas, width, height))
    }

    pub fn load_fits(path: &Path) -> Result<Self, ImageError> {
        let fits_error = |e: fitsio_pure::Error| ImageError::IoError(Error::other(e));
        let file = File::open(path).map_err(ImageError::IoError)?;
        let mut fits = FitsReader::seekable(file).map_err(fits_error)?;

        let hdu = fits
            .next_image_hdu()
            .map_err(fits_error)?
            .ok_or_else(|| ImageError::IoError(Error::other("FITS file has no image")))?;
        let naxis = image_dimensions(hdu).map_err(fits_error)?;

        let (width, height) = match naxis.as_slice() {
            [w, h] | [w, h, _] => (*w as u32, *h as u32),
            _ => {
                return Err(ImageError::IoError(Error::other(
                    "FITS image must be 2D or 3D",
                )));
            }
        };

        let floats: Vec<f32> = fits
            .read_physical(&Region::Plane(0), Blank::Nan)
            .map_err(fits_error)?;
        if width == 0 || floats.len() != width as usize * height as usize {
            return Err(ImageError::IoError(Error::other(
                "FITS plane does not match its dimensions",
            )));
        }

        let (mut min, mut max) = (f32::MAX, f32::MIN);
        for &v in &floats {
            if v.is_finite() {
                min = min.min(v);
                max = max.max(v);
            }
        }
        let range = if max > min { max - min } else { 1.0 };

        let mut pixels = Vec::with_capacity(floats.len() * 4);
        for row in floats.chunks_exact(width as usize).rev() {
            for &v in row {
                let byte = ((v - min) / range * 255.0) as u8;
                pixels.extend_from_slice(&[byte, byte, byte, 255]);
            }
        }

        Ok(Self::new(pixels, width, height))
    }

    pub fn load_eps(path: &Path) -> Result<Self, ImageError> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);

        let tmp = std::env::temp_dir().join(format!(
            "bloom_eps_{}_{}.png",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));

        let gs_candidates: &[&str] = if cfg!(windows) {
            &["gswin64c", "gswin32c", "gs"]
        } else {
            &["gs"]
        };

        let gs = gs_candidates
            .iter()
            .find(|&&bin| ghostscript(bin).arg("-v").output().is_ok())
            .copied()
            .ok_or_else(|| {
                ImageError::IoError(Error::other(
                    "Ghostscript not found on PATH (install gs / gswin64c)",
                ))
            })?;

        let output = ghostscript(gs)
            .args(eps_args(&tmp, path))
            .output()
            .map_err(|e| ImageError::IoError(Error::other(e)))?;

        if !output.status.success() {
            let _ = std::fs::remove_file(&tmp);
            return Err(ImageError::IoError(Error::other(
                "Ghostscript failed to render EPS",
            )));
        }

        let result = Self::load(&tmp);
        let _ = std::fs::remove_file(&tmp);
        result
    }

    pub fn load_media(path: &Path) -> Result<MediaData, ImageError> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Self::load_media_inner(path)
        }))
        .unwrap_or_else(|payload| {
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_string());
            Err(ImageError::IoError(Error::other(format!(
                "decoder panicked: {msg}"
            ))))
        })
    }

    fn load_media_inner(path: &Path) -> Result<MediaData, ImageError> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let media = match ext.as_str() {
            "gif" => MediaData::Animation(Self::load_gif(path)?),
            "apng" => MediaData::Animation(Self::load_apng(path)?),
            #[cfg(feature = "av")]
            e if super::video::VIDEO_EXTENSIONS.contains(&e) => {
                MediaData::Video(Box::new(super::video::probe_video(path)?))
            }
            "webp" => {
                let file = File::open(path).map_err(ImageError::IoError)?;
                let decoder = image_webp::WebPDecoder::new(BufReader::new(file))
                    .map_err(|e| ImageError::IoError(Error::other(e)))?;
                if decoder.is_animated() {
                    MediaData::Animation(Self::load_webp_animated(path)?)
                } else {
                    MediaData::Image(Box::new(Self::load(path)?))
                }
            }
            _ => {
                #[allow(clippy::type_complexity)]
                static TABLE: &[(&[&str], fn(&Path) -> Result<ImageData, ImageError>)] = &[
                    (&["hdr"], ImageData::load_hdr),
                    (&["exr"], ImageData::load_exr),
                    (&["jxl"], ImageData::load_jxl),
                    (&["psd", "psb"], ImageData::load_psd),
                    (&["icns"], ImageData::load_icns),
                    (&["kra"], ImageData::load_kra),
                    (&["xcf"], ImageData::load_xcf),
                    (&["svg", "svgz"], ImageData::load_svg),
                    (&["jp2", "j2k", "j2c", "jpx"], ImageData::load_jp2),
                    (&["dcm", "dicom"], ImageData::load_dicom),
                    (&["dds"], ImageData::load_dds),
                    (&["ktx2"], ImageData::load_ktx2),
                    (&["fits", "fit", "fts", "fz"], ImageData::load_fits),
                    (&["eps", "ps", "epsf"], ImageData::load_eps),
                    (
                        &[
                            "ari", "arw", "cr2", "cr3", "crm", "crw", "dcr", "dcs", "dng", "erf",
                            "fff", "iiq", "kdc", "mef", "mos", "mrw", "nef", "nrw", "orf", "ori",
                            "pef", "qtk", "raf", "raw", "rw2", "rwl", "srw", "x3f", "3fr",
                        ],
                        ImageData::load_raw,
                    ),
                    #[cfg(feature = "heif")]
                    (&["heic", "heif"], ImageData::load_heic),
                ];

                let loader = TABLE
                    .iter()
                    .find(|(exts, _)| exts.contains(&ext.as_str()))
                    .map(|(_, f)| *f)
                    .unwrap_or(ImageData::load);

                MediaData::Image(Box::new(loader(path)?))
            }
        };

        Ok(Self::attach_exif(path, media))
    }

    fn attach_exif(path: &Path, media: MediaData) -> MediaData {
        if let MediaData::Image(mut img) = media {
            img.exif = ExifData::read(path);
            MediaData::Image(img)
        } else {
            media
        }
    }
}

fn raw_orientation(o: rawler::decoders::Orientation) -> Option<image::metadata::Orientation> {
    use rawler::decoders::Orientation as R;
    let exif = match o {
        R::Normal | R::Unknown => return None,
        R::HorizontalFlip => 2,
        R::Rotate180 => 3,
        R::VerticalFlip => 4,
        R::Transpose => 5,
        R::Rotate90 => 6,
        R::Transverse => 7,
        R::Rotate270 => 8,
    };
    image::metadata::Orientation::from_exif(exif)
}

struct XcfPlacement {
    x: i32,
    y: i32,
    visible: bool,
    opacity: u32,
}

impl XcfPlacement {
    fn of(properties: &[xcf_rs::data::property::Property]) -> Self {
        use xcf_rs::data::property::{PropertyIdentifier as Id, PropertyPayload};
        let mut placement = Self {
            x: 0,
            y: 0,
            visible: true,
            opacity: 255,
        };
        let mut float_opacity = None;
        for prop in properties {
            let PropertyPayload::Unknown(bytes) = &prop.payload else {
                continue;
            };
            let word = |i: usize| {
                bytes
                    .get(i * 4..i * 4 + 4)
                    .map(|b| [b[0], b[1], b[2], b[3]])
            };
            match (prop.kind, word(0)) {
                (Id::PropOffsets, Some(x)) => {
                    placement.x = i32::from_be_bytes(x);
                    placement.y = word(1).map_or(0, i32::from_be_bytes);
                }
                (Id::PropVisible, Some(v)) => placement.visible = u32::from_be_bytes(v) != 0,
                (Id::PropOpacity, Some(v)) => placement.opacity = u32::from_be_bytes(v).min(255),
                (Id::PropFloatOpacity, Some(v)) => float_opacity = Some(f32::from_be_bytes(v)),
                _ => {}
            }
        }
        if let Some(f) = float_opacity.filter(|f| f.is_finite()) {
            placement.opacity = (f.clamp(0.0, 1.0) * 255.0).round() as u32;
        }
        placement
    }
}

fn ghostscript(bin: &str) -> std::process::Command {
    let mut command = std::process::Command::new(bin);
    hide_console(&mut command);
    command
}

// Split out rather than a cfg block inside ghostscript: with the block
// compiled away, the body reads `let command = ...; command`, which clippy's
// let_and_return rejects on every platform but Windows.
#[cfg(windows)]
fn hide_console(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_command: &mut std::process::Command) {}

fn eps_args(out: &Path, input: &Path) -> Vec<std::ffi::OsString> {
    let mut output = std::ffi::OsString::from("-sOutputFile=");
    output.push(out.as_os_str().to_string_lossy().replace('%', "%%"));
    let mut args: Vec<std::ffi::OsString> = [
        "-q",
        "-dNOPAUSE",
        "-dBATCH",
        "-dSAFER",
        "-dEPSCrop",
        "-dFirstPage=1",
        "-dLastPage=1",
        "-sDEVICE=pngalpha",
        "-r150",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    args.push(output);
    args.push(input.as_os_str().to_owned());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_psd(width: u16, height: u16, color_mode: u16, planes: &[&[u8]]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"8BPS");
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&[0u8; 6]);
        b.extend_from_slice(&(planes.len() as u16).to_be_bytes());
        b.extend_from_slice(&(height as u32).to_be_bytes());
        b.extend_from_slice(&(width as u32).to_be_bytes());
        b.extend_from_slice(&8u16.to_be_bytes());
        b.extend_from_slice(&color_mode.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u16.to_be_bytes());
        for plane in planes {
            b.extend_from_slice(plane);
        }
        b
    }

    #[test]
    fn exr_alpha_is_unpremultiplied() {
        let path = std::env::temp_dir().join("bloom-test-premultiplied.exr");
        let img = image::Rgba32FImage::from_raw(
            2,
            1,
            vec![0.5, 0.25, 0.125, 1.0, 0.25, 0.125, 0.0625, 0.5],
        )
        .unwrap();
        img.save_with_format(&path, image::ImageFormat::OpenExr)
            .unwrap();
        let loaded = ImageData::load_exr(&path);
        let _ = std::fs::remove_file(&path);
        let px = loaded.expect("exr loads").pixels_snapshot();
        assert_eq!(&px[0..3], &px[4..7], "same color at half coverage: {px:?}");
        assert_eq!(px[7], 127);
    }

    fn load_bytes(name: &str, bytes: &[u8]) -> Result<ImageData, ImageError> {
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, bytes).unwrap();
        let result = ImageData::load_psd(&path);
        let _ = std::fs::remove_file(&path);
        result
    }

    #[test]
    fn psd_grayscale_with_alpha_channel_loads() {
        let gray = [10u8, 20, 30, 40];
        let alpha = [255u8, 128, 0, 64];
        let bytes = raw_psd(2, 2, 1, &[&gray, &alpha]);
        let img = load_bytes("bloom-test-luma-a.psd", &bytes).expect("grayscale+alpha psd loads");
        assert_eq!((img.width, img.height), (2, 2));
        let px = img.pixels_snapshot();
        for (i, &g) in gray.iter().enumerate() {
            let o = i * 4;
            assert_eq!(&px[o..o + 3], &[g, g, g], "pixel {i}");
            assert_eq!(px[o + 3], 255, "alpha {i} (zune-psd drops grayscale alpha)");
        }
    }

    #[test]
    fn psd_grayscale_loads_as_luma() {
        let gray = [0u8, 85, 170, 255];
        let bytes = raw_psd(4, 1, 1, &[&gray]);
        let img = load_bytes("bloom-test-luma.psd", &bytes).expect("grayscale psd loads");
        let px = img.pixels_snapshot();
        for (i, &g) in gray.iter().enumerate() {
            let o = i * 4;
            assert_eq!(&px[o..o + 4], &[g, g, g, 255], "pixel {i}");
        }
    }

    #[test]
    fn kra_loads_its_merged_image_from_a_deflated_entry() {
        use std::io::{Cursor, Write};

        let pixels = vec![
            255u8, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 0, 10, 20, 30, 40,
        ];
        let mut png = Vec::new();
        image::RgbaImage::from_raw(2, 2, pixels.clone())
            .unwrap()
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();

        let mut kra = Vec::new();
        let mut writer = zip::ZipWriter::new(Cursor::new(&mut kra));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("mimetype", opts).unwrap();
        writer.write_all(b"application/x-krita").unwrap();
        writer.start_file("mergedimage.png", opts).unwrap();
        writer.write_all(&png).unwrap();
        writer.finish().unwrap();

        let path = std::env::temp_dir().join("bloom-test-merged.kra");
        std::fs::write(&path, &kra).unwrap();
        let result = ImageData::load_kra(&path);
        let _ = std::fs::remove_file(&path);

        let img = result.expect("kra loads");
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(*img.pixels_snapshot(), pixels);
    }

    fn fits_i16(width: usize, values: &[i16], blank: Option<i16>) -> Vec<u8> {
        let mut cards = vec![
            format!("SIMPLE  = {:>20}", "T"),
            format!("BITPIX  = {:>20}", 16),
            format!("NAXIS   = {:>20}", 2),
            format!("NAXIS1  = {:>20}", width),
            format!("NAXIS2  = {:>20}", values.len() / width),
        ];
        if let Some(b) = blank {
            cards.push(format!("BLANK   = {b:>20}"));
        }
        cards.push("END".to_string());
        let mut out = Vec::new();
        for card in cards {
            out.extend_from_slice(format!("{card:<80}").as_bytes());
        }
        out.resize(out.len().div_ceil(2880) * 2880, b' ');
        for v in values {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out.resize(out.len().div_ceil(2880) * 2880, 0);
        out
    }

    fn fits_grays(name: &str, bytes: &[u8]) -> Vec<u8> {
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, bytes).unwrap();
        let result = ImageData::load_fits(&path);
        let _ = std::fs::remove_file(&path);
        let img = result.expect("fits loads");
        img.pixels_snapshot().chunks(4).map(|p| p[0]).collect()
    }

    #[test]
    fn fits_blank_pixels_stay_out_of_the_stretch() {
        let bytes = fits_i16(4, &[1000, 1020, 1040, -32768], Some(-32768));
        let grays = fits_grays("bloom-test-blank.fits", &bytes);
        assert_eq!(grays, vec![0, 127, 255, 0]);
    }

    #[test]
    fn fits_rows_are_drawn_bottom_up() {
        let bytes = fits_i16(2, &[0, 0, 100, 100], None);
        let grays = fits_grays("bloom-test-rows.fits", &bytes);
        assert_eq!(
            grays,
            vec![255, 255, 0, 0],
            "the file's first row belongs at the bottom"
        );
    }

    #[test]
    fn a_fits_fz_file_opens_as_fits() {
        let path = std::env::temp_dir().join("bloom-test-compressed.fits.fz");
        std::fs::write(&path, fits_i16(2, &[0, 10], None)).unwrap();
        let result = ImageData::load_media_inner(&path);
        let _ = std::fs::remove_file(&path);
        let Ok(MediaData::Image(img)) = result else {
            panic!("a .fits.fz file did not load as an image");
        };
        assert_eq!((img.width, img.height), (2, 1));
    }

    fn jpeg_with_orientation(orientation: u16) -> Vec<u8> {
        let mut rgb = Vec::new();
        for _ in 0..16 {
            for x in 0..32 {
                rgb.extend_from_slice(if x < 16 { &[255, 0, 0] } else { &[0, 0, 255] });
            }
        }
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode(&rgb, 32, 16, image::ExtendedColorType::Rgb8)
            .unwrap();
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II*\0");
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&orientation.to_le_bytes());
        tiff.extend_from_slice(&[0, 0]);
        tiff.extend_from_slice(&0u32.to_le_bytes());
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);
        let mut out = jpeg[..2].to_vec();
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(&app1);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn a_photo_is_turned_upright_by_its_exif_orientation() {
        let path = std::env::temp_dir().join("bloom_exif_orientation_6.jpg");
        std::fs::write(&path, jpeg_with_orientation(6)).unwrap();
        let img = ImageData::load(&path).expect("load");
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            (img.width, img.height),
            (16, 32),
            "orientation 6 means the camera was turned a quarter turn; the 32x16 \
             sensor image must be shown 16x32"
        );
        let px = img.pixels_snapshot();
        let at = |x: u32, y: u32| {
            let o = ((y * img.width + x) * 4) as usize;
            [px[o], px[o + 1], px[o + 2]]
        };
        let (top, bottom) = (at(8, 4), at(8, 27));
        assert!(
            top[0] > 200 && top[2] < 60 && bottom[2] > 200 && bottom[0] < 60,
            "turning clockwise puts the red left half on top, got top {top:?} \
             bottom {bottom:?}"
        );
    }

    const GRAY_JXL: &[u8] = &[
        0xff, 0x0a, 0x41, 0x40, 0x52, 0xdc, 0x08, 0x00, 0x13, 0x88, 0x02, 0x00, 0x58, 0x00, 0xb5,
        0x9f, 0xe0, 0x25, 0x8c, 0xcd, 0xf6, 0xc2, 0x20, 0x21, 0xe1, 0xac, 0x61, 0x68, 0x37, 0x07,
        0x86, 0x21, 0x46, 0x95, 0x24, 0x00,
    ];

    const GRAY_ALPHA_JXL: &[u8] = &[
        0xff, 0x0a, 0x41, 0xc0, 0xa6, 0xb8, 0x11, 0x00, 0x4c, 0x80, 0x28, 0x00, 0x8c, 0x00, 0xb5,
        0x9f, 0xe0, 0x25, 0x8c, 0xcd, 0xf6, 0x5c, 0x28, 0x18, 0x24, 0x24, 0x9c, 0x31, 0xc6, 0xc5,
        0x63, 0x9e, 0xf9, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xcd, 0x81, 0x61, 0x08,
        0xa5, 0x4a, 0x12, 0x00,
    ];

    const RED_JXL: &[u8] = &[
        0xff, 0x0a, 0x41, 0x06, 0x00, 0x13, 0x88, 0x02, 0x00, 0x68, 0x00, 0xb5, 0x9f, 0xe0, 0x25,
        0x8c, 0xcd, 0xf6, 0xc2, 0x20, 0x21, 0xe1, 0x0c, 0x36, 0x2e, 0x7a, 0xf8, 0xe6, 0x20, 0x8d,
        0x4b, 0x6f, 0x40, 0x42, 0x2a, 0x49, 0x00,
    ];

    #[test]
    fn rgb_jpeg_xl_keeps_its_color() {
        let img = load_jxl_bytes("bloom_red.jxl", RED_JXL);
        let px = img.pixels_snapshot();
        assert!(
            px[0] > 240 && px[1] < 15 && px[2] < 15 && px[3] == 255,
            "a red pixel loaded as {:?}",
            &px[..4]
        );
    }

    fn load_jxl_bytes(name: &str, bytes: &[u8]) -> ImageData {
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, bytes).unwrap();
        let result = ImageData::load_media(&path);
        let _ = std::fs::remove_file(&path);
        match result.expect("a JPEG XL must load") {
            MediaData::Image(img) => *img,
            _ => panic!("expected a still image"),
        }
    }

    #[test]
    fn grayscale_jpeg_xl_loads_as_gray() {
        for (name, bytes, alpha) in [
            ("bloom_gray.jxl", GRAY_JXL, 255u8),
            ("bloom_gray_alpha.jxl", GRAY_ALPHA_JXL, 128),
        ] {
            let img = load_jxl_bytes(name, bytes);
            assert_eq!((img.width, img.height), (8, 8), "{name}");
            let px = img.pixels_snapshot();
            let [r, g, b, a] = [px[0], px[1], px[2], px[3]];
            assert!(
                r == g && g == b && r.abs_diff(128) <= 2 && a.abs_diff(alpha) <= 2,
                "{name}: a mid-gray pixel loaded as ({r},{g},{b},{a})"
            );
        }
    }

    #[test]
    fn translucent_svg_keeps_its_color() {
        let path = std::env::temp_dir().join("bloom_translucent.svg");
        std::fs::write(
            &path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">
                <rect width="4" height="4" fill="#ff0000" fill-opacity="0.5"/>
            </svg>"##,
        )
        .unwrap();
        let img = ImageData::load_svg(&path).expect("load");
        let _ = std::fs::remove_file(&path);
        let px = img.pixels_snapshot();
        let [r, g, b, a] = [px[0], px[1], px[2], px[3]];
        assert!(
            r >= 250 && g == 0 && b == 0 && a.abs_diff(128) <= 1,
            "half-transparent red loaded as ({r},{g},{b},{a}); every other loader \
             gives straight alpha, so premultiplied red reads as dark red"
        );
    }

    #[test]
    fn eps_renders_at_its_bounding_box_and_keeps_both_paths_intact() {
        let out = Path::new("/tmp/100%_done.png");
        let input = Path::new("/scans/50% off.eps");
        let args = eps_args(out, input);
        assert!(args.iter().any(|a| a == "-dEPSCrop"), "{args:?}");
        assert!(
            args.iter().any(|a| a == "-sOutputFile=/tmp/100%%_done.png"),
            "a bare % is a page-number template to Ghostscript: {args:?}"
        );
        assert_eq!(args.last().map(|a| a.as_os_str()), Some(input.as_os_str()));
    }

    fn uastc_blocks(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
        use basis_universal::BasisTextureFormat;
        use basis_universal::encoding::{Compressor, CompressorParams};
        let mut params = CompressorParams::new();
        params.set_basis_format(BasisTextureFormat::UASTC4x4);
        params.source_image_mut(0).init(rgba, width, height, 4);
        let mut compressor = Compressor::default();
        unsafe {
            assert!(compressor.init(&params));
            compressor.process().expect("encode");
        }
        let file = compressor.basis_file();
        let blocks = (width.div_ceil(4) * height.div_ceil(4) * 16) as usize;
        file[file.len() - blocks..].to_vec()
    }

    fn ktx2(width: u32, height: u32, scheme: u32, level: &[u8]) -> Vec<u8> {
        let mut out = vec![
            0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
        ];
        let dfd_offset = 80 + 24u32;
        let level_offset = dfd_offset as u64 + 4;
        for v in [0, 1, width, height, 0, 0, 1, 1, scheme, dfd_offset, 4, 0, 0] {
            out.extend_from_slice(&u32::to_le_bytes(v));
        }
        for v in [
            0u64,
            0,
            level_offset,
            level.len() as u64,
            level.len() as u64,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(level);
        out
    }

    #[test]
    fn a_uastc_ktx2_decodes_to_its_colors() {
        let mut rgba = Vec::new();
        for _ in 0..4 {
            for x in 0..8 {
                rgba.extend_from_slice(if x < 4 {
                    &[255, 0, 0, 255]
                } else {
                    &[0, 0, 255, 255]
                });
            }
        }
        let path = std::env::temp_dir().join("bloom_uastc.ktx2");
        std::fs::write(&path, ktx2(8, 4, 0, &uastc_blocks(&rgba, 8, 4))).unwrap();
        let img = ImageData::load_ktx2(&path);
        let _ = std::fs::remove_file(&path);
        let img = img.expect("a UASTC KTX2 should load");
        assert_eq!((img.width, img.height), (8, 4));
        let px = img.pixels_snapshot();
        let close = |at: usize, want: [u8; 4]| {
            px[at..at + 4]
                .iter()
                .zip(want)
                .all(|(&a, b)| a.abs_diff(b) <= 8)
        };
        assert!(close(0, [255, 0, 0, 255]), "left is {:?}", &px[0..4]);
        assert!(close(7 * 4, [0, 0, 255, 255]), "right is {:?}", &px[28..32]);
    }

    #[test]
    fn an_etc1s_ktx2_says_what_is_unsupported() {
        let path = std::env::temp_dir().join("bloom_etc1s.ktx2");
        std::fs::write(&path, ktx2(4, 4, 1, &[0; 16])).unwrap();
        let err = ImageData::load_ktx2(&path).expect_err("BasisLZ is not decodable");
        let _ = std::fs::remove_file(&path);
        assert!(err.to_string().contains("BasisLZ"), "{err}");
    }

    fn xcf_layer(
        name: &str,
        (width, height): (u32, u32),
        rgba: [u8; 4],
        props: Vec<(
            xcf_rs::data::property::PropertyIdentifier,
            xcf_rs::data::property::PropertyPayload,
        )>,
    ) -> xcf_rs::data::layer::Layer {
        use xcf_rs::data::pixeldata::PixelData;
        use xcf_rs::data::property::Property;
        use xcf_rs::data::rgba::RgbaPixel;
        use xcf_rs::{LayerColorType, LayerColorValue};
        let [r, g, b, a] = rgba;
        xcf_rs::data::layer::Layer {
            width,
            height,
            kind: LayerColorType {
                kind: LayerColorValue::Rgb,
                alpha: true,
            },
            name: name.to_string(),
            pixels: PixelData {
                width,
                height,
                pixels: vec![RgbaPixel::new(r, g, b, a); (width * height) as usize],
            },
            properties: props
                .into_iter()
                .map(|(kind, payload)| Property {
                    kind,
                    length: if matches!(
                        payload,
                        xcf_rs::data::property::PropertyPayload::OffsetsLayer(..)
                    ) {
                        8
                    } else {
                        4
                    },
                    payload,
                })
                .collect(),
        }
    }

    #[test]
    fn xcf_layers_honor_offset_visibility_and_opacity() {
        use xcf_rs::create::XcfCreator;
        use xcf_rs::data::color::ColorType;
        use xcf_rs::data::property::{PropertyIdentifier as Id, PropertyPayload as P};
        use xcf_rs::data::rgba::RgbaPixel;
        let hidden = xcf_layer(
            "hidden",
            (4, 2),
            [0, 255, 0, 255],
            vec![(Id::PropVisible, P::LinkedLayer(0))],
        );
        let half = xcf_layer(
            "half",
            (1, 2),
            [0, 0, 255, 255],
            vec![
                (Id::PropVisible, P::LinkedLayer(1)),
                (
                    Id::PropOpacity,
                    P::OpacityLayer(RgbaPixel::new(0, 0, 0, 128)),
                ),
                (Id::PropOffsets, P::OffsetsLayer(1, 0)),
            ],
        );
        let moved = xcf_layer(
            "moved",
            (2, 2),
            [0, 0, 255, 255],
            vec![
                (Id::PropVisible, P::LinkedLayer(1)),
                (Id::PropOffsets, P::OffsetsLayer(2, 0)),
            ],
        );
        let base = xcf_layer(
            "base",
            (4, 2),
            [255, 0, 0, 255],
            vec![(Id::PropVisible, P::LinkedLayer(1))],
        );
        let mut xcf = XcfCreator::new(11, 4, 2, ColorType::Rgb);
        xcf.add_properties(&vec![]);
        xcf.add_layers(&vec![hidden, half, moved, base]);
        let path = std::env::temp_dir().join("bloom_layers.xcf");
        xcf.save(&path).unwrap();
        let img = ImageData::load_xcf(&path);
        let _ = std::fs::remove_file(&path);
        let px = img.expect("load").pixels_snapshot();
        let at = |x: usize| [px[x * 4], px[x * 4 + 1], px[x * 4 + 2], px[x * 4 + 3]];
        assert_eq!(
            at(0),
            [255, 0, 0, 255],
            "the hidden layer must not cover the base"
        );
        assert!(
            at(1)[0].abs_diff(127) <= 2 && at(1)[2].abs_diff(128) <= 2,
            "half-opacity blue over red is purple, not {:?}",
            at(1)
        );
        assert_eq!(at(2), [0, 0, 255, 255], "the offset layer starts at x = 2");
        assert_eq!(at(3), [0, 0, 255, 255]);
    }
}
