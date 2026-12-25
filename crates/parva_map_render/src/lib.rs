//! Map rendering: province id raster plus palette, border lines, map modes, labels and the
//! camera (presentation layer, ADR-013).
//!
//! # How a frame is made
//!
//! * **Fill** (`shaders/map.wgsl`): an `R16Uint` raster of province ids and a
//!   256 x 256 palette texture. Every fragment finds its position in map space, wraps `x`, looks
//!   the id up and reads the colour from the palette.
//! * **Map modes** write the palette, never the raster: [`MapRenderer::set_mode`] repaints every
//!   province and the next frame uploads the dirty rows in one `write_texture`;
//!   [`MapRenderer::update_province`] repaints only the provinces that changed.
//! * **Borders** are the baked polylines of `parva_map`, one instance per segment, expanded to
//!   anti-aliased quads in the vertex shader. The draw repeats per visible wrap copy through a
//!   dynamic-offset uniform slot. A polyline's style word (province or country border) is the
//!   only thing an ownership change touches: one `write_buffer` over the span of changed words.
//! * **Camera and picking** ([`Camera`], [`picking`]): pan, zoom about the cursor, vertical
//!   bounds, horizontal wrap; screen to province answers from the CPU copy of the raster.
//! * **Labels** are glyphs placed in screen space. [`MapLabels`] shows country names from
//!   afar, curved along each territory, and province names up close; the renderer draws the
//!   [`LabelFrame`] it lays out over the borders ([`MapRenderer::set_labels`]). [`LabelLayer`]
//!   alone places straight province names for a caller that draws them itself.
//!
//! Every pass samples in map space, so a 3D surface (M3) only changes how a fragment finds its
//! map position.
//!
//! # Device loss
//!
//! The renderer keeps everything it needs on the CPU (raster in the shared [`BakedMap`],
//! palette, styles) and builds its GPU state lazily in [`MapRenderer::prepare`]. When
//! [`parva_gfx::Gpu::generation`] changed, the next `prepare` rebuilds the textures, buffers,
//! bind group and pipelines and uploads everything again.
//!
//! Border level of detail: [`MapRenderer`] keeps simplified copies of every border polyline
//! (see the [`BorderLayout`] documentation) and draws the coarsest one whose error on the screen
//! stays within [`LOD_MAX_ERROR_PX`]; zoomed out, a quarter of a million sub-pixel segments become
//! a fifth of that. [`FrameStats::lod_level`] says which level a frame used.
//!
//! # Export
//!
//! [`export::export`] draws the whole map, or a region of it, into an image of a requested size
//! independent of any camera, tile by tile when the image is larger than a texture may be, and
//! [`export::export_png`] writes it as a PNG.
//!
//! Not here yet: overlays, fog of war and the 3D surface (M3, M6).

mod borders;
mod country_labels;
mod fill;
mod labels;
mod modes;
mod palette;

pub mod camera;
pub mod export;
pub mod picking;

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use parva_gfx::wgpu;
use parva_gfx::{
    Color, GfxError, Gpu, GpuTimer, PassList, PassTarget, ShaderLibrary, ShaderSource, Submission,
    with_validation,
};
use parva_map::{BakedMap, ProvinceId, ProvinceKind};

pub use borders::{
    BorderLayout, GpuSegment, LOD_MAX_ERROR_PX, LOD_TOLERANCES, LodLevel, STYLE_COUNTRY,
    STYLE_PROVINCE, SegmentTiles, TILE, choose_level, simplify,
};
pub use camera::{Camera, DEFAULT_MAX_SCALE, MIN_SCALE_FLOOR, Viewport};
pub use country_labels::{CountryLabelStyle, LabelLevel, MapLabelStyle, MapLabels};
pub use fill::{GLOBALS_SIZE, Globals};
pub use labels::{LabelFrame, LabelLayer, LabelStyle, PlacedLabel, ShownLabel};
pub use modes::{MapMode, ModeColors, ProvinceFacts, debug_color, owner_color, province_color};
pub use palette::{PALETTE_SIDE, Palette};

/// Name of the fill shader in the renderer's [`ShaderLibrary`] (see
/// [`MapRenderer::reload_shader`]).
pub const MAP_SHADER: &str = "parva_map_render::map";

