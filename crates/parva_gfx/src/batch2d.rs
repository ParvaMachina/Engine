//! The 2D batcher: rectangles, rounded rectangles with borders, lines, glyph and image quads,
//! clipping, and externally built meshes (the egui bridge), drawn in submission order.
//!
//! [`DrawList`] records the scene on the CPU and knows nothing about the GPU, so it is unit
//! tested without an adapter. [`Batcher2d`] owns the pipelines and buffers, uploads a
//! [`DrawList`] in [`Batcher2d::prepare`] and records it in [`Batcher2d::draw`].
//!
//! Two pipelines share one shader module (`shaders/quad.wgsl`, registered in the batcher's
//! [`ShaderLibrary`] as [`QUAD_SHADER`] so it can be reloaded while the program runs, see
//! [`Batcher2d::reload_shader`]):
//!
//! * **Quads** are instanced. Each instance carries its own clip rectangle, so any number of
//!   clip regions stay in one draw call. Rectangles, glyphs and images are quads. A glyph may be
//!   turned about its centre ([`DrawList::glyph_turned`], text along a curve).
//! * **Meshes** are indexed triangles with premultiplied vertex colours, clipped by a hardware
//!   scissor rectangle. Lines and externally supplied vertex and index data are meshes.
//!
//! Textures are premultiplied-alpha RGBA (images, meshes) or R8 coverage (glyphs). Every colour
//! is blended premultiplied; nothing is converted between colour spaces.

use bytemuck::{Pod, Zeroable};

use crate::resources::TextureId;
use crate::{Color, GfxError, Gpu, Rect, Resources, ShaderLibrary, ShaderSource, with_validation};

/// Name of the batcher's shader module in its [`ShaderLibrary`] (the argument of
/// [`Batcher2d::reload_shader`]).
pub const QUAD_SHADER: &str = "parva_gfx::quad";

const INITIAL_CAPACITY: usize = 256;
/// Pixels of anti-aliasing fringe on each side of a line.
const LINE_FRINGE: f32 = 0.5;

const KIND_RECT: f32 = 0.0;
const KIND_GLYPH: f32 = 1.0;
const KIND_IMAGE: f32 = 2.0;

/// One GPU instance of the quad pipeline (96 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct QuadInstance {
    /// Top-left corner in pixels.
    pub pos: [f32; 2],
    /// Size in pixels.
    pub size: [f32; 2],
    /// Texture rectangle `[u0, v0, u1, v1]`.
    pub uv: [f32; 4],
    /// Straight-alpha colour (fill, glyph colour or image tint).
    pub color: [f32; 4],
    /// Clip rectangle `[left, top, right, bottom]` in pixels.
    pub clip: [f32; 4],
    /// Straight-alpha border colour.
    pub border_color: [f32; 4],
    /// `[corner radius, border width, kind, angle]`; the angle turns the quad about its centre,
    /// radians, clockwise on screen.
    pub params: [f32; 4],
}

