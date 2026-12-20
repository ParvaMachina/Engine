//! wgpu painter: one instanced-quad pipeline for rectangles and glyphs, a
//! CPU-rasterized (swash) glyph atlas, and the retained-tree paint walk.

use std::collections::HashMap;

use bytemuck::{Pod, Zeroable};
use parley::{Layout, PositionedLayoutItem};
use swash::FontRef;
use swash::scale::{Render, ScaleContext, Source};
use swash::zeno::Format;

use crate::layout;
use crate::tree::{Color, Content, Rect};
use crate::widgets::{Ui, pal};

const ATLAS_SIZE: u32 = 2048;
const INITIAL_INSTANCES: usize = 4096;

/// One GPU instance: 24 floats (96 bytes).
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Instance {
    pos: [f32; 2],
    size: [f32; 2],
    uv: [f32; 4],
    color: [f32; 4],
    clip: [f32; 4],
    border_color: [f32; 4],
    params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    viewport: [f32; 2],
    pad: [f32; 2],
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    font_id: u64,
    font_index: u32,
    glyph: u32,
    size_bits: u32,
    coords_hash: u64,
}

#[derive(Clone, Copy)]
struct GlyphEntry {
    /// Atlas texel rectangle.
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    /// Offset of the bitmap's top-left from the glyph origin.
    left: i32,
    top: i32,
}

/// Painter counters, reported by the benchmark.
#[derive(Clone, Copy, Debug, Default)]
pub struct PaintStats {
    pub instances: usize,
    pub glyphs_rasterized: u64,
    pub atlas_resets: u64,
    pub instance_capacity: usize,
}

/// Instanced-quad painter with a glyph atlas.
pub struct Painter {
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    globals: wgpu::Buffer,
    instance_buffer: wgpu::Buffer,
    atlas: wgpu::Texture,
    instances: Vec<Instance>,
    capacity: usize,
    viewport: [f32; 2],
    // Atlas packing (shelf) and glyph cache.
    glyphs: HashMap<GlyphKey, Option<GlyphEntry>>,
    shelf_x: u32,
    shelf_y: u32,
    shelf_h: u32,
    scale_cx: ScaleContext,
    pub stats: PaintStats,
}

