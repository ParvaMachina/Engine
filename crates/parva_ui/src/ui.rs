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
use std::sync::Arc;

use parva_gfx::Rect;
use parva_platform::{InputEvent, Key, NamedKey, PointerButton, ScrollDelta};
use parva_text::LinkRect;
use taffy::{FlexDirection, NodeId, Style};

use crate::binding::RowSource;
use crate::explain::TooltipContent;
use crate::input::{ActionId, DefEvent, Routed, TableId, TablePart, Target, UiEvent};
use crate::layout::{self, TextMeasure};
use crate::paint::PaintState;
use crate::registry::WidgetBuilder;
use crate::resolve::ConceptSource;
use crate::rich::RichSpec;
use crate::runtime::Runtime;
use crate::style::{Visual, flex, px};
use crate::theme::Theme;
use crate::tree::{Content, Tree};
use crate::widgets::{
    SpeedControl, SpeedRequest, SpeedState, Table, TableSpec, TooltipLabels, TooltipStack,
};

/// Layout passes per [`Ui::layout`]: tooltip placement depends on measured sizes, so a pass
/// that moved something is followed by another.
const MAX_LAYOUT_PASSES: usize = 4;

/// Where the links of a rich text node ended up, from the last layout.
struct LinkLayout {
    /// Height of the shaped block (the text is centred vertically in its node).
    height: f32,
    /// Link rectangles relative to the block.
    rects: Vec<LinkRect>,
}

/// The retained UI.
pub struct Ui {
    pub(crate) tree: Tree,
    scale: f32,
    size: (f32, f32),
    hovered: Option<NodeId>,
    pressed: Option<NodeId>,
    pointer: Option<(f32, f32)>,
    pub(crate) theme: Theme,
    pub(crate) registry: BTreeMap<String, WidgetBuilder>,
    pub(crate) actions: BTreeMap<String, ActionId>,
    pub(crate) runtime: Option<Runtime>,
    pub(crate) speeds: BTreeMap<String, SpeedControl>,
    concepts: Option<Box<dyn ConceptSource>>,
    concept_cache: BTreeMap<String, Option<Arc<TooltipContent>>>,
    link_cache: BTreeMap<u64, LinkLayout>,
    hovered_link: Option<(NodeId, u32)>,
    link_press: Option<(NodeId, u32)>,
    /// Buttons that went down on the map (the UI did not take the press) and are still held.
    /// Until they are released the map owns the pointer: moves and the release pass through
    /// whatever the pointer is over, so a drag that crosses a panel does not stick.
    map_buttons: u8,
    pub(crate) tooltips: TooltipStack,
    pub(crate) tables: BTreeMap<TableId, Table>,
    next_table: u32,
    events: Vec<UiEvent>,
    def_events: Vec<DefEvent>,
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
            theme: Theme::default(),
            registry: {
                let mut registry = BTreeMap::new();
                crate::widgets::kinds::register(&mut registry);
                registry
            },
            actions: BTreeMap::new(),
            runtime: None,
            speeds: BTreeMap::new(),
            concepts: None,
            concept_cache: BTreeMap::new(),
            link_cache: BTreeMap::new(),
            hovered_link: None,
            link_press: None,
            map_buttons: 0,
            tooltips: TooltipStack::default(),
            tables: BTreeMap::new(),
            next_table: 0,
            events: Vec::new(),
            def_events: Vec::new(),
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
            link: self.hovered_link,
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

    /// The ids of the tables that exist.
    pub fn table_ids(&self) -> impl Iterator<Item = TableId> + '_ {
        self.tables.keys().copied()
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

    /// Changes the title of a table's column (a translated heading).
    pub fn set_table_title(&mut self, id: TableId, column: usize, title: &str) {
        if let Some(table) = self.tables.get_mut(&id) {
            table.set_title(&mut self.tree, column, title);
        }
    }

    /// The speed control a definition built with this `id`.
    pub fn speed_control(&self, id: &str) -> Option<&SpeedControl> {
        self.speeds.get(id)
    }

    /// Shows a speed state on the speed control `id`.
    pub fn set_speed_state(&mut self, id: &str, state: SpeedState) {
        if let Some(control) = self.speeds.get_mut(id) {
            control.set_state(&mut self.tree, state);
        }
    }

    /// What the click of `action` asks of the speed control `id`, if the action is its.
    pub fn decode_speed(&self, id: &str, action: ActionId) -> Option<SpeedRequest> {
        self.speeds.get(id)?.decode(action)
    }

