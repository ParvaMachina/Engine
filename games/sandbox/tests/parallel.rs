//! The whole game with the decide systems on several threads: the run is the run
//! of one thread, tick by tick (`--threads`).
//!
//! The game is small, so by itself no tick of it would go to the threads
//! (`Sim::set_threads`). These tests lower that threshold to nothing and check
//! that the ticks did run there: its systems, events, rules, AI and route cache
//! side by side.

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use common::*;
use parva_cli::game::SetupFinding;
use parva_cli::{BoxError, ContentLayer, Game, SimStart};
use parva_content::{ContentCompiler, ContentDb};
use parva_save::TableRegistry;
use parva_sim::{
    Boundary, ContentSwap, DecisionRecord, MAX_THREADS, Shuffle, Sim, SystemSpan, TickObserver,
};
use sandbox::SandboxGame;

/// Long enough for wars, sieges, events with their commands and the AI's orders.
const TICKS: u64 = 1_100;

/// The ticks in which a decide system ran on a worker thread.
#[derive(Clone, Default)]
struct Pool(Arc<Mutex<BTreeSet<u64>>>);

impl Pool {
    fn watch(&self) -> Box<dyn TickObserver> {
        Box::new(Watch {
            pool: self.clone(),
            tick: 0,
        })
    }

    /// How many ticks went there since the last call.
    fn take(&self) -> usize {
        std::mem::take(&mut *self.0.lock().expect("not poisoned")).len()
    }
}

struct Watch {
    pool: Pool,
    tick: u64,
}

impl TickObserver for Watch {
    fn tick(&mut self, tick: u64, _boundary: Boundary) {
        self.tick = tick;
    }

    fn decide_span(&mut self, _system: u32, _name: &'static str) -> Option<Box<dyn SystemSpan>> {
        Some(Box::new(Span {
            pool: self.pool.clone(),
            tick: self.tick,
            on_worker: false,
        }))
    }
}

struct Span {
    pool: Pool,
    tick: u64,
    on_worker: bool,
}

impl SystemSpan for Span {
    fn boundary(&mut self, _boundary: Boundary) {
        self.on_worker = std::thread::current()
            .name()
            .is_some_and(|name| name.starts_with("parva-decide-"));
    }

    fn join(self: Box<Self>) {
        if self.on_worker {
            self.pool.0.lock().expect("not poisoned").insert(self.tick);
        }
    }
}

/// The game, with every simulation it builds watched by `pool`,
/// all of whose ticks may go to the threads.
struct Watched {
    game: SandboxGame,
    pool: Pool,
}

impl Game for Watched {
    fn id(&self) -> &str {
        self.game.id()
    }

    fn version(&self) -> &str {
        self.game.version()
    }

    fn content_compiler(&self) -> Result<ContentCompiler, BoxError> {
        self.game.content_compiler()
    }

    fn default_content_layers(&self) -> Vec<ContentLayer> {
        self.game.default_content_layers()
    }

    fn table_registry(&self) -> Result<TableRegistry, BoxError> {
        self.game.table_registry()
    }

    fn content_registry(&self, content: &ContentDb) -> Result<TableRegistry, BoxError> {
        self.game.content_registry(content)
    }

    fn map_fingerprint(&self) -> [u8; 32] {
        self.game.map_fingerprint()
    }

    fn base_locale(&self) -> &str {
        self.game.base_locale()
    }

    fn check_setup(&self, content: &ContentDb) -> Vec<SetupFinding> {
        self.game.check_setup(content)
    }

    fn bind_content(&self, content: &ContentDb) -> Result<ContentSwap, BoxError> {
        self.game.bind_content(content)
    }

