//! The market cycle of the economy: prices and why they are what they are, the
//! taxes, the trade between markets, the refusal of rules that read what a price
//! may not, and the saves of a build with a module left out.

#![cfg(all(
    feature = "population",
    feature = "production",
    feature = "market",
    feature = "trade"
))]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use common::*;
use parva_cli::{Game, SimStart};
use parva_content::ContentDb;
use parva_det::Fx;
use parva_det::rng::RngStream;
use parva_rules::{ExplainKind, ExplainNode, Value};
use parva_save::{Expect, Limits, SaveError, SaveIdentity, SaveOptions, encode_sim, load_save};
use parva_sim::ledger::{self, Reason};
use parva_sim::{Issuer, Party, Sim, Table, World};
use sandbox::SandboxGame;
use sandbox::sim::assemble;
use sandbox::sim::commands::{SetController, SetTaxRate, issuer_of};
use sandbox::sim::econ::markets::MarketMap;
use sandbox::sim::econ::tables::{
    CohortTable, MarketGoodTable, MarketTable, WorkplaceId, WorkplaceTable,
};
use sandbox::sim::econ::{self, GOLD, MINTED, TAX, WithoutTradeTable};
use sandbox::sim::tables::{ArmyTable, CountryId, CountryTable, ProvinceId, ProvinceTable};

/// Goods of the base content, by content index.
const GOODS: u32 = 6;
const GRAIN: u32 = 0;
const IRON: u32 = 2;

/// A simulation that stops at the first row a system drops.
fn strict_sim(db: &ContentDb) -> Sim {
    let mut sim = new_sim(db, SEED);
    sim.set_strict(true);
    sim
}

/// A simulation of the default world as `change` leaves it.
fn sim_of(db: &ContentDb, change: impl FnOnce(&mut World)) -> Sim {
    let (builder, mut world) = assemble(
        db,
        SEED,
        SimStart::New {
            scenario: parva_cli::DEFAULT_SCENARIO,
        },
    )
    .expect("the world is built");
    change(&mut world);
    let mut sim = builder.build(world).expect("the simulation builds");
    sim.set_strict(true);
    sim
}

/// The price of a row of `market_good` and its derivation.
fn explained(sim: &Sim, row: u32) -> (Fx, ExplainNode) {
    let goods = sim
        .world()
        .table::<MarketGoodTable>()
        .expect("the goods of the markets");
    let price = goods
        .price_column()
        .get(row as usize)
        .copied()
        .expect("a row");
    let tree = SandboxGame
        .derivation(&sim.snapshot(), "market_good", "price", row)
        .expect("a price is explained");
    (price, tree)
}

fn good_rows(sim: &Sim) -> u32 {
    let goods = sim
        .world()
        .table::<MarketGoodTable>()
        .expect("the goods of the markets");
    u32::try_from(goods.row_count()).expect("few rows")
}

/// The first node of `tree` whose label starts with `prefix`.
fn find<'a>(tree: &'a ExplainNode, prefix: &str) -> Option<&'a ExplainNode> {
    if tree.text.starts_with(prefix) {
        return Some(tree);
    }
    tree.children.iter().find_map(|child| find(child, prefix))
}

/// Every item of a price names where it comes from.
fn assert_sources(tree: &ExplainNode) {
    for label in [
        "previous price",
        "target: ",
        "share of the way",
        "previous price +",
    ] {
        assert!(
            tree.children
                .iter()
                .any(|child| child.text.starts_with(label)),
            "no `{label}` in {tree:?}"
        );
    }
    let target = find(tree, "target: ").expect("the target");
    assert!(target.children.iter().any(|item| item.text == "base"));
    for item in &target.children {
        if matches!(
            item.kind,
            ExplainKind::Contribution(_) | ExplainKind::Inactive(_)
        ) {
            assert!(
                item.text.starts_with("shortage: source ")
                    || item.text.starts_with("glut: source "),
                "{}",
                item.text
            );
        }
    }
}

