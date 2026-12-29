//! Looking at a hostile older save: its migration runs, and nothing is built for
//! its rows beyond what the steps add. The frames, which take many times the
//! memory of their rows, are filled when a world is loaded to be played, never
//! here. What looking may read is bounded.

mod common;

use std::fs;

use common::*;
use parva_cli::Game;
use parva_det::Fx;
use parva_save::{SaveIdentity, SaveOptions, TableRegistry, encode_snapshot};
use parva_sim::{
    CooldownTable, EventHistoryTable, GroupMemberTable, GroupTable, PendingChoiceTable,
    ProcessTable, SimBuilder, SimConfig, TemplateOriginTable, World, add_framework_tables,
};
use sandbox::SandboxGame;
use sandbox::sim::calendar::{calendar, start_day};
use sandbox::sim::tables::{ArmyTable, OpinionTable};
use serde_json::Value;

/// The tables of the save schema before M3b's AI that have since gained a column.
mod before_ai {
    use parva_det::Fx;
    use parva_sim::Table;

    #[derive(Table)]
    #[table(name = "province", id = ProvinceId, kind = Static)]
    pub struct Province {
        #[relation]
        pub owner: CountryId,
        pub kind: u8,
        pub development: Fx,
        pub population: Fx,
        #[relation]
        pub besieger: CountryId,
        pub siege_days: u32,
    }

    #[derive(Table)]
    #[table(name = "country", id = CountryId, kind = Static)]
    pub struct Country {
        pub tag: u32,
        #[relation]
        pub capital: ProvinceId,
        #[history(len = 24, every = "monthly")]
        pub treasury: Fx,
        pub tax_rate: Fx,
        pub stability: Fx,
        pub ai: bool,
        pub at_war: bool,
        #[relation]
        pub enemy: CountryId,
        pub truce_until: u64,
    }
}

const SCHEMA: u32 = 3;

/// A save of that schema with so many provinces and countries.
fn old_save(provinces: u32, countries: u32) -> Vec<u8> {
    let mut province_table = before_ai::ProvinceTable::new();
    for _ in 0..provinces {
        province_table
            .insert(before_ai::Province {
                owner: before_ai::CountryId::NONE,
                kind: 1,
                development: Fx::ZERO,
                population: Fx::ZERO,
                besieger: before_ai::CountryId::NONE,
                siege_days: 0,
            })
            .expect("room");
    }
    let mut country_table = before_ai::CountryTable::new();
    for _ in 0..countries {
        country_table
            .insert(before_ai::Country {
                tag: 1,
                capital: before_ai::ProvinceId::NONE,
                treasury: Fx::ZERO,
                tax_rate: Fx::ZERO,
                stability: Fx::ZERO,
                ai: false,
                at_war: false,
                enemy: before_ai::CountryId::NONE,
                truce_until: 0,
            })
            .expect("room");
    }
    let mut world = World::new();
    world.insert(province_table).expect("added");
    world.insert(country_table).expect("added");
    world.insert(ArmyTable::new()).expect("added");
    world.insert(OpinionTable::new()).expect("added");
    world.insert(EventHistoryTable::new()).expect("added");
    world.insert(PendingChoiceTable::new()).expect("added");
    add_framework_tables(&mut world).expect("added");

    let mut registry = TableRegistry::new();
    registry
        .register::<before_ai::ProvinceTable>()
        .and_then(TableRegistry::register::<before_ai::CountryTable>)
        .and_then(TableRegistry::register::<ArmyTable>)
        .and_then(TableRegistry::register::<OpinionTable>)
        .and_then(TableRegistry::register::<EventHistoryTable>)
        .and_then(TableRegistry::register::<PendingChoiceTable>)
        .and_then(TableRegistry::register::<ProcessTable>)
        .and_then(TableRegistry::register::<CooldownTable>)
        .and_then(TableRegistry::register::<GroupTable>)
        .and_then(TableRegistry::register::<GroupMemberTable>)
        .and_then(TableRegistry::register::<TemplateOriginTable>)
        .and_then(|registry| registry.set_save_schema(SCHEMA))
        .expect("the old registry");
    let sim = SimBuilder::new(calendar())
        .config(SimConfig {
            start_day: start_day(),
            ..SimConfig::default()
        })
        .build(world)
        .expect("the world is held");
    let identity = SaveIdentity {
        game_id: "sandbox".to_owned(),
        game_version: "0.0.0".to_owned(),
        content_fingerprint: [0; 32],
        map_fingerprint: SandboxGame.map_fingerprint(),
    };
    encode_snapshot(
        &sim.snapshot(),
        &Default::default(),
        &identity,
        &registry,
        &SaveOptions::default(),
    )
    .expect("the save encodes")
}

fn commands(path: &str) -> [Vec<&str>; 4] {
    [
        vec!["inspect", path],
        vec!["query", path, "--table", "province_frames", "--limit", "1"],
        vec!["diff", path, path],
        vec![
            "explain",
            path,
            "--expr",
            "country.treasury",
            "--scope",
            "country=0",
        ],
    ]
}

fn json_of(mut command: Vec<&str>) -> (u8, Value) {
    command.extend(["--format", "json"]);
    let out = sandbox(&command);
    (out.code, document(&out))
}

#[test]
fn an_older_save_of_far_more_provinces_is_read_with_its_frames_left_empty() {
    let path = scratch("old_many_provinces").join("old.prvs");
    fs::write(&path, old_save(1 << 16, 2)).expect("written");
    let path = text(&path);
    for command in commands(path) {
        let (code, document) = json_of(command.clone());
        assert_eq!(code, 0, "{command:?}: {document}");
    }
    let (_, inspected) = json_of(vec!["inspect", path]);
    let rows = |name: &str| {
        inspected["result"]["tables"]
            .as_array()
            .expect("tables")
            .iter()
            .find(|table| table["name"] == name)
            .and_then(|table| table["rows"].as_u64())
            .unwrap_or_else(|| panic!("no table {name}"))
    };
    // The step to the AI ran (it adds the frames tables), and nothing filled them.
    assert_eq!(rows("province"), 1 << 16);
    assert_eq!(rows("province_frames"), 0);
    assert_eq!(rows("country_frames"), 0);
}

#[test]
fn an_older_save_above_a_ceiling_is_refused_by_every_state_command() {
    for (name, provinces, countries, table) in [
        ("old_too_many_provinces", (1 << 16) + 1, 2, "province"),
        ("old_too_many_countries", 1, 4097, "country"),
    ] {
        let path = scratch(name).join("old.prvs");
        fs::write(&path, old_save(provinces, countries)).expect("written");
        for command in commands(text(&path)) {
            let (code, document) = json_of(command.clone());
            assert_eq!(code, parva_cli::exit::CONTAINER, "{command:?}: {document}");
            assert_eq!(document["error"]["code"], "save.invalid");
            let message = document["error"]["message"].as_str().expect("a message");
            assert!(message.contains(&format!("rows of `{table}`")), "{message}");
        }
    }
}
