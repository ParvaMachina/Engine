//! The developer window: an [`Overlay`] of the client loop with one tab per panel.
//!
//! The first tab, and the oldest, is the table inspector: every table of the simulation as rows and
//! columns, found through reflection. A table is read the way saves and hashes read it:
//! [`AnyTable::visit_dyn`] reports each canonical column as canonical bytes, and the column's
//! [`ColumnMeta`] says how to decode them (a history ring is read as a [`CellValue::Series`]). The
//! game only names its tables ([`TableSource`]); nothing here knows a column by name.
//!
//! The window never writes the world. An edit is a proposal: the game's [`EditHandler`] turns it
//! into a command, or says why it cannot, and the command travels through the same queue and the
//! same validation as the player's. The other tabs (events, commands, writes, rules, timeline,
//! console, strings, profile) are [`Panel`]s with the same rule.
//!
//! It is an [`Overlay`] of the client loop, so a failure in here switches the window off and leaves
//! the game running; inside the window each panel is a failure domain of its own.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Instant;

use egui::{Pos2, Rect as EguiRect, ViewportId, vec2};
use parva_app::{HostHandle, Overlay, OverlayCx};
use parva_det::Fx;
use parva_gfx::{GfxError, wgpu};
use parva_host::HostView;
use parva_host::Published;
use parva_host::Status;
use parva_platform::Window;
use parva_platform::winit::event::WindowEvent;
use parva_sim::{
    AnyColumn, AnyTable, ByteReader, CellValue, ColumnMeta, DecodeError, Snapshot, TableMeta,
    TableVisitor,
};

use crate::capture::{CaptureRequest, SimCapture, capture_sim};
use crate::commands::CommandsPanel;
use crate::console::{ConsoleHandler, ConsolePanel, NoVerbs};
use crate::egui_render::EguiRenderer;
use crate::events::EventsPanel;
use crate::names::{NameSource, NoNames};
use crate::panel::{Action, CellRef, Panel, PanelCx, PanelSlot, Shared};
use crate::profile;
use crate::rules::{RuleSource, RulesPanel};
use crate::strings::{StringsPanel, StringsSource};
use crate::timeline::{HostTimeline, TimelineControl, TimelinePanel};
use crate::writes::{WritesPanel, cell_sentence};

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
    /// One raw value per row (`i64` and `Fx` as their two's-complement bits). For a history ring
    /// it is the number of samples the row's ring holds; the samples are in
    /// [`DecodedColumn::series`].
    pub values: Vec<u64>,
    /// One series per row for a history ring column (`Ring`), oldest sample first; empty for every
    /// other column.
    pub series: Vec<Vec<CellValue>>,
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
            series: Vec::new(),
        };
        if meta.ty == "Ring" {
            // A history ring is not one number: reflection reads it as a series.
            for row in 0..column.len() {
                match column.cell_value(row) {
                    Some(CellValue::Series(samples)) => {
                        decoded.values.push(samples.len() as u64);
                        decoded.series.push(samples);
                    }
                    _ => {
                        decoded.ok = false;
                        break;
                    }
                }
            }
            self.columns.push(decoded);
            return;
        }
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