#[test]
fn fifty_prices_are_explained_by_values_equal_to_their_cells() {
    let db = base_db();
    let mut sim = strict_sim(&db);
    let rows = good_rows(&sim);
    assert_eq!(rows % GOODS, 0);
    let mut moved = 0;
    let mut draws = RngStream::new(7, 0, 0, 0, 0);
    for draw in 0..50u64 {
        // Ticks in the middle of months, before and after turns of markets.
        let tick = 40 + draw * 17;
        sim.run_until(tick).expect("the run");
        let row = u32::try_from(draws.next_below(u64::from(rows))).expect("a row");
        let (price, tree) = explained(&sim, row);
        assert_eq!(tree.value, Value::Fx(price), "row {row} at tick {tick}");
        assert_sources(&tree);
        let previous = find(&tree, "previous price").expect("the price before");
        if previous.value != tree.value {
            moved += 1;
        }
    }
    assert!(moved > 20, "only {moved} prices had moved");
}

#[test]
fn the_command_line_explains_a_price_and_its_postings() {
    let dir = scratch("econ_explain");
    let (save, replay) = (dir.join("a.prvs"), dir.join("a.prvr"));
    let out = sandbox(&[
        "run",
        "--ticks",
        "200",
        "--seed",
        "1",
        "--save-out",
        text(&save),
        "--replay-out",
        text(&replay),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);

    let out = sandbox(&[
        "explain",
        text(&save),
        "--why",
        "market_good:0:price",
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let why = &document(&out)["result"]["why"];
    assert_eq!(why["tree"]["value"], why["value"]["value"], "{why}");

    let out = sandbox(&[
        "explain",
        text(&save),
        "--why",
        "market_good:0:stock",
        "--format",
        "json",
    ]);
    assert_ne!(out.code, 0);
    assert_eq!(document(&out)["error"]["code"], "query.no_derivation");

    // The treasury of a country in a month in which one of its markets took its
    // turn lists the tax with where it came from.
    let sim_tax = (0..19).find_map(|row| {
        let cell = format!("country:{row}:treasury");
        let out = sandbox(&[
            "explain",
            text(&replay),
            "--postings",
            &cell,
            "--format",
            "json",
        ]);
        assert_eq!(out.code, 0, "{}", out.stdout);
        let listed = document(&out)["result"].to_string();
        listed.contains("\"tax\"").then_some(listed)
    });
    let listed = sim_tax.expect("some country was taxed in the month");
    assert!(listed.contains("\"cohort\""), "{listed}");
}

/// The workplaces of the recipe `recipe` in the first market. The recipe that
/// makes a good has its content index.
fn workplaces_of_first_market(world: &World, recipe: u32) -> Vec<WorkplaceId> {
    let map = MarketMap::new().expect("the markets");
    let workplaces = world.table::<WorkplaceTable>().expect("the workplaces");
    map.provinces[0]
        .iter()
        .flat_map(|row| workplaces.by_province(ProvinceId::new(*row, 0)))
        .copied()
        .filter(|id| workplaces.get_recipe(*id) == Some(recipe))
        .collect()
}

/// A world in which nobody makes `good` in the first market.
fn without_the_making_of(db: &ContentDb, good: u32) -> Sim {
    sim_of(db, |world| {
        let posts = workplaces_of_first_market(world, good);
        assert!(!posts.is_empty());
        let workplaces = world.table_mut::<WorkplaceTable>().expect("the workplaces");
        for post in posts {
            workplaces.set_capacity(post, Fx::ZERO);
        }
    })
}

/// S1: grain is no longer grown in a market.
#[test]
fn a_market_that_stops_growing_grain_sees_its_price_rise_by_a_shortage() {
    let db = base_db();
    let mut control = strict_sim(&db);
    let mut starved = without_the_making_of(&db, GRAIN);
    control.run_until(360).expect("a year");
    starved.run_until(360).expect("a year");
    let (usual, _) = explained(&control, GRAIN);
    let (price, tree) = explained(&starved, GRAIN);
    assert_eq!(tree.value, Value::Fx(price));
    assert!(price > usual, "{price} is not above {usual}");
    let shortage = find(&tree, "shortage: ").expect("the shortage is listed");
    assert!(
        matches!(shortage.kind, ExplainKind::Contribution(_)),
        "{shortage:?}"
    );
    assert!(shortage.value.fx() > Fx::ZERO, "{shortage:?}");
}

/// Iron is an input only: no stratum asks for it, the smithies do.
#[test]
fn what_the_workplaces_ask_for_is_demand_that_moves_the_price() {
    let db = base_db();
    let mut sim = strict_sim(&db);
    sim.run_until(360).expect("a year");
    let goods = sim
        .world()
        .table::<MarketGoodTable>()
        .expect("the goods of the markets");
    let asked = goods
        .ids()
        .filter(|id| goods.get_good(*id) == Some(IRON))
        .filter(|id| {
            goods
                .get_demand(*id)
                .is_some_and(|demand| demand > Fx::ZERO)
        })
        .count();
    assert!(asked > 6, "iron is asked for in {asked} markets only");

    let mut starved = without_the_making_of(&db, IRON);
    starved.run_until(720).expect("two years");
    let goods = starved
        .world()
        .table::<MarketGoodTable>()
        .expect("the goods of the markets");
    let row = goods
        .ids()
        .find(|id| {
            goods
                .get_market(*id)
                .is_some_and(|market| market.index() == 0)
                && goods.get_good(*id) == Some(IRON)
        })
        .expect("the iron of the first market")
        .index();
    let (price, tree) = explained(&starved, row);
    assert_eq!(tree.value, Value::Fx(price));
    // The base price of iron is 0.6.
    assert!(
        price > Fx::from_ratio(6, 10),
        "iron costs {price}, not more than its base price"
    );
    let shortage = find(&tree, "shortage: ").expect("the shortage is listed");
    assert!(shortage.value.fx() > Fx::ZERO, "{tree:?}");
}

/// The months the tax is measured over. In the longer run what is levied comes
/// back to the markets through what the country spends.
const MONTHS: u64 = 12;

/// The taxes Italy collects in a year at `rate`, and the share of its people's
/// needs met at the end of it.
fn taxed_and_met(rate: Fx) -> (Fx, Fx) {
    let db = base_db();
    let mut sim = strict_sim(&db);
    let ita = country(&sim.snapshot(), "ita");
    let player: Issuer = issuer_of(ita);
    sim.submit(
        player,
        1,
        SetController {
            country: ita,
            ai: false,
        },
    )
    .expect("Italy is played");
    sim.run_until(1).expect("a day");
    sim.submit(player, 2, SetTaxRate { country: ita, rate })
        .expect("the rate is allowed");
    let cell = CountryTable::treasury_cell(ita);
    let mut tax = Fx::ZERO;
    // The lines of a month are closed at the start of the next one.
    for month in 1..=MONTHS {
        sim.run_until(month * 30).expect("a month");
        if let Some(line) = ledger::line(sim.world(), cell, TAX) {
            tax += line.current;
        }
    }
    let world = sim.world();
    let provinces = world.table::<ProvinceTable>().expect("the provinces");
    let cohorts = world.table::<CohortTable>().expect("the cohorts");
    let (mut people, mut served) = (Fx::ZERO, Fx::ZERO);
    for province in provinces.by_owner(ita) {
        for cohort in cohorts.by_home(*province) {
            let size = cohorts.get_size(*cohort).expect("a size");
            people += size / Fx::from_int(1_000);
            served += size / Fx::from_int(1_000) * cohorts.get_needs_met(*cohort).expect("a share");
        }
    }
    (tax, served / people)
}

/// S3: a higher tax rate brings the treasury more and leaves the people less.
#[test]
fn a_higher_tax_rate_fills_the_treasury_and_leaves_needs_unmet() {
    let (low_tax, low_met) = taxed_and_met(Fx::from_ratio(1, 10));
    let (high_tax, high_met) = taxed_and_met(Fx::from_ratio(6, 10));
    assert!(high_tax > low_tax, "{high_tax} <= {low_tax}");
    assert!(high_met < low_met, "{high_met} >= {low_met}");
}

/// The goods exported between pairs of markets in a run of `sim`, by the markets
/// of the two sides of each posting.
fn exported(mut sim: Sim, ticks: u64) -> BTreeMap<(u64, u64), u64> {
    sim.set_causality(Some(4_000_000));
    sim.run_until(ticks).expect("the run");
    let log = sim.causality().expect("it is on");
    assert_eq!(log.postings_dropped(), 0);
    // The two legs of one transfer of stock share their number.
    let mut legs: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for record in log.postings() {
        if record.reason == Reason::new("exported")
            && let Party::Cell(cell) = record.party
            && cell.table() == "market_good"
        {
            let row = cell.row() & u64::from(u32::MAX);
            legs.entry(record.id)
                .or_default()
                .push(row / u64::from(GOODS));
        }
    }
    let mut pairs: BTreeMap<(u64, u64), u64> = BTreeMap::new();
    for markets in legs.into_values() {
        if let [first, second] = markets[..] {
            *pairs
                .entry((first.min(second), first.max(second)))
                .or_default() += 1;
        }
    }
    pairs
}

/// The provinces of the markets `first` and `second` are of two countries, and
/// there are no armies to take one.
fn two_realms(world: &mut World, first: u64, second: u64, at_war: bool) {
    let map = MarketMap::new().expect("the markets");
    let ids: Vec<CountryId> = world
        .table::<CountryTable>()
        .expect("the countries")
        .ids()
        .take(2)
        .collect();
    let armies = world.table_mut::<ArmyTable>().expect("the armies");
    for army in armies.ids().collect::<Vec<_>>() {
        let _ = armies.remove(army);
    }
    let provinces = world.table_mut::<ProvinceTable>().expect("the provinces");
    for (owner, market) in ids.iter().zip([first, second]) {
        let market = usize::try_from(market).expect("a market");
        for row in &map.provinces[market] {
            provinces.set_owner(ProvinceId::new(*row, 0), *owner);
        }
    }
    if at_war {
        let countries = world.table_mut::<CountryTable>().expect("the countries");
        countries.set_at_war(ids[0], true);
        countries.set_enemy(ids[0], ids[1]);
        countries.set_at_war(ids[1], true);
        countries.set_enemy(ids[1], ids[0]);
    }
}

/// S6: the passages between two markets are closed.
#[test]
fn trade_stops_between_markets_whose_passages_war_closes() {
    let db = base_db();
    let ticks = 720;
    // The pair of neighbours that trades most in the game as it is.
    let usual = exported(strict_sim(&db), ticks);
    let (&(first, second), _) = usual
        .iter()
        .max_by_key(|(pair, count)| (**count, **pair))
        .expect("markets trade");
    let peace = exported(
        sim_of(&db, |world| two_realms(world, first, second, false)),
        ticks,
    );
    assert!(
        peace.get(&(first, second)).copied().unwrap_or(0) > 0,
        "markets {first} and {second} do not trade in peace: {peace:?}"
    );
    let war = exported(
        sim_of(&db, |world| two_realms(world, first, second, true)),
        ticks,
    );
    assert_eq!(war.get(&(first, second)), None, "{war:?}");
    assert!(!war.is_empty(), "the other markets still trade");
}

#[test]
fn money_goes_from_the_markets_to_the_people_and_stays_in_the_books() {
    let db = base_db();
    let mut sim = strict_sim(&db);
    sim.run_until(ticks_for_years(3)).expect("three years");
    let world = sim.world();
    econ::books().check(world).expect("the books balance");
    let markets = world.table::<MarketTable>().expect("the markets");
    let goods = world.table::<MarketGoodTable>().expect("the goods");
    assert!(
        markets
            .ids()
            .all(|id| markets.get_cash(id).is_some_and(|cash| cash >= Fx::ZERO))
    );
    assert!(
        goods
            .ids()
            .all(|id| goods.get_stock(id).is_some_and(|stock| stock >= Fx::ZERO))
    );
    for reason in ["tax", "spending"] {
        assert!(
            sim_has_line(&sim, reason),
            "no `{reason}` in the lines of the treasuries"
        );
    }
    let cohorts = world.table::<CohortTable>().expect("the cohorts");
    let served: Fx = cohorts
        .ids()
        .filter_map(|id| cohorts.get_needs_met(id))
        .sum();
    let mean = served / Fx::from_int(i64::try_from(cohorts.len()).expect("few cohorts"));
    assert!(mean > Fx::from_ratio(6, 10), "needs met: {mean}");
}

/// Money grows with the people: what came into the world as `minted` gold is
/// what is held beyond the opening and the events.
#[test]
fn a_growing_people_brings_new_gold_into_the_world() {
    let db = base_db();
    let mut sim = strict_sim(&db);
    let opening = gold_held(sim.world());
    sim.run_until(ticks_for_years(5)).expect("five years");
    let world = sim.world();
    econ::books().check(world).expect("the books balance");
    // The external account is what left the world: negative for what came in.
    let minted = Fx::ZERO - ledger::external(world, GOLD, MINTED);
    let events = Fx::ZERO - ledger::external(world, GOLD, econ::EVENT);
    assert!(minted > Fx::ZERO, "no gold was minted");
    assert_eq!(gold_held(world), opening + events + minted);
}

/// The gold of the treasuries, the markets and the cohorts.
fn gold_held(world: &World) -> Fx {
    let countries = world.table::<CountryTable>().expect("the countries");
    let markets = world.table::<MarketTable>().expect("the markets");
    let cohorts = world.table::<CohortTable>().expect("the cohorts");
    let treasuries = countries.ids().filter_map(|id| countries.get_treasury(id));
    let cash = markets.ids().filter_map(|id| markets.get_cash(id));
    let wealth = cohorts.ids().filter_map(|id| cohorts.get_wealth(id));
    treasuries.chain(cash).chain(wealth).sum()
}

/// S4: a plague kills a tenth of the people of the capital, however few they
/// are, so that it empties none.
#[test]
fn a_plague_kills_a_tenth_of_the_people_of_the_capital() {
    let dir = scratch("econ_plague");
    let file = dir.join("plague.jsonc");
    let case = |people: u32, died: u32| {
        format!(
            r#"{{ "name": "a capital of {people} thousand loses {died}",
                "world": {{ "country": {{ "0": {{ "capital": 3, "stability": 50 }} }},
                    "province": {{ "3": {{ "population": {people}, "development": 4 }} }} }},
                "scopes": {{ "actor": 0 }},
                "effects": {{ "from": {{ "kind": "event", "id": "plague", "field": "/immediate" }} }},
                "expect": {{ "writes": [
                    {{ "target": "province.population", "row": 3, "op": "add", "value": -{died} }},
                    {{ "target": "province.development", "row": 3, "op": "add", "value": "-0.5" }},
                    {{ "target": "country.stability", "row": 0, "op": "add", "value": -5 }},
                ] }} }}"#
        )
    };
    fs::write(
        &file,
        format!(
            r#"{{ "tests": [ {}, {} ] }}"#,
            case(50, 5),
            case(20_000, 2_000)
        ),
    )
    .expect("the test file is written");
    let base = base_layer();
    let out = sandbox(&[
        "test-rules",
        text(&file),
        "--content",
        text(&base),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_eq!(document(&out)["result"]["total"], 2);
}

/// Whether some treasury has postings of `reason` this month or the last.
fn sim_has_line(sim: &Sim, reason: &'static str) -> bool {
    let world = sim.world();
    let countries = world.table::<CountryTable>().expect("the countries");
    countries.ids().any(|id| {
        ledger::line(world, CountryTable::treasury_cell(id), Reason::new(reason))
            .is_some_and(|line| line.current != Fx::ZERO || line.previous != Fx::ZERO)
    })
}

/// A layer with one price modifier whose amount is `amount`.
fn price_layer(name: &str, amount: &str) -> PathBuf {
    let dir = scratch(name);
    fs::write(
        dir.join("price_layer.jsonc"),
        format!(
            r#"{{ "definitions": [
                {{ "kind": "price_modifier", "id": "stray",
                  "data": {{ "name": "price_modifier.glut.name",
                    "amount": "{amount}" }} }} ] }}"#
        ),
    )
    .expect("the layer is written");
    dir
}