/// One vertex of the mesh pipeline (20 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct MeshVertex {
    /// Position in pixels.
    pub pos: [f32; 2],
    /// Texture coordinate.
    pub uv: [f32; 2],
    /// Premultiplied-alpha colour, 8 bits per channel.
    pub color: [u8; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    viewport: [f32; 2],
    pad: [f32; 2],
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Command {
    Quads {
        first: u32,
        count: u32,
        texture: Option<TextureId>,
    },
    Mesh {
        first_index: u32,
        count: u32,
        texture: Option<TextureId>,
        scissor: [u32; 4],
    },
}

/// The recorded scene: instances, mesh data and the draw commands that order them.
#[derive(Clone, Debug, Default)]
pub struct DrawList {
    viewport: (u32, u32),
    instances: Vec<QuadInstance>,
    vertices: Vec<MeshVertex>,
    indices: Vec<u32>,
    commands: Vec<Command>,
    clips: Vec<Rect>,
}

impl DrawList {
    /// An empty list.
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears the list and sets the target size in pixels.
    pub fn begin(&mut self, width: u32, height: u32) {
        self.viewport = (width, height);
        self.instances.clear();
        self.vertices.clear();
        self.indices.clear();
        self.commands.clear();
        self.clips.clear();
    }

    /// Target size in pixels.
    pub fn viewport(&self) -> (u32, u32) {
        self.viewport
    }

    /// Whether nothing was recorded.
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// Recorded quad instances.
    pub fn instances(&self) -> &[QuadInstance] {
        &self.instances
    }

    /// Recorded mesh vertices.
    pub fn vertices(&self) -> &[MeshVertex] {
        &self.vertices
    }

    /// Recorded mesh indices (already offset to the shared vertex array).
    pub fn indices(&self) -> &[u32] {
        &self.indices
    }

    /// Number of draw commands after merging.
    pub fn command_count(&self) -> usize {
        self.commands.len()
    }

    fn full_rect(&self) -> Rect {
        Rect::new(0.0, 0.0, self.viewport.0 as f32, self.viewport.1 as f32)
    }

    /// The clip rectangle in force (the whole target when none was pushed).
    pub fn clip(&self) -> Rect {
        self.clips
            .last()
            .copied()
            .unwrap_or_else(|| self.full_rect())
    }

    /// Restricts drawing to `rect` intersected with the clip already in force.
    pub fn push_clip(&mut self, rect: Rect) {
        let clipped = self.clip().intersect(&rect);
        self.clips.push(clipped);
    }

    /// Ends the innermost clip.
    pub fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn push_quad(&mut self, instance: QuadInstance, texture: Option<TextureId>) {
        let index = u32::try_from(self.instances.len()).unwrap_or(u32::MAX);
        self.instances.push(instance);
        if let Some(Command::Quads {
            count,
            texture: last,
            ..
        }) = self.commands.last_mut()
            && *last == texture
        {
            *count += 1;
            return;
        }
        self.commands.push(Command::Quads {
            first: index,
            count: 1,
            texture,
        });
    }

    /// Culls and clips an instance, then records it.
    fn quad(&mut self, mut instance: QuadInstance, texture: Option<TextureId>) {
        let rect = Rect::new(
            instance.pos[0],
            instance.pos[1],
            instance.size[0],
            instance.size[1],
        );
        let clip = self.clip();
        if rect.is_empty()
            || turned_bounds(rect, instance.params[3])
                .intersect(&clip)
                .is_empty()
        {
            return;
        }
        instance.clip = [clip.x, clip.y, clip.right(), clip.bottom()];
        self.push_quad(instance, texture);
    }

    /// A filled rectangle.
    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        self.quad(
            instance(
                rect,
                [0.0; 4],
                color,
                (Color::TRANSPARENT, 0.0),
                0.0,
                KIND_RECT,
            ),
            None,
        );
    }

    /// A rectangle with rounded corners, an optional fill and an optional inner border
    /// `(colour, width)`; `radius` is clamped to half the shorter side.
    pub fn rounded_rect(
        &mut self,
        rect: Rect,
        radius: f32,
        fill: Option<Color>,
        border: Option<(Color, f32)>,
    ) {
        if fill.is_none() && border.is_none() {
            return;
        }
        self.quad(
            instance(
                rect,
                [0.0; 4],
                fill.unwrap_or(Color::TRANSPARENT),
                border.unwrap_or((Color::TRANSPARENT, 0.0)),
                radius.max(0.0),
                KIND_RECT,
            ),
            None,
        );
    }

    /// A glyph: `uv` is the atlas rectangle `[u0, v0, u1, v1]` of an R8 coverage texture, tinted
    /// with `color`.
    pub fn glyph(&mut self, rect: Rect, uv: [f32; 4], color: Color, atlas: TextureId) {
        self.quad(
            instance(rect, uv, color, (Color::TRANSPARENT, 0.0), 0.0, KIND_GLYPH),
            Some(atlas),
        );
    }

    /// A glyph turned about the centre of `rect` by `angle` radians, clockwise on screen.
    /// Otherwise as [`DrawList::glyph`]; an angle that is not finite counts as zero. Turned
    /// glyphs want a texture sampled with linear filtering.
    pub fn glyph_turned(
        &mut self,
        rect: Rect,
        uv: [f32; 4],
        color: Color,
        atlas: TextureId,
        angle: f32,
    ) {
        let mut glyph = instance(rect, uv, color, (Color::TRANSPARENT, 0.0), 0.0, KIND_GLYPH);
        glyph.params[3] = if angle.is_finite() { angle } else { 0.0 };
        self.quad(glyph, Some(atlas));
    }

    /// A premultiplied RGBA image rectangle, multiplied by `tint` (white leaves it unchanged).
    pub fn image(&mut self, rect: Rect, uv: [f32; 4], tint: Color, texture: TextureId) {
        self.quad(
            instance(rect, uv, tint, (Color::TRANSPARENT, 0.0), 0.0, KIND_IMAGE),
            Some(texture),
        );
    }

    /// A straight line from `a` to `b`, `width` pixels wide with butt ends and a half-pixel
    /// anti-aliasing fringe on each side. Lines thinner than a pixel fade instead of vanishing.
    pub fn line(&mut self, a: [f32; 2], b: [f32; 2], width: f32, color: Color) {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let length = (dx * dx + dy * dy).sqrt();
        if !length.is_finite() || length <= 0.0 || width.is_nan() || width <= 0.0 {
            return;
        }
        let normal = [-dy / length, dx / length];
        let (inner, alpha_scale) = if width >= 1.0 {
            (width * 0.5 - LINE_FRINGE, 1.0)
        } else {
            (0.0, width)
        };
        let outer = inner + 2.0 * LINE_FRINGE;
        let solid = color.with_alpha_scaled(alpha_scale).premultiplied_unorm8();
        let clear = [0, 0, 0, 0];
        // Across the line: outer edge (transparent), inner edge, inner edge, outer edge.
        let offsets = [
            (-outer, clear),
            (-inner, solid),
            (inner, solid),
            (outer, clear),
        ];
        let mut vertices = [MeshVertex::default(); 8];
        for (end, point) in [a, b].into_iter().enumerate() {
            for (k, (offset, color)) in offsets.into_iter().enumerate() {
                vertices[end * 4 + k] = MeshVertex {
                    pos: [point[0] + normal[0] * offset, point[1] + normal[1] * offset],
                    uv: [0.0, 0.0],
                    color,
                };
            }
        }
        let mut indices = [0u32; 18];
        for k in 0..3u32 {
            let quad = [k, k + 1, k + 5, k, k + 5, k + 4];
            indices[k as usize * 6..k as usize * 6 + 6].copy_from_slice(&quad);
        }
        self.mesh(&vertices, &indices, None, None);
    }

    /// Externally built triangles (indices are local to `vertices`). Vertex colours are
    /// premultiplied; `texture` is a premultiplied RGBA texture, or `None` for plain colour.
    /// `scissor` restricts drawing to a rectangle in pixels (clamped to the target); with
    /// `None` the clip in force applies.
    pub fn mesh(
        &mut self,
        vertices: &[MeshVertex],
        indices: &[u32],
        texture: Option<TextureId>,
        scissor: Option<Rect>,
    ) {
        if vertices.is_empty() || indices.is_empty() {
            return;
        }
        let clip = scissor.map_or_else(|| self.clip(), |s| s.intersect(&self.full_rect()));
        let Some(scissor) = pixel_scissor(&clip, self.viewport) else {
            return;
        };
        let Ok(base) = u32::try_from(self.vertices.len()) else {
            return;
        };
        let first_index = u32::try_from(self.indices.len()).unwrap_or(u32::MAX);
        let Ok(count) = u32::try_from(indices.len()) else {
            return;
        };
        let Some(end) = base.checked_add(u32::try_from(vertices.len()).unwrap_or(u32::MAX)) else {
            return;
        };
        // An index that points outside `vertices` would read another mesh's vertices.
        if indices.iter().any(|&i| i as usize >= vertices.len()) {
            tracing::warn!("mesh with out-of-range indices dropped");
            return;
        }
        debug_assert!(end >= base);
        self.vertices.extend_from_slice(vertices);
        self.indices.extend(indices.iter().map(|&i| i + base));
        if let Some(Command::Mesh {
            count: last_count,
            texture: last_texture,
            scissor: last_scissor,
            ..
        }) = self.commands.last_mut()
            && *last_texture == texture
            && *last_scissor == scissor
        {
            *last_count += count;
            return;
        }
        self.commands.push(Command::Mesh {
            first_index,
            count,
            texture,
            scissor,
        });
    }
}

