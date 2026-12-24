//! A virtual, sortable table.
//!
//! Only the rows that fit the viewport (plus two spare) exist as nodes: a pool of row nodes is
//! rebound to the visible slice of the data as the table scrolls, so scrolling never creates or
//! removes nodes and the node count does not depend on the number of rows. The data comes from a
//! [`RowSource`]; the sorted view is rebuilt only when the source's version changes or the sort
//! order does. Sorting is stable: equal keys keep their source order in both directions.

use std::sync::Arc;

use taffy::style_helpers::auto;
use taffy::{Display, NodeId, Position, Size, Style};

use crate::binding::{RowSource, sorted_view};
use crate::explain::TooltipContent;
use crate::input::{Interact, TableId, TablePart, Target};
use crate::style::{
    TextSpec, Visual, all_sides, border_width, flex_column, flex_row, lpa, pal, px,
};
use crate::tree::{Content, NodeData, Tree};

/// Design constants in logical pixels.
const SCROLLBAR_WIDTH: f32 = 4.0;
const MIN_THUMB: f32 = 28.0;
/// Rows kept above the minimum so a partly visible row at either edge is bound.
const SPARE_ROWS: usize = 2;
/// Rows a wheel notch scrolls.
const LINES_PER_NOTCH: f32 = 3.0;

/// One column of a table.
#[derive(Clone, Debug)]
pub struct TableColumn {
    /// Header text.
    pub title: String,
    /// Width in logical pixels.
    pub width: f32,
    /// Whether clicking the header sorts by this column.
    pub sortable: bool,
}

impl TableColumn {
    /// A sortable column.
    pub fn new(title: impl Into<String>, width: f32) -> Self {
        Self {
            title: title.into(),
            width,
            sortable: true,
        }
    }

    /// The same column, not sortable.
    #[must_use]
    pub fn unsortable(mut self) -> Self {
        self.sortable = false;
        self
    }
}

/// What a table looks like. Sizes are logical pixels.
#[derive(Clone, Debug)]
pub struct TableSpec {
    /// The columns, left to right.
    pub columns: Vec<TableColumn>,
    /// Height of a data row.
    pub row_height: f32,
    /// Height of the header row.
    pub header_height: f32,
    /// Font size of headers and cells.
    pub text_size: f32,
}

impl TableSpec {
    /// A table with default metrics.
    pub fn new(columns: Vec<TableColumn>) -> Self {
        Self {
            columns,
            row_height: 28.0,
            header_height: 36.0,
            text_size: 14.0,
        }
    }
}

fn clip_both() -> taffy::Point<taffy::Overflow> {
    taffy::Point {
        x: taffy::Overflow::Clip,
        y: taffy::Overflow::Clip,
    }
}

struct PoolRow {
    node: NodeId,
    cells: Vec<NodeId>,
}

/// A virtual sortable table. Created with `Ui::add_table`.
pub struct Table {
    id: TableId,
    scale: f32,
    titles: Vec<String>,
    sortable: Vec<bool>,
    col_widths: Vec<f32>,
    row_h: f32,
    root: NodeId,
    viewport: NodeId,
    list: NodeId,
    thumb: NodeId,
    headers: Vec<NodeId>,
    text_size: f32,
    pool: Vec<PoolRow>,
    /// Source row indices in display order.
    view: Vec<u32>,
    view_stale: bool,
    seen_version: Option<u64>,
    sort: Option<(usize, bool)>,
    scroll: f32,
    first: usize,
    rebind: bool,
    scratch: String,
}

