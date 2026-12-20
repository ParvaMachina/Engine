//! The prototype screen: panel, virtual sortable table, nested lockable
//! tooltips and an IME-capable text input, all built on the retained tree.
//!
//! Everything here is GPU-free so the logic can be tested in the container.
//! Sizes are in physical pixels: `scale` multiplies every design constant.

use taffy::geometry::Rect as TRect;
use taffy::style_helpers::{auto, length};
use taffy::{
    AlignItems, Dimension, Display, FlexDirection, JustifyContent, LengthPercentage,
    LengthPercentageAuto, NodeId, Position, Size, Style,
};

use crate::layout;
use crate::text::{TextField, TextSystem, tr_key, tr_lower};
use crate::tree::{Color, Content, NodeData, Rect, TextSpec, Tree, Visual};

/// Fixed palette (the prototype has no theme system, by scope).
pub mod pal {
    use crate::tree::Color;
    pub const BG: Color = Color::rgb(22, 24, 30);
    pub const PANEL: Color = Color::rgb(32, 35, 43);
    pub const ROW_ALT: Color = Color::rgb(37, 40, 49);
    pub const HEADER: Color = Color::rgb(44, 48, 59);
    pub const BORDER: Color = Color::rgb(66, 72, 88);
    pub const TEXT: Color = Color::rgb(230, 233, 240);
    pub const MUTED: Color = Color::rgb(160, 167, 182);
    pub const ACCENT: Color = Color::rgb(110, 168, 255);
    pub const HOVER: Color = Color::rgb(58, 65, 84);
    pub const TIP_BG: Color = Color::rgb(46, 51, 64);
    pub const SELECTION: Color = Color::rgba(110, 168, 255, 110);
    pub const THUMB: Color = Color::rgba(160, 167, 182, 150);
}

/// Table column: header label and design width.
const COLUMNS: [(&str, f32); 6] = [
    ("Kimlik", 90.0),
    ("Ad", 210.0),
    ("Şehir", 170.0),
    ("Birim", 190.0),
    ("Skor", 90.0),
    ("Durum", 120.0),
];
const ROW_COUNT: usize = 2000;
const ROW_H: f32 = 28.0;
const HEADER_H: f32 = 36.0;
const TEXT_SIZE: f32 = 14.0;
const TIP_W: f32 = 290.0;
/// Pixels two neighbouring tooltips overlap so the pointer never crosses a gap.
const TIP_OVERLAP: f32 = 2.0;
/// Deepest tooltip nesting level.
pub const MAX_TIP_DEPTH: usize = 3;

// ---------------------------------------------------------------- data ----

struct Row {
    cells: [String; 6],
    /// Per text column (name, city, unit, status): Turkish collation key.
    keys: [Vec<u32>; 4],
    score: u32,
    search: String,
}

fn generate_rows(count: usize) -> Vec<Row> {
    const FIRST: [&str; 20] = [
        "Ayşe", "Mehmet", "Fatma", "Mustafa", "Emine", "Ahmet", "Hatice", "Ali", "Zeynep",
        "Hüseyin", "Elif", "İbrahim", "Merve", "Işık", "Özlem", "Ömer", "Şule", "Çağlar", "Gül",
        "Ğ. Efe",
    ];
    const LAST: [&str; 16] = [
        "Yılmaz",
        "Kaya",
        "Demir",
        "Şahin",
        "Çelik",
        "Yıldız",
        "Yıldırım",
        "Öztürk",
        "Aydın",
        "Özdemir",
        "Arslan",
        "Doğan",
        "Kılıç",
        "Çetin",
        "Koç",
        "Şimşek",
    ];
    const CITY: [&str; 16] = [
        "İstanbul",
        "Ankara",
        "İzmir",
        "Bursa",
        "Şanlıurfa",
        "Çanakkale",
        "Diyarbakır",
        "Eskişehir",
        "Gaziantep",
        "Kahramanmaraş",
        "Muğla",
        "Ağrı",
        "Iğdır",
        "Ordu",
        "Zonguldak",
        "Trabzon",
    ];
    const UNIT: [&str; 8] = [
        "Mühendislik",
        "Satış",
        "İnsan Kaynakları",
        "Hukuk",
        "Üretim",
        "Ar-Ge",
        "Müşteri Hizmetleri",
        "Finans",
    ];
    const STATUS: [&str; 3] = ["Aktif", "İzinde", "Pasif"];

    // Fixed LCG: the table content is the same on every run.
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = move |modulo: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((state >> 33) as usize) % modulo
    };
    (0..count)
        .map(|i| {
            let name = format!("{} {}", FIRST[next(FIRST.len())], LAST[next(LAST.len())]);
            let city = CITY[next(CITY.len())];
            let unit = UNIT[next(UNIT.len())];
            let status = STATUS[next(STATUS.len())];
            let score = next(1000) as u32;
            let search = tr_lower(&format!("{name} {city} {unit}"));
            Row {
                keys: [tr_key(&name), tr_key(city), tr_key(unit), tr_key(status)],
                cells: [
                    format!("{}", 10_000 + i),
                    name,
                    city.to_string(),
                    unit.to_string(),
                    format!("{score}"),
                    status.to_string(),
                ],
                score,
                search,
            }
        })
        .collect()
}

