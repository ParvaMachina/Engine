//! A definition is untrusted input (a mod's UI): limits on size, depth, node count and the
//! number of problems reported, a locator whose cost does not grow with the problem count, and
//! numbers that cannot switch virtualisation off. Every failed load leaves the old tree.

mod common;

use std::time::{Duration, Instant};

use common::world::{Resolver, World, l10n};
use common::{click, move_to, settle};
use parva_ui::{
    DefSource, MAX_DEF_DEPTH, MAX_DEF_ERRORS, MAX_DEF_FILE_BYTES, MAX_DEF_NODES, Scope, Ui,
    UiContext,
};

const GOOD: &str = r#"{ "screens": { "main": { "kind": "panel", "style": { "width": 300, "height": 200 },
    "text": "Old", "children": [ { "kind": "label", "text": "kept" } ] } } }"#;

fn loaded() -> Ui {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    load(&mut ui, GOOD).expect("loads");
    settle(&mut ui, |_| {});
    ui
}

fn load(ui: &mut Ui, text: &str) -> Result<parva_ui::ReloadReport, Vec<parva_ui::DefError>> {
    ui.reload_definition(
        &[DefSource {
            file: "mod/ui.json",
            text,
        }],
        &Resolver::default(),
    )
}

/// The old tree is the one that is shown: same screen node, same node count.
fn assert_kept(ui: &Ui, screen: parva_ui::taffy::NodeId, nodes: usize) {
    assert_eq!(ui.screen_node("main"), Some(screen));
    assert_eq!(ui.tree().node_count(), nodes);
}

