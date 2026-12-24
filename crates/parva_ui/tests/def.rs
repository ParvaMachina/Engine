//! The definition loader: a tree built from JSON, errors with `file:line:column`, a failed
//! reload leaving the old tree, and state carried across a reload.

mod common;

use common::world::{Resolver, World, l10n};
use common::{Fake, center, click_node, move_to, settle};
use parva_gfx::Rect;
use parva_ui::style::px;
use parva_ui::taffy::{NodeId, Size, Style};
use parva_ui::{
    ActionId, Button, ButtonSpec, DefEvent, DefSource, Label, LabelSpec, Panel, PanelSpec, Scope,
    Ui, UiContext,
};

fn world() -> World {
    World::default()
}

/// Every node under `node` in pre-order with its absolute rectangle.
fn rects(ui: &Ui, node: NodeId, out: &mut Vec<Rect>) {
    out.push(ui.rect(node));
    for index in 0..ui.tree().child_count(node) {
        if let Some(child) = ui.tree().child_at(node, index) {
            rects(ui, child, out);
        }
    }
}

fn all_rects(ui: &Ui) -> Vec<Rect> {
    let mut out = Vec::new();
    rects(ui, ui.root(), &mut out);
    out
}

fn load(ui: &mut Ui, text: &str) -> Result<parva_ui::ReloadReport, Vec<parva_ui::DefError>> {
    ui.reload_definition(
        &[DefSource {
            file: "ui/main.json",
            text,
        }],
        &Resolver::default(),
    )
}

fn frame(ui: &mut Ui, world: &World, resolver: &Resolver, l10n: &parva_l10n::Localization) {
    let scope = Scope::new().with("province", 3);
    let cx = UiContext {
        snapshot: world,
        resolver,
        l10n,
        scope: &scope,
    };
    settle(ui, |ui| {
        ui.update_definition(&cx);
    });
}

const PANEL: &str = r#"{
  "screens": {
    "main": {
      "kind": "panel",
      "style": { "width": 300, "height": 200 },
      "text": "Province",
      "children": [
        { "kind": "label", "text": "Owner: Rome" },
        { "kind": "button", "text": "Raise tax", "on_click": { "action": "raise_tax" } }
      ]
    }
  }
}"#;

#[test]
fn a_definition_builds_the_tree_a_program_builds_by_hand() {
    let mut by_hand = Ui::new(800.0, 600.0, 1.0);
    {
        let root = by_hand.root();
        let tree = by_hand.tree_mut();
        let panel = Panel::build(
            tree,
            root,
            &PanelSpec::new(Style {
                size: Size {
                    width: px(300.0),
                    height: px(200.0),
                },
                ..Style::default()
            })
            .titled("Province"),
            1.0,
        );
        Label::build(tree, panel.body(), &LabelSpec::new("Owner: Rome"), 1.0);
        Button::build(
            tree,
            panel.body(),
            &ButtonSpec::new("Raise tax", ActionId(7)),
            1.0,
        );
    }
    settle(&mut by_hand, |_| {});

    let mut from_def = Ui::new(800.0, 600.0, 1.0);
    from_def.register_action("raise_tax", ActionId(7));
    let report = load(&mut from_def, PANEL).expect("loads");
    settle(&mut from_def, |_| {});

    assert_eq!(report.screens, 1);
    assert_eq!(by_hand.tree().node_count(), from_def.tree().node_count());
    assert_eq!(all_rects(&by_hand), all_rects(&from_def));
    // Not a vacuous comparison: the panel really has its size.
    let screen = from_def.screen_node("main").expect("screen");
    let rect = from_def.rect(screen);
    assert_eq!((rect.w, rect.h), (300.0, 200.0));
}

#[test]
fn a_button_of_a_definition_reports_its_action_and_arguments() {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    ui.register_action("set_tax", ActionId(42));
    let text = r#"{ "screens": { "main": { "kind": "panel", "children": [
        { "kind": "button", "id": "tax", "text": "Tax 10", "on_click": { "action": "set_tax", "args": { "rate": 10, "step": -1 } } }
    ] } } }"#;
    load(&mut ui, text).expect("loads");
    settle(&mut ui, |_| {});
    let button = ui.node_by_id("tax").expect("button by id");
    click_node(&mut ui, button);
    assert_eq!(
        ui.drain_def_events(),
        vec![DefEvent::Action {
            action: ActionId(42),
            args: vec![("rate".to_owned(), 10), ("step".to_owned(), -1)],
        }]
    );
}

