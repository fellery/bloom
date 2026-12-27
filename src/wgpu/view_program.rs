//! The viewport widget: pan, zoom, cursor readout, and the staged buffer the
//! eyedropper samples.
//!
//! The staged buffer comes from cpu::render_full, which returns the chain's
//! output size, not the source size. Anything indexing it must use the output
//! dimensions while reporting coordinates in source pixels, since that is what
//! the user is pointing at.
//!
//! Crop is a chain stage, so the document the view lays out is simply the
//! chain's output and there is no display-time crop window at all. Keeping one
//! meant the crop was applied twice -- once by the chain, once by the shader
//! remapping uv into the window -- so the surviving strip was stretched across
//! the whole quad. crop_uv is now always the unit rect, and
//! a_cropped_document_keeps_its_shape_on_screen pins that.
//!
//! The exception is the crop tool: while it is open the view widens the crop
//! being edited, so the rect can be dragged back out over material the chain
//! would otherwise discard. Crops before it stay applied and crops after it
//! are widened too, so the screen shows exactly that crop's stage input, the
//! space its rect is stored in. Widening every crop instead showed the source
//! while a later crop's overlay measured against an earlier crop's output.
//! displayed_modifiers is that stack; effective_display_size and the renderer
//! both use it so the quad and the texture agree about the document.
//!
//! Everything that overlays the view -- the pixel grid, the overlays' uv --
//! therefore measures against effective_display_size, which starts at its own
//! origin. Only screen_to_image_coords needs to get back to *source* pixels,
//! and it undoes the chain's scale and offset separately: a resize scales the
//! picture, a crop moves its origin, and collapsing the two into one ratio
//! reads the wrong pixel.
//!
//! The histogram renders on a *bounded* source, not the document. Rendering
//! the whole document costs time proportional to its area and is paid on every
//! modifier change: 431 ms at 12000px, ~2.7 s at 30000px, felt directly as lag
//! while dragging a resize slider. The source is strided down to
//! HISTOGRAM_PRERENDER_PIXELS first, which keeps a wide margin over the sample
//! target so a downscale still has real neighbors to average and fine detail is
//! not aliased into a different distribution than the export produces.
//!
//! Shrinking the source changes what a stage means, so the chain is adjusted to
//! match: kernel parameters in absolute pixels are scaled by the same factor
//! (the identity the reduced-scale blur path already relies on), and a resize
//! in Pixels mode is rewritten as the equivalent percentage so it follows the
//! smaller source. Text, Drawing, and PixelSort are not expressible that way --
//! their rasters and scanlines are built from the document's own size -- so a
//! chain containing them renders at full size instead.
//!
//! Two modifier hashes, and the difference is load-bearing. hash_modifiers is
//! exact, because the staged-render and eyedropper caches hold buffers whose
//! dimensions come from the chain, so a collision hands back a wrong-sized
//! buffer. hash_modifiers_for_histogram is deliberately coarser and must mirror
//! what compute_subsampled_histogram renders: disabled modifiers skipped, and
//! every resize measured against the source, which is the space the upscale
//! clamp decides in. An upscale is clamped to 100% before rendering because it
//! interpolates between pixels already present and moves the distribution
//! little, while costing a full resample per slider tick; a downscale averages
//! neighbors and measurably narrows the distribution, so it is kept.
//!
//! The stack outlives the image it was built on. When the next one arrives,
//! each crop is rescaled by the share of its stage it covered, so the same
//! framing lands on a photo of another size; a locked ratio is then re-fitted,
//! since equal shares of a differently shaped image are a different shape.
//!
//! The view's orientation is a mirror followed by quarter turns. A flip on
//! screen is folded into that pair rather than stored as its own step: a
//! horizontal flip negates the turns and toggles the mirror, and a vertical one
//! is that plus a half turn. So every reader -- the quad, the tiles, export, the
//! loupe, the crop handles, arrow nudges -- handles one flag next to rotation.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use glam::{Mat4, Vec2, vec2, vec3, vec4};
use iced::{
    Event, Point, Rectangle,
    mouse::{self, Button, Cursor, Interaction},
    widget::{Action, shader::Program},
};
use rayon::prelude::*;

use crate::{
    app::Message,
    export::{ExportData, ExportFrame, ExportSource},
    modifiers::{
        Modifier, cpu,
        drawing_raster::{DrawingLayerCache, LayerView},
        kinds::{Resize, ResizeMode},
        plan::{ImageSpec, chain_output_spec, plan_modifiers, stage_inputs, stage_to_source},
        text_raster::TextRaster,
        tool_target,
    },
    wgpu::{
        media::animation::Animation,
        media::exif_data::ExifData,
        media::image_data::ImageData,
        passes::{checkerboard::CheckerboardUniforms, pixel_grid::PixelGridUniforms},
        scale::Scale,
        view_pipeline::DisplayUniforms,
        view_primitive::ViewPrimitive,
    },
};

pub(crate) type Histogram = ([u32; 256], [u32; 256], [u32; 256]);

const HISTOGRAM_TARGET_SAMPLES: usize = 250_000;

const SCALE_COOLDOWN: Duration = Duration::from_millis(30);
const DOUBLE_CLICK_TIME: Duration = Duration::from_millis(400);
const DOUBLE_CLICK_SLOP: f32 = 4.0;

pub struct ViewProgramState {
    pub drag: ViewDragState,
    pub last_scale: Option<Instant>,
    pub last_click: Option<(Instant, Point)>,
}

impl Default for ViewProgramState {
    fn default() -> Self {
        Self {
            drag: ViewDragState::Idle,
            last_scale: None,
            last_click: None,
        }
    }
}

fn is_double_click(last: &mut Option<(Instant, Point)>, now: Instant, pos: Point) -> bool {
    let double = last.is_some_and(|(t, p)| {
        now.duration_since(t) <= DOUBLE_CLICK_TIME && p.distance(pos) <= DOUBLE_CLICK_SLOP
    });
    *last = if double { None } else { Some((now, pos)) };
    double
}

#[derive(Default)]
pub enum ViewDragState {
    #[default]
    Idle,
    Panning(Point, Button),
}

pub(crate) fn wheel_scale_msg(
    last_scale: &mut Option<Instant>,
    delta: &mouse::ScrollDelta,
    pos: Vec2,
) -> Option<Message> {
    let scale_msg = |y: f32| {
        if y > 0.0 {
            Message::ScaleUp(pos)
        } else {
            Message::ScaleDown(pos)
        }
    };
    match delta {
        mouse::ScrollDelta::Lines { y, .. } if *y != 0.0 => {
            *last_scale = None;
            Some(scale_msg(*y))
        }
        mouse::ScrollDelta::Pixels { y, .. } if *y != 0.0 => {
            let now = Instant::now();
            if last_scale.is_none_or(|t| now.duration_since(t) >= SCALE_COOLDOWN) {
                *last_scale = Some(now);
                Some(scale_msg(*y))
            } else {
                None
            }
        }
        _ => None,
    }
}

#[derive(Clone)]
pub struct ViewProgram {
    offset: Vec2,
    image_size: Vec2,
    /// The size the crops are measured in while no image is open, kept across
    /// clear_media so the next image does not reset them to the whole frame.
    cleared_size: Option<(u32, u32)>,
    /// Counts the media opened, so a new one is told from a new frame.
    media: u64,
    scale: Scale,
    pixel_ratio: f32,
    fit_enlarges: bool,
    fit_active: bool,
    bounds: Rectangle,
    image: Option<Arc<ImageData>>,
    animation: Option<Animation>,
    pub show_checkerboard: bool,
    pub checker_uniforms: CheckerboardUniforms,
    pub show_pixel_grid: bool,
    pub mipmap_zoom_out: bool,
    pub smooth_zoom_in: bool,
    pub loop_animations: bool,
    animation_speed: f64,
    uploaded_mipmap_zoom_out: bool,
    cursor_image_pos: Option<Vec2>,
    panning: bool,
    rotation: u8,
    mirrored: bool,
    pub modifiers: Arc<Vec<Modifier>>,
    pub crop_tool_active: bool,
    pub crop_ratio: crate::modifiers::kinds::CropRatio,
    show_original: bool,
    pub selected_modifier: Option<usize>,
    dirty: Arc<std::sync::atomic::AtomicBool>,
    pre_clear_gpu: Arc<std::sync::atomic::AtomicBool>,
    reprocess_pending: Arc<std::sync::atomic::AtomicBool>,
    raster_cache: Arc<std::sync::Mutex<Option<RasterCache>>>,
    eyedropper_cache: Arc<std::sync::Mutex<Option<EyedropperCache>>>,
    staged_cache: Arc<std::sync::Mutex<Option<StagedCache>>>,
}

struct RasterCache {
    text_key: u64,
    w: u32,
    h: u32,
    text: Vec<Option<TextRaster>>,
    drawing: Vec<Option<DrawingLayerCache>>,
}

struct StagedCache {
    key: u64,
    w: u32,
    h: u32,
    pixels: Vec<u8>,
}

struct EyedropperCache {
    key: u64,
    info: Option<(u32, u32, Vec2, [u8; 4])>,
    pixels: std::collections::HashMap<u32, Vec<u8>>,
}

impl Default for ViewProgram {
    fn default() -> Self {
        Self {
            offset: Vec2::ZERO,
            image_size: Vec2::ZERO,
            cleared_size: None,
            media: 0,
            scale: Scale::default(),
            pixel_ratio: 1.0,
            fit_enlarges: false,
            fit_active: true,
            bounds: Rectangle::default(),
            image: None,
            animation: None,
            show_checkerboard: false,
            checker_uniforms: CheckerboardUniforms {
                color_a: [0.8, 0.8, 0.8, 1.0],
                color_b: [0.6, 0.6, 0.6, 1.0],
                tile_size: 12.0,
                _pad: [0.0; 3],
            },
            show_pixel_grid: false,
            cursor_image_pos: None,
            panning: false,
            rotation: 0,
            mirrored: false,
            mipmap_zoom_out: true,
            smooth_zoom_in: false,
            loop_animations: true,
            animation_speed: 1.0,
            uploaded_mipmap_zoom_out: true,
            modifiers: Arc::new(Vec::new()),
            crop_tool_active: false,
            crop_ratio: crate::modifiers::kinds::CropRatio::Free,
            show_original: false,
            selected_modifier: None,
            dirty: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            pre_clear_gpu: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reprocess_pending: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            raster_cache: Arc::new(std::sync::Mutex::new(None)),
            eyedropper_cache: Arc::new(std::sync::Mutex::new(None)),
            staged_cache: Arc::new(std::sync::Mutex::new(None)),
        }
    }
}

impl ViewProgram {
    pub fn mark_dirty(&self) {
        self.dirty.store(true, std::sync::atomic::Ordering::Release);
    }

