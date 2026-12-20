//! wgpu renderer: ID raster fill + palette texture, then baked vector borders.
//!
//! Per frame: one uniform write (three dynamic-offset slots, one per wrap copy),
//! one fullscreen fill draw, and instanced border draws per visible wrap copy. Border
//! segments are grouped by 256-pixel map tile, so a view draws only the instance
//! ranges of the tiles it can see (`FrameParams::cull`).
//! Map-mode switches and ownership changes never touch the ID raster or the
//! border geometry: they are one `write_texture` on the dirty palette rows and one
//! `write_buffer` over the span of changed per-polyline styles (each `queue.write_*` call
//! allocates a staging buffer, so the number of calls matters more than their size).

use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use crate::bench;
use crate::borders::{BorderSet, SegmentTiles, TiledSegment};
use crate::camera::Camera;
use crate::gputiming::{GpuTimer, ResolveMode, TimingLayout, TimingResults};
use crate::mapgen::{IdRaster, PALETTE_SIDE, Palette};

/// Byte stride between uniform slots (the default `min_uniform_buffer_offset_alignment`).
const UNIFORM_STRIDE: usize = 256;
/// Clear / background colour; the fill shader uses the same value outside the map.
pub const BACKGROUND: [f64; 3] = [0.04, 0.05, 0.07];
/// Edge of a border tile in map pixels.
const TILE: i32 = 256;
/// Rows of the ID raster uploaded per `write_texture` call.
const UPLOAD_ROWS: u32 = 256;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    center: [f32; 2],
    viewport: [f32; 2],
    map_size: [f32; 2],
    scale: f32,
    dpi: f32,
    wrap_offset: f32,
    selected: u32,
    province_alpha: f32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuSegment {
    p0: [f32; 2],
    p1: [f32; 2],
    poly: u32,
    pad: u32,
}

struct Lod {
    bind_group: wgpu::BindGroup,
    segment_count: u32,
    /// Segment ranges per tile, for view culling.
    tiles: SegmentTiles,
    _segments: wgpu::Buffer,
}

/// What a frame asked the GPU to draw.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    /// Border segment instances submitted (summed over wrap copies).
    pub segments_drawn: u32,
    /// Border draw calls.
    pub draw_calls: u32,
}

/// What to draw this frame.
pub struct FrameParams {
    /// Camera in map space.
    pub camera: Camera,
    /// Target size in physical pixels.
    pub viewport: (u32, u32),
    /// Physical pixels per logical pixel.
    pub dpi: f32,
    /// Province highlighted by picking (0 = none).
    pub selected: u32,
    /// Skip the border pass (offscreen fill-only reference render).
    pub draw_borders: bool,
    /// Draw only the border tiles the view can see (false draws every segment).
    pub cull: bool,
    /// Caller tag handed back with the GPU timing of this frame.
    pub frame_tag: usize,
}

/// GPU resources of the map renderer.
pub struct Renderer {
    fill_pipeline: wgpu::RenderPipeline,
    border_pipeline: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    _id_texture: wgpu::Texture,
    palette_texture: wgpu::Texture,
    styles: wgpu::Buffer,
    lods: Vec<Lod>,
    map_size: [f32; 2],
    timing: Option<GpuTimer>,
}