#[test]
fn syntax_and_type_errors_name_file_line_and_column() {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    // A missing comma on line 3.
    let errors = load(
        &mut ui,
        "{\n  \"screens\": {\n    \"a\": { \"kind\": \"panel\" }\n    \"b\": {}\n  }\n}",
    )
    .expect_err("syntax error");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].file, "ui/main.json");
    assert_eq!(errors[0].line, 4);
    assert!(
        errors[0].to_string().starts_with("ui/main.json:4:"),
        "{}",
        errors[0]
    );

    // A key nobody knows, and a value of the wrong type.
    let errors = load(
        &mut ui,
        "{ \"screens\": {\n \"a\": { \"kind\": \"panel\", \"colour\": 1 } } }",
    )
    .expect_err("unknown key");
    assert_eq!(errors[0].line, 2);
    assert!(
        errors[0].message.contains("colour"),
        "{}",
        errors[0].message
    );
    let errors = load(&mut ui, "{ \"screens\": { \"a\": { \"kind\": 5 } } }").expect_err("type");
    assert_eq!(errors[0].line, 1);
    assert!(ui.node_by_id("anything").is_none());
}

#[test]
fn unknown_names_are_reported_together_each_where_it_is_written() {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let text = r#"{
  "styles": { "card": { "padding": 8 } },
  "screens": {
    "main": {
      "kind": "panel",
      "class": "cards",
      "children": [
        { "kind": "gizmo" },
        { "kind": "label", "text": { "key": "greeting", "args": { "name": "no.such.binding" } } },
        { "kind": "button", "text": "x", "on_click": { "action": "nope" } },
        { "kind": "label", "id": "twice" },
        { "kind": "label", "id": "twice", "visible": "missing.binding" },
        { "kind": "table", "props": { "columns": [], "source": "no_such_rows" } }
      ]
    }
  }
}"#;
    let errors = load(&mut ui, text).expect_err("references");
    let found: Vec<(u32, &str)> = errors
        .iter()
        .map(|error| (error.line, error.message.as_str()))
        .collect();
    let has = |line: u32, needle: &str| {
        assert!(
            found.iter().any(|(l, m)| *l == line && m.contains(needle)),
            "no `{needle}` on line {line} in {found:?}"
        );
    };
    has(6, "unknown style class `cards`");
    has(8, "unknown widget kind `gizmo`");
    has(9, "unknown binding `no.such.binding`");
    has(10, "unknown action `nope`");
    has(12, "used twice");
    has(12, "unknown binding `missing.binding`");
    has(13, "unknown row source `no_such_rows`");
    assert_eq!(errors.len(), 7, "{found:?}");
    // Nothing was built.
    assert_eq!(ui.tree().node_count(), 1);
}

#[test]
fn comments_and_trailing_commas_are_accepted_and_positions_stay_true() {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let text = "{\n  // a screen\n  \"screens\": {\n    /* the main one */\n    \"main\": { \"kind\": \"label\", \"text\": \"Hi\", },\n  },\n}";
    load(&mut ui, text).expect("comments and trailing commas are fine");
    assert!(ui.screen_node("main").is_some());

    let bad = "{\n  // a comment with a ç\n  \"screens\": {\n    \"main\": { \"kind\": \"nope\", },\n  },\n}";
    let errors = load(&mut ui, bad).expect_err("unknown kind");
    assert_eq!(errors[0].line, 4);
    assert!(ui.screen_node("main").is_some(), "the old screen stays");
}

#[test]
fn a_broken_reload_keeps_the_old_tree_and_a_good_one_replaces_it() {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    ui.register_action("raise_tax", ActionId(7));
    load(&mut ui, PANEL).expect("loads");
    settle(&mut ui, |_| {});
    let before = all_rects(&ui);
    let screen = ui.screen_node("main").expect("screen");
    let nodes = ui.tree().node_count();

    let broken = PANEL.replace("raise_tax", "raise_taxes");
    let errors = load(&mut ui, &broken).expect_err("unknown action");
    assert_eq!(errors.len(), 1);
    assert!(errors[0].message.contains("raise_taxes"));
    settle(&mut ui, |_| {});
    assert_eq!(
        ui.screen_node("main"),
        Some(screen),
        "same node, not rebuilt"
    );
    assert_eq!(ui.tree().node_count(), nodes);
    assert_eq!(all_rects(&ui), before);

    // A syntax error in a second file does not touch the tree either.
    let errors = ui
        .reload_definition(
            &[
                DefSource {
                    file: "a.json",
                    text: PANEL,
                },
                DefSource {
                    file: "b.json",
                    text: "{ not json",
                },
            ],
            &Resolver::default(),
        )
        .expect_err("syntax");
    assert_eq!(errors[0].file, "b.json");
    assert_eq!(ui.screen_node("main"), Some(screen));

    // A good one swaps the tree: the panel is wider now.
    let wider = PANEL.replace("\"width\": 300", "\"width\": 400");
    load(&mut ui, &wider).expect("loads");
    settle(&mut ui, |_| {});
    let new_screen = ui.screen_node("main").expect("screen");
    assert_ne!(new_screen, screen);
    assert!(!ui.tree().contains(screen), "the old screen is gone");
    assert_eq!(ui.rect(new_screen).w, 400.0);
    assert_eq!(ui.tree().node_count(), nodes);
}

