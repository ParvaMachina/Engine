//! The windowed client without a window (the `client` feature).
//!
//! The smoke run drives the whole frame loop offscreen (lavapipe in the container). Without a
//! usable adapter it skips with a message; `PARVA_REQUIRE_GPU=1` turns a missing adapter into a
//! failure. The other tests need no GPU: the inspector's reflection, the tax edit as a command,
//! the "why not" of a refused order, save and load with the HUD's hash, the explanation tooltip.

#![cfg(feature = "client")]

mod common;

use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

use common::{SEED, base_db, country, new_sim};
use parva_app::HostHandle;
use parva_det::Fx;
use parva_devtools::{CellEdit, EditHandler, TableSource, decode_table, format_cell};
use parva_host::{Host, HostConfig, Speed};
use parva_sim::Sim;
use sandbox::client::commands::{CommandPort, TaxGate, stepped_rate};
use sandbox::client::devtools::{SandboxEdits, SandboxTables};
use sandbox::client::province_panel::ProvincePanel;
use sandbox::client::smoke::{self, SmokeError};
use sandbox::client::world::SimView;
use sandbox::client::{
    ClientMode, ClientOptions, MIN_SMOKE_FRAMES, ProvinceInputs, explain, parse_args,
    province_view, save, wants_client,
};
use sandbox::sim::map::{baked_map, graph};
use sandbox::sim::tables::{CountryTable, ProvinceTable};

fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| value == "1")
}

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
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

#[test]
fn the_smoke_run_draws_the_map_and_the_ui_and_passes_its_script() {
    let options = ClientOptions {
        mode: ClientMode::SmokeOffscreen,
        frames: Some(smoke::DEFAULT_FRAMES),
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
        }
        Err(error) => panic!("the smoke run failed: {error}"),
    }
}

#[test]
fn the_command_line_tells_the_client_from_the_commands() {
    assert!(wants_client(&[]));
    assert!(wants_client(&args(&["--bench"])));
    assert!(wants_client(&args(&[
        "--smoke-offscreen",
        "--frames",
        "120"
    ])));
    assert!(!wants_client(&args(&["run", "--headless", "--years", "1"])));
    assert!(!wants_client(&args(&["schema", "errors"])));

    let options = parse_args(&args(&[
        "--smoke-offscreen",
        "--frames",
        "120",
        "--seed",
        "7",
        "--no-devtools",
    ]))
    .expect("valid flags");
    assert_eq!(options.mode, ClientMode::SmokeOffscreen);
    assert_eq!(options.frames, Some(120));
    assert_eq!(options.seed, 7);
    assert!(!options.devtools);
    assert!(parse_args(&args(&["--frames"])).is_err());
    assert!(parse_args(&args(&["--frames", "many"])).is_err());
    assert!(parse_args(&args(&["--nonsense"])).is_err());

    // A smoke run needs a minimum number of frames; below it is a command line error, in
    // either order of the flags, and the message names the minimum.
    assert_eq!(MIN_SMOKE_FRAMES, 60);
    let below = (MIN_SMOKE_FRAMES - 1).to_string();
    for list in [
        ["--smoke-offscreen", "--frames", below.as_str()],
        ["--frames", below.as_str(), "--smoke-offscreen"],
    ] {
        let message = parse_args(&args(&list)).expect_err("too few frames for a smoke run");
        assert!(message.contains("--frames needs at least 60"), "{message}");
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
    assert!(parse_args(&args(&["--bench-gpu-filler", "0"])).is_err());
    assert!(parse_args(&args(&["--bench-gpu-filler", "lots"])).is_err());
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
    let mut edits = SandboxEdits::new(Arc::clone(&port));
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
    assert!(done.contains("25.0%"), "{done}");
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

    let (breakdown, tooltip) =
        explain::tax_efficiency_tooltip(&snapshot, &db, ita).expect("a breakdown");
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
    assert_eq!(tooltip.lines.len(), modifiers);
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
    assert!(
        nested.lines.iter().any(|line| line.text.contains('=')),
        "{nested:?}"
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

    let saved = save::save_game(&mut host, &db, &file).expect("the game saves");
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
    assert_eq!(loaded.hash, saved.hash);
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
    save::save_game(&mut host, &db, &file).expect("the game saves");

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

#[test]
fn the_province_panel_is_rebuilt_only_when_its_answer_changes() {
    let db = base_db();
    let sim = new_sim(&db, SEED);
    let mut host = Host::new(sim, paused_config()).expect("the host starts");
    let view = host.view();
    let map = baked_map().expect("the map");
    let snapshot = view.latest().snapshot.clone();

    // A country whose own monthly turn comes late in the month, so the first ticks leave it alone.
    let hrv = country(&snapshot, "hrv");
    let capital = snapshot
        .table::<CountryTable>()
        .and_then(|countries| countries.get_capital(hrv))
        .expect("a capital");
    let province = map.graph().provinces()[capital.index() as usize].id;

    let mut ui = parva_ui::Ui::new(1280.0, 800.0, 1.0);
    let root = ui.root();
    let mut panel = ProvincePanel::build(&mut ui, root);
    let mut query_runs = 0;
    let mut update =
        |panel: &mut ProvincePanel, ui: &mut parva_ui::Ui, snapshot: &parva_sim::Snapshot| {
            let sim_view = SimView::new(snapshot, 1, 0);
            panel.update(ui, &sim_view, |_| {
                query_runs += 1;
                province_view(&ProvinceInputs {
                    selected: Some(province),
                    player: None,
                    db: &db,
                    host: &view,
                    map,
                    snapshot,
                })
            })
        };

    assert!(
        update(&mut panel, &mut ui, &snapshot),
        "the first answer is shown"
    );
    assert!(
        panel.text(&ui).contains("Owner: HRV"),
        "{}",
        panel.text(&ui)
    );
    assert!(!update(&mut panel, &mut ui, &snapshot), "nothing changed");

    // Two ticks: other countries take their monthly turn, so columns the panel reads change and
    // the query runs again, but the answer for this province is the same: no rebuild, and a
    // tooltip the player is reading stays open.
    host.step(2);
    host.frame(Duration::ZERO);
    let later = view.latest();
    assert_eq!(later.tick, 2);
    assert!(
        !update(&mut panel, &mut ui, &later.snapshot),
        "the answer did not change"
    );
    assert_eq!(panel.rebuilds(), 1);
    drop(update);
    assert_eq!(
        query_runs, 2,
        "the query ran when the columns changed, not otherwise"
    );
}