    pub fn reprocess_pending(&self) -> bool {
        self.reprocess_pending
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn modifiers_mut(&mut self) -> &mut Vec<Modifier> {
        Arc::make_mut(&mut self.modifiers)
    }

    fn crop_fractions(&self) -> Vec<Option<[f32; 4]>> {
        match self.image_size().or(self.cleared_size) {
            Some((w, h)) => crop_fractions_of(&self.modifiers, ImageSpec::new(w, h)),
            None => vec![None; self.modifiers.len()],
        }
    }

    /// Replaces the stack with one built on an image of `source` size, keeping
    /// each crop's framing rather than its pixel rect.
    pub fn paste_stack(&mut self, stack: Vec<Modifier>, source: (u32, u32)) {
        let framing = crop_fractions_of(&stack, ImageSpec::new(source.0, source.1));
        self.modifiers = Arc::new(stack);
        if self.image_size().is_none() {
            self.cleared_size = Some(source);
        }
        self.reframe_crops(&framing);
        self.mark_dirty();
    }

    fn reframe_crops(&mut self, fractions: &[Option<[f32; 4]>]) {
        for i in 0..self.modifiers.len() {
            if self.modifiers[i].kind.as_crop().is_none() {
                continue;
            }
            let Some((w, h)) = self.stage_input_size(i) else {
                continue;
            };
            let (w, h) = (w as f32, h as f32);
            let [fx, fy, fw, fh] = fractions
                .get(i)
                .copied()
                .flatten()
                .unwrap_or([0.0, 0.0, 1.0, 1.0]);
            let x = (fx * w).round().clamp(0.0, (w - 1.0).max(0.0));
            let y = (fy * h).round().clamp(0.0, (h - 1.0).max(0.0));
            let mut rect = [
                x,
                y,
                (fw * w).round().clamp(1.0, w - x),
                (fh * h).round().clamp(1.0, h - y),
            ];
            if let Some(a) = self.crop_aspect(i) {
                rect = crate::modifiers::kinds::fit_aspect(rect, a, w, h);
            }
            if let Some(crop) = self.modifiers_mut()[i].kind.as_crop_mut() {
                [crop.x, crop.y, crop.width, crop.height] = rect;
            }
        }
    }

    pub fn set_bounds(&mut self, bounds: Rectangle) {
        self.bounds = bounds;
        if self.fit_active {
            self.fit();
        }
        self.clamp_offset();
    }

    pub fn window_to_viewer(&self, pos: Vec2) -> Option<Vec2> {
        let b = self.bounds;
        let local = pos - vec2(b.x, b.y);
        (local.x >= 0.0 && local.y >= 0.0 && local.x < b.width && local.y < b.height)
            .then_some(local)
    }

    pub fn viewport_center(&self) -> Vec2 {
        vec2(self.bounds.width * 0.5, self.bounds.height * 0.5)
    }

    pub fn fit(&mut self) {
        self.fit_active = true;
        if self.image_size == Vec2::ZERO {
            return;
        }
        let mut zoom = self.fit_scale() * self.pixel_ratio;
        if !self.fit_enlarges {
            zoom = zoom.min(1.0);
        }
        self.scale.custom(zoom);
        self.offset = Vec2::ZERO;
    }

    fn view_scale(&self) -> f32 {
        self.scale.value() / self.pixel_ratio
    }

    pub fn set_pixel_ratio(&mut self, ratio: f32) {
        if !ratio.is_finite() || ratio <= 0.0 || (ratio - self.pixel_ratio).abs() < 1e-6 {
            return;
        }
        let logical = self.view_scale();
        self.pixel_ratio = ratio;
        if self.fit_active {
            self.fit();
        } else {
            self.scale.custom(logical * ratio);
        }
    }

    pub fn toggle_full_size(&mut self, cursor: Vec2) {
        if self.fit_active && (self.zoom() - 1.0).abs() > 1e-4 {
            self.set_scale(1.0, cursor);
        } else {
            self.fit();
        }
    }

    pub fn set_fit_enlarges(&mut self, enlarges: bool) {
        self.fit_enlarges = enlarges;
        if self.fit_active {
            self.fit();
        }
    }

    fn fit_scale(&self) -> f32 {
        let eff = self.effective_display_size();
        let (fw, fh) = if self.rotation.is_multiple_of(2) {
            (eff.x, eff.y)
        } else {
            (eff.y, eff.x)
        };
        (self.bounds.width / fw).min(self.bounds.height / fh)
    }

    pub fn set_base_rotation(&mut self, quarter_turns: u8) {
        self.rotation = quarter_turns % 4;
        self.mirrored = false;
        self.fit();
    }

    pub fn flip_horizontal(&mut self) {
        self.rotation = (4 - self.rotation) % 4;
        self.mirrored = !self.mirrored;
        self.after_rotate(vec2(-self.offset.x, self.offset.y));
    }

    pub fn flip_vertical(&mut self) {
        self.rotation = (6 - self.rotation) % 4;
        self.mirrored = !self.mirrored;
        self.after_rotate(vec2(self.offset.x, -self.offset.y));
    }

    pub fn mirrored(&self) -> bool {
        self.mirrored
    }

    /// Maps an offset on screen, in whole pixels, to the document offset it
    /// covers: undoes the quarter turns, then the mirror.
    pub fn screen_offset_to_doc(&self, dx: i64, dy: i64) -> (i64, i64) {
        let (x, y) = match self.rotation % 4 {
            0 => (dx, dy),
            1 => (dy, -dx),
            2 => (-dx, -dy),
            _ => (-dy, dx),
        };
        if self.mirrored { (-x, y) } else { (x, y) }
    }

    pub fn rotate(&mut self) {
        self.rotation = (self.rotation + 1) % 4;
        self.after_rotate(vec2(self.offset.y, -self.offset.x));
    }

    pub fn rotate_ccw(&mut self) {
        self.rotation = (self.rotation + 3) % 4;
        self.after_rotate(vec2(-self.offset.y, self.offset.x));
    }

    fn after_rotate(&mut self, offset: Vec2) {
        if self.fit_active {
            self.fit();
        } else {
            self.offset = offset;
            self.clamp_offset();
        }
    }

    pub fn pan(&mut self, delta: Vec2) {
        self.fit_active = false;
        self.offset += 2.0 * delta / self.view_scale();
        self.clamp_offset();
    }

    pub fn scale_up(&mut self, cursor: Vec2) {
        self.fit_active = false;
        let prev = self.scale.up();
        self.scale_offset(cursor, prev);
        self.clamp_offset();
    }

    pub fn scale_down(&mut self, cursor: Vec2) {
        self.fit_active = false;
        let prev = self.scale.down();
        self.scale_offset(cursor, prev);
        self.clamp_offset();
    }

    pub fn set_scale(&mut self, scale: f32, cursor: Vec2) {
        self.fit_active = false;
        let prev = self.scale.value();
        self.scale.custom(scale);
        self.scale_offset(cursor, prev);
        self.clamp_offset();
    }

    fn scale_offset(&mut self, cursor: Vec2, prev: f32) {
        let viewport = vec2(self.bounds.width, self.bounds.height);
        let ndc = vec2(
            (cursor.x / viewport.x) * 2.0 - 1.0,
            1.0 - (cursor.y / viewport.y) * 2.0,
        );
        let factor = self.pixel_ratio * ((1.0 / self.scale.value()) - (1.0 / prev));
        self.offset += viewport * ndc * factor;
    }

    fn clamp_offset(&mut self) {
        let eff = self.effective_display_size();
        let size = if self.rotation.is_multiple_of(2) {
            eff
        } else {
            vec2(eff.y, eff.x)
        };
        self.offset = self.offset.clamp(-size, size);
    }

    fn build_transform(&self, viewport: Vec2) -> Mat4 {
        let s = self.view_scale();
        let aspect = self.aspect(viewport);
        let pan_ndc = self.offset / viewport;
        let angle = -(self.rotation as f32) * std::f32::consts::FRAC_PI_2;
        Mat4::from_scale(vec3(s, s, 1.0))
            * Mat4::from_translation(vec3(pan_ndc.x, pan_ndc.y, 0.0))
            * Mat4::from_rotation_z(angle)
            * Mat4::from_scale(vec3(if self.mirrored { -1.0 } else { 1.0 }, 1.0, 1.0))
            * Mat4::from_scale(vec3(aspect.x, aspect.y, 1.0))
    }

    fn grid_uniforms(&self, bounds: Rectangle) -> Option<PixelGridUniforms> {
        let viewport = vec2(bounds.width, bounds.height);
        if !self.show_pixel_grid
            || self.image_size == Vec2::ZERO
            || viewport.x < 1.0
            || viewport.y < 1.0
        {
            return None;
        }
        let eff = self.effective_display_size();
        let to_pixels = Mat4::from_translation(vec3(0.5 * eff.x, 0.5 * eff.y, 0.0))
            * Mat4::from_scale(vec3(0.5 * eff.x, -0.5 * eff.y, 1.0));
        let screen_to_img = to_pixels * self.build_transform(viewport).inverse();
        Some(PixelGridUniforms {
            screen_to_img,
            viewport: [bounds.x, bounds.y, viewport.x, viewport.y],
            bounds_img: [0.0, 0.0, eff.x, eff.y],
        })
    }

    fn aspect(&self, viewport: Vec2) -> Vec2 {
        let eff = self.effective_display_size();
        if self.rotation.is_multiple_of(2) {
            eff / viewport
        } else {
            vec2(eff.x / viewport.y, eff.y / viewport.x)
        }
    }

    pub fn set_image(&mut self, data: ImageData) {
        self.set_display_image(Arc::new(data));
    }

    fn set_display_image(&mut self, data: Arc<ImageData>) {
        let framing = self.crop_fractions();
        self.cleared_size = None;
        self.media += 1;
        self.image_size = vec2(data.width as f32, data.height as f32);
        self.image = Some(data);
        self.animation = None;
        self.cursor_image_pos = Some(self.image_size / 2.0);
        self.panning = false;
        self.rotation = 0;
        self.mirrored = false;
        self.uploaded_mipmap_zoom_out = self.mipmap_zoom_out;
        self.reframe_crops(&framing);
    }

    #[cfg(feature = "av")]
    pub fn set_video_frame(&mut self, data: Arc<ImageData>, first: bool) {
        if first {
            self.set_display_image(data);
        } else {
            self.image = Some(data);
        }
    }

    pub fn current_image(&self) -> Option<Arc<ImageData>> {
        self.image.clone()
    }

    pub fn exif(&self) -> Option<&ExifData> {
        self.image.as_deref().map(|d| &d.exif)
    }

    pub fn bit_depth(&self) -> Option<u8> {
        self.image.as_deref().map(|d| d.bit_depth)
    }

    pub fn color_space(&self) -> Option<&str> {
        self.image.as_deref().and_then(|d| {
            d.color_space
                .map(|s| s as &str)
                .or(d.exif.color_space.as_deref())
        })
    }

    pub fn set_animation(&mut self, mut anim: Animation) {
        anim.set_looping(self.loop_animations);
        anim.set_speed(self.animation_speed);
        let first = Arc::clone(anim.current_image());
        let framing = self.crop_fractions();
        self.cleared_size = None;
        self.media += 1;
        self.image_size = vec2(first.width as f32, first.height as f32);
        self.image = Some(first);
        self.animation = Some(anim);
        self.cursor_image_pos = Some(self.image_size / 2.0);
        self.panning = false;
        self.rotation = 0;
        self.mirrored = false;
        self.uploaded_mipmap_zoom_out = self.mipmap_zoom_out;
        self.reframe_crops(&framing);
    }

    pub fn set_cursor_pos(&mut self, pos: Option<Vec2>) {
        if !self.panning
            && let Some(new_pos) = pos
                .and_then(|p| self.screen_to_image_coords(p))
                .filter(|p| self.in_document(*p))
        {
            self.cursor_image_pos = Some(new_pos);
        }
    }

    /// Whether a source point is on the document as shown: inside the source,
    /// and inside every crop unless the original is shown.
    fn in_document(&self, p: Vec2) -> bool {
        let modifiers = self.displayed_modifiers();
        if !(p.cmpge(Vec2::ZERO).all() && p.cmplt(self.image_size).all()) {
            return false;
        }
        if !self.readout_uses_modifiers() {
            return true;
        }
        let (w, h) = (self.image_size.x as u32, self.image_size.y as u32);
        let out = chain_output_spec(ImageSpec::new(w, h), &plan_modifiers(&modifiers));
        let (dx, dy) = self.source_to_doc(p.x.floor() as f64, p.y.floor() as f64);
        let (dx, dy) = (dx.floor(), dy.floor());
        dx >= 0.0 && dy >= 0.0 && dx < out.w as f64 && dy < out.h as f64
    }

    /// The readout follows what is on screen: the original while that is shown,
    /// and the uncropped picture while the crop tool is open.
    fn readout_uses_modifiers(&self) -> bool {
        self.displayed_modifiers()
            .iter()
            .any(|m| m.has_visible_effect())
    }

    /// The displayed color under a point of the viewport, or None off the image.
    pub fn color_at(&self, screen: Vec2) -> Option<[u8; 4]> {
        let img = self.screen_to_image_coords(screen)?;
        if !self.in_document(img) {
            return None;
        }
        self.sample_source_pixel(img.x as u32, img.y as u32)
    }

    fn sample_source_pixel(&self, px: u32, py: u32) -> Option<[u8; 4]> {
        if self.readout_uses_modifiers() {
            self.with_rasters(
                self.image_size.x as u32,
                self.image_size.y as u32,
                |text, drawing| self.sample_pixel(text, drawing, px, py),
            )
        } else {
            let image = self.image.as_ref()?;
            let idx = (py as usize * image.width as usize + px as usize) * 4;
            let pixels = image.pixels_snapshot();
            let p = pixels.get(idx..idx + 4)?;
            Some([p[0], p[1], p[2], p[3]])
        }
    }

    pub fn set_cursor_from_window(&mut self, window_pos: Vec2) {
        let local = window_pos - vec2(self.bounds.x, self.bounds.y);
        self.set_cursor_pos(Some(local));
    }

    pub fn set_panning(&mut self, panning: bool) {
        self.panning = panning;
    }

    pub fn seek_animation(&mut self, index: usize) {
        if let Some(ref mut anim) = self.animation {
            self.image = Some(anim.seek(index));
        }
    }

    pub fn resume_animation(&mut self) {
        if let Some(ref mut anim) = self.animation {
            anim.resume();
        }
    }

    pub fn tick_animation(&mut self, now: Instant) {
        if let Some(ref mut anim) = self.animation
            && let Some(frame) = anim.tick(now)
        {
            self.image = Some(frame);
        }
    }

    pub fn set_animation_speed(&mut self, speed: f64) {
        self.animation_speed = speed;
        if let Some(ref mut anim) = self.animation {
            anim.set_speed(speed);
        }
    }

    pub fn set_loop_animations(&mut self, looping: bool) {
        self.loop_animations = looping;
        if let Some(ref mut anim) = self.animation {
            anim.set_looping(looping);
        }
    }

    pub fn animation_ended(&self) -> bool {
        self.animation.as_ref().is_some_and(Animation::ended)
    }

    pub fn time_until_next_frame(&self) -> Option<Duration> {
        self.animation.as_ref().map(|a| a.time_until_next_frame())
    }

    pub fn scale(&self) -> f32 {
        self.view_scale()
    }

    pub fn zoom(&self) -> f32 {
        self.scale.value()
    }

    pub fn fit_active(&self) -> bool {
        self.fit_active
    }

    pub fn set_fit_active(&mut self, active: bool) {
        self.fit_active = active;
    }

    pub fn rotation(&self) -> u8 {
        self.rotation
    }

    pub fn image_size(&self) -> Option<(u32, u32)> {
        if self.image_size == Vec2::ZERO {
            return None;
        }
        Some((self.image_size.x as u32, self.image_size.y as u32))
    }

    pub fn document_size(&self) -> Option<(u32, u32)> {
        let (w, h) = self.image_size()?;
        let out = chain_output_spec(ImageSpec::new(w, h), &plan_modifiers(&self.modifiers));
        Some((out.w, out.h))
    }

    pub fn stage_input_size(&self, index: usize) -> Option<(u32, u32)> {
        let (w, h) = self.image_size()?;
        let src = ImageSpec::new(w, h);
        if index == self.modifiers.len() {
            let out = chain_output_spec(src, &plan_modifiers(&self.modifiers));
            return Some((out.w, out.h));
        }
        let s = stage_inputs(src, &self.modifiers).get(index).copied()?;
        Some((s.w, s.h))
    }

    pub fn crop_overlay_bounds(&self, crop_idx: usize) -> Option<(f32, f32)> {
        self.stage_input_size(crop_idx)
            .map(|(w, h)| (w as f32, h as f32))
    }

    pub fn crop_aspect(&self, crop_idx: usize) -> Option<f32> {
        let (w, h) = self.stage_input_size(crop_idx)?;
        self.crop_ratio
            .aspect(w as f32, h as f32, self.rotation % 2 == 1)
    }

    pub fn crop_overlay_rect(&self, crop_idx: usize) -> Option<(f32, f32, f32, f32)> {
        let crop = self.modifiers.get(crop_idx)?.kind.as_crop()?;
        let (w, h) = self.stage_input_size(crop_idx)?;
        Some(crop.rect_in(ImageSpec::new(w, h)))
    }

    pub fn active_trim(&self, duration: Duration) -> Option<(Duration, Duration)> {
        let trim = self
            .modifiers
            .iter()
            .find_map(|m| m.enabled.then(|| m.kind.as_trim()).flatten())?;
        (!trim.is_full()).then(|| trim.resolve(duration))
    }

    pub fn crop_edit_target(&self) -> Option<usize> {
        if !self.crop_tool_active {
            return None;
        }
        tool_target(&self.modifiers, self.selected_modifier, |m| {
            m.enabled && m.kind.as_crop().is_some()
        })
    }

    pub fn show_original(&self) -> bool {
        self.show_original
    }

    pub fn set_show_original(&mut self, on: bool) {
        if self.show_original == on {
            return;
        }
        self.show_original = on;
        self.mark_dirty();
        if self.fit_active {
            self.fit();
        }
        self.clamp_offset();
    }

    fn displayed_modifiers(&self) -> Arc<Vec<Modifier>> {
        if self.show_original {
            return Arc::new(Vec::new());
        }
        match self.crop_edit_target() {
            Some(from) => Arc::new(Self::widen_crops_from(&self.modifiers, from)),
            None => self.modifiers.clone(),
        }
    }

    pub fn effective_display_size(&self) -> Vec2 {
        if self.image_size == Vec2::ZERO {
            return self.image_size;
        }
        let out = chain_output_spec(
            ImageSpec::new(self.image_size.x as u32, self.image_size.y as u32),
            &plan_modifiers(&self.displayed_modifiers()),
        );
        vec2(out.w as f32, out.h as f32)
    }

    fn widen_crops_from(modifiers: &[Modifier], from: usize) -> Vec<Modifier> {
        modifiers
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let mut m = m.clone();
                if i >= from
                    && let Some(c) = m.kind.as_crop_mut()
                {
                    *c = crate::modifiers::kinds::Crop::default();
                }
                m
            })
            .collect()
    }

    pub fn animation_info(&self) -> Option<(usize, usize)> {
        self.animation
            .as_ref()
            .map(|a| (a.current_index(), a.frame_count()))
    }

    pub fn animation_duration(&self) -> Option<Duration> {
        self.animation.as_ref().map(|a| a.total_duration())
    }

    pub fn animation_delays(&self) -> impl Iterator<Item = Duration> + '_ {
        self.animation
            .iter()
            .flat_map(|a| a.frames().iter().map(|f| f.delay))
    }

    pub fn animation_timestamp(&self) -> Option<Duration> {
        self.animation.as_ref().map(|a| a.current_timestamp())
    }

    pub fn decoded_size_bytes(&self) -> Option<usize> {
        self.image.as_ref().map(|img| img.size_bytes())
    }

    pub fn vram_usage_bytes(&self) -> Option<usize> {
        let base = self.decoded_size_bytes()?;
        Some(if self.uploaded_mipmap_zoom_out {
            base * 4 / 3
        } else {
            base
        })
    }

    pub fn screen_to_image_uv(&self, screen_pos: Vec2) -> Option<Vec2> {
        let viewport = vec2(self.bounds.width, self.bounds.height);
        if self.image_size == Vec2::ZERO || viewport.x < 1.0 || viewport.y < 1.0 {
            return None;
        }
        let screen_ndc = vec2(
            (screen_pos.x / viewport.x) * 2.0 - 1.0,
            1.0 - (screen_pos.y / viewport.y) * 2.0,
        );
        let img_ndc = (self.build_transform(viewport).inverse()
            * vec4(screen_ndc.x, screen_ndc.y, 0.0, 1.0))
        .truncate()
        .truncate();
        Some(vec2((img_ndc.x + 1.0) * 0.5, (1.0 - img_ndc.y) * 0.5))
    }

    pub fn image_uv_to_screen(&self, uv: Vec2) -> Option<Vec2> {
        let viewport = vec2(self.bounds.width, self.bounds.height);
        if self.image_size == Vec2::ZERO || viewport.x < 1.0 || viewport.y < 1.0 {
            return None;
        }
        let img_ndc = vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
        let screen_ndc = self.build_transform(viewport) * img_ndc;
        Some(vec2(
            (screen_ndc.x + 1.0) * 0.5 * viewport.x,
            (1.0 - screen_ndc.y) * 0.5 * viewport.y,
        ))
    }

    fn stage_to_source_px(&self, idx: usize) -> Option<(Vec2, Vec2, Vec2)> {
        let (w, h) = self.stage_input_size(idx)?;
        let src = ImageSpec::new(self.image_size.x as u32, self.image_size.y as u32);
        let prefix = &self.modifiers[..idx.min(self.modifiers.len())];
        let ((sx, sy), (ox, oy)) = stage_to_source(src, prefix);
        Some((vec2(w as f32, h as f32), vec2(sx, sy), vec2(ox, oy)))
    }

    pub fn screen_to_stage_uv(&self, idx: usize, screen_pos: Vec2) -> Option<Vec2> {
        let (stage, scale, origin) = self.stage_to_source_px(idx)?;
        let src = self.screen_to_image_coords(screen_pos)?;
        Some((src - origin) / scale / stage)
    }

    pub fn stage_uv_to_screen(&self, idx: usize, uv: Vec2) -> Option<Vec2> {
        let (stage, scale, origin) = self.stage_to_source_px(idx)?;
        let src = origin + uv * stage * scale;
        let (doc_scale, doc_origin) = self.doc_to_source();
        let doc = self.effective_display_size();
        if doc.x <= 0.0 || doc.y <= 0.0 {
            return None;
        }
        self.image_uv_to_screen((src - doc_origin) / doc_scale / doc)
    }

    pub fn stage_length_on_screen(&self, idx: usize, uv: Vec2, len: f32) -> Option<f32> {
        let (w, _) = self.stage_input_size(idx)?;
        let a = self.stage_uv_to_screen(idx, uv)?;
        let b = self.stage_uv_to_screen(idx, uv + vec2(len / w as f32, 0.0))?;
        Some((b - a).length())
    }

    fn screen_to_image_coords(&self, screen_pos: Vec2) -> Option<Vec2> {
        let viewport = vec2(self.bounds.width, self.bounds.height);
        if self.image_size == Vec2::ZERO || viewport.x < 1.0 || viewport.y < 1.0 {
            return None;
        }
        let screen_ndc = vec2(
            (screen_pos.x / viewport.x) * 2.0 - 1.0,
            1.0 - (screen_pos.y / viewport.y) * 2.0,
        );
        let img_ndc = (self.build_transform(viewport).inverse()
            * vec4(screen_ndc.x, screen_ndc.y, 0.0, 1.0))
        .truncate()
        .truncate();
        let eff = self.effective_display_size();
        let local_px = (img_ndc + 1.0) * 0.5 * vec2(eff.x, -eff.y) + vec2(0.0, eff.y);
        if eff == Vec2::ZERO {
            return Some(local_px);
        }
        let (scale, origin) = self.doc_to_source();
        Some(local_px * scale + origin)
    }

    fn doc_to_source(&self) -> (Vec2, Vec2) {
        let mut cur = ImageSpec::new(self.image_size.x as u32, self.image_size.y as u32);
        let mut scale = Vec2::ONE;
        let mut origin = Vec2::ZERO;
        for m in self.displayed_modifiers().iter() {
            if !m.has_visible_effect() {
                continue;
            }
            if let Some(c) = m.kind.as_crop() {
                let (x, y, _, _) = c.rect_in(cur);
                origin += vec2(x, y) * scale;
                cur = m.kind.output_spec(cur);
                continue;
            }
            let out = m.kind.output_spec(cur);
            if out != cur && cur.w > 0 && cur.h > 0 {
                scale *= vec2(cur.w as f32 / out.w as f32, cur.h as f32 / out.h as f32);
            }
            cur = out;
        }
        (scale, origin)
    }

    fn source_to_doc(&self, x: f64, y: f64) -> (f64, f64) {
        let modifiers = self.displayed_modifiers();
        let mut cur = ImageSpec::new(self.image_size.x as u32, self.image_size.y as u32);
        let (mut x, mut y) = (x, y);
        for m in modifiers.iter() {
            if !m.has_visible_effect() {
                continue;
            }
            if let Some(c) = m.kind.as_crop() {
                let (cx, cy, _, _) = c.rect_in(cur);
                x -= cx as f64;
                y -= cy as f64;
                cur = m.kind.output_spec(cur);
                continue;
            }
            let out = m.kind.output_spec(cur);
            if out != cur && cur.w > 0 && cur.h > 0 {
                x = x * out.w as f64 / cur.w as f64;
                y = y * out.h as f64 / cur.h as f64;
            }
            cur = out;
        }
        (x, y)
    }

    fn cursor_doc_pixel(&self, cx: i64, cy: i64) -> (i64, i64) {
        let (x, y) = self.source_to_doc(cx as f64, cy as f64);
        (x.floor() as i64, y.floor() as i64)
    }

    fn doc_region(&self) -> [f32; 4] {
        let src = self.image_size;
        if src == Vec2::ZERO {
            return [0.0, 0.0, 1.0, 1.0];
        }
        let (scale, origin) = self.doc_to_source();
        let doc = self.effective_display_size();
        let far = origin + doc * scale;
        [
            origin.x.clamp(0.0, src.x),
            origin.y.clamp(0.0, src.y),
            far.x.clamp(0.0, src.x),
            far.y.clamp(0.0, src.y),
        ]
    }

    fn with_rasters<R>(
        &self,
        img_w: u32,
        img_h: u32,
        f: impl FnOnce(&[Option<TextRaster>], &[Option<LayerView<'_>>]) -> R,
    ) -> R {
        let modifiers = self.displayed_modifiers();
        use crate::modifiers::ModifierKind;

        let inputs = stage_inputs(ImageSpec::new(img_w, img_h), &modifiers);
        let text_key = hash_text_modifiers(&modifiers, &inputs);
        let mut cache = self.raster_cache.lock().unwrap_or_else(|e| e.into_inner());
        let stale = cache
            .as_ref()
            .map(|c| (c.text_key, c.w, c.h) != (text_key, img_w, img_h))
            .unwrap_or(true);
        if stale {
            let drawing = cache
                .take()
                .filter(|c| (c.w, c.h) == (img_w, img_h))
                .map(|c| c.drawing)
                .unwrap_or_default();
            *cache = Some(RasterCache {
                text_key,
                w: img_w,
                h: img_h,
                text: crate::modifiers::text_raster::build_layers(&modifiers, img_w, img_h),
                drawing,
            });
        }
        let c = cache.as_mut().unwrap();
        if c.drawing.len() != modifiers.len() {
            c.drawing.clear();
            c.drawing.resize_with(modifiers.len(), || None);
        }
        for (i, m) in modifiers.iter().enumerate() {
            match &m.kind {
                ModifierKind::Drawing(d) if m.has_visible_effect() => {
                    let stage = inputs[i];
                    if !c.drawing[i]
                        .as_ref()
                        .is_some_and(|k| k.is_for(stage.w, stage.h))
                    {
                        c.drawing[i] = Some(DrawingLayerCache::new(stage.w, stage.h));
                    }
                    let _ = c.drawing[i].as_mut().unwrap().sync(d);
                }
                _ => {
                    c.drawing[i] = None;
                }
            }
        }
        let views: Vec<Option<LayerView<'_>>> = c
            .drawing
            .iter()
            .map(|o| o.as_ref().map(|k| k.view()))
            .collect();
        f(&c.text, &views)
    }

    fn sample_pixel(
        &self,
        text_layers: &[Option<TextRaster>],
        drawing_layers: &[Option<LayerView<'_>>],
        px: u32,
        py: u32,
    ) -> Option<[u8; 4]> {
        let image = self.image.as_ref()?;
        self.staged_pixel(text_layers, drawing_layers, image, px, py)
    }

    fn staged_rows(
        &self,
        text_layers: &[Option<TextRaster>],
        drawing_layers: &[Option<LayerView<'_>>],
        image: &ImageData,
        y0: u32,
        y1: u32,
    ) -> Option<(Vec<u8>, u32, u32)> {
        let modifiers = self.displayed_modifiers();
        let (w, h) = (image.width, image.height);
        let plan = plan_modifiers(&modifiers);
        if !cpu::plan_is_bandable(ImageSpec::new(w, h), &plan) {
            return None;
        }
        let out = chain_output_spec(ImageSpec::new(w, h), &plan);
        let y0 = y0.min(out.h.saturating_sub(1));
        let y1 = y1.clamp(y0 + 1, out.h.max(1));
        let pixels = image.pixels_snapshot();
        if pixels.len() < image.size_bytes() {
            return None;
        }
        let band = cpu::render_band(
            &modifiers,
            text_layers,
            drawing_layers,
            &pixels,
            w,
            h,
            y0,
            y1,
        );
        Some((band, out.w, y0))
    }

    fn with_staged<R>(
        &self,
        text_layers: &[Option<TextRaster>],
        drawing_layers: &[Option<LayerView<'_>>],
        image: &ImageData,
        f: impl FnOnce(&[u8], u32, u32) -> R,
    ) -> Option<R> {
        let modifiers = self.displayed_modifiers();
        let (w, h) = (image.width, image.height);
        let key = {
            let mut hasher = DefaultHasher::new();
            image.id.hash(&mut hasher);
            hash_modifiers(&modifiers).hash(&mut hasher);
            hasher.finish()
        };
        let mut guard = self.staged_cache.lock().unwrap_or_else(|e| e.into_inner());
        let stale = guard.as_ref().map(|c| c.key != key).unwrap_or(true);
        if stale {
            let pixels = image.pixels_snapshot();
            if pixels.len() < image.size_bytes() {
                return None;
            }
            let staged = cpu::render_full(&modifiers, text_layers, drawing_layers, &pixels, w, h);
            let out = chain_output_spec(ImageSpec::new(w, h), &plan_modifiers(&modifiers));
            *guard = Some(StagedCache {
                key,
                w: out.w,
                h: out.h,
                pixels: staged,
            });
        }
        let cache = guard.as_ref()?;
        Some(f(&cache.pixels, cache.w, cache.h))
    }

    fn staged_pixel(
        &self,
        text_layers: &[Option<TextRaster>],
        drawing_layers: &[Option<LayerView<'_>>],
        image: &ImageData,
        px: u32,
        py: u32,
    ) -> Option<[u8; 4]> {
        let modifiers = self.displayed_modifiers();
        let out = chain_output_spec(
            ImageSpec::new(image.width, image.height),
            &plan_modifiers(&modifiers),
        );
        let (dx, dy) = self.source_to_doc(px as f64, py as f64);
        let (dx, dy) = (dx.floor(), dy.floor());
        if dx < 0.0 || dy < 0.0 || dx >= out.w as f64 || dy >= out.h as f64 {
            return None;
        }
        let (doc_x, doc_y) = (dx as u32, dy as u32);
        let map = |w: u32, h: u32| -> (u32, u32) {
            (
                doc_x.min(w.saturating_sub(1)),
                doc_y.min(h.saturating_sub(1)),
            )
        };

        let (_, sy) = map(out.w, out.h);
        if let Some((band, bw, row_offset)) =
            self.staged_rows(text_layers, drawing_layers, image, sy, sy + 1)
        {
            let (sx, _) = map(bw, out.h);
            let local = sy.saturating_sub(row_offset);
            let idx = (local as usize * bw as usize + sx as usize) * 4;
            if let Some(p) = band.get(idx..idx + 4) {
                return Some([p[0], p[1], p[2], p[3]]);
            }
        }

        self.with_staged(text_layers, drawing_layers, image, |staged, w, h| {
            let (sx, sy) = map(w, h);
            let idx = (sy as usize * w as usize + sx as usize) * 4;
            staged.get(idx..idx + 4).map(|p| [p[0], p[1], p[2], p[3]])
        })?
    }

    pub fn color_at_window(&self, window_pos: Vec2) -> Option<[u8; 4]> {
        let local = window_pos - vec2(self.bounds.x, self.bounds.y);
        let img = self.screen_to_image_coords(local)?;
        if !self.in_document(img) {
            return None;
        }
        self.sample_source_pixel(img.x as u32, img.y as u32)
    }

    pub fn export_data(&self) -> Option<ExportData> {
        let anim = match &self.animation {
            Some(anim) => anim,
            None => return self.export_frame_data(),
        };

        let frames = anim
            .frames()
            .iter()
            .map(|f| ExportFrame {
                pixels: f.data.pixels_snapshot(),
                delay: f.delay,
            })
            .collect();
        let first = &anim.frames()[0].data;
        Some(self.build_export(frames, anim.current_index(), first.width, first.height))
    }

    pub fn export_frame_data(&self) -> Option<ExportData> {
        let image = self.image.as_ref()?;
        let frames = vec![ExportFrame {
            pixels: image.pixels_snapshot(),
            delay: Duration::ZERO,
        }];
        Some(self.build_export(frames, 0, image.width, image.height))
    }

    fn build_export(
        &self,
        frames: Vec<ExportFrame>,
        still_index: usize,
        width: u32,
        height: u32,
    ) -> ExportData {
        let duration = frames.iter().map(|f| f.delay).sum();
        ExportData {
            source: ExportSource::Frames {
                frames,
                still_index,
            },
            width,
            height,
            modifiers: self.modifiers.as_ref().clone(),
            rotation: self.rotation,
            mirrored: self.mirrored,
            trim: self.active_trim(duration),
        }
    }

    #[cfg(feature = "av")]
    pub fn build_video_export(&self, info: &crate::wgpu::media::video::VideoInfo) -> ExportData {
        ExportData {
            source: ExportSource::Video(crate::export::VideoExportInfo {
                path: info.path.clone(),
                frame_count: info.frame_count,
                duration: info.duration,
            }),
            width: info.width,
            height: info.height,
            modifiers: self.modifiers.as_ref().clone(),
            rotation: self.rotation,
            mirrored: self.mirrored,
            trim: self.active_trim(info.duration),
        }
    }

    fn eyedropper_key(&self) -> Option<u64> {
        let modifiers = self.displayed_modifiers();
        let img = self.cursor_image_pos?;
        let image = self.image.as_ref()?;
        let mut hasher = DefaultHasher::new();
        (img.x as i64).hash(&mut hasher);
        (img.y as i64).hash(&mut hasher);
        image.id.hash(&mut hasher);
        self.rotation.hash(&mut hasher);
        self.mirrored.hash(&mut hasher);
        self.show_original.hash(&mut hasher);
        hash_modifiers(&modifiers).hash(&mut hasher);
        Some(hasher.finish())
    }

    pub fn cursor_info(&self) -> Option<(u32, u32, Vec2, [u8; 4])> {
        let key = self.eyedropper_key();
        if let Some(key) = key
            && let Ok(guard) = self.eyedropper_cache.lock()
            && let Some(cache) = guard.as_ref()
            && cache.key == key
            && let Some(info) = cache.info
        {
            return Some(info);
        }

        let img = self.cursor_image_pos?;
        let (px, py) = (img.x as u32, img.y as u32);
        let uv = img / self.image_size;
        let info = Some((px, py, uv, self.sample_source_pixel(px, py)?));

        if let Some(key) = key
            && let Ok(mut guard) = self.eyedropper_cache.lock()
        {
            match guard.as_mut() {
                Some(cache) if cache.key == key => cache.info = info,
                _ => {
                    *guard = Some(EyedropperCache {
                        key,
                        info,
                        pixels: std::collections::HashMap::new(),
                    })
                }
            }
        }
        info
    }

    pub fn cursor_pixels(&self, size: u32) -> Option<Vec<u8>> {
        let modifiers = self.displayed_modifiers();
        let key = self.eyedropper_key();
        if let Some(key) = key
            && let Ok(guard) = self.eyedropper_cache.lock()
            && let Some(cache) = guard.as_ref()
            && cache.key == key
            && let Some(pixels) = cache.pixels.get(&size)
        {
            return Some(pixels.clone());
        }

        let img = self.cursor_image_pos?;
        let (cx, cy) = (img.x as i64, img.y as i64);
        let half = (size / 2) as i64;
        let image = self.image.as_ref()?;
        let (w, h) = (image.width as i64, image.height as i64);
        let buf = image.pixels_snapshot();
        if buf.is_empty() {
            return None;
        }

        let coord = |row: i64, col: i64| -> (i64, i64) {
            let (dx, dy) = self.screen_offset_to_doc(col - half, row - half);
            (cx + dx, cy + dy)
        };

        let mut pixels = vec![0u8; (size * size * 4) as usize];

        if !self.readout_uses_modifiers() {
            for row in 0..size as i64 {
                for col in 0..size as i64 {
                    let (x, y) = coord(row, col);
                    if x < 0 || y < 0 || x >= w || y >= h {
                        continue;
                    }
                    let src = (y as usize * w as usize + x as usize) * 4;
                    let dst = ((row * size as i64 + col) * 4) as usize;
                    pixels[dst..dst + 4].copy_from_slice(&buf[src..src + 4]);
                }
            }
            self.store_cursor_pixels(key, size, &pixels);
            return Some(pixels);
        }

        let out = chain_output_spec(
            ImageSpec::new(image.width, image.height),
            &plan_modifiers(&modifiers),
        );
        let oh = out.h as i64;
        let (ocx, ocy) = self.cursor_doc_pixel(cx, cy);

        let ocoord = |row: i64, col: i64| -> (i64, i64) {
            let (dx, dy) = self.screen_offset_to_doc(col - half, row - half);
            (ocx + dx, ocy + dy)
        };

        let (y0, y1) = {
            let mut lo = i64::MAX;
            let mut hi = i64::MIN;
            for row in 0..size as i64 {
                for col in 0..size as i64 {
                    let (_, sy) = ocoord(row, col);
                    if sy < 0 || sy >= oh {
                        continue;
                    }
                    lo = lo.min(sy);
                    hi = hi.max(sy);
                }
            }
            if lo > hi {
                return None;
            }
            (lo.max(0) as u32, (hi + 1).max(0) as u32)
        };

        let banded = self.with_rasters(image.width, image.height, |text, drawing| {
            self.staged_rows(text, drawing, image, y0, y1)
        });

        let plot = |pixels: &mut [u8], staged: &[u8], sw: u32, sh: u32, row_offset: u32| {
            for row in 0..size as i64 {
                for col in 0..size as i64 {
                    let (sx, sy) = ocoord(row, col);
                    let sy = sy - row_offset as i64;
                    if sx < 0 || sy < 0 || sx >= sw as i64 || sy >= sh as i64 {
                        continue;
                    }
                    let src = (sy as usize * sw as usize + sx as usize) * 4;
                    let Some(p) = staged.get(src..src + 4) else {
                        continue;
                    };
                    let dst = ((row * size as i64 + col) * 4) as usize;
                    pixels[dst..dst + 4].copy_from_slice(p);
                }
            }
        };

        match banded {
            Some((band, sw, row_offset)) => {
                let rows = if sw == 0 {
                    0
                } else {
                    (band.len() / (sw as usize * 4)) as u32
                };
                plot(&mut pixels, &band, sw, rows, row_offset);
            }
            None => {
                self.with_rasters(image.width, image.height, |text, drawing| {
                    self.with_staged(text, drawing, image, |staged, sw, sh| {
                        plot(&mut pixels, staged, sw, sh, 0);
                    })
                })?;
            }
        }
        self.store_cursor_pixels(key, size, &pixels);
        Some(pixels)
    }

    #[cfg(test)]
    pub(crate) fn cursor_pixels_via_full_render(&self, size: u32) -> Option<Vec<u8>> {
        let img = self.cursor_image_pos?;
        let (cx, cy) = (img.x as i64, img.y as i64);
        let half = (size / 2) as i64;
        let image = self.image.as_ref()?;
        let (ocx, ocy) = self.cursor_doc_pixel(cx, cy);

        let mut pixels = vec![0u8; (size * size * 4) as usize];
        self.with_rasters(image.width, image.height, |text, drawing| {
            self.with_staged(text, drawing, image, |staged, sw, sh| {
                for row in 0..size as i64 {
                    for col in 0..size as i64 {
                        let (dx, dy) = self.screen_offset_to_doc(col - half, row - half);
                        let (sx, sy) = (ocx + dx, ocy + dy);
                        if sx < 0 || sy < 0 || sx >= sw as i64 || sy >= sh as i64 {
                            continue;
                        }
                        let src = (sy as usize * sw as usize + sx as usize) * 4;
                        let Some(p) = staged.get(src..src + 4) else {
                            continue;
                        };
                        let dst = ((row * size as i64 + col) * 4) as usize;
                        pixels[dst..dst + 4].copy_from_slice(p);
                    }
                }
            })
        })?;
        Some(pixels)
    }

    fn store_cursor_pixels(&self, key: Option<u64>, size: u32, pixels: &[u8]) {
        let Some(key) = key else { return };
        let Ok(mut guard) = self.eyedropper_cache.lock() else {
            return;
        };
        match guard.as_mut() {
            Some(cache) if cache.key == key => {
                cache.pixels.insert(size, pixels.to_vec());
            }
            _ => {
                let mut map = std::collections::HashMap::new();
                map.insert(size, pixels.to_vec());
                *guard = Some(EyedropperCache {
                    key,
                    info: None,
                    pixels: map,
                });
            }
        }
    }

    pub fn clear_media(&mut self) {
        self.cleared_size = self.image_size().or(self.cleared_size);
        self.release_image_pixels();
        self.image = None;
        self.image_size = Vec2::ZERO;
        self.animation = None;
        self.cursor_image_pos = None;
        self.panning = false;
    }

    pub fn release_image_pixels(&self) {
        if let Some(image) = &self.image {
            image.release_pixels();
        }
        self.pre_clear_gpu
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

impl Program<Message> for ViewProgram {
    type State = ViewProgramState;
    type Primitive = ViewPrimitive;

    fn draw(&self, _state: &Self::State, _cursor: Cursor, bounds: Rectangle) -> Self::Primitive {
        let viewport = vec2(bounds.width, bounds.height);
        let s = self.view_scale();
        let pan_ndc = self.offset / viewport;

        ViewPrimitive {
            uniforms: DisplayUniforms {
                transform: self.build_transform(viewport),
                crop_uv: [0.0, 0.0, 1.0, 1.0],
            },
            image: self.image.clone(),
            media: self.media,
            scale: s,
            pan_ndc,
            rotation: self.rotation,
            mirrored: self.mirrored,
            bounds,
            show_checkerboard: self.show_checkerboard,
            checker_uniforms: self.checker_uniforms,
            grid: self.grid_uniforms(bounds),
            mipmap_zoom_out: self.mipmap_zoom_out,
            smooth_zoom_in: self.smooth_zoom_in,
            doc_region: self.doc_region(),
            doc_size: self.effective_display_size(),
            modifiers: self.displayed_modifiers(),
            dirty: self.dirty.swap(false, std::sync::atomic::Ordering::AcqRel),
            pre_clear_gpu: Arc::clone(&self.pre_clear_gpu),
            reprocess_pending: Arc::clone(&self.reprocess_pending),
        }
    }

    fn update(
        &self,
        state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<Action<Message>> {
        if self.bounds != bounds {
            return Some(Action::publish(Message::BoundsChanged(bounds)));
        }

        if let Event::Mouse(mouse::Event::WheelScrolled { delta }) = event
            && let Some(pos) = cursor.position_in(bounds)
        {
            let pos = Vec2::new(pos.x, pos.y);
            if let Some(msg) = wheel_scale_msg(&mut state.last_scale, delta, pos) {
                return Some(Action::publish(msg).and_capture());
            }
            return Some(Action::capture());
        }

        match state.drag {
            ViewDragState::Idle => {
                if let Event::Mouse(mouse::Event::ButtonPressed(
                    button @ (Button::Left | Button::Middle),
                )) = event
                    && let Some(pos) = cursor.position_over(bounds)
                {
                    state.drag = ViewDragState::Panning(pos, *button);
                    if *button == Button::Left
                        && is_double_click(&mut state.last_click, Instant::now(), pos)
                    {
                        let at = cursor.position_in(bounds).unwrap_or(pos);
                        return Some(Action::publish(Message::ToggleFullSize(Vec2::new(
                            at.x, at.y,
                        ))));
                    }
                    return Some(Action::publish(Message::PanStarted));
                }
                if let Event::Mouse(mouse::Event::CursorMoved { .. }) = event
                    && let Some(pos) = cursor.position_in(bounds)
                {
                    return Some(Action::publish(Message::CursorMoved(Vec2::new(
                        pos.x, pos.y,
                    ))));
                }
            }
            ViewDragState::Panning(prev, button) => match event {
                Event::Mouse(mouse::Event::ButtonReleased(released)) if *released == button => {
                    state.drag = ViewDragState::Idle;
                    return Some(Action::publish(Message::PanEnded).and_capture());
                }
                Event::Mouse(mouse::Event::CursorMoved { position }) => {
                    let delta = vec2(position.x - prev.x, prev.y - position.y);
                    state.drag = ViewDragState::Panning(*position, button);
                    return Some(Action::publish(Message::Pan(delta)).and_capture());
                }
                _ => {}
            },
        }
        None
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        _bounds: Rectangle,
        _cursor: Cursor,
    ) -> Interaction {
        match state.drag {
            ViewDragState::Panning(..) => Interaction::Grabbing,
            ViewDragState::Idle => Interaction::Idle,
        }
    }
}

const HISTOGRAM_PRERENDER_PIXELS: usize = HISTOGRAM_TARGET_SAMPLES * 16;

fn crop_fractions_of(stack: &[Modifier], src: ImageSpec) -> Vec<Option<[f32; 4]>> {
    let inputs = stage_inputs(src, stack);
    stack
        .iter()
        .zip(inputs)
        .map(|(m, input)| {
            let (x, y, w, h) = m.kind.as_crop()?.rect_in(input);
            let (iw, ih) = (input.w.max(1) as f32, input.h.max(1) as f32);
            Some([x / iw, y / ih, w / iw, h / ih])
        })
        .collect()
}

fn chain_survives_prescale(modifiers: &[Modifier]) -> bool {
    use crate::modifiers::ModifierKind;
    !modifiers.iter().any(|m| {
        m.has_visible_effect()
            && matches!(
                m.kind,
                ModifierKind::Text(_) | ModifierKind::Drawing(_) | ModifierKind::PixelSort(_)
            )
    })
}

fn subsample_source(pixels: &[u8], width: u32, height: u32, stride: usize) -> (Vec<u8>, u32, u32) {
    let sw = (width as usize).div_ceil(stride).max(1);
    let sh = (height as usize).div_ceil(stride).max(1);
    let mut out = vec![0u8; sw * sh * 4];
    for y in 0..sh {
        let sy = y * stride;
        for x in 0..sw {
            let sx = x * stride;
            let s = (sy * width as usize + sx) * 4;
            let d = (y * sw + x) * 4;
            if let Some(p) = pixels.get(s..s + 4) {
                out[d..d + 4].copy_from_slice(p);
            }
        }
    }
    (out, sw as u32, sh as u32)
}

fn scale_chain_params(chain: &mut [Modifier], k: f32) {
    use crate::modifiers::ModifierKind;
    for m in chain.iter_mut() {
        match &mut m.kind {
            ModifierKind::GaussianBlur(b) => b.radius *= k,
            ModifierKind::MotionBlur(mb) => mb.distance *= k,
            _ => {}
        }
    }
}

fn prescale_chain(chain: &mut [Modifier], from: ImageSpec, to: ImageSpec) {
    use crate::modifiers::ModifierKind;
    let inputs = stage_inputs(from, chain);
    let crops = crop_fractions_of(chain, from);
    for (m, input) in chain.iter_mut().zip(&inputs) {
        if let Some(r) = m.kind.as_resize_mut()
            && r.mode == ResizeMode::Pixels
        {
            let out = r.output_for(*input);
            *r = Resize {
                mode: ResizeMode::Percent,
                width: out.w as f32 * 100.0 / input.w.max(1) as f32,
                height: out.h as f32 * 100.0 / input.h.max(1) as f32,
                filter: r.filter,
                lock_aspect: false,
            };
        }
    }
    for i in 0..chain.len() {
        let Some([fx, fy, fw, fh]) = crops[i] else {
            continue;
        };
        let input = stage_inputs(to, &chain[..=i])[i];
        let (w, h) = (input.w as f32, input.h as f32);
        if let ModifierKind::Crop(c) = &mut chain[i].kind {
            c.x = (fx * w).round().clamp(0.0, (w - 1.0).max(0.0));
            c.y = (fy * h).round().clamp(0.0, (h - 1.0).max(0.0));
            c.width = (fw * w).round().clamp(1.0, w - c.x);
            c.height = (fh * h).round().clamp(1.0, h - c.y);
        }
    }
    scale_chain_params(chain, to.w as f32 / from.w.max(1) as f32);
}

pub(crate) fn compute_subsampled_histogram(
    pixels: &[u8],
    width: u32,
    height: u32,
    modifiers: &[Modifier],
) -> Histogram {
    let mut chain: Vec<Modifier> = modifiers
        .iter()
        .map(|m| {
            let mut m = m.clone();
            if let Some(r) = m.kind.as_resize_mut() {
                let out = r.output_for(ImageSpec::new(width, height));
                if out.w >= width && out.h >= height {
                    *r = Resize {
                        mode: ResizeMode::Percent,
                        width: 100.0,
                        height: 100.0,
                        filter: r.filter,
                        lock_aspect: true,
                    };
                }
            }
            m
        })
        .collect();

    let src_pixels = width as usize * height as usize;
    let mut shrunk: Option<Vec<u8>> = None;
    let (mut width, mut height) = (width, height);
    if src_pixels > HISTOGRAM_PRERENDER_PIXELS && chain_survives_prescale(&chain) {
        let stride = (src_pixels as f64 / HISTOGRAM_PRERENDER_PIXELS as f64)
            .sqrt()
            .ceil()
            .max(2.0) as usize;
        let (small, sw, sh) = subsample_source(pixels, width, height, stride);
        prescale_chain(
            &mut chain,
            ImageSpec::new(width, height),
            ImageSpec::new(sw, sh),
        );
        shrunk = Some(small);
        (width, height) = (sw, sh);
    }
    let pixels: &[u8] = shrunk.as_deref().unwrap_or(pixels);

    let out = chain_output_spec(ImageSpec::new(width, height), &plan_modifiers(&chain));

    let pixel_count = (out.w as usize) * (out.h as usize);
    let stride = if pixel_count > HISTOGRAM_TARGET_SAMPLES {
        ((pixel_count as f64 / HISTOGRAM_TARGET_SAMPLES as f64)
            .sqrt()
            .round() as usize)
            .max(1)
    } else {
        1
    };
    let width_u = out.w as usize;
    let height_u = out.h as usize;
    let row_indices: Vec<usize> = (0..height_u).step_by(stride).collect();

    let text_layers = crate::modifiers::text_raster::build_layers(&chain, width, height);
    let drawing_rasters = crate::modifiers::drawing_raster::build_layers(&chain, width, height);
    let drawing_layers: Vec<Option<LayerView<'_>>> = drawing_rasters
        .iter()
        .map(|l| l.as_ref().map(|r| r.view()))
        .collect();
    let rendered = cpu::render_full(&chain, &text_layers, &drawing_layers, pixels, width, height);

    let (mut r, mut g, mut b) = row_indices
        .par_iter()
        .map(|&y| {
            let mut r = [0u32; 256];
            let mut g = [0u32; 256];
            let mut b = [0u32; 256];
            let mut x = 0;
            while x < width_u {
                let idx = (y * width_u + x) * 4;
                if let Some(p) = rendered.get(idx..idx + 4) {
                    r[p[0] as usize] += 1;
                    g[p[1] as usize] += 1;
                    b[p[2] as usize] += 1;
                }
                x += stride;
            }
            (r, g, b)
        })
        .reduce(
            || ([0u32; 256], [0u32; 256], [0u32; 256]),
            |(mut ra, mut ga, mut ba), (rb, gb, bb)| {
                for i in 0..256 {
                    ra[i] += rb[i];
                    ga[i] += gb[i];
                    ba[i] += bb[i];
                }
                (ra, ga, ba)
            },
        );

    smooth_bins(&mut r);
    smooth_bins(&mut g);
    smooth_bins(&mut b);
    (r, g, b)
}

fn smooth_bins(bins: &mut [u32; 256]) {
    let mut out = [0u32; 256];
    for i in 0usize..256 {
        let l = bins[i.saturating_sub(1)];
        let c = bins[i];
        let r = bins[(i + 1).min(255)];
        out[i] = (l + 2 * c + r + 2) / 4;
    }
    *bins = out;
}

pub(crate) fn hash_modifiers(modifiers: &[Modifier]) -> u64 {
    let mut hasher = DefaultHasher::new();
    modifiers.len().hash(&mut hasher);
    for m in modifiers {
        m.enabled.hash(&mut hasher);
        m.kind.hash_into(&mut hasher);
    }
    hasher.finish()
}

pub(crate) fn hash_modifiers_for_histogram(modifiers: &[Modifier], w: u32, h: u32) -> u64 {
    let source = ImageSpec::new(w, h);
    let mut hasher = DefaultHasher::new();
    let mut counted = 0usize;
    for m in modifiers {
        if !m.has_visible_effect() {
            continue;
        }
        match m.kind.as_resize() {
            Some(r) => {
                let out = r.output_for(source);
                if out.w >= source.w && out.h >= source.h {
                    continue;
                }
                counted += 1;
                (out.w, out.h).hash(&mut hasher);
                (r.filter as u8).hash(&mut hasher);
            }
            None => {
                counted += 1;
                m.kind.hash_into(&mut hasher);
            }
        }
    }
    counted.hash(&mut hasher);
    hasher.finish()
}

fn hash_text_modifiers(modifiers: &[Modifier], inputs: &[ImageSpec]) -> u64 {
    use crate::modifiers::ModifierKind;
    let mut hasher = DefaultHasher::new();
    for (i, m) in modifiers.iter().enumerate() {
        if m.has_visible_effect()
            && let ModifierKind::Text(t) = &m.kind
        {
            i.hash(&mut hasher);
            t.hash_full(&mut hasher);
            let stage = inputs[i];
            (stage.w, stage.h).hash(&mut hasher);
        }
    }
    hasher.finish()
}

#[cfg(test)]
mod histogram_tests {
    use super::*;
    use crate::modifiers::ModifierKind;
    use crate::modifiers::kinds::{GaussianBlur, MotionBlur, PixelSort};

    fn noise(w: u32, h: u32) -> Vec<u8> {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut rng = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 33) as u8
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        for p in px.chunks_exact_mut(4) {
            p[0] = rng();
            p[1] = rng();
            p[2] = rng();
            p[3] = 255;
        }
        px
    }

    fn assert_matches_render_full(modifiers: Vec<Modifier>, label: &str) {
        let (w, h) = (64u32, 48u32);
        let src = noise(w, h);

        let (r, g, b) = compute_subsampled_histogram(&src, w, h, &modifiers);

        let rendered = cpu::render_full(&modifiers, &[], &[], &src, w, h);
        let (mut er, mut eg, mut eb) = ([0u32; 256], [0u32; 256], [0u32; 256]);
        for p in rendered.chunks_exact(4) {
            er[p[0] as usize] += 1;
            eg[p[1] as usize] += 1;
            eb[p[2] as usize] += 1;
        }
        smooth_bins(&mut er);
        smooth_bins(&mut eg);
        smooth_bins(&mut eb);

        assert_eq!(r, er, "{label}: red channel disagrees with render_full");
        assert_eq!(g, eg, "{label}: green channel disagrees with render_full");
        assert_eq!(b, eb, "{label}: blue channel disagrees with render_full");
    }

    #[test]
    fn blur_after_blur_matches_export() {
        assert_matches_render_full(
            vec![
                Modifier::new(ModifierKind::GaussianBlur(GaussianBlur { radius: 4.0 })),
                Modifier::new(ModifierKind::MotionBlur(MotionBlur {
                    angle: 0.0,
                    distance: 20.0,
                })),
            ],
            "gaussian -> motion",
        );
    }

    #[test]
    fn pixel_sort_is_reflected() {
        assert_matches_render_full(
            vec![
                Modifier::new(ModifierKind::PixelSort(PixelSort {
                    threshold: 0.3,
                    angle: 0.0,
                })),
                Modifier::new(ModifierKind::GaussianBlur(GaussianBlur { radius: 3.0 })),
            ],
            "pixel sort -> blur",
        );
    }

    #[test]
    fn disabled_modifiers_are_ignored() {
        let mut m = Modifier::new(ModifierKind::GaussianBlur(GaussianBlur { radius: 4.0 }));
        m.enabled = false;
        assert_matches_render_full(vec![m], "disabled blur");
    }
}

#[cfg(test)]
mod crop_tests {
    use super::*;
    use crate::modifiers::ModifierKind;
    use crate::modifiers::kinds::Crop;

    fn program_with_crop() -> ViewProgram {
        let mut program = ViewProgram::default();
        program.set_image(ImageData::new(vec![0u8; 100 * 50 * 4], 100, 50));
        program
            .modifiers_mut()
            .push(Modifier::new(ModifierKind::Crop(Crop {
                x: 10.0,
                y: 20.0,
                width: 50.0,
                height: 25.0,
            })));
        program
    }

    fn exported_size(p: &ViewProgram) -> (u32, u32) {
        let d = p.export_frame_data().expect("image is loaded");
        let out = chain_output_spec(
            ImageSpec::new(d.width, d.height),
            &plan_modifiers(&d.modifiers),
        );
        (out.w, out.h)
    }

    #[test]
    fn the_crop_is_exported_whether_or_not_the_tool_is_open() {
        let mut program = program_with_crop();
        assert_eq!(exported_size(&program), (50, 25));

        program.crop_tool_active = true;
        assert_eq!(exported_size(&program), (50, 25));
        assert_eq!(
            program.effective_display_size(),
            vec2(100.0, 50.0),
            "the tool shows the uncropped picture so the rect can be dragged \
             back out, but that must not change what is exported"
        );
    }

    #[test]
    fn doc_region_spans_the_whole_document_when_upscaled() {
        use crate::modifiers::kinds::{Resize, ResizeFilter, ResizeMode};

        let (w, h) = (800u32, 600u32);
        for pct in [100.0f32, 200.0, 400.0] {
            let mut p = ViewProgram::default();
            p.set_image(ImageData::new(Vec::new(), w, h));
            p.modifiers_mut()
                .push(Modifier::new(ModifierKind::Resize(Resize {
                    mode: ResizeMode::Percent,
                    width: pct,
                    height: pct,
                    filter: ResizeFilter::Lanczos,
                    lock_aspect: true,
                })));

            let r = p.doc_region();
            assert_eq!(
                r,
                [0.0, 0.0, w as f32, h as f32],
                "{pct}%: the quads must span the whole source; got {r:?}"
            );
        }
    }

    #[test]
    fn a_cropped_then_resized_document_keeps_its_shape_on_screen() {
        use crate::modifiers::kinds::{Resize, ResizeFilter, ResizeMode};

        let (w, h) = (800u32, 1040u32);
        let viewport = vec2(1000.0, 800.0);

        for pct in [50.0f32, 100.0, 200.0, 400.0] {
            let mut p = ViewProgram::default();
            p.set_image(ImageData::new(vec![0u8; (w * h * 4) as usize], w, h));
            p.modifiers_mut()
                .push(Modifier::new(ModifierKind::Crop(Crop {
                    x: 400.0,
                    y: 0.0,
                    width: 400.0,
                    height: h as f32,
                })));
            p.modifiers_mut()
                .push(Modifier::new(ModifierKind::Resize(Resize {
                    mode: ResizeMode::Percent,
                    width: pct,
                    height: pct,
                    filter: ResizeFilter::Lanczos,
                    lock_aspect: true,
                })));
            p.set_bounds(Rectangle {
                x: 0.0,
                y: 0.0,
                width: viewport.x,
                height: viewport.y,
            });
            p.fit();

            let tl = p.image_uv_to_screen(vec2(0.0, 0.0)).expect("top left");
            let br = p.image_uv_to_screen(vec2(1.0, 1.0)).expect("bottom right");
            let drawn = (br - tl).abs();
            let want = 400.0 / h as f32;
            let got = drawn.x / drawn.y;
            assert!(
                (got - want).abs() < 0.01,
                "crop then resize {pct}%: the document has aspect {want:.3} but \
                 is drawn {:.1}x{:.1} (aspect {got:.3})",
                drawn.x,
                drawn.y
            );
        }
    }

    #[test]
    fn a_cropped_document_keeps_its_shape_on_screen() {
        let (w, h) = (800u32, 1040u32);
        let viewport = vec2(1000.0, 800.0);

        for (cx, cw) in [(0.0f32, 800.0f32), (268.0, 532.0), (400.0, 400.0)] {
            let mut p = ViewProgram::default();
            p.set_image(ImageData::new(vec![0u8; (w * h * 4) as usize], w, h));
            p.modifiers_mut()
                .push(Modifier::new(ModifierKind::Crop(Crop {
                    x: cx,
                    y: 0.0,
                    width: cw,
                    height: h as f32,
                })));
            p.set_bounds(Rectangle {
                x: 0.0,
                y: 0.0,
                width: viewport.x,
                height: viewport.y,
            });
            p.fit();

            assert_eq!(p.effective_display_size(), vec2(cw, h as f32));

            let tl = p.image_uv_to_screen(vec2(0.0, 0.0)).expect("top left");
            let br = p.image_uv_to_screen(vec2(1.0, 1.0)).expect("bottom right");
            let drawn = (br - tl).abs();
            let want = cw / h as f32;
            let got = drawn.x / drawn.y;
            assert!(
                (got - want).abs() < 0.01,
                "crop x={cx} w={cw}: the document is {cw}x{h} (aspect {want:.3}) \
                 but it is drawn {:.1}x{:.1} (aspect {got:.3}). The crop is \
                 being applied twice -- once by the chain and once by the \
                 display window -- so the kept strip is stretched.",
                drawn.x,
                drawn.y
            );
        }
    }

    #[test]
    fn the_overlay_bounds_are_the_space_the_program_reports_uv_in() {
        use crate::modifiers::kinds::{Resize, ResizeFilter, ResizeMode};

        let (w, h) = (800u32, 1040u32);
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(vec![0u8; (w * h * 4) as usize], w, h));
        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Resize(Resize {
                mode: ResizeMode::Percent,
                width: 50.0,
                height: 50.0,
                filter: ResizeFilter::Lanczos,
                lock_aspect: true,
            })));
        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Crop(Crop {
                x: 40.0,
                y: 60.0,
                width: 200.0,
                height: 300.0,
            })));
        p.set_bounds(Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 800.0,
        });
        p.crop_tool_active = true;
        p.fit();

        let bounds = p
            .crop_overlay_bounds(1)
            .map(|(bw, bh)| vec2(bw, bh))
            .expect("an image is loaded");
        assert_eq!(
            bounds,
            vec2(400.0, 520.0),
            "the rect is in the crop's stage pixels, so the overlay's bounds \
             must be that stage's input -- the 50% resize leaves 400x520"
        );

        for px in [vec2(40.0, 60.0), vec2(140.0, 210.0), vec2(240.0, 360.0)] {
            let uv = px / bounds;
            let Some(screen) = p.image_uv_to_screen(uv) else {
                continue;
            };
            let back_px = p.screen_to_image_uv(screen).expect("back to uv") * bounds;
            assert!(
                (back_px - px).length() <= 1.0,
                "overlay pixel {px:?} -> uv {uv:?} -> screen {screen:?} -> \
                 {back_px:?}. The overlay measures against {bounds:?} but the \
                 program reports uv against a different image, so every drag \
                 is scaled by the ratio between them."
            );
        }
    }

    #[test]
    fn the_crop_tool_does_not_shift_what_the_eyedropper_reads() {
        let (w, h) = (800u32, 1040u32);
        for tool_open in [false, true] {
            let mut p = ViewProgram::default();
            p.set_image(ImageData::new(vec![0u8; (w * h * 4) as usize], w, h));
            p.modifiers_mut()
                .push(Modifier::new(ModifierKind::Crop(Crop {
                    x: 100.0,
                    y: 200.0,
                    width: 400.0,
                    height: 500.0,
                })));
            p.set_bounds(Rectangle {
                x: 0.0,
                y: 0.0,
                width: 1000.0,
                height: 800.0,
            });
            p.crop_tool_active = tool_open;
            p.fit();

            let got = p
                .screen_to_image_coords(vec2(500.0, 400.0))
                .expect("the viewport centre is over the image");
            let want = if tool_open {
                vec2(400.0, 520.0)
            } else {
                vec2(300.0, 450.0)
            };
            assert!(
                (got - want).length() <= 1.5,
                "crop tool {}: the viewport centre reads {got:?}, not {want:?}",
                if tool_open { "open" } else { "closed" }
            );
        }
    }

    #[test]
    fn the_tiler_lays_quads_over_the_region_the_document_covers() {
        use crate::modifiers::kinds::{Resize, ResizeFilter, ResizeMode};

        let (w, h) = (30000u32, 30000u32);
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(Vec::new(), w, h));
        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Crop(Crop {
                x: 5000.0,
                y: 5000.0,
                width: 10000.0,
                height: 10000.0,
            })));

        assert_eq!(
            p.doc_region(),
            [5000.0, 5000.0, 15000.0, 15000.0],
            "the document is the crop, so the quads span the crop's extent"
        );

        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Resize(Resize {
                mode: ResizeMode::Percent,
                width: 50.0,
                height: 50.0,
                filter: ResizeFilter::Lanczos,
                lock_aspect: true,
            })));
        assert_eq!(p.doc_region(), [5000.0, 5000.0, 15000.0, 15000.0]);

        p.crop_tool_active = true;
        assert_eq!(p.doc_region(), [0.0, 0.0, w as f32, h as f32]);
    }

    #[test]
    fn an_uncropped_document_covers_the_whole_source() {
        let (w, h) = (4096u32, 2731u32);
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(Vec::new(), w, h));
        assert_eq!(p.doc_region(), [0.0, 0.0, w as f32, h as f32]);
    }

    #[test]
    fn the_pixel_grid_covers_the_document_it_draws_over() {
        use crate::modifiers::kinds::{Resize, ResizeFilter, ResizeMode};

        let (w, h) = (800u32, 1040u32);
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 800.0,
        };
        for with_resize in [false, true] {
            for tool_open in [false, true] {
                let mut p = ViewProgram::default();
                p.set_image(ImageData::new(vec![0u8; (w * h * 4) as usize], w, h));
                if with_resize {
                    p.modifiers_mut()
                        .push(Modifier::new(ModifierKind::Resize(Resize {
                            mode: ResizeMode::Percent,
                            width: 50.0,
                            height: 50.0,
                            filter: ResizeFilter::Lanczos,
                            lock_aspect: true,
                        })));
                }
                p.modifiers_mut()
                    .push(Modifier::new(ModifierKind::Crop(Crop {
                        x: 100.0,
                        y: 200.0,
                        width: 300.0,
                        height: 400.0,
                    })));
                p.set_bounds(bounds);
                p.show_pixel_grid = true;
                p.crop_tool_active = tool_open;
                p.fit();

                let g = p.grid_uniforms(bounds).expect("grid is on");
                let eff = p.effective_display_size();
                assert_eq!(
                    g.bounds_img,
                    [0.0, 0.0, eff.x, eff.y],
                    "resize={with_resize} tool_open={tool_open}: the grid must                      span exactly the {eff:?} document it draws over"
                );
            }
        }
    }

    #[test]
    fn the_rendered_stack_matches_the_document_the_view_lays_out() {
        let (w, h) = (800u32, 1040u32);
        for tool_open in [false, true] {
            let mut p = ViewProgram::default();
            p.set_image(ImageData::new(vec![0u8; (w * h * 4) as usize], w, h));
            p.modifiers_mut()
                .push(Modifier::new(ModifierKind::Crop(Crop {
                    x: 100.0,
                    y: 200.0,
                    width: 400.0,
                    height: 500.0,
                })));
            p.crop_tool_active = tool_open;

            let rendered = p.displayed_modifiers();
            let doc = chain_output_spec(ImageSpec::new(w, h), &plan_modifiers(&rendered));
            let laid_out = p.effective_display_size();

            assert_eq!(
                (doc.w as f32, doc.h as f32),
                (laid_out.x, laid_out.y),
                "crop tool {}: the pipeline renders a {}x{} document while the \
                 view lays out {laid_out:?}. The texture is drawn onto a quad \
                 of the wrong size, so the picture stretches.",
                if tool_open { "open" } else { "closed" },
                doc.w,
                doc.h
            );
        }
    }

    #[test]
    fn the_screen_and_uv_conversions_round_trip_with_the_crop_tool_open() {
        let (w, h) = (800u32, 1040u32);
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(vec![0u8; (w * h * 4) as usize], w, h));
        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Crop(Crop {
                x: 100.0,
                y: 200.0,
                width: 400.0,
                height: 500.0,
            })));
        p.set_bounds(Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 800.0,
        });
        p.crop_tool_active = true;
        p.fit();

        for (pan, zoom) in [
            (Vec2::ZERO, 1.0f32),
            (vec2(120.0, -60.0), 1.0),
            (Vec2::ZERO, 2.5),
            (vec2(-200.0, 90.0), 0.6),
        ] {
            p.set_scale(zoom, Vec2::ZERO);
            p.offset = pan;
            for probe in [vec2(500.0, 400.0), vec2(420.0, 300.0), vec2(560.0, 520.0)] {
                let Some(uv) = p.screen_to_image_uv(probe) else {
                    continue;
                };
                let back = p
                    .image_uv_to_screen(uv)
                    .expect("uv maps back to the screen");
                assert!(
                    (back - probe).length() <= 1.0,
                    "pan {pan:?} zoom {zoom}: screen {probe:?} -> uv {uv:?} -> \
                     screen {back:?}. The two conversions disagree about which \
                     space uv is in, so a drag reads one space and draws in \
                     another and the rect jumps."
                );
            }
        }
    }

    #[test]
    fn the_overlay_is_bounded_by_the_crops_own_stage() {
        use crate::modifiers::kinds::{Resize, ResizeFilter, ResizeMode};

        let mut program = ViewProgram::default();
        program.set_image(ImageData::new(vec![0u8; 100 * 50 * 4], 100, 50));
        program
            .modifiers_mut()
            .push(Modifier::new(ModifierKind::Resize(Resize {
                mode: ResizeMode::Percent,
                width: 50.0,
                height: 50.0,
                filter: ResizeFilter::Lanczos,
                lock_aspect: true,
            })));
        program
            .modifiers_mut()
            .push(Modifier::new(ModifierKind::Crop(Crop {
                x: 0.0,
                y: 0.0,
                width: 20.0,
                height: 10.0,
            })));

        assert_eq!(program.stage_input_size(1), Some((50, 25)));
    }

    #[test]
    fn a_disabled_crop_is_neither_shown_nor_exported() {
        let mut program = program_with_crop();
        program.modifiers_mut()[0].enabled = false;
        assert_eq!(
            program.effective_display_size(),
            vec2(100.0, 50.0),
            "a disabled crop must leave the view at the source size"
        );
        assert_eq!(
            exported_size(&program),
            (100, 50),
            "a disabled crop must leave the source size"
        );
    }
}