#[test]
fn later_files_replace_screens_of_the_same_name() {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let base = r#"{ "styles": { "box": { "width": 100, "height": 50 } },
        "screens": { "a": { "kind": "list", "class": "box" }, "b": { "kind": "list", "class": "box" } } }"#;
    let patch = r#"{ "styles": { "box": { "width": 120, "height": 50 } },
        "screens": { "b": { "kind": "list", "style": { "width": 10, "height": 10 } } } }"#;
    ui.reload_definition(
        &[
            DefSource {
                file: "base.json",
                text: base,
            },
            DefSource {
                file: "mod.json",
                text: patch,
            },
        ],
        &Resolver::default(),
    )
    .expect("loads");
    settle(&mut ui, |_| {});
    let a = ui.screen_node("a").expect("a");
    let b = ui.screen_node("b").expect("b");
    assert_eq!(
        ui.rect(a).w,
        120.0,
        "the class was replaced by the later file"
    );
    assert_eq!(ui.rect(b).w, 10.0);
}

#[test]
fn a_reload_carries_table_sort_scroll_and_speed_state_by_id() {
    let text = r#"{ "screens": { "main": { "kind": "panel", "style": { "width": 400, "height": 200 }, "children": [
        { "kind": "speed_control", "id": "speed", "props": { "first_action": 100, "levels": 3 } },
        { "kind": "table", "id": "people", "style": { "grow": 1 },
          "props": { "source": "people", "columns": [
              { "title": { "key": "col-name" }, "width": 120 },
              { "title": "Group", "width": 80 } ] } }
    ] } } }"#;
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let resolver = Resolver::default();
    let mut data = world();
    data.people_rows = (0..60)
        .map(|i| [format!("Name {:02}", 59 - i), format!("G{}", i % 3)])
        .collect();
    data.people_version = 1;
    let loc = l10n(false);
    ui.reload_definition(
        &[DefSource {
            file: "a.json",
            text,
        }],
        &resolver,
    )
    .expect("loads");
    frame(&mut ui, &data, &resolver, &loc);

    let table = ui.node_by_id("people").expect("table");
    // Header text is the translated title.
    let header = ui
        .tree()
        .child_at(ui.tree().child_at(table, 0).expect("header row"), 0)
        .expect("cell");
    assert_eq!(ui.tree().text(header), Some("Name"));
    // Sort by the first column and scroll.
    click_node(&mut ui, header);
    ui.drain_events();
    let id = ui.table_ids().next().expect("one table");
    ui.scroll_table_to(id, 84.0);
    ui.set_speed_state(
        "speed",
        parva_ui::SpeedState {
            paused: true,
            level: 2,
        },
    );
    frame(&mut ui, &data, &resolver, &loc);
    assert_eq!(ui.table(id).expect("table").sort(), Some((0, true)));
    assert_eq!(ui.table(id).expect("table").scroll(), 84.0);

    let report = ui
        .reload_definition(
            &[DefSource {
                file: "a.json",
                text,
            }],
            &resolver,
        )
        .expect("reloads");
    assert_eq!(report.carried, 2, "the table and the speed control");
    frame(&mut ui, &data, &resolver, &loc);
    let id = ui.table_ids().next().expect("the table of the new tree");
    assert_eq!(ui.table(id).expect("table").sort(), Some((0, true)));
    assert_eq!(ui.table(id).expect("table").scroll(), 84.0);
    assert_eq!(
        ui.speed_control("speed").expect("speed").state(),
        parva_ui::SpeedState {
            paused: true,
            level: 2
        }
    );
    assert_eq!(ui.table_ids().count(), 1, "the old table is forgotten");
    // The first visible row after sorting ascending and scrolling is not the first one.
    let table = ui.table(id).expect("table");
    assert_eq!(table.bound_text(ui.tree(), 0, 0), Some("Name 03"));
}

