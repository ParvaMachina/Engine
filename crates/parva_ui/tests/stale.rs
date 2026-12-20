//! Regressions: removed nodes, the map keeping its drags, and what a tooltip hides.

mod common;

use common::{People, center, click, move_to, settle};
use parva_gfx::Rect;
use parva_platform::{InputEvent, Key, KeyCode, Modifiers, NamedKey, PointerButton, ScrollDelta};
use parva_ui::style::flex_column;
use parva_ui::taffy::Style;
use parva_ui::{
    ActionId, Binding, BoundPanel, Button, ButtonSpec, ColumnKey, ColumnVersion, DenialView,
    KeyLocalizer, Panel, PanelSpec, Snapshot, SpeedControl, SpeedLabels, TableColumn, TableSpec,
    Ui,
};

const COLUMN: ColumnKey = ColumnKey(1);

struct World(ColumnVersion);

impl Snapshot for World {
    fn column_version(&self, _: ColumnKey) -> ColumnVersion {
        self.0
    }
}

fn panel(ui: &mut Ui) -> BoundPanel<()> {
    let root = ui.root();
    let panel = Panel::build(
        ui.tree_mut(),
        root,
        &PanelSpec::new(Style {
            flex_grow: 1.0,
            ..flex_column()
        }),
        1.0,
    );
    BoundPanel::new(panel, vec![COLUMN])
}

/// Rebuilds the body with a disabled button that explains itself.
fn rebuild_with_button(ui: &mut Ui, bound: &mut BoundPanel<()>, world: &World) -> Option<Button> {
    let mut made = None;
    bound.update(
        ui.tree_mut(),
        world,
        |_| (),
        |tree, body, ()| {
            let mut button =
                Button::build(tree, body, &ButtonSpec::new("Recruit", ActionId(1)), 1.0);
            button.set_enabled(tree, false);
            button.set_tooltip(
                tree,
                Some(DenialView::new("deny.no_gold").to_tooltip("Cannot recruit", &KeyLocalizer)),
            );
            made = Some(button);
        },
    );
    made
}

#[test]
fn removing_a_tooltip_anchor_closes_its_tooltip_instead_of_panicking() {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let mut bound = panel(&mut ui);
    let button = rebuild_with_button(&mut ui, &mut bound, &World(1)).expect("button");
    settle(&mut ui, |_| {});
    let at = center(ui.rect(button.node()));
    move_to(&mut ui, at);
    settle(&mut ui, |_| {});
    assert_eq!(ui.tooltips().depth(), 1);
    // Lock it: not even the pointer leaving would close it.
    let tip = ui.tooltips().level_rect(ui.tree(), 1).expect("tooltip");
    click(&mut ui, center(tip));
    assert_eq!(ui.tooltips().locked(), 1);

    // The simulation writes the column the panel reads; the body is rebuilt and the anchor
    // is removed from the tree.
    let stale = button.node();
    let button = rebuild_with_button(&mut ui, &mut bound, &World(2)).expect("rebuilt");
    assert!(!ui.tree().contains(stale));
    settle(&mut ui, |_| {});
    assert_eq!(ui.tooltips().depth(), 0, "the orphaned tooltip closed");
    assert_eq!(ui.tooltips().locked(), 0);

    // The new button explains itself again.
    let at = center(ui.rect(button.node()));
    move_to(&mut ui, at);
    settle(&mut ui, |_| {});
    assert_eq!(ui.tooltips().depth(), 1);
}

#[test]
fn every_tree_accessor_survives_a_removed_handle() {
    let mut ui = Ui::new(400.0, 300.0, 1.0);
    let root = ui.root();
    let node = ui
        .tree_mut()
        .add_box(root, Style::default(), parva_ui::Visual::default());
    let child = ui
        .tree_mut()
        .add_box(node, Style::default(), parva_ui::Visual::default());
    settle(&mut ui, |_| {});
    ui.tree_mut().remove(node);
    let tree = ui.tree_mut();
    for stale in [node, child] {
        assert!(!tree.contains(stale));
        assert_eq!(tree.local_rect(stale), Rect::default());
        assert_eq!(tree.abs_rect(stale), Rect::default());
        assert_eq!(tree.child_count(stale), 0);
        assert_eq!(tree.child_at(stale, 0), None);
        assert_eq!(tree.parent(stale), None);
        assert!(!tree.is_visible(stale));
        assert!(!tree.set_visible(stale, true));
        assert!(!tree.set_style(stale, Style::default()));
        assert!(!tree.set_text(stale, "x"));
        assert_eq!(tree.style(stale), Style::default());
        assert!(tree.data(stale).is_none());
        tree.clear_children(stale);
        tree.remove(stale);
        // Adding under a removed parent drops the node instead of panicking.
        let orphan = tree.add_box(stale, Style::default(), parva_ui::Visual::default());
        assert!(!tree.contains(orphan));
    }
    assert!(!parva_ui::layout::is_displayed(ui.tree(), node));
    ui.layout(&mut common::Fake);
}

