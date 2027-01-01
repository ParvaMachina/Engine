//! `bisect` (ADR-022): a replay that does not reproduce is traced to the first
//! tick that differs, and to the table.
//!
//! The reference build is the sandbox as it is. The faulty build is the same game
//! with one extra system that changes a single cell of the province table on one
//! tick, standing in for a bug that makes a build behave differently. The cell is
//! one the game does not work out again from other tables, so the fault stays.

mod common;

use common::*;
use parva_cli::{BoxError, ContentLayer, Game, SimStart};
use parva_content::{ContentCompiler, ContentDb};
use parva_save::TableRegistry;
use parva_sim::{Access, ApplyCtx, Schedule, Sim, SystemError, SystemSpec};
use sandbox::SandboxGame;
use sandbox::sim::assemble;
use sandbox::sim::tables::{ProvinceId, ProvinceTable};
use serde_json::Value;

/// The tick the faulty build changes a cell on, and the province row it is in.
const FAULT_TICK: u64 = 400;
const FAULT_ROW: u32 = 100;

fn fault(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if ctx.tick() == FAULT_TICK {
        let provinces = ctx.table_mut::<ProvinceTable>()?;
        let id = ProvinceId::new(FAULT_ROW, 0);
        let development = provinces.get_development(id).unwrap_or_default();
        provinces.set_development(id, development + parva_det::Fx::ONE);
    }
    Ok(())
}

/// The sandbox plus a fault: everything but the simulation is the sandbox's own.
struct FaultyGame;

impl Game for FaultyGame {
    fn id(&self) -> &str {
        SandboxGame.id()
    }

    fn version(&self) -> &str {
        SandboxGame.version()
    }

    fn content_compiler(&self) -> Result<ContentCompiler, BoxError> {
        SandboxGame.content_compiler()
    }

    fn default_content_layers(&self) -> Vec<ContentLayer> {
        SandboxGame.default_content_layers()
    }

    fn table_registry(&self) -> Result<TableRegistry, BoxError> {
        SandboxGame.table_registry()
    }

    fn map_fingerprint(&self) -> [u8; 32] {
        SandboxGame.map_fingerprint()
    }

    fn build_sim(
        &self,
        content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError> {
        let (mut builder, world) = assemble(content, seed, start)?;
        builder.add_system(SystemSpec::exclusive(
            "fault",
            Schedule::daily(),
            Access::new().write::<ProvinceTable>(),
            fault,
        ))?;
        Ok(builder.build(world)?)
    }
}

/// Records two years on the reference build: the replay, and the per-table trace.
fn record(dir: &std::path::Path, extra: &[&str]) -> (std::path::PathBuf, std::path::PathBuf) {
    let replay = dir.join("run.prvr");
    let trace = dir.join("run.trace.json");
    let mut args = vec![
        "run",
        "--headless",
        "--years",
        "2",
        "--seed",
        "1",
        "--replay-out",
        text(&replay),
        "--trace-out",
        text(&trace),
        "--format",
        "json",
    ];
    args.extend_from_slice(extra);
    let out = sandbox(&args);
    assert_eq!(out.code, 0, "{}", out.stdout);
    (replay, trace)
}

fn result(out: &Out) -> Value {
    assert_eq!(
        out.code, 0,
        "finding a divergence is a result: {}",
        out.stdout
    );
    let value = document(out);
    assert_eq!(value["ok"], true);
    value["result"].clone()
}

#[test]
fn bisect_names_the_first_diverging_tick_and_the_table() {
    let dir = scratch("bisect_trace");
    let (replay, trace) = record(&dir, &[]);
    let out = run_on(
        &FaultyGame,
        &[
            "bisect",
            text(&replay),
            "--trace",
            text(&trace),
            "--format",
            "json",
        ],
    );
    let result = result(&out);
    assert_eq!(result["diverged"], true);
    assert_eq!(result["tick"], FAULT_TICK);
    assert_eq!(result["exact"], true);
    let tables = result["tables"].as_array().expect("a table list");
    assert_eq!(tables.len(), 1, "{tables:#?}");
    assert_eq!(tables[0]["table"], "province");

    // Below the table: the column, and the rows of the chunk the fault is in.
    assert_eq!(result["level"], "chunk");
    let columns = result["columns"].as_array().expect("a column list");
    assert_eq!(columns.len(), 1, "{columns:#?}");
    assert_eq!(columns[0]["table"], "province");
    assert_eq!(columns[0]["column"], "development");
    let chunks = columns[0]["chunks"].as_array().expect("a chunk list");
    assert_eq!(chunks.len(), 1, "{chunks:#?}");
    let (first, end) = (
        chunks[0]["row_start"].as_u64().expect("a first row"),
        chunks[0]["row_end"].as_u64().expect("an end row"),
    );
    assert!(
        first <= u64::from(FAULT_ROW) && u64::from(FAULT_ROW) < end,
        "the chunk {first}..{end} holds row {FAULT_ROW}"
    );
}

#[test]
fn bisect_without_a_trace_names_a_window_of_ticks() {
    let dir = scratch("bisect_window");
    let (replay, _) = record(&dir, &["--hash-interval", "30"]);
    let out = run_on(&FaultyGame, &["bisect", text(&replay), "--format", "json"]);
    let result = result(&out);
    assert_eq!(result["diverged"], true);
    // Hashes are kept every 30 ticks: the first one at or after the fault differs,
    // and the window opens after the last one that still matched.
    let tick = result["tick"].as_u64().expect("a tick");
    let start = result["window_start"].as_u64().expect("a window start");
    assert_eq!(tick, 420);
    assert_eq!(start, 391);
    assert!(start <= FAULT_TICK && FAULT_TICK <= tick);
    assert_eq!(result["exact"], false);
    assert!(result["tables"].is_null());
}

#[test]
fn bisect_reports_a_replay_the_same_build_reproduces() {
    let dir = scratch("bisect_clean");
    let (replay, trace) = record(&dir, &[]);
    let out = sandbox(&[
        "bisect",
        text(&replay),
        "--trace",
        text(&trace),
        "--format",
        "json",
    ]);
    let result = result(&out);
    assert_eq!(result["diverged"], false);
    assert!(result["tick"].is_null());
}

#[test]
fn replay_verifies_on_the_reference_build_and_fails_on_the_faulty_one() {
    let dir = scratch("replay_verify");
    let (replay, _) = record(&dir, &[]);

    let good = sandbox(&["replay", text(&replay), "--format", "json"]);
    assert_eq!(good.code, 0, "{}", good.stdout);
    assert_eq!(document(&good)["ok"], true);

    let bad = run_on(&FaultyGame, &["replay", text(&replay), "--format", "json"]);
    assert_eq!(bad.code, parva_cli::exit::DIVERGED, "{}", bad.stdout);
    let value = document(&bad);
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "replay.diverged");
}
