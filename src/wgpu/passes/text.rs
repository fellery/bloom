//! Text rendering through an MSDF glyph atlas.
//!
//! Glyphs are rasterized once into a shared atlas and tracked by a residency
//! map from glyph key to UV rect, so repeated characters cost a lookup rather
//! than a re-raster.
//!
//! Signed distance fields are used so text stays sharp at any zoom without
//! re-rasterizing per scale, which matters because the viewport zooms freely.

use bytemuck::{Pod, Zeroable};
use std::collections::HashMap;

use iced::wgpu::{
    BindGroupDescriptor, BindGroupEntry, BindGroupLayout, BindGroupLayoutDescriptor,
    BindGroupLayoutEntry, BindingResource, BindingType, BlendState, Buffer, BufferBindingType,
    BufferUsages, ColorTargetState, ColorWrites, CommandEncoder, Device, FragmentState, LoadOp,
    MultisampleState, Operations, PipelineCompilationOptions, PipelineLayoutDescriptor,
    PrimitiveState, PrimitiveTopology, Queue, RenderPassColorAttachment, RenderPassDescriptor,
    RenderPipeline, RenderPipelineDescriptor, Sampler, SamplerBindingType, ShaderModuleDescriptor,
    ShaderSource, ShaderStages, StoreOp, TexelCopyBufferLayout, Texture, TextureFormat,
    TextureSampleType, TextureUsages, TextureView, TextureViewDimension, VertexAttribute,
    VertexBufferLayout, VertexState, VertexStepMode,
};
use std::borrow::Cow;

use crate::{
    modifiers::{
        gpu::{TileInfo, UvRect},
        kinds::Text,
        text_render,
    },
    wgpu::gpu,
};

const SDF_TILE: u32 = text_render::SDF_TILE;
const ATLAS_START: u32 = 2048;
const PX_RANGE: f32 = text_render::SDF_PX_RANGE;

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct GlyphInstance {
    rect: [f32; 4],
    uv: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct TextUniforms {
    anchor: [f32; 2],
    block_size: [f32; 2],
    pivot: [f32; 2],
    tile_origin: [f32; 2],
    tile_size: [f32; 2],
    block_min: [f32; 2],
    rotation: f32,
    opacity: f32,
    px_range: f32,
    _pad0: f32,
    color: [f32; 4],
    proc_origin: [f32; 2],
    proc_size: [f32; 2],
    src_origin: [f32; 2],
    src_size: [f32; 2],
}

pub struct TextLayer {
    generation: u64,
    instances: Buffer,
    instance_count: u32,
    block_min: [f32; 2],
    block_w: f32,
    block_h: f32,
    x: f32,
    y: f32,
    rotation: f32,
    opacity: f32,
    color: [f32; 3],
}

impl TextLayer {
    #[cfg(test)]
    pub(crate) fn glyph_count(&self) -> u32 {
        self.instance_count
    }

    /// The atlas generation this layer's glyph coordinates belong to.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn refresh_transform(&mut self, text: &Text) {
        self.x = text.x;
        self.y = text.y;
        self.rotation = text.rotation;
        self.opacity = text.opacity;
        self.color = [text.r, text.g, text.b];
    }
}

struct Atlas {
    _texture: Texture,
    view: TextureView,
    side: u32,
    cols: u32,
    next: u32,
    residency: HashMap<text_render::SdfKey, [f32; 4]>,
    /// Bumped each time the atlas is emptied; layers built before it point at
    /// slots that now hold other glyphs.
    generation: u64,
}

impl Atlas {
    fn new(device: &Device, side: u32) -> Self {
        let texture = gpu::texture_2d(
            device,
            side,
            side,
            TextureFormat::Rgba8Unorm,
            TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            Some("text-msdf-atlas"),
        );
        let view = texture.create_view(&Default::default());
        Self {
            _texture: texture,
            view,
            side,
            cols: side / SDF_TILE,
            next: 0,
            residency: HashMap::new(),
            generation: 0,
        }
    }

    fn capacity(&self) -> u32 {
        self.cols * self.cols
    }

    fn clear(&mut self) {
        self.next = 0;
        self.residency.clear();
        self.generation += 1;
    }