/// Name of the border shader in the renderer's [`ShaderLibrary`].
pub const BORDER_SHADER: &str = "parva_map_render::border";

/// Most wrap copies of the map one frame draws. A viewport much wider than the map is clipped to
/// the copies around the view centre: copy 0 (which holds the centre, as the camera keeps
/// `center_x` inside `0..width`), three to its left and four to its right.
pub const MAX_COPIES: usize = 8;

/// Everything that can go wrong in the map renderer.
#[derive(Debug, thiserror::Error)]
pub enum MapRenderError {
    /// The graphics layer failed (device lost, shader error, ...).
    #[error(transparent)]
    Gfx(#[from] GfxError),
    /// The text layer failed while drawing labels.
    #[error(transparent)]
    Text(#[from] parva_text::TextError),
    /// A province id is not part of the map.
    #[error("province {0} is not on this map")]
    UnknownProvince(u16),
    /// The id raster does not fit in one texture of this device.
    #[error("the {width}x{height} id raster exceeds the device limit of {limit} texels per side")]
    RasterTooLarge {
        /// Raster width.
        width: u32,
        /// Raster height.
        height: u32,
        /// `max_texture_dimension_2d` of the device.
        limit: u32,
    },
    /// The border segments do not fit in one storage buffer of this device.
    #[error("{bytes} bytes of border segments exceed the device limit of {limit} bytes")]
    BordersTooLarge {
        /// Size of the segment buffer.
        bytes: u64,
        /// The smaller of the device's buffer limits.
        limit: u64,
    },
    /// A border polyline point is far outside the map (a corrupt artifact).
    #[error("a border point ({x}, {y}) lies far outside the map")]
    BorderOutOfRange {
        /// Point x.
        x: i64,
        /// Point y.
        y: i64,
    },
}

/// Colours of the map. Nothing is converted between colour spaces (see `parva_gfx`).
#[derive(Clone, Debug, PartialEq)]
pub struct MapTheme {
    /// Clear colour and the colour outside the map (above and below it).
    pub background: Color,
    /// Province borders; the alpha is the opacity at full zoom.
    pub province_border: Color,
    /// Borders between land provinces of different owners.
    pub country_border: Color,
    /// Colour mixed into the selected province; the alpha is the mix strength.
    pub selection: Color,
    /// Colours of water, impassable land and the data ramp.
    pub modes: ModeColors,
}

impl Default for MapTheme {
    fn default() -> Self {
        Self {
            background: Color::rgba(0.04, 0.05, 0.07, 1.0),
            province_border: Color::rgba(0.10, 0.11, 0.14, 0.65),
            country_border: Color::rgba(0.02, 0.02, 0.04, 0.95),
            selection: Color::rgba(1.0, 1.0, 1.0, 0.4),
            modes: ModeColors::default(),
        }
    }
}

/// What to draw this frame.
#[derive(Clone, Copy, Debug)]
pub struct MapFrame {
    /// The camera, already normalised for `viewport`.
    pub camera: Camera,
    /// Target size in physical pixels.
    pub viewport: (u32, u32),
    /// Physical pixels per logical pixel (scales border widths).
    pub dpi: f32,
    /// Whether to draw the border pass (off for fill-only references and diagnostics).
    pub draw_borders: bool,
}

/// What a frame uploaded and drew.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// The GPU state was (re)built this frame.
    pub rebuilt: bool,
    /// Palette rows uploaded.
    pub palette_rows: u32,
    /// `write_texture` calls for the palette (0 or 1).
    pub palette_writes: u32,
    /// `write_buffer` calls for border styles (0 or 1).
    pub style_writes: u32,
    /// Border segment instances submitted, summed over wrap copies.
    pub segments_drawn: u32,
    /// Border draw calls.
    pub draw_calls: u32,
    /// The level of detail of the border segments drawn (`0`: the baked geometry; see
    /// [`MapRenderer::lod_levels`]).
    pub lod_level: u32,
}

struct CopyDraw {
    /// Dynamic offset of the uniform slot of this wrap copy.
    offset: u32,
    ranges: Vec<Range<u32>>,
}

struct GpuState {
    built_for: u64,
    fill_pipeline: wgpu::RenderPipeline,
    border_pipeline: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    stride: u32,
    _id_texture: wgpu::Texture,
    palette_texture: wgpu::Texture,
    styles: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    // Kept alive for the bind group.
    _segments: wgpu::Buffer,
}

/// The map renderer. See the [crate documentation](crate).
pub struct MapRenderer {
    map: Arc<BakedMap>,
    theme: MapTheme,
    format: wgpu::TextureFormat,
    mode: MapMode,
    /// Facts per province, indexed like `map.graph().provinces()`.
    facts: Vec<ProvinceFacts>,
    overrides: BTreeMap<u32, [u8; 4]>,
    palette: Palette,
    layout: BorderLayout,
    /// The border level of detail drawn last (kept for the hysteresis of the choice).
    lod: usize,
    /// Whether the simplified levels may be used (off: always the baked geometry).
    lod_enabled: bool,
    selected: u16,
    shaders: ShaderLibrary,
    state: Option<GpuState>,
    plan: Vec<CopyDraw>,
    draw_borders: bool,
    labels: labels::LabelPass,
}

fn rgba8(color: Color) -> [u8; 4] {
    color.0.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
}

fn align_up(value: u64, alignment: u64) -> u64 {
    value.div_ceil(alignment.max(1)) * alignment.max(1)
}

impl MapRenderer {
    /// A renderer for `map` that draws into targets of `format`. Nothing touches the GPU until
    /// the first [`MapRenderer::prepare`]; every province starts without an owner and with
    /// value `0`.
    pub fn new(
        map: Arc<BakedMap>,
        theme: MapTheme,
        format: wgpu::TextureFormat,
    ) -> Result<Self, MapRenderError> {
        let layout = BorderLayout::new(map.borders(), map.size())?;
        let count = map.graph().province_count();
        let mut shaders = ShaderLibrary::new();
        shaders.register(
            MAP_SHADER,
            ShaderSource::Embedded(include_str!("shaders/map.wgsl")),
        );
        shaders.register(
            BORDER_SHADER,
            ShaderSource::Embedded(include_str!("shaders/border.wgsl")),
        );
        let mut renderer = Self {
            palette: Palette::new(rgba8(theme.background)),
            map,
            theme,
            format,
            mode: MapMode::Political,
            facts: vec![ProvinceFacts::default(); count],
            overrides: BTreeMap::new(),
            layout,
            lod: 0,
            lod_enabled: true,
            selected: 0,
            shaders,
            state: None,
            plan: Vec::new(),
            draw_borders: true,
            labels: labels::LabelPass::default(),
        };
        renderer.repaint_all();
        Ok(renderer)
    }

