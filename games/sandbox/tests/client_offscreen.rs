//! The windowed client without a window (the `client` feature).
//!
//! The smoke run drives the whole frame loop offscreen (lavapipe in the container). Without a
//! usable adapter it skips with a message; `PARVA_REQUIRE_GPU=1` turns a missing adapter into a
//! failure. The same goes for the frames of the panels in both languages and of a mod's UI layer
//! (`PARVA_DUMP_DIR` keeps them as PNG files). The other tests need no GPU: the translations of
//! the content, the inspector's reflection, the tax edit as a command, the "why not" of a refused
//! order, save and load with the HUD's hash, the explanation tooltip, and that the province panel and the
//! country table change only when what they show does.

#![cfg(feature = "client")]
#![allow(
    clippy::disallowed_types,
    reason = "these tests drive presentation code: floats are legitimate here and never reach the simulation"
)]

mod common;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use common::{SEED, base_db, chain_layer, country, document, new_sim};
use parva_app::{App, AppError, ColumnMap, FrameCx, HostHandle, OffscreenOptions};
use parva_content::ContentDb;
use parva_det::Fx;
use parva_devtools::{
    AiCapture, AiRequest, AiRow, AiSource, CellEdit, EditHandler, KnowledgeRow, KnowledgeSource,
    MapLayer, MapRequest, PendingReplay, Replayed, TableSource, capture_ai, decode_table,
    format_cell,
};
use parva_gfx::GfxError;
use parva_host::{Host, HostConfig, HostView, Mode, Speed};
use parva_l10n::{Locale, Localization};
use parva_map::{BakedMap, ProvinceId, ProvinceKind};
use parva_map_render::{Camera, LabelLevel, MapMode, MapRenderer, MapTheme, ShownLabel, Viewport};
use parva_platform::{InputEvent, Modifiers, PointerButton};
use parva_rules::event::EventRuntime;
use parva_rules::{ColumnRef, DataSource, ModifierSource};
use parva_sim::ledger::{self, Reason};
use parva_sim::{
    AiOutcome, AiRecord, EventHistoryTable, PendingChoiceTable, Sim, Snapshot, Source,
};
use parva_text::{FamilyChoice, TextSystem};
use parva_ui::taffy::NodeId;
use parva_ui::{RowSource, Ui};
use sandbox::client::bench::{BenchScript, BenchSwitches, scene_problem};
use sandbox::client::commands::{
    Attempt, CommandPort, DenialText, Status, TaxGate, stepped_rate, submit_controller,
};
use sandbox::client::devtools::{
    KEEP_EVERY, SandboxAi, SandboxEdits, SandboxKnowledge, SandboxTables, SharedStrings,
    ToolContent,
};
use sandbox::client::economy::{PanelQuery, budget_panel, population_panel};
use sandbox::client::map_labels::ClientLabels;
use sandbox::client::map_modes::{
    ECONOMY_RAMP_MAX, ECONOMY_UNKNOWN, EconomyLayer, ModeKind, NEWS_AGE_RAMP_MAX, economy_values,
    knowledge_values, population_value, price_value,
};
use sandbox::client::notices::{NoticeKind, NoticeLog};
use sandbox::client::numbers::parse_fx;
use sandbox::client::panels::{Frame, Panels, SidePanel, texts_under};
use sandbox::client::reload::{ContentReload, ContentReloaded};
use sandbox::client::smoke::{self, SmokeError, save_frame};
use sandbox::client::sources::{COUNTRY_COLUMNS, CountryRows, SpeedRow};
use sandbox::client::strings::EventText;
use sandbox::client::view::{ClientSnapshot, rule_schema, with_country_view};
use sandbox::client::{
    ClientMode, ClientOptions, MIN_SMOKE_FRAMES, NARROW_WIDTH, SandboxClient, Script,
    UI_FONT_FAMILY, UI_FONTS, app_config, content_layers, developer_tools, explain, new_game,
    new_panels, parse_args, save, strings, text_layers, wants_client,
};
use sandbox::sim::KIND_LAND;
use sandbox::sim::commands::{DeclareWar, MoveArmy, SetTaxRate, id_from_raw, issuer_of};
use sandbox::sim::econ::markets::{MarketMap, NO_MARKET};
use sandbox::sim::econ::tables::{MarketGoodId, MarketGoodTable};
use sandbox::sim::econ::{CONSTRUCTION, EVENT, SPENDING, TAX, UPKEEP};
use sandbox::sim::map::{baked_map, borders, graph};
use sandbox::sim::tables::{
    ArmyTable, CountryId, CountryTable, ProvinceId as SimProvinceId, ProvinceTable,
};

fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| value == "1")
}

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

/// The directories of the base content, whose translations name its definitions.
fn base_layers() -> Vec<PathBuf> {
    content_layers(&[])
        .into_iter()
        .map(|(_, path)| path)
        .collect()
}

fn paused_config() -> HostConfig {
    HostConfig {
        speed: Speed::Paused,
        ..HostConfig::default()
    }
}

/// Waits until the host has published a tick after `tick` (ten seconds at most).
fn wait_for_tick_after(host: &HostHandle, tick: u64) {
    for _ in 0..5_000 {
        if host.latest().tick > tick {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("no snapshot after tick {tick}");
}

/// The script passes in every language of the game: what it expects of the panels is asked of
/// their messages.
#[test]
fn the_smoke_run_draws_the_map_and_the_ui_and_passes_its_script() {
    for locale in 0..strings::LOCALES.len() {
        let options = ClientOptions {
            mode: ClientMode::SmokeOffscreen,
            frames: Some(smoke::DEFAULT_FRAMES),
            locale,
            ..ClientOptions::default()
        };
        match smoke::run(&options) {
            Ok(report) => {
                eprintln!("{}", report.render());
                assert!(report.passed(), "{}", report.render());
                assert!(report.frames >= 100, "{} frames", report.frames);
            }
            Err(SmokeError::NoAdapter(why)) => {
                assert!(
                    !env_is_one("PARVA_REQUIRE_GPU"),
                    "PARVA_REQUIRE_GPU=1 but no adapter is available: {why}"
                );
                eprintln!("SKIP the smoke run: no GPU adapter ({why})");
                return;
            }
            Err(error) => panic!("the smoke run failed: {error}"),
        }
    }
}

#[test]
fn the_command_line_tells_the_client_from_the_commands() {
    assert!(wants_client(&[]));
    assert!(wants_client(&args(&["--bench"])));
    assert!(wants_client(&args(&[
        "--smoke-offscreen",
        "--frames",
        "240"
    ])));
    assert!(!wants_client(&args(&["run", "--headless", "--years", "1"])));
    assert!(!wants_client(&args(&["schema", "errors"])));

    let options = parse_args(&args(&[
        "--smoke-offscreen",
        "--frames",
        "240",
        "--seed",
        "7",
        "--no-devtools",
        "--locale",
        "tr",
        "--ui-layer",
        "mods/a",
        "--ui-layer",
        "mods/b",
    ]))
    .expect("valid flags");
    assert_eq!(options.mode, ClientMode::SmokeOffscreen);
    assert_eq!(options.frames, Some(240));
    assert_eq!(options.locale, 1);
    assert_eq!(
        options.ui_layers,
        [PathBuf::from("mods/a"), PathBuf::from("mods/b")]
    );
    assert!(parse_args(&args(&["--locale", "de"])).is_err());
    assert!(parse_args(&args(&["--ui-layer"])).is_err());
    assert_eq!(options.seed, 7);
    assert!(!options.devtools);
    assert!(parse_args(&args(&["--frames"])).is_err());
    assert!(parse_args(&args(&["--frames", "many"])).is_err());
    assert!(parse_args(&args(&["--nonsense"])).is_err());

    // A smoke run needs a minimum number of frames; below it is a command line error, in
    // either order of the flags, and the message names the minimum.
    assert_eq!(MIN_SMOKE_FRAMES, 180);
    let below = (MIN_SMOKE_FRAMES - 1).to_string();
    for list in [
        ["--smoke-offscreen", "--frames", below.as_str()],
        ["--frames", below.as_str(), "--smoke-offscreen"],
    ] {
        let message = parse_args(&args(&list)).expect_err("too few frames for a smoke run");
        assert!(message.contains("--frames needs at least 180"), "{message}");
    }
    assert!(parse_args(&args(&["--smoke-offscreen", "--frames", "0"])).is_err());
    let at_minimum = MIN_SMOKE_FRAMES.to_string();
    assert_eq!(
        parse_args(&args(&[
            "--smoke-offscreen",
            "--frames",
            at_minimum.as_str()
        ]))
        .expect("the minimum is accepted")
        .frames,
        Some(MIN_SMOKE_FRAMES)
    );
    // The default is above the minimum, and other modes are not bound by it.
    assert!(parse_args(&args(&["--smoke-offscreen"])).is_ok());
    assert!(parse_args(&args(&["--bench", "--frames", "10"])).is_ok());

    // The bench's diagnostic switches and its dump.
    let bench = parse_args(&args(&[
        "--bench",
        "--bench-split-passes",
        "--bench-gpu-filler",
        "4",
        "--bench-no-vsync",
        "--bench-dump",
        "/tmp/bench.csv",
    ]))
    .expect("valid bench flags");
    assert_eq!(bench.mode, ClientMode::Bench);
    assert!(bench.bench.split_passes && bench.bench.no_vsync);
    assert_eq!(bench.bench.gpu_filler, 4);
    assert!(bench.bench.is_ablation());
    assert_eq!(
        bench.bench_dump.as_deref(),
        Some(std::path::Path::new("/tmp/bench.csv"))
    );
    assert!(
        !parse_args(&args(&["--bench"]))
            .expect("bench")
            .bench
            .is_ablation()
    );
    let native = parse_args(&args(&["--bench", "--bench-native-scale"])).expect("bench");
    assert!(native.bench.native_scale && native.bench.is_ablation());
    assert!(parse_args(&args(&["--bench-gpu-filler", "0"])).is_err());
    assert!(parse_args(&args(&["--bench-gpu-filler", "lots"])).is_err());
}

/// Runs the real binary's `--bench` where it has to stop before its first run. No display is
/// named and one frame is asked for, so that a run that started anyway could not linger.
fn refused_bench(extra: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_sandbox"))
        .args(["--bench", "--frames", "1"])
        .args(extra)
        .envs(envs.iter().copied())
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .expect("the sandbox binary runs")
}

fn assert_refused(output: &std::process::Output, why: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(2), "{stdout}");
    assert!(stdout.contains(why), "{why} in {stdout}");
    assert!(!stdout.contains("-- run"), "{stdout}");
    assert_eq!(
        stdout.lines().last(),
        Some("RESULT: INVALID worst_work_ms=- gate_ms=8")
    );
}

#[test]
fn a_bench_does_not_overwrite_a_dump_that_is_there() {
    let dir = common::scratch("client_bench_dump");
    // The name of the third run; the name on the command line itself is free.
    let taken = dir.join("out-3.csv");
    std::fs::write(&taken, "keep").expect("the old dump is written");
    let output = refused_bench(&["--bench-dump", common::text(&dir.join("out.csv"))], &[]);
    assert_refused(&output, "--bench-dump would overwrite");
    assert_refused(&output, "out-3.csv");
    assert_eq!(
        std::fs::read_to_string(&taken).expect("still there"),
        "keep"
    );
    let files = std::fs::read_dir(&dir).expect("the directory").count();
    assert_eq!(files, 1);
}

/// `TMPDIR` names the temporary directory on Unix only.
#[cfg(unix)]
#[test]
fn a_bench_that_cannot_start_is_invalid_not_failed() {
    let missing = common::scratch("client_bench_tmp").join("missing");
    let output = refused_bench(&[], &[("TMPDIR", common::text(&missing))]);
    assert_refused(&output, "could not create");
}

#[test]
fn the_inspector_reads_its_tables_through_reflection() {
    let db = base_db();
    let sim = new_sim(&db, SEED);
    let snapshot = sim.snapshot();
    let tables = SandboxTables.tables(&snapshot);
    assert_eq!(
        tables.iter().map(|table| table.name()).collect::<Vec<_>>(),
        ["country", "province", "army", "opinion"]
    );

    let provinces = tables
        .iter()
        .find(|table| table.name() == "province")
        .expect("the province table");
    let decoded = decode_table(*provinces);
    let map_provinces = graph().expect("the map").province_count();
    assert_eq!(decoded.rows, map_provinces, "one row per map province");
    for column in &decoded.columns {
        assert!(column.ok, "column {} decodes", column.name);
        assert_eq!(column.values.len(), decoded.rows, "column {}", column.name);
    }
    let names: Vec<&str> = decoded.columns.iter().map(|column| column.name).collect();
    for expected in ["$generations", "owner", "kind", "development", "population"] {
        assert!(names.contains(&expected), "{expected} in {names:?}");
    }
    let owner = decoded
        .columns
        .iter()
        .find(|column| column.name == "owner")
        .expect("the owner column");
    assert_eq!(owner.relation, Some("country"));

    // What the inspector shows is what the table holds: the owner of the capital of Italy.
    let ita = country(&snapshot, "ita");
    let countries = snapshot.table::<CountryTable>().expect("countries");
    let capital = countries.get_capital(ita).expect("a capital");
    let table = snapshot.table::<ProvinceTable>().expect("provinces");
    let owner_of_capital = table.get_owner(capital).expect("the capital's owner");
    assert_eq!(owner_of_capital, ita);
    assert_eq!(
        format_cell(owner, capital.index() as usize),
        ita.index().to_string()
    );

    // The tax rate of the first country reads as the table stores it.
    let country_table = decode_table(tables[0]);
    let tax = country_table
        .columns
        .iter()
        .find(|column| column.name == "tax_rate")
        .expect("the tax column");
    let first = countries.ids().next().expect("a country");
    assert_eq!(
        format_cell(tax, first.index() as usize),
        countries.get_tax_rate(first).expect("a rate").to_string()
    );
}

#[test]
fn an_inspector_edit_is_a_command_that_goes_through_the_queue() {
    let db = base_db();
    let sim = new_sim(&db, SEED);
    let mut host = Host::new(sim, paused_config()).expect("the host starts");
    let view = host.view();
    let published = view.latest();
    let ita = country(&published.snapshot, "ita");

    let port = CommandPort::new();
    let content = ToolContent::new(base_db(), base_layers());
    let mut edits = SandboxEdits::new(Arc::clone(&port), content);
    let edit = |text| CellEdit {
        table: "country",
        row: ita.index(),
        column: "tax_rate",
        text,
    };

    // A cell no command edits, text that is no number, and a rate the rules refuse.
    let other = CellEdit {
        table: "province",
        row: 0,
        column: "development",
        text: "9",
    };
    let refused = edits
        .edit(&view, &published, &other)
        .expect_err("no command");
    assert!(refused.contains("no command edits"), "{refused}");
    assert!(edits.edit(&view, &published, &edit("lots")).is_err());
    let too_high = edits
        .edit(&view, &published, &edit("0.9"))
        .expect_err("the rules cap the rate");
    assert!(too_high.contains("between 0%"), "{too_high}");

    // A good one is queued, and applies at the next tick.
    let done = edits
        .edit(&view, &published, &edit("0.25"))
        .expect("a rate in range");
    assert!(done.contains("25%"), "{done}");
    host.step(1);
    host.frame(Duration::ZERO);
    let after = view.latest();
    assert_eq!(after.tick, published.tick + 1);
    let rate = after
        .snapshot
        .table::<CountryTable>()
        .and_then(|countries| countries.get_tax_rate(ita))
        .expect("a rate");
    assert_eq!(rate, Fx::from_ratio(25, 100));
}

#[test]
fn a_refused_order_says_why_and_the_button_would_be_disabled() {
    let db = base_db();
    let sim = new_sim(&db, SEED);
    let host = Host::new(sim, paused_config()).expect("the host starts");
    let view = host.view();
    let snapshot = view.latest().snapshot.clone();
    let ita = country(&snapshot, "ita");
    let fra = country(&snapshot, "fra");
    let rate = Fx::from_ratio(2, 10);

    let own = TaxGate::check(&view, ita, ita, rate, true);
    assert!(own.allowed, "{own:?}");
    assert_eq!(own.target, stepped_rate(rate, true));
    assert!(own.why_not.is_none());

    let foreign = TaxGate::check(&view, ita, fra, rate, true);
    assert!(!foreign.allowed);
    let why = foreign.why_not.expect("a reason");
    assert_eq!(why.key, "command.not_your_country");

    // The refusal reads in both languages.
    for locale in 0..strings::LOCALES.len() {
        let panels = Panels::new(locale, &base_layers()).expect("the panels");
        let text = why.to_tooltip(
            "title",
            &DenialText {
                l10n: panels.l10n(),
                db: &db,
                snapshot: &snapshot,
            },
        );
        let reason = text.body.clone().unwrap_or_default();
        assert!(!reason.is_empty() && !reason.contains('⟦'), "{reason:?}");
    }

    // At the ceiling the step changes nothing, and the button says so.
    let at_ceiling = TaxGate::check(&view, ita, ita, sandbox::sim::MAX_TAX_RATE, true);
    assert!(!at_ceiling.allowed);
    assert_eq!(
        at_ceiling.why_not.expect("a reason").key,
        "tax.out_of_range"
    );
}

#[test]
fn the_tax_explanation_lists_every_modifier_with_its_source() {
    let db = base_db();
    let sim = new_sim(&db, SEED);
    let snapshot = sim.snapshot();
    let ita = country(&snapshot, "ita");

    let panels = Panels::new(0, &base_layers()).expect("the panels");
    let (breakdown, tooltip) =
        explain::tax_efficiency_tooltip(panels.l10n(), &snapshot, &db, ita).expect("a breakdown");
    assert!(breakdown.is_consistent());
    assert_eq!(tooltip.title, "Tax efficiency");
    // Every modifier of the tax efficiency; those of the construction speed are
    // another key.
    let modifiers = db
        .kind(sandbox::sim::content::KIND_MODIFIER)
        .expect("modifiers")
        .iter()
        .filter(|definition| definition.data()["key"] != "construction_speed")
        .count();
    assert_eq!(breakdown.items.len(), modifiers);
    // One line per source, then one per stacking stage that changes the number.
    let stages = explain::stage_lines(panels.l10n(), &breakdown);
    assert_eq!(tooltip.lines.len(), modifiers + stages.len(), "{stages:?}");
    // The layer of a source that does not simply add to the base is named.
    assert!(
        tooltip
            .lines
            .iter()
            .any(|line| line.text.starts_with("Administrative reform")
                && line.text.contains("increase")),
        "{:?}",
        tooltip.lines
    );
    let text: Vec<&str> = tooltip
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    for name in [
        "Orderly realm",
        "Restless realm",
        "War weariness",
        "Capital trade",
    ] {
        assert!(
            text.iter().any(|line| line.starts_with(name)),
            "{name} in {text:?}"
        );
    }
    // Inactive modifiers are listed as such, and a source with a condition opens a second level.
    assert!(
        text.iter().any(|line| line.contains("inactive")),
        "{text:?}"
    );
    assert!(tooltip.depth() >= 2);
    let nested = tooltip
        .lines
        .iter()
        .find_map(|line| line.nested.as_deref())
        .expect("a nested explanation");
    // The condition reads in words and signs, with the values it compared.
    let lines: Vec<&str> = nested.lines.iter().map(|line| line.text.as_str()).collect();
    assert!(lines.contains(&"Stability ≥ 70: no"), "{lines:?}");
    assert!(lines.contains(&"Stability: 60"), "{lines:?}");
    // No source text, and no line that only repeats a number of the rule.
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("actor.") || line.contains(">=") || *line == "70: 70"),
        "{lines:?}"
    );
}