    fn ensure(
        &mut self,
        queue: &Queue,
        key: text_render::SdfKey,
        sdf: &text_render::GlyphSdf,
    ) -> Option<[f32; 4]> {
        if let Some(uv) = self.residency.get(&key) {
            return Some(*uv);
        }
        if self.next >= self.capacity() || sdf.width > SDF_TILE || sdf.height > SDF_TILE {
            return None;
        }
        let slot = self.next;
        self.next += 1;
        let cx = (slot % self.cols) * SDF_TILE;
        let cy = (slot / self.cols) * SDF_TILE;

        let mut rgba = vec![0u8; (sdf.width * sdf.height * 4) as usize];
        for (i, px) in sdf.data.chunks_exact(3).enumerate() {
            rgba[i * 4] = px[0];
            rgba[i * 4 + 1] = px[1];
            rgba[i * 4 + 2] = px[2];
            rgba[i * 4 + 3] = 255;
        }

        queue.write_texture(
            iced::wgpu::TexelCopyTextureInfo {
                texture: &self._texture,
                mip_level: 0,
                origin: iced::wgpu::Origin3d { x: cx, y: cy, z: 0 },
                aspect: iced::wgpu::TextureAspect::All,
            },
            &rgba,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(sdf.width * 4),
                rows_per_image: Some(sdf.height),
            },
            iced::wgpu::Extent3d {
                width: sdf.width,
                height: sdf.height,
                depth_or_array_layers: 1,
            },
        );

        let s = self.side as f32;
        let uv = [
            cx as f32 / s,
            cy as f32 / s,
            sdf.width as f32 / s,
            sdf.height as f32 / s,
        ];
        self.residency.insert(key, uv);
        Some(uv)
    }
}

pub struct TextPass {
    pipeline: RenderPipeline,
    composite_pipeline: RenderPipeline,
    bgl: BindGroupLayout,
    composite_bgl: BindGroupLayout,
    sampler: Sampler,
    atlas: Atlas,
}

