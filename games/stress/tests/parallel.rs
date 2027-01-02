//! A large profile with the decide systems on several threads: the run ends as it
//! does on one, and its replay verifies on any number (`--threads`). `s30k` is
//! the profile whose months start with ticks large enough to go to the threads
//! by themselves; forty ticks hold two of them. With the optional loads the rows
//! of the `ai`, `ai.strategy` and `market` row systems are split across the
//! threads as well.

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use common::*;
use parva_cli::game::SetupFinding;
use parva_cli::{BoxError, ContentLayer, Game, Io, SimStart, run_game};
use parva_content::{ContentCompiler, ContentDb};
use parva_save::TableRegistry;
use parva_sim::{Boundary, ContentSwap, Sim, SystemSpan, TickObserver};
use stress::options::Load;
use stress::{Profile, Scenario, StressGame};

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

/// The game, with every simulation it builds watched by `pool`.
struct Watched {
    game: StressGame,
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
        sim.set_observer(self.pool.watch());
        Ok(sim)
    }
}

#[test]
fn forty_ticks_hash_the_same_on_one_four_and_eight_threads() {
    hashes_the_same_on_any_thread_count(Scenario::new(Profile::S30k), "parallel");
}

#[test]
fn the_optional_loads_hash_the_same_on_one_four_and_eight_threads() {
    let scenario = Scenario::new(Profile::S30k)
        .with(Load::Ai)
        .with(Load::Knowledge)
        .with(Load::Economy);
    hashes_the_same_on_any_thread_count(scenario, "parallel-loads");
}

fn hashes_the_same_on_any_thread_count(scenario: Scenario, name: &str) {
    let replay = text(&scratch(name).join("four.prvr"));
    let pool = Pool::default();
    let game = Watched {
        game: StressGame::new(Some(scenario), Some(map(30_000))),
        pool: pool.clone(),
    };
    // The result of a command, and whether ticks of it went to the threads.
    let watched = |args: &[&str]| {
        let mut argv = vec!["stress"];
        argv.extend_from_slice(args);
        argv.extend_from_slice(&["--format", "json"]);
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = run_game(
            &game,
            argv,
            &mut Io {
                out: &mut stdout,
                err: &mut stderr,
            },
        );
        let out = Out {
            code,
            stdout: String::from_utf8(stdout).expect("stdout is text"),
            stderr: String::from_utf8(stderr).expect("stderr is text"),
        };
        assert_eq!(out.code, 0, "{}", out.stdout);
        (document(&out)["result"].clone(), pool.take() > 0)
    };
    let run = |threads: &str, more: &[&str]| {
        let mut args = vec!["run", "--ticks", "40", "--threads", threads];
        args.extend_from_slice(more);
        let (result, pooled) = watched(&args);
        assert_eq!(pooled, threads != "1", "{threads} threads");
        hash(&result).to_owned()
    };
    let one = run("1", &[]);
    assert_eq!(run("4", &["--replay-out", &replay]), one);
    assert_eq!(run("8", &[]), one);
    for threads in ["1", "8"] {
        let (verified, pooled) = watched(&["replay", &replay, "--threads", threads]);
        assert_eq!(verified["verified"], true, "{threads}");
        assert_eq!(pooled, threads != "1", "replay on {threads}");
    }
}