#[test]
fn an_open_tooltip_survives_a_reload_of_its_anchor() {
    let text = r#"{ "screens": { "main": { "kind": "panel", "children": [
        { "kind": "label", "id": "who", "text": "Rome", "tooltip": { "title": "Hint", "body": { "key": "hint-body", "args": { "name": "province.name" } } } }
    ] } } }"#;
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let resolver = Resolver::default();
    let data = world();
    let loc = l10n(false);
    ui.reload_definition(
        &[DefSource {
            file: "a.json",
            text,
        }],
        &resolver,
    )
    .expect("loads");
    frame(&mut ui, &data, &resolver, &loc);
    let label = ui.node_by_id("who").expect("label");
    let at = center(ui.rect(label));
    move_to(&mut ui, at);
    frame(&mut ui, &data, &resolver, &loc);
    assert_eq!(ui.tooltips().depth(), 1);
    assert_eq!(
        ui.tooltips().content(1).map(|c| c.title.as_str()),
        Some("Hint")
    );
    assert_eq!(
        ui.tooltips().content(1).and_then(|c| c.body.as_deref()),
        Some("Click to P0")
    );

    ui.reload_definition(
        &[DefSource {
            file: "a.json",
            text,
        }],
        &resolver,
    )
    .expect("reloads");
    ui.layout(&mut Fake);
    assert_eq!(ui.tooltips().depth(), 1, "the tooltip stayed open");
    let new_label = ui.node_by_id("who").expect("label");
    assert_ne!(new_label, label);
    assert_eq!(
        ui.tooltips().anchor(1),
        Some(parva_ui::widgets::TooltipAnchor::Node(new_label))
    );
}

#[test]
fn a_repeated_node_makes_one_copy_per_count_and_reads_its_own_row() {
    let text = r#"{ "screens": { "main": { "kind": "list", "children": [
        { "kind": "list", "id": "rows", "repeat": { "count": "count.items", "item": "item" }, "children": [
            { "kind": "label", "text": { "key": "province-dev", "args": { "dev": "item.value" } } }
        ] }
    ] } } }"#;
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let resolver = Resolver::default();
    let mut data = world();
    let loc = l10n(false);
    ui.reload_definition(
        &[DefSource {
            file: "a.json",
            text,
        }],
        &resolver,
    )
    .expect("loads");
    let rows = ui.node_by_id("rows").expect("host");
    assert_eq!(
        ui.tree().child_count(rows),
        0,
        "the validation copy is gone"
    );

    data.write(common::world::COL_COUNT, 0, 3);
    for item in 0..3 {
        data.write(common::world::COL_ITEM, item, 10 + i64::from(item));
    }
    frame(&mut ui, &data, &resolver, &loc);
    assert_eq!(ui.tree().child_count(rows), 3);
    let texts: Vec<String> = (0..3)
        .map(|i| {
            ui.tree()
                .text(ui.tree().child_at(rows, i).unwrap())
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(
        texts,
        ["Development 10", "Development 11", "Development 12"]
    );

    // A write to one item changes that copy only.
    let evals = resolver.evals.get();
    data.write(common::world::COL_ITEM, 1, 99);
    frame(&mut ui, &data, &resolver, &loc);
    assert_eq!(resolver.evals.get() - evals, 1);
    assert_eq!(
        ui.tree().text(ui.tree().child_at(rows, 1).unwrap()),
        Some("Development 99")
    );

    // Fewer copies, and a count past the cap is cut.
    data.write(common::world::COL_COUNT, 0, 1);
    frame(&mut ui, &data, &resolver, &loc);
    assert_eq!(ui.tree().child_count(rows), 1);
    data.write(common::world::COL_COUNT, 0, 10_000);
    frame(&mut ui, &data, &resolver, &loc);
    assert_eq!(ui.tree().child_count(rows), parva_ui::MAX_REPEAT);
}

#[test]
fn a_mistake_inside_a_repeated_template_is_found_when_the_definition_loads() {
    let text = r#"{ "screens": { "main": { "kind": "list", "children": [
        { "kind": "list", "repeat": { "count": "count.items", "item": "item" }, "children": [
            { "kind": "label", "text": { "key": "x", "args": { "a": "nope" } } },
            { "kind": "list", "id": "inner" }
        ] }
    ] } } }"#;
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let errors = load(&mut ui, text).expect_err("template errors");
    assert!(
        errors
            .iter()
            .any(|e| e.message.contains("unknown binding `nope`") && e.line == 3)
    );
    assert!(
        errors
            .iter()
            .any(|e| e.message.contains("not allowed inside a repeated node") && e.line == 4)
    );
}