/// S9: a price rule that reads what does not keep its value is refused, with
/// the file, the line and the column.
#[test]
fn a_price_rule_that_reads_beyond_its_row_is_refused_by_validate() {
    for (name, amount) in [
        ("econ_price_table", "market_good.market.cash"),
        ("econ_price_actor", "actor.treasury"),
        ("econ_price_column", "market_good.stock"),
        ("econ_price_itself", "market_good.price"),
        ("econ_price_clock", "year()"),
    ] {
        let layer = price_layer(name, amount);
        let db = build_db(&[base_layer(), layer.clone()]);
        let findings = SandboxGame.check_setup(&db);
        let finding = findings
            .iter()
            .find(|finding| finding.message.contains("price_modifier `stray`"))
            .unwrap_or_else(|| panic!("{amount} was taken: {findings:?}"));
        let at = finding.location.as_ref().expect("a location");
        assert!(at.file.ends_with("price_layer.jsonc"), "{at}");
        assert!(at.line > 0 && at.column > 0, "{at}");

        let out = sandbox(&[
            "validate",
            "--content",
            text(&base_layer()),
            "--content",
            text(&layer),
            "--format",
            "json",
        ]);
        assert_eq!(out.code, 4, "{amount}: {}", out.stdout);
        assert!(out.stdout.contains("price_layer.jsonc"), "{}", out.stdout);
    }
    // A rule of a country has no row of a market to read.
    let dir = scratch("econ_country_reads_markets");
    fs::write(
        dir.join("reach.jsonc"),
        r#"{ "definitions": [
            { "kind": "modifier", "id": "reach",
              "data": { "name": "modifier.war_footing.name",
                "amount": "market_good.supply" } } ] }"#,
    )
    .expect("the layer is written");
    let db = build_db(&[base_layer(), dir]);
    let findings = SandboxGame.check_setup(&db);
    assert!(
        findings
            .iter()
            .any(|finding| finding.message.contains("may read `actor` only")),
        "{findings:?}"
    );
}