    /// Installs what `[link=concept.x]` links open as a tooltip, or removes it. Open tooltips
    /// close; call it again when the locale changes, because the content is translated.
    pub fn set_concepts(&mut self, concepts: Option<Box<dyn ConceptSource>>) {
        self.concepts = concepts;
        self.concept_cache.clear();
        self.tooltips.close_from(&mut self.tree, 0);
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

    /// Takes the events the widgets of a UI definition produced since the last call: a defined
    /// button, an event option, a notification, a link that is not an action.
    pub fn drain_def_events(&mut self) -> Vec<DefEvent> {
        std::mem::take(&mut self.def_events)
    }

    /// Runs layout and places the tooltips. Repeats while tooltip placement moved something.
    pub fn layout(&mut self, measure: &mut dyn TextMeasure) {
        for _ in 0..MAX_LAYOUT_PASSES {
            layout::compute(&mut self.tree, self.size.0, self.size.1, measure);
            if !self.tooltips.place(&mut self.tree, self.size, self.scale) {
                break;
            }
        }
        self.refresh_links(measure);
    }

    /// Asks the measurer where the links of every rich text node with links ended up.
    fn refresh_links(&mut self, measure: &mut dyn TextMeasure) {
        self.link_cache.clear();
        let mut nodes: Vec<(NodeId, RichSpec)> = Vec::new();
        layout::visit(&self.tree, &mut |id, _, _, data| {
            if let Content::Rich(spec) = &data.content
                && spec.has_links()
            {
                nodes.push((id, spec.clone()));
            }
        });
        for (id, spec) in nodes {
            let (_, height) = measure.measure_rich(&spec);
            let rects = measure.rich_links(&spec);
            self.link_cache
                .insert(u64::from(id), LinkLayout { height, rects });
        }
    }

    /// The link of `node` under the point, if any: its number in the node's rich text.
    fn link_at(&self, node: NodeId, x: f32, y: f32) -> Option<u32> {
        let layout = self.link_cache.get(&u64::from(node))?;
        let spec = self.tree.rich(node)?;
        let rect = self.tree.abs_rect(node);
        // The same placement the painter uses.
        let left = (rect.x + spec.inset_x).round();
        let top = rect.y + ((rect.h - layout.height) * 0.5).floor().max(0.0);
        layout
            .rects
            .iter()
            .find(|link| link.contains(x - left, y - top))
            .map(|link| link.link)
    }

    /// The tooltip a concept link opens (the same `Arc` every time, so the tooltip stays open
    /// while the pointer stays on the link).
    fn concept_for(&mut self, node: NodeId, number: u32) -> Option<Arc<TooltipContent>> {
        let target = self.tree.rich(node)?.link_target(number)?.to_owned();
        if target.starts_with("action:") {
            return None;
        }
        if !self.concept_cache.contains_key(&target) {
            let content = self
                .concepts
                .as_ref()
                .and_then(|source| source.concept(&target))
                .map(Arc::new);
            self.concept_cache.insert(target.clone(), content);
        }
        self.concept_cache.get(&target)?.clone()
    }

    fn activate_link(&mut self, node: NodeId, number: u32) {
        let Some(target) = self
            .tree
            .rich(node)
            .and_then(|spec| spec.link_target(number))
            .map(str::to_owned)
        else {
            return;
        };
        if let Some(name) = target.strip_prefix("action:")
            && let Some(action) = self.actions.get(name)
        {
            self.events.push(UiEvent::Action(*action));
        } else {
            self.def_events.push(DefEvent::LinkActivated { target });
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
                self.hovered_link = None;
                self.link_press = None;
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
            self.hovered_link = None;
            return Routed::PASS;
        }
        let probe = layout::probe(&self.tree, x, y);
        self.hovered = probe.interactive;
        let link = probe
            .interactive
            .and_then(|node| Some((node, self.link_at(node, x, y)?)));
        self.hovered_link = link;
        let concept = link.and_then(|(node, number)| Some((node, self.concept_for(node, number)?)));
        match concept {
            Some(anchor) => {
                self.tooltips
                    .update_with(&mut self.tree, self.scale, (x, y), Some(anchor));
            }
            None => self
                .tooltips
                .update(&mut self.tree, self.scale, (x, y), probe.tooltip),
        }
        Routed {
            consumed: probe.blocked,
        }
    }

    fn pointer_button(&mut self, button: PointerButton, pressed: bool, x: f32, y: f32) -> Routed {
        self.pointer = Some((x, y));
        if !pressed
            && button == PointerButton::Left
            && let Some((node, number)) = self.link_press.take()
        {
            let probe = layout::probe(&self.tree, x, y);
            let over = probe
                .interactive
                .filter(|hit| *hit == node)
                .and_then(|hit| self.link_at(hit, x, y));
            if over == Some(number) {
                self.activate_link(node, number);
            }
            return Routed::CONSUMED;
        }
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
                // The press locked the level; a link in its text also fires on release.
                if let Some(node) = probe.interactive
                    && let Some(number) = self.link_at(node, x, y)
                {
                    self.link_press = Some((node, number));
                }
                return Routed::CONSUMED;
            }
            if let Some(node) = probe.interactive
                && let Some(number) = self.link_at(node, x, y)
            {
                self.link_press = Some((node, number));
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
            _ => None,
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
            Target::Defined(index) => {
                let defined = self
                    .runtime
                    .as_ref()
                    .and_then(|runtime| runtime.actions.get(index as usize));
                if let Some(defined) = defined {
                    self.def_events.push(DefEvent::Action {
                        action: defined.action,
                        args: defined.args.clone(),
                    });
                }
            }
            Target::Choice { instance, option } => {
                self.def_events
                    .push(DefEvent::EventChoice { instance, option });
            }
            Target::Notification(id) => {
                self.def_events.push(DefEvent::NotificationActivated { id });
            }
        }
    }

    /// The rectangle of a node in root coordinates.
    pub fn rect(&self, node: NodeId) -> Rect {
        self.tree.abs_rect(node)
    }
}
