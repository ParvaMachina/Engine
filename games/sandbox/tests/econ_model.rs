//! The data model of the economy: what a new world holds, where the money and
//! the people go, how a save follows a changed order of goods and what a save
//! may hold at most.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use common::*;
use parva_cli::{Game, SimStart};
use parva_content::ContentDb;
use parva_det::Fx;
use parva_save::{Expect, Limits, SaveError, SaveIdentity, SaveOptions, encode_sim, load_save};
use parva_sim::ledger::{self, Line, Reason};
use parva_sim::{Party, ROW_FAILED_NOTIFICATION, Sim, Table, World};
use sandbox::SandboxGame;
use sandbox::sim::commands::{Build, issuer_of};
use sandbox::sim::content::{KIND_GOOD, KIND_STRATUM};
use sandbox::sim::econ::tables::{
    CohortTable, MarketGoodTable, MarketId, MarketTable, WorkplaceTable,
};
use sandbox::sim::econ::{self, BORN, CONSTRUCTION, DIED, EVENT, GOLD, PERSON, UPKEEP};
use sandbox::sim::tables::{CountryTable, ProvinceId, ProvinceTable};
use sandbox::sim::{KIND_LAND, MAX_PROVINCE_POPULATION, MAX_TREASURY, assemble};

fn land(world: &World) -> Vec<ProvinceId> {
    let provinces = world.table::<ProvinceTable>().expect("the provinces");
    provinces
        .ids()
        .filter(|id| provinces.get_kind(*id) == Some(KIND_LAND))
        .collect()
}

fn people_in(world: &World, province: ProvinceId) -> Fx {
    let cohorts = world.table::<CohortTable>().expect("the cohorts");
    cohorts
        .by_home(province)
        .iter()
        .filter_map(|cohort| cohorts.get_size(*cohort))
        .sum()
}

fn all_people(world: &World) -> Fx {
    let provinces = world.table::<ProvinceTable>().expect("the provinces");
    provinces
        .ids()
        .filter_map(|id| provinces.get_population(id))
        .sum()
}

#[test]
fn a_new_world_has_markets_and_every_person_in_a_cohort() {
    let db = base_db();
    let sim = new_sim(&db, SEED);
    let world = sim.world();
    let markets = world.table::<MarketTable>().expect("the markets");
    let goods = world.table::<MarketGoodTable>().expect("the goods");
    assert_eq!(markets.len(), 12);
    let goods_defined = db.kind(KIND_GOOD).expect("goods").len();
    let strata = db.kind(KIND_STRATUM).expect("strata").len();
    assert_eq!(goods.len(), 12 * goods_defined);
    let land = land(world);
    let cohorts = world.table::<CohortTable>().expect("the cohorts");
    assert_eq!(cohorts.len(), land.len() * strata);
    let workplaces = world.table::<WorkplaceTable>().expect("the workplaces");
    // In every province its farm, its weaving shed and one of the recipes that
    // take turns.
    assert_eq!(workplaces.len(), land.len() * 3);

    let provinces = world.table::<ProvinceTable>().expect("the provinces");
    for id in provinces.ids() {
        assert_eq!(
            provinces.get_population(id),
            Some(people_in(world, id)),
            "province {}",
            id.index()
        );
    }
    econ::books().check(world).expect("the books balance");
}

/// What the cohorts gained under `reason` in the postings the run kept.
fn paid_to_cohorts(sim: &Sim, reason: Reason) -> Fx {
    let log = sim.causality().expect("it is on");
    assert_eq!(log.postings_dropped(), 0);
    log.postings()
        .filter(|record| record.reason == reason)
        .filter(|record| matches!(record.party, Party::Cell(cell) if cell.table() == "cohort"))
        .map(|record| record.delta)
        .sum()
}

#[test]
fn upkeep_and_construction_are_paid_to_the_people() {
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    sim.set_causality(Some(1_000_000));
    let ita = country(&sim.snapshot(), "ita");
    let capital = sim
        .world()
        .table::<CountryTable>()
        .and_then(|countries| countries.get_capital(ita))
        .expect("a capital");
    sim.submit(issuer_of(ita), 1, Build { province: capital })
        .expect("Italy can pay");
    // One month, so that every line is one of this month.
    sim.run_until(30).expect("a month");
    let world = sim.world();
    let countries = world.table::<CountryTable>().expect("the countries");
    let paid = |reason| {
        countries
            .ids()
            .filter_map(|id| ledger::line(world, CountryTable::treasury_cell(id), reason))
            .map(|line: Line| line.current)
            .sum::<Fx>()
    };
    let (upkeep, construction) = (paid(UPKEEP), paid(CONSTRUCTION));
    assert!(upkeep < Fx::ZERO, "{upkeep}");
    assert!(construction <= Fx::from_int(-60), "{construction}");
    let received = paid_to_cohorts(&sim, UPKEEP) + paid_to_cohorts(&sim, CONSTRUCTION);
    assert_eq!(received, Fx::ZERO - upkeep - construction);
    econ::books().check(world).expect("the books balance");
}

