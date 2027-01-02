//! The M3b archive (`fixtures/m3b`) holds what its README says. The first two
//! tests check only what the files themselves record, so no later change of the
//! simulation or of the save schema can move them. The others check what a later
//! build makes of them: the save migrates into the economy of M4a with its
//! people in cohorts and runs on, the replay no longer reproduces.

mod common;

use common::*;
use parva_cli::{Game, SimStart};
use parva_save::{
    Expect, Limits, SystemNaming, dump_json, load_save_file, read_replay_file, read_save_header,
};
use sandbox::SandboxGame;
use sandbox::sim::econ::tables::CohortTable;
use sandbox::sim::tables::ProvinceTable;
use sandbox::sim::{assemble, econ};

/// The tick the archive ends at.
const TICK: u64 = 4065;
/// The world hash at that tick.
const HASH: u64 = 0x6c33_a200_5df8_3533;
/// The population of all provinces at that tick, as the raw value of an `Fx`
/// (scale 10^4): 3867192.
const POPULATION_RAW: i64 = 38_671_920_000;
/// The world hash one year (365 ticks) after the save, in this build. M3b's was
/// `0x79aa43399f8319eb`; the economy of M4a moved it, first with its tables
/// (`0x6480163469b1d28e`), then with its cycle (`0x6370a8402c266e5c`), then
/// with the AI's investments (`0x0b297c6df5fe7e3c`), then with its balance
/// (`0xa1a0377b0fd20919`), then M4b's new gold and plague.
const CONTINUED_HASH: &str = "0xff8c26fb06725c51";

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
fn the_save_of_m3b_migrates_with_its_people_in_cohorts() {
    let db = base_db();
    let fixture = manifest_dir().join("tests/fixtures/m3b/seed1.prvs");
    let registry = SandboxGame
        .content_registry(&db)
        .expect("the registry builds");
    let expect = Expect {
        game_id: Some("sandbox".to_owned()),
        content_fingerprint: Some(*db.fingerprint().as_bytes()),
        map_fingerprint: Some(SandboxGame.map_fingerprint()),
    };
    let loaded =
        load_save_file(&fixture, &registry, &expect, &Limits::default()).expect("the save loads");
    let report = loaded.migration.expect("an M3b save is migrated");
    assert_eq!((report.from_schema, report.to_schema), (4, 5));
    assert!(report.content_fingerprint_accepted);
    assert_eq!(report.unlisted_changes(), Vec::<(String, String)>::new());

    let (builder, world) = assemble(
        &db,
        SEED,
        SimStart::Loaded {
            world: loaded.world,
        },
    )
    .expect("the world goes on");
    let provinces = world.table::<ProvinceTable>().expect("the provinces");
    let total: i64 = provinces
        .ids()
        .filter_map(|id| provinces.get_population(id))
        .map(|population| population.raw())
        .sum();
    assert_eq!(total, POPULATION_RAW);
    let cohorts = world.table::<CohortTable>().expect("the cohorts");
    for id in provinces.ids() {
        let held: i64 = cohorts
            .by_home(id)
            .iter()
            .filter_map(|cohort| cohorts.get_size(*cohort))
            .map(|size| size.raw())
            .sum();
        assert_eq!(
            Some(held),
            provinces.get_population(id).map(|people| people.raw()),
            "province {}",
            id.index()
        );
    }
    econ::books().check(&world).expect("the books balance");
    let sim = builder.build(world).expect("the simulation builds");
    assert_eq!(sim.world().tick(), TICK);
}

#[test]
fn the_save_of_m3b_runs_on_and_its_replay_diverges() {
    let dir = scratch("m3b_archive");
    let replay = manifest_dir().join("tests/fixtures/m3b/seed1.prvr");
    let out = sandbox(&["replay", text(&replay), "--format", "json"]);
    assert_eq!(out.code, parva_cli::exit::CONTAINER, "{}", out.stdout);
    assert_eq!(document(&out)["error"]["code"], "save.identity_mismatch");
    let out = sandbox(&[
        "replay",
        text(&replay),
        "--ignore-identity",
        "--format",
        "json",
    ]);
    assert_eq!(out.code, parva_cli::exit::DIVERGED, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["error"]["code"], "replay.diverged", "{value}");
    assert_eq!(value["result"]["divergence"]["tick"], 0, "{value}");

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
