//! The inspector: every table of the simulation as rows and columns, found through reflection.
//!
//! A table is read the way saves and hashes read it: [`AnyTable::visit_dyn`] reports each canonical
//! column as canonical bytes, and the column's [`ColumnMeta`] says how to decode them. The game
//! only names its tables ([`TableSource`]); nothing here knows a column by name.
//!
//! The inspector never writes the world. An edit is a proposal: the game's [`EditHandler`] turns it
//! into a command, or says why it cannot, and the command travels through the same queue and the
//! same validation as the player's.
//!
//! It is an [`Overlay`](parva_app::Overlay) of the client loop, so a failure in here switches the
//! inspector off and leaves the game running.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use egui::{Pos2, Rect as EguiRect, ViewportId, vec2};
use parva_app::{FrameProfile, Overlay, OverlayCx};
use parva_det::Fx;
use parva_gfx::{GfxError, wgpu};
use parva_host::{HostView, MetricsSnapshot, Published};
use parva_platform::Window;
use parva_platform::winit::event::WindowEvent;
use parva_sim::{
    AnyColumn, AnyTable, ByteReader, ColumnMeta, DecodeError, Snapshot, TableMeta, TableVisitor,
};

use crate::egui_render::EguiRenderer;
use crate::profile;

/// Why the developer tools cannot start.
#[derive(Debug, thiserror::Error)]
pub enum DevtoolsError {
    /// None of the candidate font files could be read. egui ships no font in this build.
    #[error("no usable font among the {tried} candidates (set PARVA_DEVTOOLS_FONT to a .ttf file)")]
    NoFont {
        /// How many paths were tried.
        tried: usize,
    },
}

/// Which tables of a snapshot the inspector lists. The game implements it: it is the one place
/// that names the table types.
pub trait TableSource {
    /// The tables of `snapshot`, in the order the inspector lists them.
    fn tables<'a>(&self, snapshot: &'a Snapshot) -> Vec<&'a dyn AnyTable>;
}

/// An edit the user asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellEdit<'a> {
    /// Table name.
    pub table: &'a str,
    /// Row slot.
    pub row: u32,
    /// Column name.
    pub column: &'a str,
    /// The text the user typed.
    pub text: &'a str,
}

/// Turns an edit into a command.
pub trait EditHandler {
    /// Submits the command that makes `edit` happen. `Ok` carries a short confirmation, `Err` the
    /// reason nothing was submitted (no command edits that column, the text does not parse, the
    /// command was refused).
    ///
    /// # Errors
    ///
    /// The reason the edit cannot be made.
    fn edit(
        &mut self,
        host: &HostView,
        published: &Published,
        edit: &CellEdit<'_>,
    ) -> Result<String, String>;
}

/// An [`EditHandler`] for games with no editable column.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReadOnly;

impl EditHandler for ReadOnly {
    fn edit(
        &mut self,
        _host: &HostView,
        _published: &Published,
        _edit: &CellEdit<'_>,
    ) -> Result<String, String> {
        Err("this game has no command that edits a table cell".to_owned())
    }
}

/// How the inspector starts.
#[derive(Clone, Debug)]
pub struct InspectorConfig {
    /// Font files to try, in order. The first that reads is used for every text style.
    pub font_candidates: Vec<PathBuf>,
    /// Whether the window is open at the start.
    pub start_visible: bool,
}

impl Default for InspectorConfig {
    fn default() -> Self {
        let mut font_candidates = Vec::new();
        if let Some(path) = std::env::var_os("PARVA_DEVTOOLS_FONT") {
            font_candidates.push(PathBuf::from(path));
        }
        for path in [
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            "/Library/Fonts/Arial.ttf",
            "C:\\Windows\\Fonts\\segoeui.ttf",
            "C:\\Windows\\Fonts\\arial.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        ] {
            font_candidates.push(PathBuf::from(path));
        }
        InspectorConfig {
            font_candidates,
            start_visible: true,
        }
    }
}

