//! The point the tick budget is stated at (a year of `s30k`), the longest event queue a
//! world may have and the two shapes of route queries. All take a release build, so
//! `cargo test -p stress --release` runs it and a debug test run skips it. With
//! `-- --nocapture` it prints what `bench` measured and how long the queries took.

mod common;

use std::collections::BTreeSet;

use common::*;
use parva_cli::{DEFAULT_SCENARIO, Game, SimStart};
use parva_content::{DiskSource, Vfs};
use parva_det::RngStream;
use parva_host::metrics::Stopwatch;
use stress::map::Atlas;
use stress::options::MAX_QUEUE;
use stress::{Profile, Scenario, StressGame, StressMap};

/// Steps a year of `s30k` in-process and returns the longest the queue was between two ticks
/// and the events that ran in the first and in the last 30 days.
fn watch_the_queue() -> (usize, u64, u64) {
    let game = StressGame::new(Some(Scenario::new(Profile::S30k)), Some(map(30_000)));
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
    let mut longest = sim.world().events().len();
    let mut events = Vec::new();
    for _ in 0..365 {
        events.push(u64::from(sim.step().expect("the tick runs").events_run));
        longest = longest.max(sim.world().events().len());
    }
    let first = events.iter().take(30).sum();
    let last = events.iter().rev().take(30).sum();
    (longest, first, last)
}

#[test]
#[cfg_attr(debug_assertions, ignore = "needs a release build")]
fn thirty_thousand_provinces_run_a_year_and_replay() {
    let dir = scratch("s30k");
    let map = map_file(&dir, 30_000);
    let replay = text(&dir.join("year.prvr"));
    let save = dir.join("year.prvs");
    let world = ["--map", &map, "--profile", "s30k"];

    let save_out = text(&save);
    let outputs = ["--replay-out", &replay, "--save-out", &save_out];
    let run = result(&[&world[..], &["run", "--years", "1"], &outputs[..]].concat());
    assert_eq!(number(&run, "/ticks_run"), 365);
    let again = result(&[&world[..], &["replay", &replay]].concat());
    assert_eq!(hash(&again), hash(&run));

    let bench = result(&[&world[..], &["bench", "--years", "1"]].concat());
    assert_eq!(hash(&bench), hash(&run));
    let queued = number(&bench, "/memory/queue/events");
    assert!((10_000..11_000).contains(&queued), "{queued}");
    for key in ["tick_time", "phases", "systems", "effects", "memory"] {
        println!("{key}: {}", bench[key]);
    }

    let (longest, first, last) = watch_the_queue();
    println!("longest queue: {longest}; events in the first 30 days: {first}, last: {last}");
    assert!((10_000..11_000).contains(&longest), "{longest}");

    // What an autosave writes: the cohorts take most of it.
    let size = std::fs::metadata(&save).expect("the save").len();
    println!("save after a year: {size} bytes");
    assert!(size > 100_000 * 23 * 2, "{size}");
}

#[test]
#[cfg_attr(debug_assertions, ignore = "needs a release build")]
fn the_longest_queue_is_saved_and_loaded() {
    let dir = scratch("queue");
    let map = map_file(&dir, 1_000);
    let save = text(&dir.join("queue.prvs"));
    let queue = MAX_QUEUE.to_string();
    // The most actors the map holds, so that commands wait in the queue beside the events.
    let world = [
        "--map",
        &map,
        "--profile",
        "s1k",
        "--actors",
        "500",
        "--queue",
        &queue,
    ];

    result(&[&world[..], &["run", "--ticks", "10", "--save-out", &save]].concat());
    let rest = result(&[&world[..], &["run", "--ticks", "1", "--from-save", &save]].concat());
    assert_eq!(number(&rest, "/start_tick"), 10);
    assert!(number(&rest, "/metrics/events_run") > 1_000);
}

/// Memory of the route cache of the shipped tuning.
const ROUTE_CACHE_BYTES: usize = 64 * 1024 * 1024;

fn pick(rng: &mut RngStream, rows: &[u32]) -> u32 {
    let count = u64::try_from(rows.len()).expect("the count fits");
    rows[usize::try_from(rng.next_below(count)).expect("the index fits")]
}

/// The rows `steps` marches away from `origin`, or the farthest there are.
fn ring(map: &StressMap, origin: u32, steps: u32) -> Vec<u32> {
    let mut seen = BTreeSet::from([origin]);
    let mut ring = vec![origin];
    for _ in 0..steps {
        let mut next = Vec::new();
        for &row in &ring {
            for &to in map.neighbours(row) {
                if seen.insert(to) {
                    next.push(to);
                }
            }
        }
        if next.is_empty() {
            break;
        }
        ring = next;
    }
    ring
}

/// How many rows an army standing in `origin` can reach, `origin` included.
fn component(map: &StressMap, origin: u32) -> usize {
    let mut seen = BTreeSet::from([origin]);
    let mut open = vec![origin];
    while let Some(row) = open.pop() {
        for &to in map.neighbours(row) {
            if seen.insert(to) {
                open.push(to);
            }
        }
    }
    seen.len()
}

/// Asks a fresh atlas for every pair and prints what it took.
fn measure(name: &str, map: &std::sync::Arc<StressMap>, per_day: usize, queries: &[(u32, u32)]) {
    let atlas = Atlas::new(std::sync::Arc::clone(map), ROUTE_CACHE_BYTES);
    let watch = Stopwatch::start();
    let costs: Vec<Option<u64>> = queries
        .iter()
        .map(|&(from, to)| atlas.route_cost(from, to))
        .collect();
    let elapsed = watch.elapsed();
    let found = costs.iter().flatten().count();
    let sum = costs
        .iter()
        .flatten()
        .fold(0u64, |sum, &cost| sum.wrapping_add(cost));
    let count = u32::try_from(queries.len()).expect("the count fits");
    let per_day = u32::try_from(per_day).expect("the count fits");
    println!(
        "{name}: {count} queries, {found} routes (cost sum {sum}), total {elapsed:?}, \
         per query {:?}, per day {:?}, {} provinces settled per query",
        elapsed / count,
        elapsed / count * per_day,
        atlas.settled() / u64::from(count)
    );
}

/// Two shapes of route queries on `s30k`, for information: the load of the stress world
/// (one target a day anywhere on the map, from one of 1,000 capitals) and what armies ask
/// (50 targets a day, each about ten marches from where it starts). Nothing is asserted
/// about the times.
#[test]
#[cfg_attr(debug_assertions, ignore = "needs a release build")]
fn route_queries_far_and_near() {
    let map = map(30_000);
    let land = map.land().to_vec();
    let mut rng = RngStream::new(SEED, 0, 0, 0, 0);

    let capitals: Vec<u32> = (0..1_000).map(|_| pick(&mut rng, &land)).collect();
    println!(
        "a search of the whole map from the first capital settles {} provinces",
        component(&map, capitals[0])
    );
    let far: Vec<(u32, u32)> = (0..730)
        .map(|_| (pick(&mut rng, &capitals), pick(&mut rng, &land)))
        .collect();
    measure("far, 1 a day", &map, 1, &far);

    let near: Vec<(u32, u32)> = (0..50 * 20)
        .map(|_| {
            let from = pick(&mut rng, &land);
            (from, pick(&mut rng, &ring(&map, from, 10)))
        })
        .collect();
    measure("near, 50 a day", &map, 50, &near);
}