#[test]
fn a_saved_game_loads_with_the_hash_the_hud_showed() {
    let db = base_db();
    let mut host = HostHandle::spawn(new_sim(&db, SEED), paused_config()).expect("the host starts");
    let port = CommandPort::new();
    let dir = common::scratch("client_save");
    let file = dir.join("client.prvs");

    // Let the game run a little, then give an order that has not been applied yet.
    let start = host.latest().tick;
    host.step(40).expect("a step request");
    wait_for_tick_after(&host, start + 39);
    let snapshot = host.latest().snapshot.clone();
    let ita = country(&snapshot, "ita");
    host.view()
        .submit(
            sandbox::sim::commands::issuer_of(ita),
            port.next_seq(),
            sandbox::sim::commands::SetTaxRate {
                country: ita,
                rate: Fx::from_ratio(3, 10),
            },
        )
        .expect("the order is accepted");

    let saved = save::save_game(&mut host, &db, &file, None).expect("the game saves");
    assert!(file.exists());
    // The order was still on its way to the simulation: the save applied it (one tick) rather than
    // losing it.
    assert_eq!(saved.flushed_ticks, 1, "{saved:?}");
    let applied = host
        .latest()
        .snapshot
        .table::<CountryTable>()
        .and_then(|countries| countries.get_tax_rate(ita))
        .expect("a rate");
    assert_eq!(applied, Fx::from_ratio(3, 10));
    assert_eq!(
        host.generation(),
        1,
        "the session was restarted around the same simulation"
    );
    // The HUD shows the hash of the newest snapshot: the saved state.
    assert_eq!(host.latest().hash, saved.hash);
    assert_eq!(host.latest().tick, saved.tick);

    // Play on, so a load has something to undo.
    host.step(10).expect("a step request");
    wait_for_tick_after(&host, saved.tick + 9);
    assert_ne!(host.latest().hash, saved.hash);

    let loaded = save::load_game(&mut host, &db, &port, &file).expect("the game loads");
    assert_eq!(loaded.report.hash, saved.hash);
    assert!(loaded.changes.is_none(), "the same content: {loaded:?}");
    assert_eq!(
        host.latest().hash,
        saved.hash,
        "the HUD shows the saved hash again"
    );
    assert_eq!(host.latest().tick, saved.tick);
    assert_eq!(host.generation(), 2);

    // A damaged file is refused and the running game is left alone.
    let mut bytes = std::fs::read(&file).expect("the save reads");
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x5a;
    let damaged = dir.join("damaged.prvs");
    std::fs::write(&damaged, bytes).expect("the copy is written");
    let before = host.latest().hash;
    assert!(save::load_game(&mut host, &db, &port, &damaged).is_err());
    assert!(save::load_game(&mut host, &db, &port, &dir.join("missing.prvs")).is_err());
    assert_eq!(host.latest().hash, before);
    assert_eq!(host.generation(), 2);
}

#[test]
fn commands_given_after_a_load_are_not_taken_for_old_ones() {
    let db = base_db();
    let mut host = HostHandle::spawn(new_sim(&db, SEED), paused_config()).expect("the host starts");
    let port = CommandPort::new();
    let dir = common::scratch("client_seq");
    let file = dir.join("seq.prvs");
    let ita = country(&host.latest().snapshot, "ita");
    let issuer = sandbox::sim::commands::issuer_of(ita);
    let order = |rate: i64| sandbox::sim::commands::SetTaxRate {
        country: ita,
        rate: Fx::from_ratio(rate, 100),
    };

    // An order with a high sequence number is applied and saved.
    for _ in 0..5 {
        port.next_seq();
    }
    let seq = port.next_seq();
    host.view()
        .submit(issuer, seq, order(30))
        .expect("accepted");
    host.step(1).expect("a step request");
    wait_for_tick_after(&host, 0);
    save::save_game(&mut host, &db, &file, None).expect("the game saves");

    // A new client starts counting from one again; after the load it must count above the mark.
    let fresh = CommandPort::new();
    save::load_game(&mut host, &db, &fresh, &file).expect("the game loads");
    let next = fresh.next_seq();
    assert!(next > seq, "next {next} must be above the saved mark {seq}");
    let tick = host.latest().tick;
    host.view()
        .submit(issuer, next, order(24))
        .expect("accepted");
    host.step(1).expect("a step request");
    wait_for_tick_after(&host, tick);
    let rate = host
        .latest()
        .snapshot
        .table::<CountryTable>()
        .and_then(|countries| countries.get_tax_rate(ita))
        .expect("a rate");
    assert_eq!(rate, Fx::from_ratio(24, 100), "the new order was applied");
}

#[test]
fn a_session_started_again_keeps_the_simulation_it_was_given() {
    let db = base_db();
    let mut sim: Sim = new_sim(&db, SEED);
    sim.run(30).expect("a month runs");
    let hash = sim.world().hash();
    let mut host = HostHandle::spawn(sim, paused_config()).expect("the host starts");
    assert_eq!(host.latest().hash, hash);
    let seen = host
        .swap(|sim| (sim.tick(), sim.world().hash()))
        .expect("the swap works");
    assert_eq!(seen, (30, hash));
    assert_eq!(host.latest().hash, hash);
    assert!(host.is_alive());
    assert_eq!(host.generation(), 1);
}

/// What the player sees of the province panel: its texts, and the tooltips of its tax buttons
/// and its efficiency line.
fn province_panel_state(ui: &Ui) -> (String, Vec<Option<parva_ui::TooltipContent>>) {
    let tooltips = ["tax_down", "tax_up", "efficiency"]
        .iter()
        .map(|id| {
            let node = ui.node_by_id(id)?;
            ui.tree().data(node)?.interact.tooltip.as_deref().cloned()
        })
        .collect();
    (texts_under(ui, "province"), tooltips)
}

#[test]
fn the_province_panel_changes_only_when_what_it_shows_does() {
    let db = base_db();
    let sim = new_sim(&db, SEED);
    let mut host = Host::new(sim, paused_config()).expect("the host starts");
    let view = host.view();
    let map = baked_map().expect("the map");
    let snapshot = view.latest().snapshot.clone();

    let hrv = country(&snapshot, "hrv");
    let capital = snapshot
        .table::<CountryTable>()
        .and_then(|countries| countries.get_capital(hrv))
        .expect("a capital");
    let province = map.graph().provinces()[capital.index() as usize].id;

    let mut panels = Panels::new(0, &base_layers()).expect("the panels");
    let mut ui = Ui::new(1280.0, 800.0, 1.0);
    panels.build(&mut ui).expect("the definition builds");
    assert!(panels.missing_text_keys().is_empty());

    let notices = NoticeLog::default();
    let answered = BTreeMap::new();
    let update = |panels: &mut Panels, ui: &mut Ui| {
        let frame = Frame {
            db: &db,
            host: &view,
            map,
            published: view.latest(),
            player: Some(hrv),
            selected: Some(province),
            mode: ModeKind::Political,
            debug_column: 0,
            tools_open: false,
            speed: SpeedRow {
                paused: true,
                level: 2,
            },
            status: None,
            notices: &notices,
            answered: &answered,
            held: false,
            narrow: false,
        };
        panels.update(ui, &frame);
        ui.layout(&mut Fixed);
        province_panel_state(ui)
    };

    let mut shown = update(&mut panels, &mut ui);
    assert!(shown.0.contains("Owner: Croatia"), "{}", shown.0);
    assert!(shown.0.contains("Tax rate"), "{}", shown.0);
    assert_eq!(update(&mut panels, &mut ui), shown, "nothing changed");
    assert_eq!(panels.rebuilds(), 1, "an unchanged world shows nothing new");

    // Day by day other countries take their monthly turn, so columns the panel reads change on
    // most days; the panel changes only on the days its own province or owner reads differently.
    let treasuries = || {
        view.latest()
            .snapshot
            .table::<CountryTable>()
            .map(|countries| parva_sim::AnyColumn::root_hash(countries.treasury_column()))
    };
    let (mut quiet_days, mut new_days) = (0, 0);
    for day in 1..=90 {
        let before = (panels.rebuilds(), treasuries());
        host.step(1);
        host.frame(Duration::ZERO);
        assert_eq!(view.latest().tick, day);
        let now = update(&mut panels, &mut ui);
        let changed = now != shown;
        assert_eq!(
            panels.rebuilds() - before.0,
            u64::from(changed),
            "day {day}: {now:?}"
        );
        quiet_days += u32::from(!changed && treasuries() != before.1);
        new_days += u32::from(changed);
        shown = now;
    }
    assert!(quiet_days > 30, "{quiet_days} quiet days");
    assert!(new_days > 0, "the owner's own monthly turn shows");
}

#[test]
fn the_country_table_reads_as_new_only_when_a_row_does() {
    let db = base_db();
    let sim = new_sim(&db, SEED);
    let host = Host::new(sim, paused_config()).expect("the host starts");
    let snapshot = host.view().latest().snapshot.clone();
    let panels = Panels::new(0, &base_layers()).expect("the panels");

    let ita = country(&snapshot, "ita");
    with_country_view(&snapshot, ita.index(), |view| {
        let mut rows = CountryRows::default();
        rows.refresh(view, panels.l10n(), &db, 1, 1);
        let first = rows.version();
        assert!(rows.len() > 1);
        // A column changed somewhere, but no row reads differently.
        rows.refresh(view, panels.l10n(), &db, 1, 2);
        assert_eq!(rows.version(), first);
        // Another language: every row is written again.
        rows.refresh(view, panels.l10n(), &db, 2, 2);
        assert_ne!(rows.version(), first);
    })
    .expect("a view");
}

/// Watched day by day for three years, the log tells each event of the player's country without
/// a choice once, and each choice twice: when it starts to wait and when it is made.
#[test]
fn the_notifications_tell_every_event_and_choice_of_the_player_once() {
    let db = base_db();
    let sim = new_sim(&db, SEED);
    let mut host = Host::new(sim, paused_config()).expect("the host starts");
    let view = host.view();
    let ita = country(&view.latest().snapshot, "ita");
    let port = CommandPort::new();
    assert!(submit_controller(&view, &port, ita, false).is_ok());

    let mut log = NoticeLog::default();
    let (mut told, mut history_seq) = (0, None);
    let (mut fired, mut waiting, mut resolved, mut unchosen) = (0, 0, 0, 0);
    for _ in 0..3 * 360 {
        host.step(1);
        host.frame(Duration::ZERO);
        let published = view.latest();
        let snapshot = &published.snapshot;
        let events = snapshot.resource::<EventRuntime>().expect("events").set();
        log.observe(&published, ita, events);
        let before = told;
        for notice in log.notices().filter(|notice| notice.id > before) {
            told = notice.id;
            match notice.kind {
                NoticeKind::Fired { .. } => fired += 1,
                NoticeKind::Waiting { .. } => waiting += 1,
                NoticeKind::Resolved { .. } => resolved += 1,
                NoticeKind::Dropped { .. } | NoticeKind::Client(_) => {}
            }
        }
        // What the log has to tell, from the whole history: the first look is not news.
        let history = snapshot.table::<EventHistoryTable>().expect("history");
        let rows: Vec<_> = history.ids().filter_map(|id| history.get(id)).collect();
        if let Some(seen) = history_seq {
            unchosen += rows
                .iter()
                .filter(|row| row.seq > seen)
                .filter(|row| {
                    events.get(row.def).is_some_and(|def| {
                        def.options().is_empty()
                            && of_country(snapshot, def.table(), row.scope, ita)
                    })
                })
                .count();
        }
        history_seq = Some(rows.iter().map(|row| row.seq).max().unwrap_or(0));
    }
    let pending = view
        .latest()
        .snapshot
        .table::<PendingChoiceTable>()
        .map_or(0, |choices| {
            choices
                .ids()
                .filter_map(|id| choices.get(id))
                .filter(|choice| choice.owner == issuer_of(ita).0)
                .count()
        });
    eprintln!("fired {fired}, choices {waiting}, made {resolved}, pending {pending}");
    assert_eq!(fired, unchosen);
    assert!(waiting > 0, "a choice came up in three years");
    assert_eq!(resolved + pending, waiting);
}

/// The source of a rule reads in words and signs, in the order of the language.
#[test]
fn rule_expressions_read_in_the_language_shown() {
    let mut panels = Panels::new(0, &base_layers()).expect("the panels");
    let source = "actor.capital.development > 4 and not actor.at_war";
    assert_eq!(
        explain::readable_expression(panels.l10n(), source),
        "Capital development > 4 and not At war"
    );
    assert_eq!(
        explain::readable_expression(
            panels.l10n(),
            "actor.treasury >= 1000 or actor.unknown != 1"
        ),
        "Treasury ≥ 1,000 or actor.unknown ≠ 1"
    );
    panels.switch_language();
    assert_eq!(
        explain::readable_expression(panels.l10n(), source),
        "Başkent gelişmişliği > 4 ve Savaşta değil"
    );
}