/// An observed table whose frames an AI system does not declare would cost that
/// system its rows, which it says only in a notification.
#[test]
fn no_system_drops_a_row_over_the_new_tables() {
    let mut sim = new_sim(&base_db(), SEED);
    for _ in 0..200 {
        sim.step().expect("a day runs");
        let failed: Vec<_> = sim
            .drain_notifications()
            .items
            .into_iter()
            .filter(|note| note.key == ROW_FAILED_NOTIFICATION)
            .collect();
        assert!(failed.is_empty(), "{failed:?}");
    }
}

#[test]
fn strata_that_do_not_add_up_are_refused() {
    let dir = scratch("econ_strata");
    fs::write(
        dir.join("strata.jsonc"),
        r#"{ "definitions": [
            { "op": "patch", "kind": "stratum", "id": "peasants",
              "patch": { "share_permille": 700 } } ] }"#,
    )
    .expect("the layer is written");
    let db = build_db(&[base_layer(), dir]);
    let findings = SandboxGame.check_setup(&db);
    assert!(
        findings
            .iter()
            .any(|finding| finding.message.contains("add up to 950")),
        "{findings:?}"
    );
}

/// A layer whose recurring action takes people from every capital and sets every
/// treasury, so that both writes of a balance happen for sure.
fn levy_layer() -> PathBuf {
    let dir = scratch("levy");
    fs::write(
        dir.join("levy.jsonc"),
        r#"{ "definitions": [
            { "kind": "recurring_action", "id": "levy",
              "data": { "scope": "actor", "every_days": 10, "offset_days": 5,
                "effects": [
                  { "op": "add", "target": "actor.capital.population", "value": "-20" },
                  { "op": "set", "target": "actor.treasury", "value": "1000" },
                ] } } ] }"#,
    )
    .expect("the layer is written");
    dir
}

#[test]
fn events_move_people_and_money_under_their_own_account() {
    let db = build_db(&[base_layer(), levy_layer()]);
    let mut sim = new_sim(&db, SEED);
    // Births and deaths are under accounts of their own.
    let people = all_people(sim.world());
    // The recurring actions run on day 5 and their writes on the next one.
    sim.run_until(8).expect("the run");
    let world = sim.world();
    let countries = world.table::<CountryTable>().expect("the countries");
    let count = i64::try_from(countries.len()).expect("few countries");
    let left = ledger::external(world, PERSON, EVENT);
    assert_eq!(left, Fx::from_int(20 * count));
    // What came into the world is negative in its account.
    let others = ledger::external(world, PERSON, BORN) + ledger::external(world, PERSON, DIED);
    assert_eq!(people - all_people(world), left + others);
    for id in land(world) {
        assert_eq!(
            world
                .table::<ProvinceTable>()
                .and_then(|provinces| provinces.get_population(id)),
            Some(people_in(world, id))
        );
    }
    // Gold the events gave came into the world, so the account is negative.
    assert!(ledger::external(world, GOLD, EVENT) < Fx::ZERO);
    assert!(
        countries
            .ids()
            .any(|id| countries.get_treasury(id) == Some(Fx::from_int(1000))),
        "no country holds what was set"
    );
    econ::books().check(world).expect("the books balance");
}

/// A layer whose recurring action runs `effects` for every country, every
/// `every_days` days.
fn recurring_layer(name: &str, every_days: u32, effects: &str) -> PathBuf {
    let dir = scratch(name);
    fs::write(
        dir.join("recurring_layer.jsonc"),
        format!(
            r#"{{ "definitions": [
                {{ "kind": "recurring_action", "id": "{name}",
                  "data": {{ "scope": "actor", "every_days": {every_days},
                    "effects": [ {effects} ] }} }} ] }}"#
        ),
    )
    .expect("the layer is written");
    dir
}

#[test]
fn wages_of_an_empty_province_go_to_the_country_s_other_people() {
    let layer = recurring_layer(
        "econ_empty_capitals",
        1,
        r#"{ "op": "set", "target": "actor.capital.population", "value": "0" }"#,
    );
    let db = build_db(&[base_layer(), layer]);
    let mut sim = new_sim(&db, SEED);
    // The capitals are empty from the second day on.
    sim.run_until(5).expect("the run");
    let ita = country(&sim.snapshot(), "ita");
    let capital = sim
        .world()
        .table::<CountryTable>()
        .and_then(|countries| countries.get_capital(ita))
        .expect("a capital");
    assert_eq!(people_in(sim.world(), capital), Fx::ZERO);
    sim.set_causality(Some(4_000_000));
    sim.submit(issuer_of(ita), 1, Build { province: capital })
        .expect("Italy can pay");
    sim.run_until(45).expect("the run");
    let world = sim.world();
    assert!(paid_to_cohorts(&sim, CONSTRUCTION) >= Fx::from_int(60));
    assert_eq!(ledger::external(world, GOLD, UPKEEP), Fx::ZERO);
    assert_eq!(ledger::external(world, GOLD, CONSTRUCTION), Fx::ZERO);
    econ::books().check(world).expect("the books balance");
}