/// Formats a count with `.` as thousands separator (Turkish).
pub fn fmt_count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    out
}

// --------------------------------------------------------------- style ----

fn lp(v: f32) -> LengthPercentage {
    length(v)
}
fn lpa(v: f32) -> LengthPercentageAuto {
    length(v)
}
fn dim(v: f32) -> Dimension {
    length(v)
}

fn pad(l: f32, t: f32, r: f32, b: f32) -> TRect<LengthPercentage> {
    TRect {
        left: lp(l),
        right: lp(r),
        top: lp(t),
        bottom: lp(b),
    }
}

/// Flex container. `Relative` makes it the containing block of absolutely
/// positioned children (taffy follows CSS: the default `Static` does not).
fn flex(dir: FlexDirection) -> Style {
    Style {
        display: Display::Flex,
        position: Position::Relative,
        flex_direction: dir,
        ..Style::default()
    }
}

fn text_spec(text: &str, size: f32, color: Color) -> TextSpec {
    TextSpec {
        text: text.to_string(),
        size,
        color,
        bold: false,
        wrap: None,
        inset_x: 0.0,
    }
}

fn visual_bg(bg: Color) -> Visual {
    Visual {
        bg: Some(bg),
        ..Visual::default()
    }
}

// -------------------------------------------------------------- tooltips ----

/// What a tooltip level is attached to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// Table header cell of the given column.
    Header(usize),
    /// The "more" row inside the tooltip at the given depth (1-based).
    More(usize),
}

struct TipLevel {
    anchor: Anchor,
    node: NodeId,
    more_row: Option<NodeId>,
    lock_tag: NodeId,
}

struct TipDef {
    title: String,
    body: &'static str,
    more: Option<&'static str>,
    items: &'static [&'static str],
}

fn tip_def(col: usize, depth: usize) -> TipDef {
    const COLUMN_BODY: [&str; 6] = [
        "Kayıt numarası. Sayısal sıralanır; 10.000'den başlar.",
        "Çalışanın adı ve soyadı. Türkçe alfabe sırasıyla dizilir (ç, ğ, ı, ö, ş, ü).",
        "Çalışanın görev yaptığı şehir; İstanbul, Şanlıurfa ve Iğdır gibi büyük İ ve I içerir.",
        "Bağlı olduğu birim. Uzun adlar hücre sınırında kırpılır.",
        "0 ile 999 arasında performans puanı. Sayısal sıralanır.",
        "Aktif, İzinde ya da Pasif durumu.",
    ];
    match depth {
        1 => TipDef {
            title: format!("Sütun: {}", COLUMNS[col].0),
            body: COLUMN_BODY[col],
            more: Some("Sıralama kuralı ›"),
            items: &[],
        },
        2 => TipDef {
            title: "Sıralama ve karşılaştırma".to_string(),
            body: "Metin sütunları Türkçe alfabeye göre dizilir: c, ç, d … g, ğ, h, ı, i … o, ö, p … s, ş, t, u, ü. Büyük I ile İ ayrı harflerdir.",
            more: Some("Örnekleri göster ›"),
            items: &[],
        },
        _ => TipDef {
            title: "Örnek sıralama".to_string(),
            body: "Bu kutuya tıklayınca kilitlenir; kilitliyken imleci kutunun içinde gezdirebilirsin.",
            more: None,
            items: &[
                "Cem  <  Çağlar",
                "Gül  <  Işık  <  İpek",
                "Oya  <  Ömer",
                "Sema  <  Şule",
                "Ufuk  <  Ümit",
            ],
        },
    }
}

// ----------------------------------------------------------------- table ----

struct PoolRow {
    node: NodeId,
    cells: Vec<NodeId>,
}

struct Table {
    rows: Vec<Row>,
    /// Row indices after filter and sort (what the table shows).
    view: Vec<u32>,
    sort: Option<(usize, bool)>,
    filter: String,
    scroll: f32,
    first: usize,
    rebind: bool,
    row_h: f32,
    viewport_h: f32,
    viewport: NodeId,
    list: NodeId,
    thumb: NodeId,
    header_cells: Vec<NodeId>,
    header_texts: Vec<NodeId>,
    pool: Vec<PoolRow>,
    col_w: Vec<f32>,
}

/// Keys the app maps from the window system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Escape,
    SelectAll,
}

/// Statistics shown in the status bar and printed by the benchmark.
#[derive(Clone, Copy, Debug, Default)]
pub struct UiStats {
    pub nodes: usize,
    pub pool_rows: usize,
    pub visible_rows: usize,
    pub total_rows: usize,
    pub tip_levels: usize,
}

/// The whole prototype screen.
pub struct Ui {
    pub tree: Tree,
    pub text: TextSystem,
    pub scale: f32,
    pub size: (f32, f32),
    pub hovered: Option<NodeId>,
    pub field: TextField,
    pub field_box: NodeId,
    pub field_placeholder: NodeId,
    pub focused: bool,
    pub time_ms: f64,
    pub dirty: bool,
    table: Table,
    tips: Vec<TipLevel>,
    locked: usize,
    pointer: (f32, f32),
    status: NodeId,
    last_filter_gen: Option<parley::Generation>,
}