/// Whether the row `scope` of `table` is `player`'s: the country itself or a province it owns.
fn of_country(snapshot: &Snapshot, table: &str, scope: u64, player: CountryId) -> bool {
    match table {
        "country" => id_from_raw::<CountryId>(scope) == player,
        "province" => {
            snapshot
                .table::<ProvinceTable>()
                .and_then(|provinces| provinces.get_owner(id_from_raw(scope)))
                == Some(player)
        }
        _ => false,
    }
}

/// Text measurement for tests without a font: every character is half as wide as it is tall.
struct Fixed;

impl parva_ui::TextMeasure for Fixed {
    fn measure_text(&mut self, spec: &parva_ui::TextSpec) -> (f32, f32) {
        (
            spec.text.chars().count() as f32 * spec.size * 0.5,
            spec.size * 1.2,
        )
    }
}

/// The ids of the messages of the translation file `name` of `locale` in the layer `layer`.
fn message_ids(layer: &Path, locale: &str, name: &str) -> BTreeSet<String> {
    let path = layer.join("l10n").join(locale).join(name);
    std::fs::read_to_string(&path)
        .expect("the translation file")
        .lines()
        .filter(|line| line.starts_with(|c: char| c.is_ascii_alphabetic()))
        .filter_map(|line| line.split_once('='))
        .map(|(id, _)| id.trim().to_owned())
        .collect()
}

/// The keys the content asks for: the ones its definitions declare, and the body of every event
/// under its conventional key.
fn content_keys(db: &ContentDb) -> Vec<String> {
    let mut keys: Vec<String> = db.text_key_names().into_iter().map(str::to_owned).collect();
    for definition in db.kind("event").expect("events").iter() {
        keys.push(format!("event.{}.body", definition.id()));
    }
    keys
}

#[test]
fn every_text_of_the_content_and_the_client_is_translated() {
    for (layer, name) in [
        (strings::builtin_layer(), "ui.ftl"),
        (common::base_layer(), "content.ftl"),
    ] {
        let english = message_ids(&layer, "en", name);
        let turkish = message_ids(&layer, "tr", name);
        assert_eq!(english, turkish, "{name}: the two languages differ");
    }

    let db = base_db();
    let mut keys = content_keys(&db);

    // The message keys the client's own code names.
    let source = [
        include_str!("../src/client/commands.rs"),
        include_str!("../src/client/economy.rs"),
        include_str!("../src/client/explain.rs"),
        include_str!("../src/client/mod.rs"),
        include_str!("../src/client/notices.rs"),
        include_str!("../src/client/panels.rs"),
        include_str!("../src/client/save.rs"),
    ]
    .concat();
    for quoted in source.split('"').skip(1).step_by(2) {
        let is_key = [
            "notice-",
            "status-",
            "event-",
            "tooltip-",
            "why-",
            "save-",
            "failure-",
            "nobody",
            "market-",
            "population-",
            "budget-",
            "price-",
            "legend-",
        ]
        .iter()
        .any(|prefix| quoted.starts_with(prefix))
            && !quoted.ends_with('-')
            && quoted
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '-' || c == '_');
        if is_key {
            keys.push(quoted.to_owned());
        }
    }
    // The refusals of an investment: the simulation names them, the client words them.
    let refusals: BTreeSet<String> = include_str!("../src/sim/commands.rs")
        .split('"')
        .skip(1)
        .step_by(2)
        .filter(|quoted| quoted.starts_with("invest."))
        .map(|quoted| quoted.replace('.', "-"))
        .collect();
    assert_eq!(refusals.len(), 7, "{refusals:?}");
    keys.extend(refusals);
    for wanted in ["market-news-unknown", "price-stage-flat", "budget-line-tax"] {
        assert!(keys.iter().any(|key| key == wanted), "`{wanted}` unseen");
    }

    for (index, locale) in strings::LOCALES.iter().enumerate() {
        let mut panels = Panels::new(index, &base_layers()).expect("the panels");
        let mut ui = Ui::new(1280.0, 800.0, 1.0);
        panels.build(&mut ui).expect("the definition builds");
        assert_eq!(panels.missing_text_keys(), Vec::<String>::new(), "{locale}");
        let missing: Vec<&String> = keys
            .iter()
            .filter(|key| !panels.l10n().has_message(key))
            .collect();
        assert!(missing.is_empty(), "{locale}: {missing:?}");
    }
}

/// A mod layer in a directory of its own: a namespace, a modifier and an event, and the texts of
/// both in each language under the keys its definitions name.
fn translated_mod(name: &str) -> PathBuf {
    let dir = common::scratch(name);
    let write = |file: &str, text: &str| {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("created");
        std::fs::write(path, text).expect("written");
    };
    write("layer.jsonc", r#"{ "namespace": "harbours" }"#);
    write(
        "harbours.jsonc",
        r#"{ "definitions": [
  { "kind": "modifier", "id": "harbour",
    "data": { "name": "modifier.harbour.name", "amount": "0.05" } },
  { "kind": "event", "id": "regatta",
    "data": { "title": "event.regatta.title", "description": "event.regatta.story",
      "scope": "actor", "chance": "0.01",
      "options": [ { "id": "watch", "label": "event.regatta.watch" } ] } }
] }"#,
    );
    write(
        "l10n/en/harbours.ftl",
        "modifier-harbour-name = Busy harbour\nevent-regatta-title = Regatta\n\
         event-regatta-story = Sails fill the bay.\nevent-regatta-watch = Watch the race\n",
    );
    write(
        "l10n/tr/harbours.ftl",
        "modifier-harbour-name = İşlek liman\nevent-regatta-title = Yelken yarışı\n\
         event-regatta-story = Koy yelkenle doldu.\nevent-regatta-watch = Yarışı izle\n",
    );
    dir
}

#[test]
fn the_texts_of_a_namespaced_mod_are_the_ones_its_definitions_name() {
    let options = ClientOptions {
        content: vec![
            common::base_layer(),
            common::test_mod_layer(),
            translated_mod("client_mod_texts"),
        ],
        ..ClientOptions::default()
    };
    let db = new_game(&options).expect("the game").db;
    let panels = new_panels(&options).expect("the panels");
    let l10n = panels.l10n();
    let missing: Vec<String> = content_keys(&db)
        .into_iter()
        // The test mod and the base declare no body: the conventional keys of the base only.
        .filter(|key| !key.starts_with("event.harbours:"))
        .filter(|key| !l10n.has_message(key))
        .collect();
    assert!(missing.is_empty(), "{missing:?}");

    // A modifier by its dense index, as a breakdown names it.
    let name = |id: &str| {
        let index = db
            .kind(sandbox::sim::content::KIND_MODIFIER)
            .expect("modifiers")
            .iter()
            .position(|definition| definition.id() == id)
            .expect("the modifier");
        strings::modifier_name(
            l10n,
            &db,
            ModifierSource {
                kind: sandbox::sim::content::SOURCE_CONTENT_MODIFIER,
                id: u32::try_from(index).expect("a small index"),
            },
        )
    };
    assert_eq!(name("harbours:harbour"), "Busy harbour");
    assert_eq!(name("test_mod:golden_age"), "Golden age");
    let text = |part| strings::event_text(l10n, &db, "harbours:regatta", part, &[]);
    assert_eq!(text(EventText::Title), "Regatta");
    assert_eq!(text(EventText::Body), "Sails fill the bay.");
    assert_eq!(text(EventText::Option("watch")), "Watch the race");
}