    /// The labels to draw from the next [`MapRenderer::prepare`] on, over the borders; `None`
    /// draws none. See [`LabelFrame`] for when they are shown.
    pub fn set_labels(&mut self, labels: Option<LabelFrame>) {
        self.labels.set(labels);
    }

    /// The labels last given to [`MapRenderer::set_labels`].
    pub fn labels(&self) -> Option<&LabelFrame> {
        self.labels.frame()
    }

    /// The map being drawn.
    pub fn map(&self) -> &Arc<BakedMap> {
        &self.map
    }

    /// The colours in use.
    pub fn theme(&self) -> &MapTheme {
        &self.theme
    }

    /// The current map mode.
    pub fn mode(&self) -> MapMode {
        self.mode
    }

    /// The facts last given for a province.
    pub fn facts(&self, id: ProvinceId) -> Option<ProvinceFacts> {
        let index = self.map.graph().index_of(id)?;
        Some(self.facts[index])
    }

    /// The palette colour a province has in the current mode.
    pub fn province_color(&self, id: ProvinceId) -> Option<[u8; 4]> {
        self.map.graph().index_of(id)?;
        Some(self.palette.get(id.0))
    }

    fn color_of(&self, index: usize) -> [u8; 4] {
        let province = &self.map.graph().provinces()[index];
        province_color(
            self.mode,
            province.kind,
            self.facts[index],
            &self.theme.modes,
            &self.overrides,
        )
    }

    fn repaint(&mut self, index: usize) {
        let id = self.map.graph().provinces()[index].id.0;
        let color = self.color_of(index);
        self.palette.set(id, color);
    }

    fn repaint_all(&mut self) {
        for index in 0..self.facts.len() {
            self.repaint(index);
        }
    }