fn children(count: usize, node: &str) -> String {
    let mut text = String::from(r#"{ "screens": { "main": { "kind": "list", "children": ["#);
    for index in 0..count {
        if index > 0 {
            text.push(',');
        }
        text.push_str(node);
    }
    text.push_str("] } } }");
    text
}

#[test]
fn thousands_of_bad_nodes_are_one_capped_report_found_in_linear_time() {
    let mut ui = loaded();
    let screen = ui.screen_node("main").expect("screen");
    let nodes = ui.tree().node_count();
    // ~650 KB, 50 000 unknown kinds: the old locator took quadratic time on this.
    let text = children(50_000, r#"{"kind":"x"}"#);
    assert!(text.len() < MAX_DEF_FILE_BYTES);
    let start = Instant::now();
    let errors = load(&mut ui, &text).expect_err("bad kinds");
    let took = start.elapsed();
    assert!(took < Duration::from_secs(5), "took {took:?}");
    // 100 problems, then one line that says how many more there were.
    assert_eq!(
        errors.len(),
        MAX_DEF_ERRORS + 1,
        "{}",
        errors.last().unwrap()
    );
    assert!(errors[0].message.contains("unknown widget kind"));
    let last = errors.last().expect("summary");
    assert!(last.message.starts_with("and "), "{}", last.message);
    assert_kept(&ui, screen, nodes);
}

#[test]
fn positions_stay_right_when_a_big_file_has_errors_deep_in_it() {
    let mut ui = loaded();
    // One node per line; the problem is on line 1 002.
    let mut text =
        String::from("{ \"screens\": { \"main\": { \"kind\": \"list\", \"children\": [\n");
    for _ in 0..1000 {
        text.push_str("{ \"kind\": \"label\" },\n");
    }
    text.push_str("{ \"kind\": \"nope\" }\n] } } }");
    let errors = load(&mut ui, &text).expect_err("unknown kind");
    assert_eq!(errors.len(), 1);
    assert_eq!((errors[0].line, errors[0].column), (1002, 11));
}

#[test]
fn more_nodes_than_the_limit_is_one_problem_and_the_old_tree_stays() {
    let mut ui = loaded();
    let screen = ui.screen_node("main").expect("screen");
    let nodes = ui.tree().node_count();
    let text = children(MAX_DEF_NODES + 5_000, r#"{"kind":"list"}"#);
    assert!(text.len() < MAX_DEF_FILE_BYTES);
    let start = Instant::now();
    let errors = load(&mut ui, &text).expect_err("too many nodes");
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].message.contains("more than"), "{}", errors[0]);
    assert_kept(&ui, screen, nodes);
    // The same count minus one screen node and the root is fine.
    let ok = children(MAX_DEF_NODES - 2, r#"{"kind":"list"}"#);
    load(&mut ui, &ok).expect("exactly within the limit");
}

#[test]
fn nesting_past_the_limit_is_a_problem_and_never_a_panic() {
    fn nested(levels: usize) -> String {
        let mut text = String::from(r#"{ "screens": { "main": "#);
        for _ in 0..levels {
            text.push_str(r#"{ "kind": "list", "children": ["#);
        }
        text.push_str(r#"{ "kind": "list" }"#);
        for _ in 0..levels {
            text.push_str("] }");
        }
        text.push_str(" } }");
        text
    }
    let mut ui = loaded();
    let screen = ui.screen_node("main").expect("screen");
    let nodes = ui.tree().node_count();

    // Within the node limit but past the depth limit.
    let errors = load(&mut ui, &nested(MAX_DEF_DEPTH + 10)).expect_err("too deep");
    assert_eq!(errors.len(), 1);
    assert!(errors[0].message.contains("levels deep"), "{}", errors[0]);
    assert_kept(&ui, screen, nodes);

    // Far beyond what the JSON parser recurses into: a syntax error, not a stack overflow.
    for levels in [200, 5_000] {
        let errors = load(&mut ui, &nested(levels)).expect_err("recursion limit");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].file, "mod/ui.json");
        assert_kept(&ui, screen, nodes);
    }
    // Exactly the limit loads.
    load(&mut ui, &nested(MAX_DEF_DEPTH - 1)).expect("at the limit");
}

#[test]
fn a_file_over_the_size_limit_is_one_error_and_is_not_parsed() {
    let mut ui = loaded();
    let screen = ui.screen_node("main").expect("screen");
    let nodes = ui.tree().node_count();
    let text = format!("{{ \"screens\": {{}} }}{}", " ".repeat(MAX_DEF_FILE_BYTES));
    let errors = load(&mut ui, &text).expect_err("too big");
    assert_eq!(errors.len(), 1);
    assert!(errors[0].message.contains("at most"), "{}", errors[0]);
    assert_kept(&ui, screen, nodes);
}

#[test]
fn many_bad_style_classes_and_colours_are_capped_too() {
    let mut ui = loaded();
    let mut text = String::from(r##"{ "theme": { "colors": {"##);
    for index in 0..3_000 {
        if index > 0 {
            text.push(',');
        }
        text.push_str(&format!(r#""t{index}": "nothex""#));
    }
    text.push_str(r#"} }, "styles": {"#);
    for index in 0..3_000 {
        if index > 0 {
            text.push(',');
        }
        text.push_str(&format!(r#""s{index}": {{ "bg": "nope" }}"#));
    }
    text.push_str(r#"}, "screens": { "main": { "kind": "list" } } }"#);
    let errors = load(&mut ui, &text).expect_err("bad theme and styles");
    assert!(errors.len() <= MAX_DEF_ERRORS + 1, "{}", errors.len());
}

#[test]
fn numbers_that_would_switch_virtualisation_off_are_refused() {
    let mut ui = loaded();
    let table = |props: &str| {
        format!(
            r#"{{ "screens": {{ "main": {{ "kind": "table", "props": {{ "source": "people",
            "columns": [ {{ "title": "A", "width": 100 }} ] {props} }} }} }} }}"#
        )
    };
    for bad in [
        r#", "row_height": 0"#,
        r#", "row_height": -4"#,
        r#", "header_height": 0"#,
        r#", "text_size": 0"#,
        r#", "row_height": 1e30"#,
    ] {
        let errors = load(&mut ui, &table(bad)).expect_err(bad);
        assert!(
            errors[0].message.contains("must be a number"),
            "{bad}: {}",
            errors[0]
        );
    }
    let errors = load(
        &mut ui,
        r#"{ "screens": { "main": { "kind": "table", "props": { "source": "people",
            "columns": [ { "title": "A", "width": 0 } ] } } } }"#,
    )
    .expect_err("zero width column");
    assert!(errors[0].message.contains("width"));
    load(&mut ui, &table(r#", "row_height": 1"#)).expect("1 is the smallest");

    for style in [
        r#""width": -5"#,
        r#""height": 1e40"#,
        r#""padding": [0, 0, -1, 0]"#,
        r#""gap": -2"#,
        r#""text_size": 0"#,
        r#""grow": -1"#,
        r#""radius": -3"#,
        r#""width": "NaN%""#,
    ] {
        let text = format!(
            r#"{{ "screens": {{ "main": {{ "kind": "label", "style": {{ {style} }} }} }} }}"#
        );
        // `1e40` is not a finite f32: serde reads it as infinity or rejects it; either way no load.
        load(&mut ui, &text).expect_err(style);
    }
    let errors = load(
        &mut ui,
        r#"{ "screens": { "main": { "kind": "icon", "props": { "name": "x", "size": 0 } } } }"#,
    )
    .expect_err("zero icon");
    assert!(errors[0].message.contains("size"));
}

#[test]
fn a_sort_order_on_a_column_that_is_gone_is_not_carried_over() {
    let two_columns = r#"{ "screens": { "main": { "kind": "table", "id": "n", "style": { "width": 400, "height": 200 },
        "props": { "source": "people", "columns": [
          { "title": "A", "width": 100 }, { "title": "B", "width": 100 } ] } } } }"#;
    let one_column = r#"{ "screens": { "main": { "kind": "table", "id": "n", "style": { "width": 400, "height": 200 },
        "props": { "source": "people", "columns": [
          { "title": "A", "width": 100 } ] } } } }"#;
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let resolver = Resolver::default();
    let mut world = World::default();
    world.people_rows = (0..5).map(|i| [format!("N{i}"), "g".to_owned()]).collect();
    world.people_version = 1;
    let loc = l10n(false);
    let frame = |ui: &mut Ui| {
        let scope = Scope::new();
        let cx = UiContext {
            snapshot: &world,
            resolver: &resolver,
            l10n: &loc,
            scope: &scope,
        };
        settle(ui, |ui| {
            ui.update_definition(&cx);
        });
    };
    ui.reload_definition(
        &[DefSource {
            file: "a.json",
            text: two_columns,
        }],
        &resolver,
    )
    .expect("loads");
    frame(&mut ui);
    let id = ui.table_ids().next().expect("table");
    ui.set_table_sort(id, Some((1, true)));
    frame(&mut ui);

    ui.reload_definition(
        &[DefSource {
            file: "a.json",
            text: one_column,
        }],
        &resolver,
    )
    .expect("reloads");
    frame(&mut ui);
    let id = ui.table_ids().next().expect("table");
    assert_eq!(
        ui.table(id).expect("table").sort(),
        None,
        "column 1 does not exist any more"
    );
    // A column that still exists is carried.
    ui.set_table_sort(id, Some((0, false)));
    ui.reload_definition(
        &[DefSource {
            file: "a.json",
            text: one_column,
        }],
        &resolver,
    )
    .expect("reloads");
    frame(&mut ui);
    let id = ui.table_ids().next().expect("table");
    assert_eq!(ui.table(id).expect("table").sort(), Some((0, false)));
}