#[test]
fn a_save_of_a_build_with_a_module_left_out_is_refused() {
    let db = base_db();
    // What a build without `trade` adds to its world and declares.
    let sim = sim_of(&db, |world| {
        world
            .insert(WithoutTradeTable::new())
            .expect("the mark is new");
    });
    let identity = SaveIdentity {
        game_id: "sandbox".to_owned(),
        game_version: SandboxGame.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: SandboxGame.map_fingerprint(),
    };
    let mut theirs = SandboxGame
        .content_registry(&db)
        .expect("the registry builds");
    theirs
        .register::<WithoutTradeTable>()
        .expect("the mark is declared");
    let bytes =
        encode_sim(&sim, &identity, &theirs, &SaveOptions::default()).expect("the save encodes");
    let ours = SandboxGame
        .content_registry(&db)
        .expect("the registry builds");
    let expect = Expect {
        game_id: Some("sandbox".to_owned()),
        content_fingerprint: Some(*db.fingerprint().as_bytes()),
        map_fingerprint: Some(SandboxGame.map_fingerprint()),
    };
    let error = load_save(bytes.clone(), &ours, &expect, &Limits::default())
        .expect_err("the build with trade refuses it");
    assert!(
        matches!(&error, SaveError::TableMismatch(table) if table == "without_trade"),
        "{error}"
    );

    let path = scratch("econ_marked").join("a.prvs");
    fs::write(&path, bytes).expect("the save is written");
    let out = sandbox(&[
        "run",
        "--from-save",
        text(&path),
        "--ticks",
        "1",
        "--format",
        "json",
    ]);
    assert_ne!(out.code, 0);
    assert_eq!(document(&out)["error"]["code"], "save.invalid");
}