    /// Switches the map mode. Every province is repainted on the CPU now and the next frame
    /// uploads the palette in one call; the id raster and the borders are not touched.
    pub fn set_mode(&mut self, mode: MapMode) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.repaint_all();
    }

    /// Overrides (`Some`) or restores (`None`) the political colour of an owner.
    pub fn set_owner_color(&mut self, owner: u32, color: Option<[u8; 4]>) {
        let changed = match color {
            Some(color) => self.overrides.insert(owner, color) != Some(color),
            None => self.overrides.remove(&owner).is_some(),
        };
        if changed {
            for index in 0..self.facts.len() {
                if self.facts[index].owner == owner {
                    self.repaint(index);
                }
            }
        }
    }

    /// Highlights a province (or none).
    pub fn select(&mut self, province: Option<ProvinceId>) {
        self.selected = province.map_or(0, |id| id.0);
    }

    /// Allows (the default) or forbids the simplified border levels; forbidden, every frame
    /// draws the baked geometry. For comparisons and diagnostics.
    pub fn set_lod_enabled(&mut self, enabled: bool) {
        self.lod_enabled = enabled;
    }

    /// The levels of detail of the border geometry: for each, its tolerance in map pixels and its
    /// number of segments. Level `0` is the baked geometry.
    pub fn lod_levels(&self) -> Vec<(f32, usize)> {
        self.layout
            .levels()
            .iter()
            .map(|level| (level.tolerance(), level.segment_count()))
            .collect()
    }

    /// The highlighted province.
    pub fn selected(&self) -> Option<ProvinceId> {
        (self.selected != 0).then_some(ProvinceId(self.selected))
    }

    /// The style of the border between two provinces: a country border when both are land with
    /// different owners.
    fn border_style(&self, a: u16, b: u16) -> u32 {
        let graph = self.map.graph();
        let (Some(ia), Some(ib)) = (graph.index_of(ProvinceId(a)), graph.index_of(ProvinceId(b)))
        else {
            return STYLE_PROVINCE;
        };
        let land = |i: usize| graph.provinces()[i].kind == ProvinceKind::Land;
        if land(ia) && land(ib) && self.facts[ia].owner != self.facts[ib].owner {
            STYLE_COUNTRY
        } else {
            STYLE_PROVINCE
        }
    }

    /// Gives a province new facts; only that province's palette texel and, when its owner
    /// changed, the style words of its borders are touched. Returns whether anything changed.
    pub fn update_province(
        &mut self,
        id: ProvinceId,
        facts: ProvinceFacts,
    ) -> Result<bool, MapRenderError> {
        let index = self
            .map
            .graph()
            .index_of(id)
            .ok_or(MapRenderError::UnknownProvince(id.0))?;
        let before = self.facts[index];
        if before == facts {
            return Ok(false);
        }
        self.facts[index] = facts;
        self.repaint(index);
        if before.owner != facts.owner {
            for slot in 0..self.layout.polylines_of(id.0).len() {
                let polyline = self.layout.polylines_of(id.0)[slot] as usize;
                let (a, b) = self.layout.pair(polyline);
                let style = self.border_style(a, b);
                self.layout.set_style(polyline, style);
            }
        }
        Ok(true)
    }

    /// Gives provinces new values and keeps their owners: the feed of [`MapMode::Debug`], where
    /// the host maps one table column to a number per province. Returns how many changed; stops
    /// at the first unknown province (the ones before it stay applied).
    pub fn update_values(
        &mut self,
        values: impl IntoIterator<Item = (ProvinceId, u32)>,
    ) -> Result<usize, MapRenderError> {
        let mut changed = 0;
        for (id, value) in values {
            let index = self
                .map
                .graph()
                .index_of(id)
                .ok_or(MapRenderError::UnknownProvince(id.0))?;
            let facts = ProvinceFacts {
                value,
                ..self.facts[index]
            };
            changed += usize::from(self.update_province(id, facts)?);
        }
        Ok(changed)
    }