/// Every visible text of the panels.
fn all_texts(ui: &Ui) -> String {
    fn walk(ui: &Ui, node: NodeId, out: &mut Vec<String>) {
        let rect = ui.rect(node);
        if rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        if let Some(text) = ui.tree().text(node) {
            out.push(text.to_owned());
        }
        for index in 0..ui.tree().child_count(node) {
            if let Some(child) = ui.tree().child_at(node, index) {
                walk(ui, child, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(ui, ui.root(), &mut out);
    let tooltips = ui.tooltips();
    for level in 1..=tooltips.depth() {
        if let Some(content) = tooltips.content(level) {
            out.push(content.title.clone());
            out.extend(content.lines.iter().map(|line| line.text.clone()));
        }
    }
    out.join("\n")
}

/// What a scripted frame showed.
#[derive(Default)]
struct Shown {
    texts: String,
    node_of_mod: Option<parva_gfx::Rect>,
    tooltip_depth: usize,
    /// The rectangles of the panels that are always on the screen.
    panels: Vec<(&'static str, parva_gfx::Rect)>,
}

/// One step of a scripted run: what to do, and how many frames to wait after it.
type Step = Box<dyn FnMut(&mut SandboxClient, &mut FrameCx<'_>) -> bool>;

const SIZE: (u32, u32) = (1280, 800);
/// The smallest window the client allows.
const SMALLEST: (u32, u32) = (800, 520);

/// Runs the client offscreen over `options`, taking the steps in order (a step that returns
/// `false` is taken again on the next frame), and returns what the last frame showed and its
/// pixels. `None` without an adapter.
fn run_steps(
    options: &ClientOptions,
    size: (u32, u32),
    steps: Vec<Step>,
    name: &str,
) -> Option<(Shown, Vec<u8>)> {
    let game = new_game(options).expect("the game");
    let panels = new_panels(options).expect("the panels");
    let shown = Rc::new(RefCell::new(Shown::default()));
    let remaining = Rc::new(RefCell::new(steps.len()));
    let driver = {
        let shown = Rc::clone(&shown);
        let remaining = Rc::clone(&remaining);
        let mut steps: VecDeque<Step> = steps.into();
        let mut settle = 3;
        Box::new(move |client: &mut SandboxClient, cx: &mut FrameCx<'_>| {
            if settle > 0 {
                settle -= 1;
            } else if let Some(step) = steps.front_mut()
                && step(client, cx)
            {
                steps.pop_front();
                *remaining.borrow_mut() = steps.len();
                settle = 3;
            }
            let mut shown = shown.borrow_mut();
            shown.texts = all_texts(cx.ui);
            shown.panels = [
                "hud",
                "province",
                "country_panel",
                "countries",
                "country_panel_narrow",
                "countries_narrow",
            ]
            .into_iter()
            .filter_map(|id| cx.ui.node_by_id(id).map(|node| (id, cx.ui.rect(node))))
            // A hidden variant has no size.
            .filter(|(_, rect)| rect.w > 0.0 || rect.h > 0.0)
            .collect();
            shown.tooltip_depth = cx.ui.tooltips().depth();
            shown.node_of_mod =
                sandbox::client::panels::find_text(cx.ui, "mod_note", "Added by a mod layer")
                    .map(|node| cx.ui.rect(node));
        })
    };
    let client = SandboxClient::new(
        Arc::clone(&game.db),
        CommandPort::new(),
        common::scratch(name).join("frame.prvs"),
        panels,
        Some(Script::Custom(driver)),
    );
    let app = App::new(
        app_config("sandbox frames", (f64::from(size.0), f64::from(size.1))),
        game.map,
        game.sim,
        client,
    );
    let outcome = match app.run_offscreen(&OffscreenOptions {
        size,
        scale: 1.0,
        frames: 150,
        frame_interval: Duration::from_millis(5),
        capture: true,
    }) {
        Ok(outcome) => outcome,
        Err(AppError::Gfx(GfxError::NoAdapter(why))) => {
            assert!(
                !env_is_one("PARVA_REQUIRE_GPU"),
                "PARVA_REQUIRE_GPU=1 but no adapter is available: {why}"
            );
            eprintln!("SKIP {name}: no GPU adapter ({why})");
            return None;
        }
        Err(error) => panic!("{name}: {error}"),
    };
    assert_eq!(outcome.gpu_errors.0, 0, "{:?}", outcome.gpu_errors.1);
    assert_eq!(*remaining.borrow(), 0, "{name}: the steps did not finish");
    let pixels = outcome.pixels.expect("the last frame");
    if let Some(dir) = std::env::var_os("PARVA_DUMP_DIR") {
        let path = Path::new(&dir).join(format!("{name}.png"));
        save_frame(&path, outcome.size, &pixels).expect("the frame is written");
    }
    drop(outcome.module);
    let shown = Rc::try_unwrap(shown)
        .unwrap_or_else(|_| panic!("the driver is gone"))
        .into_inner();
    Some((shown, pixels))
}

fn hover(cx: &mut FrameCx<'_>, node: NodeId) {
    let rect = cx.ui.rect(node);
    let _ = cx.ui.handle(&InputEvent::PointerMoved {
        x: rect.x + rect.w / 2.0,
        y: rect.y + rect.h / 2.0,
    });
}

/// Selects the capital of the country tagged `tag`.
fn select_capital(tag: &'static str) -> Step {
    Box::new(move |client, cx| {
        let published = cx.host.latest();
        let country = country(&published.snapshot, tag);
        let capital = published
            .snapshot
            .table::<CountryTable>()
            .and_then(|countries| countries.get_capital(country))
            .expect("a capital");
        let province = cx.map.map().graph().provinces()[capital.index() as usize].id;
        client.select(cx, Some(province));
        true
    })
}

fn hover_node(id: &'static str) -> Step {
    Box::new(move |_, cx| {
        let node = cx.ui.node_by_id(id).expect("the node");
        hover(cx, node);
        true
    })
}

/// Runs the game until the player is asked.
fn run_until_asked() -> Step {
    let mut target = 0;
    Box::new(move |client, cx| {
        if !client.panels().pending_events().is_empty() {
            return true;
        }
        let tick = cx.host.latest().tick;
        if tick >= target && cx.host.step(5).is_ok() {
            target = tick + 5;
        }
        false
    })
}

#[test]
fn the_panels_read_in_both_languages() {
    for (index, locale) in strings::LOCALES.iter().enumerate() {
        let options = ClientOptions {
            locale: index,
            devtools: false,
            ..ClientOptions::default()
        };
        let turkish = *locale == "tr";

        // The player's own capital with the explanation of the tax efficiency open.
        let name = format!("panel-{locale}");
        let Some((shown, _)) = run_steps(
            &options,
            SIZE,
            vec![select_capital("ita"), hover_node("efficiency")],
            &name,
        ) else {
            return;
        };
        assert!(!shown.texts.contains('⟦'), "{}", shown.texts);
        assert!(shown.tooltip_depth >= 1, "{}", shown.texts);
        let wanted = if turkish { "Vergi oranı" } else { "Tax rate" };
        assert!(shown.texts.contains(wanted), "{}", shown.texts);

        // The smallest window: the panels stay inside it.
        let (shown, _) = run_steps(
            &options,
            SMALLEST,
            vec![select_capital("ita")],
            &format!("smallest-{locale}"),
        )
        .expect("an adapter");
        assert!(shown.texts.contains(wanted), "{}", shown.texts);
        let ids: Vec<&str> = shown.panels.iter().map(|(id, _)| *id).collect();
        assert_eq!(
            ids,
            [
                "hud",
                "province",
                "country_panel_narrow",
                "countries_narrow"
            ],
            "{locale}"
        );
        // Some of the map shows between the two panels.
        let (province, countries) = (shown.panels[1].1, shown.panels[2].1);
        assert!(
            countries.x - (province.x + province.w) >= 200.0,
            "{locale}: {province:?} {countries:?}"
        );
        for (id, rect) in &shown.panels {
            assert!(
                rect.x >= 0.0
                    && rect.y >= 0.0
                    && rect.w > 0.0
                    && rect.h > 0.0
                    && rect.x + rect.w <= SMALLEST.0 as f32
                    && rect.y + rect.h <= SMALLEST.1 as f32,
                "{locale}: {id} leaves the window: {rect:?}"
            );
        }

        // Another country's province: the tax buttons are disabled and say why.
        let (shown, _) = run_steps(
            &options,
            SIZE,
            vec![select_capital("fra"), hover_node("tax_up")],
            &format!("refused-{locale}"),
        )
        .expect("an adapter");
        assert!(!shown.texts.contains('⟦'), "{}", shown.texts);
        assert!(shown.tooltip_depth >= 1, "{}", shown.texts);

        // The debug map.
        let (shown, _) = run_steps(
            &options,
            SIZE,
            vec![
                select_capital("deu"),
                set_tools_open(&SharedStrings::default(), true),
                Box::new(|client, cx| {
                    client.set_mode(cx, ModeKind::Debug);
                    assert_eq!(cx.map.mode(), MapMode::Debug);
                    true
                }),
            ],
            &format!("debug-{locale}"),
        )
        .expect("an adapter");
        assert!(!shown.texts.contains('⟦'), "{}", shown.texts);

        // An event that waits for the player.
        let mut content: Vec<PathBuf> = content_layers(&[])
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        content.push(chain_layer(&format!("frames_chain_{locale}")));
        let options = ClientOptions { content, ..options };
        let (shown, _) = run_steps(
            &options,
            SIZE,
            vec![run_until_asked()],
            &format!("event-{locale}"),
        )
        .expect("an adapter");
        assert!(!shown.texts.contains('⟦'), "{}", shown.texts);
        let title = if turkish {
            "Köylü talepleri"
        } else {
            "Peasant demands"
        };
        assert!(shown.texts.contains(title), "{}", shown.texts);
    }
}

/// A mod layer that adds a note to the main screen, with its text.
fn noting_mod(name: &str) -> PathBuf {
    let dir = common::scratch(name);
    let ui = dir.join("ui");
    let l10n = dir.join("l10n").join("en");
    std::fs::create_dir_all(&ui).expect("created");
    std::fs::create_dir_all(&l10n).expect("created");
    std::fs::write(ui.join("layer.jsonc"), r#"{ "namespace": "my_mod" }"#).expect("written");
    std::fs::write(
        ui.join("patch.jsonc"),
        r#"{ "definitions": [
  { "op": "patch", "kind": "ui_screen", "id": "main",
    "patch": { "children": { "$append": [
      { "kind": "panel", "id": "mod_note", "class": "stack",
        "style": { "position": "absolute", "left": 320, "top": 150, "width": 260 },
        "children": [ { "kind": "label", "text": { "key": "mod-note" } } ] } ] } } }
] }"#,
    )
    .expect("written");
    std::fs::write(l10n.join("mod.ftl"), "mod-note = Added by a mod layer\n").expect("written");
    dir
}

/// Runs the client over `options` and checks that the note of [`noting_mod`] is on the screen.
fn assert_note_shown(options: &ClientOptions, name: &str) {
    let Some((shown, pixels)) = run_steps(options, SIZE, Vec::new(), name) else {
        return;
    };
    assert!(
        shown.texts.contains("Added by a mod layer"),
        "{}",
        shown.texts
    );
    let rect = shown.node_of_mod.expect("the node of the mod");
    assert!(rect.w > 20.0 && rect.h > 8.0, "{rect:?}");
    assert!(rect.x + rect.w <= SIZE.0 as f32 && rect.y + rect.h <= SIZE.1 as f32);
    // The text is drawn: the pixels of its box are not all the panel behind it.
    let mut colours = BTreeSet::new();
    for y in (rect.y as u32)..((rect.y + rect.h) as u32) {
        for x in (rect.x as u32)..((rect.x + rect.w) as u32) {
            let at = ((y * SIZE.0 + x) * 4) as usize;
            colours.insert([pixels[at], pixels[at + 1], pixels[at + 2]]);
        }
    }
    assert!(colours.len() > 3, "{} colour(s) in {rect:?}", colours.len());
}

#[test]
fn a_mod_layer_patches_a_panel_and_the_frame_shows_it() {
    let options = ClientOptions {
        ui_layers: vec![noting_mod("client_mod_ui")],
        devtools: false,
        ..ClientOptions::default()
    };
    assert_note_shown(&options, "mod-layer");
}

/// The bench's scenario finds what it works with on the shipped panels, and says so when a
/// layer took them away.
#[test]
fn the_bench_scenario_says_when_it_did_not_play_out() {
    let bare = common::scratch("client_bench_bare_ui");
    let ui = bare.join("ui");
    std::fs::create_dir_all(&ui).expect("created");
    std::fs::write(ui.join("layer.jsonc"), r#"{ "namespace": "bare" }"#).expect("written");
    std::fs::write(
        ui.join("patch.jsonc"),
        r#"{ "definitions": [
  { "op": "patch", "kind": "ui_screen", "id": "main",
    "patch": { "children": { "$remove_where": { "class": "body" } } } }
] }"#,
    )
    .expect("written");

    for (ui_layers, plays_out) in [(Vec::new(), true), (vec![bare], false)] {
        let options = ClientOptions {
            ui_layers,
            ..ClientOptions::default()
        };
        let game = new_game(&options).expect("the game");
        let script = BenchScript::new(120, BenchSwitches::default());
        let client = SandboxClient::new(
            game.db,
            CommandPort::new(),
            common::scratch("client_bench").join("bench.prvs"),
            new_panels(&options).expect("the panels"),
            Some(Script::Bench(Box::new(script))),
        );
        let app = App::new(
            app_config("bench", (1920.0, 1080.0)),
            game.map,
            game.sim,
            client,
        );
        let offscreen = OffscreenOptions {
            size: (1920, 1080),
            scale: 1.0,
            frames: 240,
            frame_interval: Duration::ZERO,
            capture: false,
        };
        let outcome = match app.run_offscreen(&offscreen) {
            Ok(outcome) => outcome,
            Err(AppError::Gfx(GfxError::NoAdapter(why))) => {
                assert!(
                    !env_is_one("PARVA_REQUIRE_GPU"),
                    "PARVA_REQUIRE_GPU=1 but no adapter is available: {why}"
                );
                eprintln!("SKIP the bench scenario: no GPU adapter ({why})");
                return;
            }
            Err(error) => panic!("the offscreen run failed: {error}"),
        };
        let Some(Script::Bench(script)) = outcome.module.into_script() else {
            panic!("the script was lost");
        };
        assert_eq!(script.notes().len(), 240);
        let problem = scene_problem(script.notes());
        assert_eq!(problem.is_none(), plays_out, "{problem:?}");
    }
}

/// The same files as a content layer: the content loader leaves its `ui/` alone and the client
/// reads it as a UI layer, without `--ui-layer`.
#[test]
fn the_ui_of_a_content_layer_patches_a_panel() {
    let options = ClientOptions {
        content: vec![common::base_layer(), noting_mod("client_mod_content_ui")],
        devtools: false,
        ..ClientOptions::default()
    };
    assert_note_shown(&options, "mod-content-layer");
}

/// The interface files of a content layer are not content: changing them swaps nothing. A change
/// that does reach the content swaps it, asks for a restart or says what is wrong with it.
#[test]
fn a_change_of_the_interface_of_a_content_layer_swaps_nothing() {
    let dir = common::scratch("client_reload");
    let write = |file: &str, text: &str| {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("created");
        std::fs::write(path, text).expect("written");
    };
    let patch = |amount: &str| {
        format!(
            r#"{{ "definitions": [ {{ "op": "patch", "kind": "modifier", "id": "orderly_realm",
                "patch": {{ "amount": "{amount}" }} }} ] }}"#
        )
    };
    write("patch.jsonc", &patch("0.10"));
    write("ui/patch.jsonc", r#"{ "definitions": [] }"#);

    let layers = vec![
        ("base".to_owned(), common::base_layer()),
        ("mod".to_owned(), dir.clone()),
    ];
    let db = common::build_db(&[common::base_layer(), dir.clone()]);
    let mut host = HostHandle::spawn(new_sim(&db, SEED), paused_config()).expect("the host starts");
    let mut reload = ContentReload::new(&db, layers, Mode::Dev, None)
        .expect("the watcher")
        .expect("something to watch");
    // The watcher reports a file one look after it came to rest, so two looks see a change.
    let mut look =
        |reload: &mut ContentReload| reload.poll(&mut host).or_else(|| reload.poll(&mut host));
    // The first look records the files as they are.
    assert!(look(&mut reload).is_none());

    // Interface files, even broken ones: nothing to do with the content.
    write("ui/patch.jsonc", "{ not a definition");
    write("ui/screens/extra.jsonc", "[");
    write("l10n/en/mod.ftl", "mod-note = A note\n");
    assert!(look(&mut reload).is_none());

    write("patch.jsonc", &patch("0.125"));
    let swapped = look(&mut reload);
    assert!(
        matches!(swapped, Some(ContentReloaded::Swapped(_))),
        "{swapped:?}"
    );

    write(
        "more.jsonc",
        r#"{ "definitions": [ { "kind": "modifier", "id": "new_one",
            "data": { "name": "modifier.new_one.name", "amount": "0.05" } } ] }"#,
    );
    match look(&mut reload) {
        Some(ContentReloaded::NeedsRestart(kinds)) => assert_eq!(kinds, ["modifier"]),
        other => panic!("{other:?}"),
    }

    write("more.jsonc", "{ first mistake");
    write("other.jsonc", "{ second mistake");
    match look(&mut reload) {
        Some(ContentReloaded::Failed(why)) => {
            assert!(why.more >= 1, "{why:?}");
            assert!(why.first.contains("more.jsonc"), "{why:?}");
            assert!(!why.first.contains('\n'), "{why:?}");
        }
        other => panic!("{other:?}"),
    }

    // The files are put back to what the game runs: the failure is over.
    for file in ["more.jsonc", "other.jsonc"] {
        std::fs::remove_file(dir.join(file)).expect("removed");
    }
    let recovered = look(&mut reload);
    assert!(
        matches!(recovered, Some(ContentReloaded::Recovered)),
        "{recovered:?}"
    );
    assert!(look(&mut reload).is_none(), "told once");
}

/// The files the game ships hold the family the client's configuration names: on a machine with
/// no font at all the panels are still set in it.
#[test]
fn the_shipped_fonts_provide_the_family_the_client_configures() {
    let config = app_config("fonts", (1280.0, 800.0));
    let family = config.ui_font_family.expect("the client names a family");
    let mut text = TextSystem::without_system_fonts();
    for font in UI_FONTS {
        text.fonts.register_font(font.to_vec()).expect("a font");
    }
    assert!(
        text.set_ui_family(&family),
        "{:?}",
        text.fonts.family_names()
    );
    assert_eq!(
        text.ui_family(),
        &FamilyChoice::Named(UI_FONT_FAMILY.to_owned())
    );
}

/// The map labels of the client without a GPU: the renderer keeps what it is given to draw.
struct Labelled {
    labels: ClientLabels,
    renderer: MapRenderer,
    text: TextSystem,
    db: Arc<ContentDb>,
}

const LABEL_VIEW: (u32, u32) = (1280, 720);

impl Labelled {
    fn new() -> Labelled {
        let map = Arc::new(baked_map().expect("the map").clone());
        let mut text = TextSystem::without_system_fonts();
        for font in UI_FONTS {
            text.fonts.register_font(font.to_vec()).expect("a font");
        }
        Labelled {
            labels: ClientLabels::new(&map),
            renderer: MapRenderer::new(
                map,
                MapTheme::default(),
                parva_gfx::wgpu::TextureFormat::Rgba8Unorm,
            )
            .expect("a renderer"),
            text,
            db: Arc::new(base_db()),
        }
    }

    /// Returns how many territories were asked for.
    fn refresh(&mut self, snapshot: &Snapshot, panels: &Panels) -> usize {
        let map = Arc::clone(self.renderer.map());
        self.refresh_in(snapshot, &map, panels.l10n())
    }

    fn refresh_in(&mut self, snapshot: &Snapshot, map: &BakedMap, l10n: &Localization) -> usize {
        let asked = self.labels.refresh(snapshot, map, l10n, &self.db);
        self.labels.wait();
        asked
    }

    fn shown(&mut self, camera: Camera) -> Vec<ShownLabel> {
        self.shown_in(camera, LABEL_VIEW)
    }

    fn shown_in(&mut self, camera: Camera, view: (u32, u32)) -> Vec<ShownLabel> {
        self.labels
            .show(&mut self.renderer, &mut self.text, camera, view, 1.0);
        self.renderer
            .labels()
            .expect("a label frame")
            .labels()
            .to_vec()
    }

    fn whole_map(&self) -> Camera {
        self.opening(LABEL_VIEW)
    }

    /// The camera a game starts with in a window of this size.
    fn opening(&self, view: (u32, u32)) -> Camera {
        let mut camera = Camera::new(self.renderer.map().size());
        camera.fit(Viewport::new(view.0, view.1));
        camera
    }

    /// The share of the middle line of a straight label that lies on land the country `held`
    /// (rows of the province table) does not hold.
    fn foreign_share(
        &self,
        label: &ShownLabel,
        held: &[usize],
        camera: Camera,
        view: (u32, u32),
    ) -> f32 {
        let map = self.renderer.map();
        let viewport = Viewport::new(view.0, view.1);
        let y = (label.bounds[1] + label.bounds[3]) / 2.0;
        // The bounds reach half a letter past the middle of the first and the last one.
        let inset = label.size * 0.35;
        let (mut x, mut samples, mut foreign) = (label.bounds[0] + inset, 0u16, 0u16);
        while x <= label.bounds[2] - inset {
            let (at_x, at_y) = camera.screen_to_map(f64::from(x), f64::from(y), viewport);
            let graph = map.graph();
            if let Some(row) = map
                .raster()
                .id_at(at_x as u32, at_y as u32)
                .and_then(|id| graph.index_of(ProvinceId(id)))
                && graph.provinces()[row].kind != ProvinceKind::Water
                && !held.contains(&row)
            {
                foreign += 1;
            }
            samples += 1;
            x += 1.0;
        }
        f32::from(foreign) / f32::from(samples.max(1))
    }
}

/// The provinces of every country that holds any, by row.
fn territories(snapshot: &Snapshot) -> BTreeMap<u32, Vec<usize>> {
    let provinces = snapshot.table::<ProvinceTable>().expect("provinces");
    let mut held: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (row, owner) in provinces.owner_column().iter().enumerate() {
        if !owner.is_none() {
            held.entry(owner.index()).or_default().push(row);
        }
    }
    held
}

fn named<'a>(labels: &'a [ShownLabel], text: &str) -> Option<&'a ShownLabel> {
    labels.iter().find(|label| label.text == text)
}

#[test]
fn the_map_names_countries_from_afar_and_provinces_up_close() {
    let mut panels = new_panels(&ClientOptions::default()).expect("the panels");
    let mut labelled = Labelled::new();
    let snapshot = new_sim(&labelled.db, SEED).snapshot();

    let countries = territories(&snapshot).len();
    assert_eq!(labelled.refresh(&snapshot, &panels), countries);
    assert_eq!(labelled.refresh(&snapshot, &panels), 0, "nothing moved");

    let far = labelled.whole_map();
    let labels = labelled.shown(far);
    assert!(
        labels
            .iter()
            .all(|label| label.level == LabelLevel::Country)
    );
    for name in ["Italy", "France", "Spain", "Germany"] {
        assert!(named(&labels, name).is_some(), "{name}: {labels:?}");
    }
    // The long ones follow their shape, the compact ones are straight.
    for (name, curved) in [("Italy", true), ("Portugal", true), ("France", false)] {
        assert_eq!(
            named(&labels, name).expect(name).curved,
            curved,
            "{name}: {labels:?}"
        );
    }

    // Another language renames; no territory is read again for that.
    panels.switch_language();
    assert_eq!(labelled.refresh(&snapshot, &panels), 0);
    let labels = labelled.shown(far);
    assert!(named(&labels, "İtalya").is_some(), "{labels:?}");
    assert!(named(&labels, "Italy").is_none());
    // Its neighbour's longer name reaches further here: it is made smaller, not left out.
    assert!(named(&labels, "Portekiz").is_some(), "{labels:?}");

    // Up close the provinces take over, under their names without the country's tag.
    let graph = labelled.renderer.map().graph();
    let bern = graph
        .provinces()
        .iter()
        .find(|province| province.key == "che_bern")
        .expect("Bern");
    let center = bern.center;
    let mut near = far;
    near.scale *= 7.0;
    near.look_at(
        f64::from(center[0]),
        f64::from(center[1]),
        Viewport::new(LABEL_VIEW.0, LABEL_VIEW.1),
    );
    let labels = labelled.shown(near);
    assert!(
        labels
            .iter()
            .all(|label| label.level == LabelLevel::Province && !label.curved)
    );
    assert!(named(&labels, "Bern").is_some(), "{labels:?}");
}