#[test]
fn the_release_of_another_button_does_not_fire_a_pressed_link() {
    use parva_platform::{InputEvent, Modifiers, PointerButton};
    let text = r#"{ "screens": { "main": { "kind": "list", "children": [
        { "kind": "rich_label", "id": "t", "text": "Go [link=wiki.x]here[/link] now" } ] } } }"#;
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    load(&mut ui, text).expect("loads");
    settle(&mut ui, |_| {});
    let rect = ui.rect(ui.node_by_id("t").expect("label"));
    let on_link = (rect.x + 3.0 * 8.0 + 4.0, rect.y + 8.0);
    move_to(&mut ui, on_link);
    common::button(&mut ui, on_link, true);
    // The right button goes down and up over the link while the left one is held.
    for pressed in [true, false] {
        ui.handle(&InputEvent::PointerButton {
            button: PointerButton::Right,
            pressed,
            x: on_link.0,
            y: on_link.1,
            modifiers: Modifiers::default(),
        });
    }
    assert!(
        ui.drain_def_events().is_empty(),
        "a right-button release is not the click"
    );
    // The left release still completes it.
    common::button(&mut ui, on_link, false);
    assert_eq!(ui.drain_def_events().len(), 1);
    // And a plain click works as before.
    click(&mut ui, on_link);
    assert_eq!(ui.drain_def_events().len(), 1);
}

// A definition just under the size limit that is built to make the locator or the parser spend
// memory far beyond its size: long keys over many values, deep nesting with long keys, a
// million small values, an object count the node limit would only catch after parsing.

const BUDGET: Duration = Duration::from_secs(5);

fn timed(ui: &mut Ui, text: &str) -> Vec<parva_ui::DefError> {
    assert!(text.len() < MAX_DEF_FILE_BYTES, "{} bytes", text.len());
    let start = Instant::now();
    let errors = load(ui, text).expect_err("hostile definition");
    assert!(start.elapsed() < BUDGET, "took {:?}", start.elapsed());
    errors
}