    /// [`MapRenderer::update_province`] for many provinces; returns how many changed. Stops at
    /// the first unknown province (the ones before it stay applied).
    pub fn update_provinces(
        &mut self,
        updates: impl IntoIterator<Item = (ProvinceId, ProvinceFacts)>,
    ) -> Result<usize, MapRenderError> {
        let mut changed = 0;
        for (id, facts) in updates {
            changed += usize::from(self.update_province(id, facts)?);
        }
        Ok(changed)
    }

    /// The province under a screen position (CPU picking).
    pub fn pick(
        &self,
        camera: &Camera,
        viewport: Viewport,
        sx: f64,
        sy: f64,
    ) -> Option<ProvinceId> {
        picking::pick(self.map.raster(), camera, viewport, sx, sy)
    }

    fn build_state(&mut self, gpu: &Gpu) -> Result<GpuState, MapRenderError> {
        let device = gpu.device();
        let limits = device.limits();
        let size = self.map.size();
        if size.width > limits.max_texture_dimension_2d
            || size.height > limits.max_texture_dimension_2d
        {
            return Err(MapRenderError::RasterTooLarge {
                width: size.width,
                height: size.height,
                limit: limits.max_texture_dimension_2d,
            });
        }
        let segment_bytes = (self.layout.segments().len().max(1) * size_of::<GpuSegment>()) as u64;
        let buffer_limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        if segment_bytes > buffer_limit {
            return Err(MapRenderError::BordersTooLarge {
                bytes: segment_bytes,
                limit: buffer_limit,
            });
        }

        let map_module = self.shaders.module(gpu, MAP_SHADER)?.clone();
        let border_module = self.shaders.module(gpu, BORDER_SHADER)?.clone();

        let id_texture = fill::create_id_texture(device, gpu.queue(), self.map.raster());
        let palette_texture = fill::create_palette_texture(device);
        // The whole palette and every style word are written from the CPU copies now.
        self.palette.mark_all_dirty();
        if let Some((lo, hi)) = self.palette.take_dirty_rows() {
            fill::write_palette_rows(gpu.queue(), &palette_texture, &self.palette, lo, hi);
        }

        let stride = align_up(
            GLOBALS_SIZE,
            u64::from(limits.min_uniform_buffer_offset_alignment),
        );
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("parva_map_render globals"),
            size: stride * (1 + MAX_COPIES) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let segments = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("parva_map_render border segments"),
            size: segment_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if !self.layout.segments().is_empty() {
            gpu.queue()
                .write_buffer(&segments, 0, bytemuck::cast_slice(self.layout.segments()));
        }
        let styles = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("parva_map_render border styles"),
            size: (self.layout.polyline_count().max(1) * size_of::<u32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.layout.mark_all_dirty();
        if self.layout.take_dirty().is_some() {
            gpu.queue()
                .write_buffer(&styles, 0, bytemuck::cast_slice(self.layout.styles()));
        }

        let bind_layout = fill::bind_group_layout(device);
        let id_view = id_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let palette_view = palette_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("parva_map_render bindings"),
            layout: &bind_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &uniform,
                        offset: 0,
                        size: std::num::NonZeroU64::new(GLOBALS_SIZE),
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
                    resource: segments.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: styles.as_entire_binding(),
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("parva_map_render pipeline layout"),
            bind_group_layouts: &[Some(&bind_layout)],
            immediate_size: 0,
        });
        let fill_pipeline = fill::make_pipeline(
            device,
            &pipeline_layout,
            &map_module,
            ["vs_fill", "fs_fill"],
            self.format,
            None,
            wgpu::PrimitiveTopology::TriangleList,
        );
        let border_pipeline = fill::make_pipeline(
            device,
            &pipeline_layout,
            &border_module,
            ["vs_border", "fs_border"],
            self.format,
            Some(wgpu::BlendState::ALPHA_BLENDING),
            // One four-vertex strip per segment instance (`border.wgsl`).
            wgpu::PrimitiveTopology::TriangleStrip,
        );
        Ok(GpuState {
            built_for: gpu.generation(),
            fill_pipeline,
            border_pipeline,
            uniform,
            stride: stride as u32,
            _id_texture: id_texture,
            palette_texture,
            styles,
            bind_group,
            _segments: segments,
        })
    }

    /// Replaces the WGSL of the fill ([`MAP_SHADER`]) or the border ([`BORDER_SHADER`]) pass
    /// with `source`; the next frame draws with it. The GPU state is rebuilt from the CPU copies
    /// (the id raster is uploaded again), which is fine for development hot reload.
    ///
    /// When the text does not compile, or the pipelines cannot be built from it, the error comes
    /// back and the old shader keeps drawing.
    pub fn reload_shader(
        &mut self,
        gpu: &Gpu,
        name: &str,
        source: &str,
    ) -> Result<(), MapRenderError> {
        gpu.ensure_alive()?;
        if name != MAP_SHADER && name != BORDER_SHADER {
            return Err(GfxError::Invalid(format!("unknown shader `{name}`")).into());
        }
        let other = if name == MAP_SHADER {
            BORDER_SHADER
        } else {
            MAP_SHADER
        };
        let other = self.shaders.module(gpu, other)?.clone();
        let format = self.format;
        self.shaders.reload_checked(gpu, name, source, |module| {
            let (map_module, border_module) = if name == MAP_SHADER {
                (module, &other)
            } else {
                (&other, module)
            };
            // Build the pipelines once to see that they are valid; the real ones come with the
            // rebuilt state below.
            with_validation(gpu, name, |device| {
                let bind_layout = fill::bind_group_layout(device);
                let pipeline_layout =
                    device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("parva_map_render reload check"),
                        bind_group_layouts: &[Some(&bind_layout)],
                        immediate_size: 0,
                    });
                let _fill = fill::make_pipeline(
                    device,
                    &pipeline_layout,
                    map_module,
                    ["vs_fill", "fs_fill"],
                    format,
                    None,
                    wgpu::PrimitiveTopology::TriangleList,
                );
                let _border = fill::make_pipeline(
                    device,
                    &pipeline_layout,
                    border_module,
                    ["vs_border", "fs_border"],
                    format,
                    Some(wgpu::BlendState::ALPHA_BLENDING),
                    wgpu::PrimitiveTopology::TriangleStrip,
                );
            })
        })?;
        self.state = None;
        Ok(())
    }

    /// Builds (or after a device loss rebuilds) the GPU state, uploads what changed since the
    /// last frame (one palette `write_texture`, one style `write_buffer`), writes the uniform
    /// slots and decides which border segments are drawn. Call [`MapRenderer::draw`] (or use
    /// [`MapRenderer::render`]) afterwards.
    pub fn prepare(&mut self, gpu: &Gpu, frame: &MapFrame) -> Result<FrameStats, MapRenderError> {
        profiling::scope!("MapRenderer::prepare");
        gpu.ensure_alive()?;
        let mut stats = FrameStats::default();
        let stale = self
            .state
            .as_ref()
            .is_none_or(|s| s.built_for != gpu.generation());
        if stale {
            self.state = Some(self.build_state(gpu)?);
            stats.rebuilt = true;
        }
        let Some(state) = self.state.as_ref() else {
            return Err(GfxError::InvalidHandle.into());
        };

        if let Some((lo, hi)) = self.palette.take_dirty_rows() {
            stats.palette_rows = fill::write_palette_rows(
                gpu.queue(),
                &state.palette_texture,
                &self.palette,
                lo,
                hi,
            );
            stats.palette_writes = 1;
        }
        // One `write_buffer` call over the whole span: each call allocates a staging buffer, so
        // a few hundred 4-byte writes cost more than one write of the span.
        if let Some((first, last)) = self.layout.take_dirty() {
            gpu.queue().write_buffer(
                &state.styles,
                first as u64 * size_of::<u32>() as u64,
                bytemuck::cast_slice(&self.layout.styles()[first..=last]),
            );
            stats.style_writes = 1;
        }

        let viewport = Viewport::new(frame.viewport.0, frame.viewport.1);
        let camera = &frame.camera;
        let map_w = camera.map_width();
        let map_size = [map_w as f32, camera.map_height() as f32];
        let logical_scale = camera.scale / f64::from(frame.dpi);
        let province_alpha = ((logical_scale - 0.3) / 0.5).clamp(0.0, 1.0) as f32;
        let theme = &self.theme;
        let globals = |wrap_offset: f32| Globals {
            center: [camera.center_x as f32, camera.center_y as f32],
            viewport: [viewport.width as f32, viewport.height as f32],
            map_size,
            scale: camera.scale as f32,
            dpi: frame.dpi,
            wrap_offset,
            selected: u32::from(self.selected),
            province_alpha,
            pad: 0.0,
            background: theme.background.0,
            selection: theme.selection.0,
            province_border: theme.province_border.0,
            country_border: theme.country_border.0,
        };

        // Slot 0 is the base (fill) slot; slot `1 + i` draws wrap copy `first + i`.
        self.draw_borders = frame.draw_borders;
        self.plan.clear();
        let stride = state.stride as usize;
        let mut bytes = vec![0u8; stride * (1 + MAX_COPIES)];
        let mut write_slot = |slot: usize, globals: Globals| {
            let at = slot * stride;
            bytes[at..at + size_of::<Globals>()].copy_from_slice(bytemuck::bytes_of(&globals));
        };
        write_slot(0, globals(0.0));
        let mut slots = 1;
        if frame.draw_borders {
            self.lod = if self.lod_enabled {
                self.layout.choose_level(camera.scale, self.lod)
            } else {
                0
            };
            stats.lod_level = self.lod as u32;
            let level = &self.layout.levels()[self.lod];
            let (tiles, base) = (level.tiles(), level.base());
            let copies = camera.visible_copies(viewport, tiles.x_extent());
            let [x_lo, x_hi, y_lo, y_hi] = camera.view_rect(viewport);
            // Widest line half width plus anti-aliasing, generously, in map pixels.
            let reach = 5.0 * f64::from(frame.dpi) / camera.scale;
            // Keep the `MAX_COPIES` copies around the centre when the view is absurdly wide.
            let low = (*copies.start()).max(-(MAX_COPIES as i32 / 2 - 1));
            let high = (*copies.end()).min(low + MAX_COPIES as i32 - 1);
            for k in low..=high {
                if slots > MAX_COPIES {
                    break;
                }
                let shift = f64::from(k) * map_w;
                let mut ranges = Vec::new();
                // A copy shifted by `k` widths shows the segments at `x - k * width`.
                tiles.ranges([x_lo - shift, x_hi - shift, y_lo, y_hi], reach, &mut ranges);
                // The ranges are relative to the level; the segment buffer holds every level.
                for range in &mut ranges {
                    *range = range.start + base..range.end + base;
                }
                if ranges.is_empty() {
                    continue;
                }
                write_slot(slots, globals((shift) as f32));
                stats.draw_calls += ranges.len() as u32;
                stats.segments_drawn += ranges.iter().map(|r| r.end - r.start).sum::<u32>();
                self.plan.push(CopyDraw {
                    offset: (slots * stride) as u32,
                    ranges,
                });
                slots += 1;
            }
        }
        gpu.queue()
            .write_buffer(&state.uniform, 0, &bytes[..stride * slots]);
        self.labels.prepare(gpu, self.format, camera, viewport)?;
        Ok(stats)
    }

    /// Records the fill, border and label draws into a pass whose target has the renderer's format.
    /// Does nothing before the first [`MapRenderer::prepare`].
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        let Some(state) = &self.state else {
            return;
        };
        pass.set_pipeline(&state.fill_pipeline);
        pass.set_bind_group(0, &state.bind_group, &[0]);
        pass.draw(0..3, 0..1);
        if self.draw_borders && !self.plan.is_empty() {
            pass.set_pipeline(&state.border_pipeline);
            for copy in &self.plan {
                pass.set_bind_group(0, &state.bind_group, &[copy.offset]);
                for range in &copy.ranges {
                    pass.draw(0..4, range.clone());
                }
            }
        }
        self.labels.draw(pass);
    }

    /// Prepares and draws one frame into `target` in a single pass cleared to the theme's
    /// background, and submits it.
    pub fn render(
        &mut self,
        gpu: &Gpu,
        target: PassTarget<'_>,
        frame: &MapFrame,
        timing: Option<(&GpuTimer, u64)>,
    ) -> Result<(FrameStats, Submission), MapRenderError> {
        let stats = self.prepare(gpu, frame)?;
        let this: &MapRenderer = self;
        let mut passes = PassList::new("map frame");
        passes.pass(
            "map pass",
            target,
            Some(this.theme.background),
            move |pass| this.draw(pass),
        );
        let submission = passes.submit(gpu, timing)?;
        Ok((stats, submission))
    }
}
