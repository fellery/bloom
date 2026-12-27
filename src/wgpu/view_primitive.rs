//! The prepared frame handed to the renderer.
//!
//! doc_region is the source rect the document stands for, the whole image unless
//! a crop narrowed it. The tiler lays each tile's quad out across that region
//! rather than the full source: laying them over the source while the view
//! scales for a smaller document stretches the picture.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use glam::{Vec2, vec2};
use iced::{
    Rectangle,
    wgpu::{CommandEncoder, Device, Queue, TextureView},
    widget::shader::{Primitive, Viewport},
};

use crate::{
    modifiers::Modifier,
    wgpu::{
        error::ViewError,
        media::image_data::ImageData,
        passes::{checkerboard::CheckerboardUniforms, pixel_grid::PixelGridUniforms},
        view_pipeline::{DisplayUniforms, ViewPipeline},
    },
};

#[derive(Debug)]
pub struct ViewPrimitive {
    pub uniforms: DisplayUniforms,
    pub image: Option<Arc<ImageData>>,
    pub media: u64,
    pub scale: f32,
    pub pan_ndc: Vec2,
    pub rotation: u8,
    pub mirrored: bool,
    pub bounds: Rectangle,
    pub show_checkerboard: bool,
    pub checker_uniforms: CheckerboardUniforms,
    pub grid: Option<PixelGridUniforms>,
    pub mipmap_zoom_out: bool,
    pub smooth_zoom_in: bool,
    pub modifiers: Arc<Vec<Modifier>>,
    pub doc_region: [f32; 4],
    pub doc_size: Vec2,
    pub dirty: bool,
    pub pre_clear_gpu: Arc<std::sync::atomic::AtomicBool>,
    pub reprocess_pending: Arc<std::sync::atomic::AtomicBool>,
}

impl Primitive for ViewPrimitive {
    type Pipeline = ViewPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &Device,
        queue: &Queue,
        _bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        if self
            .pre_clear_gpu
            .compare_exchange(true, false, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            pipeline.clear_source(device);
        }

        pipeline.mipmap_zoom_out = self.mipmap_zoom_out;
        if let Some(image) = &self.image
            && pipeline.needs_upload(self.media, image)
            && let Err(e) = pipeline.upload_image(device, queue, self.media, image)
        {
            match e {
                ViewError::Gpu(_) => super::gpu_log::report(
                    &format!(
                        "could not upload a {}x{} image: {e}",
                        image.width, image.height
                    ),
                    "The GPU could not hold this picture. Details are in gpu.log.",
                ),
                _ => eprintln!("upload_image failed: {e}"),
            }
            return;
        }
        pipeline.update(
            device,
            queue,
            self.scale,
            viewport.scale_factor(),
            &self.uniforms,
            vec2(self.bounds.width, self.bounds.height),
            self.pan_ndc,
            self.rotation,
            self.mirrored,
            self.doc_region,
            self.doc_size,
        );
        if self.show_checkerboard {
            pipeline.update_checkerboard(queue, self.checker_uniforms);
        }
        if let Some(mut grid) = self.grid {
            let sf = viewport.scale_factor();
            grid.viewport = grid.viewport.map(|v| v * sf);
            pipeline.update_pixel_grid(queue, &grid);
        }
        pipeline.prepare_modifiers(device, queue, &self.modifiers, self.dirty);
        self.reprocess_pending
            .store(pipeline.reprocess_pending(), Ordering::Release);
    }

    fn render(
        &self,
        pipeline: &Self::Pipeline,
        encoder: &mut CommandEncoder,
        target: &TextureView,
        clip_bounds: &Rectangle<u32>,
    ) {
        if self.show_checkerboard {
            pipeline.render_checkerboard(encoder, target, clip_bounds, &self.bounds);
        }
        pipeline.render_display(
            encoder,
            target,
            clip_bounds,
            &self.bounds,
            self.smooth_zoom_in,
        );
        if self.grid.is_some() {
            pipeline.render_pixel_grid(encoder, target, clip_bounds, &self.bounds);
        }
    }
}