/// A quad instance for `rect`; the clip is filled in when the instance is recorded.
fn instance(
    rect: Rect,
    uv: [f32; 4],
    color: Color,
    border: (Color, f32),
    radius: f32,
    kind: f32,
) -> QuadInstance {
    QuadInstance {
        pos: [rect.x, rect.y],
        size: [rect.w, rect.h],
        uv,
        color: color.0,
        clip: [0.0; 4],
        border_color: border.0.0,
        params: [radius, border.1, kind, 0.0],
    }
}

/// The smallest upright rectangle around `rect` turned about its centre by `angle`.
fn turned_bounds(rect: Rect, angle: f32) -> Rect {
    if angle == 0.0 {
        return rect;
    }
    let (sin, cos) = (angle.sin().abs(), angle.cos().abs());
    let (w, h) = (rect.w * cos + rect.h * sin, rect.w * sin + rect.h * cos);
    Rect::new(
        rect.x + (rect.w - w) / 2.0,
        rect.y + (rect.h - h) / 2.0,
        w,
        h,
    )
}

/// A scissor rectangle in whole pixels covering `rect`, or `None` when it covers nothing.
fn pixel_scissor(rect: &Rect, viewport: (u32, u32)) -> Option<[u32; 4]> {
    if rect.is_empty() {
        return None;
    }
    let max_x = viewport.0 as f32;
    let max_y = viewport.1 as f32;
    // The values are clamped to the viewport first, so the casts cannot overflow or go negative.
    let x0 = rect.x.max(0.0).floor().min(max_x) as u32;
    let y0 = rect.y.max(0.0).floor().min(max_y) as u32;
    let x1 = rect.right().max(0.0).ceil().min(max_x) as u32;
    let y1 = rect.bottom().max(0.0).ceil().min(max_y) as u32;
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

/// Frames a bind group may go unused before it is dropped.
const BIND_GROUP_IDLE_FRAMES: u64 = 8;

struct CachedBind {
    texture: Option<TextureId>,
    version: u64,
    last_used: u64,
    bind_group: wgpu::BindGroup,
}

#[derive(Clone, Copy)]
enum Prepared {
    Quads {
        first: u32,
        count: u32,
        bind: usize,
    },
    Mesh {
        first_index: u32,
        count: u32,
        bind: usize,
        scissor: [u32; 4],
    },
}

struct Growable {
    buffer: wgpu::Buffer,
    capacity: usize,
}

struct GpuState {
    layout: wgpu::BindGroupLayout,
    quad_pipeline: wgpu::RenderPipeline,
    mesh_pipeline: wgpu::RenderPipeline,
    globals: wgpu::Buffer,
    nearest: wgpu::Sampler,
    linear: wgpu::Sampler,
    _white: wgpu::Texture,
    instances: Growable,
    vertices: Growable,
    indices: Growable,
    bind_groups: Vec<CachedBind>,
    white_bind: wgpu::BindGroup,
}

/// Draws a [`DrawList`] into a render pass.
pub struct Batcher2d {
    format: wgpu::TextureFormat,
    shaders: ShaderLibrary,
    built_for: u64,
    state: Option<GpuState>,
    list: DrawList,
    prepared: Vec<Prepared>,
    viewport: (u32, u32),
    frame: u64,
}

impl std::ops::Deref for Batcher2d {
    type Target = DrawList;

    fn deref(&self) -> &DrawList {
        &self.list
    }
}

impl std::ops::DerefMut for Batcher2d {
    fn deref_mut(&mut self) -> &mut DrawList {
        &mut self.list
    }
}

fn growable(
    device: &wgpu::Device,
    label: &str,
    usage: wgpu::BufferUsages,
    capacity: usize,
    stride: usize,
) -> Growable {
    Growable {
        buffer: device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: (capacity * stride) as u64,
            usage: usage | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }),
        capacity,
    }
}

