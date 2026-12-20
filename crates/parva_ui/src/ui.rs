//! The UI runtime: the tree, the tables and tooltips that live in it, input routing and the
//! events the application drains.
//!
//! A frame goes: feed [`InputEvent`]s to [`Ui::handle`] (events the UI consumed must not reach
//! the map), drain [`Ui::drain_events`], update bound panels and tables
//! ([`Ui::update_table`]), [`Ui::layout`], then paint with [`UiRenderer`](crate::UiRenderer).
//!
//! All lengths are physical pixels. The scale factor is fixed when the `Ui` is created and
//! widgets bake it into their styles; when the display scale changes, build a new `Ui`.

use std::collections::BTreeMap;

use parva_gfx::Rect;
use parva_platform::{InputEvent, Key, NamedKey, PointerButton, ScrollDelta};
use taffy::{FlexDirection, NodeId, Style};

use crate::binding::RowSource;
use crate::input::{Routed, TableId, TablePart, Target, UiEvent};
use crate::layout::{self, TextMeasure};
use crate::paint::PaintState;
use crate::style::{Visual, flex, px};
use crate::tree::Tree;
use crate::widgets::{Table, TableSpec, TooltipLabels, TooltipStack};

/// Layout passes per [`Ui::layout`]: tooltip placement depends on measured sizes, so a pass
/// that moved something is followed by another.
const MAX_LAYOUT_PASSES: usize = 4;

/// The retained UI.
pub struct Ui {
    tree: Tree,
    scale: f32,
    size: (f32, f32),
    hovered: Option<NodeId>,
    pressed: Option<NodeId>,
    pointer: Option<(f32, f32)>,
    /// Buttons that went down on the map (the UI did not take the press) and are still held.
    /// Until they are released the map owns the pointer: moves and the release pass through
    /// whatever the pointer is over, so a drag that crosses a panel does not stick.
    map_buttons: u8,
    tooltips: TooltipStack,
    tables: BTreeMap<TableId, Table>,
    next_table: u32,
    events: Vec<UiEvent>,
}

impl Ui {
    /// A UI for a window of `width` x `height` physical pixels at display scale `scale`. The
    /// root is a transparent column; the map shows through it.
    pub fn new(width: f32, height: f32, scale: f32) -> Self {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let mut root_style = flex(FlexDirection::Column);
        root_style.size = crate::style::size(width, height);
        Self {
            tree: Tree::new(root_style, Visual::default()),
            scale,
            size: (width, height),
            hovered: None,
            pressed: None,
            pointer: None,
            map_buttons: 0,
            tooltips: TooltipStack::default(),
            tables: BTreeMap::new(),
            next_table: 0,
            events: Vec::new(),
        }
    }

    /// The tree widgets are built in.
    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    /// The tree, mutable: build widgets and change their nodes here.
    pub fn tree_mut(&mut self) -> &mut Tree {
        &mut self.tree
    }

    /// The root node.
    pub fn root(&self) -> NodeId {
        self.tree.root()
    }

    /// The display scale factor widgets were built for.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// The viewport in pixels.
    pub fn size(&self) -> (f32, f32) {
        self.size
    }

    /// Resizes the viewport.
    pub fn resize(&mut self, width: f32, height: f32) {
        if (width, height) == self.size {
            return;
        }
        self.size = (width, height);
        let root = self.tree.root();
        let mut style = self.tree.style(root);
        style.size.width = px(width);
        style.size.height = px(height);
        self.tree.set_style(root, style);
    }

    /// The open tooltips.
    pub fn tooltips(&self) -> &TooltipStack {
        &self.tooltips
    }

    /// Replaces the hint texts of tooltips.
    pub fn set_tooltip_labels(&mut self, labels: TooltipLabels) {
        self.tooltips.set_labels(&mut self.tree, labels);
    }

    /// The hover and press state the painter needs.
    pub fn paint_state(&self) -> PaintState {
        PaintState {
            hovered: self.hovered,
            pressed: self.pressed,
        }
    }

    /// The node under the pointer that reacts to it.
    pub fn hovered(&self) -> Option<NodeId> {
        self.hovered
    }