/// Translations read again while the game runs keep the language and the content, and still
/// rename the map.
#[test]
fn translations_that_change_rename_the_map() {
    let mut labelled = Labelled::new();
    let map = Arc::clone(labelled.renderer.map());
    let mut l10n = strings::localization(0).expect("the translations");
    let layers = text_layers(&ClientOptions::default());
    let loaded = strings::translation_layers(&layers)
        .expect("the layers open")
        .load_into(&mut l10n);
    assert!(loaded.is_ok(), "the translations load");
    let snapshot = new_sim(&labelled.db, SEED).snapshot();
    labelled.refresh_in(&snapshot, &map, &l10n);
    let far = labelled.whole_map();
    assert!(named(&labelled.shown(far), "Italy").is_some());

    let locale = Locale::parse(strings::LOCALES[0]).expect("a locale");
    let diags = l10n.add_source(&locale, "edit", "edit.ftl", "country-ita-name = Italia\n");
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(
        labelled.refresh_in(&snapshot, &map, &l10n),
        0,
        "no new axes"
    );
    let labels = labelled.shown(far);
    assert!(named(&labels, "Italia").is_some(), "{labels:?}");
    assert!(named(&labels, "Italy").is_none(), "{labels:?}");
}

/// A straight name lies on its own country, and a narrow country is still named: the room is
/// read from the map, not guessed from the axis.
#[test]
fn straight_names_lie_on_their_own_country_at_the_opening_view() {
    let mut panels = new_panels(&ClientOptions::default()).expect("the panels");
    panels.switch_language();
    let mut labelled = Labelled::new();
    let snapshot = new_sim(&labelled.db, SEED).snapshot();
    labelled.refresh(&snapshot, &panels);
    let countries = snapshot.table::<CountryTable>().expect("countries");
    let held: BTreeMap<String, Vec<usize>> = territories(&snapshot)
        .into_iter()
        .map(|(owner, rows)| {
            let id = countries.ids().find(|id| id.index() == owner);
            let tag = id.and_then(|id| countries.get_tag(id)).expect("a tag");
            (
                strings::country_name(panels.l10n(), &labelled.db, tag),
                rows,
            )
        })
        .collect();

    for (view, narrow) in [((1280, 720), "Yunanistan"), ((800, 520), "Portekiz")] {
        let camera = labelled.opening(view);
        let labels = labelled.shown_in(camera, view);
        assert!(named(&labels, narrow).is_some(), "{view:?}: {labels:?}");
        for label in labels.iter().filter(|label| !label.curved) {
            let rows = held.get(&label.text).expect("a country");
            let share = labelled.foreign_share(label, rows, camera, view);
            assert!(share <= 0.05, "{view:?} {label:?}: {share}");
        }
    }
}

#[test]
fn only_the_countries_whose_territory_changed_get_new_axes() {
    let panels = new_panels(&ClientOptions::default()).expect("the panels");
    let mut labelled = Labelled::new();
    let mut sim = new_sim(&labelled.db, SEED);
    let before = territories(&sim.snapshot());
    assert_eq!(labelled.refresh(&sim.snapshot(), &panels), before.len());

    // The wars of the AI move a border sooner or later.
    let mut days = 0;
    while territories(&sim.snapshot()) == before {
        sim.step().expect("a day runs");
        days += 1;
        assert!(days < 5_000, "no province changed hands");
    }
    let after = territories(&sim.snapshot());
    let changed = after
        .iter()
        .filter(|(owner, held)| before.get(owner) != Some(held))
        .count();
    assert!(changed < after.len());
    eprintln!("{changed} of {} territories after {days} days", after.len());
    assert_eq!(labelled.refresh(&sim.snapshot(), &panels), changed);
}

// --- the knowledge and AI panels --------------------------------------------------------------------

/// The simulation of a new game as the client with developer tools runs it, `ticks` further on.
fn recorded_sim(db: &ContentDb, ticks: u64) -> Sim {
    let mut sim = new_sim(db, SEED);
    sim.set_causality(Some(parva_sim::DEFAULT_CAUSALITY_CAPACITY));
    sim.run(ticks).expect("the ticks run");
    sim
}

fn tool_content(db: &ContentDb) -> Arc<ToolContent> {
    ToolContent::new(db.clone(), base_layers())
}

/// The snapshot after `ticks` ticks of a new game with `ita` played by a player.
fn mid_game(db: &ContentDb, ticks: u64) -> (Snapshot, CountryId) {
    let sim = recorded_sim(db, ticks);
    let snapshot = sim.snapshot();
    let ita = country(&snapshot, "ita");
    (snapshot, ita)
}

fn report(db: &ContentDb, snapshot: &Snapshot, observer: CountryId) -> Vec<KnowledgeRow> {
    SandboxKnowledge::new(tool_content(db), SharedStrings::default())
        .report(snapshot, observer.index())
        .expect("a report")
}

#[test]
fn the_knowledge_of_a_country_differs_from_the_truth_only_in_news_on_the_way() {
    let db = base_db();
    let (snapshot, ita) = mid_game(&db, 400);
    let rows = report(&db, &snapshot, ita);
    let provinces = snapshot.table::<ProvinceTable>().expect("provinces");
    let countries = snapshot.table::<CountryTable>().expect("countries");
    assert_eq!(rows.len(), provinces.len() * 3 + countries.len() * 3);

    for row in &rows {
        match row.source {
            Source::Live => {
                assert_eq!(row.known.as_deref(), Some(row.truth.as_str()), "{row:?}");
                assert_eq!(row.age, Some(0), "{row:?}");
                assert!(!row.differs, "{row:?}");
            }
            Source::Report => assert!(row.age.is_some_and(|age| age > 0), "{row:?}"),
            Source::Unknown => {
                assert_eq!((row.known.as_ref(), row.age), (None, None), "{row:?}");
                assert!(!row.differs, "{row:?}");
            }
        }
    }
    // Development grows every month, so some news of it is behind.
    assert!(rows.iter().any(|row| row.differs), "no news is on the way");
    // Its own country is read as it is.
    assert!(
        rows.iter()
            .any(|row| row.source == Source::Live && row.column == "country.treasury")
    );

    // The map paints the provinces the report says differ, and only those.
    let paint = |layer| {
        knowledge_values(
            &snapshot,
            MapRequest {
                observer: ita.index(),
                layer,
            },
        )
        .expect("values")
    };
    let differs = paint(MapLayer::KnownDiffers);
    let ages = paint(MapLayer::NewsAge);
    assert_eq!(differs.len(), provinces.len());
    for (index, province) in rows.chunks(3).take(provinces.len()).enumerate() {
        let wanted = u32::from(province.iter().any(|row| row.differs));
        assert_eq!(differs[index], wanted, "{province:?}");
        let age = province[0]
            .age
            .map_or(NEWS_AGE_RAMP_MAX, |age| u32::try_from(age).expect("an age"));
        assert_eq!(ages[index], age, "{province:?}");
    }
    assert!(differs.contains(&1));
    let capital = countries.get_capital(ita).expect("a capital").index() as usize;
    assert_eq!((differs[capital], ages[capital]), (0, 0));
    assert!(ages.iter().any(|age| *age > 0), "{ages:?}");

    assert!(
        knowledge_values(
            &snapshot,
            MapRequest {
                observer: 10_000,
                layer: MapLayer::NewsAge,
            }
        )
        .is_err()
    );
}

/// A session over `sim` that hands its published states to `link` every [`KEEP_EVERY`] ticks.
fn observed_session(link: &SharedStrings, db: &Arc<ContentDb>, sim: Sim, ticks: u64) -> HostHandle {
    let host = HostHandle::spawn(sim, paused_config()).expect("a session");
    link.observe(0, &host.latest(), db);
    let mut tick = host.latest().tick;
    let end = tick + ticks;
    while tick < end {
        let step = KEEP_EVERY.min(end - tick);
        host.step(step).expect("a step");
        wait_for_tick_after(&host, tick + step - 1);
        tick += step;
        link.observe(0, &host.latest(), db);
    }
    host
}

fn decisions(host: &HostHandle, country: u32) -> AiCapture {
    host.inspect(move |host| {
        capture_ai(
            host.sim(),
            &AiRequest {
                table: "country".to_owned(),
                row: country,
                records: 1000,
            },
        )
    })
    .expect("a read")
}