impl Batcher2d {
    /// Creates the batcher for render targets of `format`.
    pub fn new(gpu: &Gpu, format: wgpu::TextureFormat) -> Result<Self, GfxError> {
        let mut shaders = ShaderLibrary::new();
        shaders.register(
            QUAD_SHADER,
            ShaderSource::Embedded(include_str!("shaders/quad.wgsl")),
        );
        let mut batcher = Self {
            format,
            shaders,
            built_for: gpu.generation(),
            state: None,
            list: DrawList::new(),
            prepared: Vec::new(),
            viewport: (1, 1),
            frame: 0,
        };
        batcher.state = Some(Self::build(gpu, format, &mut batcher.shaders)?);
        Ok(batcher)
    }

    /// Format of the render targets this batcher draws into.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// Starts a new frame for a target of `width` x `height` pixels.
    pub fn begin(&mut self, width: u32, height: u32) {
        self.list.begin(width, height);
    }

    /// Replaces the batcher's WGSL (`name` is [`QUAD_SHADER`]) with `source` and rebuilds the
    /// pipelines, so the next frame draws with the new shader. Buffers, textures and bind groups
    /// stay as they are.
    ///
    /// When the text does not compile, or the pipelines cannot be built from it (a missing entry
    /// point, a binding that no longer matches), the error comes back and the old shader keeps
    /// drawing. The text is kept for the next device rebuild.
    pub fn reload_shader(&mut self, gpu: &Gpu, name: &str, source: &str) -> Result<(), GfxError> {
        gpu.ensure_alive()?;
        if name != QUAD_SHADER {
            return Err(GfxError::Invalid(format!("unknown shader `{name}`")));
        }
        let current = self.state.is_some() && self.built_for == gpu.generation();
        let mut rebuilt = None;
        let format = self.format;
        // Without a current state (after a device loss, before the next `prepare`) the
        // pipelines are still checked, against a layout of the same shape, so a text that
        // cannot make them is refused here and not at the next frame.
        let spare_layout = (!current).then(|| Self::bind_group_layout(gpu.device()));
        let layout = match (&self.state, &spare_layout) {
            (Some(state), None) => &state.layout,
            (_, Some(spare)) => spare,
            (None, None) => return Err(GfxError::InvalidHandle),
        };
        self.shaders.reload_checked(gpu, name, source, |module| {
            let pipelines = Self::checked_pipelines(gpu, layout, module, format, name)?;
            if current {
                rebuilt = Some(pipelines);
            }
            Ok(())
        })?;
        if let (Some((quad, mesh)), Some(state)) = (rebuilt, self.state.as_mut()) {
            state.quad_pipeline = quad;
            state.mesh_pipeline = mesh;
        }
        Ok(())
    }