    fn build_sim(
        &self,
        content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError> {
        let mut sim = self.game.build_sim(content, seed, start)?;
        sim.set_dispatch_threshold(0);
        sim.set_observer(self.pool.watch());
        Ok(sim)
    }
}

/// A few threads, and at least as many as the machine has.
fn thread_counts() -> [u32; 2] {
    let machine = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let many = u32::try_from(machine).unwrap_or(MAX_THREADS);
    [4, many.clamp(8, MAX_THREADS)]
}

struct Run {
    sim: Sim,
    commands: Vec<String>,
    decisions: Vec<DecisionRecord>,
    pooled_ticks: usize,
}

fn run(threads: u32, shuffle: Option<Shuffle>) -> Run {
    let pool = Pool::default();
    let game = Watched {
        game: SandboxGame,
        pool: pool.clone(),
    };
    let start = SimStart::New {
        scenario: parva_cli::DEFAULT_SCENARIO,
    };
    let mut sim = game
        .build_sim(&base_db(), SEED, start)
        .expect("the simulation builds");
    sim.set_threads(threads).expect("the threads start");
    sim.set_shuffle(shuffle);
    sim.set_causality(Some(1_000_000));
    sim.run_until(TICKS).expect("the run");
    let commands = sim
        .command_log()
        .sourced()
        .map(|entry| format!("{entry:?}"))
        .collect();
    let decisions = sim.causality().expect("it is on").iter().cloned().collect();
    Run {
        sim,
        commands,
        decisions,
        pooled_ticks: pool.take(),
    }
}

/// Every tick of the game has two or more decide systems due: all of them go.
fn all_of(ticks: u64) -> usize {
    usize::try_from(ticks).expect("a small number")
}

#[test]
fn every_tick_is_the_same_on_any_number_of_threads() {
    for shuffle in [None, Some(Shuffle::with_entities(7))] {
        let one = run(1, shuffle);
        assert!(!one.commands.is_empty() && !one.decisions.is_empty());
        assert_eq!(one.pooled_ticks, 0);
        for threads in thread_counts() {
            let many = run(threads, shuffle);
            let what = format!("{threads} threads, {shuffle:?}");
            assert_eq!(many.pooled_ticks, all_of(TICKS), "{what}");
            let diverged = one
                .sim
                .hash_log()
                .entries()
                .iter()
                .zip(many.sim.hash_log().entries())
                .find(|(a, b)| a != b)
                .map(|(a, _)| a.tick);
            assert_eq!(diverged, None, "{what}");
            assert_eq!(one.commands, many.commands, "{what}");
            assert_eq!(one.decisions, many.decisions, "{what}");
            assert!(
                one.sim.world().canonical_bytes() == many.sim.world().canonical_bytes(),
                "{what}: the worlds differ"
            );
        }
    }
}

/// A hundred years on four and on eight threads, from two seeds, end in the
/// world of one thread, with every invariant held at every tick (the books of the
/// ledger among them) and no row of a system dropped.
#[test]
fn a_century_ends_the_same_on_one_four_and_eight_threads() {
    let db = base_db();
    let century = |seed: u64, threads: u32| {
        let mut sim = new_sim(&db, seed);
        sim.set_strict(true);
        sim.set_threads(threads).expect("the threads start");
        sim.set_dispatch_threshold(0);
        sim.run_until(ticks_for_years(100)).expect("a century runs");
        sim.world().hash()
    };
    std::thread::scope(|scope| {
        for seed in [1, 2] {
            scope.spawn(move || {
                let one = century(seed, 1);
                for threads in [4, 8] {
                    assert_eq!(
                        century(seed, threads),
                        one,
                        "seed {seed}, {threads} threads"
                    );
                }
            });
        }
    });
}

/// The command line: ten years end in the same hash, plain and shuffled, and
/// what a run on four threads recorded verifies on any number.
#[test]
fn ten_years_of_the_command_line_hash_the_same_on_four_threads() {
    let replay = scratch("parallel-cli").join("four.prvr");
    let pool = Pool::default();
    let game = Watched {
        game: SandboxGame,
        pool: pool.clone(),
    };
    // The result of a command and the ticks of it that went to the threads.
    let result = |args: &[&str]| {
        let mut args = args.to_vec();
        args.extend_from_slice(&["--format", "json"]);
        let out = run_on(&game, &args);
        assert_eq!(out.code, 0, "{}", out.stdout);
        (document(&out)["result"].clone(), pool.take())
    };
    let ticks = ticks_for_years(10);
    let hash = |threads: &str, more: &[&str]| {
        let mut args = vec!["run", "--years", "10", "--seed", "1", "--threads", threads];
        args.extend_from_slice(more);
        let (result, pooled) = result(&args);
        let expected = if threads == "1" { 0 } else { all_of(ticks) };
        assert_eq!(pooled, expected, "{args:?}");
        result["final_hash"].as_str().expect("a hash").to_owned()
    };
    let one = hash("1", &[]);
    assert_eq!(hash("4", &["--replay-out", text(&replay)]), one);
    assert_eq!(hash("4", &["--shuffle-order", "7:entities"]), one);
    for (threads, expected) in [("1", 0), ("4", all_of(ticks))] {
        let (verified, pooled) = result(&["replay", text(&replay), "--threads", threads]);
        assert_eq!(verified["verified"], true, "{threads}");
        assert_eq!(pooled, expected, "replay on {threads}");
    }
}