impl Table {
    /// Adds a table at the end of `parent`. `placement` positions the card; display and
    /// direction are set by the table.
    pub(crate) fn build(
        tree: &mut Tree,
        parent: NodeId,
        id: TableId,
        placement: Style,
        spec: &TableSpec,
        scale: f32,
    ) -> Self {
        let border = border_width(scale);
        let row_h = spec.row_height * scale;
        let header_h = spec.header_height * scale;
        let text_size = spec.text_size * scale;
        let col_widths: Vec<f32> = spec.columns.iter().map(|c| c.width * scale).collect();
        let total_w: f32 = col_widths.iter().sum();

        let mut card_style = placement;
        card_style.display = Display::Flex;
        card_style.flex_direction = taffy::FlexDirection::Column;
        card_style.border = all_sides(border);
        // A clipping container does not size itself to its content (CSS `overflow` semantics),
        // so the pool of rows never feeds back into the viewport height.
        card_style.overflow = clip_both();
        let root = tree.add(
            parent,
            card_style,
            NodeData {
                visual: Visual {
                    bg: Some(pal::PANEL),
                    border: Some((pal::BORDER, border)),
                    radius: 8.0 * scale,
                    clip: true,
                    ..Visual::default()
                },
                content: Content::None,
                interact: Interact {
                    target: Some(Target::Table(id, TablePart::Body)),
                    blocking: true,
                    ..Interact::default()
                },
            },
        );

        let header = tree.add_box(
            root,
            Style {
                size: Size {
                    width: auto(),
                    height: px(header_h),
                },
                flex_shrink: 0.0,
                ..flex_row()
            },
            Visual::filled(pal::HEADER),
        );
        let mut headers = Vec::with_capacity(spec.columns.len());
        for (index, column) in spec.columns.iter().enumerate() {
            let node = tree.add(
                header,
                Style {
                    size: Size {
                        width: px(col_widths[index]),
                        height: px(header_h),
                    },
                    flex_shrink: 0.0,
                    ..Style::default()
                },
                NodeData {
                    visual: Visual {
                        hover_bg: column.sortable.then_some(pal::HOVER),
                        ..Visual::default()
                    },
                    content: Content::Text(
                        TextSpec::new(column.title.clone(), text_size, pal::TEXT)
                            .bold()
                            .inset(12.0 * scale),
                    ),
                    interact: Interact {
                        target: Some(Target::Table(id, TablePart::Header(index))),
                        hoverable: column.sortable,
                        ..Interact::default()
                    },
                },
            );
            headers.push(node);
        }

        let viewport = tree.add(
            root,
            Style {
                flex_grow: 1.0,
                flex_basis: px(0.0),
                min_size: Size {
                    width: lpa(0.0),
                    height: lpa(0.0),
                },
                overflow: clip_both(),
                ..flex_column()
            },
            NodeData {
                visual: Visual {
                    clip: true,
                    ..Visual::default()
                },
                content: Content::None,
                interact: Interact {
                    target: Some(Target::Table(id, TablePart::Body)),
                    ..Interact::default()
                },
            },
        );
        // Absolutely positioned: the rows never contribute to the viewport's own size, so the
        // pool size cannot feed back into the layout it is sized from.
        // As wide as the viewport (and never narrower than the columns), so that the row
        // stripes and the hover reach the edge of the card.
        let list = tree.add_box(
            viewport,
            Style {
                position: Position::Absolute,
                inset: taffy::Rect {
                    left: lpa(0.0),
                    right: lpa(0.0),
                    top: lpa(0.0),
                    bottom: auto(),
                },
                min_size: Size {
                    width: lpa(total_w),
                    height: auto(),
                },
                ..flex_column()
            },
            Visual::default(),
        );
        let thumb = tree.add_box(
            viewport,
            Style {
                position: Position::Absolute,
                display: Display::None,
                inset: taffy::Rect {
                    left: auto(),
                    right: lpa(2.0 * scale),
                    top: lpa(0.0),
                    bottom: auto(),
                },
                size: Size {
                    width: px(SCROLLBAR_WIDTH * scale),
                    height: px(MIN_THUMB * scale),
                },
                ..flex_column()
            },
            Visual {
                bg: Some(pal::THUMB),
                radius: 2.0 * scale,
                ..Visual::default()
            },
        );

        Self {
            id,
            scale,
            titles: spec.columns.iter().map(|c| c.title.clone()).collect(),
            sortable: spec.columns.iter().map(|c| c.sortable).collect(),
            col_widths,
            row_h,
            root,
            viewport,
            list,
            thumb,
            headers,
            text_size,
            pool: Vec::new(),
            view: Vec::new(),
            view_stale: true,
            seen_version: None,
            sort: None,
            scroll: 0.0,
            first: 0,
            rebind: true,
            scratch: String::new(),
        }
    }

    /// The table's id.
    pub fn id(&self) -> TableId {
        self.id
    }

    /// Number of columns.
    pub fn column_count(&self) -> usize {
        self.titles.len()
    }

    /// The card node.
    pub fn node(&self) -> NodeId {
        self.root
    }

    /// The scrolling viewport node.
    pub fn viewport_node(&self) -> NodeId {
        self.viewport
    }

    /// The header cell node of `column`.
    pub fn header_node(&self, column: usize) -> Option<NodeId> {
        self.headers.get(column).copied()
    }

    /// The pooled row node in `slot` (the nodes that exist, not the rows of the data).
    pub fn row_node(&self, slot: usize) -> Option<NodeId> {
        self.pool.get(slot).map(|row| row.node)
    }

