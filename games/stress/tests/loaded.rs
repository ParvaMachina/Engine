//! What the command line has no number for, of the world the tick budget is stated at with
//! the `ai` and `knowledge` loads: the time of a full hash, what the turns of the actors came
//! to and how many candidates they scored. It is a measurement, run in release on demand
//! (`scripts/measure.sh` runs it):
//!
//! ```bash
//! cargo test -p stress --release --test loaded -- --ignored --nocapture
//! ```

mod common;

use common::*;
use parva_ai::Limits;
use parva_cli::{DEFAULT_SCENARIO, Game, SimStart};
use parva_content::{DiskSource, Vfs};
use parva_host::metrics::Stopwatch;
use parva_sim::Sim;
use stress::options::Load;
use stress::{Profile, Scenario, StressGame};

/// How often the full hash is taken; the median is printed.
const HASHES: usize = 5;

/// Records each ring of the causality log holds: more than the turns of a year.
const LOG: usize = 1 << 17;

/// A year of `scenario`, with the causality log on if `logged`.
fn a_year(scenario: Scenario, logged: bool) -> Sim {
    let game = StressGame::new(Some(scenario), Some(map(30_000)));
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
    sim.set_causality(logged.then_some(LOG));
    for _ in 0..365 {
        sim.step().expect("the tick runs");
    }
    sim
}

/// The median milliseconds, with two decimals, of hashing every cell of the world anew.
fn full_hash(sim: &Sim) -> String {
    let mut micros: Vec<u128> = (0..HASHES)
        .map(|_| {
            let started = Stopwatch::start();
            let hash = sim.world().hash_from_scratch();
            let spent = started.elapsed().as_micros();
            assert_eq!(hash, sim.world().hash());
            spent
        })
        .collect();
    micros.sort_unstable();
    let median = micros[HASHES / 2];
    format!("{}.{:02}", median / 1000, median % 1000 / 10)
}

/// Prints how many candidates the turns of the `ai` system scored, and how many of them a
/// lower cap would have left out. The `truncated` counter cannot say it: a turn with more to
/// order than its five orders counts as cut short too.
fn print_candidates(sim: &Sim) {
    let log = sim.causality().expect("the log is on");
    assert_eq!(log.ai_dropped(), 0, "the log holds the whole year");
    let counts: Vec<u64> = log
        .ai_decisions()
        .filter(|record| record.decision.system_name == "ai")
        .map(|record| u64::from(record.decision.considered))
        .collect();
    let turns = u64::try_from(counts.len()).expect("a count of turns");
    assert!(turns > 0, "the `ai` system took turns");
    let cap = u64::from(Limits::DEFAULT.candidates);
    let total: u64 = counts.iter().sum();
    let tenths = total * 10 / turns;
    println!(
        "candidates of `ai` turns in a year: mean {}.{}, {} to {}, {} of {turns} turns at the cap of {cap}",
        tenths / 10,
        tenths % 10,
        counts.iter().min().expect("a turn"),
        counts.iter().max().expect("a turn"),
        counts.iter().filter(|count| **count >= cap).count(),
    );
    // Arithmetic on this run only: a run with a lower cap decides, and so goes on, otherwise.
    for lower in [48, 32] {
        let left: u64 = counts.iter().map(|count| count.saturating_sub(lower)).sum();
        let permille = left * 1000 / total.max(1);
        println!(
            "candidates a cap of {lower} would leave out: {}.{} %",
            permille / 10,
            permille % 10
        );
    }
}

#[test]
#[ignore = "a measurement, run in release on demand"]
fn the_full_hash_and_the_turns_of_the_loaded_world() {
    let plain = Scenario::new(Profile::S30k);
    let loaded = plain.clone().with(Load::Ai).with(Load::Knowledge);
    println!("full hash, s30k: {} ms", full_hash(&a_year(plain, false)));
    let sim = a_year(loaded, true);
    println!(
        "full hash, s30k with ai and knowledge: {} ms",
        full_hash(&sim)
    );
    for (system, counters) in sim.systems().iter().zip(sim.counters()) {
        if system.name().starts_with("ai") {
            println!(
                "turns of `{}` in a year: {} rows, {} orders, {} refused, {} cut short by a budget or the order limit, {} failed",
                system.name(),
                counters.decisions,
                counters.commands,
                counters.rejected,
                counters.truncated,
                counters.row_errors,
            );
            assert_eq!(counters.row_errors, 0);
        }
    }
    print_candidates(&sim);
}