impl Ui {
    /// Builds the screen for a window of `width` x `height` physical pixels.
    pub fn new(width: f32, height: f32, scale: f32) -> Self {
        let s = scale;
        let mut tree = Tree::new(
            Style {
                size: Size {
                    width: dim(width),
                    height: dim(height),
                },
                ..flex(FlexDirection::Column)
            },
            visual_bg(pal::BG),
        );
        let root = tree.root();

        // Title bar.
        let title_bar = tree.add_box(
            root,
            Style {
                align_items: AlignItems::CENTER,
                size: Size {
                    width: auto(),
                    height: dim(46.0 * s),
                },
                padding: pad(16.0 * s, 0.0, 16.0 * s, 0.0),
                gap: Size {
                    width: lp(14.0 * s),
                    height: lp(0.0),
                },
                flex_shrink: 0.0,
                ..flex(FlexDirection::Row)
            },
            Visual::default(),
        );
        let mut title = text_spec("ParvaMachina · Retained UI prototipi", 18.0 * s, pal::TEXT);
        title.bold = true;
        tree.add_text(title_bar, Style::default(), Visual::default(), title);
        tree.add_text(
            title_bar,
            Style::default(),
            Visual::default(),
            text_spec(
                "ç ğ ı İ ö ş ü — taffy + parley + wgpu",
                13.0 * s,
                pal::MUTED,
            ),
        );

        // Toolbar with the text input.
        let toolbar = tree.add_box(
            root,
            Style {
                align_items: AlignItems::CENTER,
                padding: pad(16.0 * s, 4.0 * s, 16.0 * s, 10.0 * s),
                gap: Size {
                    width: lp(10.0 * s),
                    height: lp(0.0),
                },
                flex_shrink: 0.0,
                ..flex(FlexDirection::Row)
            },
            Visual::default(),
        );
        tree.add_text(
            toolbar,
            Style::default(),
            Visual::default(),
            text_spec("Süz:", TEXT_SIZE * s, pal::MUTED),
        );
        let field_box = tree.add_box(
            toolbar,
            Style {
                size: Size {
                    width: dim(340.0 * s),
                    height: dim(32.0 * s),
                },
                align_items: AlignItems::CENTER,
                padding: pad(10.0 * s, 0.0, 10.0 * s, 0.0),
                ..flex(FlexDirection::Row)
            },
            Visual {
                bg: Some(pal::PANEL),
                border: Some((pal::BORDER, 1.0 * s.max(1.0))),
                radius: 6.0 * s,
                clip: true,
                ..Visual::default()
            },
        );
        let field_placeholder = tree.add_text(
            field_box,
            Style::default(),
            Visual::default(),
            text_spec("Ad, şehir ya da birim ara…", TEXT_SIZE * s, pal::MUTED),
        );

        // Table card.
        let card = tree.add_box(
            root,
            Style {
                flex_grow: 1.0,
                min_size: Size {
                    width: lpa(0.0),
                    height: lpa(0.0),
                },
                margin: TRect {
                    left: lpa(16.0 * s),
                    right: lpa(16.0 * s),
                    top: lpa(0.0),
                    bottom: lpa(0.0),
                },
                // Children sit inside the painted border, not over it.
                border: pad(s.max(1.0), s.max(1.0), s.max(1.0), s.max(1.0)),
                ..flex(FlexDirection::Column)
            },
            Visual {
                bg: Some(pal::PANEL),
                border: Some((pal::BORDER, 1.0 * s.max(1.0))),
                radius: 8.0 * s,
                clip: true,
                ..Visual::default()
            },
        );
        let header = tree.add_box(
            card,
            Style {
                size: Size {
                    width: auto(),
                    height: dim(HEADER_H * s),
                },
                flex_shrink: 0.0,
                ..flex(FlexDirection::Row)
            },
            visual_bg(pal::HEADER),
        );
        let mut header_cells = Vec::new();
        let mut header_texts = Vec::new();
        for (label, w) in COLUMNS {
            let cell = tree.add_box(
                header,
                Style {
                    size: Size {
                        width: dim(w * s),
                        height: dim(HEADER_H * s),
                    },
                    flex_shrink: 0.0,
                    align_items: AlignItems::CENTER,
                    padding: pad(12.0 * s, 0.0, 6.0 * s, 0.0),
                    ..flex(FlexDirection::Row)
                },
                Visual {
                    hover_bg: Some(pal::HOVER),
                    clip: true,
                    ..Visual::default()
                },
            );
            let mut spec = text_spec(label, 13.0 * s, pal::TEXT);
            spec.bold = true;
            let t = tree.add_text(cell, Style::default(), Visual::default(), spec);
            header_cells.push(cell);
            header_texts.push(t);
        }
        let viewport = tree.add_box(
            card,
            Style {
                flex_grow: 1.0,
                min_size: Size {
                    width: lpa(0.0),
                    height: lpa(0.0),
                },
                ..flex(FlexDirection::Column)
            },
            Visual {
                clip: true,
                ..Visual::default()
            },
        );
        let total_w: f32 = COLUMNS.iter().map(|c| c.1 * s).sum();
        let list = tree.add_box(
            viewport,
            Style {
                position: Position::Absolute,
                inset: TRect {
                    left: lpa(0.0),
                    right: auto(),
                    top: lpa(0.0),
                    bottom: auto(),
                },
                size: Size {
                    width: dim(total_w),
                    height: auto(),
                },
                ..flex(FlexDirection::Column)
            },
            Visual::default(),
        );
        let thumb = tree.add_box(
            viewport,
            Style {
                position: Position::Absolute,
                inset: TRect {
                    left: auto(),
                    right: lpa(3.0 * s),
                    top: lpa(0.0),
                    bottom: auto(),
                },
                size: Size {
                    width: dim(6.0 * s),
                    height: dim(30.0 * s),
                },
                ..Style::default()
            },
            Visual {
                bg: Some(pal::THUMB),
                radius: 3.0 * s,
                ..Visual::default()
            },
        );

        // Status bar.
        let mut status_spec = text_spec("", 12.0 * s, pal::MUTED);
        status_spec.inset_x = 18.0 * s;
        let status = tree.add_text(
            root,
            Style {
                padding: pad(0.0, 8.0 * s, 0.0, 8.0 * s),
                flex_shrink: 0.0,
                ..Style::default()
            },
            Visual::default(),
            status_spec,
        );

        let rows = generate_rows(ROW_COUNT);
        let view: Vec<u32> = (0..rows.len() as u32).collect();
        let table = Table {
            rows,
            view,
            sort: None,
            filter: String::new(),
            scroll: 0.0,
            first: 0,
            rebind: true,
            row_h: ROW_H * s,
            viewport_h: 0.0,
            viewport,
            list,
            thumb,
            header_cells,
            header_texts,
            pool: Vec::new(),
            col_w: COLUMNS.iter().map(|c| c.1 * s).collect(),
        };

        Self {
            tree,
            text: TextSystem::new(),
            scale,
            size: (width, height),
            hovered: None,
            field: TextField::new(TEXT_SIZE * s),
            field_box,
            field_placeholder,
            focused: false,
            time_ms: 0.0,
            dirty: true,
            table,
            tips: Vec::new(),
            locked: 0,
            pointer: (-1.0, -1.0),
            status,
            last_filter_gen: None,
        }
    }