#[test]
fn a_table_in_a_cleared_panel_is_forgotten_not_chased() {
    let data = People::new(100);
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let bound = panel(&mut ui);
    let body = bound.panel().body();
    let id = ui.add_table(
        body,
        Style {
            flex_grow: 1.0,
            ..flex_column()
        },
        &TableSpec::new(vec![TableColumn::new("Id", 90.0)]),
    );
    settle(&mut ui, |ui| ui.update_table(id, &data));
    assert!(ui.table(id).is_some());
    bound.panel().clear_body(ui.tree_mut());
    settle(&mut ui, |ui| ui.update_table(id, &data));
    assert!(ui.table(id).is_none());
    // Events over the gap do not find it either.
    move_to(&mut ui, (400.0, 300.0));
    ui.handle(&InputEvent::Scroll {
        delta: ScrollDelta::Lines { x: 0.0, y: -1.0 },
        x: 400.0,
        y: 300.0,
        modifiers: Modifiers::default(),
    });
    // A bound panel that never ran does not matter here; keep the types used.
    let _ = Binding::<()>::new(vec![COLUMN]);
}

#[test]
fn a_drag_that_starts_on_the_map_ends_on_the_map_even_over_a_panel() {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let root = ui.root();
    let panel = Panel::build(
        ui.tree_mut(),
        root,
        &PanelSpec::new(Style {
            size: parva_ui::taffy::Size {
                width: parva_ui::style::px(200.0),
                height: parva_ui::style::px(200.0),
            },
            position: parva_ui::taffy::Position::Absolute,
            inset: parva_ui::taffy::Rect {
                left: parva_ui::style::lpa(500.0),
                right: parva_ui::taffy::style_helpers::auto(),
                top: parva_ui::style::lpa(50.0),
                bottom: parva_ui::taffy::style_helpers::auto(),
            },
            ..flex_column()
        }),
        1.0,
    );
    settle(&mut ui, |_| {});
    let on_panel = center(ui.rect(panel.node()));
    let on_map = (100.0, 400.0);

    // The press lands on the map (passes through); moving over the panel and releasing there
    // still belongs to the map.
    assert!(!common::button(&mut ui, on_map, true));
    assert!(
        !move_to(&mut ui, on_panel),
        "the drag keeps passing through"
    );
    assert!(
        !common::button(&mut ui, on_panel, false),
        "the release reaches the map"
    );
    // Afterwards the panel swallows input again.
    assert!(move_to(&mut ui, on_panel));
    assert!(common::button(&mut ui, on_panel, true));
    assert!(common::button(&mut ui, on_panel, false));
    // Other buttons are captured the same way, and losing focus clears a stuck capture.
    ui.handle(&InputEvent::PointerButton {
        button: PointerButton::Right,
        pressed: true,
        x: on_map.0,
        y: on_map.1,
        modifiers: Modifiers::default(),
    });
    assert!(!move_to(&mut ui, on_panel));
    ui.handle(&InputEvent::Focus(false));
    assert!(move_to(&mut ui, on_panel));
}

#[test]
fn what_a_tooltip_covers_does_not_scroll_or_highlight() {
    let data = People::new(2000);
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let root = ui.root();
    let id = ui.add_table(
        root,
        Style {
            flex_grow: 1.0,
            ..flex_column()
        },
        &TableSpec::new(vec![
            TableColumn::new("Id", 90.0),
            TableColumn::new("Name", 210.0),
        ]),
    );
    settle(&mut ui, |ui| ui.update_table(id, &data));
    // A header tooltip hangs over the first rows.
    let header = ui.table(id).expect("table").header_node(1).expect("header");
    ui.set_table_header_tooltip(
        id,
        1,
        Some(parva_ui::TooltipContent::titled("Name").with_body("The person's name.")),
    );
    let at = center(ui.rect(header));
    move_to(&mut ui, at);
    settle(&mut ui, |_| {});
    assert_eq!(ui.tooltips().depth(), 1);
    let tip = ui.tooltips().level_rect(ui.tree(), 1).expect("tooltip");
    let inside = (tip.x + 20.0, tip.y + tip.h - 4.0);

    move_to(&mut ui, inside);
    assert_eq!(
        ui.hovered(),
        None,
        "the row under the tooltip is not hovered"
    );
    let scrolled = ui.handle(&InputEvent::Scroll {
        delta: ScrollDelta::Lines { x: 0.0, y: -3.0 },
        x: inside.0,
        y: inside.1,
        modifiers: Modifiers::default(),
    });
    assert!(scrolled.consumed);
    settle(&mut ui, |ui| ui.update_table(id, &data));
    assert_eq!(ui.table(id).expect("table").scroll(), 0.0);
    let key = ui.handle(&InputEvent::Key {
        key: Key::Named(NamedKey::End),
        code: KeyCode::Named(NamedKey::End),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::default(),
    });
    assert!(!key.consumed, "paging keys do not reach the covered table");
    settle(&mut ui, |ui| ui.update_table(id, &data));
    assert_eq!(ui.table(id).expect("table").scroll(), 0.0);
}

#[test]
fn speed_ids_near_the_top_of_the_range_do_not_overflow() {
    let mut ui = Ui::new(400.0, 100.0, 1.0);
    let root = ui.root();
    let control = SpeedControl::build(
        ui.tree_mut(),
        root,
        SpeedLabels::default(),
        5,
        ActionId(u32::MAX - 2),
        1.0,
    );
    assert_eq!(control.level_buttons().len(), 2);
    assert_eq!(control.level_buttons()[1].action(), ActionId(u32::MAX));
}