#[cfg(test)]
mod eyedropper_resize_tests {
    #[test]
    fn the_cursor_maps_to_source_pixels_under_a_resize() {
        let (w, h) = (400u32, 300u32);
        for pct in [50.0f32, 200.0] {
            let mut program = program_with(vec![resize_pct(pct)], w, h);
            program.set_bounds(Rectangle {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            });
            program.fit();

            let centre = program
                .screen_to_image_coords(vec2(400.0, 300.0))
                .expect("the viewport centre is over the image");
            assert!(
                (centre.x - w as f32 / 2.0).abs() <= 1.5
                    && (centre.y - h as f32 / 2.0).abs() <= 1.5,
                "at {pct}% the viewport centre mapped to {centre:?}, not the                  middle of the {w}x{h} source"
            );
        }
    }

    #[test]
    fn the_screen_and_uv_conversions_round_trip_under_a_resize() {
        let (w, h) = (400u32, 300u32);
        for pct in [50.0f32, 200.0] {
            let mut program = program_with(vec![resize_pct(pct)], w, h);
            program.set_bounds(Rectangle {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            });
            program.fit();

            for probe in [vec2(400.0, 300.0), vec2(300.0, 250.0), vec2(500.0, 380.0)] {
                let Some(uv) = program.screen_to_image_uv(probe) else {
                    continue;
                };
                let back = program
                    .image_uv_to_screen(uv)
                    .expect("uv maps back to the screen");
                assert!(
                    (back - probe).length() <= 1.0,
                    "at {pct}% screen {probe:?} -> uv {uv:?} -> screen {back:?}"
                );
            }
        }
    }