    // ----------------------------------------------------------- frame ----

    /// Resizes the root to the new window size in physical pixels.
    pub fn resize(&mut self, width: f32, height: f32) {
        if (width, height) == self.size {
            return;
        }
        self.size = (width, height);
        let root = self.tree.root();
        let mut style = self.tree.style(root).clone();
        style.size = Size {
            width: dim(width),
            height: dim(height),
        };
        self.tree.set_style(root, style);
        self.dirty = true;
    }

    /// Per-frame state sync: table rows, scroll, tooltip placement, status.
    pub fn update(&mut self, time_ms: f64) {
        self.time_ms = time_ms;
        self.text.begin_frame();
        self.sync_table();
        self.place_tips();
        self.sync_input_chrome();
        self.update_status();
    }

    /// Runs layout (twice at most: the row pool depends on the viewport size).
    pub fn layout(&mut self) {
        for _ in 0..2 {
            layout::compute(&mut self.tree, self.size.0, self.size.1, &mut self.text);
            let h = self.tree.local_rect(self.table.viewport).h;
            if (h - self.table.viewport_h).abs() < 0.5 {
                break;
            }
            self.table.viewport_h = h;
            self.sync_table();
        }
    }

    pub fn stats(&self) -> UiStats {
        let t = &self.table;
        UiStats {
            nodes: self.tree.node_count(),
            pool_rows: t.pool.len(),
            visible_rows: t.pool.len().min(t.view.len().saturating_sub(t.first)),
            total_rows: t.rows.len(),
            tip_levels: self.tips.len(),
        }
    }

    /// Is the caret currently in the visible half of its blink cycle?
    pub fn caret_on(&self) -> bool {
        self.focused && ((self.time_ms / 530.0) as u64).is_multiple_of(2)
    }

    fn update_status(&mut self) {
        let st = self.stats();
        let sort = match self.table.sort {
            Some((c, true)) => format!("{} ↑", COLUMNS[c].0),
            Some((c, false)) => format!("{} ↓", COLUMNS[c].0),
            None => "yok".to_string(),
        };
        let line = format!(
            "{} / {} satır · {} satır düğümü · toplam {} düğüm · sıralama: {sort}",
            fmt_count(self.table.view.len()),
            fmt_count(st.total_rows),
            st.pool_rows,
            st.nodes,
        );
        self.tree.set_text(self.status, &line);
    }

    // ----------------------------------------------------------- table ----

