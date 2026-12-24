//! The UI content pipeline: UI definitions as layered content, binding expressions of the rule
//! language, translations, and the development reload.
//!
//! The CPU tests need nothing but the crate. The GPU tests (an offscreen render of a panel built
//! from content against one built by hand, the shader reload, a client run with reloads) skip
//! without an adapter and fail when `PARVA_REQUIRE_GPU=1`; the text pixels and the real font
//! metrics need a system font, and `PARVA_REQUIRE_FONTS=1` turns its absence into a failure.

mod common;

use std::time::Duration;

use common::{
    Fixed, Mark, Scratch, World, all_rects, busy_sim, env_is_one, rules, texts, tiny_map,
};
use parva_app::l10n::{MAX_FTL_FILE_BYTES, MAX_FTL_ISSUES, MAX_FTL_TOTAL_BYTES};
use parva_app::{
    App, AppConfig, AppError, DevWatchError, FrameCx, FtlLayer, FtlLayers, GameModule,
    OffscreenOptions, ShaderReload, ShaderTarget, UiContentCompiler, UiContentError, UiLayer,
    UiPipeline,
};
use parva_content::{MemorySource, Severity};
use parva_gfx::wgpu;
use parva_gfx::{
    Color, GfxError, Gpu, GpuConfig, OffscreenTarget, PassList, PassTarget, Resources,
};
use parva_host::{HostConfig, Mode, Speed};
use parva_l10n::{Locale, Localization};
use parva_platform::{InputEvent, Modifiers, PointerButton};
use parva_rules::ColumnRef as RuleColumn;
use parva_sim::Issuer;
use parva_text::TextSystem;
use parva_ui::style::px;
use parva_ui::taffy::{Size, Style};
use parva_ui::{
    ActionId, Button, ButtonSpec, DefEvent, Label, LabelSpec, MAX_DEF_FILE_BYTES, Panel, PanelSpec,
    ReadSpec, Scope, TextMeasure, Ui, UiEvent, UiRenderer,
};

// ---------------------------------------------------------------------------------------------
// Content under test
// ---------------------------------------------------------------------------------------------

const BASE_UI: &str = r#"{ "definitions": [
  { "kind": "ui_style", "id": "card", "data": { "width": 300, "height": 200 } },
  { "kind": "ui_binding", "id": "province_dev", "data": { "expr": "province.development" } },
  { "kind": "ui_binding", "id": "owner_stability", "data": { "expr": "province.owner.stability" } },
  { "kind": "ui_binding", "id": "is_big", "data": { "expr": "province.development > 10" } },
  { "kind": "ui_binding", "id": "selected_is_big", "data": { "expr": "ui.selected_province.development > 3" } },
  { "kind": "ui_binding", "id": "late", "data": { "expr": "year() > 1400" } },
  { "kind": "ui_screen", "id": "main", "data": {
      "kind": "panel", "class": "card", "text": "Province",
      "children": [
        { "kind": "label", "text": "Owner: Rome" },
        { "kind": "button", "text": "Raise tax", "on_click": { "action": "raise_tax" } }
      ] } }
] }"#;

const STATS_UI: &str = r#"{ "definitions": [
  { "kind": "ui_screen", "id": "stats", "data": {
      "kind": "panel", "text": { "key": "province-title" },
      "visible": "is_big",
      "children": [
        { "kind": "label", "text": { "key": "province-dev", "args": { "dev": "province_dev" } } },
        { "kind": "label", "text": { "key": "owner-stability", "args": { "value": "owner_stability" } } }
      ] } },
  { "kind": "ui_screen", "id": "side", "data": {
      "kind": "panel", "text": "Selected", "visible": "selected_is_big" } }
] }"#;

const MOD_UI: &str = r##"{ "definitions": [
  { "op": "patch", "kind": "ui_screen", "id": "main",
    "patch": { "children": { "$append": [ { "kind": "label", "text": "Added by the mod" } ] } } },
  { "op": "add", "kind": "ui_binding", "id": "mod_flag", "data": { "expr": "province.development > 0" } },
  { "op": "add", "kind": "ui_screen", "id": "extra",
    "data": { "kind": "panel", "text": "Mod panel", "visible": "mod_flag" } },
  { "op": "add", "kind": "ui_theme", "id": "mod_colors",
    "data": { "colors": { "mod_tint": "#ff8800" } } }
] }"##;

const EN_BASE: &str = "
province-title = Province details
province-dev = Development { $dev }
owner-stability = Stability { $value }
";

const EN_MOD: &str = "
province-title = Mod province details
";

fn base_layer() -> UiLayer {
    let mut files = MemorySource::new();
    files.insert_file("main.jsonc", BASE_UI).expect("path");
    files.insert_file("stats.jsonc", STATS_UI).expect("path");
    UiLayer::new("base", files)
}