fn format_id(raw: u64) -> String {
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

/// One reflected value as text. A series shows its newest samples and how many it holds.
pub fn format_value(value: &CellValue) -> String {
    match value {
        CellValue::Bool(value) => value.to_string(),
        CellValue::Unsigned(value) => value.to_string(),
        CellValue::Signed(value) => value.to_string(),
        CellValue::Fx(value) => value.to_string(),
        CellValue::Id(raw) => format_id(*raw),
        CellValue::Series(samples) => format_series(samples),
    }
}

/// The samples of a history ring as text: the newest four (with `...` before them when there are
/// more) and the count.
pub fn format_series(samples: &[CellValue]) -> String {
    const SHOWN: usize = 4;
    if samples.is_empty() {
        return "empty".to_owned();
    }
    let start = samples.len().saturating_sub(SHOWN);
    let tail: Vec<String> = samples[start..].iter().map(format_value).collect();
    format!(
        "{}{} ({} samples)",
        if start > 0 { "... " } else { "" },
        tail.join(" "),
        samples.len()
    )
}

/// The samples of a series as numbers to plot: a fixed-point value as itself, an integer or a row
/// slot as that number, a bool as `0` or `1`. A nested series plots nothing.
pub fn series_floats(samples: &[CellValue]) -> Vec<f32> {
    samples
        .iter()
        .filter_map(|sample| match sample {
            CellValue::Bool(value) => Some(f32::from(u8::from(*value))),
            CellValue::Unsigned(value) => Some(*value as f32),
            CellValue::Signed(value) => Some(*value as f32),
            CellValue::Fx(value) => Some(value.raw() as f32 / Fx::ONE.raw() as f32),
            CellValue::Id(raw) => Some((raw & 0xffff_ffff) as f32),
            CellValue::Series(_) => None,
        })
        .collect()
}

/// The text of one cell.
pub fn format_cell(column: &DecodedColumn, row: usize) -> String {
    if column.ty == "Ring" {
        return column
            .series
            .get(row)
            .map(|samples| format_series(samples))
            .unwrap_or_default();
    }
    let Some(&raw) = column.values.get(row) else {
        return String::new();
    };
    match column.ty {
        "bool" => (raw != 0).to_string(),
        "Fx" => Fx::from_raw(raw as i64).to_string(),
        "i32" | "i64" => (raw as i64).to_string(),
        "u8" | "u16" | "u32" | "u64" => raw.to_string(),
        _ => format_id(raw),
    }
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
    /// Panels closed because they panicked.
    pub panels_closed: AtomicUsize,
}

/// The table inspector tab: the tables a [`TableSource`] names, decoded by reflection, with the cell
/// edit bar.
struct TablesPanel {
    source: Box<dyn TableSource>,
    edits: Box<dyn EditHandler>,
    selection: Selection,
    cache: Option<Cache>,
    stats: Arc<InspectorStats>,
}

impl Panel for TablesPanel {
    fn title(&self) -> &str {
        "Tables"
    }

    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        let tables = self.source.tables(&cx.published.snapshot);
        if tables.is_empty() {
            ui.label("The game exposes no tables.");
            return;
        }
        self.selection.table = self.selection.table.min(tables.len() - 1);
        ui.horizontal_wrapped(|ui| {
            for (index, table) in tables.iter().enumerate() {
                let chosen = self.selection.table == index;
                if ui.selectable_label(chosen, table.name()).clicked() && !chosen {
                    self.selection.table = index;
                    self.selection.cell = None;
                    self.selection.edit_text.clear();
                    cx.shared.selected = None;
                }
            }
        });
        ui.separator();

        let key = (cx.generation, cx.published.sequence, self.selection.table);
        let chosen_table = tables[self.selection.table];
        cx.shared.table = Some(chosen_table.name().to_owned());
        if self.cache.as_ref().is_none_or(|cache| cache.key != key) {
            self.cache = Some(Cache {
                key,
                table: decode_table(chosen_table),
            });
        }
        let Some(cache) = self.cache.as_ref() else {
            return;
        };
        let table = &cache.table;
        self.stats.rows_decoded.store(table.rows, Ordering::Relaxed);
        ui.label(format!(
            "{}: {} slots, {} columns",
            table.name,
            table.rows,
            table.columns.len()
        ));

        // The edit bar.
        ui.horizontal_wrapped(|ui| match self.selection.cell {
            Some((row, column)) => {
                let name = table.columns.get(column).map_or("?", |c| c.name);
                ui.label(format!("{}.{name}[{row}]", table.name));
                ui.text_edit_singleline(&mut self.selection.edit_text);
                if ui.button("Apply as command").clicked()
                    && let Ok(row) = u32::try_from(row)
                {
                    let edit = CellEdit {
                        table: table.name,
                        row,
                        column: name,
                        text: &self.selection.edit_text,
                    };
                    self.selection.status = match self.edits.edit(cx.view, cx.published, &edit) {
                        Ok(done) => done,
                        Err(why) => format!("refused: {why}"),
                    };
                }
            }
            None => {
                ui.weak("Click a cell to propose a new value; edits go through the command queue.");
            }
        });
        if let Some((row, column)) = self.selection.cell
            && let Some(decoded) = table.columns.get(column)
        {
            if let Some(samples) = decoded.series.get(row) {
                ui.horizontal(|ui| {
                    ui.label(format_series(samples));
                    sparkline(ui, &series_floats(samples));
                });
            }
            if let (Some(Ok(capture)), Ok(slot)) = (cx.capture, u32::try_from(row)) {
                ui.weak(cell_sentence(
                    capture,
                    cx.names,
                    table.name,
                    slot,
                    decoded.name,
                ));
            }
        }
        if !self.selection.status.is_empty() {
            ui.label(self.selection.status.clone());
        }
        ui.separator();

        if table.columns.is_empty() || table.rows == 0 {
            ui.label("The table has no rows.");
            return;
        }
        let width = ((ui.available_width() - 56.0) / table.columns.len() as f32).clamp(56.0, 160.0);
        let row_height = 22.0;
        egui::ScrollArea::horizontal()
            .id_salt("tables_scroll")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [48.0, row_height],
                        egui::Label::new(egui::RichText::new("slot").strong()),
                    );
                    for column in &table.columns {
                        let title = egui::RichText::new(column.name).strong();
                        let response =
                            ui.add_sized([width, row_height], egui::Label::new(title).truncate());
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
                                    let chosen = self.selection.cell == Some((row, index));
                                    let response = ui.add_sized(
                                        [width, row_height],
                                        egui::Button::selectable(chosen, text.clone()).frame(false),
                                    );
                                    if response.clicked() {
                                        self.selection.cell = Some((row, index));
                                        self.selection.edit_text = text;
                                        cx.shared.selected =
                                            u32::try_from(row).ok().map(|row| CellRef {
                                                table: table.name.to_owned(),
                                                row,
                                                column: column.name.to_owned(),
                                            });
                                    }
                                }
                            });
                        }
                    },
                );
            });
    }
}