    fn ensure_pool(&mut self, want: usize) {
        let s = self.scale;
        while self.table.pool.len() < want {
            let list = self.table.list;
            let total_w: f32 = self.table.col_w.iter().sum();
            let row = self.tree.add_box(
                list,
                Style {
                    size: Size {
                        width: dim(total_w),
                        height: dim(self.table.row_h),
                    },
                    flex_shrink: 0.0,
                    ..flex(FlexDirection::Row)
                },
                Visual {
                    hover_bg: Some(pal::HOVER),
                    ..Visual::default()
                },
            );
            let mut cells = Vec::new();
            for w in self.table.col_w.clone() {
                let mut spec = text_spec("", TEXT_SIZE * s, pal::TEXT);
                spec.inset_x = 12.0 * s;
                let cell = self.tree.add_text(
                    row,
                    Style {
                        size: Size {
                            width: dim(w),
                            height: dim(self.table.row_h),
                        },
                        flex_shrink: 0.0,
                        ..Style::default()
                    },
                    Visual::default(),
                    spec,
                );
                cells.push(cell);
            }
            self.table.pool.push(PoolRow { node: row, cells });
            self.table.rebind = true;
        }
        while self.table.pool.len() > want {
            if let Some(row) = self.table.pool.pop() {
                self.tree.remove(row.node);
            }
        }
    }

    fn sync_table(&mut self) {
        let row_h = self.table.row_h;
        let want = if self.table.viewport_h > 0.0 {
            (self.table.viewport_h / row_h).ceil() as usize + 2
        } else {
            2
        };
        self.ensure_pool(want);

        let content_h = self.table.view.len() as f32 * row_h;
        let max_scroll = (content_h - self.table.viewport_h).max(0.0);
        self.table.scroll = self.table.scroll.clamp(0.0, max_scroll);
        let first = (self.table.scroll / row_h).floor() as usize;
        let offset = self.table.scroll - first as f32 * row_h;
        if first != self.table.first || self.table.rebind {
            self.table.first = first;
            self.table.rebind = false;
            self.rebind_rows();
        }

        let list = self.table.list;
        let mut style = self.tree.style(list).clone();
        style.inset.top = lpa(-offset);
        self.tree.set_style(list, style);

        // Scroll thumb.
        let vh = self.table.viewport_h;
        let thumb = self.table.thumb;
        let show = content_h > vh && vh > 0.0;
        let mut ts = self.tree.style(thumb).clone();
        if show {
            let th = (vh * vh / content_h).max(28.0 * self.scale);
            let top = if max_scroll > 0.0 {
                self.table.scroll / max_scroll * (vh - th)
            } else {
                0.0
            };
            ts.display = Display::Flex;
            ts.size.height = dim(th);
            ts.inset.top = lpa(top);
        } else {
            ts.display = Display::None;
        }
        self.tree.set_style(thumb, ts);
    }

    /// Writes the visible slice of the view into the pooled row nodes.
    fn rebind_rows(&mut self) {
        for (i, pool_row) in self.table.pool.iter().enumerate() {
            let vi = self.table.first + i;
            match self.table.view.get(vi) {
                Some(&ri) => {
                    self.tree.set_visible(pool_row.node, true);
                    let row = &self.table.rows[ri as usize];
                    for (cell, text) in pool_row.cells.iter().zip(row.cells.iter()) {
                        self.tree.set_text(*cell, text);
                    }
                    let bg = (vi % 2 == 1).then_some(pal::ROW_ALT);
                    self.tree.set_bg(pool_row.node, bg);
                }
                None => {
                    self.tree.set_visible(pool_row.node, false);
                }
            }
        }
    }

    /// Scrolls the table by `dy` pixels (positive moves down).
    pub fn scroll_by(&mut self, dy: f32) {
        self.table.scroll += dy;
        self.dirty = true;
    }

    /// Current scroll offset in pixels.
    pub fn scroll_y(&self) -> f32 {
        self.table.scroll
    }

    /// Scrollbar thumb and viewport rectangles in root coordinates (tests).
    pub fn thumb_and_viewport(&self) -> (Rect, Rect) {
        (
            self.tree.abs_rect(self.table.thumb),
            self.tree.abs_rect(self.table.viewport),
        )
    }

    /// Number of rows after filtering.
    pub fn view_len(&self) -> usize {
        self.table.view.len()
    }

    /// Text of one visible table cell, for tests: `(view_index, column)`.
    pub fn cell_text(&self, view_index: usize, col: usize) -> Option<String> {
        let ri = *self.table.view.get(view_index)? as usize;
        Some(self.table.rows[ri].cells[col].clone())
    }

    /// Sorts by `col`; calling again on the same column flips direction.
    pub fn toggle_sort(&mut self, col: usize) {
        self.table.sort = match self.table.sort {
            Some((c, true)) if c == col => Some((col, false)),
            _ => Some((col, true)),
        };
        for (i, node) in self.table.header_texts.clone().into_iter().enumerate() {
            let arrow = match self.table.sort {
                Some((c, true)) if c == i => " ↑",
                Some((c, false)) if c == i => " ↓",
                _ => "",
            };
            self.tree
                .set_text(node, &format!("{}{}", COLUMNS[i].0, arrow));
        }
        self.rebuild_view();
    }

