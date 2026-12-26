//! Splits an image into GPU textures, since one image can exceed the device's
//! maximum texture dimension.
//!
//! Tiles are a fixed grid sized by max_texture_dimension_2d, with edge tiles
//! taking the remainder. Every tile is uploaded up front and none are evicted,
//! so VRAM use tracks total image size rather than what is on screen. That is
//! the known ceiling for very large images.
//!
//! Mipmaps are generated only when zooming out needs them, and regenerated
//! when mips_dirty is set. Level count is derived from the tile's own
//! dimensions, since asking for more levels than a tile can hold is a crash.
//!
//! TileGeom is the part of a tile the geometry path reads: its position, its
//! extent, and the region worth processing. A Tile also owns a texture, three
//! bind groups and a buffer, so it can only exist with a live device, which put
//! the rect math out of reach of any test. Splitting the plain data out is what
//! lets the reuse decision in modifier_pipeline::geom be driven without one.

use glam::{Mat4, Vec2};
use iced::wgpu::{
    BindGroup, BindGroupLayout, Buffer, CommandEncoder, Device, Extent3d, Queue, RenderPipeline,
    Sampler, TexelCopyBufferLayout, Texture, TextureFormat, TextureUsages, TextureView,
};

use crate::wgpu::{
    error::ViewError,
    gpu,
    media::image_data::{ImageData, ImageId},
    passes::display::DisplayPass,
    view_pipeline::DisplayUniforms,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TileGeom {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub proc_rect_px: Option<[f32; 4]>,
}

impl TileGeom {
    pub fn left(&self) -> f32 {
        self.x as f32
    }

    pub fn top(&self) -> f32 {
        self.y as f32
    }

    pub fn right(&self) -> f32 {
        (self.x + self.width) as f32
    }

    pub fn bottom(&self) -> f32 {
        (self.y + self.height) as f32
    }
}

pub struct Tile {
    pub _source_texture: Texture,
    pub source_view: TextureView,
    pub uniform_buffer: Buffer,
    pub zoom_out_bind_group: BindGroup,
    pub nearest_bind_group: BindGroup,
    pub linear_bind_group: BindGroup,
    pub last_ndc_rect: Option<(Vec2, Vec2)>,
    pub last_transform: Option<Mat4>,
    pub last_doc_region: Option<[f32; 4]>,
    pub proc_rect_uv: Option<[f32; 4]>,
    pub proc_rect_px: Option<[f32; 4]>,
    pub isec_px: Option<[f32; 4]>,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub mip_count: u32,
}

impl Tile {
    pub fn geom(&self) -> TileGeom {
        TileGeom {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
            proc_rect_px: self.proc_rect_px,
        }
    }
}

pub struct TiledSource {
    pub tiles: Vec<Tile>,
    pub image_id: ImageId,
    pub full_width: u32,
    pub full_height: u32,
    pub physical_scale: f32,
    pub has_mipmaps: bool,
    pub mips_dirty: bool,
}

/// The longest a tile upload waits for the one before it to land. Waiting only
/// bounds staging memory, so on a timeout the upload simply goes on.
const UPLOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

#[allow(clippy::too_many_arguments)]
fn write_tile_texture(
    queue: &Queue,
    texture: &Texture,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    full_width: u32,
    image_pixels: &[u8],
    scratch: &mut Vec<u8>,
) {
    let src_stride = (full_width * 4) as usize;
    if width == full_width {
        queue.write_texture(
            texture.as_image_copy(),
            image_pixels,
            TexelCopyBufferLayout {
                offset: (y as usize * src_stride) as u64,
                bytes_per_row: Some(width * 4),
                rows_per_image: None,
            },
            Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    } else {
        let row_bytes = (width * 4) as usize;
        scratch.clear();
        for r in 0..height {
            let row_start = (y + r) as usize * src_stride + x as usize * 4;
            scratch.extend_from_slice(&image_pixels[row_start..row_start + row_bytes]);
        }
        queue.write_texture(
            texture.as_image_copy(),
            scratch,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: None,
            },
            Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }
}

fn mip_encoder<'a>(
    encoder: &'a mut Option<CommandEncoder>,
    device: &Device,
) -> &'a mut CommandEncoder {
    encoder.get_or_insert_with(|| {
        device.create_command_encoder(&iced::wgpu::CommandEncoderDescriptor {
            label: Some("tiled-source-mip-encoder"),
        })
    })
}

