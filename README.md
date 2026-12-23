<div align="center">
  <a href="https://github.com/fellery/bloom/releases/latest"><img src="assets/logo/banner.png" width="200" alt="bloom"></a>
  <br><br>
  <p><em>a hardware-accelerated media viewer built with Rust</em></p>

  ![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-0077aa?style=for-the-badge)
  ![License](https://img.shields.io/badge/license-GPL--3.0-0077aa?style=for-the-badge)
  [![Release](https://img.shields.io/github/v/release/fellery/bloom?style=for-the-badge&color=0077aa&label=release)](https://github.com/fellery/bloom/releases/latest)
</div>

<div align="center"><img src="docs/demo/camera.png" alt="bloom preview" width="800"></div>

---

## About

Bloom is a fast, lightweight media viewer with GPU-accelerated rendering and a wide range of supported formats, from everyday JPEGs to camera RAW, HDR, scientific formats, animation, and video. It also includes a set of light, non-destructive editing tools for quick adjustments. It is a viewer first and not a full editor, focused on doing the simple things well.

## Features

- **GPU rendering:** hardware-accelerated via [wgpu](https://wgpu.rs), with mipmaps and tiled textures for images beyond GPU limits
- **Broad format support:** dozens of image formats plus animation (GIF, APNG, WebP) and video (MP4, MOV, MKV, WebM, and more) with audio, scrubbing, and frame stepping
- **Non-destructive modifiers:** 26 stackable effects, from color correction (levels, exposure, vibrance, and more) to blur (Gaussian, motion), halftone, grain, pixel sort at any angle, and geometry (crop, resize, trim)
- **Draw and text tools:** paint freehand brush strokes and place text directly on the canvas
- **Export:** PNG, JPEG, or WebP for stills, GIF or APNG for animations, and MP4, MKV, or MOV for video, with every modifier applied
- **Gallery:** browse every image in a folder, and open files by drag and drop or clipboard paste
- **Info panel:** dimensions, EXIF, RGB histogram, and pixel color under the cursor
- **Themes:** 24, from bloom's own gray Bloom Dark and Bloom Light to Catppuccin, Tokyo Night, Nord, and Gruvbox
- **Customizable keybindings:** rebind any action in preferences

## Supported Formats

<table align="center">
  <thead>
    <tr><th>Format</th><th>Extension</th><th>Notes</th></tr>
  </thead>
  <tbody>
    <tr><td>Animated PNG</td><td><code>.apng</code></td><td>Animated</td></tr>
    <tr><td>Apple Icon</td><td><code>.icns</code></td><td>Largest available size</td></tr>
    <tr><td>BMP</td><td><code>.bmp</code></td><td></td></tr>
    <tr><td>DDS</td><td><code>.dds</code></td><td>BC1–BC7 and uncompressed</td></tr>
    <tr><td>DICOM</td><td><code>.dcm</code> <code>.dicom</code></td><td>Medical imaging, first frame</td></tr>
    <tr><td>EPS / PostScript</td><td><code>.eps</code> <code>.ps</code> <code>.epsf</code></td><td>Cropped to the bounding box; requires Ghostscript on PATH</td></tr>
    <tr><td>Farbfeld</td><td><code>.ff</code></td><td></td></tr>
    <tr><td>FITS</td><td><code>.fits</code> <code>.fit</code> <code>.fts</code> <code>.fits.fz</code></td><td>Astronomy imaging, including tile-compressed files; stretched linearly to grayscale</td></tr>
    <tr><td>GIF</td><td><code>.gif</code></td><td>Animated</td></tr>
    <tr><td>GIMP</td><td><code>.xcf</code></td><td>Visible layers composited with their offsets and opacity; blend modes are not applied</td></tr>
    <tr><td>HDR (Radiance)</td><td><code>.hdr</code></td><td>Tonemapped (Reinhard)</td></tr>
    <tr><td>HEIC / HEIF</td><td><code>.heic</code> <code>.heif</code></td><td>In default/<code>-heif</code> downloads; <code>--features heif</code> from source</td></tr>
    <tr><td>ICO</td><td><code>.ico</code></td><td>Largest available size</td></tr>
    <tr><td>JPEG</td><td><code>.jpg</code> <code>.jpeg</code></td><td>Turned upright by its EXIF orientation</td></tr>
    <tr><td>JPEG 2000</td><td><code>.jp2</code> <code>.j2k</code> <code>.j2c</code> <code>.jpx</code></td><td></td></tr>
    <tr><td>JPEG XL</td><td><code>.jxl</code></td><td></td></tr>
    <tr><td>Krita</td><td><code>.kra</code></td><td>Merged composite, no layers</td></tr>
    <tr><td>KTX2</td><td><code>.ktx2</code></td><td>UASTC and uncompressed 8-bit; BasisLZ (ETC1S) is not supported</td></tr>
    <tr><td>OpenEXR</td><td><code>.exr</code></td><td>Tonemapped (Reinhard)</td></tr>
    <tr><td>Photoshop</td><td><code>.psd</code> <code>.psb</code></td><td>Merged composite, no layers</td></tr>
    <tr><td>PNG</td><td><code>.png</code></td><td></td></tr>
    <tr><td>Portable bitmap</td><td><code>.pbm</code> <code>.pgm</code> <code>.ppm</code></td><td></td></tr>
    <tr><td>QOI</td><td><code>.qoi</code></td><td></td></tr>
    <tr><td>RAW</td><td><code>.ari</code> <code>.arw</code> <code>.cr2</code> <code>.cr3</code> <code>.crm</code> <code>.crw</code> <code>.dcr</code> <code>.dcs</code> <code>.dng</code> <code>.erf</code> <code>.fff</code> <code>.iiq</code> <code>.kdc</code> <code>.mef</code> <code>.mos</code> <code>.mrw</code> <code>.nef</code> <code>.nrw</code> <code>.orf</code> <code>.ori</code> <code>.pef</code> <code>.qtk</code> <code>.raf</code> <code>.raw</code> <code>.rwl</code> <code>.rw2</code> <code>.srw</code> <code>.x3f</code> <code>.3fr</code></td><td>Camera RAW, turned upright by its orientation; not all models supported</td></tr>
    <tr><td>SVG</td><td><code>.svg</code> <code>.svgz</code></td><td>Rasterized at native size</td></tr>
    <tr><td>TGA</td><td><code>.tga</code></td><td></td></tr>
    <tr><td>TIFF</td><td><code>.tif</code> <code>.tiff</code></td><td>No 64-bit float</td></tr>
    <tr><td>Video</td><td><code>.mp4</code> <code>.m4v</code> <code>.mov</code> <code>.mkv</code> <code>.webm</code> <code>.avi</code> <code>.mpg</code> <code>.mpeg</code> <code>.ts</code> <code>.m2ts</code> <code>.wmv</code> <code>.flv</code></td><td>Playback with audio; in the default download or <code>--features av</code> from source</td></tr>
    <tr><td>WebP</td><td><code>.webp</code></td><td>Static and animated</td></tr>
  </tbody>
</table>

## Download

Prebuilt [releases](https://github.com/fellery/bloom/releases/latest) come in three flavors per platform. Pick based on which formats you need:

| Download | Includes | Size |
| --- | --- | --- |
| `bloom-<platform>` | Everything, including HEIC/HEIF and video | Largest |
| `bloom-<platform>-heif` | Core formats + HEIC/HEIF, no video | Smaller |
| `bloom-<platform>-minimal` | Core formats only | Smallest |

Video is the bulk of the size (it bundles FFmpeg), so grab `-heif` or `-minimal` if you don't need it.

On Windows, `bloom-windows-x86_64-setup.exe` installs the full build for your account, with no administrator prompt, and adds bloom to "Open with". Installed copies update themselves from inside the app. The `.zip` downloads are portable and need no install.

Builds are published for Windows x86_64, Linux x86_64 and Apple Silicon macOS. Intel Macs are not covered yet, so those need a build from source.

## Build

> The feature flags below only matter when building from source. Prebuilt downloads above already include them.

```sh
cargo build --release
```

For HEIC/HEIF support, the `libheif-rs` bindings link against libheif. A helper script sets it up:

```sh
# macOS / Linux
./scripts/setup-heif.sh

# Windows (PowerShell): builds libheif via vcpkg into vendor/ and sets VCPKG_ROOT
./scripts/setup-heif.ps1

cargo build --release --features heif
```

On macOS the script installs libheif with Homebrew. On Linux it checks for libheif and tells you the package to install if it is missing:

```sh
sudo apt install libheif-dev   # Ubuntu/Debian
sudo dnf install libheif-devel # Fedora
sudo pacman -S libheif         # Arch
```

On Windows it clones vcpkg into `vendor/vcpkg`, builds libheif from source, and sets a persistent `VCPKG_ROOT`. Open a new terminal afterward so the environment changes take effect.

For video playback, the `ffmpeg-next` bindings link against FFmpeg. A helper script sets it up:

```sh
# macOS / Linux
./scripts/setup-av.sh

# Windows (PowerShell): downloads a prebuilt FFmpeg into vendor/ and sets FFMPEG_DIR
./scripts/setup-av.ps1

cargo build --release --features av
```

On macOS the script installs FFmpeg with Homebrew. On Linux it checks for the FFmpeg dev libraries and tells you the package to install if they are missing:

```sh
sudo apt install libavformat-dev libavfilter-dev libavdevice-dev libclang-dev   # Ubuntu/Debian
sudo dnf install ffmpeg-devel clang                                            # Fedora
sudo pacman -S ffmpeg clang                                                    # Arch
```

On Windows it fetches a prebuilt FFmpeg into `vendor/ffmpeg` and installs LLVM. Open a new terminal afterward so the environment changes take effect.

Requires a GPU with WebGPU support. On Windows, DX12 is used by default.

## Privacy

Bloom is entirely local. It has no telemetry or analytics and makes no network requests. Your files stay on your machine.