    fn rebuild_view(&mut self) {
        let t = &mut self.table;
        let needle = tr_lower(&t.filter);
        let mut view: Vec<u32> = (0..t.rows.len() as u32)
            .filter(|&i| needle.is_empty() || t.rows[i as usize].search.contains(&needle))
            .collect();
        if let Some((col, asc)) = t.sort {
            let rows = &t.rows;
            view.sort_by(|&a, &b| {
                let (ra, rb) = (&rows[a as usize], &rows[b as usize]);
                let ord = match col {
                    0 => a.cmp(&b),
                    4 => ra.score.cmp(&rb.score),
                    1 => ra.keys[0].cmp(&rb.keys[0]),
                    2 => ra.keys[1].cmp(&rb.keys[1]),
                    3 => ra.keys[2].cmp(&rb.keys[2]),
                    _ => ra.keys[3].cmp(&rb.keys[3]),
                };
                let ord = if asc { ord } else { ord.reverse() };
                ord.then(a.cmp(&b))
            });
        }
        t.view = view;
        t.rebind = true;
        self.dirty = true;
    }

    // ------------------------------------------------------------ input ----

    fn sync_input_chrome(&mut self) {
        let empty = self.field.text().is_empty() && !self.field.is_composing();
        self.tree.set_visible(self.field_placeholder, empty);
        let gen_now = self.field.generation();
        if self.last_filter_gen != Some(gen_now) {
            self.last_filter_gen = Some(gen_now);
            let committed = self.field.text();
            if committed != self.table.filter {
                self.table.filter = committed;
                self.rebuild_view();
                self.sync_table();
            }
        }
    }

    /// Text typed by the keyboard (already filtered to printable characters).
    pub fn key_text(&mut self, s: &str) {
        if self.focused {
            self.field.insert(&mut self.text, s);
            self.dirty = true;
        }
    }

    /// A non-text key.
    pub fn key(&mut self, key: Key, shift: bool) {
        if key == Key::Escape {
            if !self.tips.is_empty() {
                let keep = self.tips.len() - 1;
                self.close_from(keep);
            } else {
                self.focused = false;
            }
            self.dirty = true;
            return;
        }
        if !self.focused {
            return;
        }
        let tx = &mut self.text;
        match key {
            Key::Backspace => self.field.backspace(tx),
            Key::Delete => self.field.delete(tx),
            Key::Left => self.field.left(tx, shift),
            Key::Right => self.field.right(tx, shift),
            Key::Home => self.field.home(tx, shift),
            Key::End => self.field.end(tx, shift),
            Key::SelectAll => self.field.select_all(tx),
            Key::Escape => {}
        }
        self.dirty = true;
    }