/// Waits for a replay on its way (thirty seconds at most).
fn wait_for_replay(pending: &mut PendingReplay) -> Result<Replayed, String> {
    for _ in 0..15_000 {
        if let Some(result) = pending.poll() {
            return result;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("the replay never came back");
}

fn replay(
    source: &mut SandboxAi,
    host: &HostHandle,
    record: &AiRecord,
) -> Result<Replayed, String> {
    wait_for_replay(&mut source.explain(host, record))
}

#[test]
fn asking_for_a_replay_does_not_wait_for_a_busy_simulation_thread() {
    let db = Arc::new(base_db());
    let link = SharedStrings::default();
    let mut sim = new_sim(&db, SEED);
    sim.set_causality(Some(parva_sim::DEFAULT_CAUSALITY_CAPACITY));
    let host = observed_session(&link, &db, sim, 64);
    let mut source = SandboxAi::new(tool_content(&db), link.clone());
    let ita = country(&host.latest().snapshot, "ita");
    let row = decisions(&host, ita.index()).rows.remove(0);

    // The simulation's thread is held, as by a slow tick or a long seek, until told to go on. It
    // goes on by itself before a waiting read (`HostHandle::inspect`, five seconds) gives up, so a
    // request that waited for it would find it gone.
    let (release, held) = mpsc::channel::<()>();
    let (reached, arrived) = mpsc::channel();
    let (leaving, left) = mpsc::channel();
    drop(
        host.inspect_later(move |_| {
            let _ = reached.send(());
            let _ = held.recv_timeout(Duration::from_secs(4));
            let _ = leaving.send(());
        })
        .expect("queued"),
    );
    arrived
        .recv_timeout(Duration::from_secs(30))
        .expect("the thread takes the read");

    let mut pending = source.explain(&host, &row.record);
    assert_eq!(pending.poll(), None, "there is nothing to replay with yet");
    assert_eq!(
        left.try_recv(),
        Err(mpsc::TryRecvError::Empty),
        "the request waited the thread out"
    );
    release.send(()).expect("still held");

    let replayed = wait_for_replay(&mut pending).expect("a replay");
    assert!(replayed.matches_record, "{:?}", row.record);
}

#[test]
fn replayed_decisions_are_the_recorded_ones_with_their_score_trees() {
    let db = Arc::new(base_db());
    let link = SharedStrings::default();
    let mut sim = new_sim(&db, SEED);
    sim.set_causality(Some(parva_sim::DEFAULT_CAUSALITY_CAPACITY));
    let host = observed_session(&link, &db, sim, 400);
    let mut source = SandboxAi::new(tool_content(&db), link.clone());
    let snapshot = host.latest().snapshot.clone();
    let actors = source.actors(&snapshot);
    assert!(actors.len() > 10, "{actors:?}");

    // Twenty decisions, spread over the countries and the two systems.
    let mut records: Vec<AiRow> = Vec::new();
    for (index, actor) in actors.iter().enumerate() {
        let rows = decisions(&host, actor.row).rows;
        records.extend(rows.into_iter().skip(index % 5).step_by(7).take(2));
        if records.len() >= 20 {
            break;
        }
    }
    records.truncate(20);
    assert_eq!(records.len(), 20);
    let mut trees = 0;
    let mut systems = BTreeSet::new();
    for row in &records {
        let replayed = replay(&mut source, &host, &row.record).expect("a replay");
        assert!(replayed.matches_record, "{:?}", row.record);
        assert!(replayed.from <= row.record.tick);
        assert_eq!(replayed.tick, row.record.tick);
        systems.insert(row.record.decision.system_name);
        trees += replayed
            .turns
            .iter()
            .flat_map(|turn| &turn.candidates)
            .filter(|candidate| candidate.tree.is_some())
            .count();
    }
    assert!(trees > 0, "no score tree in {records:?}");
    assert_eq!(
        systems.into_iter().collect::<Vec<_>>(),
        ["ai", "ai.strategy"]
    );
    // Replaying changed nothing.
    assert_eq!(host.latest().tick, 400);
    assert_eq!(
        host.latest().snapshot.as_world().hash(),
        snapshot.as_world().hash()
    );

    // Goals and memory of the countries read in the vocabulary's words.
    let states: Vec<_> = actors
        .iter()
        .map(|actor| source.state(&snapshot, actor.row).expect("a state"))
        .collect();
    assert!(
        states
            .iter()
            .flat_map(|state| &state.goals)
            .all(|goal| goal.kind == "conquer" && !goal.target.is_empty())
    );
    assert!(source.state(&snapshot, 10_000).is_err());
}

#[test]
fn a_replay_feeds_the_orders_given_from_outside() {
    let db = Arc::new(base_db());
    let link = SharedStrings::default();
    let mut sim = new_sim(&db, SEED);
    sim.set_causality(Some(parva_sim::DEFAULT_CAUSALITY_CAPACITY));
    let ita = country(&sim.snapshot(), "ita");
    // A player takes the country over, and gives it back a season later.
    let host = HostHandle::spawn(sim, paused_config()).expect("a session");
    link.observe(0, &host.latest(), &db);
    let port = CommandPort::new();
    let played = |ai| submit_controller(host.view(), &port, ita, ai).expect("queued");
    played(false);
    host.step(100).expect("a step");
    wait_for_tick_after(&host, 99);
    played(true);
    host.step(100).expect("a step");
    wait_for_tick_after(&host, 199);

    let mut source = SandboxAi::new(tool_content(&db), link.clone());
    let rows = decisions(&host, ita.index()).rows;
    let after = rows
        .iter()
        .find(|row| row.record.tick > 150)
        .expect("it decides again");
    let replayed = replay(&mut source, &host, &after.record).expect("a replay");
    assert_eq!(replayed.from, 0);
    // Without the orders the replayed country would have stayed with the AI all along, or the
    // tax rate and the wars would not be what the running game saw.
    assert!(replayed.matches_record, "{:?}", after.record);

    // While the player holds it the row systems still record it, with nothing done: a replay that
    // left the orders out would have the AI take its turn there.
    let held: Vec<&AiRow> = rows
        .iter()
        .filter(|row| (1..100).contains(&row.record.tick))
        .collect();
    assert!(!held.is_empty(), "{rows:?}");
    for row in held {
        assert_eq!(row.record.decision.outcome, AiOutcome::Nothing, "{row:?}");
        assert!(row.orders.is_empty(), "{row:?}");
        let replayed = replay(&mut source, &host, &row.record).expect("a replay");
        assert!(replayed.matches_record, "{:?}", row.record);
        assert!(replayed.turns.is_empty(), "{:?}", replayed.turns);
    }
}

#[test]
fn a_decision_without_a_kept_state_before_it_says_why() {
    let db = Arc::new(base_db());
    let link = SharedStrings::default();
    let mut sim = new_sim(&db, SEED);
    sim.set_causality(Some(parva_sim::DEFAULT_CAUSALITY_CAPACITY));
    let host = HostHandle::spawn(sim, paused_config()).expect("a session");
    host.step(100).expect("a step");
    wait_for_tick_after(&host, 99);
    // The tools come to the game late.
    link.observe(0, &host.latest(), &db);
    assert_eq!(link.oldest_kept(), Some(100));
    let mut source = SandboxAi::new(tool_content(&db), link.clone());
    let ita = country(&host.latest().snapshot, "ita");
    let row = decisions(&host, ita.index()).rows.remove(0);
    let why = replay(&mut source, &host, &row.record).expect_err("too old");
    assert!(why.contains("states are kept from tick 100"), "{why}");

    // A restarted session starts the kept states over.
    link.observe(1, &host.latest(), &db);
    assert_eq!(link.oldest_kept(), Some(100));
    let fresh = HostHandle::spawn(new_sim(&db, SEED), paused_config()).expect("a session");
    link.observe(1, &fresh.latest(), &db);
    assert_eq!(link.oldest_kept(), Some(0), "a rewind starts over");
}

/// What a frame's map showed: its mode and the value of every province.
type Painted = (MapMode, Vec<u32>);

#[test]
fn the_map_is_painted_from_knowledge_until_the_player_picks_a_mode() {
    let options = ClientOptions {
        devtools: false,
        ..ClientOptions::default()
    };
    let link = SharedStrings::default();
    let content = tool_content(&base_db());
    let painted: Rc<RefCell<Vec<Painted>>> = Rc::default();
    let look = {
        let painted = Rc::clone(&painted);
        move |cx: &FrameCx<'_>| {
            let values = graph()
                .expect("the map")
                .provinces()
                .iter()
                .map(|province| cx.map.facts(province.id).expect("facts").value)
                .collect();
            painted.borrow_mut().push((cx.map.mode(), values));
        }
    };
    let paint = |layer: MapLayer| -> Step {
        let (link, content) = (link.clone(), Arc::clone(&content));
        Box::new(move |client, cx| {
            link.set_window_open(true);
            client.share_strings(link.clone());
            let ita = country(&cx.host.latest().snapshot, "ita");
            SandboxKnowledge::new(Arc::clone(&content), link.clone()).paint(Some(MapRequest {
                observer: ita.index(),
                layer,
            }));
            true
        })
    };
    let looking = |look: Rc<dyn Fn(&FrameCx<'_>)>| -> Step {
        Box::new(move |_, cx| {
            look(cx);
            true
        })
    };
    let look: Rc<dyn Fn(&FrameCx<'_>)> = Rc::new(look);
    let steps: Vec<Step> = vec![
        paint(MapLayer::NewsAge),
        looking(Rc::clone(&look)),
        paint(MapLayer::KnownDiffers),
        looking(Rc::clone(&look)),
        Box::new(|client, cx| {
            client.set_mode(cx, ModeKind::Political);
            true
        }),
        looking(Rc::clone(&look)),
    ];
    if run_steps(&options, SIZE, steps, "knowledge-map").is_none() {
        return;
    }
    assert_eq!(link.map_request(), None, "the player took the map back");
    let painted = painted.borrow();
    let modes: Vec<MapMode> = painted.iter().map(|(mode, _)| *mode).collect();
    assert_eq!(
        modes,
        [
            MapMode::Data {
                max: NEWS_AGE_RAMP_MAX
            },
            MapMode::Debug,
            MapMode::Political
        ]
    );
    // Back on the political map every province has its development again.
    assert!(
        painted[2].1.iter().any(|value| *value > 1),
        "{:?}",
        painted[2].1
    );
    assert!(
        painted[1].1.iter().all(|value| *value <= 1),
        "{:?}",
        painted[1].1
    );
}

#[test]
fn a_loaded_game_keeps_the_decision_log_of_the_developer_tools() {
    let options = ClientOptions {
        devtools: false,
        ..ClientOptions::default()
    };
    let logged: Rc<RefCell<Vec<bool>>> = Rc::default();
    let look = |logged: &Rc<RefCell<Vec<bool>>>| -> Step {
        let logged = Rc::clone(logged);
        Box::new(move |_, cx| {
            let on = cx
                .host
                .inspect(|host| host.sim().causality().is_some())
                .expect("a read");
            logged.borrow_mut().push(on);
            true
        })
    };
    let steps: Vec<Step> = vec![
        Box::new(|client, cx| {
            client.save(cx).expect("saved");
            client.load(cx).expect("loaded");
            true
        }),
        look(&logged),
        Box::new(|client, cx| {
            client.keep_decision_log();
            client.load(cx).expect("loaded");
            true
        }),
        look(&logged),
    ];
    if run_steps(&options, SIZE, steps, "decision-log").is_none() {
        return;
    }
    assert_eq!(*logged.borrow(), [false, true]);
}

#[test]
fn a_save_keeps_the_states_to_replay_from_and_a_load_starts_them_over() {
    let options = ClientOptions {
        devtools: false,
        ..ClientOptions::default()
    };
    let link = SharedStrings::default();
    let oldest: Rc<RefCell<Vec<Option<u64>>>> = Rc::default();
    let look = || -> Step {
        let (link, oldest) = (link.clone(), Rc::clone(&oldest));
        Box::new(move |_, _| {
            oldest.borrow_mut().push(link.oldest_kept());
            true
        })
    };
    let share = link.clone();
    let mut asked = false;
    let steps: Vec<Step> = vec![
        Box::new(move |client, _| {
            client.share_strings(share.clone());
            true
        }),
        Box::new(move |_, cx| {
            if !asked {
                asked = cx.host.step(40).is_ok();
            }
            cx.host.latest().tick >= 40
        }),
        look(),
        Box::new(|client, cx| {
            client.save(cx).expect("saved");
            true
        }),
        look(),
        Box::new(|client, cx| {
            client.load(cx).expect("loaded");
            true
        }),
        look(),
    ];
    if run_steps(&options, SIZE, steps, "kept-states").is_none() {
        return;
    }
    assert_eq!(*oldest.borrow(), [Some(0), Some(0), Some(40)]);
}

// --- what the player's country knows (ADR-031) ------------------------------------------------------

/// The days a new game runs before the panels are asked about other countries: long enough for
/// every frame to hold its own day, so that news has an age.
const DAYS_OF_NEWS: u64 = 200;

/// A game run for [`DAYS_OF_NEWS`] days and then paused.
fn run_host(db: &ContentDb) -> Host {
    let mut sim = new_sim(db, SEED);
    sim.run(DAYS_OF_NEWS).expect("the days run");
    Host::new(sim, paused_config()).expect("the host starts")
}

/// The country whose capital `player` has the oldest news of.
fn farthest_from(snapshot: &Snapshot, player: CountryId) -> CountryId {
    let countries = snapshot.table::<CountryTable>().expect("countries");
    with_country_view(snapshot, player.index(), |view| {
        countries
            .ids()
            .max_by_key(|id| {
                let capital = countries.get_capital(*id).expect("a capital");
                view.known(ProvinceTable::OWNER, capital)
                    .expect("readable")
                    .age()
            })
            .expect("a country")
    })
    .expect("a view")
}

/// The province panel of `player` with the capital of `of` selected: the panels, their texts and
/// the tooltips of the tax buttons and the efficiency.
fn panel_of(
    db: &ContentDb,
    host: &Host,
    player: CountryId,
    of: CountryId,
) -> (Panels, String, Vec<Option<parva_ui::TooltipContent>>) {
    let capital = host
        .view()
        .latest()
        .snapshot
        .table::<CountryTable>()
        .and_then(|countries| countries.get_capital(of))
        .expect("a capital");
    panel_at(db, host, player, capital.index())
}

/// [`panel_of`] with the province at `row` selected.
fn panel_at(
    db: &ContentDb,
    host: &Host,
    player: CountryId,
    row: u32,
) -> (Panels, String, Vec<Option<parva_ui::TooltipContent>>) {
    let view = host.view();
    let map = baked_map().expect("the map");
    let mut panels = Panels::new(0, &base_layers()).expect("the panels");
    let mut ui = Ui::new(1280.0, 800.0, 1.0);
    panels.build(&mut ui).expect("the definition builds");
    assert!(panels.missing_text_keys().is_empty());
    let notices = NoticeLog::default();
    let answered = BTreeMap::new();
    let frame = Frame {
        db,
        host: &view,
        map,
        published: view.latest(),
        player: Some(player),
        selected: Some(map.graph().provinces()[row as usize].id),
        mode: ModeKind::Political,
        debug_column: 0,
        tools_open: false,
        speed: SpeedRow {
            paused: true,
            level: 2,
        },
        status: None,
        notices: &notices,
        answered: &answered,
        held: false,
        narrow: false,
    };
    panels.update(&mut ui, &frame);
    ui.layout(&mut Fixed);
    let (texts, tooltips) = province_panel_state(&ui);
    (panels, texts, tooltips)
}

/// The cells of the country table as `player` reads it, row by row.
fn table_of(db: &ContentDb, snapshot: &Snapshot, player: CountryId) -> Vec<Vec<String>> {
    let panels = Panels::new(0, &base_layers()).expect("the panels");
    with_country_view(snapshot, player.index(), |view| {
        let mut rows = CountryRows::default();
        rows.refresh(view, panels.l10n(), db, 1, 1);
        (0..rows.len())
            .map(|row| {
                (0..COUNTRY_COLUMNS)
                    .map(|column| {
                        let mut cell = String::new();
                        rows.cell(row, column, &mut cell);
                        cell
                    })
                    .collect()
            })
            .collect()
    })
    .expect("a view")
}

#[test]
fn a_foreign_country_is_shown_by_its_news_with_a_question_mark_for_the_unknown() {
    let db = base_db();
    let host = run_host(&db);
    let snapshot = host.view().latest().snapshot.clone();
    let ita = country(&snapshot, "ita");
    let far = farthest_from(&snapshot, ita);
    let (panels, texts, tooltips) = panel_of(&db, &host, ita, far);

    let details = panels.details().expect("a province");
    let owner = details.owner.as_ref().expect("a known owner");
    assert!(!owner.is_player);
    assert!(owner.treasury.age > 0, "{owner:?}");
    assert!(details.development.age > 0, "{details:?}");
    assert_eq!((owner.tax_percent, owner.stability), (None, None));
    assert_eq!(owner.efficiency, None);
    assert!(details.population.age > 0, "{details:?}");
    assert_eq!(details.besieger, None);
    let known = with_country_view(&snapshot, ita.index(), |view| {
        view.known(CountryTable::TREASURY, owner.id)
            .expect("readable")
    })
    .expect("a view");
    assert_eq!(Some(owner.treasury.age), known.age(), "{owner:?}");

    for wanted in [
        "days ago)",
        "Siege: ?",
        "Stability ?",
        "Tax rate ?",
        "Tax efficiency ?",
    ] {
        assert!(texts.contains(wanted), "`{wanted}` is not in {texts}");
    }
    assert!(!texts.contains("hover for the sources"), "{texts}");
    // The preview of an order about another country is closed: the same words whatever the
    // world holds, and nothing to explain.
    for (gate, tooltip) in [(&owner.down, &tooltips[0]), (&owner.up, &tooltips[1])] {
        assert!(!gate.allowed);
        assert_eq!(
            gate.why_not.as_ref().map(|why| why.key.as_str()),
            Some("command.not_your_country")
        );
        let body = tooltip.as_ref().and_then(|content| content.body.clone());
        assert_eq!(
            body.as_deref(),
            Some("You can only give orders for your own country")
        );
    }
    assert_eq!(tooltips[2], None);

    // The table: the player's own row is current and complete, the far one is old news.
    let rows = table_of(&db, &snapshot, ita);
    let row = |id: CountryId| &rows[id.index() as usize];
    assert_eq!(row(ita)[1], "now");
    assert!(row(ita).iter().all(|cell| cell != "?"), "{:?}", row(ita));
    assert!(row(far)[1].ends_with(" d"), "{:?}", row(far));
    assert_eq!((row(far)[3].as_str(), row(far)[4].as_str()), ("?", "?"));
}

#[test]
fn what_a_foreign_country_keeps_to_itself_shows_nowhere_in_the_players_panels() {
    let db = base_db();
    let hosts = [None, Some(Fx::from_ratio(30, 100))].map(|rate| {
        let mut host = run_host(&db);
        let snapshot = host.view().latest().snapshot.clone();
        let far = farthest_from(&snapshot, country(&snapshot, "ita"));
        if let Some(rate) = rate {
            host.view()
                .submit(issuer_of(far), 1_000_000, SetTaxRate { country: far, rate })
                .expect("its own order");
        }
        host.step(1);
        host.frame(Duration::ZERO);
        (host, far)
    });
    let shown = hosts.map(|(host, far)| {
        let snapshot = host.view().latest().snapshot.clone();
        let ita = country(&snapshot, "ita");
        let rate = snapshot
            .table::<CountryTable>()
            .and_then(|countries| countries.get_tax_rate(far))
            .expect("a rate");
        let (_, texts, tooltips) = panel_of(&db, &host, ita, far);
        (rate, (texts, tooltips, table_of(&db, &snapshot, ita)))
    });
    assert_ne!(shown[0].0, shown[1].0, "the two worlds differ");
    assert_eq!(shown[0].1, shown[1].1);
}

#[test]
fn the_expressions_of_the_definition_read_what_the_player_knows() {
    let db = base_db();
    let host = run_host(&db);
    let published = host.view().latest();
    let snapshot = published.snapshot.clone();
    let ita = country(&snapshot, "ita");
    let fra = country(&snapshot, "fra");
    let columns = ColumnMap::from_schema(&rule_schema().expect("a schema"));
    let mut data = ClientSnapshot::new(published, &columns);
    let tax_rate = ColumnRef {
        table: "country",
        column: "tax_rate",
    };
    let treasury = ColumnRef {
        table: "country",
        column: "treasury",
    };
    assert_eq!(data.read(tax_rate, ita.index()), None, "nobody plays yet");

    data.player = Some(ita);
    assert!(data.read(tax_rate, ita.index()).is_some());
    assert_eq!(data.read(tax_rate, fra.index()), None);
    let known = with_country_view(&snapshot, ita.index(), |view| {
        view.known(CountryTable::TREASURY, fra)
            .expect("readable")
            .value()
    })
    .expect("a view");
    assert_eq!(
        data.read(treasury, fra.index()),
        known.map(parva_rules::Value::Fx)
    );
}

/// The first land or water row whose kind and owner `wanted` accepts.
fn province_where(snapshot: &Snapshot, wanted: impl Fn(u8, CountryId) -> bool) -> u32 {
    let provinces = snapshot.table::<ProvinceTable>().expect("provinces");
    provinces
        .ids()
        .find(|id| {
            let kind = provinces.get_kind(*id).expect("a kind");
            wanted(kind, provinces.get_owner(*id).expect("an owner"))
        })
        .expect("such a province")
        .index()
}

#[test]
fn land_nobody_owns_may_be_under_siege_and_water_may_not() {
    let db = base_db();
    let host = run_host(&db);
    let snapshot = host.view().latest().snapshot.clone();
    let ita = country(&snapshot, "ita");

    let unowned = province_where(&snapshot, |kind, owner| {
        kind == KIND_LAND && owner.is_none()
    });
    let (panels, texts, _) = panel_at(&db, &host, ita, unowned);
    assert_eq!(panels.details().expect("a province").besieger, None);
    assert!(texts.contains("Siege: ?"), "{texts}");

    let water = province_where(&snapshot, |kind, _| kind != KIND_LAND);
    let (panels, _, _) = panel_at(&db, &host, ita, water);
    assert_eq!(
        panels.details().expect("a province").besieger,
        Some(String::new())
    );
}

/// An army of the player's standing abroad makes its province read as it is (ADR-031): the
/// panel names who besieges it. While the army is on its way there, nobody knows.
#[test]
fn the_players_siege_abroad_names_the_besieger() {
    let db = base_db();
    let mut host = Host::new(new_sim(&db, SEED), paused_config()).expect("the host starts");
    let snapshot = host.view().latest().snapshot.clone();
    let (ita, fra) = (country(&snapshot, "ita"), country(&snapshot, "fra"));
    let provinces = snapshot.table::<ProvinceTable>().expect("provinces");
    let border = borders()
        .expect("the map")
        .iter()
        .enumerate()
        .filter(|(row, _)| {
            let id = SimProvinceId::new(u32::try_from(*row).expect("a row"), 0);
            provinces.get_owner(id) == Some(ita)
        })
        .flat_map(|(_, next)| next)
        .map(|row| SimProvinceId::new(*row, 0))
        .find(|id| {
            provinces.get_owner(*id) == Some(fra) && provinces.get_kind(*id) == Some(KIND_LAND)
        })
        .expect("a border with France");
    let army = snapshot
        .table::<ArmyTable>()
        .and_then(|armies| armies.by_owner(ita).first().copied())
        .expect("an army");
    host.view()
        .submit(
            issuer_of(ita),
            1,
            DeclareWar {
                aggressor: ita,
                target: fra,
            },
        )
        .expect("a war");
    host.step(1);
    host.frame(Duration::ZERO);
    host.view()
        .submit(
            issuer_of(ita),
            2,
            MoveArmy {
                army,
                destination: border,
            },
        )
        .expect("a march");

    host.step(1);
    host.frame(Duration::ZERO);
    // On the march the army stands nowhere yet: the province is still foreign.
    let marching = host.view().latest().snapshot.clone();
    assert_ne!(
        marching
            .table::<ArmyTable>()
            .and_then(|armies| armies.get_location(army)),
        Some(border),
        "the army is there already"
    );
    let (panels, texts, _) = panel_at(&db, &host, ita, border.index());
    let details = panels.details().expect("a province");
    // The people of a province on the border are seen; its siege is not.
    assert_eq!(details.besieger, None);
    assert!(details.population.value.is_some(), "{details:?}");
    assert!(texts.contains("Siege: ?"), "{texts}");

    let besieger = |host: &Host| {
        host.view()
            .latest()
            .snapshot
            .table::<ProvinceTable>()
            .and_then(|provinces| provinces.get_besieger(border))
    };
    for _ in 0..DAYS_OF_NEWS {
        if besieger(&host) == Some(ita) {
            break;
        }
        host.step(1);
        host.frame(Duration::ZERO);
    }
    assert_eq!(besieger(&host), Some(ita), "the siege never began");
    let (panels, texts, _) = panel_at(&db, &host, ita, border.index());
    let details = panels.details().expect("a province");
    assert_eq!(details.besieger.as_deref(), Some("Italy"), "{details:?}");
    assert!(texts.contains("Besieged by Italy"), "{texts}");
    assert!(details.population.value.is_some(), "{details:?}");
    assert_eq!(details.development.age, 0, "{details:?}");
    // What is not observed of the country that owns it stays closed.
    let owner = details.owner.as_ref().expect("an owner");
    assert_eq!(owner.id, fra);
    assert_eq!((owner.tax_percent, owner.stability), (None, None));
}

/// The panels are the player's: they read the world through what its country knows. Their code
/// names no way to the truth, and every table it takes from the world itself is listed here with
/// what it is read for. It does not follow calls out of these files (the breakdown of the
/// player's own tax efficiency); what the panels show is checked by the tests above.
#[test]
fn the_panel_code_has_no_way_past_what_the_player_knows() {
    let sources = common::manifest_dir().join("src/client");
    let allowed: [(&str, &[&str]); 8] = [
        // The tag of the country a refusal names, which is public.
        ("commands.rs", &["CountryTable"]),
        // No table: the market, population and budget panels read through their view. The one
        // read of the world is `econ::derivation` for the makeup of a price, which this test
        // does not see, made only for a good the view owns.
        ("economy.rs", &[]),
        ("explain.rs", &[]),
        // The player's own choices to answer, and tags, which are public.
        (
            "panels.rs",
            &["PendingChoiceTable", "CountryTable", "CountryTable"],
        ),
        ("sources.rs", &[]),
        ("strings.rs", &[]),
        // The books the knowledge policy is made from (`with_country_view`), and the columns
        // whose versions say when to read again.
        (
            "view.rs",
            &[
                "T",
                "CountryTable",
                "ProvinceTable",
                "ArmyTable",
                "OpinionTable",
                "ProcessTable",
                "CooldownTable",
                "LedgerLineTable",
                "CohortTable",
                "MarketGoodTable",
                "WorkplaceTable",
                "ProvinceTable",
                "CountryTable",
            ],
        ),
        ("widgets.rs", &[]),
    ];
    for (file, tables) in allowed {
        let code = std::fs::read_to_string(sources.join(file)).expect("the source");
        for opening in ["TruthView", "for_devtools", "any_table", ".table()"] {
            assert!(!code.contains(opening), "{file} names `{opening}`");
        }
        let taken: Vec<&str> = code
            .split("table::<")
            .skip(1)
            .map(|rest| rest.split('>').next().unwrap_or(rest))
            .collect();
        assert_eq!(
            taken, tables,
            "{file} takes other tables from the world: read foreign values through the \
             `PlayerView`, or list a read of the player's own or public data here"
        );
    }
}

/// Gives the client `link` as the developer tools share it, their window open or closed.
fn set_tools_open(link: &SharedStrings, open: bool) -> Step {
    let link = link.clone();
    Box::new(move |client, _| {
        link.set_window_open(open);
        client.share_strings(link.clone());
        true
    })
}

/// A mod layer with a button of its own that asks for the debug map, as the HUD's does.
fn debug_asking_mod(name: &str) -> PathBuf {
    let dir = noting_mod(name);
    std::fs::write(
        dir.join("ui").join("patch.jsonc"),
        r#"{ "definitions": [
  { "op": "patch", "kind": "ui_screen", "id": "main",
    "patch": { "children": { "$append": [
      { "kind": "button", "id": "mod_debug", "text": { "key": "mod-note" },
        "style": { "position": "absolute", "left": 320, "top": 150, "width": 260 },
        "on_click": { "action": "map_mode", "args": { "mode": 2 } } } ] } } }
] }"#,
    )
    .expect("written");
    dir
}