    /// Adds a table at the end of `parent`; `placement` positions its card.
    pub fn add_table(&mut self, parent: NodeId, placement: Style, spec: &TableSpec) -> TableId {
        let id = TableId(self.next_table);
        self.next_table += 1;
        let table = Table::build(&mut self.tree, parent, id, placement, spec, self.scale);
        self.tables.insert(id, table);
        id
    }

    /// A table.
    pub fn table(&self, id: TableId) -> Option<&Table> {
        self.tables.get(&id)
    }

    /// Brings a table in line with its data and scroll position. Call once per frame before
    /// [`Ui::layout`]; it is cheap when nothing changed.
    ///
    /// A table whose nodes were removed from the tree (its panel was rebuilt) is forgotten.
    pub fn update_table(&mut self, id: TableId, source: &dyn RowSource) {
        let Some(table) = self.tables.get_mut(&id) else {
            return;
        };
        if self.tree.contains(table.node()) {
            table.sync(&mut self.tree, source);
        } else {
            self.tables.remove(&id);
        }
    }

    /// Removes a table and its nodes.
    pub fn remove_table(&mut self, id: TableId) {
        if let Some(table) = self.tables.remove(&id) {
            self.tree.remove(table.node());
        }
    }

    /// Sets the sort order of a table.
    pub fn set_table_sort(&mut self, id: TableId, sort: Option<(usize, bool)>) {
        if let Some(table) = self.tables.get_mut(&id) {
            table.set_sort(&mut self.tree, sort);
        }
    }

    /// Sets (or clears) the tooltip of a table's header cell.
    pub fn set_table_header_tooltip(
        &mut self,
        id: TableId,
        column: usize,
        tooltip: Option<crate::explain::TooltipContent>,
    ) {
        if let Some(table) = self.tables.get(&id) {
            table.set_header_tooltip(&mut self.tree, column, tooltip);
        }
    }

    /// Scrolls a table to an absolute pixel offset.
    pub fn scroll_table_to(&mut self, id: TableId, y: f32) {
        if let Some(table) = self.tables.get_mut(&id) {
            table.scroll_to(y);
        }
    }

    /// Takes the events produced since the last call.
    pub fn drain_events(&mut self) -> Vec<UiEvent> {
        std::mem::take(&mut self.events)
    }

    /// Runs layout and places the tooltips. Repeats while tooltip placement moved something.
    pub fn layout(&mut self, measure: &mut dyn TextMeasure) {
        for _ in 0..MAX_LAYOUT_PASSES {
            layout::compute(&mut self.tree, self.size.0, self.size.1, measure);
            if !self.tooltips.place(&mut self.tree, self.size, self.scale) {
                break;
            }
        }
    }

    /// Routes one input event. The result says whether the UI used it; a consumed event must
    /// not reach the map.
    pub fn handle(&mut self, event: &InputEvent) -> Routed {
        match event {
            InputEvent::PointerMoved { x, y } => self.pointer_moved(*x, *y),
            InputEvent::Focus(false) => {
                // A release delivered to another window never arrives here.
                self.map_buttons = 0;
                self.pressed = None;
                Routed::PASS
            }
            InputEvent::PointerLeft => {
                self.pointer = None;
                self.hovered = None;
                self.pressed = None;
                self.tooltips.pointer_left(&mut self.tree);
                Routed::PASS
            }
            InputEvent::PointerButton {
                button,
                pressed,
                x,
                y,
                ..
            } => self.pointer_button(*button, *pressed, *x, *y),
            InputEvent::Scroll { delta, x, y, .. } => self.scroll(*delta, *x, *y),
            InputEvent::Key {
                key, pressed: true, ..
            } => self.key(key),
            InputEvent::Resized { width, height } => {
                self.resize(*width as f32, *height as f32);
                Routed::PASS
            }
            _ => Routed::PASS,
        }
    }

    fn pointer_moved(&mut self, x: f32, y: f32) -> Routed {
        self.pointer = Some((x, y));
        if self.map_buttons > 0 {
            self.hovered = None;
            return Routed::PASS;
        }
        let probe = layout::probe(&self.tree, x, y);
        self.hovered = probe.interactive;
        self.tooltips
            .update(&mut self.tree, self.scale, (x, y), probe.tooltip);
        Routed {
            consumed: probe.blocked,
        }
    }