    /// IME preedit update (`cursor` is a byte range inside `text`).
    pub fn ime_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>) {
        if self.focused {
            self.field.set_preedit(&mut self.text, text, cursor);
            self.dirty = true;
        }
    }

    /// IME commit.
    pub fn ime_commit(&mut self, text: &str) {
        if self.focused {
            self.field.commit(&mut self.text, text);
            self.dirty = true;
        }
    }

    /// Where the input field's text starts, for IME placement and painting.
    pub fn field_content_rect(&self) -> Rect {
        let r = self.tree.abs_rect(self.field_box);
        let p = 10.0 * self.scale;
        Rect::new(r.x + p, r.y, (r.w - 2.0 * p).max(0.0), r.h)
    }

    // --------------------------------------------------------- pointer ----

    fn header_col_at(&self, x: f32, y: f32) -> Option<usize> {
        self.table
            .header_cells
            .iter()
            .position(|&c| self.tree.abs_rect(c).contains(x, y))
    }

    /// Center of a header cell in root coordinates (benchmark scripting).
    pub fn header_center(&self, col: usize) -> (f32, f32) {
        let r = self.tree.abs_rect(self.table.header_cells[col]);
        (r.x + r.w * 0.5, r.y + r.h * 0.5)
    }

    /// Rectangle of the tooltip at `depth` (1-based), if open.
    pub fn tip_rect(&self, depth: usize) -> Option<Rect> {
        self.tips
            .get(depth.checked_sub(1)?)
            .map(|l| self.tree.abs_rect(l.node))
    }

    /// Center of the "more" row of the tooltip at `depth` (1-based).
    pub fn tip_more_center(&self, depth: usize) -> Option<(f32, f32)> {
        let row = self.tips.get(depth.checked_sub(1)?)?.more_row?;
        let r = self.tree.abs_rect(row);
        Some((r.x + r.w * 0.5, r.y + r.h * 0.5))
    }

    /// Center of the input field.
    pub fn field_center(&self) -> (f32, f32) {
        let r = self.tree.abs_rect(self.field_box);
        (r.x + r.w * 0.5, r.y + r.h * 0.5)
    }

    /// Number of open tooltip levels.
    pub fn tip_depth(&self) -> usize {
        self.tips.len()
    }

    /// Number of locked tooltip levels (a prefix of the open ones).
    pub fn tip_locked(&self) -> usize {
        self.locked
    }

    /// Anchor of the tooltip at `depth` (1-based).
    pub fn tip_anchor(&self, depth: usize) -> Option<Anchor> {
        self.tips.get(depth.checked_sub(1)?).map(|l| l.anchor)
    }

    /// Last known pointer position in physical pixels.
    pub fn pointer_position(&self) -> (f32, f32) {
        self.pointer
    }

    /// Pointer moved to `(x, y)` in physical pixels.
    pub fn pointer_moved(&mut self, x: f32, y: f32) {
        self.pointer = (x, y);
        let hovered = layout::hit_test(&self.tree, x, y, &|d: &NodeData| {
            d.visual.hover_bg.is_some()
        });
        if hovered != self.hovered {
            self.hovered = hovered;
            self.dirty = true;
        }
        self.update_tips(x, y);
    }

    /// Pointer left the window: unlocked tooltips close.
    pub fn pointer_left(&mut self) {
        self.pointer = (-1.0, -1.0);
        self.hovered = None;
        let keep = self.locked;
        self.close_from(keep);
        self.dirty = true;
    }

    /// Primary button pressed at `(x, y)`.
    pub fn pointer_pressed(&mut self, x: f32, y: f32) {
        self.pointer = (x, y);
        self.dirty = true;
        // Click inside a tooltip locks it and every level below it.
        let mut inside = 0;
        for (i, lv) in self.tips.iter().enumerate() {
            if self.tree.abs_rect(lv.node).contains(x, y) {
                inside = i + 1;
            }
        }
        if inside > 0 {
            self.locked = self.locked.max(inside);
            self.refresh_lock_tags();
            return;
        }
        if let Some(col) = self.header_col_at(x, y) {
            self.toggle_sort(col);
            return;
        }
        let in_field = self.tree.abs_rect(self.field_box).contains(x, y);
        self.focused = in_field;
        if in_field {
            let c = self.field_content_rect();
            let (lx, ly) = (x - c.x, y - c.y);
            let ty = self.field_text_top();
            self.field.move_to_point(&mut self.text, lx, ly - ty);
        }
        // Click elsewhere dismisses locked tooltips.
        self.close_from(0);
    }

    /// IME candidate-window anchor in root pixels.
    pub fn ime_area_px(&mut self) -> Rect {
        let c = self.field_content_rect();
        let top = self.field_text_top();
        let a = self.field.ime_area();
        Rect::new(c.x + a.x, c.y + top + a.y, a.w.max(1.0), a.h.max(1.0))
    }

    /// Returns interaction state to the initial one (benchmark passes).
    pub fn reset_interaction(&mut self) {
        self.close_from(0);
        self.focused = false;
        self.field.select_all(&mut self.text);
        self.field.backspace(&mut self.text);
        self.table.scroll = 0.0;
        if self.table.sort.is_some() {
            self.table.sort = None;
            for (i, node) in self.table.header_texts.clone().into_iter().enumerate() {
                self.tree.set_text(node, COLUMNS[i].0);
            }
        }
        self.table.filter.clear();
        self.rebuild_view();
        self.dirty = true;
    }

    /// Vertical offset of the text layout inside the input field.
    pub fn field_text_top(&mut self) -> f32 {
        let c = self.field_content_rect();
        let h = self.field.layout(&mut self.text).height();
        ((c.h - h) * 0.5).floor().max(0.0)
    }

    fn update_tips(&mut self, x: f32, y: f32) {
        let mut inside = 0;
        for (i, lv) in self.tips.iter().enumerate() {
            if self.tree.abs_rect(lv.node).contains(x, y) {
                inside = i + 1;
            }
        }
        // Which anchor (if any) is the pointer on? Tooltip rows win over headers.
        let mut want: Option<(usize, Anchor)> = None;
        for (i, lv) in self.tips.iter().enumerate().rev() {
            if let Some(row) = lv.more_row
                && self.tree.abs_rect(row).contains(x, y)
            {
                want = Some((i + 1, Anchor::More(i + 1)));
                break;
            }
        }
        if want.is_none()
            && inside == 0
            && let Some(col) = self.header_col_at(x, y)
        {
            want = Some((0, Anchor::Header(col)));
        }
        let mut keep = inside;
        if let Some((owner, anchor)) = want {
            if self.tips.len() > owner && self.tips[owner].anchor == anchor {
                keep = keep.max(owner + 1);
            } else if self.tips.len() >= owner && owner < MAX_TIP_DEPTH {
                self.close_from(owner);
                self.open_tip(owner + 1, anchor);
                keep = keep.max(owner + 1);
            }
        }
        let keep = keep.max(self.locked);
        self.close_from(keep);
    }

    fn open_tip(&mut self, depth: usize, anchor: Anchor) {
        let s = self.scale;
        let col = match anchor {
            Anchor::Header(c) => c,
            Anchor::More(_) => match self.tips.first().map(|l| l.anchor) {
                Some(Anchor::Header(c)) => c,
                _ => 0,
            },
        };
        let def = tip_def(col, depth);
        let root = self.tree.root();
        let node = self.tree.add_box(
            root,
            Style {
                position: Position::Absolute,
                inset: TRect {
                    left: lpa(0.0),
                    right: auto(),
                    top: lpa(0.0),
                    bottom: auto(),
                },
                size: Size {
                    width: dim(TIP_W * s),
                    height: auto(),
                },
                padding: pad(10.0 * s, 8.0 * s, 10.0 * s, 10.0 * s),
                gap: Size {
                    width: lp(0.0),
                    height: lp(6.0 * s),
                },
                ..flex(FlexDirection::Column)
            },
            Visual {
                bg: Some(pal::TIP_BG),
                border: Some((pal::ACCENT, 1.0 * s.max(1.0))),
                radius: 8.0 * s,
                ..Visual::default()
            },
        );
        let lock_tag = self.tree.add_text(
            node,
            Style::default(),
            Visual::default(),
            text_spec("tıklayınca kilitlenir", 11.0 * s, pal::MUTED),
        );
        let mut title = text_spec(&def.title, 14.0 * s, pal::TEXT);
        title.bold = true;
        self.tree
            .add_text(node, Style::default(), Visual::default(), title);
        let mut body = text_spec(def.body, 13.0 * s, pal::TEXT);
        body.wrap = Some((TIP_W - 20.0) * s);
        self.tree
            .add_text(node, Style::default(), Visual::default(), body);
        for item in def.items {
            let row = self.tree.add_box(
                node,
                Style {
                    padding: pad(8.0 * s, 4.0 * s, 8.0 * s, 4.0 * s),
                    ..flex(FlexDirection::Row)
                },
                Visual {
                    hover_bg: Some(pal::HOVER),
                    radius: 4.0 * s,
                    ..Visual::default()
                },
            );
            self.tree.add_text(
                row,
                Style::default(),
                Visual::default(),
                text_spec(item, 13.0 * s, pal::ACCENT),
            );
        }
        let more_row = def.more.map(|label| {
            let row = self.tree.add_box(
                node,
                Style {
                    padding: pad(8.0 * s, 5.0 * s, 8.0 * s, 5.0 * s),
                    justify_content: JustifyContent::SPACE_BETWEEN,
                    ..flex(FlexDirection::Row)
                },
                Visual {
                    bg: Some(pal::HEADER),
                    hover_bg: Some(pal::HOVER),
                    radius: 4.0 * s,
                    ..Visual::default()
                },
            );
            self.tree.add_text(
                row,
                Style::default(),
                Visual::default(),
                text_spec(label, 13.0 * s, pal::ACCENT),
            );
            row
        });
        self.tips.push(TipLevel {
            anchor,
            node,
            more_row,
            lock_tag,
        });
        self.refresh_lock_tags();
        self.dirty = true;
    }

    /// Closes every tooltip at depth `> keep` (1-based count of levels kept).
    fn close_from(&mut self, keep: usize) {
        if self.tips.len() > keep {
            while self.tips.len() > keep {
                if let Some(level) = self.tips.pop() {
                    self.tree.remove(level.node);
                }
            }
            self.dirty = true;
        }
        if self.locked > self.tips.len() {
            self.locked = self.tips.len();
        }
        self.refresh_lock_tags();
    }

    fn refresh_lock_tags(&mut self) {
        for (i, lv) in self.tips.iter().enumerate() {
            let locked = i < self.locked;
            let (label, color) = if locked {
                ("● kilitli — Esc ile kapat", pal::ACCENT)
            } else {
                ("tıklayınca kilitlenir", pal::MUTED)
            };
            self.tree.set_text(lv.lock_tag, label);
            self.tree.set_text_color(lv.lock_tag, color);
        }
    }

    /// Positions tooltips next to their anchors using the last layout.
    fn place_tips(&mut self) {
        let (w, h) = self.size;
        let s = self.scale;
        let tip_w = TIP_W * s;
        for i in 0..self.tips.len() {
            let anchor = self.tips[i].anchor;
            let (mut x, mut y) = match anchor {
                Anchor::Header(c) => {
                    let r = self.tree.abs_rect(self.table.header_cells[c]);
                    (r.x, r.bottom())
                }
                Anchor::More(owner) => {
                    let parent = &self.tips[owner - 1];
                    let tip = self.tree.abs_rect(parent.node);
                    let row = parent
                        .more_row
                        .map(|r| self.tree.abs_rect(r))
                        .unwrap_or(tip);
                    let right = tip.right() - TIP_OVERLAP * s;
                    let x = if right + tip_w > w {
                        tip.x - tip_w + TIP_OVERLAP * s
                    } else {
                        right
                    };
                    (x, row.y - 8.0 * s)
                }
            };
            x = x.clamp(0.0, (w - tip_w).max(0.0));
            y = y.clamp(0.0, (h - 240.0 * s).max(0.0));
            let node = self.tips[i].node;
            let mut style = self.tree.style(node).clone();
            style.inset.left = lpa(x);
            style.inset.top = lpa(y);
            self.tree.set_style(node, style);
        }
    }

    /// Counts the nodes `visit` paints; used to prove virtualization.
    pub fn painted_nodes(&self) -> usize {
        let mut n = 0;
        layout::visit(&self.tree, &mut |_, _, _, _| n += 1);
        n
    }

    /// Texts of the visible pooled table cells, row by row (tests).
    pub fn visible_cell_texts(&self) -> Vec<Vec<String>> {
        let mut out = Vec::new();
        for row in &self.table.pool {
            if self.tree.style(row.node).display == Display::None {
                continue;
            }
            out.push(
                row.cells
                    .iter()
                    .map(|c| match self.tree.data(*c).map(|d| &d.content) {
                        Some(Content::Text(t)) => t.text.clone(),
                        _ => String::new(),
                    })
                    .collect(),
            );
        }
        out
    }
}
