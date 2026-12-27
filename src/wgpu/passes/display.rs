//! The final blit of a rendered texture to the surface.

use iced::wgpu::{
    BindGroup, BindGroupLayout, BlendState, Buffer, Device, PrimitiveTopology, RenderPass,
    RenderPipeline, Sampler, ShaderStages, TextureFormat, TextureView,
};

use crate::wgpu::gpu;

pub struct DisplayPass {
    pipeline: RenderPipeline,
    filtered_pipeline: RenderPipeline,
    bind_group_layout: BindGroupLayout,
}

impl DisplayPass {
    pub fn new(device: &Device, format: TextureFormat) -> Self {
        let bind_group_layout = gpu::standard_bind_group_layout(
            device,
            ShaderStages::VERTEX_FRAGMENT,
            Some("display-bgl"),
        );
        let pipeline = gpu::fullscreen_pipeline(
            device,
            include_str!("../shaders/display.wgsl"),
            Some("display-pipeline"),
            PrimitiveTopology::TriangleStrip,
            format,
            BlendState::ALPHA_BLENDING,
            &bind_group_layout,
        );
        let filtered_pipeline = gpu::fullscreen_pipeline_with(
            device,
            include_str!("../shaders/display.wgsl"),
            "fs_filtered",
            Some("display-filtered-pipeline"),
            PrimitiveTopology::TriangleStrip,
            format,
            BlendState::ALPHA_BLENDING,
            &bind_group_layout,
        );

        Self {
            pipeline,
            filtered_pipeline,
            bind_group_layout,
        }
    }

    pub fn create_bind_group(
        &self,
        device: &Device,
        uniform_buffer: &Buffer,
        texture_view: &TextureView,
        sampler: &Sampler,
        label: Option<&str>,
    ) -> BindGroup {
        gpu::standard_bind_group(
            device,
            &self.bind_group_layout,
            uniform_buffer,
            texture_view,
            sampler,
            label,
        )
    }

    /// Draws one texture. `filtered` must match the bind group's sampler: a
    /// nearest sampler is used as is, any other is replaced by premultiplied
    /// filtering in the shader.
    pub fn draw<'a>(
        &'a self,
        pass: &mut RenderPass<'a>,
        bind_group: &'a BindGroup,
        filtered: bool,
    ) {
        pass.set_pipeline(if filtered {
            &self.filtered_pipeline
        } else {
            &self.pipeline
        });
        pass.set_bind_group(0, bind_group, &[]);
        pass.draw(0..4, 0..1);
    }
}

#[cfg(test)]
pub(crate) mod straight_alpha_tests {
    use super::DisplayPass;
    use crate::wgpu::gpu;
    use crate::wgpu::test_device::{GPU_LOCK, try_device};
    use crate::wgpu::view_pipeline::DisplayUniforms;
    use glam::Mat4;
    use iced::wgpu::{
        CommandEncoderDescriptor, Device, Extent3d, Queue, RenderPassColorAttachment,
        RenderPassDescriptor, Texture, TextureDescriptor, TextureDimension, TextureFormat,
        TextureUsages,
    };

    const FMT: TextureFormat = TextureFormat::Rgba8Unorm;

    pub(crate) fn texture(
        device: &Device,
        w: u32,
        h: u32,
        mips: u32,
        usage: TextureUsages,
    ) -> Texture {
        device.create_texture(&TextureDescriptor {
            label: Some("straight-alpha-test"),
            size: Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: mips,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: FMT,
            usage,
            view_formats: &[],
        })
    }