    use super::*;
    use crate::modifiers::ModifierKind;
    use crate::modifiers::kinds::{Resize, ResizeFilter, ResizeMode};

    fn banded(w: u32, h: u32) -> Vec<u8> {
        let mut px = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                px[o] = (y * 4) as u8;
                px[o + 1] = (x * 2) as u8;
                px[o + 2] = 128;
                px[o + 3] = 255;
            }
        }
        px
    }

    fn program_with(modifiers: Vec<Modifier>, w: u32, h: u32) -> ViewProgram {
        let mut program = ViewProgram::default();
        program.set_image(ImageData::new(banded(w, h), w, h));
        for m in modifiers {
            program.modifiers_mut().push(m);
        }
        program
    }

    #[test]
    fn a_chained_resize_edits_against_the_size_it_receives() {
        use crate::modifiers::ModifierParam;

        let mut program = program_with(vec![resize_pct(50.0), resize_pct(100.0)], 800, 800);

        assert_eq!(
            program.stage_input_size(1),
            Some((400, 400)),
            "the second resize sits after a half resize, so it receives 400x400"
        );

        let img_size = program.stage_input_size(1);
        program.modifiers_mut()[1].apply_param(ModifierParam::ResizeWidth(50.0), img_size);

        let doc = chain_output_spec(
            ImageSpec::new(800, 800),
            &plan_modifiers(&program.modifiers),
        );
        assert_eq!(
            doc,
            ImageSpec::new(200, 200),
            "50% of the 400x400 it receives is 200x200. Resolving the edit \
             against the 800x800 source instead would size the clamp and the \
             rendered document off different images."
        );
    }

    #[test]
    fn the_first_modifier_still_sees_the_source() {
        let program = program_with(vec![resize_pct(50.0)], 800, 800);
        assert_eq!(program.stage_input_size(0), Some((800, 800)));
    }

    #[test]
    fn a_stage_input_is_none_past_the_end_of_the_stack() {
        let program = program_with(vec![resize_pct(50.0)], 800, 800);
        assert_eq!(program.stage_input_size(7), None);
    }

    #[test]
    fn the_cursor_preview_steps_one_output_pixel_per_cell() {
        let (w, h) = (600u32, 600u32);
        for pct in [50.0f32, 10.0] {
            let mut program = program_with(vec![resize_pct(pct)], w, h);
            program.cursor_image_pos = Some(vec2(w as f32 * 0.5, h as f32 * 0.5));
            let px = program.cursor_pixels(9).expect("grid");

            let distinct: std::collections::HashSet<[u8; 4]> = px
                .chunks_exact(4)
                .map(|c| [c[0], c[1], c[2], c[3]])
                .collect();

            assert!(
                distinct.len() >= 9,
                "at {pct}% the 9x9 loupe shows only {} distinct colors. Adjacent \
                 source pixels collapse onto the same output pixel under a \
                 downscale, so the grid must step one *output* pixel per cell, \
                 not one source pixel.",
                distinct.len()
            );
        }
    }

    #[test]
    fn the_banded_eyedropper_matches_the_full_render() {
        use crate::modifiers::kinds::GaussianBlur;

        let (w, h) = (300u32, 220u32);
        let chains: Vec<(&str, Vec<Modifier>)> = vec![
            ("resize-down", vec![resize_pct(50.0)]),
            ("resize-up", vec![resize_pct(200.0)]),
            (
                "blur-then-resize",
                vec![
                    Modifier::new(ModifierKind::GaussianBlur(GaussianBlur { radius: 5.0 })),
                    resize_pct(50.0),
                ],
            ),
            (
                "resize-then-blur",
                vec![
                    resize_pct(50.0),
                    Modifier::new(ModifierKind::GaussianBlur(GaussianBlur { radius: 5.0 })),
                ],
            ),
        ];

        for (label, chain) in chains {
            for pos in [
                vec2(4.5, 3.5),
                vec2(w as f32 * 0.5, h as f32 * 0.5),
                vec2(w as f32 - 5.5, h as f32 - 4.5),
            ] {
                let mut banded = program_with(chain.clone(), w, h);
                banded.cursor_image_pos = Some(pos);
                let got = banded.cursor_pixels(9).expect("banded grid");

                let mut full = program_with(chain.clone(), w, h);
                full.cursor_image_pos = Some(pos);
                let want = full
                    .cursor_pixels_via_full_render(9)
                    .expect("full-render grid");

                assert_eq!(
                    got, want,
                    "{label} at {pos:?}: the banded eyedropper disagrees with the \
                     full render, so the readout depends on how much was rendered"
                );
            }
        }
    }

    #[test]
    #[ignore = "diagnostic; allocates aggressively; run with --release --ignored --nocapture"]
    fn eyedropper_scale_probe() {
        use std::time::Instant;

        println!("\nEyedropper cost vs source size (runs on the UI thread, in view())");
        println!("{:-<66}", "");
        println!(
            "  {:<12} {:>8} {:>12} {:>12} {:>14}",
            "source", "GB", "first ms", "cached ms", "per slider tick"
        );
        println!("{:-<66}", "");

        for dim in [2048u32, 4096, 8192, 12000] {
            let gb = (dim as f64 * dim as f64 * 4.0) / 1e9;
            let mut program = program_with(vec![resize_pct(50.0)], dim, dim);
            program.cursor_image_pos = Some(vec2(dim as f32 * 0.5, dim as f32 * 0.5));

            let t = Instant::now();
            let _ = program.cursor_pixels(9);
            let first = t.elapsed().as_secs_f64() * 1000.0;

            let t = Instant::now();
            let _ = program.cursor_pixels(9);
            let cached = t.elapsed().as_secs_f64() * 1000.0;

            if let Some(r) = program.modifiers_mut()[0].kind.as_resize_mut() {
                r.width = 49.0;
                r.height = 49.0;
            }
            let t = Instant::now();
            let _ = program.cursor_pixels(9);
            let tick = t.elapsed().as_secs_f64() * 1000.0;

            println!("  {dim:<12} {gb:>8.2} {first:>12.1} {cached:>12.1} {tick:>14.1}");
        }
        println!("{:-<66}", "");
    }

    fn resize_pct(pct: f32) -> Modifier {
        Modifier::new(ModifierKind::Resize(Resize {
            mode: ResizeMode::Percent,
            width: pct,
            height: pct,
            filter: ResizeFilter::Bilinear,
            lock_aspect: true,
        }))
    }

    #[test]
    fn off_the_image_the_readout_keeps_the_last_pixel_hovered() {
        let (w, h) = (64u32, 48u32);
        let mut program = program_with(vec![], w, h);
        program.set_bounds(Rectangle::new(
            iced::Point::ORIGIN,
            iced::Size::new(640.0, 960.0),
        ));
        program.fit();
        let screen = |program: &ViewProgram, px: f32, py: f32| {
            program
                .image_uv_to_screen(vec2(px, py) / vec2(w as f32, h as f32))
                .expect("on screen")
        };

        program.set_cursor_pos(Some(screen(&program, 20.5, 30.5)));
        assert_eq!(program.cursor_info().map(|i| (i.0, i.1)), Some((20, 30)));

        program.set_cursor_pos(Some(screen(&program, 20.5, -10.0)));
        assert_eq!(
            program.cursor_info().map(|i| (i.0, i.1)),
            Some((20, 30)),
            "above the image the readout jumped to an edge pixel the cursor is \
             not on"
        );
    }

    fn crop_at(x: f32, y: f32, w: f32, h: f32) -> Modifier {
        Modifier::new(ModifierKind::Crop(crate::modifiers::kinds::Crop {
            x,
            y,
            width: w,
            height: h,
        }))
    }

    #[test]
    fn beside_a_crop_the_readout_keeps_the_last_pixel_hovered() {
        let (w, h) = (64u32, 48u32);
        let mut program = program_with(vec![crop_at(0.0, 0.0, 32.0, 48.0)], w, h);
        program.set_bounds(Rectangle::new(
            iced::Point::ORIGIN,
            iced::Size::new(640.0, 960.0),
        ));
        program.fit();
        let doc = |program: &ViewProgram, dx: f32, dy: f32| {
            program
                .image_uv_to_screen(vec2(dx / 32.0, dy / 48.0))
                .expect("on screen")
        };

        program.set_cursor_pos(Some(doc(&program, 20.5, 30.5)));
        assert_eq!(program.cursor_info().map(|i| (i.0, i.1)), Some((20, 30)));

        program.set_cursor_pos(Some(doc(&program, 40.5, 30.5)));
        assert_eq!(
            program.cursor_info().map(|i| (i.0, i.1)),
            Some((20, 30)),
            "beside the cropped document the readout vanished"
        );
    }

    #[test]
    fn with_the_crop_tool_open_the_readout_covers_the_whole_picture() {
        let (w, h) = (64u32, 48u32);
        let invert = Modifier::new(ModifierKind::Invert(crate::modifiers::kinds::Invert {
            amount: 1.0,
        }));
        let mut program = program_with(vec![invert, crop_at(0.0, 0.0, 32.0, 20.0)], w, h);
        program.set_bounds(Rectangle::new(
            iced::Point::ORIGIN,
            iced::Size::new(640.0, 960.0),
        ));
        program.crop_tool_active = true;
        program.fit();
        let at = program
            .image_uv_to_screen(vec2(50.5 / 64.0, 30.5 / 48.0))
            .expect("on screen");
        program.set_cursor_pos(Some(at));
        let (x, y, _, rgba) = program.cursor_info().expect("readout");
        assert_eq!((x, y), (50, 30), "the readout froze outside the crop");
        assert!(
            rgba[0].abs_diff(255 - 30 * 4) <= 1,
            "the readout is not the pixel shown: {rgba:?}"
        );
        assert_eq!(program.color_at(at), Some(rgba));
        let loupe = program.cursor_pixels(3).expect("loupe");
        assert_eq!(&loupe[16..20], &rgba, "the loupe is not centered there");
    }

    #[test]
    fn while_the_original_is_shown_the_readout_shows_it_too() {
        let (w, h) = (64u32, 48u32);
        let invert = Modifier::new(ModifierKind::Invert(crate::modifiers::kinds::Invert {
            amount: 1.0,
        }));
        let mut program = program_with(vec![invert], w, h);
        program.cursor_image_pos = Some(vec2(20.5, 30.5));
        let edited = program.cursor_info().expect("readout").3;
        program.set_show_original(true);
        let (_, _, _, shown) = program.cursor_info().expect("readout");
        assert_eq!(
            shown[0],
            (30 * 4) as u8,
            "the readout shows the edited pixel"
        );
        assert_ne!(shown, edited);
        let grid = program.cursor_pixels(3).expect("loupe");
        assert_eq!(
            &grid[16..19],
            &shown[..3],
            "the loupe shows the edited pixel"
        );
    }

    #[test]
    fn a_crop_keeps_its_framing_across_clearing_the_media() {
        let (w, h) = (64u32, 48u32);
        let mut program = program_with(vec![crop_at(10.0, 5.0, 30.0, 20.0)], w, h);
        program.clear_media();
        program.set_image(ImageData::new(banded(w, h), w, h));
        let c = program.modifiers[0].kind.as_crop().expect("crop");
        assert_eq!(
            (c.x, c.y, c.width, c.height),
            (10.0, 5.0, 30.0, 20.0),
            "clearing the media widened the crop to the whole frame"
        );
    }

    #[test]
    fn a_crop_undone_with_nothing_open_stays_undone() {
        let (w, h) = (64u32, 48u32);
        let mut program = program_with(vec![crop_at(10.0, 5.0, 30.0, 20.0)], w, h);
        program.clear_media();
        program.modifiers = Arc::new(vec![crop_at(0.0, 0.0, 40.0, 40.0)]);
        program.clear_media();
        program.set_image(ImageData::new(banded(w, h), w, h));
        let c = program.modifiers[0].kind.as_crop().expect("crop");
        assert_eq!(
            (c.x, c.y, c.width, c.height),
            (0.0, 0.0, 40.0, 40.0),
            "opening an image brought back the crop that was undone"
        );
    }

    #[test]
    fn a_stack_pasted_with_nothing_open_keeps_its_own_framing() {
        let mut program = program_with(vec![], 64, 48);
        program.clear_media();
        program.paste_stack(vec![crop_at(100.0, 100.0, 200.0, 200.0)], (400, 400));
        program.set_image(ImageData::new(banded(200, 200), 200, 200));
        let c = program.modifiers[0].kind.as_crop().expect("crop");
        assert_eq!((c.x, c.y, c.width, c.height), (50.0, 50.0, 100.0, 100.0));
    }

    #[test]
    fn cursor_info_survives_a_resize() {
        let (w, h) = (64u32, 48u32);
        let mut program = program_with(vec![resize_pct(50.0)], w, h);

        for (px, py) in [(0u32, 0u32), (10, 10), (32, 24), (63, 47)] {
            program.cursor_image_pos = Some(vec2(px as f32 + 0.5, py as f32 + 0.5));
            let info = program.cursor_info();
            assert!(
                info.is_some(),
                "cursor info vanished at ({px}, {py}) with a 50% resize"
            );
            let (rx, ry, _, rgba) = info.unwrap();
            assert_eq!(
                (rx, ry),
                (px, py),
                "reported position must stay in source space"
            );
            assert_eq!(
                rgba[3], 255,
                "sampled a pixel outside the buffer at ({px}, {py})"
            );
        }
    }

    #[test]
    fn resized_sample_tracks_the_right_row() {
        let (w, h) = (64u32, 48u32);
        let mut program = program_with(vec![resize_pct(50.0)], w, h);

        for py in [0u32, 12, 24, 40] {
            program.cursor_image_pos = Some(vec2(32.5, py as f32 + 0.5));
            let (_, _, _, rgba) = program.cursor_info().expect("cursor info");
            let expected = (py * 4) as i32;
            assert!(
                (rgba[0] as i32 - expected).abs() <= 8,
                "row {py}: expected red near {expected}, got {}",
                rgba[0]
            );
        }
    }

    #[test]
    fn cursor_info_unchanged_without_resize() {
        let (w, h) = (64u32, 48u32);
        let mut program = program_with(vec![], w, h);
        program.cursor_image_pos = Some(vec2(20.5, 30.5));
        let (rx, ry, _, rgba) = program.cursor_info().expect("cursor info");
        assert_eq!((rx, ry), (20, 30));
        assert_eq!(rgba[0], (30 * 4) as u8);
        assert_eq!(rgba[1], (20 * 2) as u8);
    }

    #[test]
    fn cursor_pixels_grid_survives_a_resize() {
        let (w, h) = (64u32, 48u32);
        let mut program = program_with(vec![resize_pct(50.0)], w, h);
        program.cursor_image_pos = Some(vec2(60.5, 44.5));
        let px = program.cursor_pixels(5).expect("pixel grid");
        assert_eq!(px.len(), 5 * 5 * 4);
        assert!(
            px.chunks_exact(4).any(|p| p[3] == 255),
            "the grid near the far corner came back entirely empty"
        );
    }
}

