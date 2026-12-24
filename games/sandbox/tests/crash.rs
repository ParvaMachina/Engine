//! A simulation that fails leaves a crash bundle (ADR-022): the replay of a
//! failure the simulation made reproduces it, and the replay of a fault injected
//! by `--inject-fault` ends before the fault and replays cleanly.

mod common;

use std::path::{Path, PathBuf};

use common::*;
use parva_cli::{BoxError, ContentLayer, Game, SimStart};
use parva_content::{ContentCompiler, ContentDb};
use parva_save::{Limits, TableRegistry, dump_json};
use parva_sim::{Access, ApplyCtx, Schedule, Sim, SystemError, SystemSpec};
use sandbox::SandboxGame;
use sandbox::sim::assemble;
use sandbox::sim::tables::ProvinceTable;
use serde_json::Value;

/// The tick the run fails on.
const FAULT_TICK: u64 = 100;

fn fail(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if ctx.tick() == FAULT_TICK {
        return Err(SystemError::Failed("a broken rule".to_owned()));
    }
    Ok(())
}

/// The sandbox with a system that fails: a bug in the simulation.
struct BrokenGame;

impl Game for BrokenGame {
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

    fn content_registry(&self, content: &ContentDb) -> Result<TableRegistry, BoxError> {
        SandboxGame.content_registry(content)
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
            "broken",
            Schedule::daily(),
            Access::new().read::<ProvinceTable>(),
            fail,
        ))?;
        Ok(builder.build(world)?)
    }
}

/// Runs `game` to the failure and returns the replay of its crash bundle and the
/// error details.
fn crash(game: &dyn Game, dir: &Path, extra: &[&str]) -> (PathBuf, Value) {
    let mut args = vec![
        "run",
        "--headless",
        "--ticks",
        "200",
        "--seed",
        "1",
        "--data-dir",
        text(dir),
        "--format",
        "json",
    ];
    args.extend_from_slice(extra);
    let out = run_on(game, &args);
    assert_eq!(out.code, 1, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["error"]["code"], "sim.failed");
    let details = value["error"]["details"].clone();
    assert_eq!(details["tick"], FAULT_TICK);
    let bundle = PathBuf::from(
        details["crash_bundle"]["directory"]
            .as_str()
            .expect("a crash bundle"),
    );
    assert!(bundle.starts_with(dir), "{}", bundle.display());
    (bundle.join("replay.prvr"), details)
}

#[test]
fn an_injected_fault_leaves_a_bundle_that_replays_cleanly() {
    let dir = scratch("crash_injected");
    let (replay, details) = crash(
        &SandboxGame,
        &dir,
        &["--mode", "dev", "--inject-fault", "panic@100"],
    );
    assert_eq!(details["injected"], true);
    let out = sandbox(&["replay", text(&replay), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let result = document(&out)["result"].clone();
    assert_eq!(result["verified"], true);
    assert_eq!(result["end_tick"], FAULT_TICK);
}

#[test]
fn the_bundle_of_a_failing_simulation_reproduces_the_failure() {
    let dir = scratch("crash_real");
    let (replay, details) = crash(&BrokenGame, &dir, &[]);
    assert_ne!(details["injected"], true);
    let out = run_on(&BrokenGame, &["replay", text(&replay), "--format", "json"]);
    assert_eq!(out.code, 1, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["error"]["code"], "sim.failed");
    let message = value["error"]["message"].as_str().expect("a message");
    assert!(
        message.contains("system `broken` failed: a broken rule"),
        "{message}"
    );
    // It gets as far as the tick that fails.
    assert_eq!(value["result"]["end_tick"], FAULT_TICK + 1);
}

#[test]
fn the_save_of_a_crash_bundle_carries_the_content_ids_and_loads() {
    let dir = scratch("crash_save");
    // A hosted run keeps the last published state for its bundle.
    let (replay, _) = crash(&BrokenGame, &dir, &["--autosave"]);
    let save = replay.with_file_name("recovery.prvs");
    let bytes = std::fs::read(&save).expect("the bundle holds a save");
    let dump = dump_json(bytes, &Limits::default()).expect("the save dumps");
    assert!(
        dump["content_ids"]["event"]
            .as_array()
            .is_some_and(|ids| !ids.is_empty()),
        "{}",
        dump["content_ids"]
    );
    let out = sandbox(&[
        "run",
        "--ticks",
        "1",
        "--from-save",
        text(&save),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    // The bundle's replay starts from that save.
    let out = run_on(&BrokenGame, &["replay", text(&replay), "--format", "json"]);
    let value = document(&out);
    assert_eq!(value["error"]["code"], "sim.failed", "{}", out.stdout);
}