impl Painter {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ui.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/ui.wgsl").into()),
        });
        let atlas = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_SIZE,
                height: ATLAS_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let atlas_view = atlas.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atlas sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui bind group layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui bind group"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: globals.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&atlas_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ui pipeline layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let attributes = wgpu::vertex_attr_array![
            0 => Float32x2,
            1 => Float32x2,
            2 => Float32x4,
            3 => Float32x4,
            4 => Float32x4,
            5 => Float32x4,
            6 => Float32x4,
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ui pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Instance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attributes,
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let instance_buffer = Self::make_instance_buffer(device, INITIAL_INSTANCES);
        Self {
            pipeline,
            bind_group,
            globals,
            instance_buffer,
            atlas,
            instances: Vec::with_capacity(INITIAL_INSTANCES),
            capacity: INITIAL_INSTANCES,
            viewport: [1.0, 1.0],
            glyphs: HashMap::new(),
            shelf_x: 1,
            shelf_y: 1,
            shelf_h: 0,
            scale_cx: ScaleContext::new(),
            stats: PaintStats::default(),
        }
    }

    fn make_instance_buffer(device: &wgpu::Device, count: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("instances"),
            size: (count * std::mem::size_of::<Instance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Starts a frame for a target of `width` x `height` pixels.
    pub fn begin(&mut self, width: u32, height: u32) {
        self.viewport = [width as f32, height as f32];
        self.instances.clear();
    }

    /// Queues a filled / bordered rounded rectangle.
    pub fn rect(
        &mut self,
        r: Rect,
        clip: Rect,
        fill: Option<Color>,
        border: Option<(Color, f32)>,
        radius: f32,
    ) {
        let visible = r.intersect(&clip);
        if visible.is_empty() || (fill.is_none() && border.is_none()) {
            return;
        }
        let (bc, bw) = border.unwrap_or((Color([0.0; 4]), 0.0));
        self.instances.push(Instance {
            pos: [r.x, r.y],
            size: [r.w, r.h],
            uv: [0.0; 4],
            color: fill.map(|c| c.0).unwrap_or([0.0; 4]),
            clip: [clip.x, clip.y, clip.right(), clip.bottom()],
            border_color: bc.0,
            params: [radius, bw, 0.0, 0.0],
        });
    }

    /// Queues a shaped text layout with its top-left at `(x, y)`.
    pub fn glyphs(
        &mut self,
        queue: &wgpu::Queue,
        layout: &Layout<()>,
        x: f32,
        y: f32,
        color: Color,
        clip: Rect,
    ) {
        if clip.is_empty() {
            return;
        }
        for line in layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(run) = item else {
                    continue;
                };
                let font = run.run().font();
                let size = run.run().font_size();
                let coords: Vec<i16> = run
                    .run()
                    .normalized_coords()
                    .iter()
                    .map(|c| c.to_bits())
                    .collect();
                let coords_hash = coords.iter().fold(0u64, |h, c| {
                    h.wrapping_mul(31).wrapping_add(*c as u16 as u64)
                });
                for g in run.positioned_glyphs() {
                    let key = GlyphKey {
                        font_id: font.data.id(),
                        font_index: font.index,
                        glyph: g.id,
                        size_bits: size.to_bits(),
                        coords_hash,
                    };
                    let entry = match self.glyphs.get(&key) {
                        Some(e) => *e,
                        None => {
                            let e = self.rasterize(queue, &key, font, size, &coords);
                            self.glyphs.insert(key, e);
                            e
                        }
                    };
                    let Some(e) = entry else { continue };
                    let gx = (x + g.x).round() + e.left as f32;
                    let gy = (y + g.y).round() - e.top as f32;
                    let inv = 1.0 / ATLAS_SIZE as f32;
                    self.instances.push(Instance {
                        pos: [gx, gy],
                        size: [e.w as f32, e.h as f32],
                        uv: [
                            e.x as f32 * inv,
                            e.y as f32 * inv,
                            (e.x + e.w) as f32 * inv,
                            (e.y + e.h) as f32 * inv,
                        ],
                        color: color.0,
                        clip: [clip.x, clip.y, clip.right(), clip.bottom()],
                        border_color: [0.0; 4],
                        params: [0.0, 0.0, 1.0, 0.0],
                    });
                }
            }
        }
    }

    fn rasterize(
        &mut self,
        queue: &wgpu::Queue,
        key: &GlyphKey,
        font: &parley::FontData,
        size: f32,
        coords: &[i16],
    ) -> Option<GlyphEntry> {
        let font_ref = FontRef::from_index(font.data.as_ref(), font.index as usize)?;
        let mut scaler = self
            .scale_cx
            .builder(font_ref)
            .size(size)
            .hint(false)
            .normalized_coords(coords)
            .build();
        let image = Render::new(&[Source::Outline])
            .format(Format::Alpha)
            .render(&mut scaler, key.glyph as u16)?;
        let (w, h) = (image.placement.width, image.placement.height);
        if w == 0 || h == 0 {
            return None;
        }
        let (x, y) = self.allocate(w, h)?;
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.atlas,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            &image.data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.stats.glyphs_rasterized += 1;
        Some(GlyphEntry {
            x,
            y,
            w,
            h,
            left: image.placement.left,
            top: image.placement.top,
        })
    }

    /// Shelf allocator with a 1 px gutter. When the atlas is full the cache is
    /// dropped; glyphs already queued this frame keep their old (possibly
    /// overwritten) texels, which the counter makes visible.
    fn allocate(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w + 2 > ATLAS_SIZE || h + 2 > ATLAS_SIZE {
            return None;
        }
        if self.shelf_x + w + 1 > ATLAS_SIZE {
            self.shelf_x = 1;
            self.shelf_y += self.shelf_h + 1;
            self.shelf_h = 0;
        }
        if self.shelf_y + h + 1 > ATLAS_SIZE {
            self.glyphs.clear();
            self.shelf_x = 1;
            self.shelf_y = 1;
            self.shelf_h = 0;
            self.stats.atlas_resets += 1;
        }
        let pos = (self.shelf_x, self.shelf_y);
        self.shelf_x += w + 1;
        self.shelf_h = self.shelf_h.max(h);
        Some(pos)
    }

    /// Uploads globals and instances (call once per frame after painting).
    pub fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        queue.write_buffer(
            &self.globals,
            0,
            bytemuck::bytes_of(&Globals {
                viewport: self.viewport,
                pad: [0.0; 2],
            }),
        );
        if self.instances.len() > self.capacity {
            self.capacity = self.instances.len().next_power_of_two();
            self.instance_buffer = Self::make_instance_buffer(device, self.capacity);
        }
        if !self.instances.is_empty() {
            queue.write_buffer(
                &self.instance_buffer,
                0,
                bytemuck::cast_slice(&self.instances),
            );
        }
        self.stats.instances = self.instances.len();
        self.stats.instance_capacity = self.capacity;
    }

    /// Records the single draw call.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if self.instances.is_empty() {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.instance_buffer.slice(..));
        pass.draw(0..6, 0..self.instances.len() as u32);
    }
}

