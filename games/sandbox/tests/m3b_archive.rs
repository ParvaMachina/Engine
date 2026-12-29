//! The M3b archive (`fixtures/m3b`) holds what its README says. The first two
//! tests check only what the files themselves record, so no later change of the
//! simulation or of the save schema can move them. The last one checks that this
//! build still behaves as M3b did: the change that moves the simulation or the
//! save schema replaces it with checks of the migration.

mod common;

use common::*;
use parva_save::{Limits, SystemNaming, dump_json, read_replay_file, read_save_header};

/// The tick the archive ends at.
const TICK: u64 = 4065;
/// The world hash at that tick.
const HASH: u64 = 0x6c33_a200_5df8_3533;
/// The population of all provinces at that tick, as the raw value of an `Fx`
/// (scale 10^4): 3867192.
const POPULATION_RAW: i64 = 38_671_920_000;
/// The world hash one year (365 ticks) after the save, with the M3b simulation.
const CONTINUED_HASH: &str = "0x79aa43399f8319eb";

#[test]
fn the_save_of_m3b_holds_its_state_and_pending_ai_orders() {
    let fixture = manifest_dir().join("tests/fixtures/m3b/seed1.prvs");
    let header = read_save_header(&fixture, &Limits::default()).expect("the header reads");
    assert_eq!(header.tick, TICK);
    assert_eq!(header.seed, SEED);
    assert_eq!(header.world_hash, HASH);
    assert_eq!(header.save_schema, 4);

    let bytes = std::fs::read(&fixture).expect("the save is there");
    let dump = dump_json(bytes, &Limits::default()).expect("the save dumps");
    let pending = dump["events"]["queue"]
        .as_array()
        .expect("a queue")
        .iter()
        .filter(|event| event["kind"].as_u64() == Some(u64::from(u32::MAX)))
        .count();
    assert_eq!(pending, 3);

    let column = |table: &str, name: &str| {
        dump["tables"][table]["columns"]
            .as_array()
            .expect("the columns")
            .iter()
            .find(|column| column["name"] == name)
            .and_then(|column| column["values"].as_array())
            .unwrap_or_else(|| panic!("no column {table}.{name}"))
    };
    let population = column("province", "population");
    assert_eq!(population.len(), 710);
    let total: i64 = population
        .iter()
        .map(|value| value.as_i64().expect("a raw value"))
        .sum();
    assert_eq!(total, POPULATION_RAW);
    let at_war = column("country", "at_war")
        .iter()
        .filter(|value| value.as_bool() == Some(true))
        .count();
    assert_eq!(at_war, 6);
    let live = |table: &str| dump["tables"][table]["scalars"]["$live"].as_u64();
    assert_eq!(live("process"), Some(5));
    assert_eq!(live("pending_choice"), Some(1));
    assert_eq!(live("ai_memory"), Some(1));
}

#[test]
fn the_replay_of_m3b_ends_at_the_hash_of_its_save() {
    let fixture = manifest_dir().join("tests/fixtures/m3b/seed1.prvr");
    let replay = read_replay_file(&fixture, &Limits::default()).expect("it reads");
    assert_eq!(replay.seed, SEED);
    assert_eq!(replay.end_tick, TICK);
    assert_eq!(replay.tick_hashes.len(), 4065);
    assert_eq!(replay.tick_hashes.last(), Some((TICK - 1, HASH)));
    assert!(!replay.derived.is_empty(), "the AI sent orders");
    assert_eq!(replay.derived_naming, SystemNaming::Key);
}

#[test]
fn this_build_reproduces_the_replay_and_runs_the_save_of_m3b_on() {
    let dir = scratch("m3b_archive");
    let replay = manifest_dir().join("tests/fixtures/m3b/seed1.prvr");
    let out = sandbox(&["replay", text(&replay), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["result"]["verified"], true, "{value}");
    assert_eq!(value["result"]["hashes_checked"], TICK, "{value}");
    assert_eq!(value["result"]["final_hash"], format!("0x{HASH:016x}"));

    let save = manifest_dir().join("tests/fixtures/m3b/seed1.prvs");
    let out = sandbox(&[
        "run",
        "--headless",
        "--from-save",
        text(&save),
        "--ticks",
        "365",
        "--data-dir",
        text(&dir),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["result"]["final_hash"], CONTINUED_HASH, "{value}");
}