impl TextPass {
    pub fn new(device: &Device, format: TextureFormat) -> Self {
        let bgl = gpu::standard_bind_group_layout(
            device,
            ShaderStages::VERTEX_FRAGMENT,
            Some("text-sdf-bgl"),
        );

        let shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("text-sdf-shader"),
            source: ShaderSource::Wgsl(Cow::Borrowed(include_str!("../shaders/text_sdf.wgsl"))),
        });
        let layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("text-sdf-layout"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });

        let instance_layout = VertexBufferLayout {
            array_stride: std::mem::size_of::<GlyphInstance>() as u64,
            step_mode: VertexStepMode::Instance,
            attributes: &[
                VertexAttribute {
                    format: iced::wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 0,
                },
                VertexAttribute {
                    format: iced::wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 1,
                },
            ],
        };

        let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("text-sdf-pipeline"),
            layout: Some(&layout),
            vertex: VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[instance_layout],
                compilation_options: PipelineCompilationOptions::default(),
            },
            primitive: PrimitiveState {
                topology: PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: MultisampleState::default(),
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(ColorTargetState {
                    format,
                    blend: Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: ColorWrites::ALL,
                })],
                compilation_options: PipelineCompilationOptions::default(),
            }),
            cache: None,
            multiview: None,
        });

        let texture_entry = |binding: u32| BindGroupLayoutEntry {
            binding,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let composite_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("text-composite-bgl"),
            entries: &[
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Buffer {
                        ty: BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                texture_entry(1),
                texture_entry(2),
                BindGroupLayoutEntry {
                    binding: 3,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let composite_pipeline = gpu::fullscreen_pipeline(
            device,
            include_str!("../shaders/text_composite.wgsl"),
            Some("text-composite-pipeline"),
            PrimitiveTopology::TriangleStrip,
            format,
            BlendState::REPLACE,
            &composite_bgl,
        );

        let sampler = device.create_sampler(&iced::wgpu::SamplerDescriptor {
            label: Some("text-sdf-sampler"),
            address_mode_u: iced::wgpu::AddressMode::ClampToEdge,
            address_mode_v: iced::wgpu::AddressMode::ClampToEdge,
            mag_filter: iced::wgpu::FilterMode::Linear,
            min_filter: iced::wgpu::FilterMode::Linear,
            mipmap_filter: iced::wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let atlas = Atlas::new(device, ATLAS_START);

        Self {
            pipeline,
            composite_pipeline,
            bgl,
            composite_bgl,
            sampler,
            atlas,
        }
    }

    pub fn build_layer(
        &mut self,
        device: &Device,
        queue: &Queue,
        text: &Text,
    ) -> Option<TextLayer> {
        if text.content.is_empty() || text.opacity <= 0.0 {
            return None;
        }

        let shaped = text_render::shape_glyphs(text);
        if shaped.is_empty() {
            return None;
        }
        let (block_w, block_h) = shaped.bbox();

        // When this text's new glyphs do not fit, start a fresh atlas, twice
        // as large while the device allows, rather than drop them. Layers built
        // earlier see the new generation and rebuild.
        let missing: std::collections::HashSet<_> = shaped
            .glyphs
            .iter()
            .map(|g| g.key)
            .filter(|k| !self.atlas.residency.contains_key(k))
            .collect();
        if self.atlas.next as usize + missing.len() > self.atlas.capacity() as usize {
            let max_side = device.limits().max_texture_dimension_2d.min(8192);
            let side = (self.atlas.side * 2).min(max_side);
            if side > self.atlas.side {
                let generation = self.atlas.generation + 1;
                self.atlas = Atlas::new(device, side);
                self.atlas.generation = generation;
            } else {
                self.atlas.clear();
            }
        }

        let mut instances: Vec<GlyphInstance> = Vec::with_capacity(shaped.glyphs.len());
        for g in &shaped.glyphs {
            let Some(uv) = self.atlas.ensure(queue, g.key, &g.sdf) else {
                continue;
            };
            instances.push(GlyphInstance {
                rect: [g.x, g.y, g.w, g.h],
                uv,
            });
        }
        if instances.is_empty() {
            return None;
        }

        let instances_buf = device.create_buffer(&iced::wgpu::BufferDescriptor {
            label: Some("text-sdf-instances"),
            size: (instances.len() * std::mem::size_of::<GlyphInstance>()) as u64,
            usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&instances_buf, 0, bytemuck::cast_slice(&instances));

        Some(TextLayer {
            generation: self.atlas.generation,
            instances: instances_buf,
            instance_count: instances.len() as u32,
            block_min: [shaped.min_x, shaped.min_y],
            block_w,
            block_h,
            x: text.x,
            y: text.y,
            rotation: text.rotation,
            opacity: text.opacity,
            color: [text.r, text.g, text.b],
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        device: &Device,
        queue: &Queue,
        encoder: &mut CommandEncoder,
        uniform_buffer: &Buffer,
        layer: &TextLayer,
        tile: &TileInfo,
        proc: UvRect,
        src: UvRect,
        input: &TextureView,
        glyphs: &TextureView,
        output: &TextureView,
    ) {
        let full_w = tile.full_w as f32;
        let full_h = tile.full_h as f32;
        let uniforms = TextUniforms {
            anchor: [layer.x * full_w, layer.y * full_h],
            block_size: [layer.block_w, layer.block_h],
            pivot: [0.5, 0.5],
            tile_origin: [proc.origin[0] * full_w, proc.origin[1] * full_h],
            tile_size: [proc.size[0] * full_w, proc.size[1] * full_h],
            block_min: layer.block_min,
            rotation: layer.rotation.to_radians(),
            opacity: layer.opacity,
            px_range: PX_RANGE,
            _pad0: 0.0,
            color: [layer.color[0], layer.color[1], layer.color[2], 1.0],
            proc_origin: proc.origin,
            proc_size: proc.size,
            src_origin: src.origin,
            src_size: src.size,
        };
        gpu::write_uniform(queue, uniform_buffer, &uniforms);

        let bg = gpu::standard_bind_group(
            device,
            &self.bgl,
            uniform_buffer,
            &self.atlas.view,
            &self.sampler,
            Some("text-sdf-bg"),
        );

        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("text-sdf-pass"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: glyphs,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(iced::wgpu::Color::TRANSPARENT),
                        store: StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.set_vertex_buffer(0, layer.instances.slice(..));
            pass.draw(0..4, 0..layer.instance_count);
        }

        let composite_bg = device.create_bind_group(&BindGroupDescriptor {
            label: Some("text-composite-bg"),
            layout: &self.composite_bgl,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: uniform_buffer.as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::TextureView(input),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::TextureView(glyphs),
                },
                BindGroupEntry {
                    binding: 3,
                    resource: BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
            label: Some("text-composite-pass"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: output,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(iced::wgpu::Color::TRANSPARENT),
                    store: StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&self.composite_pipeline);
        pass.set_bind_group(0, &composite_bg, &[]);
        pass.draw(0..4, 0..1);
    }

    pub fn uniform_buffer(&self, device: &Device) -> Buffer {
        gpu::uniform_buffer::<TextUniforms>(device, Some("text-sdf-uniform"))
    }

    pub fn atlas_generation(&self) -> u64 {
        self.atlas.generation
    }

    #[cfg(test)]
    pub(crate) fn shrink_atlas_for_test(&mut self, device: &Device, side: u32) {
        self.atlas = Atlas::new(device, side);
    }
}
