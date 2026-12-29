//! The M3a archive (`fixtures/m3a`) holds what its README says. Only what the
//! files themselves record is checked here, so no later change of the
//! simulation or of the save schema can move it.

mod common;

use common::*;
use parva_save::{Limits, dump_json, read_save_header};

#[test]
fn the_save_of_m3a_holds_pending_ai_orders() {
    let fixture = manifest_dir().join("tests/fixtures/m3a/seed1.prvs");
    let header = read_save_header(&fixture, &Limits::default()).expect("the header reads");
    assert_eq!(header.tick, 3668);
    assert_eq!(header.seed, SEED);
    assert_eq!(header.world_hash, 0x6608_2958_d7e7_c379);

    let bytes = std::fs::read(&fixture).expect("the save is there");
    let dump = dump_json(bytes, &Limits::default()).expect("the save dumps");
    let pending = dump["events"]["queue"]
        .as_array()
        .expect("a queue")
        .iter()
        .filter(|event| event["kind"].as_u64() == Some(u64::from(u32::MAX)))
        .count();
    assert_eq!(pending, 3);
}

#[test]
fn the_replay_of_m3a_ends_at_the_hash_of_its_save() {
    let fixture = manifest_dir().join("tests/fixtures/m3a/seed1.prvr");
    let replay = parva_save::read_replay_file(&fixture, &Limits::default()).expect("it reads");
    assert_eq!(replay.seed, SEED);
    assert_eq!(replay.end_tick, 3668);
    assert_eq!(replay.tick_hashes.len(), 3668);
    assert_eq!(
        replay.tick_hashes.last(),
        Some((3667, 0x6608_2958_d7e7_c379))
    );
}