    /// Builds both pipelines and reports a validation failure as an error.
    fn checked_pipelines(
        gpu: &Gpu,
        layout: &wgpu::BindGroupLayout,
        shader: &wgpu::ShaderModule,
        format: wgpu::TextureFormat,
        label: &str,
    ) -> Result<(wgpu::RenderPipeline, wgpu::RenderPipeline), GfxError> {
        with_validation(gpu, label, |device| {
            Self::make_pipelines(device, layout, shader, format)
        })
    }

    fn make_pipelines(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        shader: &wgpu::ShaderModule,
        format: wgpu::TextureFormat,
    ) -> (wgpu::RenderPipeline, wgpu::RenderPipeline) {
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("batcher2d pipeline layout"),
            bind_group_layouts: &[Some(layout)],
            immediate_size: 0,
        });
        let targets = [Some(wgpu::ColorTargetState {
            format,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let quad_attributes = wgpu::vertex_attr_array![
            0 => Float32x2,
            1 => Float32x2,
            2 => Float32x4,
            3 => Float32x4,
            4 => Float32x4,
            5 => Float32x4,
            6 => Float32x4,
        ];
        let mesh_attributes = wgpu::vertex_attr_array![
            0 => Float32x2,
            1 => Float32x2,
            2 => Unorm8x4,
        ];
        let quad_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("batcher2d quads"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_quad"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<QuadInstance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &quad_attributes,
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_quad"),
                compilation_options: Default::default(),
                targets: &targets,
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let mesh_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("batcher2d meshes"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_mesh"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<MeshVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &mesh_attributes,
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_mesh"),
                compilation_options: Default::default(),
                targets: &targets,
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        (quad_pipeline, mesh_pipeline)
    }

    fn bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("batcher2d bind group layout"),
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
        })
    }

    fn build(
        gpu: &Gpu,
        format: wgpu::TextureFormat,
        shaders: &mut ShaderLibrary,
    ) -> Result<GpuState, GfxError> {
        let device = gpu.device();
        let shader = shaders.module(gpu, QUAD_SHADER)?.clone();
        let layout = Self::bind_group_layout(device);
        let (quad_pipeline, mesh_pipeline) = Self::make_pipelines(device, &layout, &shader, format);
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("batcher2d globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = |label: &str, filter: wgpu::FilterMode| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some(label),
                mag_filter: filter,
                min_filter: filter,
                ..Default::default()
            })
        };
        let nearest = sampler("batcher2d nearest", wgpu::FilterMode::Nearest);
        let linear = sampler("batcher2d linear", wgpu::FilterMode::Linear);
        let white = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("batcher2d white"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        gpu.queue().write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &white,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[255, 255, 255, 255],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let white_view = white.create_view(&wgpu::TextureViewDescriptor::default());
        let white_bind = make_bind_group(device, &layout, &globals, &white_view, &nearest);
        Ok(GpuState {
            instances: growable(
                device,
                "batcher2d instances",
                wgpu::BufferUsages::VERTEX,
                INITIAL_CAPACITY,
                std::mem::size_of::<QuadInstance>(),
            ),
            vertices: growable(
                device,
                "batcher2d vertices",
                wgpu::BufferUsages::VERTEX,
                INITIAL_CAPACITY,
                std::mem::size_of::<MeshVertex>(),
            ),
            indices: growable(
                device,
                "batcher2d indices",
                wgpu::BufferUsages::INDEX,
                INITIAL_CAPACITY,
                std::mem::size_of::<u32>(),
            ),
            layout,
            quad_pipeline,
            mesh_pipeline,
            globals,
            nearest,
            linear,
            _white: white,
            bind_groups: Vec::new(),
            white_bind,
        })
    }

    /// Uploads the recorded list. Call after [`Resources::sync`] and before
    /// [`Batcher2d::draw`]. Rebuilds the pipelines and buffers first when the device was
    /// rebuilt since the last call.
    pub fn prepare(&mut self, gpu: &Gpu, resources: &Resources) -> Result<(), GfxError> {
        profiling::scope!("Batcher2d::prepare");
        gpu.ensure_alive()?;
        if self.state.is_none() || self.built_for != gpu.generation() {
            self.state = None;
            self.state = Some(Self::build(gpu, self.format, &mut self.shaders)?);
            self.built_for = gpu.generation();
        }
        let Some(state) = self.state.as_mut() else {
            return Err(GfxError::InvalidHandle);
        };
        let device = gpu.device();
        let queue = gpu.queue();
        self.viewport = self.list.viewport;
        queue.write_buffer(
            &state.globals,
            0,
            bytemuck::bytes_of(&Globals {
                viewport: [self.viewport.0.max(1) as f32, self.viewport.1.max(1) as f32],
                pad: [0.0; 2],
            }),
        );
        upload(
            device,
            queue,
            &mut state.instances,
            "batcher2d instances",
            wgpu::BufferUsages::VERTEX,
            &self.list.instances,
        );
        upload(
            device,
            queue,
            &mut state.vertices,
            "batcher2d vertices",
            wgpu::BufferUsages::VERTEX,
            &self.list.vertices,
        );
        upload(
            device,
            queue,
            &mut state.indices,
            "batcher2d indices",
            wgpu::BufferUsages::INDEX,
            &self.list.indices,
        );
        self.frame += 1;
        let frame = self.frame;
        // A bind group keeps its texture alive on the GPU: drop the ones whose texture was
        // destroyed or recreated, and the ones no recent frame used.
        state.bind_groups.retain(|cached| {
            cached.texture.is_some_and(|id| {
                resources
                    .texture(id)
                    .is_some_and(|entry| entry.version() == cached.version)
            }) && frame - cached.last_used <= BIND_GROUP_IDLE_FRAMES
        });
        self.prepared.clear();
        for command in &self.list.commands {
            let (texture, make) = match *command {
                Command::Quads {
                    first,
                    count,
                    texture,
                } => (
                    texture,
                    Prepared::Quads {
                        first,
                        count,
                        bind: 0,
                    },
                ),
                Command::Mesh {
                    first_index,
                    count,
                    texture,
                    scissor,
                } => (
                    texture,
                    Prepared::Mesh {
                        first_index,
                        count,
                        bind: 0,
                        scissor,
                    },
                ),
            };
            let bind = match texture {
                None => usize::MAX,
                Some(id) => {
                    let Some(entry) = resources.texture(id) else {
                        tracing::warn!(?id, "draw command skipped: texture no longer exists");
                        continue;
                    };
                    let version = entry.version();
                    let found = state
                        .bind_groups
                        .iter()
                        .position(|c| c.texture == Some(id) && c.version == version);
                    match found {
                        Some(position) => {
                            state.bind_groups[position].last_used = frame;
                            position
                        }
                        None => {
                            let sampler = match entry.desc().filter {
                                wgpu::FilterMode::Linear => &state.linear,
                                wgpu::FilterMode::Nearest => &state.nearest,
                            };
                            let bind_group = make_bind_group(
                                device,
                                &state.layout,
                                &state.globals,
                                entry.view(),
                                sampler,
                            );
                            state.bind_groups.push(CachedBind {
                                texture: Some(id),
                                version,
                                last_used: frame,
                                bind_group,
                            });
                            state.bind_groups.len() - 1
                        }
                    }
                }
            };
            self.prepared.push(match make {
                Prepared::Quads { first, count, .. } => Prepared::Quads { first, count, bind },
                Prepared::Mesh {
                    first_index,
                    count,
                    scissor,
                    ..
                } => Prepared::Mesh {
                    first_index,
                    count,
                    bind,
                    scissor,
                },
            });
        }
        Ok(())
    }

    /// Number of cached texture bind groups (diagnostics and tests).
    pub fn cached_bind_groups(&self) -> usize {
        self.state.as_ref().map_or(0, |s| s.bind_groups.len())
    }

    /// Records the prepared list into `pass`, which must target the size given to
    /// [`Batcher2d::begin`] and a format equal to [`Batcher2d::format`].
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let (vw, vh) = self.viewport;
        let bind_of = |bind: usize| {
            if bind == usize::MAX {
                &state.white_bind
            } else {
                &state.bind_groups[bind].bind_group
            }
        };
        let mut scissored = false;
        for prepared in &self.prepared {
            match *prepared {
                Prepared::Quads { first, count, bind } => {
                    if scissored {
                        pass.set_scissor_rect(0, 0, vw, vh);
                        scissored = false;
                    }
                    pass.set_pipeline(&state.quad_pipeline);
                    pass.set_bind_group(0, bind_of(bind), &[]);
                    pass.set_vertex_buffer(0, state.instances.buffer.slice(..));
                    pass.draw(0..6, first..first + count);
                }
                Prepared::Mesh {
                    first_index,
                    count,
                    bind,
                    scissor,
                } => {
                    pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
                    scissored = true;
                    pass.set_pipeline(&state.mesh_pipeline);
                    pass.set_bind_group(0, bind_of(bind), &[]);
                    pass.set_vertex_buffer(0, state.vertices.buffer.slice(..));
                    pass.set_index_buffer(
                        state.indices.buffer.slice(..),
                        wgpu::IndexFormat::Uint32,
                    );
                    pass.draw_indexed(first_index..first_index + count, 0, 0..1);
                }
            }
        }
        if scissored {
            pass.set_scissor_rect(0, 0, vw, vh);
        }
    }
}