#[cfg(test)]
mod histogram_cost_tests {
    fn resize_pct_h(pct: f32) -> Modifier {
        Modifier::new(ModifierKind::Resize(Resize {
            mode: ResizeMode::Percent,
            width: pct,
            height: pct,
            filter: ResizeFilter::Lanczos,
            lock_aspect: true,
        }))
    }

    #[test]
    fn the_histogram_cost_does_not_grow_with_the_source() {
        use std::time::Instant;

        let render = |dim: u32| {
            let n = dim as usize * dim as usize * 4;
            let pixels: Vec<u8> = (0..n)
                .map(|i| (i.wrapping_mul(2654435761) >> 24) as u8)
                .collect();
            let t = Instant::now();
            let _ = compute_subsampled_histogram(&pixels, dim, dim, &[resize_pct_h(50.0)]);
            t.elapsed().as_secs_f64()
        };

        let _ = render(512);

        let small = render(1024);
        let large = render(4096);

        assert!(
            large <= small.max(0.001) * 6.0,
            "histogram cost grew {:.1}x for 16x the pixels ({:.1} ms -> {:.1} ms), \
             so it is still proportional to the document area rather than to the \
             number of samples it needs",
            large / small.max(1e-9),
            small * 1000.0,
            large * 1000.0
        );
    }