/// One decoded column: its raw cell values (what [`format_cell`] renders).
#[derive(Clone, Debug)]
pub struct DecodedColumn {
    /// Column name.
    pub name: &'static str,
    /// Value type name as the reflection reports it.
    pub ty: &'static str,
    /// The table a relation column points at.
    pub relation: Option<&'static str>,
    /// Whether the canonical bytes decoded cleanly.
    pub ok: bool,
    /// One raw value per row (`i64` and `Fx` as their two's-complement bits).
    pub values: Vec<u64>,
}

/// A table read out through reflection.
#[derive(Clone, Debug)]
pub struct DecodedTable {
    /// Table name.
    pub name: &'static str,
    /// Slots in the table (every column has this many cells).
    pub rows: usize,
    /// The columns, allocator columns (`$generations`, `$links`) first.
    pub columns: Vec<DecodedColumn>,
}

/// Reads the canonical columns of a table into a [`DecodedTable`].
pub fn decode_table(table: &dyn AnyTable) -> DecodedTable {
    let meta: &'static TableMeta = table.meta();
    let mut decoder = Decoder {
        table: meta,
        columns: Vec::new(),
    };
    table.visit_dyn(&mut decoder);
    let rows = decoder
        .columns
        .iter()
        .map(|column| column.values.len())
        .max()
        .unwrap_or(0);
    DecodedTable {
        name: meta.name,
        rows,
        columns: decoder.columns,
    }
}

struct Decoder {
    table: &'static TableMeta,
    columns: Vec<DecodedColumn>,
}

impl TableVisitor for Decoder {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        let relation = self
            .table
            .column(meta.name)
            .and_then(|declared| declared.relation);
        let mut decoded = DecodedColumn {
            name: meta.name,
            ty: meta.ty,
            relation,
            ok: true,
            values: Vec::with_capacity(column.len()),
        };
        let mut bytes = Vec::new();
        for chunk in 0..column.chunk_count() {
            bytes.clear();
            column.write_chunk(chunk, &mut bytes);
            let remaining = column.len().saturating_sub(chunk * column.chunk_rows());
            let rows = remaining.min(column.chunk_rows());
            let mut reader = ByteReader::new(&bytes);
            for _ in 0..rows {
                match read_cell(meta.ty, &mut reader) {
                    Ok(value) => decoded.values.push(value),
                    Err(_) => {
                        decoded.ok = false;
                        break;
                    }
                }
            }
            if !decoded.ok {
                break;
            }
        }
        self.columns.push(decoded);
    }

    fn scalar(&mut self, _name: &'static str, _value: u64) {}
}

fn read_cell(ty: &str, reader: &mut ByteReader<'_>) -> Result<u64, DecodeError> {
    match ty {
        "u8" => reader.read_u8().map(u64::from),
        "u16" => reader.read_u16().map(u64::from),
        "u32" => reader.read_u32().map(u64::from),
        "u64" => reader.read_u64(),
        "i32" => reader.read_i32().map(|v| i64::from(v) as u64),
        "i64" => reader.read_i64().map(|v| v as u64),
        "bool" => reader.read_bool().map(u64::from),
        "Fx" => reader.read_fx().map(|v| v.raw() as u64),
        // Row ids: the packed `generation << 32 | index`.
        _ => reader.read_u64(),
    }
}