    fn upload(queue: &Queue, tex: &Texture, w: u32, h: u32, px: &[u8]) {
        queue.write_texture(
            tex.as_image_copy(),
            px,
            iced::wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
    }

    pub(crate) fn read(
        device: &Device,
        queue: &Queue,
        tex: &Texture,
        mip: u32,
        w: u32,
        h: u32,
    ) -> Vec<u8> {
        let row = (w * 4).div_ceil(256) * 256;
        let buf = gpu::readback_buffer(device, (row * h) as u64, Some("straight-alpha-read"));
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        enc.copy_texture_to_buffer(
            iced::wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: mip,
                origin: iced::wgpu::Origin3d::ZERO,
                aspect: iced::wgpu::TextureAspect::All,
            },
            iced::wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: iced::wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(h),
                },
            },
            Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([enc.finish()]);
        let raw = gpu::read_buffer_blocking(device, &buf);
        (0..h)
            .flat_map(|y| raw[(y * row) as usize..(y * row + w * 4) as usize].to_vec())
            .collect()
    }

    /// Opaque white columns between fully transparent black ones.
    fn stripes(w: u32, h: u32) -> Vec<u8> {
        (0..w * h)
            .flat_map(|i| {
                if i % 2 == 0 {
                    [255, 255, 255, 255]
                } else {
                    [0, 0, 0, 0]
                }
            })
            .collect()
    }

    #[test]
    fn a_mip_of_white_beside_transparency_stays_white() {
        let _serialize = GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some((device, queue)) = try_device() else {
            return;
        };
        let (w, h) = (8, 8);
        let tex = texture(
            &device,
            w,
            h,
            2,
            TextureUsages::TEXTURE_BINDING
                | TextureUsages::RENDER_ATTACHMENT
                | TextureUsages::COPY_DST
                | TextureUsages::COPY_SRC,
        );
        upload(&queue, &tex, w, h, &stripes(w, h));
        let (blit, bgl) = gpu::blit_pipeline(&device, FMT);
        let sampler = device.create_sampler(&iced::wgpu::SamplerDescriptor {
            mag_filter: iced::wgpu::FilterMode::Linear,
            min_filter: iced::wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        gpu::generate_hw_mipmaps(&mut enc, &device, &tex, 2, FMT, &blit, &bgl, &sampler);
        queue.submit([enc.finish()]);

        let mip = read(&device, &queue, &tex, 1, w / 2, h / 2);
        for px in mip.chunks_exact(4) {
            assert!(
                px[3].abs_diff(128) <= 1,
                "half the texels are opaque: {px:?}"
            );
            assert!(
                px[0] >= 253,
                "the mip mixed in the color of invisible texels: {px:?}"
            );
        }
    }

    #[test]
    fn smooth_display_of_white_beside_transparency_has_no_dark_fringe() {
        let _serialize = GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some((device, queue)) = try_device() else {
            return;
        };
        let (w, h) = (4, 1);
        let src = texture(
            &device,
            w,
            h,
            1,
            TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        );
        upload(&queue, &src, w, h, &stripes(w, h));
        let (tw, th) = (32, 1);
        let target = texture(
            &device,
            tw,
            th,
            1,
            TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        );

        let display = DisplayPass::new(&device, FMT);
        let uniforms = DisplayUniforms {
            transform: Mat4::IDENTITY,
            crop_uv: [0.0, 0.0, 1.0, 1.0],
        };
        let ubuf = gpu::uniform_buffer::<DisplayUniforms>(&device, None);
        gpu::write_uniform(&queue, &ubuf, &uniforms);
        let sampler = device.create_sampler(&iced::wgpu::SamplerDescriptor {
            mag_filter: iced::wgpu::FilterMode::Linear,
            min_filter: iced::wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let view = src.create_view(&Default::default());
        let bg = display.create_bind_group(&device, &ubuf, &view, &sampler, None);
        let target_view = target.create_view(&Default::default());
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        {
            let mut pass = enc.begin_render_pass(&RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    ops: iced::wgpu::Operations {
                        load: iced::wgpu::LoadOp::Clear(iced::wgpu::Color::TRANSPARENT),
                        store: iced::wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            display.draw(&mut pass, &bg, true);
        }
        queue.submit([enc.finish()]);

        let out = read(&device, &queue, &target, 0, tw, th);
        let mut partial = 0;
        for px in out.chunks_exact(4) {
            if px[3] > 20 && px[3] < 235 {
                partial += 1;
            }
            assert!(
                px[0].abs_diff(px[3]) <= 2,
                "white over nothing should blend to (a, a): {px:?}"
            );
        }
        assert!(partial > 4, "the test needs edges that are partly covered");
    }
}