    fn crop(x: f32, y: f32, w: f32, h: f32) -> Modifier {
        Modifier::new(ModifierKind::Crop(crate::modifiers::kinds::Crop {
            x,
            y,
            width: w,
            height: h,
        }))
    }

    #[test]
    fn a_prescaled_chain_makes_the_same_document_smaller() {
        let from = ImageSpec::new(3000, 2000);
        let to = ImageSpec::new(1000, 667);
        let px = Modifier::new(ModifierKind::Resize(Resize {
            mode: ResizeMode::Pixels,
            width: 750.0,
            height: 1000.0,
            filter: ResizeFilter::Lanczos,
            lock_aspect: false,
        }));
        for (label, mut chain) in [
            ("crop", vec![crop(1500.0, 0.0, 1500.0, 2000.0)]),
            ("crop+resize", vec![crop(1500.0, 0.0, 1500.0, 2000.0), px]),
            (
                "crop+crop",
                vec![
                    crop(1500.0, 0.0, 1500.0, 2000.0),
                    crop(300.0, 400.0, 600.0, 800.0),
                ],
            ),
        ] {
            let before = chain_output_spec(from, &plan_modifiers(&chain));
            prescale_chain(&mut chain, from, to);
            let after = chain_output_spec(to, &plan_modifiers(&chain));
            let k = to.w as f32 / from.w as f32;
            for (b, a) in [(before.w, after.w), (before.h, after.h)] {
                assert!(
                    (a as f32 - b as f32 * k).abs() <= 2.0,
                    "{label}: {before:?} shrunk by {k} should be about {}, got {after:?}",
                    b as f32 * k
                );
            }
        }
    }

    #[test]
    fn a_crop_on_a_large_photo_narrows_the_histogram() {
        let (w, h) = (3000u32, 2000u32);
        let mut pixels = vec![255u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w / 2 {
                let o = ((y * w + x) * 4) as usize;
                pixels[o..o + 3].fill(0);
            }
        }
        let (r, _, _) =
            compute_subsampled_histogram(&pixels, w, h, &[crop(1500.0, 0.0, 1500.0, 2000.0)]);
        let dark: u64 = r[..128].iter().map(|&c| c as u64).sum();
        let total: u64 = r.iter().map(|&c| c as u64).sum();
        assert!(
            total > 1000 && dark * 100 <= total,
            "the crop keeps only the white half, but {dark} of {total} samples are dark"
        );
    }