/// The text of one cell.
pub fn format_cell(column: &DecodedColumn, row: usize) -> String {
    let Some(&raw) = column.values.get(row) else {
        return String::new();
    };
    match column.ty {
        "bool" => (raw != 0).to_string(),
        "Fx" => Fx::from_raw(raw as i64).to_string(),
        "i32" | "i64" => (raw as i64).to_string(),
        "u8" | "u16" | "u32" | "u64" => raw.to_string(),
        _ => {
            let index = raw & 0xffff_ffff;
            let generation = raw >> 32;
            if index == u64::from(u32::MAX) {
                "none".to_owned()
            } else if generation == 0 {
                index.to_string()
            } else {
                format!("{index}g{generation}")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Tables,
    Profile,
}

struct Selection {
    table: usize,
    cell: Option<(usize, usize)>,
    edit_text: String,
    status: String,
}

struct Cache {
    key: (u64, u64, usize),
    table: DecodedTable,
}

/// What the inspector has done, readable from outside (tests and smoke runs check it).
#[derive(Debug, Default)]
pub struct InspectorStats {
    /// Frames the window was built and drawn.
    pub frames_drawn: AtomicU64,
    /// Meshes egui produced in the last drawn frame.
    pub meshes: AtomicUsize,
    /// Slots of the table decoded last (the selected table).
    pub rows_decoded: AtomicUsize,
}

/// The developer tools window: a table inspector and the system profile.
pub struct Inspector {
    stats: Arc<InspectorStats>,
    ctx: egui::Context,
    winit: Option<egui_winit::State>,
    renderer: Option<EguiRenderer>,
    source: Box<dyn TableSource>,
    edits: Box<dyn EditHandler>,
    visible: bool,
    tab: Tab,
    selection: Selection,
    cache: Option<Cache>,
    started: Instant,
}

impl Inspector {
    /// An inspector over the tables `source` names.
    ///
    /// # Errors
    ///
    /// Fails when no font can be read.
    pub fn new(
        config: &InspectorConfig,
        source: Box<dyn TableSource>,
        edits: Box<dyn EditHandler>,
    ) -> Result<Inspector, DevtoolsError> {
        let font = config
            .font_candidates
            .iter()
            .find_map(|path| std::fs::read(path).ok())
            .ok_or(DevtoolsError::NoFont {
                tried: config.font_candidates.len(),
            })?;
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::empty();
        fonts.font_data.insert(
            "devtools".to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(font)),
        );
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push("devtools".to_owned());
        }
        ctx.set_fonts(fonts);
        Ok(Inspector {
            stats: Arc::new(InspectorStats::default()),
            ctx,
            winit: None,
            renderer: None,
            source,
            edits,
            visible: config.start_visible,
            tab: Tab::Tables,
            selection: Selection {
                table: 0,
                cell: None,
                edit_text: String::new(),
                status: String::new(),
            },
            cache: None,
            started: Instant::now(),
        })
    }

    /// A handle on the counters of what the inspector did.
    pub fn stats(&self) -> Arc<InspectorStats> {
        Arc::clone(&self.stats)
    }

    /// Whether the window is open.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Opens or closes the window.
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    fn manual_input(&self, size: (u32, u32), scale: f32) -> egui::RawInput {
        let mut raw = egui::RawInput {
            screen_rect: Some(EguiRect::from_min_size(
                Pos2::ZERO,
                vec2(size.0 as f32 / scale, size.1 as f32 / scale),
            )),
            time: Some(self.started.elapsed().as_secs_f64()),
            ..egui::RawInput::default()
        };
        raw.viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(scale);
        raw
    }
}

impl Overlay for Inspector {
    fn raw_event(&mut self, window: &Window, event: &WindowEvent) -> bool {
        if !self.visible || matches!(event, WindowEvent::RedrawRequested) {
            return false;
        }
        match self.winit.as_mut() {
            Some(state) => state.on_window_event(window.winit(), event).consumed,
            None => false,
        }
    }

    fn toggle(&mut self) {
        self.visible = !self.visible;
    }

    fn name(&self) -> &str {
        "developer tools"
    }

    fn prepare(&mut self, cx: &mut OverlayCx<'_>) -> Result<bool, GfxError> {
        profiling::scope!("Inspector::prepare");
        if self.renderer.is_none() {
            self.renderer = Some(EguiRenderer::new(cx.gpu, cx.format)?);
        }
        if !self.visible {
            return Ok(false);
        }
        let raw = match cx.window {
            Some(window) => {
                let state = self.winit.get_or_insert_with(|| {
                    let max_texture_side =
                        cx.gpu.device().limits().max_texture_dimension_2d as usize;
                    egui_winit::State::new(
                        self.ctx.clone(),
                        ViewportId::ROOT,
                        window,
                        Some(window.scale_factor() as f32),
                        None,
                        Some(max_texture_side),
                    )
                });
                state.take_egui_input(window.winit())
            }
            None => self.manual_input(cx.size, cx.scale),
        };

        let published = cx.host.latest();
        let metrics = cx.host.metrics();
        let generation = cx.host.generation();
        let view = cx.host.view().clone();
        let tab = &mut self.tab;
        let selection = &mut self.selection;
        let cache = &mut self.cache;
        let source = &*self.source;
        let edits = &mut *self.edits;
        let profile = cx.profile;
        let full = self.ctx.run_pass(raw, |ctx| {
            egui::Window::new("Developer tools")
                .default_pos([16.0, 220.0])
                .default_size([760.0, 440.0])
                .show(ctx, |ui| {
                    show_window(
                        ui,
                        &mut WindowState {
                            tab: &mut *tab,
                            selection: &mut *selection,
                            cache: &mut *cache,
                            source,
                            edits: &mut *edits,
                        },
                        &Inputs {
                            published: &published,
                            generation,
                            metrics: &metrics,
                            profile,
                            view: &view,
                        },
                    );
                });
        });

        if let (Some(state), Some(window)) = (self.winit.as_mut(), cx.window) {
            state.handle_platform_output(window.winit(), full.platform_output);
        }
        let primitives = self.ctx.tessellate(full.shapes, full.pixels_per_point);
        let mut textures = full.textures_delta;
        let Some(renderer) = self.renderer.as_mut() else {
            textures.clear();
            return Ok(false);
        };
        let updated = renderer.update_textures(cx.gpu, cx.resources, &textures);
        // egui panics when a texture delta is dropped unapplied; this one is spent either way.
        textures.clear();
        updated?;
        let drawn = renderer.prepare(
            cx.gpu,
            cx.resources,
            &primitives,
            full.pixels_per_point,
            cx.size,
        )?;
        self.stats
            .meshes
            .store(renderer.meshes(), Ordering::Relaxed);
        if let Some(cache) = &self.cache {
            self.stats
                .rows_decoded
                .store(cache.table.rows, Ordering::Relaxed);
        }
        if drawn {
            self.stats.frames_drawn.fetch_add(1, Ordering::Relaxed);
        }
        Ok(drawn)
    }

    fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if let Some(renderer) = &self.renderer {
            renderer.draw(pass);
        }
    }
}