fn mod_layer() -> UiLayer {
    let mut files = MemorySource::new();
    files
        .insert_file("layer.jsonc", r#"{ "namespace": "mod_a" }"#)
        .expect("path");
    files.insert_file("patch.jsonc", MOD_UI).expect("path");
    UiLayer::new("mod_a", files)
}

fn compiler() -> UiContentCompiler {
    UiContentCompiler::new(rules()).expect("the UI kinds register")
}

fn english() -> Localization {
    let en = Locale::parse("en").expect("locale");
    Localization::new(en, &[])
}

fn translations() -> FtlLayers {
    let mut base = MemorySource::new();
    base.insert_file("en/ui.ftl", EN_BASE).expect("path");
    let mut modded = MemorySource::new();
    modded.insert_file("en/ui.ftl", EN_MOD).expect("path");
    FtlLayers::new(vec![
        FtlLayer::new("base", base),
        FtlLayer::new("mod_a", modded),
    ])
}

fn new_ui() -> Ui {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    ui.register_action("raise_tax", ActionId(7));
    ui
}

fn measure_system() -> (Box<dyn TextMeasure>, bool) {
    let mut text = TextSystem::new();
    if text.fonts.family_count() > 0 {
        return (Box::new(text), true);
    }
    assert!(
        !env_is_one("PARVA_REQUIRE_FONTS"),
        "PARVA_REQUIRE_FONTS=1 but no font is installed"
    );
    (Box::new(Fixed), false)
}

fn gpu_or_skip(test: &str) -> Option<Gpu> {
    match Gpu::new(GpuConfig::default()) {
        Ok(gpu) => Some(gpu),
        Err(error) => {
            assert!(
                !env_is_one("PARVA_REQUIRE_GPU"),
                "PARVA_REQUIRE_GPU=1 but no adapter is available: {error}"
            );
            eprintln!("SKIP {test}: no GPU adapter ({error})");
            None
        }
    }
}

fn settle(ui: &mut Ui, measure: &mut dyn TextMeasure) {
    for _ in 0..3 {
        ui.layout(measure);
    }
}

// ---------------------------------------------------------------------------------------------
// Content becomes the tree a program builds by hand
// ---------------------------------------------------------------------------------------------

fn by_hand() -> Ui {
    let mut ui = new_ui();
    let root = ui.root();
    let tree = ui.tree_mut();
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
    ui
}

fn from_content() -> (Ui, UiPipeline<World>) {
    let mut ui = new_ui();
    let mut pipeline = UiPipeline::<World>::new(compiler(), vec![base_layer()]);
    let report = pipeline.reload_ui(&mut ui).expect("the content loads");
    assert_eq!(report.screens, 3);
    (ui, pipeline)
}

/// The `main` screen alone, for the comparison with the hand-built panel.
fn main_only() -> (Ui, UiPipeline<World>) {
    let mut files = MemorySource::new();
    files.insert_file("main.jsonc", BASE_UI).expect("path");
    let mut ui = new_ui();
    let mut pipeline = UiPipeline::<World>::new(compiler(), vec![UiLayer::new("base", files)]);
    pipeline.reload_ui(&mut ui).expect("the content loads");
    (ui, pipeline)
}

#[test]
fn a_panel_built_from_content_lays_out_like_one_built_by_hand() {
    let (mut measure, real_fonts) = measure_system();
    let mut hand = by_hand();
    settle(&mut hand, &mut *measure);
    let (mut built, _pipeline) = main_only();
    settle(&mut built, &mut *measure);

    assert_eq!(hand.tree().node_count(), built.tree().node_count());
    assert_eq!(all_rects(&hand), all_rects(&built));
    // Not a vacuous comparison: the panel has the size the style class gave it and shows its text.
    let screen = built.screen_node("main").expect("the main screen");
    let rect = built.rect(screen);
    assert_eq!((rect.w, rect.h), (300.0, 200.0));
    assert_eq!(texts(&hand), texts(&built));
    assert!(texts(&built).contains(&"Owner: Rome".to_owned()));
    eprintln!("layout compared with real fonts: {real_fonts}");
}

fn render(gpu: &Gpu, ui: &Ui, text: &mut TextSystem, size: (u32, u32)) -> Vec<u8> {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut resources = Resources::new();
    let mut renderer = UiRenderer::new(gpu, &mut resources, format).expect("renderer");
    let target = OffscreenTarget::new(gpu, "ui content", size.0, size.1, format).expect("target");
    resources.sync(gpu).expect("sync");
    renderer
        .prepare(gpu, &mut resources, ui, text)
        .expect("prepare");
    let mut passes = PassList::new("ui");
    passes.pass(
        "ui",
        PassTarget::Offscreen(&target),
        Some(Color::BLACK),
        |pass| {
            renderer.draw(pass);
        },
    );
    passes.submit(gpu, None).expect("submit");
    target.read_pixels(gpu).expect("pixels")
}

#[test]
fn a_panel_built_from_content_draws_the_same_pixels_as_one_built_by_hand() {
    let Some(gpu) = gpu_or_skip("a_panel_built_from_content_draws_the_same_pixels") else {
        return;
    };
    let mut text = TextSystem::new();
    let real_fonts = text.fonts.family_count() > 0;
    assert!(
        real_fonts || !env_is_one("PARVA_REQUIRE_FONTS"),
        "PARVA_REQUIRE_FONTS=1 but no font is installed"
    );
    let mut hand = by_hand();
    let (mut built, _pipeline) = main_only();
    for ui in [&mut hand, &mut built] {
        ui.resize(320.0, 220.0);
        if real_fonts {
            settle(ui, &mut text);
        } else {
            settle(ui, &mut Fixed);
        }
    }
    let size = (320, 220);
    let a = render(&gpu, &hand, &mut text, size);
    let b = render(&gpu, &built, &mut text, size);
    assert_eq!(a, b, "the two panels draw differently");
    // Something was drawn: not one flat colour.
    let first = &a[..4];
    assert!(a.as_chunks::<4>().0.iter().any(|pixel| pixel != first));
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn a_button_of_a_content_screen_reports_its_action() {
    let (mut ui, mut pipeline) = from_content();
    let world = World::new(pipeline.compiler().columns().clone());
    let l10n = english();
    let scope = Scope::new();
    pipeline.frame(&mut ui, &world, &l10n, &scope);
    settle(&mut ui, &mut Fixed);
    // The button is the last child of the panel body: find the node holding its text.
    let mut button = None;
    fn find(ui: &Ui, node: parva_ui::taffy::NodeId, out: &mut Option<parva_ui::taffy::NodeId>) {
        if ui.tree().text(node) == Some("Raise tax") {
            *out = Some(node);
        }
        for index in 0..ui.tree().child_count(node) {
            if let Some(child) = ui.tree().child_at(node, index) {
                find(ui, child, out);
            }
        }
    }
    find(&ui, ui.root(), &mut button);
    let rect = ui.rect(button.expect("the button"));
    let point = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
    ui.handle(&InputEvent::PointerMoved {
        x: point.0,
        y: point.1,
    });
    for pressed in [true, false] {
        ui.handle(&InputEvent::PointerButton {
            button: PointerButton::Left,
            pressed,
            x: point.0,
            y: point.1,
            modifiers: Modifiers::default(),
        });
    }
    let outcome = pipeline.frame(&mut ui, &world, &l10n, &scope);
    assert!(
        outcome.events.contains(&DefEvent::Action {
            action: ActionId(7),
            args: Vec::new()
        }),
        "{:?}",
        outcome.events
    );
}

// ---------------------------------------------------------------------------------------------
// Layers: a mod patches a panel and the new tree shows it
// ---------------------------------------------------------------------------------------------

#[test]
fn a_mod_layer_patches_a_panel_and_the_new_tree_shows_it() {
    let (mut plain, _) = from_content();
    settle(&mut plain, &mut Fixed);
    let before = texts(&plain);
    assert!(!before.contains(&"Added by the mod".to_owned()));
    assert!(plain.screen_node("mod_a:extra").is_none());

    let mut ui = new_ui();
    let mut pipeline = UiPipeline::<World>::new(compiler(), vec![base_layer(), mod_layer()]);
    pipeline.reload_ui(&mut ui).expect("base and mod load");
    settle(&mut ui, &mut Fixed);
    let after = texts(&ui);
    assert!(after.contains(&"Added by the mod".to_owned()), "{after:?}");
    assert!(after.contains(&"Mod panel".to_owned()), "{after:?}");
    assert!(ui.screen_node("mod_a:extra").is_some());
    assert!(
        ui.tree().node_count() > plain.tree().node_count(),
        "the patch and the new screen add nodes"
    );
    // The mod's theme token reached the UI.
    assert!(ui.theme().color("mod_tint").is_some());
    assert!(plain.theme().color("mod_tint").is_none());
    // The base screen is still there, patched in place, and its own text is untouched.
    assert!(after.contains(&"Owner: Rome".to_owned()));
    let content = pipeline.content().expect("loaded");
    // A bare name written in the mod resolved inside its namespace, and the runtime definition
    // carries the qualified one.
    assert!(
        content
            .definition_text()
            .contains(r#""visible":"mod_a:mod_flag""#),
        "{}",
        content.definition_text()
    );
    assert!(content.bindings().lookup("mod_a:mod_flag").is_some());
    assert_eq!(content.db().layers(), ["base", "mod_a"]);
    assert!(content.db().namespaces().contains(&"mod_a"));
}

#[test]
fn layer_order_decides_a_conflict_and_the_report_says_so() {
    // Two mods replace the same style; the later wins and the loader says so.
    let mut a = MemorySource::new();
    a.insert_file("layer.jsonc", r#"{ "namespace": "a" }"#)
        .expect("path");
    let mut b = MemorySource::new();
    b.insert_file("layer.jsonc", r#"{ "namespace": "b" }"#)
        .expect("path");
    let replace = |width: u32| {
        format!(
            r#"{{ "definitions": [ {{ "op": "replace", "kind": "ui_style", "id": "card", "data": {{ "width": {width}, "height": 200 }} }} ] }}"#
        )
    };
    a.insert_file("s.jsonc", replace(100)).expect("path");
    b.insert_file("s.jsonc", replace(222)).expect("path");
    let mut ui = new_ui();
    let mut pipeline = UiPipeline::<World>::new(
        compiler(),
        vec![base_layer(), UiLayer::new("a", a), UiLayer::new("b", b)],
    );
    pipeline.reload_ui(&mut ui).expect("loads");
    settle(&mut ui, &mut Fixed);
    let main = ui.screen_node("main").expect("main");
    assert_eq!(ui.rect(main).w, 222.0, "the later layer wins");
    let content = pipeline.content().expect("loaded");
    assert!(
        !content.conflicts().is_empty(),
        "the replacement is reported"
    );
    assert!(
        content
            .warnings()
            .iter()
            .any(|w| w.severity == Severity::Warning && w.code == "content.conflict"),
        "{:?}",
        content.warnings()
    );
}

// ---------------------------------------------------------------------------------------------
// Bindings: the read set comes from the compiler
// ---------------------------------------------------------------------------------------------

#[test]
fn the_read_set_of_a_binding_comes_from_the_compiled_expression() {
    let compiler = compiler();
    let content = compiler.build(&[base_layer()]).expect("builds");
    let set = content.bindings();
    let key = |table, column| {
        compiler
            .columns()
            .key(RuleColumn { table, column })
            .expect("a numbered column")
    };
    let reads = |name: &str| set.reads(set.lookup(name).expect("a binding")).to_vec();

    // A read straight through a scope is a row-level read of the row the UI scope selects.
    assert_eq!(
        reads("province_dev"),
        vec![ReadSpec::scoped(key("province", "development"), "province")]
    );
    // A relation followed lands on a row nobody can name ahead: a whole-column read.
    assert_eq!(
        reads("owner_stability"),
        vec![
            ReadSpec::scoped(key("province", "owner"), "province"),
            ReadSpec::column(key("country", "stability")),
        ]
    );
    // The client state is the `ui` table, row 0.
    let selected = reads("selected_is_big");
    assert_eq!(selected.len(), 2, "{selected:?}");
    assert_eq!(selected[0].column, key("ui", "selected_province"));
    assert_eq!(
        selected[1],
        ReadSpec::column(key("province", "development"))
    );
    // The date is one more column.
    assert_eq!(
        reads("late"),
        vec![ReadSpec::column(compiler.columns().clock())]
    );

    // Every column the compiler found is in the read set (and nothing else but the clock is).
    for name in set.names() {
        let id = set.lookup(name).expect("a binding");
        let program = set.program(id).expect("a program");
        let mut expected: Vec<_> = program
            .read_set()
            .iter()
            .map(|column| compiler.columns().key(*column).expect("numbered"))
            .collect();
        if program.uses_clock() {
            expected.push(compiler.columns().clock());
        }
        expected.sort();
        expected.dedup();
        let mut got: Vec<_> = set.reads(id).iter().map(|read| read.column).collect();
        got.sort();
        got.dedup();
        assert_eq!(got, expected, "binding `{name}`");
    }
}

fn stats_ui(layers: Vec<UiLayer>) -> (Ui, UiPipeline<World>, World, Localization) {
    let mut ui = new_ui();
    let mut pipeline =
        UiPipeline::<World>::new(compiler(), layers).with_translations(translations());
    pipeline.reload_ui(&mut ui).expect("the content loads");
    let mut l10n = english();
    pipeline
        .reload_l10n(&mut l10n)
        .expect("the translations load");
    let world = World::new(pipeline.compiler().columns().clone());
    (ui, pipeline, world, l10n)
}

#[test]
fn bindings_follow_the_data_and_only_what_they_read() {
    let (mut ui, mut pipeline, mut world, l10n) = stats_ui(vec![base_layer()]);
    world.set_number("province", "development", 3, 4);
    world.set_number("province", "development", 4, 4);
    world.set_number("country", "stability", 0, 2);
    world.set_owner(3, 0);
    let scope = Scope::new().with("province", 3).with("country", 0);

    let first = pipeline.frame(&mut ui, &world, &l10n, &scope);
    settle(&mut ui, &mut Fixed);
    assert!(first.stats.evaluated > 0);
    assert!(
        texts(&ui).iter().any(|t| t.starts_with("Development 4")),
        "{:?}",
        texts(&ui)
    );
    let stats_screen = ui.screen_node("stats").expect("stats");
    assert!(
        !ui.tree().is_visible(stats_screen),
        "development 4 is not big"
    );

    // Nothing changed: nothing evaluated.
    let idle = pipeline.frame(&mut ui, &world, &l10n, &scope);
    assert_eq!(idle.stats.evaluated, 0, "{:?}", idle.stats);

    // Another province changed: the bindings scoped to the selected one stay asleep. The one
    // that goes through the client's `ui` table reads a province it cannot name ahead, so it
    // reads the whole column and is the only one that runs.
    world.set_number("province", "development", 4, 99);
    let other = pipeline.frame(&mut ui, &world, &l10n, &scope);
    assert_eq!(other.stats.evaluated, 1, "{:?}", other.stats);

    // The selected province changed: its bindings run and the panel appears.
    world.set_number("province", "development", 3, 12);
    let hit = pipeline.frame(&mut ui, &world, &l10n, &scope);
    assert!(hit.stats.evaluated >= 2, "{:?}", hit.stats);
    settle(&mut ui, &mut Fixed);
    assert!(ui.tree().is_visible(stats_screen));
    assert!(texts(&ui).iter().any(|t| t.starts_with("Development 12")));

    // A relation followed: the owner's stability changes (a country the scope does not name).
    world.set_number("country", "stability", 0, 7);
    let followed = pipeline.frame(&mut ui, &world, &l10n, &scope);
    assert!(followed.stats.evaluated >= 1, "{:?}", followed.stats);
    assert!(
        texts(&ui).iter().any(|t| t.starts_with("Stability 7")),
        "{:?}",
        texts(&ui)
    );

    // The client state is a table too: selecting a province reaches the `side` panel.
    let side = ui.screen_node("side").expect("side");
    assert!(!ui.tree().is_visible(side));
    world.ui.set_row("selected_province", Some(3));
    let selected = pipeline.frame(&mut ui, &world, &l10n, &scope);
    assert!(selected.stats.evaluated >= 1, "{:?}", selected.stats);
    assert!(ui.tree().is_visible(side));

    // The date: nothing reads it here, so the clock never wakes these panels.
    let calm = pipeline.frame(&mut ui, &world, &l10n, &scope);
    assert_eq!(calm.stats.evaluated, 0);
}

#[test]
fn a_translation_reload_refreshes_the_text_of_the_bindings() {
    let (mut ui, mut pipeline, mut world, mut l10n) = stats_ui(vec![base_layer()]);
    world.set_number("province", "development", 3, 20);
    let scope = Scope::new().with("province", 3);
    pipeline.frame(&mut ui, &world, &l10n, &scope);
    settle(&mut ui, &mut Fixed);
    // The mod's translation layer replaced the base title.
    assert!(
        texts(&ui).contains(&"Mod province details".to_owned()),
        "{:?}",
        texts(&ui)
    );

    // Reloading the translations (same sources) bumps the version and the text is refreshed.
    let before = l10n.version();
    pipeline.reload_l10n(&mut l10n).expect("reload");
    assert!(l10n.version() > before);
    let outcome = pipeline.frame(&mut ui, &world, &l10n, &scope);
    assert!(
        outcome.stats.evaluated > 0,
        "texts depend on the localisation version"
    );
}

// ---------------------------------------------------------------------------------------------
// Broken definitions: positioned diagnostics, the old tree stays
// ---------------------------------------------------------------------------------------------

#[test]
fn a_broken_definition_is_a_positioned_diagnostic_and_the_old_tree_stays() {
    let scratch = Scratch::new("broken");
    scratch.write("base/main.jsonc", BASE_UI);
    scratch.write("base/stats.jsonc", STATS_UI);
    let layer = UiLayer::from_dir("base", scratch.path().join("base")).expect("a directory");
    let mut ui = new_ui();
    let mut pipeline = UiPipeline::<World>::new(compiler(), vec![layer]);
    pipeline.reload_ui(&mut ui).expect("the good content loads");
    settle(&mut ui, &mut Fixed);
    let nodes = ui.tree().node_count();
    let shown = texts(&ui);
    let text_before = pipeline
        .content()
        .expect("loaded")
        .definition_text()
        .to_owned();

    let expect_rejected =
        |pipeline: &mut UiPipeline<World>, ui: &mut Ui| -> Vec<parva_app::UiDiagnostic> {
            let error = pipeline
                .reload_ui(ui)
                .expect_err("the definition is rejected");
            let UiContentError::Diagnostics(list) = error else {
                panic!("expected diagnostics, got {error}");
            };
            assert!(!list.is_empty());
            // The old tree and the old definition are exactly as they were.
            assert_eq!(ui.tree().node_count(), nodes);
            assert_eq!(texts(ui), shown);
            assert_eq!(
                pipeline.content().expect("still loaded").definition_text(),
                text_before
            );
            list
        };

    // 1. A binding that does not exist: a content diagnostic at the field, file:line:column.
    scratch.write(
        "base/main.jsonc",
        &BASE_UI.replace(
            r#""kind": "panel", "class": "card", "text": "Province","#,
            r#""kind": "panel", "class": "card", "visible": "no_such_binding", "text": "Province","#,
        ),
    );
    let list = expect_rejected(&mut pipeline, &mut ui);
    let found = list
        .iter()
        .find(|d| d.message.contains("no_such_binding"))
        .unwrap_or_else(|| panic!("{list:?}"));
    assert_eq!(found.severity, Severity::Error);
    assert!(found.file.ends_with("main.jsonc"), "{found:?}");
    assert!(found.line >= 1 && found.column >= 1, "{found:?}");

    // 2. A widget kind nobody registered: found when the tree is built, shown where the screen
    //    was written, with the path inside it.
    scratch.write(
        "base/main.jsonc",
        &BASE_UI.replace(
            r#""kind": "label", "text": "Owner: Rome""#,
            r#""kind": "sparkline""#,
        ),
    );
    let list = expect_rejected(&mut pipeline, &mut ui);
    let found = list
        .iter()
        .find(|d| d.message.contains("sparkline"))
        .unwrap_or_else(|| panic!("{list:?}"));
    assert_eq!(found.code, "ui.definition");
    assert!(found.file.ends_with("main.jsonc"), "{found:?}");
    assert!(found.line >= 1, "{found:?}");
    assert!(found.message.contains("screens.main"), "{found:?}");

    // 3. An action nobody registered.
    scratch.write(
        "base/main.jsonc",
        &BASE_UI.replace("raise_tax", "unregistered_action"),
    );
    let list = expect_rejected(&mut pipeline, &mut ui);
    assert!(
        list.iter()
            .any(|d| d.message.contains("unregistered_action")),
        "{list:?}"
    );

    // 4. A syntax error: the line and column of the JSON parser.
    scratch.write("base/main.jsonc", "{ \"definitions\": [\n  { \"kind\": \"ui_screen\", \"id\": \"main\", \"data\": { \"kind\": } }\n] }");
    let list = expect_rejected(&mut pipeline, &mut ui);
    assert!(
        list.iter()
            .any(|d| d.file.ends_with("main.jsonc") && d.line == 2),
        "{list:?}"
    );

    // 5. A misspelt field is not ignored.
    scratch.write(
        "base/main.jsonc",
        &BASE_UI.replace(r#""text": "Province","#, r#""txt": "Province","#),
    );
    let list = expect_rejected(&mut pipeline, &mut ui);
    assert!(list.iter().any(|d| d.message.contains("txt")), "{list:?}");

    // 6. An expression the rule language rejects.
    scratch.write(
        "base/main.jsonc",
        &BASE_UI.replace("province.development\"", "province.nothing_here\""),
    );
    let list = expect_rejected(&mut pipeline, &mut ui);
    assert!(
        list.iter()
            .any(|d| d.code.starts_with("rules.") && d.line >= 1),
        "{list:?}"
    );
    assert_eq!(pipeline.stats().ui_failures, 6);

    // Fixed: the new definition replaces the old one.
    scratch.write(
        "base/main.jsonc",
        &BASE_UI.replace("Owner: Rome", "Owner: Venice"),
    );
    pipeline.reload_ui(&mut ui).expect("the fix loads");
    settle(&mut ui, &mut Fixed);
    assert!(texts(&ui).contains(&"Owner: Venice".to_owned()));
}

// ---------------------------------------------------------------------------------------------
// Untrusted input: ceilings on the read path
// ---------------------------------------------------------------------------------------------

#[test]
fn oversized_and_oversized_looking_ui_content_is_refused_not_loaded() {
    let (mut ui, _loaded) = from_content();
    settle(&mut ui, &mut Fixed);
    let nodes = ui.tree().node_count();

    // A file past `MAX_DEF_FILE_BYTES`: refused by the read, whatever it holds.
    let mut big = MemorySource::new();
    let padding = " ".repeat(parva_ui::MAX_DEF_FILE_BYTES + 1);
    big.insert_file("big.jsonc", format!("{{ \"definitions\": [] }}{padding}"))
        .expect("path");
    let error = compiler()
        .build(&[base_layer(), UiLayer::new("big", big)])
        .expect_err("a file over the ceiling");
    assert!(
        error
            .diagnostics()
            .iter()
            .any(|d| d.code == "content.limit"),
        "{error}"
    );

    // More nodes than a definition may have: found by `parva_ui`'s own ceiling, the old tree stays.
    let mut many = MemorySource::new();
    let children: Vec<&str> = vec![r#"{"kind":"label"}"#; parva_ui::MAX_DEF_NODES + 5];
    many.insert_file(
        "many.jsonc",
        format!(
            r#"{{ "definitions": [ {{ "kind": "ui_screen", "id": "huge", "data": {{ "kind": "panel", "children": [{}] }} }} ] }}"#,
            children.join(",")
        ),
    )
    .expect("path");
    let mut pipeline =
        UiPipeline::<World>::new(compiler(), vec![base_layer(), UiLayer::new("many", many)]);
    let error = pipeline.reload_ui(&mut ui).expect_err("too many nodes");
    assert!(
        error
            .to_string()
            .contains(&format!("more than {}", parva_ui::MAX_DEF_NODES)),
        "{error}"
    );
    assert_eq!(ui.tree().node_count(), nodes, "the old tree stays");

    // Nesting deeper than a definition may go.
    let mut deep = String::new();
    for _ in 0..(parva_ui::MAX_DEF_DEPTH + 10) {
        deep.push_str(r#"{"kind":"panel","children":["#);
    }
    deep.push_str(r#"{"kind":"label"}"#);
    for _ in 0..(parva_ui::MAX_DEF_DEPTH + 10) {
        deep.push_str("]}");
    }
    let mut nested = MemorySource::new();
    nested
        .insert_file(
            "deep.jsonc",
            format!(
                r#"{{ "definitions": [ {{ "kind": "ui_screen", "id": "deep", "data": {deep} }} ] }}"#
            ),
        )
        .expect("path");
    let mut pipeline =
        UiPipeline::<World>::new(compiler(), vec![base_layer(), UiLayer::new("deep", nested)]);
    assert!(pipeline.reload_ui(&mut ui).is_err());
    assert_eq!(ui.tree().node_count(), nodes, "the old tree stays");
}

#[test]
fn a_path_cannot_leave_a_ui_layer_and_links_are_refused() {
    let scratch = Scratch::new("links");
    scratch.write("ui/main.jsonc", BASE_UI);
    scratch.write("outside/secret.jsonc", r#"{ "definitions": [] }"#);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            scratch.path().join("outside/secret.jsonc"),
            scratch.path().join("ui/link.jsonc"),
        )
        .expect("a link");
        let layer = UiLayer::from_dir("base", scratch.path().join("ui")).expect("dir");
        let error = compiler().build(&[layer]).expect_err("the link is refused");
        assert!(
            error
                .diagnostics()
                .iter()
                .any(|d| d.code == "content.symlink"),
            "{error}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Translations
// ---------------------------------------------------------------------------------------------

#[test]
fn translations_load_in_layer_order_and_a_syntax_error_has_a_position() {
    let mut base = MemorySource::new();
    base.insert_file("en/a.ftl", "one = Base one\ntwo = Base two\n")
        .expect("path");
    base.insert_file("tr.ftl", "one = Taban bir\n")
        .expect("path");
    let mut top = MemorySource::new();
    top.insert_file(
        "en/a.ftl",
        "two = Mod two\nbroken = { $\nthree = Mod three\n",
    )
    .expect("path");
    let ftl = FtlLayers::new(vec![FtlLayer::new("base", base), FtlLayer::new("mod", top)]);
    let mut l10n = english();
    let load = ftl.load_into(&mut l10n).expect("loads");
    assert_eq!(load.files, 3);
    assert_eq!(l10n.format("one", &[]), "Base one");
    assert_eq!(l10n.format("two", &[]), "Mod two", "the later layer wins");
    assert_eq!(
        l10n.format("three", &[]),
        "Mod three",
        "the rest of a broken file loads"
    );
    let diagnostic = load.diagnostics.first().expect("a syntax diagnostic");
    assert_eq!(diagnostic.layer, "mod");
    assert_eq!(diagnostic.path, "en/a.ftl");
    assert_eq!(diagnostic.line, 2);

    // Turkish is a separate locale of the same layer.
    let tr = Locale::parse("tr").expect("locale");
    let mut turkish = Localization::new(Locale::parse("en").expect("locale"), &[tr]);
    ftl.load_into(&mut turkish).expect("loads");
    assert_eq!(turkish.format("one", &[]), "Taban bir");
    assert_eq!(turkish.format("two", &[]), "Mod two");
}

/// The path of a start and of a hot reload: a file that nests past the ceiling of
/// `parva_l10n` is a diagnostic, and the load goes on without it.
#[test]
fn a_translation_file_nested_too_deeply_is_reported_and_skipped() {
    let mut base = MemorySource::new();
    base.insert_file("en/a.ftl", "one = Base one\n")
        .expect("path");
    let mut l10n = english();
    FtlLayers::new(vec![FtlLayer::new("base", base.clone())])
        .load_into(&mut l10n)
        .expect("loads");
    let version = l10n.version();

    let mut top = MemorySource::new();
    let deep = format!("one = Mod one\ntwo = {}\n", "{".repeat(20));
    top.insert_file("en/deep.ftl", deep).expect("path");
    top.insert_file("en/fine.ftl", "three = Mod three\n")
        .expect("path");
    let load = FtlLayers::new(vec![FtlLayer::new("base", base), FtlLayer::new("mod", top)])
        .load_into(&mut l10n)
        .expect("loads");
    assert!(l10n.version() > version);
    assert_eq!(l10n.format("one", &[]), "Base one");
    assert_eq!(l10n.format("three", &[]), "Mod three");
    let [diagnostic] = &load.diagnostics[..] else {
        panic!("{:?}", load.diagnostics);
    };
    assert_eq!(
        (diagnostic.layer.as_str(), diagnostic.path.as_str()),
        ("mod", "en/deep.ftl")
    );
    assert_eq!(diagnostic.line, 2);
    assert!(diagnostic.message.contains("nested"), "{diagnostic}");
}

#[test]
fn translations_over_a_ceiling_are_refused_and_the_old_messages_stay() {
    let mut good = MemorySource::new();
    good.insert_file("en/a.ftl", "hello = Hello\n")
        .expect("path");
    let mut l10n = english();
    FtlLayers::new(vec![FtlLayer::new("base", good.clone())])
        .load_into(&mut l10n)
        .expect("loads");
    assert_eq!(l10n.format("hello", &[]), "Hello");
    let version = l10n.version();

    // A file past the size ceiling.
    let mut huge = MemorySource::new();
    huge.insert_file("en/big.ftl", "x".repeat(MAX_FTL_FILE_BYTES as usize + 1))
        .expect("path");
    let issues = FtlLayers::new(vec![
        FtlLayer::new("base", good.clone()),
        FtlLayer::new("big", huge),
    ])
    .load_into(&mut l10n)
    .expect_err("refused");
    assert!(
        issues.iter().any(|i| i.severity == Severity::Error),
        "{issues:?}"
    );
    assert_eq!(l10n.format("hello", &[]), "Hello");
    assert_eq!(l10n.version(), version, "nothing was touched");

    // A file that is not UTF-8.
    let mut bad = MemorySource::new();
    bad.insert_file("en/bad.ftl", vec![0xff_u8, 0xfe, 0x41])
        .expect("path");
    let issues = FtlLayers::new(vec![FtlLayer::new("bad", bad)])
        .load_into(&mut l10n)
        .expect_err("refused");
    assert!(
        issues.iter().any(|i| i.message.contains("UTF-8")),
        "{issues:?}"
    );
    assert_eq!(l10n.format("hello", &[]), "Hello");

    // Too deep.
    let mut deep = MemorySource::new();
    deep.insert_file("en/a/b/c/d/e/f/g.ftl", "x = 1\n")
        .expect("path");
    let issues = FtlLayers::new(vec![FtlLayer::new("deep", deep)])
        .load_into(&mut l10n)
        .expect_err("refused");
    assert!(
        issues.iter().any(|i| i.message.contains("deep")),
        "{issues:?}"
    );

    // A directory that is not a locale tag only warns.
    let mut stray = MemorySource::new();
    stray
        .insert_file("not a locale/a.ftl", "x = 1\n")
        .expect("path");
    stray.insert_file("en/a.ftl", "hello = Hi\n").expect("path");
    let load = FtlLayers::new(vec![FtlLayer::new("stray", stray)])
        .load_into(&mut l10n)
        .expect("a warning is not a refusal");
    assert!(load.issues.iter().all(|i| i.severity == Severity::Warning));
    assert_eq!(l10n.format("hello", &[]), "Hi");
}

#[test]
fn an_error_after_the_issue_list_is_full_still_refuses_the_translations() {
    let mut good = MemorySource::new();
    good.insert_file("en/a.ftl", "hello = Hello\n")
        .expect("path");
    let mut l10n = english();
    FtlLayers::new(vec![FtlLayer::new("base", good.clone())])
        .load_into(&mut l10n)
        .expect("loads");
    let version = l10n.version();

    // More warnings than are kept (`_` sorts before `t`), then a file over the ceiling.
    let mut noisy = MemorySource::new();
    for index in 0..MAX_FTL_ISSUES + 5 {
        noisy
            .insert_file(&format!("_{index:03}.ftl"), "x = 1\n")
            .expect("path");
    }
    noisy
        .insert_file("tr.ftl", "x".repeat(MAX_FTL_FILE_BYTES as usize + 1))
        .expect("path");
    let layers = FtlLayers::new(vec![
        FtlLayer::new("base", good),
        FtlLayer::new("noisy", noisy),
    ]);

    let read = layers.read();
    let warnings = read
        .issues
        .iter()
        .filter(|issue| issue.severity == Severity::Warning && !issue.path.is_empty())
        .count();
    assert_eq!(warnings, MAX_FTL_ISSUES, "{:?}", read.issues);
    assert!(read.has_errors(), "{:?}", read.issues);
    assert!(
        read.issues
            .iter()
            .any(|issue| issue.severity == Severity::Error && issue.path == "tr.ftl"),
        "{:?}",
        read.issues
    );

    layers.load_into(&mut l10n).expect_err("refused");
    assert_eq!(l10n.format("hello", &[]), "Hello");
    assert_eq!(l10n.version(), version, "nothing was touched");
}

#[test]
fn translations_of_exactly_the_total_ceiling_load_and_one_more_file_is_refused() {
    let full = "#".repeat(MAX_FTL_FILE_BYTES as usize);
    let mut base = MemorySource::new();
    for index in 0..MAX_FTL_TOTAL_BYTES / MAX_FTL_FILE_BYTES {
        base.insert_file(&format!("en/{index:02}.ftl"), full.as_str())
            .expect("path");
    }
    let base = FtlLayer::new("base", base);

    let read = FtlLayers::new(vec![base.clone()]).read();
    assert_eq!(read.bytes, MAX_FTL_TOTAL_BYTES);
    assert!(!read.has_errors(), "{:?}", read.issues);

    let mut extra = MemorySource::new();
    extra.insert_file("en/a.ftl", "x = 1\n").expect("path");
    let read = FtlLayers::new(vec![base, FtlLayer::new("extra", extra)]).read();
    assert!(read.has_errors());
    assert!(
        read.issues
            .iter()
            .any(|issue| issue.layer == "extra" && issue.message.contains("bytes together")),
        "{:?}",
        read.issues
    );
}

#[test]
fn an_assembled_definition_over_the_ceiling_points_at_the_largest_screen() {
    // Each file is within the per-file ceiling; the three together are not one definition.
    let mut files = MemorySource::new();
    for (id, size) in [("one", 700_000), ("two", 900_000), ("three", 700_000)] {
        assert!(size < MAX_DEF_FILE_BYTES);
        let text = format!(
            r#"{{ "definitions": [
  {{ "kind": "ui_screen", "id": "{id}", "data": {{ "kind": "label", "text": "{}" }} }}
] }}"#,
            "x".repeat(size)
        );
        files
            .insert_file(&format!("{id}.jsonc"), text)
            .expect("path");
    }
    let error = compiler()
        .build(&[UiLayer::new("base", files)])
        .expect_err("refused");
    let [diagnostic] = error.diagnostics() else {
        panic!("one diagnostic expected: {:?}", error.diagnostics().len());
    };
    assert_eq!(diagnostic.code, "ui.definition");
    assert_eq!(diagnostic.severity, Severity::Error);
    assert!(
        diagnostic.file.ends_with("two.jsonc"),
        "{}",
        diagnostic.file
    );
    assert!(diagnostic.line >= 1 && diagnostic.column >= 1);
    assert!(
        diagnostic.message.contains("`two`"),
        "{}",
        diagnostic.message
    );
}

#[test]
fn text_keys_without_a_translation_are_reported_where_the_screen_is_written() {
    let (_ui, pipeline, _world, mut l10n) = stats_ui(vec![base_layer()]);
    assert!(pipeline.missing_text_keys(&l10n).is_empty());
    let empty = english();
    let missing = pipeline.missing_text_keys(&empty);
    let keys: Vec<&str> = missing.iter().map(|d| d.message.as_str()).collect();
    assert!(keys.iter().any(|m| m.contains("province-dev")), "{keys:?}");
    assert!(missing.iter().all(|d| d.severity == Severity::Warning));
    assert!(
        missing
            .iter()
            .all(|d| d.file.ends_with("stats.jsonc") && d.line >= 1),
        "{missing:?}"
    );
    l10n.clear_sources();
    assert!(!pipeline.missing_text_keys(&l10n).is_empty());
}

// ---------------------------------------------------------------------------------------------
// Development reload
// ---------------------------------------------------------------------------------------------

#[test]
fn release_mode_starts_no_watcher() {
    let scratch = Scratch::new("release");
    scratch.write("ui/main.jsonc", BASE_UI);
    let layer = UiLayer::from_dir("base", scratch.path().join("ui")).expect("dir");
    let mut pipeline = UiPipeline::<World>::new(compiler(), vec![layer]);

    // Asking for the tools in release mode is a refusal, not a quiet no-op.
    assert!(matches!(
        pipeline.start_watching(Mode::Release, true, Duration::from_millis(10)),
        Err(DevWatchError::Mode(_))
    ));
    assert!(matches!(
        pipeline.watch_manually(Mode::Release, true),
        Err(DevWatchError::Mode(_))
    ));
    assert!(!pipeline.is_watching());
    // Not asking starts nothing, in either mode.
    assert!(
        !pipeline
            .start_watching(Mode::Release, false, Duration::from_millis(10))
            .expect("fine")
    );
    assert!(
        !pipeline
            .start_watching(Mode::Dev, false, Duration::from_millis(10))
            .expect("fine")
    );
    assert!(!pipeline.is_watching());

    // The engine configuration says the same: `dev.hot_reload` is off by default.
    let config = parva_host::EngineConfig::default();
    assert!(!config.dev.hot_reload);
    assert!(
        !pipeline
            .start_watching_with(&config, Duration::from_millis(10))
            .expect("fine")
    );
    let mut release = config.clone();
    release.mode = Mode::Release;
    release.dev.hot_reload = true;
    assert!(
        pipeline
            .start_watching_with(&release, Duration::from_millis(10))
            .is_err()
    );
    assert!(
        ShaderReload::manual(
            Mode::Release,
            true,
            vec![(ShaderTarget::Map, scratch.path().join("m.wgsl"))]
        )
        .is_err()
    );
    assert!(
        ShaderReload::manual(Mode::Release, false, Vec::new())
            .expect("fine")
            .is_none()
    );
}

#[test]
fn a_watcher_reloads_the_definition_and_the_translations_and_survives_a_broken_save() {
    let scratch = Scratch::new("watch");
    scratch.write("ui/main.jsonc", BASE_UI);
    scratch.write("ui/stats.jsonc", STATS_UI);
    scratch.write("l10n/en/ui.ftl", EN_BASE);
    let layer = UiLayer::from_dir("base", scratch.path().join("ui")).expect("dir");
    let ftl = FtlLayers::new(vec![
        FtlLayer::from_dir("base", scratch.path().join("l10n")).expect("dir"),
    ]);
    let mut ui = new_ui();
    let mut pipeline = UiPipeline::<World>::new(compiler(), vec![layer]).with_translations(ftl);
    let mut l10n = english();
    pipeline.reload_ui(&mut ui).expect("loads");
    pipeline.reload_l10n(&mut l10n).expect("loads");
    assert!(pipeline.watch_manually(Mode::Dev, true).expect("a watcher"));
    assert!(pipeline.is_watching());
    let loads = pipeline.stats().ui_loads;

    // Nothing changed: nothing happens (the first poll only records the starting state).
    for _ in 0..3 {
        let round = pipeline.poll_dev(&mut ui, &mut l10n);
        assert!(round.ui.is_none() && round.l10n.is_none());
    }

    // Poll until the watcher reports (a file is reported once it has rested for one pass).
    let poll_until = |pipeline: &mut UiPipeline<World>, ui: &mut Ui, l10n: &mut Localization| {
        for _ in 0..6 {
            let round = pipeline.poll_dev(ui, l10n);
            if round.ui.is_some() || round.l10n.is_some() {
                return round;
            }
        }
        panic!("the watcher reported nothing");
    };

    // A UI edit.
    scratch.write(
        "ui/main.jsonc",
        &BASE_UI.replace("Owner: Rome", "Owner: Genoa"),
    );
    let round = poll_until(&mut pipeline, &mut ui, &mut l10n);
    assert!(round.ui.expect("the UI reloaded").is_ok());
    assert!(round.l10n.is_none(), "no translation changed");
    settle(&mut ui, &mut Fixed);
    assert!(texts(&ui).contains(&"Owner: Genoa".to_owned()));
    assert_eq!(pipeline.stats().ui_loads, loads + 1);

    // A translation edit.
    scratch.write(
        "l10n/en/ui.ftl",
        &format!("{EN_BASE}extra = Extra message\n"),
    );
    let round = poll_until(&mut pipeline, &mut ui, &mut l10n);
    assert!(round.l10n.expect("translations reloaded").is_ok());
    assert!(round.ui.is_none());
    assert_eq!(l10n.format("extra", &[]), "Extra message");

    // A broken save: reported, the old tree stays; the watcher keeps going.
    let nodes = ui.tree().node_count();
    scratch.write("ui/main.jsonc", "{ \"definitions\": [ nonsense ] }");
    let round = poll_until(&mut pipeline, &mut ui, &mut l10n);
    assert!(round.ui.expect("a UI round").is_err());
    assert_eq!(ui.tree().node_count(), nodes);
    assert!(texts(&ui).contains(&"Owner: Genoa".to_owned()));

    // The fix is picked up.
    scratch.write(
        "ui/main.jsonc",
        &BASE_UI.replace("Owner: Rome", "Owner: Pisa"),
    );
    let round = poll_until(&mut pipeline, &mut ui, &mut l10n);
    assert!(round.ui.expect("a UI round").is_ok());
    settle(&mut ui, &mut Fixed);
    assert!(texts(&ui).contains(&"Owner: Pisa".to_owned()));
}

#[test]
fn a_watcher_thread_reports_changes_too() {
    let scratch = Scratch::new("thread");
    scratch.write("ui/main.jsonc", BASE_UI);
    let layer = UiLayer::from_dir("base", scratch.path().join("ui")).expect("dir");
    let mut ui = new_ui();
    let mut pipeline = UiPipeline::<World>::new(compiler(), vec![layer]);
    let mut l10n = english();
    pipeline.reload_ui(&mut ui).expect("loads");
    assert!(
        pipeline
            .start_watching(Mode::Dev, true, Duration::from_millis(20))
            .expect("a watcher thread")
    );
    std::thread::sleep(Duration::from_millis(120));
    scratch.write(
        "ui/main.jsonc",
        &BASE_UI.replace("Owner: Rome", "Owner: Milan"),
    );
    let mut reloaded = false;
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(30));
        if pipeline.poll_dev(&mut ui, &mut l10n).ui.is_some() {
            reloaded = true;
            break;
        }
    }
    assert!(reloaded, "the watcher thread never reported the edit");
    settle(&mut ui, &mut Fixed);
    assert!(texts(&ui).contains(&"Owner: Milan".to_owned()));
}

// ---------------------------------------------------------------------------------------------
// Shader reload
// ---------------------------------------------------------------------------------------------

const QUAD_WGSL: &str = include_str!("../../parva_gfx/src/shaders/quad.wgsl");
const MAP_WGSL: &str = include_str!("../../parva_map_render/src/shaders/map.wgsl");

#[test]
fn a_shader_is_reloaded_or_refused_and_the_old_one_keeps_drawing() {
    let Some(gpu) = gpu_or_skip("a_shader_is_reloaded_or_refused") else {
        return;
    };
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut resources = Resources::new();
    let mut renderer = UiRenderer::new(&gpu, &mut resources, format).expect("a UI renderer");
    // The same text reloads; a text that does not compile is refused with the renderer's reason.
    ShaderReload::apply(
        ShaderTarget::Quad,
        QUAD_WGSL,
        &gpu,
        Some(&mut renderer),
        None,
    )
    .expect("the original text reloads");
    let error = ShaderReload::apply(
        ShaderTarget::Quad,
        "fn broken( {",
        &gpu,
        Some(&mut renderer),
        None,
    )
    .expect_err("garbage is refused");
    assert!(!error.is_empty());
    // A target whose renderer was not given is refused with that reason.
    let error = ShaderReload::apply(ShaderTarget::Quad, QUAD_WGSL, &gpu, None, None)
        .expect_err("no UI renderer");
    assert!(error.contains("UI renderer"), "{error}");
    let error = ShaderReload::apply(ShaderTarget::Map, MAP_WGSL, &gpu, None, None)
        .expect_err("no renderer");
    assert!(error.contains("map renderer"), "{error}");

    // The map's renderer, driven by the watcher: edit the file, tick, the shader is swapped.
    let scratch = Scratch::new("shader");
    scratch.write("map.wgsl", MAP_WGSL);
    let path = scratch.path().join("map.wgsl");
    let mut renderer = parva_map_render::MapRenderer::new(
        tiny_map(),
        parva_map_render::MapTheme::default(),
        format,
    )
    .expect("a map renderer");
    let mut reload = ShaderReload::manual(Mode::Dev, true, vec![(ShaderTarget::Map, path.clone())])
        .expect("a watcher")
        .expect("enabled");
    assert!(reload.tick(&gpu, None, Some(&mut renderer)).is_empty());
    let swapped = MAP_WGSL.replacen("return color;", "return vec4<f32>(color.bgr, color.a);", 1);
    assert_ne!(swapped, MAP_WGSL, "the return line moved; update this test");
    scratch.write("map.wgsl", &swapped);
    let mut outcome = Vec::new();
    for _ in 0..4 {
        outcome = reload.tick(&gpu, None, Some(&mut renderer));
        if !outcome.is_empty() {
            break;
        }
    }
    assert_eq!(outcome.len(), 1);
    assert_eq!(outcome[0].target, ShaderTarget::Map);
    assert_eq!(outcome[0].result, Ok(()));

    // A broken save is refused and reported; the renderer still has the last good shader.
    scratch.write("map.wgsl", "fn main( { not wgsl");
    let mut outcome = Vec::new();
    for _ in 0..4 {
        outcome = reload.tick(&gpu, None, Some(&mut renderer));
        if !outcome.is_empty() {
            break;
        }
    }
    assert_eq!(outcome.len(), 1);
    assert!(outcome[0].result.is_err(), "{:?}", outcome[0].result);
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

/// The quad shader with the fill colour's red and blue swapped.
fn swapped_quad_shader() -> String {
    let swapped = QUAD_WGSL.replace(
        "let fill = vec4<f32>(in.color.rgb * in.color.a, in.color.a);",
        "let fill = vec4<f32>(in.color.bgr * in.color.a, in.color.a);",
    );
    assert_ne!(swapped, QUAD_WGSL, "the fill line moved; update this test");
    swapped
}

#[test]
fn a_reloaded_quad_shader_draws_the_next_frame_and_a_broken_one_changes_nothing() {
    let Some(gpu) = gpu_or_skip("a_reloaded_quad_shader_draws_the_next_frame") else {
        return;
    };
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let size = (320, 220);
    let mut text = TextSystem::new();
    let mut ui = by_hand();
    ui.resize(size.0 as f32, size.1 as f32);
    settle(&mut ui, &mut Fixed);
    let mut resources = Resources::new();
    let mut renderer = UiRenderer::new(&gpu, &mut resources, format).expect("a UI renderer");
    let target = OffscreenTarget::new(&gpu, "quad reload", size.0, size.1, format).expect("target");
    let mut frame = |renderer: &mut UiRenderer, resources: &mut Resources| {
        resources.sync(&gpu).expect("sync");
        renderer
            .prepare(&gpu, resources, &ui, &mut text)
            .expect("prepare");
        let mut passes = PassList::new("ui");
        passes.pass(
            "ui",
            PassTarget::Offscreen(&target),
            Some(Color::BLACK),
            |pass| renderer.draw(pass),
        );
        passes.submit(&gpu, None).expect("submit");
        target.read_pixels(&gpu).expect("pixels")
    };
    let before = frame(&mut renderer, &mut resources);

    // A shader that does not compile, and one without its entry point: refused, and the next
    // frame is the old picture.
    for broken in [
        "fn main( { not wgsl".to_owned(),
        swapped_quad_shader().replace("fn fs_quad(", "fn fs_quad_renamed("),
    ] {
        assert!(
            ShaderReload::apply(ShaderTarget::Quad, &broken, &gpu, Some(&mut renderer), None)
                .is_err()
        );
        assert_eq!(frame(&mut renderer, &mut resources), before);
    }

    // A good text is in effect on the next frame.
    ShaderReload::apply(
        ShaderTarget::Quad,
        &swapped_quad_shader(),
        &gpu,
        Some(&mut renderer),
        None,
    )
    .expect("the swapped shader reloads");
    let after = frame(&mut renderer, &mut resources);
    assert_ne!(before, after, "the new shader never drew");

    // The original text restores the first picture.
    ShaderReload::apply(
        ShaderTarget::Quad,
        QUAD_WGSL,
        &gpu,
        Some(&mut renderer),
        None,
    )
    .expect("the original reloads");
    assert_eq!(frame(&mut renderer, &mut resources), before);
    assert_eq!(
        gpu.uncaptured_error_count(),
        0,
        "{:?}",
        gpu.last_uncaptured_error()
    );
}

#[test]
fn a_quad_shader_file_edit_reloads_in_the_client_loop() {
    let scratch = Scratch::new("loop_quad");
    scratch.write("quad.wgsl", QUAD_WGSL);
    let path = scratch.path().join("quad.wgsl");
    let watch = || {
        ShaderReload::manual(Mode::Dev, true, vec![(ShaderTarget::Quad, path.clone())])
            .expect("a watcher")
            .expect("enabled")
    };
    let Some(plain) = run_game(Game::new(false, None), Some(watch())) else {
        return;
    };
    let Some(edited) = run_game(
        Game::new(false, Some((path.clone(), swapped_quad_shader()))),
        Some(watch()),
    ) else {
        return;
    };
    assert_eq!(edited.gpu_errors.0, 0, "{:?}", edited.gpu_errors);
    assert_ne!(
        plain.pixels, edited.pixels,
        "the UI never drew with the new shader"
    );
    let (plain_seen, edited_seen) = (
        plain.module.seen.expect("final"),
        edited.module.seen.expect("final"),
    );
    assert_eq!(
        plain_seen.hash, edited_seen.hash,
        "a shader reload moved the world hash"
    );

    let Some(broken) = run_game(
        Game::new(false, Some((path.clone(), "fn nope( {".to_owned()))),
        Some(watch()),
    ) else {
        return;
    };
    assert_eq!(broken.gpu_errors.0, 0, "{:?}", broken.gpu_errors);
    assert_eq!(
        broken.pixels, plain.pixels,
        "the last good shader keeps drawing"
    );
}

// ---------------------------------------------------------------------------------------------
// A client run: reloads leave the simulation alone
// ---------------------------------------------------------------------------------------------

const FINAL_TICK: u64 = 40;

/// What the simulation holds at the end of a client run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    tick: u64,
    hash: u64,
    /// Restarts of the session before the run ended.
    restarts: u64,
    /// Commands the simulation accepted: logged and waiting.
    commands: usize,
}

/// A game with a UI from content. It runs the simulation one tick per frame to `FINAL_TICK` and
/// notes what the simulation ends with; with `reload` it also rebuilds the UI definition and the
/// translations on several frames while ticks are still to come, with `meddle` it sends one
/// command (the control: what a reload that reached the simulation would look like), and with
/// `shader` it rewrites a shader file on the way.
struct Game {
    pipeline: UiPipeline<World>,
    l10n: Localization,
    world: World,
    scope: Scope,
    reload: bool,
    meddle: bool,
    shader: Option<(std::path::PathBuf, String)>,
    ui_loads: u64,
    /// The published tick at each reload.
    reload_ticks: Vec<u64>,
    l10n_loads: u64,
    events: Vec<UiEvent>,
    seen: Option<Seen>,
}

impl Game {
    fn new(reload: bool, shader: Option<(std::path::PathBuf, String)>) -> Game {
        let pipeline = UiPipeline::<World>::new(compiler(), vec![base_layer(), mod_layer()])
            .with_translations(translations());
        let world = World::new(pipeline.compiler().columns().clone());
        Game {
            pipeline,
            l10n: english(),
            world,
            scope: Scope::new().with("province", 3),
            reload,
            meddle: false,
            shader,
            ui_loads: 0,
            reload_ticks: Vec::new(),
            l10n_loads: 0,
            events: Vec::new(),
            seen: None,
        }
    }
}

impl GameModule for Game {
    fn build(&mut self, cx: &mut FrameCx<'_>) -> Result<(), AppError> {
        cx.ui.register_action("raise_tax", ActionId(7));
        self.pipeline
            .reload_ui(cx.ui)
            .map_err(|error| AppError::Module(error.to_string()))?;
        self.pipeline
            .reload_l10n(&mut self.l10n)
            .map_err(|issues| AppError::Module(format!("{issues:?}")))?;
        Ok(())
    }

    fn update(&mut self, cx: &mut FrameCx<'_>) {
        if cx.frame < FINAL_TICK {
            cx.host.step(1).expect("the session runs");
        }
        if self.meddle && cx.frame == 5 {
            cx.host
                .view()
                .submit(Issuer(1), 1, Mark)
                .expect("the command is accepted");
        }
        if self.reload && matches!(cx.frame, 3 | 5 | 8 | 13) {
            self.reload_ticks.push(cx.host.latest().tick);
            self.pipeline.reload_ui(cx.ui).expect("a UI reload");
            self.pipeline
                .reload_l10n(&mut self.l10n)
                .expect("a translation reload");
            self.ui_loads += 1;
            self.l10n_loads += 1;
        }
        if let (Some((path, text)), 4) = (&self.shader, cx.frame) {
            std::fs::write(path, text).expect("a shader file");
        }
        let outcome = self
            .pipeline
            .frame(cx.ui, &self.world, &self.l10n, &self.scope);
        let _ = outcome.events;
        // Some frames past the last step, so that ticks nobody here asked for would show.
        if cx.host.latest().tick >= FINAL_TICK && cx.frame >= FINAL_TICK + 10 {
            let restarts = cx.host.generation();
            // Stopping the session hands over every accepted command, so none is missed.
            let seen = cx.host.swap(|sim| Seen {
                tick: sim.tick(),
                hash: sim.world().hash(),
                restarts,
                commands: sim.command_log().len() + sim.pending_commands(),
            });
            self.seen = Some(seen.expect("the session restarts"));
            cx.request_exit();
        }
    }

    fn ui_event(&mut self, _cx: &mut FrameCx<'_>, event: UiEvent) {
        self.events.push(event);
    }

    fn map_clicked(&mut self, _cx: &mut FrameCx<'_>, _province: Option<parva_map::ProvinceId>) {}
}

fn run_game(
    game: Game,
    shader_reload: Option<ShaderReload>,
) -> Option<parva_app::OffscreenOutcome<Game>> {
    let config = AppConfig {
        host: HostConfig {
            speed: Speed::Paused,
            ..HostConfig::default()
        },
        ..AppConfig::default()
    };
    let mut app = App::new(config, tiny_map(), busy_sim(), game);
    if let Some(reload) = shader_reload {
        app = app.with_shader_reload(reload);
    }
    let options = OffscreenOptions {
        size: (160, 96),
        scale: 1.0,
        frames: 600,
        frame_interval: Duration::from_millis(2),
        capture: true,
    };
    match app.run_offscreen(&options) {
        Ok(outcome) => Some(outcome),
        Err(AppError::Gfx(GfxError::NoAdapter(why))) => {
            assert!(
                !env_is_one("PARVA_REQUIRE_GPU"),
                "PARVA_REQUIRE_GPU=1 but no adapter is available: {why}"
            );
            eprintln!("SKIP: no GPU adapter ({why})");
            None
        }
        Err(other) => panic!("the offscreen run failed: {other}"),
    }
}

#[test]
fn reloading_the_ui_and_the_translations_does_not_change_the_final_world_hash() {
    let Some(plain) = run_game(Game::new(false, None), None) else {
        return;
    };
    let Some(reloaded) = run_game(Game::new(true, None), None) else {
        return;
    };
    let plain_seen = plain
        .module
        .seen
        .expect("the plain run reached the final tick");
    let reloaded_seen = reloaded
        .module
        .seen
        .expect("the reloading run reached the final tick");
    assert_eq!(plain_seen.tick, FINAL_TICK);
    assert_eq!(reloaded_seen.tick, FINAL_TICK);
    assert_eq!(
        plain_seen.hash, reloaded_seen.hash,
        "a UI reload moved the world hash"
    );
    assert_eq!(plain_seen.commands, 0);
    assert_eq!(
        reloaded_seen.commands, plain_seen.commands,
        "a UI reload reached the command log"
    );
    // The session was never restarted by a reload, and the reloads really happened, each with
    // ticks still to run after it.
    assert_eq!(plain_seen.restarts, 0);
    assert_eq!(reloaded_seen.restarts, 0);
    assert_eq!(reloaded.module.reload_ticks.len(), 4);
    assert!(
        reloaded
            .module
            .reload_ticks
            .iter()
            .all(|&tick| tick < FINAL_TICK),
        "{:?}",
        reloaded.module.reload_ticks
    );
    // The control: this simulation does show a command, in the log and in the hash.
    let mut meddling = Game::new(true, None);
    meddling.meddle = true;
    let Some(meddled) = run_game(meddling, None) else {
        return;
    };
    let meddled_seen = meddled.module.seen.expect("the meddling run finished");
    assert_eq!(meddled_seen.commands, 1);
    assert_ne!(meddled_seen.hash, plain_seen.hash);
    assert_eq!(reloaded.module.ui_loads, 4);
    assert!(reloaded.module.pipeline.stats().ui_loads >= 5);
    assert!(reloaded.module.pipeline.stats().l10n_loads >= 5);
    assert_eq!(reloaded.gpu_errors.0, 0, "{:?}", reloaded.gpu_errors);
    // The reloaded UI is the same UI: the same pixels.
    assert_eq!(plain.pixels, reloaded.pixels);
}

#[test]
fn a_shader_reload_in_the_client_loop_changes_the_picture_and_not_the_world() {
    let scratch = Scratch::new("loop_shader");
    scratch.write("map.wgsl", MAP_WGSL);
    let path = scratch.path().join("map.wgsl");
    let watch = || {
        ShaderReload::manual(Mode::Dev, true, vec![(ShaderTarget::Map, path.clone())])
            .expect("a watcher")
            .expect("enabled")
    };
    let Some(plain) = run_game(Game::new(false, None), Some(watch())) else {
        return;
    };
    let swapped = MAP_WGSL.replacen("return color;", "return vec4<f32>(color.bgr, color.a);", 1);
    assert_ne!(swapped, MAP_WGSL, "the return line moved; update this test");
    let Some(edited) = run_game(
        Game::new(false, Some((path.clone(), swapped))),
        Some(watch()),
    ) else {
        return;
    };
    assert_eq!(edited.gpu_errors.0, 0, "{:?}", edited.gpu_errors);
    assert_ne!(plain.pixels, edited.pixels, "the new shader never drew");
    let (plain_seen, edited_seen) = (
        plain.module.seen.expect("final"),
        edited.module.seen.expect("final"),
    );
    assert_eq!(
        plain_seen.hash, edited_seen.hash,
        "a shader reload moved the world hash"
    );
    assert_eq!(edited_seen.restarts, 0);

    // A shader that does not compile: logged, the picture does not change.
    let Some(broken) = run_game(
        Game::new(false, Some((path.clone(), "fn nope( {".to_owned()))),
        Some(watch()),
    ) else {
        return;
    };
    assert_eq!(broken.gpu_errors.0, 0, "{:?}", broken.gpu_errors);
    assert_eq!(
        broken.pixels, plain.pixels,
        "the last good shader keeps drawing"
    );
}

#[test]
fn a_screen_extends_a_template() {
    let mut files = MemorySource::new();
    files
        .insert_file(
            "templates.jsonc",
            r#"{ "definitions": [
  { "op": "template", "kind": "ui_screen", "id": "frame",
    "data": { "kind": "panel", "style": { "width": 120, "height": 40 } } },
  { "kind": "ui_screen", "id": "small", "extends": "frame", "data": { "text": "Small one" } }
] }"#,
        )
        .expect("path");
    let mut ui = new_ui();
    let mut pipeline = UiPipeline::<World>::new(compiler(), vec![UiLayer::new("base", files)]);
    pipeline.reload_ui(&mut ui).expect("loads");
    settle(&mut ui, &mut Fixed);
    let small = ui.screen_node("small").expect("the derived screen");
    assert_eq!(ui.rect(small).w, 120.0);
    assert!(
        ui.screen_node("frame").is_none(),
        "a template is never a screen"
    );
    assert!(texts(&ui).contains(&"Small one".to_owned()));
}

#[test]
fn the_schema_of_ui_content_files_is_exported_for_editors() {
    let schema = compiler().schema_json();
    for kind in ["ui_screen", "ui_style", "ui_theme", "ui_binding"] {
        assert!(schema.contains(kind), "no `{kind}` in the exported schema");
    }
    assert!(schema.contains("x-parva-ref"), "references are marked");
}

#[test]
fn data_sources_of_the_game_ride_along_with_the_expression_bindings() {
    use parva_ui::{BindingResolver, SourceKind};
    struct Sources;
    impl parva_app::SourceProvider<World> for Sources {
        fn source_kind(&self, name: &str) -> Option<SourceKind> {
            (name == "people").then_some(SourceKind::Rows)
        }
    }
    let compiler = compiler();
    let content = compiler.build(&[base_layer()]).expect("builds");
    let plain = content.resolver::<World>();
    assert!(plain.source_kind("people").is_none());
    let with = plain.with_sources(std::sync::Arc::new(Sources));
    assert_eq!(with.source_kind("people"), Some(SourceKind::Rows));
    assert!(with.source_kind("other").is_none());
    // Expression bindings still resolve.
    assert!(with.lookup("province_dev").is_some());
    assert!(with.lookup("no_such").is_none());
}
