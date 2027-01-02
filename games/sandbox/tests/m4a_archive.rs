//! The M4a archive (`fixtures/m4a`) holds what its README says. The first two
//! tests check only what the files themselves record, so no later change of the
//! simulation or of the save schema can move them. The third checks that the
//! save loads with its people and money, as it is or migrated, which every
//! later build has to keep. The last one is what this build makes of them now
//! that the simulation is no longer that of M4a: the replay no longer
//! reproduces and the save runs on.

mod common;

use common::*;
use parva_cli::{Game, SimStart};
use parva_save::{
    Expect, Limits, SystemNaming, dump_json, load_save_file, read_replay_file, read_save_header,
};
use parva_sim::{Fx, World};
use sandbox::SandboxGame;
use sandbox::sim::econ::tables::{CohortTable, MarketTable};
use sandbox::sim::tables::{CountryTable, ProvinceTable};
use sandbox::sim::{assemble, econ};
use serde_json::Value;

/// The tick the archive ends at.
const TICK: u64 = 3970;
/// The world hash at that tick.
const HASH: u64 = 0xdde0_41a7_bbbf_a4e7;
/// The people of all cohorts at that tick, in thousands, as the raw value of an
/// `Fx` (scale 10^4): 4091866.6043.
const POPULATION_RAW: i64 = 40_918_666_043;
/// The gold of the treasuries, the markets and the cohorts at that tick, as the
/// raw value of an `Fx`: 9127.1392.
const GOLD_RAW: i64 = 91_271_392;
/// The world hash one year (365 ticks) after the save, in this build. M4a's was
/// `0xd23a4a0c0376573d`; M4b's new gold and plague moved it.
const CONTINUED_HASH: &str = "0x7a87165b102a24d0";

#[test]
fn the_save_of_m4a_holds_its_state_and_pending_ai_orders() {
    let fixture = manifest_dir().join("tests/fixtures/m4a/seed1.prvs");
    let header = read_save_header(&fixture, &Limits::default()).expect("the header reads");
    assert_eq!(header.tick, TICK);
    assert_eq!(header.seed, SEED);
    assert_eq!(header.world_hash, HASH);
    assert_eq!(header.save_schema, 5);

    let bytes = std::fs::read(&fixture).expect("the save is there");
    let dump = dump_json(bytes, &Limits::default()).expect("the save dumps");
    let pending: Vec<u64> = dump["events"]["queue"]
        .as_array()
        .expect("a queue")
        .iter()
        .filter(|event| event["kind"].as_u64() == Some(u64::from(u32::MAX)))
        .filter_map(|event| event["seq"].as_u64())
        .collect();
    assert_eq!(pending, [2421, 2422, 2423]);

    let column = |table: &str, name: &str| -> &Vec<Value> {
        dump["tables"][table]["columns"]
            .as_array()
            .expect("the columns")
            .iter()
            .find(|column| column["name"] == name)
            .and_then(|column| column["values"].as_array())
            .unwrap_or_else(|| panic!("no column {table}.{name}"))
    };
    let total = |table: &str, name: &str| -> i64 {
        column(table, name)
            .iter()
            .map(|value| value.as_i64().expect("a raw value"))
            .sum()
    };
    assert_eq!(column("province", "population").len(), 710);
    assert_eq!(total("province", "population"), POPULATION_RAW);
    assert_eq!(total("cohort", "size"), POPULATION_RAW);
    assert_eq!(
        total("country", "treasury") + total("market", "cash") + total("cohort", "wealth"),
        GOLD_RAW
    );
    let at_war = column("country", "at_war")
        .iter()
        .filter(|value| value.as_bool() == Some(true))
        .count();
    assert_eq!(at_war, 2);
    let live = |table: &str| dump["tables"][table]["scalars"]["$live"].as_u64();
    assert_eq!(live("process"), Some(4));
    assert_eq!(live("pending_choice"), Some(1));
    assert_eq!(live("ai_memory"), Some(2));
    assert_eq!(live("market"), Some(12));
    assert_eq!(live("market_good"), Some(72));
    assert_eq!(live("cohort"), Some(1698));
    assert_eq!(live("workplace"), Some(1698));
}

#[test]
fn the_replay_of_m4a_ends_at_the_hash_of_its_save() {
    let fixture = manifest_dir().join("tests/fixtures/m4a/seed1.prvr");
    let replay = read_replay_file(&fixture, &Limits::default()).expect("it reads");
    assert_eq!(replay.seed, SEED);
    assert_eq!(replay.end_tick, TICK);
    assert_eq!(replay.tick_hashes.len(), 3970);
    assert_eq!(replay.tick_hashes.last(), Some((TICK - 1, HASH)));
    assert!(!replay.derived.is_empty(), "the AI sent orders");
    assert_eq!(replay.derived_naming, SystemNaming::Key);
}

/// The totals of a world, as [`POPULATION_RAW`] and [`GOLD_RAW`] count them.
fn totals(world: &World) -> (i64, i64) {
    let provinces = world.table::<ProvinceTable>().expect("the provinces");
    let countries = world.table::<CountryTable>().expect("the countries");
    let markets = world.table::<MarketTable>().expect("the markets");
    let cohorts = world.table::<CohortTable>().expect("the cohorts");
    for id in provinces.ids() {
        let held: i64 = cohorts
            .by_home(id)
            .iter()
            .filter_map(|cohort| cohorts.get_size(*cohort))
            .map(Fx::raw)
            .sum();
        assert_eq!(
            Some(held),
            provinces.get_population(id).map(Fx::raw),
            "province {}",
            id.index()
        );
    }
    let population = cohorts
        .ids()
        .filter_map(|id| cohorts.get_size(id))
        .map(Fx::raw)
        .sum();
    let treasuries = countries.ids().filter_map(|id| countries.get_treasury(id));
    let cash = markets.ids().filter_map(|id| markets.get_cash(id));
    let wealth = cohorts.ids().filter_map(|id| cohorts.get_wealth(id));
    let gold = treasuries.chain(cash).chain(wealth).map(Fx::raw).sum();
    (population, gold)
}

#[test]
fn the_save_of_m4a_loads_with_its_people_and_money() {
    let db = base_db();
    let fixture = manifest_dir().join("tests/fixtures/m4a/seed1.prvs");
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
    // A later build migrates the save, for its schema or for other content.
    if let Some(report) = &loaded.migration {
        assert_eq!(report.from_schema, 5);
    }

    let (builder, world) = assemble(
        &db,
        SEED,
        SimStart::Loaded {
            world: loaded.world,
        },
    )
    .expect("the world goes on");
    assert_eq!(totals(&world), (POPULATION_RAW, GOLD_RAW));
    econ::books().check(&world).expect("the books balance");
    let sim = builder.build(world).expect("the simulation builds");
    assert_eq!(sim.world().tick(), TICK);
}

#[test]
fn the_save_of_m4a_runs_on_and_its_replay_diverges() {
    let dir = scratch("m4a_archive");
    let replay = manifest_dir().join("tests/fixtures/m4a/seed1.prvr");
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
    // The markets take their first turns on the second tick.
    assert_eq!(value["result"]["divergence"]["tick"], 1, "{value}");

    let save = manifest_dir().join("tests/fixtures/m4a/seed1.prvs");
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