fn regen_tile_mipmaps(
    device: &Device,
    queue: &Queue,
    texture: &Texture,
    mip_count: u32,
    blit_pipeline: &RenderPipeline,
    blit_bgl: &BindGroupLayout,
    linear_sampler: &Sampler,
) {
    let mut encoder = device.create_command_encoder(&iced::wgpu::CommandEncoderDescriptor {
        label: Some("tiled-source-mip-encoder"),
    });
    gpu::generate_hw_mipmaps(
        &mut encoder,
        device,
        texture,
        mip_count,
        TextureFormat::Rgba8Unorm,
        blit_pipeline,
        blit_bgl,
        linear_sampler,
    );
    queue.submit([encoder.finish()]);
}

impl TiledSource {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        device: &Device,
        queue: &Queue,
        image: &ImageData,
        display_pass: &DisplayPass,
        trilinear_sampler: &Sampler,
        nearest_sampler: &Sampler,
        linear_sampler: &Sampler,
        mipmap_zoom_out: bool,
        blit_pipeline: &RenderPipeline,
        blit_bgl: &BindGroupLayout,
        tile_dim: Option<u32>,
    ) -> Result<Self, ViewError> {
        let image_pixels = image.pixels_snapshot();

        if image_pixels.len() < image.size_bytes() {
            return Err(ViewError::ImageDataMismatch {
                expected: image.size_bytes(),
                actual: image_pixels.len(),
            });
        }

        let limit = device.limits().max_texture_dimension_2d;
        let max_dim = tile_dim.map_or(limit, |d| d.clamp(1, limit));
        let cols = image.width.div_ceil(max_dim);
        let rows = image.height.div_ceil(max_dim);

        // Grows only for tiles narrower than the image; a one-tile image never
        // touches it, so reserving a whole tile up front would commit 256 MiB.
        let mut tile_pixels = Vec::new();
        // Each tile's upload is staged in host memory until it is submitted.
        // Submitting per tile and waiting one tile behind keeps that at about
        // two tiles, not a second copy of the whole image.
        let mut in_flight: Option<iced::wgpu::SubmissionIndex> = None;

        let mut tiles = Vec::with_capacity((cols * rows) as usize);

        for row in 0..rows {
            for col in 0..cols {
                let tx = col * max_dim;
                let ty = row * max_dim;
                let tw = (image.width - tx).min(max_dim);
                let th = (image.height - ty).min(max_dim);
                let label = format!("tile[{col},{row}]");

                let mip_count = if mipmap_zoom_out {
                    gpu::hw_mip_count(tw, th)
                } else {
                    1
                };

                let source_texture = gpu::texture_2d_mipmapped(
                    device,
                    tw,
                    th,
                    mip_count,
                    TextureFormat::Rgba8Unorm,
                    if mipmap_zoom_out {
                        TextureUsages::TEXTURE_BINDING
                            | TextureUsages::COPY_DST
                            | TextureUsages::COPY_SRC
                            | TextureUsages::RENDER_ATTACHMENT
                    } else {
                        TextureUsages::TEXTURE_BINDING
                            | TextureUsages::COPY_DST
                            | TextureUsages::COPY_SRC
                    },
                    Some(&format!("{label}:source")),
                );

                if let Some(index) = in_flight.take() {
                    let _ = device.poll(iced::wgpu::PollType::Wait {
                        submission_index: Some(index),
                        timeout: Some(UPLOAD_WAIT),
                    });
                }
                write_tile_texture(
                    queue,
                    &source_texture,
                    tx,
                    ty,
                    tw,
                    th,
                    image.width,
                    image_pixels.as_slice(),
                    &mut tile_pixels,
                );
                in_flight = Some(queue.submit(std::iter::empty()));

                if mipmap_zoom_out && mip_count > 1 {
                    regen_tile_mipmaps(
                        device,
                        queue,
                        &source_texture,
                        mip_count,
                        blit_pipeline,
                        blit_bgl,
                        linear_sampler,
                    );
                }

                let source_view = source_texture.create_view(&Default::default());

                let uniform_buffer = gpu::uniform_buffer::<DisplayUniforms>(
                    device,
                    Some(&format!("{label}:display-uniform")),
                );
                let zoom_out_bind_group = display_pass.create_bind_group(
                    device,
                    &uniform_buffer,
                    &source_view,
                    if mipmap_zoom_out {
                        trilinear_sampler
                    } else {
                        nearest_sampler
                    },
                    Some(&format!("{label}:zoom-out-bg")),
                );
                let nearest_bind_group = display_pass.create_bind_group(
                    device,
                    &uniform_buffer,
                    &source_view,
                    nearest_sampler,
                    Some(&format!("{label}:nearest-bg")),
                );
                let linear_bind_group = display_pass.create_bind_group(
                    device,
                    &uniform_buffer,
                    &source_view,
                    linear_sampler,
                    Some(&format!("{label}:linear-bg")),
                );

                tiles.push(Tile {
                    _source_texture: source_texture,
                    source_view,
                    uniform_buffer,
                    zoom_out_bind_group,
                    nearest_bind_group,
                    linear_bind_group,
                    last_ndc_rect: None,
                    last_transform: None,
                    last_doc_region: None,
                    proc_rect_uv: None,
                    proc_rect_px: None,
                    isec_px: None,
                    x: tx,
                    y: ty,
                    width: tw,
                    height: th,
                    mip_count,
                });
            }
        }

        Ok(TiledSource {
            tiles,
            image_id: image.id,
            full_width: image.width,
            full_height: image.height,
            physical_scale: 1.0,
            has_mipmaps: mipmap_zoom_out,
            mips_dirty: false,
        })
    }

    pub fn matches(&self, image: &ImageData, mipmap_zoom_out: bool) -> bool {
        self.full_width == image.width
            && self.full_height == image.height
            && self.has_mipmaps == mipmap_zoom_out
    }

    pub fn write_frame(
        &mut self,
        device: &Device,
        queue: &Queue,
        image: &ImageData,
        blit_pipeline: &RenderPipeline,
        blit_bgl: &BindGroupLayout,
        linear_sampler: &Sampler,
    ) -> Result<(), ViewError> {
        let image_pixels = image.pixels_snapshot();
        if image_pixels.len() < image.size_bytes() {
            return Err(ViewError::ImageDataMismatch {
                expected: image.size_bytes(),
                actual: image_pixels.len(),
            });
        }

        let full_width = self.full_width;
        let needs_mips = self.has_mipmaps && self.physical_scale < 1.0 - 1e-6;
        let mut scratch = Vec::new();
        let mut in_flight: Option<iced::wgpu::SubmissionIndex> = None;

        for tile in &self.tiles {
            if let Some(index) = in_flight.take() {
                let _ = device.poll(iced::wgpu::PollType::Wait {
                    submission_index: Some(index),
                    timeout: Some(UPLOAD_WAIT),
                });
            }
            write_tile_texture(
                queue,
                &tile._source_texture,
                tile.x,
                tile.y,
                tile.width,
                tile.height,
                full_width,
                image_pixels.as_slice(),
                &mut scratch,
            );
            in_flight = Some(queue.submit(std::iter::empty()));

            if needs_mips && tile.mip_count > 1 {
                regen_tile_mipmaps(
                    device,
                    queue,
                    &tile._source_texture,
                    tile.mip_count,
                    blit_pipeline,
                    blit_bgl,
                    linear_sampler,
                );
            }
        }

        self.mips_dirty = self.has_mipmaps && !needs_mips;
        self.image_id = image.id;
        Ok(())
    }

    pub fn regen_mipmaps(
        &mut self,
        device: &Device,
        queue: &Queue,
        blit_pipeline: &RenderPipeline,
        blit_bgl: &BindGroupLayout,
        linear_sampler: &Sampler,
    ) {
        let mut encoder: Option<CommandEncoder> = None;

        for tile in &self.tiles {
            if tile.mip_count > 1 {
                gpu::generate_hw_mipmaps(
                    mip_encoder(&mut encoder, device),
                    device,
                    &tile._source_texture,
                    tile.mip_count,
                    TextureFormat::Rgba8Unorm,
                    blit_pipeline,
                    blit_bgl,
                    linear_sampler,
                );
            }
        }

        if let Some(encoder) = encoder {
            queue.submit([encoder.finish()]);
        }

        self.mips_dirty = false;
    }
}