    /// The cell node of pool slot `slot`, column `column`.
    pub fn cell_node(&self, slot: usize, column: usize) -> Option<NodeId> {
        self.pool.get(slot)?.cells.get(column).copied()
    }

    /// Row nodes that exist.
    pub fn pool_rows(&self) -> usize {
        self.pool.len()
    }

    /// Rows after sorting (the data length at the last sync).
    pub fn view_len(&self) -> usize {
        self.view.len()
    }

    /// The sort order: column and whether ascending.
    pub fn sort(&self) -> Option<(usize, bool)> {
        self.sort
    }

    /// Scroll offset in pixels.
    pub fn scroll(&self) -> f32 {
        self.scroll
    }

    /// Index in the sorted view of the first bound row.
    pub fn first_row(&self) -> usize {
        self.first
    }

    /// Height of one data row in pixels.
    pub fn row_height(&self) -> f32 {
        self.row_h
    }

    /// The source row shown at `view_index` of the sorted view.
    pub fn source_row(&self, view_index: usize) -> Option<usize> {
        self.view.get(view_index).map(|&row| row as usize)
    }

    /// The source row shown in pool slot `slot`.
    pub fn slot_source_row(&self, slot: usize) -> Option<usize> {
        self.source_row(self.first + slot)
    }

    /// Sets (or clears) the tooltip of a header cell.
    pub fn set_header_tooltip(
        &self,
        tree: &mut Tree,
        column: usize,
        tooltip: Option<TooltipContent>,
    ) {
        let Some(node) = self.header_node(column) else {
            return;
        };
        let tooltip = tooltip.map(Arc::new);
        tree.modify(node, |data| data.interact.tooltip = tooltip);
    }

    /// Sorts by `column`; calling again on the same column flips the direction. Columns that
    /// are not sortable are ignored. Returns the new order.
    pub fn toggle_sort(&mut self, tree: &mut Tree, column: usize) -> Option<(usize, bool)> {
        if !self.sortable.get(column).copied().unwrap_or(false) {
            return None;
        }
        self.set_sort(
            tree,
            Some(match self.sort {
                Some((current, true)) if current == column => (column, false),
                _ => (column, true),
            }),
        );
        self.sort
    }

    /// Sets the sort order directly.
    pub fn set_sort(&mut self, tree: &mut Tree, sort: Option<(usize, bool)>) {
        if self.sort == sort {
            return;
        }
        self.sort = sort;
        self.view_stale = true;
        for index in 0..self.headers.len() {
            self.refresh_header(tree, index);
        }
    }

    /// The header text of `column`: its title and the arrow of the sort order.
    fn header_text(&self, column: usize) -> String {
        let arrow = match self.sort {
            Some((sorted, true)) if sorted == column => " \u{2191}",
            Some((sorted, false)) if sorted == column => " \u{2193}",
            _ => "",
        };
        format!(
            "{}{arrow}",
            self.titles.get(column).map_or("", String::as_str)
        )
    }

    fn refresh_header(&self, tree: &mut Tree, column: usize) {
        if let Some(node) = self.headers.get(column) {
            tree.set_text(*node, &self.header_text(column));
        }
    }

    /// Changes the title of `column` (a translated heading after a locale change). The sort
    /// arrow stays.
    pub fn set_title(&mut self, tree: &mut Tree, column: usize, title: &str) {
        let Some(current) = self.titles.get_mut(column) else {
            return;
        };
        if current != title {
            title.clone_into(current);
            self.refresh_header(tree, column);
        }
    }

    /// Scrolls by `dy` pixels (positive moves down). Applied at the next sync.
    pub fn scroll_by(&mut self, dy: f32) {
        self.scroll += dy;
    }

    /// Scrolls to an absolute offset in pixels. Applied at the next sync.
    pub fn scroll_to(&mut self, y: f32) {
        self.scroll = y;
    }

    /// Pixels one wheel notch scrolls.
    pub fn notch_pixels(&self) -> f32 {
        self.row_h * LINES_PER_NOTCH
    }

    /// Pixels one page scrolls (the viewport minus one row).
    pub fn page_pixels(&self, tree: &Tree) -> f32 {
        (tree.local_rect(self.viewport).h - self.row_h).max(self.row_h)
    }

