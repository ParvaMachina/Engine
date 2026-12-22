//! Shared fixtures of the UI content tests: a small rule schema, a snapshot over it, a fixed
//! measurer for machines without fonts, scratch directories and a hand-made map and simulation
//! for the offscreen runs.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parva_app::{ColumnMap, UiSnapshot, UiState, WithUi};
use parva_det::Fx;
use parva_map::{
    BakedMap, BorderPolyline, Borders, IdRaster, MapGraph, MapSize, Province, ProvinceId,
    ProvinceKind,
};
use parva_rules::{DataSource, MemorySource as Cells, Schema};
use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, ColumnMeta, Command, CooldownTable, DayCalendar,
    DecodeError, Denial, Issuer, Schedule, Sim, SimBuilder, Snapshot as SimSnapshot, SystemError,
    SystemSpec, TableKind, TableMeta, TableTag, TaggedRow, World as SimWorld, add_framework_tables,
};
use parva_ui::{ColumnKey, ColumnVersion, Snapshot, TextMeasure, TextSpec, Ui};

pub fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

const fn column(
    name: &'static str,
    ty: &'static str,
    relation: Option<&'static str>,
) -> ColumnMeta {
    ColumnMeta {
        name,
        ty,
        relation,
        canonical: true,
        derived: false,
    }
}

pub static COUNTRY: TableMeta = TableMeta {
    name: "country",
    kind: TableKind::Static,
    id_type: "CountryId",
    columns: &[
        column("stability", "Fx", None),
        column("is_player", "bool", None),
    ],
    pair: None,
    histories: &[],
};

pub static PROVINCE: TableMeta = TableMeta {
    name: "province",
    kind: TableKind::Static,
    id_type: "ProvinceId",
    columns: &[
        column("development", "Fx", None),
        column("owner", "CountryId", Some("country")),
    ],
    pair: None,
    histories: &[],
};

pub static UI: TableMeta = TableMeta {
    name: "ui",
    kind: TableKind::Static,
    id_type: "UiId",
    columns: &[
        column("selected_province", "ProvinceId", Some("province")),
        column("paused", "bool", None),
    ],
    pair: None,
    histories: &[],
};

/// The rule schema the UI bindings are checked against: two simulation tables, the client's
/// `ui` table and the scopes `province`, `country` and `ui`.
pub fn rules() -> Schema {
    Schema::new(&[&PROVINCE, &COUNTRY, &UI])
        .and_then(|schema| schema.with_scope("province", "province"))
        .and_then(|schema| schema.with_scope("country", "country"))
        .and_then(|schema| schema.with_scope("ui", "ui"))
        .expect("the test schema")
}

/// A snapshot with column and row versions over rule cells and the client state.
pub struct World {
    cells: Cells,
    map: ColumnMap,
    columns: BTreeMap<u32, u64>,
    rows: BTreeMap<(u32, u32), u64>,
    pub ui: UiState,
}

impl World {
    pub fn new(map: ColumnMap) -> World {
        World {
            cells: Cells::new(),
            map,
            columns: BTreeMap::new(),
            rows: BTreeMap::new(),
            ui: UiState::new(),
        }
    }

    fn bump(&mut self, table: &'static str, column: &'static str, row: u32) {
        let key = self
            .map
            .key(parva_rules::ColumnRef { table, column })
            .expect("a numbered column");
        *self.columns.entry(key.0).or_default() += 1;
        *self.rows.entry((key.0, row)).or_default() += 1;
    }

    pub fn set_number(&mut self, table: &'static str, column: &'static str, row: u32, value: i64) {
        self.cells.set_fx(table, column, row, Fx::from_int(value));
        self.bump(table, column, row);
    }

    pub fn set_owner(&mut self, row: u32, country: u32) {
        self.cells.set_row("province", "owner", row, Some(country));
        self.bump("province", "owner", row);
    }
}

impl Snapshot for World {
    fn column_version(&self, column: ColumnKey) -> ColumnVersion {
        if self.map.ui_columns().contains(&column) {
            return self.ui.version();
        }
        self.columns.get(&column.0).copied().unwrap_or(0)
    }

    fn row_version(&self, column: ColumnKey, row: u32) -> ColumnVersion {
        if self.map.ui_columns().contains(&column) {
            return self.ui.version();
        }
        self.rows.get(&(column.0, row)).copied().unwrap_or(0)
    }
}

impl DataSource for World {
    fn read(&self, column: parva_rules::ColumnRef, row: u32) -> Option<parva_rules::Value> {
        WithUi {
            base: &self.cells,
            state: &self.ui,
        }
        .read(column, row)
    }
}

impl UiSnapshot for World {
    fn data(&self) -> &dyn DataSource {
        self
    }
}

/// 8 px per character, 16 px per line.
pub struct Fixed;

impl TextMeasure for Fixed {
    fn measure_text(&mut self, spec: &TextSpec) -> (f32, f32) {
        (spec.text.chars().count() as f32 * 8.0, 16.0)
    }
}