#[test]
fn the_debug_map_is_there_only_while_the_developer_tools_are_open() {
    let options = ClientOptions {
        devtools: false,
        ui_layers: vec![debug_asking_mod("client_debug_gate")],
        ..ClientOptions::default()
    };
    let link = SharedStrings::default();
    let content = tool_content(&base_db());
    // Per look: what the map shows and whether the HUD's debug button is on the screen.
    let seen: Rc<RefCell<Vec<(MapMode, bool)>>> = Rc::default();
    let look = || -> Step {
        let seen = Rc::clone(&seen);
        Box::new(move |_, cx| {
            let button = cx.ui.node_by_id("mode_debug").expect("the button");
            let rect = cx.ui.rect(button);
            seen.borrow_mut()
                .push((cx.map.mode(), rect.w > 0.0 && rect.h > 0.0));
            true
        })
    };
    let ask = |id: &'static str| -> Step {
        Box::new(move |_, cx| {
            let node = cx.ui.node_by_id(id).expect("the button");
            let rect = cx.ui.rect(node);
            let (x, y) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
            let _ = cx.ui.handle(&InputEvent::PointerMoved { x, y });
            for pressed in [true, false] {
                let _ = cx.ui.handle(&InputEvent::PointerButton {
                    button: PointerButton::Left,
                    pressed,
                    x,
                    y,
                    modifiers: Modifiers::default(),
                });
            }
            true
        })
    };
    let choose = || -> Step {
        Box::new(|client, cx| {
            client.set_mode(cx, ModeKind::Debug);
            true
        })
    };
    // What the knowledge panel of the tools asks for: the truth against what is known.
    let compare = || -> Step {
        let (link, content) = (link.clone(), Arc::clone(&content));
        Box::new(move |_, cx| {
            let ita = country(&cx.host.latest().snapshot, "ita");
            SandboxKnowledge::new(Arc::clone(&content), link.clone()).paint(Some(MapRequest {
                observer: ita.index(),
                layer: MapLayer::KnownDiffers,
            }));
            true
        })
    };
    let steps: Vec<Step> = vec![
        // No developer tools at all: no button, and neither a layer's button nor the client's
        // own call gets the mode.
        look(),
        ask("mod_debug"),
        look(),
        choose(),
        look(),
        // Attached and closed: the same.
        set_tools_open(&link, false),
        ask("mod_debug"),
        look(),
        // Open: the button shows, and it gives the mode.
        set_tools_open(&link, true),
        look(),
        ask("mode_debug"),
        look(),
        // Closed with the mode on: the map leaves it, and does not go back to it.
        set_tools_open(&link, false),
        look(),
        set_tools_open(&link, true),
        look(),
        ask("mod_debug"),
        look(),
        // The comparison a panel of the tools painted goes with their window, for good.
        ask("mode_political"),
        compare(),
        look(),
        set_tools_open(&link, false),
        look(),
        set_tools_open(&link, true),
        look(),
    ];
    if run_steps(&options, SIZE, steps, "debug-gate").is_none() {
        return;
    }
    let (closed, open, on) = (
        (MapMode::Political, false),
        (MapMode::Political, true),
        (MapMode::Debug, true),
    );
    assert_eq!(
        *seen.borrow(),
        [
            closed, closed, closed, closed, open, on, closed, open, on, on, closed, open
        ]
    );
    assert_eq!(link.map_request(), None);
}

/// The window's state is the tools' own: the key that shows and hides them toggles the overlay.
#[test]
fn the_developer_tools_say_whether_their_window_is_open() {
    let options = ClientOptions::default();
    let game = new_game(&options).expect("the game");
    for start_visible in [false, true] {
        let (mut tools, _, link) = developer_tools(
            CommandPort::new(),
            &game.db,
            text_layers(&options),
            &game.country_tags(),
            start_visible,
        )
        .expect("the developer tools");
        assert_eq!(link.window_open(), start_visible);
        tools.toggle();
        assert_eq!(link.window_open(), !start_visible);
        tools.toggle();
        assert_eq!(link.window_open(), start_visible);
        // An overlay that failed is dropped by the application: its window is gone.
        if !start_visible {
            tools.toggle();
        }
        drop(tools);
        assert!(!link.window_open());
    }
}

#[test]
fn the_news_age_map_is_the_players_and_an_order_about_a_foreign_province_is_refused() {
    let options = ClientOptions {
        devtools: false,
        ..ClientOptions::default()
    };
    let link = SharedStrings::default();
    let content = tool_content(&base_db());
    let seen: Rc<RefCell<Vec<(MapMode, bool)>>> = Rc::default();
    let refused: Rc<RefCell<Option<Attempt>>> = Rc::default();
    // What the map shows, and whether it is the player's news age.
    let look = |seen: &Rc<RefCell<Vec<(MapMode, bool)>>>| -> Step {
        let seen = Rc::clone(seen);
        Box::new(move |client, cx| {
            let published = cx.host.latest();
            let wanted = knowledge_values(
                &published.snapshot,
                MapRequest {
                    observer: client.player().expect("a player").index(),
                    layer: MapLayer::NewsAge,
                },
            )
            .expect("values");
            assert!(wanted.iter().any(|age| *age > 0), "{wanted:?}");
            let shown: Vec<u32> = graph()
                .expect("the map")
                .provinces()
                .iter()
                .map(|province| cx.map.facts(province.id).expect("facts").value)
                .collect();
            seen.borrow_mut().push((cx.map.mode(), shown == wanted));
            true
        })
    };
    let mode = |mode: ModeKind| -> Step {
        Box::new(move |client, cx| {
            client.set_mode(cx, mode);
            true
        })
    };
    let paint: Step = {
        let link = link.clone();
        Box::new(move |client, _| {
            link.set_window_open(true);
            client.share_strings(link.clone());
            let ita = client.player().expect("a player");
            SandboxKnowledge::new(Arc::clone(&content), link.clone()).paint(Some(MapRequest {
                observer: ita.index(),
                layer: MapLayer::KnownDiffers,
            }));
            true
        })
    };
    let mut asked = false;
    let order: Step = {
        let refused = Rc::clone(&refused);
        Box::new(move |client, cx| {
            *refused.borrow_mut() = Some(client.issue_tax(cx, true));
            true
        })
    };
    let steps: Vec<Step> = vec![
        Box::new(move |_, cx| {
            if !asked {
                asked = cx.host.step(60).is_ok();
            }
            cx.host.latest().tick >= 60
        }),
        mode(ModeKind::NewsAge),
        look(&seen),
        paint,
        look(&seen),
        // The player picks the mode already chosen: the map is the player's again.
        mode(ModeKind::NewsAge),
        look(&seen),
        mode(ModeKind::Political),
        look(&seen),
        select_capital("fra"),
        order,
    ];
    let Some((shown, _)) = run_steps(&options, SIZE, steps, "news-map") else {
        return;
    };
    let news = MapMode::Data {
        max: NEWS_AGE_RAMP_MAX,
    };
    assert_eq!(
        *seen.borrow(),
        [
            (news, true),
            (MapMode::Debug, false),
            (news, true),
            (MapMode::Political, false)
        ]
    );
    let refused = refused.borrow();
    let Some(Attempt::Refused(Status::Refused(why))) = refused.as_ref() else {
        panic!("{refused:?}");
    };
    assert_eq!(why.key, "command.not_your_country");
    assert!(why.params.is_empty() && why.causes.is_empty(), "{why:?}");
    assert!(shown.texts.contains("Tax rate ?"), "{}", shown.texts);
}

// --- the market, population and budget panels ------------------------------------------------------

/// The panels of `player` with `side` shown on the right and the province at `row` selected,
/// updated until their tables have laid their rows out.
fn side_panels(
    db: &ContentDb,
    view: &HostView,
    player: CountryId,
    row: Option<u32>,
    side: SidePanel,
) -> (Panels, Ui) {
    sized_side_panels(db, view, player, row, side, (1280.0, 800.0))
}

/// [`side_panels`] in a window of `size`, narrow below the width the client takes as narrow.
fn sized_side_panels(
    db: &ContentDb,
    view: &HostView,
    player: CountryId,
    row: Option<u32>,
    side: SidePanel,
    size: (f32, f32),
) -> (Panels, Ui) {
    let map = baked_map().expect("the map");
    let mut panels = Panels::new(0, &base_layers()).expect("the panels");
    let mut ui = Ui::new(size.0, size.1, 1.0);
    panels.build(&mut ui).expect("the definition builds");
    assert!(panels.missing_text_keys().is_empty());
    panels.show_side_panel(side);
    let notices = NoticeLog::default();
    let answered = BTreeMap::new();
    for _ in 0..3 {
        let frame = Frame {
            db,
            host: view,
            map,
            published: view.latest(),
            player: Some(player),
            selected: row.map(|row| map.graph().provinces()[row as usize].id),
            mode: ModeKind::Political,
            debug_column: 0,
            tools_open: false,
            speed: SpeedRow {
                paused: true,
                level: 2,
            },
            status: None,
            notices: &notices,
            answered: &answered,
            held: false,
            narrow: size.0 < NARROW_WIDTH,
        };
        panels.update(&mut ui, &frame);
        ui.layout(&mut Fixed);
    }
    (panels, ui)
}

/// The rows of the table with the id `id`, as the pool of the table holds them: the row of the
/// source each shows and its tooltip.
fn table_rows(ui: &Ui, id: &str) -> Vec<(usize, Option<parva_ui::TooltipContent>)> {
    let node = ui.node_by_id(id).expect("the table");
    let table = ui
        .table_ids()
        .filter_map(|table| ui.table(table))
        .find(|table| table.node() == node)
        .expect("a table widget");
    (0..table.pool_rows())
        .filter_map(|slot| {
            let tooltip = ui
                .tree()
                .data(table.row_node(slot)?)
                .and_then(|data| data.interact.tooltip.as_deref())
                .cloned();
            Some((table.slot_source_row(slot)?, tooltip))
        })
        .collect()
}

fn capital_row(snapshot: &Snapshot, of: CountryId) -> u32 {
    snapshot
        .table::<CountryTable>()
        .and_then(|countries| countries.get_capital(of))
        .expect("a capital")
        .index()
}

/// A country whose capital lies in a market `player` has no province in.
fn without_a_share_of(snapshot: &Snapshot, player: CountryId) -> CountryId {
    let map = snapshot.resource::<MarketMap>().expect("the markets");
    let provinces = snapshot.table::<ProvinceTable>().expect("provinces");
    let own: BTreeSet<u32> = provinces
        .by_owner(player)
        .iter()
        .map(|id| map.market_of[id.index() as usize])
        .collect();
    snapshot
        .table::<CountryTable>()
        .expect("countries")
        .ids()
        .find(|id| {
            let market = map.market_of[capital_row(snapshot, *id) as usize];
            market != NO_MARKET && !own.contains(&market)
        })
        .expect("a market abroad")
}

