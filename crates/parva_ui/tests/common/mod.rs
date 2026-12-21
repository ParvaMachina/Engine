//! Shared helpers for the UI tests: a fixed-advance text measurer (so no test needs fonts), a
//! generated row source and pointer helpers.
#![allow(dead_code)]

use parva_gfx::Rect;
use parva_platform::{InputEvent, Modifiers, PointerButton};
use parva_text::LinkRect;
use parva_ui::{RichSpec, RowSource, SortKey, TextMeasure, TextSpec, Ui};

pub mod world;

/// 8 px per character, 16 px per line; wrapping breaks at `wrap` pixels.
pub struct Fake;

impl TextMeasure for Fake {
    fn rich_links(&mut self, spec: &RichSpec) -> Vec<LinkRect> {
        Fake::links(spec)
    }

    fn measure_text(&mut self, spec: &TextSpec) -> (f32, f32) {
        let chars = spec.text.chars().count() as f32;
        let full = chars * 8.0;
        match spec.wrap {
            Some(wrap) if full > wrap && wrap >= 8.0 => {
                let per_line = (wrap / 8.0).floor();
                let lines = (chars / per_line).ceil();
                (per_line * 8.0, lines * 16.0)
            }
            _ => (full, 16.0),
        }
    }
}

impl Fake {
    /// The fixed-advance links of a rich text: each linked span is a rectangle of its characters
    /// on one line.
    fn links(spec: &RichSpec) -> Vec<LinkRect> {
        spec.rich
            .spans
            .iter()
            .filter_map(|(range, style)| {
                let link = style.link?;
                let before = spec.rich.text[..range.start as usize].chars().count() as f32;
                let inside = spec.rich.text[range.start as usize..range.end as usize]
                    .chars()
                    .count() as f32;
                Some(LinkRect {
                    link,
                    x: before * 8.0,
                    y: 0.0,
                    width: inside * 8.0,
                    height: 16.0,
                })
            })
            .collect()
    }
}

/// Runs update and layout rounds so pool sizing and tooltip placement settle.
pub fn settle(ui: &mut Ui, mut update: impl FnMut(&mut Ui)) {
    for _ in 0..4 {
        update(ui);
        ui.layout(&mut Fake);
    }
}

pub fn center(r: Rect) -> (f32, f32) {
    (r.x + r.w * 0.5, r.y + r.h * 0.5)
}

pub fn move_to(ui: &mut Ui, p: (f32, f32)) -> bool {
    ui.handle(&InputEvent::PointerMoved { x: p.0, y: p.1 })
        .consumed
}

pub fn button(ui: &mut Ui, p: (f32, f32), pressed: bool) -> bool {
    ui.handle(&InputEvent::PointerButton {
        button: PointerButton::Left,
        pressed,
        x: p.0,
        y: p.1,
        modifiers: Modifiers::default(),
    })
    .consumed
}

pub fn click(ui: &mut Ui, p: (f32, f32)) {
    move_to(ui, p);
    button(ui, p, true);
    button(ui, p, false);
}

/// A deterministic table: id, name, group (few distinct values, so many ties), score.
pub struct People {
    pub rows: Vec<[String; 4]>,
    pub version: u64,
}

const NAMES: [&str; 12] = [
    "Cem", "Çağlar", "Gül", "Işık", "İpek", "Oya", "Ömer", "Sema", "Şule", "Ufuk", "Ümit", "Zeynep",
];
const GROUPS: [&str; 4] = ["Çarşı", "Cadde", "Şehir", "Sahil"];

impl People {
    pub fn new(count: usize) -> Self {
        let mut state = 7_u64;
        let mut next = move |modulo: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) as usize) % modulo
        };
        let rows = (0..count)
            .map(|i| {
                [
                    format!("{}", 10_000 + i),
                    format!("{} {}", NAMES[next(NAMES.len())], i),
                    GROUPS[next(GROUPS.len())].to_owned(),
                    format!("{}", next(1000)),
                ]
            })
            .collect();
        Self { rows, version: 1 }
    }
}

impl RowSource for People {
    fn version(&self) -> u64 {
        self.version
    }
    fn len(&self) -> usize {
        self.rows.len()
    }
    fn cell(&self, row: usize, column: usize, out: &mut String) {
        out.push_str(&self.rows[row][column]);
    }
    fn sort_key(&self, row: usize, column: usize) -> SortKey {
        let text = &self.rows[row][column];
        match column {
            0 | 3 => SortKey::Number(text.parse().unwrap_or(0)),
            // Name column: sort by the name without the trailing number.
            1 => SortKey::text(text.split(' ').next().unwrap_or("")),
            _ => SortKey::text(text),
        }
    }
}

pub fn move_to_node(ui: &mut Ui, node: parva_ui::taffy::NodeId) -> bool {
    let p = center(ui.rect(node));
    move_to(ui, p)
}

pub fn click_node(ui: &mut Ui, node: parva_ui::taffy::NodeId) {
    let p = center(ui.rect(node));
    click(ui, p);
}