fn make_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    globals: &wgpu::Buffer,
    view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("batcher2d bind group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: globals.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

fn upload<T: Pod>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    target: &mut Growable,
    label: &str,
    usage: wgpu::BufferUsages,
    data: &[T],
) {
    if data.is_empty() {
        return;
    }
    if data.len() > target.capacity {
        let capacity = data.len().next_power_of_two();
        *target = growable(device, label, usage, capacity, std::mem::size_of::<T>());
    }
    queue.write_buffer(&target.buffer, 0, bytemuck::cast_slice(data));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> DrawList {
        let mut list = DrawList::new();
        list.begin(100, 80);
        list
    }

    #[test]
    fn rectangles_merge_into_one_command_and_carry_the_clip() {
        let mut l = list();
        l.fill_rect(Rect::new(0.0, 0.0, 10.0, 10.0), Color::WHITE);
        l.fill_rect(Rect::new(20.0, 0.0, 10.0, 10.0), Color::WHITE);
        l.push_clip(Rect::new(5.0, 5.0, 50.0, 50.0));
        l.fill_rect(Rect::new(0.0, 0.0, 10.0, 10.0), Color::WHITE);
        l.pop_clip();
        assert_eq!(l.command_count(), 1);
        assert_eq!(l.instances().len(), 3);
        assert_eq!(l.instances()[0].clip, [0.0, 0.0, 100.0, 80.0]);
        assert_eq!(l.instances()[2].clip, [5.0, 5.0, 55.0, 55.0]);
    }

    #[test]
    fn nested_clips_intersect_and_hidden_quads_are_culled() {
        let mut l = list();
        l.push_clip(Rect::new(0.0, 0.0, 40.0, 40.0));
        l.push_clip(Rect::new(30.0, 30.0, 40.0, 40.0));
        assert_eq!(l.clip(), Rect::new(30.0, 30.0, 10.0, 10.0));
        l.fill_rect(Rect::new(0.0, 0.0, 20.0, 20.0), Color::WHITE);
        assert!(l.is_empty(), "a rectangle outside the clip is not recorded");
        l.pop_clip();
        l.fill_rect(Rect::new(0.0, 0.0, 20.0, 20.0), Color::WHITE);
        assert_eq!(l.instances().len(), 1);
    }

    #[test]
    fn a_scissor_change_breaks_the_batch() {
        let mut l = list();
        // Texture handles can only be minted by a registry (GPU), so the break is shown with
        // meshes that differ in scissor instead.
        l.fill_rect(Rect::new(0.0, 0.0, 4.0, 4.0), Color::WHITE);
        let v = [MeshVertex::default(); 3];
        l.mesh(&v, &[0, 1, 2], None, Some(Rect::new(0.0, 0.0, 10.0, 10.0)));
        l.mesh(&v, &[0, 1, 2], None, Some(Rect::new(0.0, 0.0, 10.0, 10.0)));
        l.mesh(&v, &[0, 1, 2], None, Some(Rect::new(0.0, 0.0, 20.0, 10.0)));
        l.fill_rect(Rect::new(0.0, 0.0, 4.0, 4.0), Color::WHITE);
        // quads, merged meshes, a mesh with another scissor, quads again.
        assert_eq!(l.command_count(), 4);
        assert_eq!(l.indices(), &[0, 1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn a_turned_quad_is_culled_by_the_room_it_takes_turned() {
        let rect = Rect::new(10.0, 10.0, 20.0, 4.0);
        assert_eq!(turned_bounds(rect, 0.0), rect);
        let upright = turned_bounds(rect, std::f32::consts::FRAC_PI_2);
        let close = |a: f32, b: f32| (a - b).abs() < 1e-4;
        assert!(
            close(upright.x, 18.0) && close(upright.y, 2.0),
            "{upright:?}"
        );
        assert!(
            close(upright.w, 4.0) && close(upright.h, 20.0),
            "{upright:?}"
        );
    }

    #[test]
    fn mesh_with_bad_indices_is_dropped() {
        let mut l = list();
        let v = [MeshVertex::default(); 3];
        l.mesh(&v, &[0, 1, 3], None, None);
        assert!(l.is_empty());
        assert!(l.vertices().is_empty());
    }

    #[test]
    fn a_line_becomes_three_fringed_strips() {
        let mut l = list();
        l.line(
            [10.0, 10.0],
            [50.0, 10.0],
            3.0,
            Color::rgba(1.0, 0.0, 0.0, 1.0),
        );
        assert_eq!(l.vertices().len(), 8);
        assert_eq!(l.indices().len(), 18);
        // Normal is +y for a left-to-right line: the ramp is one pixel wide around the true edge
        // at 1.5 px, so the offsets are -2, -1, +1, +2 around y = 10.
        let ys: Vec<f32> = l.vertices()[..4].iter().map(|v| v.pos[1]).collect();
        assert_eq!(ys, vec![8.0, 9.0, 11.0, 12.0]);
        assert_eq!(l.vertices()[0].color, [0, 0, 0, 0]);
        assert_eq!(l.vertices()[1].color, [255, 0, 0, 255]);
        // Degenerate lines are ignored.
        let before = l.vertices().len();
        l.line([1.0, 1.0], [1.0, 1.0], 2.0, Color::WHITE);
        l.line([1.0, 1.0], [9.0, 1.0], 0.0, Color::WHITE);
        assert_eq!(l.vertices().len(), before);
    }

    #[test]
    fn thin_lines_fade_instead_of_vanishing() {
        let mut l = list();
        l.line([0.0, 5.0], [20.0, 5.0], 0.5, Color::WHITE);
        assert_eq!(l.vertices()[1].color, [128, 128, 128, 128]);
    }

    #[test]
    fn scissor_is_snapped_outwards_and_clamped_to_the_target() {
        assert_eq!(
            pixel_scissor(&Rect::new(1.5, 2.5, 3.0, 3.0), (100, 100)),
            Some([1, 2, 4, 4])
        );
        assert_eq!(
            pixel_scissor(&Rect::new(-10.0, -10.0, 500.0, 500.0), (100, 80)),
            Some([0, 0, 100, 80])
        );
        assert_eq!(
            pixel_scissor(&Rect::new(200.0, 0.0, 10.0, 10.0), (100, 80)),
            None
        );
    }

    #[test]
    fn begin_clears_everything() {
        let mut l = list();
        l.fill_rect(Rect::new(0.0, 0.0, 4.0, 4.0), Color::WHITE);
        l.push_clip(Rect::new(0.0, 0.0, 1.0, 1.0));
        l.begin(10, 10);
        assert!(l.is_empty());
        assert_eq!(l.clip(), Rect::new(0.0, 0.0, 10.0, 10.0));
    }
}
