//! The `economy` load on the smallest profile: it runs with the other loads, books every
//! transfer, replays, resumes from a save and gives the same world on any number of threads.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::*;
use parva_det::Fx;
use parva_sim::Sim;
use parva_sim::ledger::{LedgerLineTable, Party};
use stress::options::Load;
use stress::tables::{MarketGoodTable, MarketTable, PopTable};
use stress::{Profile, Scenario, StressGame};

/// The options of the world the tick budget is stated at, on the smallest profile.
fn world(map: &str) -> [&str; 10] {
    [
        "--map",
        map,
        "--profile",
        "s1k",
        "--with",
        "ai,knowledge,economy",
        "--without",
        "monthly",
        "--cohorts",
        "0",
    ]
}

#[test]
fn a_year_of_the_economy_replays_resumes_and_measures() {
    let dir = scratch("economy-year");
    let map = map_file(&dir, 1_000);
    let replay = text(&dir.join("run.prvr"));
    let half = text(&dir.join("half.prvs"));
    let world = world(&map);

    let run = result(
        &[
            &world[..],
            &["run", "--years", "1", "--replay-out", &replay],
        ]
        .concat(),
    );
    assert_eq!(run["game"]["id"], "stress-s1k-c0-xm-oaky");
    let failures = run["row_failures"].as_array();
    assert!(failures.is_none_or(Vec::is_empty), "{failures:?}");

    let again = result(&[&world[..], &["replay", &replay]].concat());
    assert_eq!(again["verified"], true);
    assert_eq!(hash(&again), hash(&run));

    let first = [&world[..], &["run", "--ticks", "180", "--save-out", &half]].concat();
    result(&first);
    let resume = ["run", "--ticks", "185", "--from-save", &half];
    let rest = result(&[&world[..], &resume].concat());
    assert_eq!(hash(&rest), hash(&run));

    for threads in ["1", "4"] {
        let same = ["run", "--years", "1", "--threads", threads];
        let same = result(&[&world[..], &same].concat());
        assert_eq!(hash(&same), hash(&run), "{threads} threads");
    }

    let bench = result(&[&world[..], &["bench", "--years", "1"]].concat());
    assert_eq!(hash(&bench), hash(&run));
    let names: Vec<&str> = bench["systems"]
        .as_array()
        .expect("systems")
        .iter()
        .filter_map(|system| system["name"].as_str())
        .collect();
    for name in ["market", "knowledge:census", "knowledge:market_good"] {
        assert!(names.contains(&name), "{name} in {names:?}");
    }
}

/// The smallest profile with the `economy` load alone, built without the command line.
fn economy_sim() -> Sim {
    use parva_cli::{DEFAULT_SCENARIO, Game, SimStart};
    use parva_content::{DiskSource, Vfs};

    let scenario = Scenario::new(Profile::S1k).with(Load::Economy);
    let game = StressGame::new(Some(scenario), Some(map(1_000)));
    let mut vfs = Vfs::new();
    for layer in game.default_content_layers() {
        let source = DiskSource::new(&layer.path).expect("the layer opens");
        vfs.add_layer(layer.name, source)
            .expect("the layer is added");
    }
    let compiler = game.content_compiler().expect("the compiler builds");
    let db = compiler.build(&vfs).expect("the content is valid").db;
    let start = SimStart::New {
        scenario: DEFAULT_SCENARIO,
    };
    let mut sim = game.build_sim(&db, SEED, start).expect("the world builds");
    sim.set_causality(Some(1 << 17));
    sim
}

#[test]
fn every_market_takes_its_turn_once_a_quarter() {
    let mut sim = economy_sim();
    // The months (from the first one, `0`) and the day of the turns of every market: a turn
    // pays the wages out of the till of the market.
    let mut turns: BTreeMap<u64, Vec<(i32, u8)>> = BTreeMap::new();
    let mut read = 0;
    for _ in 0..365 {
        let date = sim.date().expect("the date");
        sim.step().expect("the tick runs");
        let log = sim.causality().expect("the log is on");
        for posting in log.postings().filter(|posting| posting.id >= read) {
            let Party::Cell(cell) = posting.party else {
                continue;
            };
            if cell.table() == "market"
                && posting.reason.name() == "wage"
                && posting.delta < Fx::ZERO
            {
                let month = (date.year - 1) * 12 + i32::from(date.month) - 1;
                turns.entry(cell.row()).or_default().push((month, date.day));
            }
        }
        read = log.postings().next_back().map_or(read, |last| last.id + 1);
    }

    let markets = sim.world().table::<MarketTable>().expect("markets");
    assert_eq!(turns.len(), markets.ids().count());
    let mut first_months = BTreeSet::new();
    for (market, taken) in &turns {
        let (first, day) = taken[0];
        first_months.insert(first % 3);
        // Never on the first day, which the monthly systems load.
        assert!(day > 1, "market {market}: day {day}");
        let quarterly: Vec<(i32, u8)> = (0..4).map(|turn| (first + 3 * turn, day)).collect();
        assert_eq!(taken, &quarterly, "market {market}");
    }
    assert_eq!(first_months.len(), 3, "{first_months:?}");
}

#[test]
fn markets_book_prices_move_and_goods_and_people_change_hands() {
    let mut sim = economy_sim();
    let people = |sim: &parva_sim::Sim| -> Fx {
        let pops = sim.world().table::<PopTable>().expect("pops");
        pops.ids().filter_map(|id| pops.get_size(id)).sum()
    };
    let before = people(&sim);
    // Five years: on this small map the first pops fall destitute, and some of them move,
    // only late. The conservation invariant of the ledger runs every tick and fails the step
    // if a unit appears or vanishes. The ring holds more than a month of postings, and in a
    // month a third of the markets takes its turn.
    let mut reasons = BTreeSet::new();
    for day in 1..=1_800 {
        sim.step().expect("the tick runs");
        if day % 30 == 0 {
            let log = sim.causality().expect("the log is on");
            reasons.extend(log.postings().map(|posting| posting.reason.name()));
        }
    }

    let goods = sim.world().table::<MarketGoodTable>().expect("goods");
    let moved = goods
        .ids()
        .filter(|&id| goods.get_price(id) != goods.get_price_before(id))
        .count();
    assert!(moved > 0, "no price moved");
    assert!(goods.ids().any(|id| goods.get_traded(id) > Some(Fx::ZERO)));
    assert_ne!(people(&sim), before);
    let lines = sim.world().table::<LedgerLineTable>().expect("lines");
    assert!(lines.ids().next().is_some(), "the treasuries have lines");

    for reason in [
        "bought", "wage", "tax", "upkeep", "made", "used", "eaten", "spoiled", "born", "died",
        "moved", "exported",
    ] {
        assert!(reasons.contains(reason), "{reason} in {reasons:?}");
    }
}
