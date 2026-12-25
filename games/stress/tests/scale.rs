//! The point the tick budget is stated at (a year of `s30k`) and the longest event queue a
//! world may have. Both take a release build, so
//! `cargo test -p stress --release` runs it and a debug test run skips it. With
//! `-- --nocapture` it prints what `bench` measured.

mod common;

use common::*;
use parva_cli::{DEFAULT_SCENARIO, Game, SimStart};
use parva_content::{DiskSource, Vfs};
use stress::options::MAX_QUEUE;
use stress::{Profile, Scenario, StressGame};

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