#[test]
fn a_long_screen_name_over_a_big_array_is_one_cheap_error() {
    let mut ui = loaded();
    let screen = ui.screen_node("main").expect("screen");
    let nodes = ui.tree().node_count();
    // 1 MB name, 500 000 values: with a copy of the path per value this was 5e11 bytes.
    let name = "n".repeat(1_000_000);
    let zeros = vec!["0"; 500_000].join(",");
    let text = format!(r#"{{"screens":{{"{name}":{{"kind":"zz","props":{{"a":[{zeros}]}}}}}}}}"#);
    let errors = timed(&mut ui, &text);
    assert_eq!(errors.len(), 1);
    assert!(errors[0].message.contains("longer than"), "{}", errors[0]);
    assert_kept(&ui, screen, nodes);
}

#[test]
fn a_long_key_that_is_allowed_costs_only_what_the_file_costs() {
    let mut ui = loaded();
    let screen = ui.screen_node("main").expect("screen");
    let nodes = ui.tree().node_count();
    // The long key is a free-form property name; the big array sits under it. The one problem
    // (an unknown kind) is found without indexing the array.
    let key = "k".repeat(1_000_000);
    let zeros = vec!["0"; 400_000].join(",");
    let text = format!(
        "{{\"screens\":{{\"main\":{{\"props\":{{\"{key}\":[{zeros}]}},\n\"kind\":\"zz\"}}}}}}"
    );
    let errors = timed(&mut ui, &text);
    assert_eq!(errors.len(), 1);
    assert_eq!((errors[0].line, errors[0].column), (2, 8));
    assert_kept(&ui, screen, nodes);
}

#[test]
fn a_million_small_values_and_errors_under_long_names_in_deep_nodes() {
    let mut ui = loaded();
    let screen = ui.screen_node("main").expect("screen");
    let nodes = ui.tree().node_count();
    let zeros = vec!["0"; 900_000].join(",");
    let text = format!(r#"{{"screens":{{"main":{{"kind":"zz","props":{{"a":[{zeros}]}}}}}}}}"#);
    let errors = timed(&mut ui, &text);
    assert_eq!(errors.len(), 1);
    assert_kept(&ui, screen, nodes);

    // Thirty nested nodes, each with an argument whose name is 40 000 bytes long and names no
    // binding: thirty problems, each under a long key, in a file of 1.2 MB.
    let arg = "a".repeat(40_000);
    let mut text = String::from("{\"screens\":{\"main\":");
    for _ in 0..30 {
        text.push_str(&format!(
            "{{\"kind\":\"list\",\"text\":{{\"key\":\"k\",\"args\":{{\"{arg}\":\"nope\"}}}},\n\"children\":["
        ));
    }
    text.push_str("{\"kind\":\"list\"}");
    for _ in 0..30 {
        text.push_str("]}");
    }
    text.push_str("}}");
    let errors = timed(&mut ui, &text);
    // Two per node: the unknown binding and the `list` that has no text to put a message in.
    assert_eq!(errors.len(), 60);
    // The first problem is in the outermost node, on line 1; the innermost on line 30.
    assert_eq!(errors[0].line, 1);
    assert_eq!(errors.last().expect("last").line, 30);
    for error in &errors {
        assert!(
            error.message.len() < 1_000 && error.path.len() < 4_000,
            "bounded text"
        );
    }
    assert_kept(&ui, screen, nodes);
}

#[test]
fn more_objects_than_the_limit_are_refused_before_they_are_parsed() {
    let mut ui = loaded();
    let screen = ui.screen_node("main").expect("screen");
    let nodes = ui.tree().node_count();
    let text = children(parva_ui::MAX_DEF_OBJECTS + 10, "{}");
    let errors = timed(&mut ui, &text);
    assert_eq!(errors.len(), 1);
    assert!(errors[0].message.contains("objects"), "{}", errors[0]);
    assert_kept(&ui, screen, nodes);
}

#[test]
fn too_many_repeated_nodes_are_refused() {
    let mut ui = loaded();
    let screen = ui.screen_node("main").expect("screen");
    let nodes = ui.tree().node_count();
    let one = r#"{"kind":"list","repeat":{"count":"count.items","item":"i"}}"#;
    let errors = timed(&mut ui, &children(parva_ui::MAX_DEF_REPEATS + 20, one));
    // One problem for each node past the limit.
    assert_eq!(errors.len(), 20, "{}", errors.len());
    assert!(errors.iter().all(|e| e.message.contains("repeated nodes")));
    assert_kept(&ui, screen, nodes);
    load(&mut ui, &children(parva_ui::MAX_DEF_REPEATS, one)).expect("exactly the limit loads");
}