/// Draws `values` as a small line plot, scaled to their own range.
fn sparkline(ui: &mut egui::Ui, values: &[f32]) {
    let (rect, response) = ui.allocate_exact_size(vec2(160.0, 24.0), egui::Sense::hover());
    if values.len() < 2 {
        return;
    }
    let (low, high) = values.iter().fold((f32::MAX, f32::MIN), |(low, high), &v| {
        (low.min(v), high.max(v))
    });
    let range = (high - low).max(f32::EPSILON);
    let last = (values.len() - 1) as f32;
    let points: Vec<Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            egui::pos2(
                rect.left() + rect.width() * i as f32 / last,
                rect.bottom() - 2.0 - (rect.height() - 4.0) * (v - low) / range,
            )
        })
        .collect();
    ui.painter().add(egui::Shape::line(
        points,
        egui::Stroke::new(1.5, ui.visuals().text_color()),
    ));
    response.on_hover_text(format!("{low} .. {high}"));
}

/// The system profile tab.
struct ProfilePanel;

impl Panel for ProfilePanel {
    fn title(&self) -> &str {
        "System profile"
    }

    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        profile::show(ui, cx.metrics, cx.profile);
    }
}

/// A capture on its way from the simulation's thread.
struct PendingCapture {
    answer: Receiver<SimCapture>,
    /// The session it was asked of.
    generation: u64,
}

/// Where the kept capture was taken, to tell when it no longer describes the simulation.
#[derive(Clone, Copy)]
struct Taken {
    generation: u64,
    /// A published tick below this means the simulation was put back before the capture.
    tick: u64,
    /// Whether the host was halted then.
    halted: bool,
}