    #[test]
    fn sampling_preserves_the_distribution() {
        let (w, h) = (1024u32, 1024u32);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                let v = if y < h / 4 {
                    64u8
                } else {
                    (x * 255 / w.max(1)) as u8
                };
                pixels[o] = v;
                pixels[o + 1] = v.wrapping_add(40);
                pixels[o + 2] = 255 - v;
                pixels[o + 3] = 255;
            }
        }

        for chain in [vec![], vec![resize_pct_h(50.0)]] {
            let (r, g, b) = compute_subsampled_histogram(&pixels, w, h, &chain);
            for (label, bins) in [("r", r), ("g", g), ("b", b)] {
                let total: u64 = bins.iter().map(|&c| c as u64).sum();
                assert!(
                    total > 0,
                    "{label}: the histogram is empty, so nothing was sampled"
                );
                let occupied = bins.iter().filter(|&&c| c > 0).count();
                assert!(
                    occupied > 32,
                    "{label}: only {occupied} bins occupied; the distribution \
                     collapsed, which means sampling aliased the content away"
                );
            }
        }
    }

    #[test]
    fn a_downscale_changes_the_histogram() {
        let (w, h) = (256u32, 256u32);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                let on = (x / 2 + y / 2) % 2 == 0;
                let v = if on { 255 } else { 0 };
                pixels[o] = v;
                pixels[o + 1] = v;
                pixels[o + 2] = v;
                pixels[o + 3] = 255;
            }
        }
        let none = compute_subsampled_histogram(&pixels, w, h, &[]);
        let down = compute_subsampled_histogram(&pixels, w, h, &[resize_pct_h(25.0)]);
        assert_ne!(
            none, down,
            "a 25% downscale left the histogram unchanged; it averages pixels,              so the panel would disagree with the export"
        );
    }

    #[test]
    fn an_upscale_does_not_change_the_histogram() {
        let (w, h) = (128u32, 128u32);
        let pixels: Vec<u8> = (0..(w * h * 4))
            .map(|i| (i.wrapping_mul(2654435761) >> 24) as u8)
            .collect();
        let none = compute_subsampled_histogram(&pixels, w, h, &[]);
        for pct in [200.0f32, 400.0] {
            assert_eq!(
                compute_subsampled_histogram(&pixels, w, h, &[resize_pct_h(pct)]),
                none,
                "a {pct}% upscale changed the histogram, but it is clamped to                  100% before rendering"
            );
        }
    }

    #[test]
    fn the_histogram_key_ignores_upscales_but_not_downscales() {
        let (w, h) = (500u32, 500u32);
        let none = hash_modifiers_for_histogram(&[], w, h);
        assert_eq!(
            hash_modifiers_for_histogram(&[resize_pct_h(200.0)], w, h),
            none,
            "an upscale changed the key, so every slider tick queues another              full CPU render"
        );
        assert_eq!(
            hash_modifiers_for_histogram(&[resize_pct_h(400.0)], w, h),
            none,
            "two upscales must share a key; neither is rendered"
        );
        assert_ne!(
            hash_modifiers_for_histogram(&[resize_pct_h(50.0)], w, h),
            none,
            "a downscale must invalidate: it is rendered and it changes the              histogram"
        );
    }

    #[test]
    fn a_disabled_resize_keys_like_no_resize() {
        let (w, h) = (500u32, 500u32);
        for pct in [25.0f32, 400.0] {
            let mut m = resize_pct_h(pct);
            m.enabled = false;
            assert_eq!(
                hash_modifiers_for_histogram(&[m], w, h),
                hash_modifiers_for_histogram(&[], w, h),
                "a disabled {pct}% resize keyed differently from no resize, but \
                 it is dropped before rendering, so both produce the same \
                 histogram"
            );
        }
    }

    #[test]
    fn the_key_classifies_chained_resizes_like_the_renderer() {
        let (w, h) = (400u32, 400u32);
        let pixels: Vec<u8> = (0..(w * h * 4))
            .map(|i| (i.wrapping_mul(2654435761) >> 24) as u8)
            .collect();

        let chain = vec![resize_pct_h(200.0), resize_pct_h(25.0)];
        let lone = vec![resize_pct_h(25.0)];

        assert_eq!(
            compute_subsampled_histogram(&pixels, w, h, &chain),
            compute_subsampled_histogram(&pixels, w, h, &lone),
            "the renderer clamps the upscale against the source, so these two \
             chains render the same histogram; if this fails the premise below \
             is wrong, not the key"
        );
        assert_eq!(
            hash_modifiers_for_histogram(&chain, w, h),
            hash_modifiers_for_histogram(&lone, w, h),
            "the two chains render an identical histogram but keyed \
             differently, so the cache cannot serve one for the other"
        );
    }

    #[test]
    fn the_general_key_distinguishes_every_resize() {
        let a = vec![resize_pct_h(50.0)];
        let b = vec![resize_pct_h(200.0)];
        assert_ne!(hash_modifiers(&a), hash_modifiers(&b));
        assert_ne!(hash_modifiers(&a), hash_modifiers(&[]));
        assert_ne!(hash_modifiers(&b), hash_modifiers(&[]));
    }

    use super::*;
    use crate::modifiers::ModifierKind;
    use crate::modifiers::kinds::{Resize, ResizeFilter, ResizeMode};
    use std::time::Instant;

    #[test]
    #[ignore = "timing baseline; run with --release --ignored --nocapture"]
    fn histogram_cost_scales_with_the_resized_document() {
        let (w, h) = (1000u32, 1000u32);
        let pixels: Vec<u8> = (0..(w * h * 4))
            .map(|i| (i.wrapping_mul(2654435761) >> 24) as u8)
            .collect();

        println!(
            "
Histogram cost -- {w}x{h} source"
        );
        println!("  {:<22} {:>12} {:>14}", "chain", "doc", "ms");
        println!("  {:-<50}", "");

        for pct in [100.0f32, 200.0, 300.0, 400.0] {
            let chain = vec![Modifier::new(ModifierKind::Resize(Resize {
                mode: ResizeMode::Percent,
                width: pct,
                height: pct,
                filter: ResizeFilter::Lanczos,
                lock_aspect: true,
            }))];
            let t = Instant::now();
            let _ = compute_subsampled_histogram(&pixels, w, h, &chain);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            let d = (w as f32 * pct / 100.0) as u32;
            println!(
                "  {:<22} {:>12} {:>14.1}",
                format!("resize {pct}%"),
                format!("{d}x{d}"),
                ms
            );
        }
        println!("  {:-<50}", "");
    }
}

#[cfg(test)]
mod document_size_tests {
    use super::*;
    use crate::modifiers::ModifierKind;
    use crate::modifiers::kinds::{Crop, Resize, ResizeFilter, ResizeMode};

    fn program(modifiers: Vec<Modifier>, w: u32, h: u32) -> ViewProgram {
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(vec![255u8; (w * h * 4) as usize], w, h));
        for m in modifiers {
            p.modifiers_mut().push(m);
        }
        p
    }

    fn resize_pct(pct: f32) -> Modifier {
        Modifier::new(ModifierKind::Resize(Resize {
            mode: ResizeMode::Percent,
            width: pct,
            height: pct,
            filter: ResizeFilter::Bilinear,
            lock_aspect: true,
        }))
    }

    fn crop_of(x: f32, y: f32, w: f32, h: f32) -> Modifier {
        Modifier::new(ModifierKind::Crop(Crop {
            x,
            y,
            width: w,
            height: h,
        }))
    }

    #[test]
    fn no_modifiers_leaves_the_source_size() {
        let p = program(Vec::new(), 800, 600);
        assert_eq!(p.effective_display_size(), vec2(800.0, 600.0));
    }

    #[test]
    fn fit_tracks_the_resized_document_on_a_huge_image() {
        const SRC: u32 = 30000;
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1600.0,
            height: 900.0,
        };

        for pct in [1.0f32, 10.0, 50.0, 100.0, 200.0, 400.0] {
            let mut p = ViewProgram::default();
            p.set_fit_enlarges(true);
            p.set_image(ImageData::new(Vec::new(), SRC, SRC));
            p.modifiers_mut().push(resize_pct(pct));
            p.set_bounds(bounds);
            p.fit();

            let doc = p.effective_display_size();
            let s = p.scale();
            let on_screen = doc * s;

            assert!(
                s.is_finite() && s > 0.0,
                "{pct}%: fit produced a scale of {s}"
            );
            assert!(
                on_screen.x <= bounds.width + 1.0 && on_screen.y <= bounds.height + 1.0,
                "{pct}%: the fitted document is {on_screen:?} on screen, larger \
                 than the {}x{} viewport",
                bounds.width,
                bounds.height
            );
            assert!(
                on_screen.x >= bounds.width - 1.0 || on_screen.y >= bounds.height - 1.0,
                "{pct}%: the fitted document is {on_screen:?}, touching neither \
                 edge of the {}x{} viewport, so it is not filling it",
                bounds.width,
                bounds.height
            );
        }
    }

    #[test]
    fn a_resize_changes_the_document_size() {
        let p = program(vec![resize_pct(50.0)], 800, 600);
        assert_eq!(
            p.effective_display_size(),
            vec2(400.0, 300.0),
            "the viewport still reports the source size, so it would fit and \
             zoom against a document the export does not produce"
        );
    }

    #[test]
    fn crop_applies_to_the_resized_document() {
        let p = program(
            vec![resize_pct(50.0), crop_of(0.0, 0.0, 400.0, 300.0)],
            800,
            600,
        );
        assert_eq!(
            p.effective_display_size(),
            vec2(400.0, 300.0),
            "the crop names 400x300 of the image the resize produced, which is \
             the whole thing"
        );

        let half = program(
            vec![resize_pct(50.0), crop_of(0.0, 0.0, 200.0, 150.0)],
            800,
            600,
        );
        assert_eq!(half.effective_display_size(), vec2(200.0, 150.0));
    }

    #[test]
    fn a_crop_takes_the_pixels_it_names_from_the_stage_it_sits_at() {
        for (pct, want) in [
            (25.0f32, vec2(200.0, 150.0)),
            (50.0, vec2(400.0, 300.0)),
            (100.0, vec2(400.0, 300.0)),
            (200.0, vec2(400.0, 300.0)),
        ] {
            let p = program(
                vec![resize_pct(pct), crop_of(0.0, 0.0, 400.0, 300.0)],
                800,
                600,
            );
            assert_eq!(
                p.effective_display_size(),
                want,
                "at {pct}% a 400x300 crop of the resized image should be {want:?}"
            );
        }
    }

    #[test]
    fn a_crop_clamps_to_an_input_smaller_than_its_rect() {
        let p = program(
            vec![resize_pct(25.0), crop_of(0.0, 0.0, 400.0, 300.0)],
            800,
            600,
        );
        assert_eq!(p.effective_display_size(), vec2(200.0, 150.0));
    }

    #[test]
    fn the_crop_tool_shows_the_picture_the_rect_cuts_from() {
        let mut p = program(
            vec![resize_pct(50.0), crop_of(100.0, 60.0, 200.0, 150.0)],
            800,
            600,
        );
        assert_eq!(p.effective_display_size(), vec2(200.0, 150.0));

        p.crop_tool_active = true;
        assert_eq!(
            p.effective_display_size(),
            vec2(400.0, 300.0),
            "the tool shows the whole resized image, not just the kept region"
        );
    }

    #[test]
    fn a_disabled_resize_does_not_change_the_document() {
        let mut m = resize_pct(50.0);
        m.enabled = false;
        let p = program(vec![m], 800, 600);
        assert_eq!(p.effective_display_size(), vec2(800.0, 600.0));
    }

    fn bounds(w: f32, h: f32) -> Rectangle {
        Rectangle {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        }
    }

    #[test]
    fn full_size_shows_one_image_pixel_per_screen_pixel() {
        let mut p = program(vec![], 800, 600);
        p.set_bounds(bounds(400.0, 300.0));
        p.set_pixel_ratio(2.0);
        p.set_scale(1.0, p.viewport_center());
        assert!((p.zoom() - 1.0).abs() < 1e-6);
        assert!(
            (p.scale() - 0.5).abs() < 1e-6,
            "at 100% on a 2x display an image pixel must span half a logical pixel, got {}",
            p.scale()
        );
    }

    #[test]
    fn fit_does_not_enlarge_a_small_image_unless_asked() {
        let mut p = program(vec![], 200, 100);
        p.set_bounds(bounds(800.0, 600.0));
        p.set_pixel_ratio(1.5);
        p.fit();
        assert!(
            (p.zoom() - 1.0).abs() < 1e-6,
            "fit enlarged a small image to {}",
            p.zoom()
        );
        p.set_fit_enlarges(true);
        assert!((p.zoom() - 6.0).abs() < 1e-4, "got {}", p.zoom());
        assert!((p.scale() - 4.0).abs() < 1e-4, "got {}", p.scale());
    }

    #[test]
    fn a_new_pixel_ratio_keeps_the_image_size_on_screen() {
        let mut p = program(vec![], 800, 600);
        p.set_bounds(bounds(400.0, 300.0));
        p.set_scale(2.0, p.viewport_center());
        let before = p.scale();
        p.set_pixel_ratio(1.25);
        assert!((p.scale() - before).abs() < 1e-6);
        assert!((p.zoom() - 2.5).abs() < 1e-6);
    }

    #[test]
    fn double_click_toggles_between_fit_and_full_size() {
        let mut p = program(vec![], 1600, 1200);
        p.set_bounds(bounds(400.0, 300.0));
        p.fit();
        let corner = vec2(40.0, 30.0);
        let under = p.screen_to_image_coords(corner).unwrap();
        p.toggle_full_size(corner);
        assert!((p.zoom() - 1.0).abs() < 1e-6, "got {}", p.zoom());
        let after = p.screen_to_image_coords(corner).unwrap();
        assert!(
            (after - under).length() < 1.0,
            "the pixel under the cursor moved from {under:?} to {after:?}"
        );
        p.toggle_full_size(corner);
        assert!(p.fit_active());
        assert!((p.zoom() - 0.25).abs() < 1e-6, "got {}", p.zoom());
    }

    #[test]
    fn a_double_left_click_on_the_viewer_asks_for_full_size() {
        let mut p = program(vec![], 1600, 1200);
        let b = bounds(400.0, 300.0);
        p.set_bounds(b);
        let mut state = ViewProgramState::default();
        let cursor = Cursor::Available(Point::new(50.0, 60.0));
        let mut press = |button| {
            let ev = Event::Mouse(mouse::Event::ButtonPressed(button));
            let msg =
                Program::update(&p, &mut state, &ev, b, cursor).and_then(|a| a.into_inner().0);
            let release = Event::Mouse(mouse::Event::ButtonReleased(button));
            let _ = Program::update(&p, &mut state, &release, b, cursor);
            msg
        };
        assert!(matches!(press(Button::Left), Some(Message::PanStarted)));
        assert!(matches!(
            press(Button::Left),
            Some(Message::ToggleFullSize(v)) if v == vec2(50.0, 60.0)
        ));
        assert!(matches!(press(Button::Middle), Some(Message::PanStarted)));
        assert!(matches!(press(Button::Middle), Some(Message::PanStarted)));
    }

    #[test]
    fn rotating_keeps_the_zoom_and_the_pixel_at_the_center() {
        let mut p = program(vec![], 1600, 1200);
        p.set_bounds(bounds(400.0, 300.0));
        p.set_scale(2.0, vec2(60.0, 220.0));
        let center = p.viewport_center();
        let before = p.screen_to_image_coords(center).unwrap();
        for (turn, cw) in [(1, true), (2, true), (3, false), (4, false)] {
            if cw {
                p.rotate();
            } else {
                p.rotate_ccw();
            }
            assert!(
                (p.zoom() - 2.0).abs() < 1e-6,
                "turn {turn}: zoom {}",
                p.zoom()
            );
            let after = p.screen_to_image_coords(center).unwrap();
            assert!(
                (after - before).length() < 1.0,
                "turn {turn}: the pixel at the center moved from {before:?} to {after:?}"
            );
        }
    }

    #[test]
    fn flipping_mirrors_the_view_and_keeps_the_pixel_at_the_center() {
        let mut p = program(vec![], 1600, 1200);
        p.set_bounds(bounds(400.0, 300.0));
        p.set_scale(2.0, vec2(60.0, 220.0));
        let center = p.viewport_center();
        let before = p.screen_to_image_coords(center).unwrap();
        let right = center + vec2(10.0, 0.0);
        let below = center + vec2(0.0, 10.0);
        for (step, turns, vertical) in [(1, 0, false), (2, 1, true), (3, 3, false), (4, 2, true)] {
            for _ in 0..turns {
                p.rotate();
            }
            let was = (
                p.screen_to_image_coords(right).unwrap(),
                p.screen_to_image_coords(below).unwrap(),
            );
            if vertical {
                p.flip_vertical();
            } else {
                p.flip_horizontal();
            }
            let at_center = p.screen_to_image_coords(center).unwrap();
            assert!(
                (at_center - before).length() < 1.0,
                "flip {step}: the pixel at the center moved from {before:?} to {at_center:?}"
            );
            let now = (
                p.screen_to_image_coords(right).unwrap(),
                p.screen_to_image_coords(below).unwrap(),
            );
            let (mirror_of_right, mirror_of_below) = if vertical {
                (was.0, 2.0 * before - was.1)
            } else {
                (2.0 * before - was.0, was.1)
            };
            assert!(
                (now.0 - mirror_of_right).length() < 1.0
                    && (now.1 - mirror_of_below).length() < 1.0,
                "flip {step}: right of center went {:?} -> {:?}, below went {:?} -> {:?}",
                was.0,
                now.0,
                was.1,
                now.1
            );
            for (dx, dy) in [(3i64, 0i64), (0, 3), (-2, 5)] {
                let (ix, iy) = p.screen_offset_to_doc(dx, dy);
                let moved = p
                    .screen_to_image_coords(center + vec2(dx as f32, dy as f32) * 2.0)
                    .unwrap()
                    - before;
                assert!(
                    (moved - vec2(ix as f32, iy as f32)).length() < 1.0,
                    "flip {step}: a screen offset ({dx}, {dy}) covers {moved:?} of the \
                     image at 2x, but the loupe reads ({ix}, {iy})"
                );
            }
        }
    }

    #[test]
    fn rotating_a_fitted_image_refits_it() {
        let mut p = program(vec![], 1600, 800);
        p.set_bounds(bounds(800.0, 400.0));
        p.fit();
        assert!((p.zoom() - 0.5).abs() < 1e-6, "got {}", p.zoom());
        p.rotate();
        assert!(p.fit_active());
        assert!((p.zoom() - 0.25).abs() < 1e-6, "got {}", p.zoom());
    }

    #[test]
    fn a_double_click_is_two_close_presses_in_quick_succession() {
        let mut last = None;
        let t = Instant::now();
        let at = |x: f32| Point::new(x, 10.0);
        assert!(!is_double_click(&mut last, t, at(10.0)));
        assert!(is_double_click(
            &mut last,
            t + Duration::from_millis(200),
            at(12.0)
        ));
        assert!(
            !is_double_click(&mut last, t + Duration::from_millis(300), at(12.0)),
            "a third press must start a new pair, not toggle again"
        );
        assert!(!is_double_click(
            &mut last,
            t + Duration::from_millis(900),
            at(12.0)
        ));
        assert!(!is_double_click(
            &mut last,
            t + Duration::from_millis(1000),
            at(30.0)
        ));
    }

    #[test]
    fn the_next_image_keeps_the_same_framing() {
        let mut p = program(
            vec![Modifier::new(ModifierKind::Crop(Crop {
                x: 100.0,
                y: 50.0,
                width: 200.0,
                height: 150.0,
            }))],
            400,
            300,
        );
        p.set_image(ImageData::new(vec![0u8; 800 * 600 * 4], 800, 600));
        assert_eq!(p.crop_overlay_rect(0), Some((200.0, 100.0, 400.0, 300.0)));
        p.set_image(ImageData::new(vec![0u8; 100 * 200 * 4], 100, 200));
        assert_eq!(
            p.crop_overlay_rect(0),
            Some((25.0, 33.0, 50.0, 100.0)),
            "a differently shaped image takes the same fractions of each side"
        );
    }

    #[test]
    fn a_locked_crop_ratio_survives_a_differently_shaped_image() {
        let mut p = program(
            vec![Modifier::new(ModifierKind::Crop(Crop {
                x: 50.0,
                y: 0.0,
                width: 300.0,
                height: 300.0,
            }))],
            400,
            300,
        );
        p.crop_ratio = crate::modifiers::kinds::CropRatio::Square;
        p.set_image(ImageData::new(vec![0u8; 300 * 400 * 4], 300, 400));
        let (_, _, w, h) = p.crop_overlay_rect(0).unwrap();
        assert_eq!(w, h, "a 1:1 crop came out {w}x{h} on a portrait image");
    }

    #[test]
    fn fit_scale_uses_the_resized_document() {
        let mut p = program(vec![resize_pct(50.0)], 800, 600);
        p.set_bounds(Rectangle {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        });
        assert!(
            (p.fit_scale() - 1.0).abs() < 1e-4,
            "fit scale was {}, expected 1.0 for a 400x300 document in 400x300 \
             bounds",
            p.fit_scale()
        );
    }

    #[test]
    fn preview_size_matches_the_export_geometry() {
        for pct in [25.0f32, 50.0, 150.0] {
            let p = program(vec![resize_pct(pct)], 800, 600);
            let out = chain_output_spec(ImageSpec::new(800, 600), &plan_modifiers(&p.modifiers));
            assert_eq!(
                p.effective_display_size(),
                vec2(out.w as f32, out.h as f32),
                "at {pct}% the viewport and the export planner disagree"
            );
        }
    }
}