struct WindowState<'a> {
    tab: &'a mut Tab,
    selection: &'a mut Selection,
    cache: &'a mut Option<Cache>,
    source: &'a dyn TableSource,
    edits: &'a mut dyn EditHandler,
}

struct Inputs<'a> {
    published: &'a Published,
    generation: u64,
    metrics: &'a MetricsSnapshot,
    profile: &'a FrameProfile,
    view: &'a HostView,
}

fn show_window(ui: &mut egui::Ui, state: &mut WindowState<'_>, inputs: &Inputs<'_>) {
    ui.horizontal(|ui| {
        ui.selectable_value(state.tab, Tab::Tables, "Tables");
        ui.selectable_value(state.tab, Tab::Profile, "System profile");
        ui.weak(format!(
            "tick {} | hash {:#018x}",
            inputs.published.tick, inputs.published.hash
        ));
    });
    ui.separator();
    match *state.tab {
        Tab::Tables => show_tables(ui, state, inputs),
        Tab::Profile => profile::show(ui, inputs.metrics, inputs.profile),
    }
}

fn show_tables(ui: &mut egui::Ui, state: &mut WindowState<'_>, inputs: &Inputs<'_>) {
    let tables = state.source.tables(&inputs.published.snapshot);
    if tables.is_empty() {
        ui.label("The game exposes no tables.");
        return;
    }
    state.selection.table = state.selection.table.min(tables.len() - 1);
    ui.horizontal_wrapped(|ui| {
        for (index, table) in tables.iter().enumerate() {
            let chosen = state.selection.table == index;
            if ui.selectable_label(chosen, table.name()).clicked() && !chosen {
                state.selection.table = index;
                state.selection.cell = None;
                state.selection.edit_text.clear();
            }
        }
    });
    ui.separator();

    let key = (
        inputs.generation,
        inputs.published.sequence,
        state.selection.table,
    );
    if state.cache.as_ref().is_none_or(|cache| cache.key != key) {
        *state.cache = Some(Cache {
            key,
            table: decode_table(tables[state.selection.table]),
        });
    }
    let Some(cache) = state.cache.as_ref() else {
        return;
    };
    let table = &cache.table;
    ui.label(format!(
        "{}: {} slots, {} columns",
        table.name,
        table.rows,
        table.columns.len()
    ));

    // The edit bar.
    ui.horizontal(|ui| match state.selection.cell {
        Some((row, column)) => {
            let name = table.columns.get(column).map_or("?", |c| c.name);
            ui.label(format!("{}.{name}[{row}]", table.name));
            ui.text_edit_singleline(&mut state.selection.edit_text);
            if ui.button("Apply as command").clicked()
                && let Ok(row) = u32::try_from(row)
            {
                let edit = CellEdit {
                    table: table.name,
                    row,
                    column: name,
                    text: &state.selection.edit_text,
                };
                state.selection.status =
                    match state.edits.edit(inputs.view, inputs.published, &edit) {
                        Ok(done) => done,
                        Err(why) => format!("refused: {why}"),
                    };
            }
        }
        None => {
            ui.weak("Click a cell to propose a new value; edits go through the command queue.");
        }
    });
    if !state.selection.status.is_empty() {
        ui.label(state.selection.status.clone());
    }
    ui.separator();

    if table.columns.is_empty() || table.rows == 0 {
        ui.label("The table has no rows.");
        return;
    }
    let width = ((ui.available_width() - 56.0) / table.columns.len() as f32).clamp(56.0, 160.0);
    let row_height = 22.0;
    ui.horizontal(|ui| {
        ui.add_sized(
            [48.0, row_height],
            egui::Label::new(egui::RichText::new("slot").strong()),
        );
        for column in &table.columns {
            let title = egui::RichText::new(column.name).strong();
            let response = ui.add_sized([width, row_height], egui::Label::new(title).truncate());
            if let Some(target) = column.relation {
                response.on_hover_text(format!("{} (row of `{target}`)", column.ty));
            } else {
                response.on_hover_text(column.ty);
            }
        }
    });
    egui::ScrollArea::vertical().auto_shrink(false).show_rows(
        ui,
        row_height,
        table.rows,
        |ui, range| {
            for row in range {
                ui.horizontal(|ui| {
                    ui.add_sized([48.0, row_height], egui::Label::new(row.to_string()));
                    for (index, column) in table.columns.iter().enumerate() {
                        let text = if column.ok {
                            format_cell(column, row)
                        } else {
                            "?".to_owned()
                        };
                        let chosen = state.selection.cell == Some((row, index));
                        let response = ui.add_sized(
                            [width, row_height],
                            egui::Button::selectable(chosen, text.clone()).frame(false),
                        );
                        if response.clicked() {
                            state.selection.cell = Some((row, index));
                            state.selection.edit_text = text;
                        }
                    }
                });
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(ty: &'static str, values: Vec<u64>) -> DecodedColumn {
        DecodedColumn {
            name: "c",
            ty,
            relation: None,
            ok: true,
            values,
        }
    }

    #[test]
    fn cells_render_by_their_type() {
        assert_eq!(format_cell(&column("bool", vec![1, 0]), 0), "true");
        assert_eq!(format_cell(&column("bool", vec![1, 0]), 1), "false");
        assert_eq!(format_cell(&column("u32", vec![7]), 0), "7");
        assert_eq!(format_cell(&column("i64", vec![(-5i64) as u64]), 0), "-5");
        let two_and_a_half = Fx::from_ratio(5, 2).raw() as u64;
        assert_eq!(format_cell(&column("Fx", vec![two_and_a_half]), 0), "2.5");
    }

    #[test]
    fn row_ids_show_slot_and_generation() {
        let none = u64::from(u32::MAX);
        let id = (3u64 << 32) | 9;
        assert_eq!(
            format_cell(&column("CountryId", vec![none, 4, id]), 0),
            "none"
        );
        assert_eq!(format_cell(&column("CountryId", vec![none, 4, id]), 1), "4");
        assert_eq!(
            format_cell(&column("CountryId", vec![none, 4, id]), 2),
            "9g3"
        );
    }

    #[test]
    fn a_row_past_the_end_is_empty() {
        assert_eq!(format_cell(&column("u8", vec![1]), 5), "");
    }
}