#[test]
fn the_schema_describes_the_definition() {
    let schema = parva_ui::ui_def_schema();
    let text = schema.to_string();
    for needle in ["screens", "on_click", "repeat", "NodeDef", "StyleDef"] {
        assert!(text.contains(needle), "the schema lacks `{needle}`");
    }
}

#[test]
fn a_failed_reload_leaves_the_widgets_registered_by_name_alone() {
    let good = r#"{ "screens": { "main": { "kind": "list", "children": [
        { "kind": "speed_control", "id": "speed", "props": { "first_action": 100 } } ] } } }"#;
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    load(&mut ui, good).expect("loads");
    ui.set_speed_state(
        "speed",
        parva_ui::SpeedState {
            paused: true,
            level: 3,
        },
    );
    let old_node = ui.speed_control("speed").expect("speed").node();

    // The same id again, in a definition that does not load.
    let bad = good.replace(
        "\"first_action\": 100",
        "\"first_action\": 100, \"colour\": 1",
    );
    load(&mut ui, &bad).expect_err("unknown property");
    let kept = ui.speed_control("speed").expect("still there");
    assert_eq!(kept.node(), old_node);
    assert_eq!(
        kept.state(),
        parva_ui::SpeedState {
            paused: true,
            level: 3
        }
    );

    // A good reload hands the name to the new control.
    load(&mut ui, good).expect("reloads");
    let new_node = ui.speed_control("speed").expect("speed").node();
    assert_ne!(new_node, old_node);
    assert!(ui.tree().contains(new_node));
    assert!(!ui.tree().contains(old_node));
    assert_eq!(
        ui.speed_control("speed").expect("speed").state().level,
        3,
        "state carried"
    );
}

#[test]
fn a_table_a_speed_control_and_a_list_from_a_definition_match_the_hand_built_ones() {
    use parva_ui::style::{flex_column, gap};
    use parva_ui::{SpeedControl, SpeedLabels, TableColumn, TableSpec};

    let mut by_hand = Ui::new(800.0, 600.0, 2.0);
    {
        let root = by_hand.root();
        let list = by_hand.tree_mut().add_box(
            root,
            Style {
                // Lengths in the tree are physical pixels: 12 x 500 x 300 logical at scale 2.
                gap: gap(24.0, 24.0),
                size: Size {
                    width: px(1000.0),
                    height: px(600.0),
                },
                ..flex_column()
            },
            parva_ui::Visual::default(),
        );
        SpeedControl::build(
            by_hand.tree_mut(),
            list,
            SpeedLabels::default(),
            4,
            ActionId(100),
            2.0,
        );
        by_hand.add_table(
            list,
            Style {
                flex_grow: 1.0,
                ..Style::default()
            },
            &TableSpec::new(vec![
                TableColumn::new("Name", 120.0),
                TableColumn::new("Group", 80.0).unsortable(),
            ]),
        );
    }
    settle(&mut by_hand, |_| {});

    let text = r#"{ "screens": { "main": { "kind": "list",
        "style": { "gap": 12, "width": 500, "height": 300 }, "children": [
        { "kind": "speed_control", "id": "speed", "props": { "first_action": 100, "levels": 4 } },
        { "kind": "table", "style": { "grow": 1 }, "props": { "source": "people", "columns": [
            { "title": "Name", "width": 120 },
            { "title": "Group", "width": 80, "sortable": false } ] } }
    ] } } }"#;
    let mut from_def = Ui::new(800.0, 600.0, 2.0);
    load(&mut from_def, text).expect("loads");
    settle(&mut from_def, |_| {});
    assert_eq!(by_hand.tree().node_count(), from_def.tree().node_count());
    assert_eq!(all_rects(&by_hand), all_rects(&from_def));
    let screen = from_def.rect(from_def.screen_node("main").expect("screen"));
    assert_eq!(
        (screen.w, screen.h),
        (1000.0, 600.0),
        "sizes scale with the display"
    );
}

#[test]
fn a_node_without_a_kind_is_an_error() {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let errors =
        load(&mut ui, r#"{ "screens": { "main": { "text": "x" } } }"#).expect_err("no kind");
    assert!(
        errors[0].message.contains("needs a `kind`"),
        "{}",
        errors[0]
    );
}