#[test]
fn an_event_cannot_fill_an_account_up_to_what_it_holds() {
    let layer = recurring_layer(
        "econ_huge_writes",
        10,
        r#"{ "op": "set", "target": "actor.treasury", "value": "922337203685477" },
           { "op": "add", "target": "actor.capital.population", "value": "922337203685477" }"#,
    );
    let db = build_db(&[base_layer(), layer]);
    let mut sim = new_sim(&db, SEED);
    sim.run_until(100).expect("taxes are still posted");
    let world = sim.world();
    let countries = world.table::<CountryTable>().expect("the countries");
    // What the taxes of these days add on top is small.
    let most = MAX_TREASURY + Fx::from_int(1_000_000);
    for id in countries.ids() {
        let treasury = countries.get_treasury(id).expect("a treasury");
        assert!(treasury <= most, "{treasury}");
        let capital = countries.get_capital(id).expect("a capital");
        // The event holds them at the ceiling; from there the cycle moves them:
        // a few are born, and those with nothing to eat die or leave.
        let people = people_in(world, capital);
        assert!(
            people >= MAX_PROVINCE_POPULATION / Fx::from_int(2),
            "{people}"
        );
        let most_born = MAX_PROVINCE_POPULATION / Fx::from_int(100);
        assert!(people <= MAX_PROVINCE_POPULATION + most_born, "{people}");
    }
    econ::books().check(world).expect("the books balance");
}

/// The base content with its goods in the reverse order and a new one at the
/// head of the list.
fn content_with_moved_goods(dir: &Path) -> PathBuf {
    let layer = dir.join("base");
    fs::create_dir_all(&layer).expect("the layer directory");
    for entry in fs::read_dir(base_layer()).expect("the base layer") {
        let path = entry.expect("an entry").path();
        // The content files are at the top; `l10n/` holds no content.
        if path.is_file() {
            let name = path.file_name().expect("a file name");
            fs::copy(&path, layer.join(name)).expect("the file is copied");
        }
    }
    let goods = [
        ("salt", 1),
        ("wine", 80),
        ("cloth", 120),
        ("tools", 60),
        ("iron", 100),
        ("timber", 200),
        ("grain", 600),
    ]
    .map(|(id, stock)| {
        format!(
            r#"{{ "kind": "good", "id": "{id}",
                 "data": {{ "name": "good.{id}.name", "base_price_permille": 1000, "opening_stock": {stock} }} }}"#
        )
    });
    fs::write(
        layer.join("goods.jsonc"),
        format!("{{ \"definitions\": [ {} ] }}", goods.join(",")),
    )
    .expect("the goods are written");
    layer
}

/// What every market holds, by its region and the id of the good.
fn stocks(world: &World, db: &ContentDb) -> BTreeMap<(u32, String), (Fx, Fx)> {
    let markets = world.table::<MarketTable>().expect("the markets");
    let goods = world.table::<MarketGoodTable>().expect("the goods");
    let ids: Vec<&str> = db
        .kind(KIND_GOOD)
        .expect("goods")
        .iter()
        .map(|definition| definition.id())
        .collect();
    goods
        .ids()
        .map(|row| {
            let market: MarketId = goods.get_market(row).expect("a market");
            let region = markets.get_region(market).expect("a region");
            let good = goods.get_good(row).expect("a good");
            let good = ids[usize::try_from(good).expect("an index")].to_owned();
            let held = (
                goods.get_stock(row).expect("a stock"),
                goods.get_price(row).expect("a price"),
            );
            ((region, good), held)
        })
        .collect()
}

fn expect_of(db: &ContentDb) -> Expect {
    Expect {
        game_id: Some("sandbox".to_owned()),
        content_fingerprint: Some(*db.fingerprint().as_bytes()),
        map_fingerprint: Some(SandboxGame.map_fingerprint()),
    }
}

fn identity_of(db: &ContentDb) -> SaveIdentity {
    SaveIdentity {
        game_id: "sandbox".to_owned(),
        game_version: SandboxGame.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: SandboxGame.map_fingerprint(),
    }
}

fn save_of(sim: &Sim, db: &ContentDb) -> Vec<u8> {
    let registry = SandboxGame
        .content_registry(db)
        .expect("the registry builds");
    encode_sim(sim, &identity_of(db), &registry, &SaveOptions::default()).expect("the save encodes")
}