/// Walks the retained tree and queues everything for the painter.
pub fn paint_ui(ui: &mut Ui, painter: &mut Painter, queue: &wgpu::Queue) {
    let hovered = ui.hovered;
    {
        let Ui { tree, text, .. } = ui;
        layout::visit(tree, &mut |id, rect, clip, data| {
            let bg = if hovered == Some(id) {
                data.visual.hover_bg.or(data.visual.bg)
            } else {
                data.visual.bg
            };
            painter.rect(rect, clip, bg, data.visual.border, data.visual.radius);
            if let Content::Text(spec) = &data.content {
                let (shaped, (_, th)) = text.shaped(spec);
                let tx = rect.x + spec.inset_x;
                let ty = rect.y + ((rect.h - th) * 0.5).floor().max(0.0);
                painter.glyphs(
                    queue,
                    shaped,
                    tx.round(),
                    ty,
                    spec.color,
                    clip.intersect(&rect),
                );
            }
        });
    }
    paint_input(ui, painter, queue);
}

/// Draws the editor's text, selection, preedit underline and caret.
fn paint_input(ui: &mut Ui, painter: &mut Painter, queue: &wgpu::Queue) {
    let content = ui.field_content_rect();
    if content.is_empty() {
        return;
    }
    let top = ui.field_text_top();
    let caret_on = ui.caret_on();
    let focused = ui.focused;
    let composing = ui.field.is_composing();
    // Keep the caret inside the field by scrolling the text horizontally.
    let caret = ui.field.caret_rect(1.5 * ui.scale);
    let scroll_x = caret
        .map(|c| (c.right() - content.w + 4.0 * ui.scale).max(0.0))
        .unwrap_or(0.0);
    let ox = content.x - scroll_x;
    let oy = content.y + top;
    let clip = content;

    for r in ui.field.selection_rects() {
        painter.rect(
            Rect::new(ox + r.x, oy + r.y, r.w, r.h),
            clip,
            Some(pal::SELECTION),
            None,
            0.0,
        );
    }
    let layout = ui.field.layout(&mut ui.text);
    painter.glyphs(queue, layout, ox.round(), oy.round(), pal::TEXT, clip);
    if composing {
        for r in ui.field.compose_rects(&mut ui.text) {
            painter.rect(
                Rect::new(
                    ox + r.x,
                    oy + r.bottom() - ui.scale.max(1.0),
                    r.w,
                    ui.scale.max(1.0),
                ),
                clip,
                Some(pal::ACCENT),
                None,
                0.0,
            );
        }
    }
    if focused
        && caret_on
        && let Some(c) = caret
    {
        painter.rect(
            Rect::new(ox + c.x, oy + c.y, c.w.max(1.0), c.h),
            clip,
            Some(pal::TEXT),
            None,
            0.0,
        );
    }
}