/// Every text of the tree, depth first.
pub fn texts(ui: &Ui) -> Vec<String> {
    fn walk(ui: &Ui, node: parva_ui::taffy::NodeId, out: &mut Vec<String>) {
        if let Some(text) = ui.tree().text(node) {
            out.push(text.to_owned());
        }
        for index in 0..ui.tree().child_count(node) {
            if let Some(child) = ui.tree().child_at(node, index) {
                walk(ui, child, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(ui, ui.root(), &mut out);
    out
}

/// The absolute rectangle of every node, depth first.
pub fn all_rects(ui: &Ui) -> Vec<parva_gfx::Rect> {
    fn walk(ui: &Ui, node: parva_ui::taffy::NodeId, out: &mut Vec<parva_gfx::Rect>) {
        out.push(ui.rect(node));
        for index in 0..ui.tree().child_count(node) {
            if let Some(child) = ui.tree().child_at(node, index) {
                walk(ui, child, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(ui, ui.root(), &mut out);
    out
}

/// A scratch directory below the system's temporary directory, removed on drop.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("parva_app_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        Scratch(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn write(&self, relative: &str, text: &str) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("directories");
        std::fs::write(path, text).expect("a file");
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A 12 x 6 map of two land provinces and a sea, built by hand.
pub fn tiny_map() -> Arc<BakedMap> {
    let size = MapSize::new(12, 6).expect("size");
    let mut ids = vec![3u16; 12];
    for _ in 1..5 {
        let mut row = vec![1u16; 6];
        row.extend(vec![2u16; 6]);
        ids.extend(row);
    }
    ids.extend(vec![3u16; 12]);
    let provinces = [
        (1u16, "alpha", ProvinceKind::Land),
        (2, "beta", ProvinceKind::Land),
        (3, "sea", ProvinceKind::Water),
    ]
    .iter()
    .map(|&(id, key, kind)| {
        let mut aabb = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
        let mut count = 0;
        for (i, &value) in ids.iter().enumerate() {
            if value == id {
                let (x, y) = ((i % 12) as i32, (i / 12) as i32);
                aabb = [
                    aabb[0].min(x),
                    aabb[1].min(y),
                    aabb[2].max(x),
                    aabb[3].max(y),
                ];
                count += 1;
            }
        }
        Province {
            id: ProvinceId(id),
            key: key.to_owned(),
            kind,
            center: [(aabb[0] + aabb[2]) / 2, (aabb[1] + aabb[3]) / 2],
            aabb,
            pixel_count: count,
        }
    })
    .collect();
    let graph = MapGraph::from_links(provinces, &[]).expect("graph");
    let at = |x: usize, y: usize| ids[y * 12 + x % 12];
    let mut edges: BTreeMap<(u16, u16), Vec<[[i32; 2]; 2]>> = BTreeMap::new();
    for y in 0..6usize {
        for x in 0..12usize {
            let (id, right) = (at(x, y), at(x + 1, y));
            if id != right {
                edges
                    .entry((id.min(right), id.max(right)))
                    .or_default()
                    .push([[x as i32 + 1, y as i32], [x as i32 + 1, y as i32 + 1]]);
            }
            if y + 1 < 6 {
                let below = at(x, y + 1);
                if id != below {
                    edges
                        .entry((id.min(below), id.max(below)))
                        .or_default()
                        .push([[x as i32, y as i32 + 1], [x as i32 + 1, y as i32 + 1]]);
                }
            }
        }
    }
    let (mut polylines, mut points) = (Vec::new(), Vec::new());
    for ((a, b), list) in edges {
        for edge in list {
            polylines.push(BorderPolyline {
                a: ProvinceId(a),
                b: ProvinceId(b),
                start: points.len() as u32,
                len: 2,
            });
            points.extend(edge);
        }
    }
    let borders = Borders::new(polylines, points).expect("borders");
    let raster = IdRaster::new(size, ids).expect("raster");
    Arc::new(BakedMap::new(1, graph, borders, raster).expect("map"))
}

/// A row that exists only as the owner of a cooldown.
fn owner(raw: u64) -> TaggedRow {
    TaggedRow::new(TableTag::of("test_owner"), raw)
}

/// A command that changes the world. The simulation accepts it, so a reload that reached the
/// simulation could be seen in the command log and the world hash.
#[derive(Clone, Copy, Debug)]
pub struct Mark;

impl Command for Mark {
    const KIND: &'static str = "test.mark";

    fn encode(&self, _out: &mut CanonWriter<Vec<u8>>) {}

    fn decode(_input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Mark)
    }

    fn validate(&self, _view: &SimSnapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        ctx.start_cooldown(owner(0), 2, 1000)
            .map_err(|error| Denial::new(error.to_string()))
    }
}

/// One new cooldown row every tick, so every tick leaves its trace in the state.
fn churn(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    ctx.start_cooldown(owner(ctx.tick()), 1, 1000)
}

/// A simulation whose world grows every day and that takes [`Mark`].
pub fn busy_sim() -> Sim {
    let mut world = SimWorld::new();
    add_framework_tables(&mut world).expect("the framework tables");
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::exclusive(
            "test.churn",
            Schedule::daily(),
            Access::new().write::<CooldownTable>(),
            churn,
        ))
        .expect("a system")
        .register_command::<Mark>()
        .expect("a command");
    builder.build(world).expect("a simulation")
}
