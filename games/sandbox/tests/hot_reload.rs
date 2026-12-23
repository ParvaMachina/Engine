//! Hot reload (ADR-017): while `run --watch-content` runs, a changed content file
//! is compiled and swapped in; the sandbox's compiled modifiers and events are
//! replaced, the swap is recorded in the replay, and a broken file leaves the old
//! content running.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use common::*;
use parva_cli::Game;
use parva_save::{Expect, Limits, load_save_file};
use parva_sim::EventHistoryTable;
use sandbox::SandboxGame;
use serde_json::{Value, json};

const TICKS: u64 = 400;

/// A copy of the base content that a run can watch and a test can edit.
fn live_copy(dir: &Path) -> PathBuf {
    let live = dir.join("live");
    fs::create_dir_all(&live).expect("the layer directory");
    for entry in fs::read_dir(base_layer()).expect("the base layer") {
        let path = entry.expect("an entry").path();
        // The content files are at the top; `l10n/` holds no content.
        if path.is_dir() {
            continue;
        }
        let name = path.file_name().expect("a file name");
        fs::copy(&path, live.join(name)).expect("the file is copied");
    }
    live
}

/// Replaces `from` with `to` in `file`, in one step so the watcher never reads a
/// half written file.
fn edit(file: &Path, from: &str, to: &str) {
    let text = fs::read_to_string(file).expect("the file reads");
    assert!(text.contains(from), "`{from}` is not in the file");
    let next = file.with_extension("next");
    fs::write(&next, text.replacen(from, to, 1)).expect("the file is written");
    fs::rename(&next, file).expect("the file is replaced");
}

struct Watched {
    result: Value,
    replay: PathBuf,
    save: PathBuf,
}

/// Runs [`TICKS`] ticks watching a copy of the base content while `change` edits
/// it.
fn watched_run(name: &str, change: impl FnOnce(&Path) + Send) -> Watched {
    let dir = scratch(name);
    let live = live_copy(&dir);
    let replay = dir.join("run.prvr");
    let save = dir.join("run.prvs");
    let ticks = TICKS.to_string();
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(1000));
            change(&live);
        });
        let out = sandbox(&[
            "run",
            "--headless",
            "--ticks",
            &ticks,
            "--seed",
            "1",
            "--mode",
            "dev",
            "--content",
            text(&live),
            "--watch-content",
            "--ticks-per-second",
            "100",
            "--data-dir",
            text(&dir),
            "--replay-out",
            text(&replay),
            "--save-out",
            text(&save),
            "--format",
            "json",
        ]);
        assert_eq!(out.code, 0, "{}", out.stdout);
        document(&out)["result"].clone()
    });
    Watched {
        result,
        replay,
        save,
    }
}

/// The final hash of the same run on unchanged content.
fn unchanged_hash(name: &str) -> String {
    let dir = scratch(name);
    let ticks = TICKS.to_string();
    let out = sandbox(&[
        "run",
        "--headless",
        "--ticks",
        &ticks,
        "--seed",
        "1",
        "--data-dir",
        text(&dir),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    document(&out)["result"]["final_hash"]
        .as_str()
        .expect("a hash")
        .to_owned()
}

/// Replaying the replay of a watched run applies its swap and reproduces it.
fn assert_replays(watched: &Watched) {
    let out = sandbox(&["replay", text(&watched.replay), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let result = document(&out)["result"].clone();
    assert_eq!(result["content_swaps"], 1);
    assert_eq!(result["hashes_checked"], TICKS);
}

#[test]
fn a_changed_modifier_is_swapped_in() {
    let watched = watched_run("reload_modifier", |live| {
        edit(
            &live.join("modifiers.jsonc"),
            "actor.capital.development / 100",
            "actor.capital.development / 10",
        );
    });
    let watch = &watched.result["watch"];
    assert_eq!(watch["errors"], json!([]));
    assert_eq!(
        watch["swaps"].as_array().expect("swaps").len(),
        1,
        "{watch}"
    );
    assert_ne!(
        watched.result["final_hash"].as_str().expect("a hash"),
        unchanged_hash("reload_modifier_plain")
    );
    assert_replays(&watched);
}

#[test]
fn a_changed_event_is_swapped_in() {
    let watched = watched_run("reload_event", |live| {
        edit(
            &live.join("events.jsonc"),
            "\"chance\": \"0.04\"",
            "\"chance\": \"1\"",
        );
    });
    let watch = &watched.result["watch"];
    assert_eq!(watch["errors"], json!([]));
    assert_eq!(
        watch["swaps"].as_array().expect("swaps").len(),
        1,
        "{watch}"
    );
    assert_replays(&watched);

    // A bumper harvest drawn every month for every calm country fires far more
    // often than at four percent.
    let registry = SandboxGame
        .content_registry(&base_db())
        .expect("the registry builds");
    let loaded = load_save_file(
        &watched.save,
        &registry,
        &Expect::default(),
        &Limits::default(),
    )
    .expect("the save loads");
    let bumper = base_db()
        .events()
        .and_then(|set| set.index_of("bumper_harvest"));
    let history = loaded
        .world
        .table::<EventHistoryTable>()
        .expect("the event history");
    let harvests = history
        .ids()
        .filter(|id| history.get_def(*id) == bumper)
        .count();
    assert!(harvests > 100, "{harvests} bumper harvests");
}

/// An option is stored by its position: swapped under a running game, a waiting
/// choice would be answered with another option, so the swap is refused.
#[test]
fn a_changed_option_order_needs_a_restart() {
    let watched = watched_run("reload_options", |live| {
        let file = live.join("events.jsonc");
        let text = fs::read_to_string(&file).expect("the file reads");
        let first = text
            .find("          { \"id\": \"concede\"")
            .expect("concede");
        let second = text
            .find("          { \"id\": \"suppress\"")
            .expect("suppress");
        let end = second + text[second..].find("        ],\n").expect("the list ends");
        let swapped = [
            &text[..first],
            &text[second..end],
            &text[first..second],
            &text[end..],
        ]
        .concat();
        edit(&file, &text, &swapped);
    });
    let watch = &watched.result["watch"];
    assert_eq!(watch["swaps"], json!([]), "{watch}");
    assert_eq!(watch["errors"][0]["code"], "swap.needs_restart", "{watch}");
    assert_eq!(
        watched.result["final_hash"].as_str().expect("a hash"),
        unchanged_hash("reload_options_plain")
    );
}

#[test]
fn a_broken_file_keeps_the_old_content() {
    let watched = watched_run("reload_broken", |live| {
        edit(
            &live.join("events.jsonc"),
            "\"definitions\"",
            "definitions{",
        );
    });
    let watch = &watched.result["watch"];
    assert_eq!(watch["swaps"], json!([]));
    assert_eq!(watch["errors"][0]["code"], "swap.build_failed", "{watch}");
    assert_eq!(
        watched.result["final_hash"].as_str().expect("a hash"),
        unchanged_hash("reload_broken_plain")
    );
}