    fn pointer_button(&mut self, button: PointerButton, pressed: bool, x: f32, y: f32) -> Routed {
        self.pointer = Some((x, y));
        if !pressed && self.pressed.is_none() && self.map_buttons > 0 {
            // The release of a press the map owns.
            self.map_buttons -= 1;
            return Routed::PASS;
        }
        let probe = layout::probe(&self.tree, x, y);
        self.hovered = probe.interactive;
        if button != PointerButton::Left {
            if pressed && !probe.blocked {
                self.map_buttons = self.map_buttons.saturating_add(1);
            }
            return Routed {
                consumed: probe.blocked,
            };
        }
        if pressed {
            // A press inside a tooltip locks it; anywhere else it dismisses the tooltips.
            if self.tooltips.press(&mut self.tree, (x, y)) {
                return Routed::CONSUMED;
            }
            let enabled_target = probe.interactive.filter(|&node| {
                self.tree
                    .data(node)
                    .is_some_and(|d| d.interact.target.is_some() && d.interact.enabled)
            });
            self.pressed = enabled_target;
            if !probe.blocked && enabled_target.is_none() {
                self.map_buttons = self.map_buttons.saturating_add(1);
            }
            return Routed {
                consumed: probe.blocked,
            };
        }
        let was_pressed = self.pressed.take();
        if let Some(node) = was_pressed
            && probe.interactive == Some(node)
        {
            self.activate(node);
        }
        Routed {
            consumed: probe.blocked || was_pressed.is_some(),
        }
    }

    fn scroll(&mut self, delta: ScrollDelta, x: f32, y: f32) -> Routed {
        let probe = layout::probe(&self.tree, x, y);
        if let Some(id) = self.table_of(probe.interactive)
            && let Some(table) = self.tables.get_mut(&id)
        {
            // Positive wheel `y` scrolls the content up, i.e. the offset shrinks.
            let dy = match delta {
                ScrollDelta::Lines { y, .. } => -y * table.notch_pixels(),
                ScrollDelta::Pixels { y, .. } => -y,
            };
            table.scroll_by(dy);
        }
        Routed {
            consumed: probe.blocked,
        }
    }

    fn key(&mut self, key: &Key) -> Routed {
        let Key::Named(named) = key else {
            return Routed::PASS;
        };
        if *named == NamedKey::Escape {
            return Routed {
                consumed: self.tooltips.escape(&mut self.tree),
            };
        }
        // Paging keys act on the table under the pointer.
        let Some(id) = self.table_of(self.hovered) else {
            return Routed::PASS;
        };
        let Some(table) = self.tables.get_mut(&id) else {
            return Routed::PASS;
        };
        let page = table.page_pixels(&self.tree);
        let row = table.row_height();
        match named {
            NamedKey::PageUp => table.scroll_by(-page),
            NamedKey::PageDown => table.scroll_by(page),
            NamedKey::ArrowUp => table.scroll_by(-row),
            NamedKey::ArrowDown => table.scroll_by(row),
            NamedKey::Home => table.scroll_to(0.0),
            NamedKey::End => table.scroll_to(f32::MAX),
            _ => return Routed::PASS,
        }
        Routed::CONSUMED
    }

    fn table_of(&self, node: Option<NodeId>) -> Option<TableId> {
        match self.tree.data(node?)?.interact.target? {
            Target::Table(id, _) => Some(id),
            Target::Action(_) => None,
        }
    }

    fn activate(&mut self, node: NodeId) {
        let Some(target) = self.tree.data(node).and_then(|d| d.interact.target) else {
            return;
        };
        match target {
            Target::Action(action) => self.events.push(UiEvent::Action(action)),
            Target::Table(id, TablePart::Header(column)) => {
                if let Some(table) = self.tables.get_mut(&id)
                    && let Some((column, ascending)) = table.toggle_sort(&mut self.tree, column)
                {
                    self.events.push(UiEvent::SortChanged {
                        table: id,
                        column,
                        ascending,
                    });
                }
            }
            Target::Table(id, TablePart::Row(slot)) => {
                if let Some(row) = self
                    .tables
                    .get(&id)
                    .and_then(|table| table.slot_source_row(slot))
                {
                    self.events.push(UiEvent::RowActivated { table: id, row });
                }
            }
            Target::Table(_, TablePart::Body) => {}
        }
    }

    /// The rectangle of a node in root coordinates.
    pub fn rect(&self, node: NodeId) -> Rect {
        self.tree.abs_rect(node)
    }
}
