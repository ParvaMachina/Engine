//! Golden hashes: a simulated century of the sandbox ends in the same world hash
//! on every machine (ADR-010, ADR-022).
//!
//! The values below are part of the source on purpose: a change of the
//! simulation, the content, the map or the engine that moves one of them is a
//! change of every save and replay made before it, and has to be made knowingly.
//! Update them only together with the change that explains them, and say so in
//! the commit.
//!
//! CI runs this file on Linux, macOS and Windows; the three must agree with
//! these constants, which were produced on Linux.
//!
//! **M2, phase 05:** the AI's orders became commands of the engine's internal
//! lane (`EffectSink::command`): they run one tick boundary after the decision,
//! take part in the world's event queue while they wait, and draw their random
//! numbers as commands do. That moved every value below, on purpose. The values of
//! M1 (seed 1 after a hundred years: `0xdcd7_2158_6899_e464`; after ten:
//! `0x81b1_d755_8a76_294d`) live on in `tests/fixtures/m1`, read through the save
//! migration of a later phase.

mod common;

use std::thread;

use common::*;

/// The world hash after a hundred years from seed 1: `sandbox run --headless
/// --years 100 --seed 1`.
const GOLDEN_SEED_1: u64 = 0x5f43_19d4_4258_2cd3;

/// The same century from seed 2.
const GOLDEN_SEED_2: u64 = 0xdb56_92a6_8f49_d8cf;

/// `(years run, hash after the last tick of the last of them)` of seed 1, so a
/// divergence can be placed in time before it is bisected.
const CHECKPOINTS_SEED_1: [(i32, u64); 4] = [
    (1, 0x1040_bf7f_8881_e75f),
    (10, 0x1212_534c_442c_c142),
    (50, 0x8f04_edda_25b6_5f2d),
    (100, 0x5f43_19d4_4258_2cd3),
];

/// The hashes of seed 2 at the same moments.
const CHECKPOINTS_SEED_2: [(i32, u64); 4] = [
    (1, 0xe797_bc04_629a_5940),
    (10, 0xc4e4_03c3_94af_ef62),
    (50, 0x23ca_e41d_d755_0ba4),
    (100, 0xdb56_92a6_8f49_d8cf),
];

fn century(seed: u64) -> parva_sim::Sim {
    let mut sim = new_sim(&base_db(), seed);
    sim.run_until(ticks_for_years(100)).expect("a century runs");
    sim
}

fn checkpoints(sim: &parva_sim::Sim, expected: &[(i32, u64)]) {
    for (years, hash) in expected {
        let tick = ticks_for_years(*years) - 1;
        let entry = sim
            .hash_log()
            .entries()
            .iter()
            .find(|entry| entry.tick == tick)
            .unwrap_or_else(|| panic!("no hash for tick {tick}"));
        assert_eq!(
            entry.hash, *hash,
            "world hash after {years} year(s) (tick {tick}): got {:#018x}",
            entry.hash
        );
    }
}

#[test]
fn a_century_from_seed_1_ends_in_the_golden_hash() {
    let sim = century(1);
    assert_eq!(
        sim.world().hash(),
        GOLDEN_SEED_1,
        "got {:#018x}",
        sim.world().hash()
    );
    checkpoints(&sim, &CHECKPOINTS_SEED_1);
}

#[test]
fn a_century_from_seed_2_ends_in_its_golden_hash() {
    let sim = century(2);
    assert_eq!(
        sim.world().hash(),
        GOLDEN_SEED_2,
        "got {:#018x}",
        sim.world().hash()
    );
    checkpoints(&sim, &CHECKPOINTS_SEED_2);
}

/// The command line prints the golden hash too: this is what CI compares across
/// operating systems (`run --headless --years 100 --seed 1`).
#[test]
fn the_command_line_reports_the_golden_hash() {
    let out = sandbox(&[
        "run",
        "--headless",
        "--years",
        "100",
        "--seed",
        "1",
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["ok"], true);
    assert_eq!(
        value["result"]["final_hash"],
        format!("{GOLDEN_SEED_1:#018x}")
    );
}

/// The binary itself, as a player or an agent runs it, prints the golden hash:
/// `sandbox run --headless --years 100 --seed 1 --format json`.
#[test]
fn the_sandbox_binary_prints_the_golden_hash() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_sandbox"))
        .args([
            "run",
            "--headless",
            "--years",
            "100",
            "--seed",
            "1",
            "--format",
            "json",
        ])
        .output()
        .expect("the sandbox binary runs");
    assert!(output.status.success(), "{output:?}");
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document");
    assert_eq!(value["ok"], true);
    assert_eq!(
        value["result"]["final_hash"],
        format!("{GOLDEN_SEED_1:#018x}")
    );
}

/// Several simulations at once, in as many threads, do not disturb each other or
/// the result: everything shared between them (the map, the compiled content,
/// the route cache) is constant data.
#[test]
fn the_hash_does_not_depend_on_how_many_simulations_run_at_once() {
    let db = base_db();
    let hashes: Vec<u64> = thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let mut sim = new_sim(&db, 1);
                    sim.run_until(ticks_for_years(20))
                        .expect("twenty years run");
                    sim.world().hash()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("the thread finished"))
            .collect()
    });
    let mut alone = new_sim(&db, 1);
    alone
        .run_until(ticks_for_years(20))
        .expect("twenty years run");
    assert!(
        hashes.iter().all(|hash| *hash == alone.world().hash()),
        "{hashes:#x?} vs {:#x}",
        alone.world().hash()
    );
}

/// A table-by-table hash (what `bisect` compares) is just as stable.
#[test]
fn table_hashes_are_stable_between_runs() {
    let db = base_db();
    let first = {
        let mut sim = new_sim(&db, 1);
        sim.run_until(ticks_for_years(5)).expect("five years run");
        sim.world().table_hashes()
    };
    let second = {
        let mut sim = new_sim(&db, 1);
        sim.run_until(ticks_for_years(5)).expect("five years run");
        sim.world().table_hashes()
    };
    assert_eq!(first, second);
    let names: Vec<&str> = first.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, ["army", "country", "province", "setup"]);
}
