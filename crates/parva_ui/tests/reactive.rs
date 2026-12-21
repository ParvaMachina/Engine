//! Reactive updates: a binding that kept its versions is not evaluated again, row-level reads
//! ignore writes to other rows, and the locale is one more thing a text depends on.

mod common;

use common::world::{COL_DEV, COL_FLAG, COL_NAME, Resolver, World, l10n};
use common::{click_node, settle};
use parva_ui::{ActionId, DefEvent, DefSource, Scope, Ui, UiContext};

const DEFINITION: &str = r#"{
  "screens": { "main": { "kind": "panel", "children": [
    { "kind": "label", "id": "title", "text": { "key": "province-title", "args": { "name": "province.name" } } },
    { "kind": "label", "id": "dev", "text": { "key": "province-dev", "args": { "dev": "province.dev" } } },
    { "kind": "label", "id": "static", "text": "No bindings here" },
    { "kind": "button", "id": "go", "text": "Go", "enabled": "flag.on", "visible": "ui.always",
      "on_click": { "action": "go" } }
  ] } }
}"#;

struct Fixture {
    ui: Ui,
    resolver: Resolver,
    world: World,
}

impl Fixture {
    fn new() -> Self {
        let mut ui = Ui::new(800.0, 600.0, 1.0);
        ui.register_action("go", ActionId(5));
        let resolver = Resolver::default();
        ui.reload_definition(
            &[DefSource {
                file: "main.json",
                text: DEFINITION,
            }],
            &resolver,
        )
        .expect("loads");
        Self {
            ui,
            resolver,
            world: World::default(),
        }
    }

    fn update(&mut self, l10n: &parva_l10n::Localization, province: u32) -> parva_ui::UpdateStats {
        let scope = Scope::new().with("province", province);
        let cx = UiContext {
            snapshot: &self.world,
            resolver: &self.resolver,
            l10n,
            scope: &scope,
        };
        let stats = self.ui.update_definition(&cx);
        settle(&mut self.ui, |_| {});
        stats
    }

    fn text(&self, id: &str) -> String {
        let node = self.ui.node_by_id(id).expect("node");
        self.ui.tree().text(node).expect("text").to_owned()
    }
}

#[test]
fn texts_are_formatted_from_messages_and_bindings() {
    let mut f = Fixture::new();
    let loc = l10n(false);
    f.world.write(COL_NAME, 3, 7);
    f.world.write(COL_DEV, 3, 1234);
    f.update(&loc, 3);
    assert_eq!(f.text("title"), "Province P7");
    assert_eq!(f.text("dev"), "Development 1,234");
    assert_eq!(f.text("static"), "No bindings here");
}

#[test]
fn an_unchanged_binding_is_not_evaluated_again() {
    let mut f = Fixture::new();
    let loc = l10n(false);
    f.world.write(COL_NAME, 3, 7);
    let first = f.update(&loc, 3);
    assert!(first.evaluated >= 3, "the first frame evaluates: {first:?}");
    let evals = f.resolver.evals.get();

    for _ in 0..5 {
        let stats = f.update(&loc, 3);
        assert_eq!(stats.evaluated, 0, "{stats:?}");
    }
    assert_eq!(f.resolver.evals.get(), evals, "no binding was asked again");
}

#[test]
fn a_write_to_another_row_leaves_a_row_level_binding_alone() {
    let mut f = Fixture::new();
    let loc = l10n(false);
    f.world.write(COL_NAME, 3, 7);
    f.world.write(COL_DEV, 3, 10);
    f.update(&loc, 3);
    let evals = f.resolver.evals.get();

    // Province 4 is not the selected one: the column version moved, the row's did not.
    f.world.write(COL_NAME, 4, 99);
    f.world.write(COL_DEV, 4, 99);
    let stats = f.update(&loc, 3);
    assert_eq!(stats.evaluated, 0);
    assert_eq!(f.resolver.evals.get(), evals);
    assert_eq!(f.text("title"), "Province P7");

    // The selected one is: exactly the bindings that read it run again.
    f.world.write(COL_DEV, 3, 11);
    let stats = f.update(&loc, 3);
    assert_eq!(stats.evaluated, 1, "{stats:?}");
    assert_eq!(f.text("dev"), "Development 11");
    assert_eq!(f.text("title"), "Province P7");
}

#[test]
fn selecting_another_row_re_evaluates_even_when_no_version_moved() {
    let mut f = Fixture::new();
    let loc = l10n(false);
    f.world.write(COL_NAME, 3, 7);
    f.world.write(COL_NAME, 4, 8);
    f.update(&loc, 3);
    assert_eq!(f.text("title"), "Province P7");
    let stats = f.update(&loc, 4);
    assert!(stats.evaluated >= 1);
    assert_eq!(f.text("title"), "Province P8");
}

#[test]
fn a_new_locale_formats_every_text_again_and_only_the_texts() {
    let mut f = Fixture::new();
    let mut loc = l10n(false);
    f.world.write(COL_DEV, 3, 1234);
    f.update(&loc, 3);
    assert_eq!(f.text("dev"), "Development 1,234");

    loc.set_requested(&[parva_l10n::Locale::parse("tr").expect("locale")]);
    let stats = f.update(&loc, 3);
    assert_eq!(f.text("dev"), "Gelişme 1.234", "Turkish grouping");
    // The title has no Turkish message: it falls back to English, and was formatted again.
    assert_eq!(f.text("title"), "Province P0");
    assert!(stats.evaluated >= 2, "{stats:?}");
    assert_eq!(f.update(&loc, 3).evaluated, 0);

    // Reloading the sources (a hot reload of the .ftl files) is a new version too.
    loc.clear_sources();
    loc.add_source(
        &parva_l10n::Locale::parse("en").expect("locale"),
        "base",
        "en.ftl",
        "province-title = Realm { $name }\nprovince-dev = Dev { $dev }\n",
    );
    f.update(&loc, 3);
    assert_eq!(f.text("title"), "Realm P0");
}

#[test]
fn visibility_and_enabled_state_follow_their_bindings() {
    let mut f = Fixture::new();
    let loc = l10n(false);
    f.update(&loc, 3);
    let go = f.ui.node_by_id("go").expect("button");
    // flag.on is false: the button is disabled and a click does nothing.
    click_node(&mut f.ui, go);
    assert!(f.ui.drain_def_events().is_empty());

    f.world.write(COL_FLAG, 0, 1);
    f.update(&loc, 3);
    click_node(&mut f.ui, go);
    assert_eq!(
        f.ui.drain_def_events(),
        vec![DefEvent::Action {
            action: ActionId(5),
            args: Vec::new()
        }]
    );
}

#[test]
fn a_localised_title_reaches_a_panel_and_the_node_stays_hidden_until_visible() {
    let text = r#"{ "screens": { "main": { "kind": "panel", "text": { "key": "hint-title" },
        "visible": "flag.on", "children": [] } } }"#;
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let resolver = Resolver::default();
    ui.reload_definition(
        &[DefSource {
            file: "a.json",
            text,
        }],
        &resolver,
    )
    .expect("loads");
    let world = World::default();
    let loc = l10n(false);
    let scope = Scope::new();
    let cx = UiContext {
        snapshot: &world,
        resolver: &resolver,
        l10n: &loc,
        scope: &scope,
    };
    ui.update_definition(&cx);
    settle(&mut ui, |_| {});
    let screen = ui.screen_node("main").expect("screen");
    assert!(!ui.tree().is_visible(screen));
    let title = ui.tree().child_at(screen, 0).expect("title node");
    assert_eq!(ui.tree().text(title), Some("Hint"));
}