/// The developer tools window: the table inspector, the event, command, write and rule
/// inspectors, the timeline, the console, the localisation report and the system profile.
pub struct Inspector {
    stats: Arc<InspectorStats>,
    ctx: egui::Context,
    winit: Option<egui_winit::State>,
    renderer: Option<EguiRenderer>,
    names: Box<dyn NameSource>,
    panels: Vec<PanelSlot>,
    selected: usize,
    shared: Shared,
    capture: Option<Result<SimCapture, String>>,
    pending_capture: Option<PendingCapture>,
    taken: Option<Taken>,
    last_capture_frame: Option<u64>,
    visible: bool,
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
        let stats = Arc::new(InspectorStats::default());
        let panels = vec![
            PanelSlot::new(Box::new(TablesPanel {
                source,
                edits,
                selection: Selection {
                    table: 0,
                    cell: None,
                    edit_text: String::new(),
                    status: String::new(),
                },
                cache: None,
                stats: Arc::clone(&stats),
            })),
            PanelSlot::new(Box::new(EventsPanel::new())),
            PanelSlot::new(Box::new(CommandsPanel::new())),
            PanelSlot::new(Box::new(WritesPanel::new())),
            PanelSlot::new(Box::new(TimelinePanel::new(Box::new(HostTimeline)))),
            PanelSlot::new(Box::new(ConsolePanel::new(Box::new(NoVerbs)))),
            PanelSlot::new(Box::new(ProfilePanel)),
        ];
        Ok(Inspector {
            stats,
            ctx,
            winit: None,
            renderer: None,
            names: Box::new(NoNames),
            panels,
            selected: 0,
            shared: Shared::default(),
            capture: None,
            pending_capture: None,
            taken: None,
            last_capture_frame: None,
            visible: config.start_visible,
            started: Instant::now(),
        })
    }

    /// Lets the panels call content by the names the game gave it (events, options, issuers).
    #[must_use]
    pub fn with_names(mut self, names: Box<dyn NameSource>) -> Inspector {
        self.names = names;
        self
    }

    /// Gives the console the verbs of the game.
    #[must_use]
    pub fn with_console(self, handler: Box<dyn ConsoleHandler>) -> Inspector {
        self.replace_panel("Console", Box::new(ConsolePanel::new(handler)))
    }

    /// Wires the timeline tab to the host's timeline.
    #[must_use]
    pub fn with_timeline(self, control: Box<dyn TimelineControl>) -> Inspector {
        self.replace_panel("Timeline", Box::new(TimelinePanel::new(control)))
    }

    /// Adds the rule inspector over the game's rules.
    #[must_use]
    pub fn with_rules(self, source: Box<dyn RuleSource>) -> Inspector {
        self.insert_panel("Timeline", Box::new(RulesPanel::new(source)))
    }

    /// Adds the strings tab over the application's localisation.
    #[must_use]
    pub fn with_strings(self, source: Box<dyn StringsSource>) -> Inspector {
        self.insert_panel("System profile", Box::new(StringsPanel::new(source)))
    }

    /// Adds a panel of the game's own (an editor, a view) before the system profile.
    #[must_use]
    pub fn with_panel(self, panel: Box<dyn Panel>) -> Inspector {
        self.insert_panel("System profile", panel)
    }

    fn replace_panel(mut self, title: &str, panel: Box<dyn Panel>) -> Inspector {
        match self.panels.iter().position(|s| s.title() == title) {
            Some(at) => self.panels[at] = PanelSlot::new(panel),
            None => self.panels.push(PanelSlot::new(panel)),
        }
        self
    }

    fn insert_panel(mut self, before: &str, panel: Box<dyn Panel>) -> Inspector {
        let at = self
            .panels
            .iter()
            .position(|s| s.title() == before)
            .unwrap_or(self.panels.len());
        self.panels.insert(at, PanelSlot::new(panel));
        self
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

    /// The titles of the panels, in tab order.
    pub fn panel_titles(&self) -> Vec<String> {
        self.panels
            .iter()
            .map(|slot| slot.title().to_owned())
            .collect()
    }

    /// The panels that panicked and were closed, as `(title, message)`.
    pub fn panel_failures(&self) -> Vec<(String, String)> {
        self.panels
            .iter()
            .filter_map(|slot| {
                slot.failure()
                    .map(|why| (slot.title().to_owned(), why.to_owned()))
            })
            .collect()
    }

    /// Opens the tab called `title`; `false` when there is none.
    pub fn select_panel(&mut self, title: &str) -> bool {
        match self.panels.iter().position(|s| s.title() == title) {
            Some(at) => {
                self.selected = at;
                true
            }
            None => false,
        }
    }

    /// Switches the capture that repeats about once a second on or off (the panels' checkbox does the
    /// same).
    pub fn set_auto_capture(&mut self, on: bool) {
        self.shared.auto_capture = on;
    }

    /// The last capture of the simulation's logs, or why there is none: it failed, or it was
    /// dropped because the simulation was put back before it or the session restarted. A capture
    /// arrives in a frame after the one that asked for it.
    pub fn capture(&self) -> Option<&Result<SimCapture, String>> {
        self.capture.as_ref()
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
        // Also while the window is hidden, so that a rewind is not missed. What is stale goes first,
        // so that a capture that arrives takes nothing over from it; then what arrived is checked.
        self.drop_stale_capture(cx.host);
        self.receive_capture(cx.host);
        self.drop_stale_capture(cx.host);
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
        let host = &*cx.host;
        let profile = cx.profile;
        let panels = &mut self.panels;
        let selected = &mut self.selected;
        let shared = &mut self.shared;
        let names = &*self.names;
        let capture = self.capture.as_ref();
        let full = self.ctx.run_pass(raw, |ctx| {
            egui::Window::new("Developer tools")
                .default_pos([16.0, 220.0])
                .default_size([760.0, 480.0])
                .min_width(480.0)
                .resizable([true, false])
                .show(ctx, |ui| {
                    show_window(
                        ui,
                        panels,
                        selected,
                        &mut PanelCx {
                            published: &published,
                            view: &view,
                            host: &*host,
                            generation,
                            metrics: &metrics,
                            profile,
                            names,
                            capture,
                            shared: &mut *shared,
                        },
                    );
                });
        });
        let closed = self
            .panels
            .iter()
            .filter(|slot| slot.failure().is_some())
            .count();
        self.stats.panels_closed.store(closed, Ordering::Relaxed);

        // What the panels asked for, now that the frame no longer borrows them. The capture can also
        // be asked for on a slow interval (about a second), never on every frame.
        let mut actions = std::mem::take(&mut self.shared.actions);
        if self.shared.auto_capture
            && actions.is_empty()
            && self.pending_capture.is_none()
            && self
                .last_capture_frame
                .is_none_or(|at| cx.frame.saturating_sub(at) >= AUTO_CAPTURE_FRAMES)
        {
            actions.push(Action::Capture(CaptureRequest {
                writers_of: self.shared.table.clone(),
                cell: self.shared.selected.clone(),
                // Not on a timer: verifying hashes the whole world from scratch.
                verify_caches: false,
                ..CaptureRequest::default()
            }));
        }
        for action in actions {
            match action {
                Action::Capture(request) => self.run_capture(cx, &request),
            }
        }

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

impl Inspector {
    /// Asks for a capture with a read-only look at the host, without waiting for it. A later
    /// request replaces one that has not been answered.
    fn run_capture(&mut self, cx: &mut OverlayCx<'_>, request: &CaptureRequest) {
        // A read-only look at the running host: no restart, nothing written.
        let request = request.clone();
        self.last_capture_frame = Some(cx.frame);
        match cx
            .host
            .inspect_later(move |host| capture_sim(host.sim(), &request))
        {
            Ok(answer) => {
                self.pending_capture = Some(PendingCapture {
                    answer,
                    generation: cx.host.generation(),
                });
            }
            Err(error) => self.capture_failed(&error.to_string()),
        }
    }

    /// Takes the capture that was asked for, if it has arrived.
    fn receive_capture(&mut self, host: &HostHandle) {
        let Some(pending) = &self.pending_capture else {
            return;
        };
        let generation = pending.generation;
        let answer = pending.answer.try_recv();
        if matches!(answer, Err(TryRecvError::Empty)) {
            return;
        }
        self.pending_capture = None;
        // What a session that is gone had to say is not about this one.
        if generation != host.generation() {
            return;
        }
        match answer {
            Ok(mut capture) => {
                // A refresh does not verify the caches: what the last verification found stays.
                if capture.cache_check.is_none()
                    && let Some(Ok(previous)) = &self.capture
                {
                    capture.cache_check.clone_from(&previous.cache_check);
                }
                let halted = matches!(host.status(), Status::Halted(_));
                // A halted host publishes nothing more, so its published tick can lag behind the
                // simulation the capture read.
                let tick = if halted {
                    capture.tick.min(host.latest().tick)
                } else {
                    capture.tick
                };
                self.taken = Some(Taken {
                    generation,
                    tick,
                    halted,
                });
                self.capture = Some(Ok(capture));
            }
            Err(_) => self.capture_failed("the host did not answer"),
        }
    }

    fn capture_failed(&mut self, why: &str) {
        tracing::warn!(%why, "capturing the simulation's logs failed");
        self.taken = None;
        self.capture = Some(Err(format!("Capture failed: {why}")));
    }

    /// Drops a capture that describes a simulation that is no longer there: writes and commands it
    /// lists have not happened in the one that is.
    fn drop_stale_capture(&mut self, host: &HostHandle) {
        let (Some(Ok(capture)), Some(taken)) = (&self.capture, self.taken) else {
            return;
        };
        let published = host.latest().tick;
        let why = if host.generation() != taken.generation {
            "the session was restarted (a save or a load)".to_owned()
        } else if published < taken.tick {
            format!("the simulation was put back to tick {published}")
        } else if taken.halted && !matches!(host.status(), Status::Halted(_)) {
            "the simulation recovered from the halt it was taken in".to_owned()
        } else {
            return;
        };
        self.capture = Some(Err(format!(
            "The capture of tick {} was dropped: {why}. Capture again.",
            capture.tick
        )));
        self.taken = None;
    }
}

/// Frames between two automatic captures (about a second at 60 frames a second).
const AUTO_CAPTURE_FRAMES: u64 = 60;

/// The height of a panel's body in the window, below the tab bar.
const BODY_HEIGHT: f32 = 380.0;

fn show_window(
    ui: &mut egui::Ui,
    panels: &mut [PanelSlot],
    selected: &mut usize,
    cx: &mut PanelCx<'_>,
) {
    *selected = (*selected).min(panels.len().saturating_sub(1));
    ui.horizontal_wrapped(|ui| {
        for (index, slot) in panels.iter().enumerate() {
            let mut label = slot.title().to_owned();
            if slot.failure().is_some() {
                label.push_str(" (closed)");
            }
            ui.selectable_value(selected, index, label);
        }
    });
    ui.weak(format!(
        "tick {} | hash {:#018x} | session {}",
        cx.published.tick, cx.published.hash, cx.generation
    ));
    ui.separator();
    if let Some(slot) = panels.get_mut(*selected) {
        // Every panel gets the same body, so the window keeps its size when the tab changes.
        ui.allocate_ui(vec2(ui.available_width(), BODY_HEIGHT), |ui| {
            ui.set_min_size(vec2(ui.available_width(), BODY_HEIGHT));
            slot.show(ui, cx);
        });
    }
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
            series: Vec::new(),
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

    #[test]
    fn a_series_shows_its_newest_samples_and_how_many() {
        let samples: Vec<CellValue> = (1..=6).map(CellValue::Unsigned).collect();
        assert_eq!(format_series(&samples), "... 3 4 5 6 (6 samples)");
        assert_eq!(format_series(&samples[..2]), "1 2 (2 samples)");
        assert_eq!(format_series(&[]), "empty");
        let mut ring = column("Ring", vec![6]);
        ring.series = vec![samples];
        assert_eq!(format_cell(&ring, 0), "... 3 4 5 6 (6 samples)");
        assert_eq!(format_cell(&ring, 1), "");
    }

    #[test]
    fn series_plot_as_numbers() {
        let samples = vec![
            CellValue::Fx(Fx::from_ratio(3, 2)),
            CellValue::Signed(-2),
            CellValue::Bool(true),
            CellValue::Series(Vec::new()),
        ];
        assert_eq!(series_floats(&samples), [1.5, -2.0, 1.0]);
    }
}