    /// Brings the table in line with `source` and the current scroll position: rebuilds the
    /// sorted view when the data or the order changed, sizes the node pool to the viewport,
    /// rebinds the pooled rows to the visible slice and positions the scroll thumb. Cheap when
    /// nothing changed. The viewport size is the one of the last layout, so call it before
    /// each layout pass.
    pub fn sync(&mut self, tree: &mut Tree, source: &dyn RowSource) {
        profiling::scope!("Table::sync");
        let version = source.version();
        if self.view_stale || self.seen_version != Some(version) {
            self.view = sorted_view(source, self.sort);
            self.view_stale = false;
            self.seen_version = Some(version);
            self.rebind = true;
        }

        let viewport_h = tree.local_rect(self.viewport).h;
        let fitting = if viewport_h > 0.0 {
            // Truncation is intended: a small positive count of rows.
            (viewport_h / self.row_h).ceil() as usize
        } else {
            0
        };
        let want = (fitting + SPARE_ROWS).min(self.view.len());
        self.ensure_pool(tree, want);

        let content_h = self.view.len() as f32 * self.row_h;
        let max_scroll = (content_h - viewport_h).max(0.0);
        self.scroll = if self.scroll.is_finite() {
            self.scroll.clamp(0.0, max_scroll)
        } else {
            0.0
        };
        // Truncation is intended: the scroll offset is non-negative here.
        let first = (self.scroll / self.row_h).floor() as usize;
        let offset = self.scroll - first as f32 * self.row_h;
        if first != self.first || self.rebind {
            self.first = first;
            self.rebind = false;
            self.rebind_rows(tree, source);
        }

        let mut style = tree.style(self.list);
        style.inset.top = lpa(-offset);
        tree.set_style(self.list, style);

        let thumb = self.thumb;
        let mut style = tree.style(thumb);
        if content_h > viewport_h && viewport_h > 0.0 {
            let height = (viewport_h * viewport_h / content_h).max(MIN_THUMB * self.scale);
            let top = if max_scroll > 0.0 {
                self.scroll / max_scroll * (viewport_h - height)
            } else {
                0.0
            };
            style.display = Display::Flex;
            style.size.height = px(height);
            style.inset.top = lpa(top);
        } else {
            style.display = Display::None;
        }
        tree.set_style(thumb, style);
    }

    fn ensure_pool(&mut self, tree: &mut Tree, want: usize) {
        let total_w: f32 = self.col_widths.iter().sum();
        while self.pool.len() < want {
            let row = tree.add(
                self.list,
                Style {
                    size: Size {
                        width: auto(),
                        height: px(self.row_h),
                    },
                    min_size: Size {
                        width: lpa(total_w),
                        height: auto(),
                    },
                    flex_shrink: 0.0,
                    ..flex_row()
                },
                NodeData {
                    visual: Visual {
                        hover_bg: Some(pal::HOVER),
                        ..Visual::default()
                    },
                    content: Content::None,
                    interact: Interact {
                        target: Some(Target::Table(self.id, TablePart::Row(self.pool.len()))),
                        hoverable: true,
                        ..Interact::default()
                    },
                },
            );
            let cells = self
                .col_widths
                .iter()
                .map(|&width| {
                    tree.add_text(
                        row,
                        Style {
                            size: Size {
                                width: px(width),
                                height: px(self.row_h),
                            },
                            flex_shrink: 0.0,
                            ..Style::default()
                        },
                        Visual::default(),
                        TextSpec::new("", self.text_size, pal::TEXT).inset(12.0 * self.scale),
                    )
                })
                .collect();
            self.pool.push(PoolRow { node: row, cells });
            self.rebind = true;
        }
        while self.pool.len() > want {
            if let Some(row) = self.pool.pop() {
                tree.remove(row.node);
                self.rebind = true;
            }
        }
    }

    /// Writes the visible slice of the view into the pooled row nodes.
    fn rebind_rows(&mut self, tree: &mut Tree, source: &dyn RowSource) {
        for (slot, pool_row) in self.pool.iter().enumerate() {
            let view_index = self.first + slot;
            match self.view.get(view_index) {
                Some(&row) => {
                    tree.set_visible(pool_row.node, true);
                    for (column, cell) in pool_row.cells.iter().enumerate() {
                        self.scratch.clear();
                        source.cell(row as usize, column, &mut self.scratch);
                        tree.set_text(*cell, &self.scratch);
                    }
                    tree.set_bg(pool_row.node, (view_index % 2 == 1).then_some(pal::ROW_ALT));
                }
                None => {
                    tree.set_visible(pool_row.node, false);
                }
            }
        }
    }

    /// The text currently bound to a cell of the pool (tests and tooling).
    pub fn bound_text<'a>(&self, tree: &'a Tree, slot: usize, column: usize) -> Option<&'a str> {
        tree.text(self.cell_node(slot, column)?)
    }
}