#[test]
fn the_price_tooltip_lists_the_items_of_explain_why() {
    let db = base_db();
    let mut host = HostHandle::spawn(new_sim(&db, SEED), paused_config()).expect("the host starts");
    host.step(DAYS_OF_NEWS).expect("a step request");
    wait_for_tick_after(&host, DAYS_OF_NEWS - 1);
    let file = common::scratch("price_tooltip").join("prices.prvs");
    save::save_game(&mut host, &db, &file, None).expect("the game saves");
    let file = file.to_str().expect("a UTF-8 path");
    let snapshot = host.latest().snapshot.clone();
    let ita = country(&snapshot, "ita");
    let (panels, ui) = side_panels(
        &db,
        host.view(),
        ita,
        Some(capital_row(&snapshot, ita)),
        SidePanel::Market,
    );
    let l10n = panels.l10n();
    let market = panels.market();
    assert_eq!(market.goods.len(), 6, "{market:?}");

    // The rows on screen carry the makeup of the row of the source they show.
    let rows = table_rows(&ui, "market");
    assert_eq!(rows.len(), market.goods.len(), "{rows:?}");
    for (source, tooltip) in rows {
        assert_eq!(tooltip.as_ref(), Some(&*market.tooltips[source]));
    }

    let amount =
        |value: &serde_json::Value| parse_fx(value.as_str().expect("a value")).expect("a number");
    let mut active = 0;
    for (index, (good, tooltip)) in market.goods.iter().zip(&market.tooltips).enumerate() {
        let cell = format!("market_good:{good}:price");
        let out = common::sandbox(&["explain", file, "--why", &cell, "--format", "json"]);
        assert_eq!(out.code, 0, "{}", out.stdout);
        let document = document(&out);
        let explanation = &document["result"]["explanation"];
        let tree = &explanation["tree"];
        let price = strings::number(l10n, amount(&explanation["value"]["value"]), 4);
        // The cell of the table, the head of the tooltip and its last line are that price.
        assert_eq!(
            market.rows[index].cells[1],
            strings::number(l10n, amount(&explanation["value"]["value"]), 2)
        );
        let parts = tree["children"].as_array().expect("the parts of a price");
        let [previous, target, share, _] = parts.as_slice() else {
            panic!("{tree}");
        };
        let body = tooltip.body.as_deref().expect("a body");
        let previous = strings::number(l10n, amount(&previous["value"]), 4);
        assert!(
            body.starts_with(&format!("{price} now; {previous} before")),
            "{body}"
        );

        let items = target["children"].as_array().expect("the items");
        assert_eq!(tooltip.lines.len(), items.len() + 3, "{tooltip:?}");
        for (item, line) in items.iter().zip(&tooltip.lines) {
            let kind = item["kind"].as_str().expect("a kind");
            let value = amount(&item["value"]);
            let name = item["text"]
                .as_str()
                .and_then(|text| text.split_once(": "))
                .map(|(id, _)| strings::text(l10n, &format!("price_modifier-{id}-name")));
            match kind {
                "contribution" => {
                    active += 1;
                    assert!(line.text.contains(&name.expect("a modifier")), "{line:?}");
                    // Both modifiers of the content are shares of the price.
                    let share = strings::signed_percent(l10n, value);
                    assert!(line.text.contains(&share), "{share} in {line:?}");
                }
                "inactive" => {
                    assert!(line.text.contains(&name.expect("a modifier")), "{line:?}");
                    assert!(line.text.ends_with("inactive"), "{line:?}");
                }
                _ => {
                    let value = strings::number(l10n, value, 4);
                    assert!(line.text.ends_with(&value), "{value} in {line:?}");
                }
            }
        }
        let [goal, part, result] = &tooltip.lines[items.len()..] else {
            panic!("{tooltip:?}");
        };
        let goal_value = strings::number(l10n, amount(&target["value"]), 4);
        assert!(goal.text.ends_with(&goal_value), "{goal:?}");
        let part_value = strings::percent(l10n, amount(&share["value"]));
        assert!(part.text.ends_with(&part_value), "{part:?}");
        assert!(result.text.ends_with(&price), "{result:?}");
    }
    assert!(active > 0, "no price modifier applied anywhere");
}

#[test]
fn the_market_population_and_budget_panels_show_what_is_known() {
    let db = base_db();
    let host = run_host(&db);
    let view = host.view();
    let snapshot = view.latest().snapshot.clone();
    let ita = country(&snapshot, "ita");
    let far = without_a_share_of(&snapshot, ita);

    // The market of the player's own land is read as it is.
    let (panels, ui) = side_panels(&db, &view, ita, None, SidePanel::Market);
    let own = panels.market().clone();
    assert_eq!(own.news, "Prices are current.");
    for row in &own.rows {
        assert!(row.cells.iter().all(|cell| cell != "?"), "{row:?}");
    }
    let shown = texts_under(&ui, "market_panel");
    for wanted in ["Market of", "Prices are current.", "Grain", "quarter"] {
        assert!(shown.contains(wanted), "`{wanted}` is not in {shown}");
    }

    // The price of a market abroad is news, and what is on offer there is not known.
    let row = capital_row(&snapshot, far);
    let (panels, ui) = side_panels(&db, &view, ita, Some(row), SidePanel::Market);
    let abroad = panels.market();
    assert_ne!(abroad.title, own.title);
    assert!(abroad.news.ends_with("days old."), "{}", abroad.news);
    for (row, tooltip) in abroad.rows.iter().zip(&abroad.tooltips) {
        assert_ne!(row.cells[1], "?", "{row:?}");
        assert_eq!(&row.cells[2..], ["?", "?"], "{row:?}");
        assert!(tooltip.lines.is_empty(), "{tooltip:?}");
        assert!(
            tooltip
                .body
                .as_deref()
                .is_some_and(|body| body.ends_with('?'))
        );
    }
    assert!(texts_under(&ui, "market_panel").contains('?'));

    let l10n = panels.l10n();
    let map = baked_map().expect("the map");
    let (people, people_abroad, money, money_abroad) =
        with_country_view(&snapshot, ita.index(), |view| {
            let query = PanelQuery {
                l10n,
                db: &db,
                map,
                view,
            };
            (
                population_panel(&query, ita),
                population_panel(&query, far),
                budget_panel(&query, ita, Some(Fx::from_ratio(1, 10))),
                budget_panel(&query, far, None),
            )
        })
        .expect("a view");
    assert!(!people.rows.is_empty() && !people_abroad.rows.is_empty());
    assert!(!people.work.ends_with('?'), "{}", people.work);
    assert!(people.rows.iter().all(|row| row.cells[2] == "now"));
    assert!(people.rows.iter().all(|row| row.cells[3] != "?"));
    assert!(people_abroad.work.ends_with('?'), "{}", people_abroad.work);
    assert!(
        people_abroad.title.contains("days ago)"),
        "{}",
        people_abroad.title
    );
    // Some of it borders on the player's land and reads as it is; the rest is news. Who works
    // there is nobody else's to know.
    let abroad_rows = &people_abroad.rows;
    assert!(abroad_rows.iter().all(|row| row.cells[3] == "?"));
    assert!(abroad_rows.iter().any(|row| row.cells[2].ends_with(" d")));

    // The strata and the income and expenses are the country's own books.
    assert_eq!(people.classes.len(), 3, "{:?}", people.classes);
    assert!(
        people
            .classes
            .iter()
            .flat_map(|row| &row.cells)
            .all(|cell| cell != "?")
    );
    assert!(
        people_abroad
            .classes
            .iter()
            .all(|row| row.cells[1..].iter().all(|cell| cell == "?")),
        "{:?}",
        people_abroad.classes
    );
    assert_eq!(money.lines.len(), 6, "{:?}", money.lines);
    assert!(
        money
            .lines
            .iter()
            .flat_map(|row| &row.cells)
            .all(|cell| cell != "?")
    );
    assert!(
        money_abroad
            .lines
            .iter()
            .all(|row| row.cells[1..] == ["?", "?"]),
        "{:?}",
        money_abroad.lines
    );
    for (index, reason) in [Reason::OPENING, TAX, UPKEEP, SPENDING, CONSTRUCTION, EVENT]
        .into_iter()
        .enumerate()
    {
        let line = ledger::line(
            snapshot.as_world(),
            CountryTable::treasury_cell(ita),
            reason,
        )
        .unwrap_or_default();
        assert_eq!(
            money.lines[index].cells[1..],
            [
                strings::number(l10n, line.current, 1),
                strings::number(l10n, line.previous, 1)
            ],
            "{reason:?}"
        );
    }
    // The opening balance and what the month added are the treasury: no reason is left out.
    let cell = CountryTable::treasury_cell(ita);
    let sum: Fx = [Reason::OPENING, TAX, UPKEEP, SPENDING, CONSTRUCTION, EVENT]
        .into_iter()
        .filter_map(|reason| ledger::line(snapshot.as_world(), cell, reason))
        .map(|line| line.current)
        .sum();
    assert_eq!(Some(sum), ledger::balance(snapshot.as_world(), cell));

    let value = |panel: &sandbox::client::economy::BudgetPanel, item: &str| {
        panel
            .rows
            .iter()
            .find(|row| row.cells[0] == item)
            .map(|row| row.cells[1].clone())
            .unwrap_or_else(|| panic!("no `{item}` line"))
    };
    assert!(
        money.rows.iter().all(|row| row.cells[1] != "?"),
        "{money:?}"
    );
    for item in ["Tax rate", "Tax efficiency", "Stability"] {
        assert_eq!(value(&money_abroad, item), "?", "{item}");
    }
    assert_ne!(value(&money_abroad, "Treasury"), "?");

    // Each panel is drawn in its place, and the country table makes way for it.
    for (side, id, wanted) in [
        (SidePanel::Population, "population_panel", "At work:"),
        (SidePanel::Budget, "budget_panel", "Treasury"),
    ] {
        let (_, ui) = side_panels(&db, &view, ita, None, side);
        let shown = texts_under(&ui, id);
        assert!(shown.contains(wanted), "`{wanted}` is not in {shown}");
        assert_eq!(texts_under(&ui, "country_panel"), "");
        let tables = match side {
            SidePanel::Population => ["population", "classes"],
            _ => ["budget", "budget_lines"],
        };
        for table in tables {
            assert!(!table_rows(&ui, table).is_empty(), "{table} has no rows");
        }
    }
}

#[test]
fn the_price_and_population_maps_are_painted_from_what_the_player_knows() {
    let db = base_db();
    let host = run_host(&db);
    let snapshot = host.view().latest().snapshot.clone();
    let ita = country(&snapshot, "ita");
    let provinces = snapshot.table::<ProvinceTable>().expect("provinces");
    let goods = snapshot.table::<MarketGoodTable>().expect("market goods");
    let map = snapshot.resource::<MarketMap>().expect("the markets");

    let known = |id| {
        with_country_view(&snapshot, ita.index(), |view| {
            view.known(ProvinceTable::POPULATION, id)
                .expect("readable")
                .value()
        })
        .expect("a view")
    };
    let people = economy_values(&snapshot, ita.index(), EconomyLayer::Population).expect("values");
    for (id, value) in provinces.ids().zip(&people) {
        assert_eq!(*value, known(id).map_or(ECONOMY_UNKNOWN, population_value));
    }

    // The price of the first good, per market: the same on every province of it, and as old as
    // news of that market is.
    let prices = economy_values(&snapshot, ita.index(), EconomyLayer::Price(0)).expect("values");
    let base = Fx::from_ratio(3, 10);
    let mut stale = 0;
    for (row, value) in prices.iter().enumerate() {
        let market = map.market_of[row];
        if market == NO_MARKET {
            assert_eq!(*value, ECONOMY_UNKNOWN);
            continue;
        }
        let id = goods
            .ids()
            .find(|id| {
                goods.get_market(*id).expect("a market").index() == market
                    && goods.get_good(*id) == Some(0)
            })
            .unwrap_or(MarketGoodId::NONE);
        let told = with_country_view(&snapshot, ita.index(), |view| {
            view.known(MarketGoodTable::PRICE, id).expect("readable")
        })
        .expect("a view");
        assert_eq!(
            *value,
            told.value()
                .map_or(ECONOMY_UNKNOWN, |price| price_value(price, base))
        );
        let truth = price_value(goods.get_price(id).expect("a price"), base);
        stale += usize::from(truth != *value);
    }
    assert!(stale > 0, "every market reads as it is");

    // The client paints them, and choosing the price map again moves to the next good.
    let seen: Rc<RefCell<Vec<(MapMode, bool, String)>>> = Rc::default();
    let look = |layer: EconomyLayer| -> Step {
        let seen = Rc::clone(&seen);
        Box::new(move |client, cx| {
            let published = cx.host.latest();
            let observer = client.player().expect("a player").index();
            let wanted = economy_values(&published.snapshot, observer, layer).expect("values");
            let shown: Vec<u32> = graph()
                .expect("the map")
                .provinces()
                .iter()
                .map(|province| cx.map.facts(province.id).expect("facts").value)
                .collect();
            seen.borrow_mut()
                .push((cx.map.mode(), shown == wanted, texts_under(cx.ui, "hud")));
            true
        })
    };
    let press = |id: &'static str| -> Step {
        Box::new(move |_, cx| {
            let rect = cx.ui.rect(cx.ui.node_by_id(id).expect("the button"));
            let (x, y) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
            let _ = cx.ui.handle(&InputEvent::PointerMoved { x, y });
            for pressed in [true, false] {
                let _ = cx.ui.handle(&InputEvent::PointerButton {
                    button: PointerButton::Left,
                    pressed,
                    x,
                    y,
                    modifiers: Modifiers::default(),
                });
            }
            true
        })
    };
    let side: Rc<RefCell<Vec<SidePanel>>> = Rc::default();
    let chosen = || -> Step {
        let side = Rc::clone(&side);
        Box::new(move |client, _| {
            side.borrow_mut().push(client.panels().side_panel());
            true
        })
    };
    let steps: Vec<Step> = vec![
        press("mode_price"),
        look(EconomyLayer::Price(0)),
        press("mode_price"),
        look(EconomyLayer::Price(1)),
        press("mode_population"),
        look(EconomyLayer::Population),
        press("panel_market"),
        chosen(),
        press("panel_population"),
        chosen(),
        press("panel_budget"),
        chosen(),
        press("panel_countries"),
        chosen(),
    ];
    let Some((_, _)) = run_steps(&ClientOptions::default(), SIZE, steps, "economy-maps") else {
        return;
    };
    let mode = MapMode::Data {
        max: ECONOMY_RAMP_MAX,
    };
    let seen = seen.borrow();
    let wanted = ["Price of Grain", "Price of Timber", "People per province"];
    assert_eq!(seen.len(), wanted.len());
    for ((shown_mode, painted, hud), wanted) in seen.iter().zip(wanted) {
        assert_eq!((*shown_mode, *painted), (mode, true), "{wanted}");
        assert!(hud.contains(wanted), "`{wanted}` is not in {hud}");
    }
    assert_eq!(
        *side.borrow(),
        [
            SidePanel::Market,
            SidePanel::Population,
            SidePanel::Budget,
            SidePanel::Countries
        ]
    );
}

#[test]
fn every_side_panel_stays_inside_the_smallest_window_with_its_tables() {
    let db = base_db();
    let host = run_host(&db);
    let view = host.view();
    let ita = country(&view.latest().snapshot, "ita");
    let (width, height) = (SMALLEST.0 as f32, SMALLEST.1 as f32);
    for (side, panel, tables) in [
        (
            SidePanel::Countries,
            "country_panel_narrow",
            &["countries_narrow"][..],
        ),
        (SidePanel::Market, "market_panel", &["market"]),
        (
            SidePanel::Population,
            "population_panel",
            &["classes", "population"],
        ),
        (
            SidePanel::Budget,
            "budget_panel",
            &["budget", "budget_lines"],
        ),
    ] {
        let (_, ui) = sized_side_panels(&db, &view, ita, None, side, (width, height));
        for id in tables.iter().chain([&panel]) {
            let rect = ui.rect(ui.node_by_id(id).expect("the node"));
            assert!(
                rect.x + rect.w <= width && rect.y + rect.h <= height,
                "{id} leaves the window: {rect:?}"
            );
            // Room for a header and a row at least: the rest scrolls.
            assert!(rect.h >= 48.0, "{id}: {rect:?}");
        }
    }
}