#[test]
fn stock_stays_with_its_good_when_the_content_reorders_the_goods() {
    let dir = scratch("econ_goods");
    let db = base_db();
    let changed = build_db(&[content_with_moved_goods(&dir)]);
    let mut original = new_sim(&db, SEED);
    original.run_until(40).expect("the run");
    let held = stocks(original.world(), &db);
    assert_eq!(held.len(), 12 * 6);

    let registry = SandboxGame
        .content_registry(&changed)
        .expect("the registry builds");
    let loaded = load_save(
        save_of(&original, &db),
        &registry,
        &expect_of(&changed),
        &Limits::default(),
    )
    .expect("the ids are all there");
    let (builder, world) = assemble(
        &changed,
        SEED,
        SimStart::Loaded {
            world: loaded.world,
        },
    )
    .expect("the world goes on");
    let moved = stocks(&world, &changed);
    assert_eq!(moved.len(), 12 * 7);
    for (key, value) in &held {
        assert_eq!(moved.get(key), Some(value), "{key:?}");
    }
    for ((_, good), (stock, _)) in &moved {
        if good == "salt" {
            assert_eq!(*stock, Fx::ZERO);
        }
    }
    // The goods of a market stand together, in the order of the content.
    let goods = world.table::<MarketGoodTable>().expect("the goods");
    let order: Vec<(u32, u32)> = goods
        .ids()
        .filter_map(|row| Some((goods.get_market(row)?.index(), goods.get_good(row)?)))
        .collect();
    let expected: Vec<(u32, u32)> = (0..12)
        .flat_map(|market| (0..7).map(move |good| (market, good)))
        .collect();
    assert_eq!(order, expected);
    econ::books().check(&world).expect("the books balance");
    let mut sim = builder.build(world).expect("the simulation builds");
    sim.run_until(80).expect("the run goes on");
}

/// Copies the first row of `T` until there are `rows`.
fn grow<T: Table>(world: &mut World, rows: usize, insert: impl Fn(&mut T)) {
    let table = world.table_mut::<T>().expect("the table");
    while table.row_count() < rows {
        insert(table);
    }
}

#[test]
fn a_save_with_more_rows_of_the_economy_than_the_ceiling_is_refused() {
    let db = base_db();
    type Growth = (&'static str, usize, fn(&mut World, usize));
    let growths: [Growth; 4] = [
        ("market", econ::MAX_MARKET_ROWS_READ, |world, rows| {
            grow::<MarketTable>(world, rows, |table| {
                let first = table.ids().next().expect("a row");
                let copy = table.get(first).expect("a live row");
                table.insert(copy).expect("room");
            });
        }),
        (
            "market_good",
            econ::MAX_MARKET_GOOD_ROWS_READ,
            |world, rows| {
                grow::<MarketGoodTable>(world, rows, |table| {
                    let first = table.ids().next().expect("a row");
                    let copy = table.get(first).expect("a live row");
                    table.insert(copy).expect("room");
                });
            },
        ),
        ("cohort", econ::MAX_COHORT_ROWS_READ, |world, rows| {
            grow::<CohortTable>(world, rows, |table| {
                let first = table.ids().next().expect("a row");
                let copy = table.get(first).expect("a live row");
                table.insert(copy).expect("room");
            });
        }),
        ("workplace", econ::MAX_WORKPLACE_ROWS_READ, |world, rows| {
            grow::<WorkplaceTable>(world, rows, |table| {
                let first = table.ids().next().expect("a row");
                let copy = table.get(first).expect("a live row");
                table.insert(copy).expect("room");
            });
        }),
    ];
    for (name, ceiling, growth) in growths {
        let (builder, mut world) = assemble(
            &db,
            SEED,
            SimStart::New {
                scenario: parva_cli::DEFAULT_SCENARIO,
            },
        )
        .expect("the world is built");
        growth(&mut world, ceiling + 1);
        let sim = builder.build(world).expect("the simulation builds");
        // Written by a registry that would read it, read by the game's.
        let mut writer = SandboxGame
            .content_registry(&db)
            .expect("the registry builds");
        writer
            .set_max_row_count(name, u64::try_from(ceiling + 1).expect("fits"))
            .expect("the table is registered");
        let bytes = encode_sim(&sim, &identity_of(&db), &writer, &SaveOptions::default())
            .expect("the save encodes");
        let registry = SandboxGame
            .content_registry(&db)
            .expect("the registry builds");
        let error = load_save(bytes, &registry, &expect_of(&db), &Limits::default())
            .expect_err("the loader refuses it");
        assert!(
            matches!(
                &error,
                SaveError::LimitExceeded { what, limit, .. }
                    if what == &format!("rows of `{name}`") && *limit == ceiling as u64
            ),
            "{name}: {error}"
        );
    }
}