impl Renderer {
    /// Upload the raster, palette, border geometry and styles and build both pipelines.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        raster: &IdRaster,
        palette: &Palette,
        lods: &[BorderSet],
        styles: &[u32],
    ) -> Self {
        let id_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("province ids"),
            size: wgpu::Extent3d {
                width: raster.width,
                height: raster.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R16Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let mut row = 0;
        while row < raster.height {
            let rows = UPLOAD_ROWS.min(raster.height - row);
            let from = row as usize * raster.width as usize;
            let to = (row + rows) as usize * raster.width as usize;
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &id_texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y: row, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                bytemuck::cast_slice(&raster.ids[from..to]),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(raster.width * 2),
                    rows_per_image: Some(rows),
                },
                wgpu::Extent3d {
                    width: raster.width,
                    height: rows,
                    depth_or_array_layers: 1,
                },
            );
            row += rows;
        }

        let palette_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("palette"),
            size: wgpu::Extent3d {
                width: PALETTE_SIDE,
                height: PALETTE_SIDE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        Self::write_palette_rows(queue, &palette_texture, palette, 0, PALETTE_SIDE - 1);

        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: (UNIFORM_STRIDE * 3) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let styles_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("border styles"),
            contents: bytemuck::cast_slice(styles),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });

        let layout = Self::bind_group_layout(device);
        let id_view = id_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let palette_view = palette_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let globals_size = NonZeroU64::new(std::mem::size_of::<Globals>() as u64);

        let lods = lods
            .iter()
            .map(|set| {
                let (tiled, tiles) = set.tiled_segments(TILE);
                let segments = gpu_segments(&tiled);
                let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("border segments"),
                    contents: bytemuck::cast_slice(&segments),
                    usage: wgpu::BufferUsages::STORAGE,
                });
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("map bindings"),
                    layout: &layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                buffer: &uniform,
                                offset: 0,
                                size: globals_size,
                            }),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(&id_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu::BindingResource::TextureView(&palette_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: buffer.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 4,
                            resource: styles_buf.as_entire_binding(),
                        },
                    ],
                });
                Lod {
                    tiles,
                    bind_group,
                    segment_count: segments.len() as u32,
                    _segments: buffer,
                }
            })
            .collect();

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("map pipeline layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let map_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("map.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/map.wgsl").into()),
        });
        let border_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("border.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/border.wgsl").into()),
        });
        let fill_pipeline = make_pipeline(
            device,
            &pipeline_layout,
            &map_shader,
            "vs_fill",
            "fs_fill",
            format,
            None,
        );
        let border_pipeline = make_pipeline(
            device,
            &pipeline_layout,
            &border_shader,
            "vs_border",
            "fs_border",
            format,
            Some(wgpu::BlendState::ALPHA_BLENDING),
        );

        Self {
            fill_pipeline,
            border_pipeline,
            uniform,
            _id_texture: id_texture,
            palette_texture,
            styles: styles_buf,
            lods,
            map_size: [raster.width as f32, raster.height as f32],
            timing: None,
        }
    }

    fn bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        let storage = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("map layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: NonZeroU64::new(std::mem::size_of::<Globals>() as u64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Uint,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                storage(3),
                storage(4),
            ],
        })
    }

    fn write_palette_rows(
        queue: &wgpu::Queue,
        texture: &wgpu::Texture,
        palette: &Palette,
        lo: u32,
        hi: u32,
    ) -> u32 {
        let rows = hi - lo + 1;
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: lo, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            bytemuck::cast_slice(palette.rows(lo, hi)),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(PALETTE_SIDE * 4),
                rows_per_image: Some(rows),
            },
            wgpu::Extent3d {
                width: PALETTE_SIDE,
                height: rows,
                depth_or_array_layers: 1,
            },
        );
        rows
    }

    /// Upload the palette rows changed since the last call. Returns the number of rows written.
    pub fn sync_palette(&self, queue: &wgpu::Queue, palette: &mut Palette) -> u32 {
        match palette.take_dirty_rows() {
            Some((lo, hi)) => {
                Self::write_palette_rows(queue, &self.palette_texture, palette, lo, hi)
            }
            None => 0,
        }
    }

    /// Write new styles for the given polylines in **one** `write_buffer` call that covers the
    /// span from the first to the last changed polyline (unchanged entries in between are
    /// rewritten with their current value from the shadow copy `styles`). One call, because a
    /// `queue.write_buffer` allocates and maps a staging buffer per call (checked in the
    /// `wgpu-core` source): a few hundred 4-byte calls cost more than one write of the whole
    /// 80 KB buffer. `polylines` must be sorted and deduplicated. Returns the number of GPU writes.
    pub fn write_styles(&self, queue: &wgpu::Queue, styles: &[u32], polylines: &[u32]) -> usize {
        let (Some(&first), Some(&last)) = (polylines.first(), polylines.last()) else {
            return 0;
        };
        let (first, last) = (first as usize, last as usize);
        queue.write_buffer(
            &self.styles,
            first as u64 * 4,
            bytemuck::cast_slice(&styles[first..=last]),
        );
        1
    }

    /// The upload this prototype used before: one 4-byte `write_buffer` per run of adjacent
    /// polylines. Kept only so `--offscreen` can show what the call count costs; the frame loop
    /// never uses it.
    pub fn write_styles_per_run(
        &self,
        queue: &wgpu::Queue,
        styles: &[u32],
        polylines: &[u32],
    ) -> usize {
        let mut writes = 0;
        let mut i = 0;
        while i < polylines.len() {
            let mut j = i + 1;
            while j < polylines.len() && polylines[j] == polylines[j - 1] + 1 {
                j += 1;
            }
            let first = polylines[i] as usize;
            let last = polylines[j - 1] as usize;
            queue.write_buffer(
                &self.styles,
                first as u64 * 4,
                bytemuck::cast_slice(&styles[first..=last]),
            );
            writes += 1;
            i = j;
        }
        writes
    }

    /// Turn on GPU timestamps. Returns false when the adapter lacks them.
    ///
    /// Default: one timestamp pair around the frame's single render pass, which does not
    /// change how the frame is drawn (cost: a 16-byte resolve, a copy, an asynchronous map and
    /// a small late-resolve submit per frame, all counted in the CPU work). `split` records the
    /// fill and the border draw in two render passes instead to time them apart; on a
    /// tile-based GPU that adds a store and a load of the colour target, so it is a diagnostic
    /// only. See [`crate::gputiming`] for the resolve modes.
    pub fn enable_gpu_timing(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        split: bool,
        layout: TimingLayout,
        mode: ResolveMode,
    ) -> bool {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return false;
        }
        self.timing = Some(GpuTimer::new(device, queue, split, layout, mode));
        true
    }

    /// Number of timestamp pairs of measured frames that were not a measurement so far.
    pub fn gpu_invalid_stamps(&self) -> usize {
        self.gpu_tally().map_or(0, |t| t.measured_invalid())
    }

    /// How the (authoritative) timestamp pairs came back so far.
    pub fn gpu_tally(&self) -> Option<bench::StampTally> {
        self.timing.as_ref().map(GpuTimer::tally)
    }

    /// How the in-frame pairs came back (the A/B diagnostic of the late resolve).
    pub fn gpu_in_frame_tally(&self) -> Option<bench::StampTally> {
        self.timing.as_ref().map(GpuTimer::in_frame_tally)
    }

    /// Timestamp period (ns per tick), layout and resolve mode in use.
    pub fn gpu_timing_info(&self) -> Option<(f64, TimingLayout, ResolveMode)> {
        self.timing.as_ref().map(GpuTimer::info)
    }

    /// Shared list of finished GPU timings `(frame tag, times)`.
    pub fn gpu_timing_results(&self) -> Option<TimingResults> {
        self.timing.as_ref().map(GpuTimer::results)
    }

    /// Submit the frame's command buffers and start the timestamp readback. Use instead of
    /// `queue.submit`.
    pub fn submit(&self, queue: &wgpu::Queue, commands: Vec<wgpu::CommandBuffer>) {
        queue.submit(commands);
        if let Some(t) = &self.timing {
            t.after_submit();
        }
    }

    /// Resolve the frames whose GPU work is done (late resolve). Call after `device.poll`.
    pub fn collect_timing(&self, device: &wgpu::Device, queue: &wgpu::Queue) {
        if let Some(t) = &self.timing {
            t.collect(device, queue);
        }
    }

    /// Wait for every recorded frame's timestamps (end of a run).
    pub fn drain_timing(&self, device: &wgpu::Device, queue: &wgpu::Queue) {
        if let Some(t) = &self.timing {
            t.drain(device, queue);
        }
    }

    /// Record one frame into `target`.
    pub fn render(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &wgpu::TextureView,
        params: &FrameParams,
        lod: usize,
    ) -> (wgpu::CommandBuffer, FrameStats) {
        let (vw, vh) = (f64::from(params.viewport.0), f64::from(params.viewport.1));
        let camera = &params.camera;
        let logical_scale = camera.scale / f64::from(params.dpi);
        let province_alpha = ((logical_scale - 0.3) / 0.5).clamp(0.0, 1.0) as f32;

        // Slot i holds the wrap copy shifted by (i - 1) map widths.
        let mut bytes = vec![0u8; UNIFORM_STRIDE * 3];
        for slot in 0..3usize {
            let globals = Globals {
                center: [camera.center_x as f32, camera.center_y as f32],
                viewport: [vw as f32, vh as f32],
                map_size: self.map_size,
                scale: camera.scale as f32,
                dpi: params.dpi,
                wrap_offset: (slot as f32 - 1.0) * self.map_size[0],
                selected: params.selected,
                province_alpha,
                pad: 0,
            };
            let at = slot * UNIFORM_STRIDE;
            bytes[at..at + std::mem::size_of::<Globals>()]
                .copy_from_slice(bytemuck::bytes_of(&globals));
        }
        queue.write_buffer(&self.uniform, 0, &bytes);

        let lod = &self.lods[lod.min(self.lods.len() - 1)];

        // Instance ranges per wrap copy. A copy shifted by k map widths shows the
        // segments at x - k * width, so the view rectangle moves the other way.
        let half_w = vw / 2.0 / camera.scale;
        let half_h = vh / 2.0 / camera.scale;
        // Line reach in map pixels: widest line half width plus anti-aliasing, generously.
        let reach = 5.0 * f64::from(params.dpi) / camera.scale;
        let mut stats = FrameStats::default();
        let mut copies: Vec<(u32, Vec<std::ops::Range<u32>>)> = Vec::new();
        if params.draw_borders {
            for slot in 0..3i32 {
                let shift = f64::from(slot - 1) * f64::from(self.map_size[0]);
                let rect = [
                    camera.center_x - half_w - shift,
                    camera.center_x + half_w - shift,
                    camera.center_y - half_h,
                    camera.center_y + half_h,
                ];
                let mut ranges = Vec::new();
                if params.cull {
                    lod.tiles.ranges(rect, reach, &mut ranges);
                } else if camera.copy_visible(
                    slot - 1,
                    vw,
                    (
                        lod.tiles.col0 * TILE,
                        (lod.tiles.col0 + lod.tiles.cols) * TILE,
                    ),
                ) {
                    ranges.push(0..lod.segment_count);
                }
                if !ranges.is_empty() {
                    stats.draw_calls += ranges.len() as u32;
                    stats.segments_drawn += ranges.iter().map(|r| r.end - r.start).sum::<u32>();
                    copies.push((slot as u32 * UNIFORM_STRIDE as u32, ranges));
                }
            }
        }

        // Timed frames: pick a free readback slot, otherwise record untimed.
        let split = self.timing.as_ref().is_some_and(GpuTimer::split);
        let queries = if split && params.draw_borders { 4 } else { 2 };
        let timing = self
            .timing
            .as_ref()
            .and_then(|t| t.reserve(params.frame_tag, queries).map(|slot| (t, slot)));

        let clear = wgpu::LoadOp::Clear(wgpu::Color {
            r: BACKGROUND[0],
            g: BACKGROUND[1],
            b: BACKGROUND[2],
            a: 1.0,
        });
        let attachment = |load| {
            [Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })]
        };

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("map frame"),
        });
        {
            let colors = attachment(clear);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(if split { "fill pass" } else { "frame pass" }),
                color_attachments: &colors,
                depth_stencil_attachment: None,
                timestamp_writes: timing.map(|(t, slot)| t.pass_writes(slot, 0)),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.fill_pipeline);
            pass.set_bind_group(0, &lod.bind_group, &[UNIFORM_STRIDE as u32]);
            pass.draw(0..3, 0..1);
            if !split {
                self.draw_borders(&mut pass, lod, &copies);
            }
        }
        if let (Some((t, slot)), true, true) = (timing, split, params.draw_borders) {
            let colors = attachment(wgpu::LoadOp::Load);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("border pass"),
                color_attachments: &colors,
                depth_stencil_attachment: None,
                timestamp_writes: Some(t.pass_writes(slot, 2)),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.draw_borders(&mut pass, lod, &copies);
        }
        if let Some((t, slot)) = timing {
            t.encode_in_frame_resolve(&mut encoder, slot);
        }
        (encoder.finish(), stats)
    }

    fn draw_borders(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        lod: &Lod,
        copies: &[(u32, Vec<std::ops::Range<u32>>)],
    ) {
        if copies.is_empty() {
            return;
        }
        pass.set_pipeline(&self.border_pipeline);
        for (offset, ranges) in copies {
            pass.set_bind_group(0, &lod.bind_group, &[*offset]);
            for range in ranges {
                pass.draw(0..6, range.clone());
            }
        }
    }
}

fn gpu_segments(segments: &[TiledSegment]) -> Vec<GpuSegment> {
    segments
        .iter()
        .map(|s| GpuSegment {
            p0: [s.p0[0] as f32, s.p0[1] as f32],
            p1: [s.p1[0] as f32, s.p1[1] as f32],
            poly: s.poly,
            pad: 0,
        })
        .collect()
}

fn make_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    vs: &str,
    fs: &str,
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(vs),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vs),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}