#[cfg(test)]
mod eyedropper_crop_tests {
    use super::*;
    use crate::modifiers::ModifierKind;
    use crate::modifiers::kinds::{Crop, Resize, ResizeFilter, ResizeMode};

    const W: u32 = 800;
    const H: u32 = 1040;
    const MARK: (u32, u32) = (300, 450);

    fn marked() -> Vec<u8> {
        let mut px = vec![0u8; (W * H * 4) as usize];
        for y in 0..H {
            for x in 0..W {
                let o = ((y * W + x) * 4) as usize;
                let near = x.abs_diff(MARK.0) <= 4 && y.abs_diff(MARK.1) <= 4;
                px[o..o + 4].copy_from_slice(if near {
                    &[255, 0, 0, 255]
                } else {
                    &[0, 0, 0, 255]
                });
            }
        }
        px
    }

    fn crop(x: f32, y: f32, w: f32, h: f32) -> Modifier {
        Modifier::new(ModifierKind::Crop(Crop {
            x,
            y,
            width: w,
            height: h,
        }))
    }

    fn half() -> Modifier {
        Modifier::new(ModifierKind::Resize(Resize {
            mode: ResizeMode::Percent,
            width: 50.0,
            height: 50.0,
            filter: ResizeFilter::Nearest,
            lock_aspect: true,
        }))
    }

    fn stacks() -> Vec<(&'static str, Vec<Modifier>)> {
        vec![
            ("crop", vec![crop(100.0, 200.0, 400.0, 500.0)]),
            (
                "crop then resize",
                vec![crop(100.0, 200.0, 400.0, 500.0), half()],
            ),
            (
                "resize then crop",
                vec![half(), crop(50.0, 100.0, 200.0, 250.0)],
            ),
        ]
    }

    fn program(modifiers: Vec<Modifier>) -> ViewProgram {
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(marked(), W, H));
        for m in modifiers {
            p.modifiers_mut().push(m);
        }
        p.set_bounds(Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 800.0,
        });
        p.fit();
        p
    }

    fn is_mark(px: [u8; 4]) -> bool {
        px[0] > 200 && px[1] < 30
    }

    #[test]
    fn the_eyedropper_reads_the_pixel_under_the_cursor_through_a_crop() {
        for (label, mods) in stacks() {
            let p = program(mods);
            let center = p
                .image_uv_to_screen(vec2(0.5, 0.5))
                .expect("the document center is on screen");
            let got = p
                .color_at_window(center)
                .expect("the center is over the image");
            assert!(
                is_mark(got),
                "{label}: the document center shows source pixel {MARK:?}, but the \
                 eyedropper read {got:?}"
            );
        }
    }

    #[test]
    fn the_loupe_centers_on_the_pixel_under_the_cursor_through_a_crop() {
        for (label, mods) in stacks() {
            let mut p = program(mods);
            p.cursor_image_pos = Some(vec2(MARK.0 as f32, MARK.1 as f32));
            let size = 9u32;
            let grid = p.cursor_pixels(size).expect("the loupe renders");
            let c = (((size / 2) * size + size / 2) * 4) as usize;
            let got = [grid[c], grid[c + 1], grid[c + 2], grid[c + 3]];
            assert!(
                is_mark(got),
                "{label}: the loupe centered on source pixel {MARK:?} shows {got:?}"
            );
        }
    }
}

#[cfg(test)]
mod crop_stage_space_tests {
    use super::*;
    use crate::modifiers::ModifierKind;
    use crate::modifiers::kinds::{Crop, Resize, ResizeFilter, ResizeMode};

    fn resize_pct(pct: f32) -> Modifier {
        Modifier::new(ModifierKind::Resize(Resize {
            mode: ResizeMode::Percent,
            width: pct,
            height: pct,
            filter: ResizeFilter::Lanczos,
            lock_aspect: true,
        }))
    }

    fn crop(x: f32, y: f32, w: f32, h: f32) -> Modifier {
        Modifier::new(ModifierKind::Crop(Crop {
            x,
            y,
            width: w,
            height: h,
        }))
    }

    fn crop_at(p: &ViewProgram, i: usize) -> (f32, f32, f32, f32) {
        let c = p.modifiers[i].kind.as_crop().expect("a crop");
        (c.x, c.y, c.width, c.height)
    }

    #[test]
    fn a_new_image_resets_each_crop_to_the_size_it_receives() {
        let mut p = ViewProgram::default();
        p.modifiers_mut().push(resize_pct(50.0));
        p.modifiers_mut().push(crop(10.0, 10.0, 100.0, 100.0));
        p.set_image(ImageData::new(vec![0u8; 4000 * 3000 * 4], 4000, 3000));
        assert_eq!(
            crop_at(&p, 1),
            (0.0, 0.0, 2000.0, 1500.0),
            "a crop after a 50% resize receives 2000x1500, so that is its full size"
        );
    }

    #[test]
    fn the_crop_overlay_shows_the_rect_the_renderer_uses() {
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(vec![0u8; 4000 * 3000 * 4], 4000, 3000));
        p.modifiers_mut().push(resize_pct(100.0));
        p.modifiers_mut().push(crop(0.0, 0.0, 4000.0, 3000.0));
        p.modifiers_mut()[0] = resize_pct(50.0);
        assert_eq!(
            p.crop_overlay_rect(1),
            Some((0.0, 0.0, 2000.0, 1500.0)),
            "after the resize shrank to 50%, the crop's stored 4000x3000 is clamped \
             to 2000x1500 when rendered, and the overlay must draw that"
        );
    }
}

#[cfg(test)]
mod crop_tool_stack_tests {
    use super::*;
    use crate::modifiers::ModifierKind;
    use crate::modifiers::kinds::Crop;

    fn crop(x: f32, y: f32, w: f32, h: f32) -> Modifier {
        Modifier::new(ModifierKind::Crop(Crop {
            x,
            y,
            width: w,
            height: h,
        }))
    }

    fn two_crops(selected: Option<usize>) -> ViewProgram {
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(vec![0u8; 4000 * 3000 * 4], 4000, 3000));
        p.modifiers_mut().push(crop(1000.0, 0.0, 2000.0, 3000.0));
        p.modifiers_mut().push(crop(0.0, 0.0, 1000.0, 1500.0));
        p.set_bounds(Rectangle::new(
            iced::Point::ORIGIN,
            iced::Size::new(1600.0, 1200.0),
        ));
        p.crop_tool_active = true;
        p.selected_modifier = selected;
        p
    }

    fn overlay_corners_in_source(p: &ViewProgram, idx: usize) -> (Vec2, Vec2) {
        let (x, y, w, h) = p.crop_overlay_rect(idx).expect("a crop");
        let (bw, bh) = p.crop_overlay_bounds(idx).expect("bounds");
        let to_src = |u: f32, v: f32| {
            let screen = p
                .image_uv_to_screen(vec2(u / bw, v / bh))
                .expect("on screen");
            p.screen_to_image_coords(screen).expect("on the image")
        };
        (to_src(x, y), to_src(x + w, y + h))
    }

    fn close(a: Vec2, b: Vec2) -> bool {
        (a - b).abs().max_element() < 1.0
    }

    #[test]
    fn the_overlay_of_a_second_crop_sits_on_the_region_it_keeps() {
        for selected in [Some(1), None] {
            let p = two_crops(selected);
            let (tl, br) = overlay_corners_in_source(&p, 1);
            assert!(
                close(tl, vec2(1000.0, 0.0)) && close(br, vec2(2000.0, 1500.0)),
                "selected={selected:?}: the second crop keeps source (1000,0)-(2000,1500) \
                 but its overlay is drawn over {tl:?}-{br:?}"
            );
        }
    }

    #[test]
    fn the_overlay_of_a_first_crop_sits_on_the_region_it_keeps() {
        let p = two_crops(Some(0));
        let (tl, br) = overlay_corners_in_source(&p, 0);
        assert!(
            close(tl, vec2(1000.0, 0.0)) && close(br, vec2(3000.0, 3000.0)),
            "the first crop keeps source (1000,0)-(3000,3000) but its overlay is \
             drawn over {tl:?}-{br:?}"
        );
    }
}

#[cfg(test)]
mod raster_cache_tests {
    use super::*;
    use crate::modifiers::ModifierKind;
    use crate::modifiers::kinds::{Crop, Drawing, Stroke, Text};
    use crate::modifiers::{drawing_raster, text_raster};

    const W: u32 = 400;
    const H: u32 = 300;

    fn exported(p: &ViewProgram, src: &[u8]) -> Vec<u8> {
        let text = text_raster::build_layers(&p.modifiers, W, H);
        let drawing = drawing_raster::build_layers(&p.modifiers, W, H);
        let views: Vec<_> = drawing
            .iter()
            .map(|l| l.as_ref().map(|r| r.view()))
            .collect();
        cpu::render_full(&p.modifiers, &text, &views, src, W, H)
    }

    fn viewed(p: &ViewProgram, src: &[u8]) -> Vec<u8> {
        p.with_rasters(W, H, |text, drawing| {
            cpu::render_full(&p.modifiers, text, drawing, src, W, H)
        })
    }

    fn set_crop(p: &mut ViewProgram, w: f32, h: f32) {
        if let Some(c) = p.modifiers_mut()[0].kind.as_crop_mut() {
            *c = Crop {
                x: 0.0,
                y: 0.0,
                width: w,
                height: h,
            };
        }
    }

    #[test]
    fn the_views_cached_layers_match_the_exported_ones_after_a_crop() {
        let src = vec![0u8; (W * H * 4) as usize];
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(src.clone(), W, H));
        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Crop(Crop::default())));
        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Drawing(Drawing {
                strokes: vec![Stroke {
                    cap: Default::default(),
                    radius: 0.0,
                    shape: Default::default(),
                    fill: false,
                    erase: false,
                    points: vec![[0.5, 0.5]],
                    size: 40.0,
                    hardness: 1.0,
                    opacity: 1.0,
                    color: [1.0, 0.0, 0.0],
                }],
            })));
        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Text(Text {
                content: "HH".into(),
                size: 40.0,
                y: 0.25,
                ..Default::default()
            })));

        for (w, h) in [(400.0, 300.0), (200.0, 300.0), (400.0, 100.0)] {
            set_crop(&mut p, w, h);
            assert!(
                viewed(&p, &src) == exported(&p, &src),
                "crop {w}x{h}: the eyedropper and histogram see different text or \
                 drawing layers than export renders, so the view cache was built \
                 for another stage size"
            );
        }
    }
}

#[cfg(test)]
mod stage_uv_tests {
    use super::*;
    use crate::modifiers::ModifierKind;
    use crate::modifiers::kinds::{Crop, Drawing, Resize, ResizeFilter, ResizeMode};

    fn drawing() -> Modifier {
        Modifier::new(ModifierKind::Drawing(Drawing::default()))
    }

    fn right_half() -> Modifier {
        Modifier::new(ModifierKind::Crop(Crop {
            x: 200.0,
            y: 0.0,
            width: 200.0,
            height: 300.0,
        }))
    }

    fn half() -> Modifier {
        Modifier::new(ModifierKind::Resize(Resize {
            mode: ResizeMode::Percent,
            width: 50.0,
            height: 50.0,
            filter: ResizeFilter::Bilinear,
            lock_aspect: true,
        }))
    }

    fn program(stack: Vec<Modifier>) -> ViewProgram {
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(vec![0u8; 400 * 300 * 4], 400, 300));
        p.modifiers_mut().extend(stack);
        p.set_bounds(Rectangle::new(
            iced::Point::ORIGIN,
            iced::Size::new(800.0, 600.0),
        ));
        p.fit();
        p
    }

    fn screen_center(p: &ViewProgram) -> Vec2 {
        p.image_uv_to_screen(vec2(0.5, 0.5)).expect("on screen")
    }

    #[test]
    fn a_click_lands_where_the_drawing_stage_will_paint_it() {
        let cases = [
            (
                "drawing then crop",
                vec![drawing(), right_half()],
                0,
                vec2(0.75, 0.5),
            ),
            (
                "drawing then resize",
                vec![drawing(), half()],
                0,
                vec2(0.5, 0.5),
            ),
            (
                "crop then drawing",
                vec![right_half(), drawing()],
                1,
                vec2(0.5, 0.5),
            ),
        ];
        for (label, stack, idx, want) in cases {
            let p = program(stack);
            let center = screen_center(&p);
            let uv = p.screen_to_stage_uv(idx, center).expect("on the image");
            assert!(
                (uv - want).abs().max_element() < 1e-3,
                "{label}: the visible center is stage uv {want:?}, but the stroke \
                 is stored at {uv:?}"
            );
            let back = p.stage_uv_to_screen(idx, uv).expect("on screen");
            assert!(
                (back - center).abs().max_element() < 0.5,
                "{label}: stage uv {uv:?} maps back to {back:?}, not the click at {center:?}"
            );
        }
    }

    #[test]
    fn the_brush_ring_matches_the_dab_it_paints() {
        for (label, stack, idx, doc_per_stage) in [
            ("drawing then crop", vec![drawing(), right_half()], 0, 1.0),
            ("crop then drawing", vec![right_half(), drawing()], 1, 1.0),
            ("drawing then resize", vec![drawing(), half()], 0, 0.5),
        ] {
            let p = program(stack);
            let uv = p
                .screen_to_stage_uv(idx, screen_center(&p))
                .expect("on the image");
            let ring = p.stage_length_on_screen(idx, uv, 40.0).expect("on screen");
            let want = 40.0 * doc_per_stage * p.scale();
            assert!(
                (ring - want).abs() < 0.5,
                "{label}: a 40px brush covers {want} screen px but its ring spans {ring}"
            );
        }
    }
}
