//! The command line contract: every command's `--format json` output matches a
//! snapshot and its published JSON Schema, and every failure carries a code of
//! the catalogue and a non-zero, documented exit code.
//!
//! Commands run in-process through the library entry points with in-memory
//! output, on the test game of `common`. Paths and timings are normalised
//! before a snapshot is taken: they are the only parts of an output that
//! depend on the machine.

mod common;
// The game of `parva_ai`'s own tests: actors to explain.
#[path = "../../parva_ai/tests/common/mod.rs"]
mod garden;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use parva_ai::{AiGoalTable, AiMemoryTable, register_profiles};
use parva_cli::codes::{self, CATALOGUE};
use parva_cli::{
    BoxError, ContentLayer, Game, Io, OutputCommand, SimStart, exit, output_schema, run_game,
    run_tools,
};
use parva_content::{ContentCompiler, ContentDb, DiskSource, KindRegistry, Vfs};
use parva_save::{
    Limits, Replay, ReplayStart, SaveIdentity, SaveOptions, TableRegistry, encode_sim,
    read_replay_file, write_replay_file, write_save_file,
};
use parva_sim::{ContentSwap, Issuer, Sim};
use serde_json::Value;

use common::*;
use garden::Garden;

const SEED: &str = "7";

struct Out {
    code: u8,
    stdout: String,
    stderr: String,
}

/// The data directory of the runs that name none, so that no test reads or
/// writes the user's own directories.
fn user_data() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("cli_json-user-data")
}

fn game(game: &TestGame, args: &[&str]) -> Out {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut argv = vec!["test-game"];
    argv.extend_from_slice(args);
    let data = user_data();
    if args.first() == Some(&"run") && !args.contains(&"--data-dir") {
        argv.splice(2..2, ["--data-dir", p(&data)]);
    }
    let code = run_game(
        game,
        argv,
        &mut Io {
            out: &mut stdout,
            err: &mut stderr,
        },
    );
    Out {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    }
}

fn tool(args: &[&str]) -> Out {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut argv = vec!["parva"];
    argv.extend_from_slice(args);
    let code = run_tools(
        argv,
        &mut Io {
            out: &mut stdout,
            err: &mut stderr,
        },
    );
    Out {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    }
}

fn clean() -> TestGame {
    TestGame::default()
}

fn glitchy() -> TestGame {
    TestGame {
        glitch: true,
        ..TestGame::default()
    }
}

fn panicky() -> TestGame {
    TestGame {
        panic: true,
        ..TestGame::default()
    }
}

/// A fresh directory for one test's files.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("cli_json-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

// --- checks every JSON output goes through ------------------------------------------

/// Parses the single JSON document of a `--format json` run and checks the
/// envelope: one line, nothing on stderr, `ok` agrees with the exit code, and
/// the document validates against the published schema of `command`.
fn envelope(out: &Out, command: OutputCommand) -> Value {
    assert_eq!(out.stderr, "", "json mode keeps stderr empty");
    assert_eq!(
        out.stdout.lines().count(),
        1,
        "one document: {}",
        out.stdout
    );
    let value: Value = serde_json::from_str(&out.stdout).expect("stdout is JSON");
    assert_eq!(value["command"], command.name());
    assert_eq!(value["schema_version"], 1);
    assert_eq!(
        value["ok"],
        out.code == exit::OK,
        "ok mirrors the exit code"
    );

    let schema = output_schema(command);
    let validator = jsonschema::validator_for(&schema).expect("the published schema compiles");
    let errors: Vec<String> = validator
        .iter_errors(&value)
        .map(|error| error.to_string())
        .collect();
    assert!(
        errors.is_empty(),
        "output breaks its schema: {errors:#?}\n{value}"
    );
    value
}

/// A failure: the code is in the catalogue, the exit code is the catalogue's,
/// non-zero and documented.
fn assert_failure(out: &Out, value: &Value, code: &str) {
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], code);
    let entry = codes::find(code).unwrap_or_else(|| panic!("`{code}` is not in the catalogue"));
    assert_ne!(entry.exit, exit::OK);
    assert!(exit::is_documented(entry.exit));
    assert_eq!(value["error"]["exit_code"], entry.exit);
    assert_eq!(out.code, entry.exit);
}

/// Replaces what depends on the machine: the scratch and data directories, the
/// crate directory, path separators, timings and the size of a replay (it names
/// the build that recorded it).
fn normalise(value: &mut Value, scratch: Option<&Path>) {
    const TIMINGS: [&str; 7] = [
        "total_ns",
        "ticks_per_second",
        "p50_ns",
        "p99_ns",
        "max_ns",
        "wall_ms",
        "run_ms",
    ];
    match value {
        Value::String(text) => {
            let mut result = text.replace('\\', "/");
            if let Some(scratch) = scratch {
                result = result.replace(&scratch.to_str().unwrap().replace('\\', "/"), "<tmp>");
            }
            result = result.replace(&p(&user_data()).replace('\\', "/"), "<data>");
            let manifest = env!("CARGO_MANIFEST_DIR").replace('\\', "/");
            *text = result.replace(&manifest, "<crate>");
        }
        Value::Array(items) => items.iter_mut().for_each(|item| normalise(item, scratch)),
        Value::Object(map) => {
            if map.get("kind") == Some(&Value::from("replay")) && map.contains_key("bytes") {
                map.insert("bytes".to_owned(), Value::from(0));
            }
            for (key, item) in map.iter_mut() {
                if TIMINGS.contains(&key.as_str()) || key == "mean_ns" {
                    *item = Value::from(0);
                } else {
                    normalise(item, scratch);
                }
            }
        }
        _ => {}
    }
}

fn snapshot(name: &str, mut value: Value, scratch: Option<&Path>) {
    normalise(&mut value, scratch);
    insta::assert_json_snapshot!(name, value);
}

// --- run ----------------------------------------------------------------------------

#[test]
fn run_prints_the_final_hash_and_writes_its_files() {
    let dir = scratch("run");
    let (replay, save, trace) = (
        dir.join("run.prvr"),
        dir.join("run.prva"),
        dir.join("run.json"),
    );
    let out = game(
        &clean(),
        &[
            "run",
            "--headless",
            "--ticks",
            "120",
            "--seed",
            SEED,
            "--replay-out",
            p(&replay),
            "--save-out",
            p(&save),
            "--trace-out",
            p(&trace),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Run);
    assert_eq!(value["result"]["ticks_run"], 120);
    assert_eq!(value["result"]["files"].as_array().unwrap().len(), 3);
    for file in [&replay, &save, &trace] {
        assert!(file.is_file(), "{} was written", file.display());
    }
    snapshot("run_json", value, Some(&dir));
}

#[test]
fn run_is_deterministic_and_the_seed_matters() {
    let hash_of = |seed: &str, extra: &[&str]| {
        let mut args = vec!["run", "--ticks", "200", "--seed", seed, "--format", "json"];
        args.extend_from_slice(extra);
        let out = game(&clean(), &args);
        envelope(&out, OutputCommand::Run)["result"]["final_hash"].clone()
    };
    assert_eq!(
        hash_of("7", &[]),
        hash_of("7", &["--measure"]),
        "timing never changes the state"
    );
    assert_ne!(hash_of("7", &[]), hash_of("8", &[]));
    assert_ne!(hash_of("7", &[]), hash_of("7", &["--scenario", "rich"]));
}

#[test]
fn run_in_years_uses_the_game_calendar() {
    let out = game(
        &clean(),
        &["run", "--years", "1", "--seed", SEED, "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Run);
    // The test game uses the plain day calendar.
    assert_eq!(value["result"]["ticks_run"], 365);
    snapshot("run_years_json", value, None);
}

#[test]
fn run_measure_adds_tick_time_statistics() {
    let out = game(
        &clean(),
        &["run", "--ticks", "50", "--measure", "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Run);
    assert!(value["result"]["metrics"]["tick_time"].is_object());
    let systems = value["result"]["metrics"]["systems"].as_array().unwrap();
    assert_eq!(
        systems.len(),
        2,
        "the income system decides and applies effects"
    );
    assert!(systems.iter().all(|system| system["runs"] == 50));
    assert!(
        value["result"]["metrics"]["chunks"]["max"]
            .as_u64()
            .unwrap()
            >= 1
    );
    snapshot("run_measure_json", value.clone(), None);
    let untimed = game(&clean(), &["run", "--ticks", "50", "--format", "json"]);
    let untimed = envelope(&untimed, OutputCommand::Run);
    assert!(untimed["result"]["metrics"]["tick_time"].is_null());
    assert!(untimed["result"]["metrics"]["systems"].is_null());
    assert!(untimed["result"]["metrics"]["chunks"].is_null());
}

/// `run` of `args`, in JSON; the result of a run that succeeded.
fn run_ok(args: &[&str]) -> Value {
    let mut argv = vec!["run", "--format", "json"];
    argv.extend_from_slice(args);
    let out = game(&clean(), &argv);
    assert_eq!(out.code, 0, "{}", out.stdout);
    envelope(&out, OutputCommand::Run)
}

#[test]
fn run_resumes_a_save_to_the_hash_of_the_uninterrupted_run() {
    let dir = scratch("run_from_save");
    let (save, replay, second_save) = (
        dir.join("half.prva"),
        dir.join("resumed.prvr"),
        dir.join("resumed.prva"),
    );
    let first = run_ok(&["--ticks", "30", "--seed", SEED, "--save-out", p(&save)]);
    assert_eq!(first["result"]["start"], "scenario");

    // 30 + 40 ticks equal 70 in one go; the seed is the save's own.
    let resumed = run_ok(&[
        "--ticks",
        "40",
        "--from-save",
        p(&save),
        "--replay-out",
        p(&replay),
        "--save-out",
        p(&second_save),
    ]);
    let whole = run_ok(&["--ticks", "70", "--seed", SEED]);
    assert_eq!(
        resumed["result"]["final_hash"],
        whole["result"]["final_hash"]
    );
    assert_eq!(resumed["result"]["start"], "save");
    assert_eq!(resumed["result"]["scenario"], "");
    assert_eq!(resumed["result"]["start_tick"], 30);
    assert_eq!(resumed["result"]["end_tick"], 70);
    assert_eq!(resumed["result"]["ticks_run"], 40);
    assert_eq!(resumed["result"]["seed"].to_string(), SEED);
    snapshot("run_from_save_json", resumed, Some(&dir));

    // The replay of a resumed run carries the save, and reproduces.
    let out = game(&clean(), &["replay", p(&replay), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Replay);
    assert_eq!(value["result"]["start"], "save");
    assert_eq!(value["result"]["ticks_run"], 40);
    assert_eq!(value["result"]["verified"], true);

    // And the save it wrote resumes again: three legs equal one.
    let third = run_ok(&["--ticks", "30", "--from-save", p(&second_save)]);
    let whole = run_ok(&["--ticks", "100", "--seed", SEED]);
    assert_eq!(third["result"]["final_hash"], whole["result"]["final_hash"]);
}

#[test]
fn run_text_says_when_it_resumed_a_save() {
    let dir = scratch("run_from_save_text");
    let save = dir.join("a.prva");
    run_ok(&["--ticks", "10", "--seed", SEED, "--save-out", p(&save)]);
    let out = game(&clean(), &["run", "--ticks", "5", "--from-save", p(&save)]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(
        out.stdout.contains("seed 7, from save, content"),
        "{}",
        out.stdout
    );
    let fresh = game(&clean(), &["run", "--ticks", "5", "--seed", SEED]);
    assert!(
        fresh.stdout.contains("seed 7, scenario default, content"),
        "{}",
        fresh.stdout
    );
}

#[test]
fn run_from_a_save_counts_years_from_the_save() {
    let dir = scratch("run_from_save_years");
    let save = dir.join("year.prva");
    run_ok(&["--years", "1", "--seed", SEED, "--save-out", p(&save)]);
    let resumed = run_ok(&["--years", "1", "--from-save", p(&save)]);
    let whole = run_ok(&["--years", "2", "--seed", SEED]);
    assert_eq!(
        resumed["result"]["final_hash"],
        whole["result"]["final_hash"]
    );
    assert_eq!(resumed["result"]["ticks_run"], 365);
}

#[test]
fn run_from_a_save_refuses_what_it_cannot_resume() {
    let dir = scratch("run_from_save_refused");
    let save = dir.join("a.prva");
    run_ok(&["--ticks", "10", "--seed", SEED, "--save-out", p(&save)]);
    let fail = |args: &[&str], code: &str| {
        let mut argv = vec!["run", "--format", "json"];
        argv.extend_from_slice(args);
        let out = game(&clean(), &argv);
        let value = envelope(&out, OutputCommand::Run);
        assert_failure(&out, &value, code);
        value
    };

    // Other content than the save was made with.
    let alt = fixtures().join("content_alt");
    fail(
        &[
            "--ticks",
            "5",
            "--from-save",
            p(&save),
            "--content",
            p(&alt),
        ],
        "save.identity_mismatch",
    );
    // A file that is not a save, a replay in place of a save, and one that is not there.
    let junk = dir.join("junk.prva");
    std::fs::write(&junk, b"definitely not a save").unwrap();
    fail(&["--ticks", "5", "--from-save", p(&junk)], "save.invalid");
    let (replay, _) = recorded_run(&dir, &[]);
    fail(&["--ticks", "5", "--from-save", p(&replay)], "save.invalid");
    fail(
        &["--ticks", "5", "--from-save", p(&dir.join("missing.prva"))],
        "io.read_failed",
    );

    // A save carries its seed and a scenario names a new game: neither goes with it.
    for extra in [["--seed", "3"], ["--scenario", "rich"]] {
        let mut argv = vec![
            "run",
            "--ticks",
            "5",
            "--from-save",
            p(&save),
            "--format",
            "json",
        ];
        argv.extend(extra);
        let out = game(&clean(), &argv);
        assert_eq!(out.code, exit::USAGE, "{}", out.stdout);
    }
}

/// A game that declares a content kind: the commands give its registry the ids.
#[test]
fn a_save_with_content_ids_resumes_into_other_content_and_says_so() {
    let subject = TestGame {
        tracked: true,
        ..TestGame::default()
    };
    let run = |args: &[&str]| {
        let mut argv = vec!["run", "--format", "json"];
        argv.extend_from_slice(args);
        let out = game(&subject, &argv);
        assert_eq!(out.code, 0, "{}", out.stdout);
        envelope(&out, OutputCommand::Run)
    };
    let dir = scratch("run_tracked");
    let save = dir.join("a.prva");
    run(&["--ticks", "10", "--seed", SEED, "--save-out", p(&save)]);
    let same = run(&["--ticks", "5", "--from-save", p(&save)]);
    assert_eq!(same["result"]["content_changed"], false);
    let alt = fixtures().join("content_alt");
    let other = run(&[
        "--ticks",
        "5",
        "--from-save",
        p(&save),
        "--content",
        p(&alt),
    ]);
    assert_eq!(other["result"]["content_changed"], true);
    let text = game(
        &subject,
        &[
            "run",
            "--ticks",
            "5",
            "--from-save",
            p(&save),
            "--content",
            p(&alt),
        ],
    );
    assert!(text.stdout.contains("other content"), "{}", text.stdout);
    // Looking at the save compiles no content.
    let out = game(&subject, &["inspect", p(&save), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
}

/// A command of the test game declares no payload layout: a save that holds one
/// in its queue does not load into content whose ids moved.
#[test]
fn a_save_with_a_queued_command_that_cannot_follow_is_refused_with_its_code() {
    let subject = TestGame {
        tracked: true,
        bounded_log: true,
        ..TestGame::default()
    };
    let dir = scratch("run_unmappable");
    let save = dir.join("a.prva");
    let out = game(
        &subject,
        &[
            "run",
            "--ticks",
            "10",
            "--seed",
            SEED,
            "--save-out",
            p(&save),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);

    // The regions of the default content in another order.
    let turned = dir.join("turned");
    std::fs::create_dir_all(&turned).unwrap();
    let text = std::fs::read_to_string(fixtures().join("content/regions.jsonc")).unwrap();
    let (north, south) = (r#""id": "north""#, r#""id": "south""#);
    let swapped = text
        .replace(north, r#""id": "@""#)
        .replace(south, north)
        .replace(r#""id": "@""#, south);
    assert_ne!(swapped, text);
    std::fs::write(turned.join("regions.jsonc"), swapped).unwrap();

    let out = game(
        &subject,
        &[
            "run",
            "--ticks",
            "1",
            "--from-save",
            p(&save),
            "--content",
            p(&turned),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Run);
    assert_failure(&out, &value, "save.unmappable_command");
    let message = value["error"]["message"].as_str().unwrap();
    assert!(message.contains("test.gift"), "{message}");
}

#[test]
fn run_lengths_have_an_upper_bound() {
    use parva_cli::cmd::run::{MAX_TICKS, MAX_YEARS};
    let usage = |flag: &str, value: String| {
        let out = game(&clean(), &["run", flag, &value, "--format", "json"]);
        assert_eq!(out.code, exit::USAGE, "{flag} {value}: {}", out.stdout);
        let value = envelope(&out, OutputCommand::Run);
        assert_eq!(value["error"]["code"], "usage.invalid_arguments");
        assert!(
            value["error"]["message"].as_str().unwrap().contains(flag),
            "{value}"
        );
    };
    usage("--ticks", (MAX_TICKS + 1).to_string());
    usage("--ticks", u64::MAX.to_string());
    usage("--years", (MAX_YEARS + 1).to_string());
    usage("--years", u32::MAX.to_string());
    // The bound itself is the largest value that parses; running it is another matter,
    // so only the parser is asked (a bad flag next to it makes the run end at parsing).
    for args in [
        ["--ticks", "4000000", "--no-such-flag"],
        ["--years", "10000", "--no-such-flag"],
    ] {
        let mut argv = vec!["run", "--format", "json"];
        argv.extend(args);
        let out = game(&clean(), &argv);
        let value: Value = serde_json::from_str(&out.stdout).unwrap();
        let message = value["error"]["message"].as_str().unwrap();
        assert!(message.contains("--no-such-flag"), "{message}");
        assert!(!message.contains("not in"), "{message}");
    }
}

#[test]
fn run_text_is_for_people() {
    let out = game(&clean(), &["run", "--ticks", "30", "--seed", SEED]);
    assert_eq!(out.code, 0);
    assert!(out.stdout.contains("final hash 0x"), "{}", out.stdout);
    assert_eq!(out.stderr, "");
}

#[test]
fn run_failures_have_catalogue_codes() {
    // A scenario the game does not know.
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "5",
            "--scenario",
            "nope",
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Run);
    assert_failure(&out, &value, "game.setup_failed");

    // A content layer that does not exist.
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "5",
            "--content",
            "/definitely/not/here",
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Run);
    assert_failure(&out, &value, "content.layer_unreadable");

    // Content with errors.
    let broken = fixtures().join("broken");
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "5",
            "--content",
            p(&broken),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Run);
    assert_failure(&out, &value, "content.invalid");
    assert!(
        value["error"]["details"]["diagnostics"]
            .as_array()
            .unwrap()
            .len()
            >= 2
    );

    // An output file in a directory that does not exist.
    let dir = scratch("run_failures");
    let nowhere = dir.join("missing").join("run.prvr");
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "5",
            "--replay-out",
            p(&nowhere),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Run);
    assert_failure(&out, &value, "io.write_failed");
}

// --- validate -----------------------------------------------------------------------

#[test]
fn validate_accepts_good_content() {
    let out = game(&clean(), &["validate", "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Validate);
    assert_eq!(value["result"]["valid"], true);
    snapshot("validate_ok_json", value, None);
}

#[test]
fn validate_reports_every_problem_with_its_position() {
    let broken = fixtures().join("broken");
    let out = game(
        &clean(),
        &["validate", "--content", p(&broken), "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Validate);
    assert_failure(&out, &value, "content.invalid");
    assert_eq!(value["result"]["valid"], false);
    let diagnostics = value["result"]["diagnostics"].as_array().unwrap();
    assert!(diagnostics.len() >= 2, "{diagnostics:#?}");
    assert!(
        diagnostics
            .iter()
            .all(|d| d["file"].is_string() && d["line"].is_u64())
    );
    snapshot("validate_error_json", value, None);

    // The text form prints the same findings, on stdout, and the error on stderr.
    let text = game(&clean(), &["validate", "--content", p(&broken)]);
    assert_eq!(text.code, exit::CONTENT);
    assert!(
        text.stdout.contains("content is not valid"),
        "{}",
        text.stdout
    );
    assert!(
        text.stderr.starts_with("error[content.invalid]"),
        "{}",
        text.stderr
    );
}

#[test]
fn validate_can_treat_warnings_as_errors() {
    // Two mods patch the same value: a layer conflict, which is a warning.
    let layers = ["content", "mod_a", "mod_b"].map(|name| fixtures().join(name));
    let mut args = vec!["validate"];
    for layer in &layers {
        args.extend(["--content", p(layer)]);
    }
    args.extend(["--format", "json"]);

    let out = game(&clean(), &args);
    assert_eq!(
        out.code, 0,
        "a conflict alone does not fail: {}",
        out.stdout
    );
    let value = envelope(&out, OutputCommand::Validate);
    assert_eq!(value["result"]["valid"], true);
    assert_eq!(value["result"]["warnings"], 1);
    assert_eq!(value["result"]["content"]["conflicts"], 1);
    snapshot("validate_warning_json", value, None);

    args.push("--warnings-as-errors");
    let strict = game(&clean(), &args);
    let value = envelope(&strict, OutputCommand::Validate);
    assert_failure(&strict, &value, "content.invalid");
    assert_eq!(value["result"]["valid"], false);
}

#[test]
fn validate_runs_the_games_setup_check() {
    // Compiles, but the game cannot start from it: an error, with the position of
    // the definition, exactly like a compile error.
    let bad = fixtures().join("setup_bad");
    let out = game(
        &clean(),
        &["validate", "--content", p(&bad), "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Validate);
    assert_failure(&out, &value, "content.invalid");
    assert_eq!(value["result"]["valid"], false);
    assert_eq!(value["result"]["errors"], 1);
    assert!(
        value["result"]["content"].is_object(),
        "the content did build"
    );
    let diagnostics = value["result"]["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
    assert_eq!(diagnostics[0]["code"], "setup.invalid");
    assert_eq!(diagnostics[0]["severity"], "error");
    assert!(
        diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("gold_rush")
    );
    assert!(
        diagnostics[0]["file"]
            .as_str()
            .unwrap()
            .ends_with("regions.jsonc")
    );
    assert_eq!(diagnostics[0]["line"], 6);
    assert_eq!(diagnostics[0]["help"], "lower the income");
    snapshot("validate_setup_error_json", value, None);

    // The text form prints it like any other finding.
    let text = game(&clean(), &["validate", "--content", p(&bad)]);
    assert_eq!(text.code, exit::CONTENT);
    assert!(
        text.stdout.contains("error[setup.invalid]"),
        "{}",
        text.stdout
    );

    // Good content passes the check.
    let good = game(&clean(), &["validate", "--format", "json"]);
    assert_eq!(good.code, 0);
}

#[test]
fn validate_warns_about_a_layer_without_content_files() {
    let dir = scratch("empty_layer");
    let empty = dir.join("empty_mod");
    std::fs::create_dir_all(empty.join("notes")).unwrap();
    std::fs::write(empty.join("notes").join("readme.txt"), "not content").unwrap();
    let base = fixtures().join("content");
    let args = [
        "validate",
        "--content",
        p(&base),
        "--content",
        p(&empty),
        "--format",
        "json",
    ];

    let out = game(&clean(), &args);
    assert_eq!(out.code, 0, "a warning alone does not fail: {}", out.stdout);
    let value = envelope(&out, OutputCommand::Validate);
    assert_eq!(value["result"]["valid"], true);
    assert_eq!(value["result"]["warnings"], 1);
    assert_eq!(value["result"]["errors"], 0);
    let diagnostics = value["result"]["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0]["code"], "layer.empty");
    assert_eq!(diagnostics[0]["severity"], "warning");
    assert!(
        diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("empty_mod")
    );
    snapshot("validate_empty_layer_json", value, Some(&dir));

    // A patch-only layer is not empty, and a layer is looked at in its sub-directories.
    let mod_a = fixtures().join("mod_a");
    let patch_only = [
        "validate",
        "--content",
        p(&base),
        "--content",
        p(&mod_a),
        "--format",
        "json",
    ];
    let out = game(&clean(), &patch_only);
    assert_eq!(
        envelope(&out, OutputCommand::Validate)["result"]["warnings"],
        0
    );
    let nested = dir.join("nested_mod");
    std::fs::create_dir_all(nested.join("deep").join("deeper")).unwrap();
    std::fs::write(
        nested.join("deep").join("deeper").join("more.json"),
        r#"{"definitions": []}"#,
    )
    .unwrap();
    let out = game(
        &clean(),
        &[
            "validate",
            "--content",
            p(&base),
            "--content",
            p(&nested),
            "--format",
            "json",
        ],
    );
    assert_eq!(
        envelope(&out, OutputCommand::Validate)["result"]["warnings"],
        0
    );

    // Under `--warnings-as-errors` it fails like any warning.
    let mut strict = args.to_vec();
    strict.push("--warnings-as-errors");
    let out = game(&clean(), &strict);
    let value = envelope(&out, OutputCommand::Validate);
    assert_failure(&out, &value, "content.invalid");
    assert_eq!(value["result"]["valid"], false);
}

// --- replay and bisect --------------------------------------------------------------

/// Records a run with `run`, returning the replay and the trace.
fn recorded_run(dir: &Path, extra: &[&str]) -> (PathBuf, PathBuf) {
    let (replay, trace) = (dir.join("run.prvr"), dir.join("run.json"));
    let mut args = vec![
        "run",
        "--ticks",
        "100",
        "--seed",
        SEED,
        "--replay-out",
        p(&replay),
        "--trace-out",
        p(&trace),
        "--format",
        "json",
    ];
    args.extend_from_slice(extra);
    let out = game(&clean(), &args);
    assert_eq!(out.code, 0, "{}", out.stdout);
    (replay, trace)
}

#[test]
fn replay_reproduces_a_recorded_run() {
    let dir = scratch("replay_ok");
    let (replay, _) = recorded_run(&dir, &[]);
    let out = game(&clean(), &["replay", p(&replay), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Replay);
    assert_eq!(value["result"]["verified"], true);
    assert_eq!(value["result"]["hashes_checked"], 100);
    snapshot("replay_ok_json", value, Some(&dir));
}

/// A log that dropped records is not the whole run: no replay is written from
/// it. The run itself is fine.
#[test]
fn run_writes_no_replay_of_a_log_that_dropped_records() {
    let dir = scratch("run_bounded_log");
    let replay = dir.join("run.prvr");
    let bounded = TestGame {
        bounded_log: true,
        ..TestGame::default()
    };
    let run = ["run", "--ticks", "10", "--seed", SEED, "--format", "json"];
    let out = game(&bounded, &run);
    assert_eq!(out.code, 0, "{}", out.stdout);

    // The other files the run was asked for are written all the same.
    let (save, trace) = (dir.join("run.prvs"), dir.join("run.json"));
    let mut args = run.to_vec();
    args.extend_from_slice(&[
        "--replay-out",
        p(&replay),
        "--save-out",
        p(&save),
        "--trace-out",
        p(&trace),
    ]);
    let out = game(&bounded, &args);
    assert_eq!(out.code, exit::FAILURE, "{}", out.stdout);
    let error = envelope(&out, OutputCommand::Run)["error"].clone();
    assert_eq!(error["code"], "replay.log_incomplete");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("command_log_limit"),
        "{error}"
    );
    assert!(!replay.exists(), "no replay was written");
    assert!(save.is_file(), "the state of the run is kept");
    assert!(trace.is_file());
    let out = game(&bounded, &["inspect", p(&save), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
}

/// A replay with commands in its log, written the way a game would, and a save
/// of the same world beside it (`commands.prva`).
fn replay_with_commands(dir: &Path) -> PathBuf {
    let game = TestGame::default();
    let mut vfs = Vfs::new();
    vfs.add_layer("base", DiskSource::new(fixtures().join("content")).unwrap())
        .unwrap();
    let db = game.content_compiler().unwrap().build(&vfs).unwrap().db;
    let mut sim = game
        .build_sim(
            &db,
            7,
            SimStart::New {
                scenario: "default",
            },
        )
        .unwrap();
    for tick in 0..60u64 {
        if tick % 10 == 3 {
            sim.submit(
                Issuer(1),
                tick + 1,
                Gift {
                    region: 0,
                    amount: 5,
                },
            )
            .unwrap();
        }
        sim.step().unwrap();
    }
    let identity = SaveIdentity {
        game_id: game.id().to_owned(),
        game_version: game.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: game.map_fingerprint(),
    };
    let replay = Replay::record(
        &sim,
        identity,
        ReplayStart::Scenario {
            id: "default".to_owned(),
        },
        0,
        1,
    );
    let path = dir.join("commands.prvr");
    write_replay_file(&path, &replay, &SaveOptions::default()).unwrap();
    let registry = game.content_registry(&db).unwrap();
    let save = encode_sim(&sim, &replay.identity, &registry, &SaveOptions::default()).unwrap();
    write_save_file(&dir.join("commands.prva"), &save).unwrap();
    path
}

#[test]
fn replay_runs_the_commands_of_the_log() {
    let dir = scratch("replay_commands");
    let replay = replay_with_commands(&dir);
    let out = game(&clean(), &["replay", p(&replay), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Replay);
    assert_eq!(value["result"]["commands_replayed"], 6);
    assert_eq!(value["result"]["ticks_run"], 60);
}

#[test]
fn replay_on_a_build_that_behaves_differently_diverges() {
    let dir = scratch("replay_diverged");
    let (replay, _) = recorded_run(&dir, &[]);
    let out = game(&glitchy(), &["replay", p(&replay), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Replay);
    assert_failure(&out, &value, "replay.diverged");
    assert_eq!(out.code, exit::DIVERGED);
    assert_eq!(value["result"]["verified"], false);
    assert_eq!(value["result"]["divergence"]["tick"], GLITCH_TICK);
    snapshot("replay_diverged_json", value, Some(&dir));
}

#[test]
fn replay_refuses_other_content_unless_told_otherwise() {
    let dir = scratch("replay_identity");
    let (replay, _) = recorded_run(&dir, &[]);
    let alt = fixtures().join("content_alt");
    let out = game(
        &clean(),
        &[
            "replay",
            p(&replay),
            "--content",
            p(&alt),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Replay);
    assert_failure(&out, &value, "save.identity_mismatch");

    // Allowed to run, it diverges: other content is other income.
    let out = game(
        &clean(),
        &[
            "replay",
            p(&replay),
            "--content",
            p(&alt),
            "--ignore-identity",
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Replay);
    assert_failure(&out, &value, "replay.diverged");
}

#[test]
fn replay_rejects_files_that_are_not_replays() {
    let dir = scratch("replay_garbage");
    let garbage = dir.join("garbage.prvr");
    std::fs::write(&garbage, b"this is not a replay at all").unwrap();
    let out = game(&clean(), &["replay", p(&garbage), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Replay);
    assert_failure(&out, &value, "save.invalid");

    let missing = dir.join("missing.prvr");
    let out = game(&clean(), &["replay", p(&missing), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Replay);
    assert_failure(&out, &value, "io.read_failed");
}

#[test]
fn bisect_names_the_first_tick_and_the_table_with_a_trace() {
    let dir = scratch("bisect_trace");
    let (replay, trace) = recorded_run(&dir, &[]);
    let out = game(
        &glitchy(),
        &[
            "bisect",
            p(&replay),
            "--trace",
            p(&trace),
            "--format",
            "json",
        ],
    );
    assert_eq!(
        out.code, 0,
        "finding a divergence is the result: {}",
        out.stdout
    );
    let value = envelope(&out, OutputCommand::Bisect);
    let result = &value["result"];
    assert_eq!(result["diverged"], true);
    assert_eq!(result["tick"], GLITCH_TICK);
    assert_eq!(result["exact"], true);
    let tables = result["tables"].as_array().unwrap();
    assert_eq!(tables.len(), 1, "{tables:#?}");
    assert_eq!(tables[0]["table"], "ledger");
    snapshot("bisect_trace_json", value, Some(&dir));
}

#[test]
fn bisect_without_a_trace_names_a_tick_window() {
    let dir = scratch("bisect_window");
    let (replay, _) = recorded_run(&dir, &["--hash-interval", "10"]);
    let out = game(&glitchy(), &["bisect", p(&replay), "--format", "json"]);
    assert_eq!(out.code, 0);
    let value = envelope(&out, OutputCommand::Bisect);
    let result = &value["result"];
    assert_eq!(result["diverged"], true);
    // The glitch is at tick 40; hashes are kept every 10 ticks, so the first
    // checked tick at or after it is 40 itself, and the window opens after 30.
    assert_eq!(result["tick"], 40);
    assert_eq!(result["window_start"], 31);
    assert_eq!(result["exact"], false);
    assert!(result["tables"].is_null());
    snapshot("bisect_window_json", value, Some(&dir));
}

#[test]
fn bisect_reports_a_replay_that_reproduces() {
    let dir = scratch("bisect_clean");
    let (replay, trace) = recorded_run(&dir, &[]);
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&replay),
            "--trace",
            p(&trace),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0);
    let value = envelope(&out, OutputCommand::Bisect);
    assert_eq!(value["result"]["diverged"], false);
    assert_eq!(value["result"]["hashes_checked"], 100);
}

#[test]
fn bisect_rejects_a_trace_from_another_run() {
    let dir = scratch("bisect_other_trace");
    let (replay, _) = recorded_run(&dir, &[]);
    // Same seed, other scenario.
    let rich = dir.join("rich.json");
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "100",
            "--seed",
            SEED,
            "--scenario",
            "rich",
            "--trace-out",
            p(&rich),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0);
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&replay),
            "--trace",
            p(&rich),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "trace.invalid");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("scenario")
    );

    // Same seed and scenario, other content.
    let alt = fixtures().join("content_alt");
    let other = dir.join("alt.json");
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "100",
            "--seed",
            SEED,
            "--content",
            p(&alt),
            "--trace-out",
            p(&other),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0);
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&replay),
            "--trace",
            p(&other),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "trace.invalid");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("content")
    );
}

#[test]
fn bisect_rejects_a_trace_that_is_not_one() {
    let dir = scratch("bisect_bad_trace");
    let (replay, _) = recorded_run(&dir, &[]);
    let bad = dir.join("bad.json");
    std::fs::write(&bad, b"{\"format\": \"other\"}").unwrap();
    let out = game(
        &clean(),
        &["bisect", p(&replay), "--trace", p(&bad), "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "trace.invalid");
}

/// `--against-content` belongs to `--against`; beside `--trace` it would be read
/// by nothing.
#[test]
fn bisect_rejects_against_content_beside_a_trace() {
    let dir = scratch("bisect_trace_content");
    let (replay, trace) = recorded_run(&dir, &[]);
    let alt = fixtures().join("content_alt");
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&replay),
            "--trace",
            p(&trace),
            "--against-content",
            p(&alt),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "usage.invalid_arguments");
    assert_eq!(out.code, exit::USAGE);
    let message = value["error"]["message"].as_str().unwrap();
    assert!(message.contains("--against-content"), "{message}");
}

// --- a game that panics ---------------------------------------------------------------

/// A panic in a tick is a failure like any other: one JSON document, the
/// `sim.failed` code with the tick, a documented exit code, and nothing on
/// stderr, whichever command ran the simulation.
fn assert_sim_panic(out: &Out, command: OutputCommand) -> Value {
    let value = envelope(out, command);
    assert_failure(out, &value, "sim.failed");
    assert_eq!(out.code, exit::FAILURE);
    assert_eq!(value["error"]["details"]["kind"], "panic");
    assert_eq!(value["error"]["details"]["tick"], PANIC_TICK);
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("the test game blew up"),
        "{value}"
    );
    value
}

#[test]
fn run_reports_a_panicking_tick_as_sim_failed() {
    let dir = scratch("panic_run");
    let replay = dir.join("crash.prvr");
    let out = game(
        &panicky(),
        &[
            "run",
            "--ticks",
            "100",
            "--replay-out",
            p(&replay),
            "--format",
            "json",
        ],
    );
    let value = assert_sim_panic(&out, OutputCommand::Run);
    // The replay up to the failure is kept and named.
    assert!(replay.is_file());
    assert_eq!(value["error"]["details"]["replay"], p(&replay));
}

#[test]
fn a_failed_run_says_why_its_replay_could_not_be_written() {
    let dir = scratch("panic_run_unwritable");
    let nowhere = dir.join("missing").join("crash.prvr");
    let out = game(
        &panicky(),
        &[
            "run",
            "--ticks",
            "100",
            "--replay-out",
            p(&nowhere),
            "--format",
            "json",
        ],
    );
    let value = assert_sim_panic(&out, OutputCommand::Run);
    assert!(value["error"]["details"]["replay"].is_null());
    assert_eq!(
        value["error"]["details"]["replay_error"]["code"],
        "io.write_failed"
    );
}

#[test]
fn replay_reports_a_panicking_tick_as_sim_failed() {
    let dir = scratch("panic_replay");
    let (replay, _) = recorded_run(&dir, &[]);
    let out = game(&panicky(), &["replay", p(&replay), "--format", "json"]);
    let value = assert_sim_panic(&out, OutputCommand::Replay);
    assert_eq!(value["result"]["verified"], false);

    // In text mode the Rust panic message does not leak either.
    let text = game(&panicky(), &["replay", p(&replay)]);
    assert_eq!(text.code, exit::FAILURE);
    assert!(
        text.stderr.starts_with("error[sim.failed]"),
        "{}",
        text.stderr
    );
    assert!(!text.stderr.contains("panicked at"), "{}", text.stderr);
}

#[test]
fn bisect_reports_a_panicking_tick_as_sim_failed() {
    let dir = scratch("panic_bisect");
    let (replay, trace) = recorded_run(&dir, &[]);
    let out = game(
        &panicky(),
        &[
            "bisect",
            p(&replay),
            "--trace",
            p(&trace),
            "--format",
            "json",
        ],
    );
    assert_sim_panic(&out, OutputCommand::Bisect);
    let plain = game(&panicky(), &["bisect", p(&replay), "--format", "json"]);
    assert_sim_panic(&plain, OutputCommand::Bisect);
}

#[test]
fn bench_reports_a_panicking_tick_as_sim_failed() {
    let out = game(&panicky(), &["bench", "--ticks", "100", "--format", "json"]);
    assert_sim_panic(&out, OutputCommand::Bench);
}

#[test]
fn a_panic_in_game_setup_is_the_games_not_the_tools() {
    // The game panics while building its world: the code says whose fault it is.
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "5",
            "--scenario",
            "explode",
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Run);
    assert_failure(&out, &value, "game.panicked");
    assert_eq!(value["error"]["details"]["callback"], "build_sim");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cannot build this scenario"),
        "{value}"
    );
}

// --- schema -------------------------------------------------------------------------

#[test]
fn schema_prints_the_published_output_schemas() {
    for command in OutputCommand::ALL {
        let out = game(
            &clean(),
            &["schema", "output", command.name(), "--format", "json"],
        );
        assert_eq!(out.code, 0, "{}", out.stdout);
        let value = envelope(&out, OutputCommand::Schema);
        assert_eq!(value["result"]["document"], output_schema(command));
        // Both binaries serve them.
        let from_tool = tool(&["schema", "output", command.name(), "--format", "json"]);
        assert_eq!(
            envelope(&from_tool, OutputCommand::Schema)["result"]["document"],
            output_schema(command)
        );
    }
    let run = output_schema(OutputCommand::Run);
    insta::assert_json_snapshot!("schema_output_run", run);
}

#[test]
fn schema_content_describes_the_games_kinds() {
    let out = game(&clean(), &["schema", "content", "--format", "json"]);
    let value = envelope(&out, OutputCommand::Schema);
    snapshot("schema_content_json", value, None);

    // Without a game there is nothing to describe.
    let out = tool(&["schema", "content", "--format", "json"]);
    let value = envelope(&out, OutputCommand::Schema);
    assert_failure(&out, &value, "usage.requires_game");
}

#[test]
fn schema_errors_lists_the_catalogue_and_the_exit_codes() {
    let out = game(&clean(), &["schema", "errors", "--format", "json"]);
    let value = envelope(&out, OutputCommand::Schema);
    let document = &value["result"]["document"];
    assert_eq!(
        document["errors"].as_array().unwrap().len(),
        CATALOGUE.len()
    );
    assert_eq!(
        document["exit_codes"].as_array().unwrap().len(),
        exit::DOCUMENTED.len()
    );
    assert!(
        !document["content_diagnostics"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        document["validate_diagnostics"].as_array().unwrap().len(),
        codes::DIAGNOSTICS.len()
    );
    snapshot("schema_errors_json", value, None);
}

// --- bench --------------------------------------------------------------------------

#[test]
fn bench_reports_tick_time_and_checks_a_budget() {
    let out = game(
        &clean(),
        &[
            "bench",
            "--ticks",
            "200",
            "--warmup-ticks",
            "20",
            "--seed",
            SEED,
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Bench);
    assert_eq!(value["result"]["ticks"], 200);
    assert!(value["result"]["budget"].is_null());
    let phases = value["result"]["phases"].as_array().unwrap();
    assert_eq!(phases.len(), parva_sim::TickPhase::ALL.len());
    assert!(phases.iter().all(|phase| phase["runs"] == 200));
    let memory = &value["result"]["memory"];
    assert!(memory["total_bytes"].as_u64().unwrap() > 0);
    assert_eq!(memory["logs"]["tick_hashes"], 220, "warm-up included");
    snapshot("bench_json", value, None);

    let roomy = game(
        &clean(),
        &[
            "bench",
            "--ticks",
            "50",
            "--budget-p99-ns",
            "60000000000",
            "--format",
            "json",
        ],
    );
    let roomy = envelope(&roomy, OutputCommand::Bench);
    assert_eq!(roomy["result"]["budget"]["exceeded"], false);

    // No tick takes a single nanosecond: the budget must be exceeded.
    let tight = game(
        &clean(),
        &[
            "bench",
            "--ticks",
            "50",
            "--budget-p99-ns",
            "1",
            "--format",
            "json",
        ],
    );
    let value = envelope(&tight, OutputCommand::Bench);
    assert_failure(&tight, &value, "bench.budget_exceeded");
    assert_eq!(tight.code, exit::BUDGET);
}

// --- parva tools: bake-map and save-dump --------------------------------------------

fn tiny_map() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../parva_mapbake/tests/fixtures/tiny")
}

#[test]
fn bake_map_writes_an_artifact_and_checks_without_writing() {
    let dir = scratch("bake");
    let artifact = dir.join("tiny.pmap");
    let out = tool(&[
        "bake-map",
        p(&tiny_map()),
        "--out",
        p(&artifact),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::BakeMap);
    assert_eq!(value["result"]["baked"], true);
    assert!(artifact.is_file());
    snapshot("bake_map_json", value.clone(), Some(&dir));

    // Baking is deterministic: the same source gives the same artifact.
    let again = dir.join("again.pmap");
    let out = tool(&[
        "bake-map",
        p(&tiny_map()),
        "--out",
        p(&again),
        "--format",
        "json",
    ]);
    let second = envelope(&out, OutputCommand::BakeMap);
    assert_eq!(
        second["result"]["artifact_fingerprint"],
        value["result"]["artifact_fingerprint"]
    );
    assert_eq!(
        std::fs::read(&artifact).unwrap(),
        std::fs::read(&again).unwrap()
    );

    let checked = tool(&["bake-map", p(&tiny_map()), "--check", "--format", "json"]);
    let checked = envelope(&checked, OutputCommand::BakeMap);
    assert_eq!(checked["result"]["baked"], true);
    assert!(checked["result"]["artifact"].is_null());
}

#[test]
fn bake_map_failures_have_catalogue_codes() {
    // A directory that is not a map source.
    let bad = fixtures().join("bad_map");
    let out = tool(&["bake-map", p(&bad), "--check", "--format", "json"]);
    let value = envelope(&out, OutputCommand::BakeMap);
    let code = value["error"]["code"].as_str().unwrap().to_owned();
    assert!(
        code == "bake.rejected" || code == "bake.source_unreadable",
        "unexpected code {code}"
    );
    assert_failure(&out, &value, &code);

    // A directory that does not exist.
    let out = tool(&[
        "bake-map",
        "/definitely/not/here",
        "--check",
        "--format",
        "json",
    ]);
    let value = envelope(&out, OutputCommand::BakeMap);
    assert_failure(&out, &value, "bake.source_unreadable");
}

#[test]
fn gen_map_writes_the_same_artifact_for_the_same_seed() {
    let dir = scratch("gen_map");
    let generate = |name: &str, seed: &str| {
        let path = dir.join(name);
        let out = tool(&[
            "gen-map",
            "--provinces",
            "200",
            "--seed",
            seed,
            "--out",
            p(&path),
            "--format",
            "json",
        ]);
        assert_eq!(out.code, 0, "{}", out.stdout);
        let value = envelope(&out, OutputCommand::GenMap);
        (std::fs::read(&path).unwrap(), value)
    };
    let (first, value) = generate("first.pmap", SEED);
    assert_eq!(value["result"]["stats"]["provinces"], 200);
    assert_eq!(value["result"]["artifact_bytes"], first.len());
    snapshot("gen_map_json", value, Some(&dir));
    let (again, _) = generate("again.pmap", SEED);
    assert_eq!(first, again);
    let (other, _) = generate("other.pmap", "8");
    assert_ne!(first, other);
}

#[test]
fn gen_map_refuses_bad_counts_and_keeps_existing_files() {
    let dir = scratch("gen_map_refusals");
    let map = dir.join("map.pmap");
    for count in ["0", "65536", "-1", "many"] {
        let out = tool(&[
            "gen-map",
            "--provinces",
            count,
            "--out",
            p(&map),
            "--format",
            "json",
        ]);
        let value = envelope(&out, OutputCommand::GenMap);
        assert_failure(&out, &value, "usage.invalid_arguments");
        assert!(!map.exists());
    }

    let small = [
        "gen-map",
        "--provinces",
        "4",
        "-o",
        p(&map),
        "--format",
        "json",
    ];
    let mut dry = small.to_vec();
    dry.push("--dry-run");
    let out = tool(&dry);
    let value = envelope(&out, OutputCommand::GenMap);
    assert_eq!(out.code, 0, "{value}");
    assert_eq!(value["result"]["would_write"], p(&map));
    assert!(value["result"]["artifact"].is_null());
    assert!(!map.exists(), "a dry run writes nothing");

    std::fs::write(&map, b"old").unwrap();
    let out = tool(&small);
    let value = envelope(&out, OutputCommand::GenMap);
    assert_failure(&out, &value, "io.would_overwrite");
    assert_eq!(std::fs::read(&map).unwrap(), b"old");
    let mut forced = small.to_vec();
    forced.push("--force");
    let out = tool(&forced);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_ne!(std::fs::read(&map).unwrap(), b"old");

    let nowhere = dir.join("missing").join("map.pmap");
    let out = tool(&[
        "gen-map",
        "--provinces",
        "4",
        "--out",
        p(&nowhere),
        "--format",
        "json",
    ]);
    let value = envelope(&out, OutputCommand::GenMap);
    assert_failure(&out, &value, "io.write_failed");
}

#[test]
fn save_dump_prints_saves_and_replays_and_rejects_the_rest() {
    let dir = scratch("dump");
    let (replay, trace) = recorded_run(&dir, &[]);
    let save = dir.join("run.prva");
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "30",
            "--seed",
            SEED,
            "--save-out",
            p(&save),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);

    let out = tool(&["save-dump", p(&save), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::SaveDump);
    assert_eq!(value["result"]["kind"], "save");
    assert!(value["result"]["dump"]["tables"].is_object() || value["result"]["dump"].is_object());
    snapshot("save_dump_json", value, Some(&dir));

    let out = tool(&["save-dump", p(&replay), "--format", "json"]);
    let value = envelope(&out, OutputCommand::SaveDump);
    assert_eq!(value["result"]["kind"], "replay");

    // A JSON trace is not a container.
    let out = tool(&["save-dump", p(&trace), "--format", "json"]);
    let value = envelope(&out, OutputCommand::SaveDump);
    assert_failure(&out, &value, "save.invalid");

    // A save with a flipped byte is refused whole.
    let mut bytes = std::fs::read(&save).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xFF;
    let flipped = dir.join("flipped.prva");
    std::fs::write(&flipped, bytes).unwrap();
    let out = tool(&["save-dump", p(&flipped), "--format", "json"]);
    let value = envelope(&out, OutputCommand::SaveDump);
    assert_failure(&out, &value, "save.invalid");

    let out = tool(&[
        "save-dump",
        p(&dir.join("missing.prva")),
        "--format",
        "json",
    ]);
    let value = envelope(&out, OutputCommand::SaveDump);
    assert_failure(&out, &value, "io.read_failed");
}

/// A replay that starts from a save the game wrote at tick 30 and runs 40 ticks.
fn replay_from_save(dir: &Path) -> PathBuf {
    let save = dir.join("start.prva");
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "30",
            "--seed",
            SEED,
            "--save-out",
            p(&save),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0);

    let game_impl = TestGame::default();
    let mut vfs = Vfs::new();
    vfs.add_layer("base", DiskSource::new(fixtures().join("content")).unwrap())
        .unwrap();
    let db = game_impl
        .content_compiler()
        .unwrap()
        .build(&vfs)
        .unwrap()
        .db;
    let registry = game_impl.table_registry().unwrap();
    let loaded = parva_save::load_save_file(
        &save,
        &registry,
        &parva_save::Expect::default(),
        &parva_save::Limits::default(),
    )
    .unwrap();
    let mut sim = game_impl
        .build_sim(
            &db,
            loaded.resume.seed,
            SimStart::Loaded {
                world: loaded.world,
            },
        )
        .unwrap();
    loaded.resume.apply_to(&mut sim);
    sim.run(40).unwrap();
    let identity = SaveIdentity {
        game_id: game_impl.id().to_owned(),
        game_version: game_impl.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: game_impl.map_fingerprint(),
    };
    let replay = Replay::record(
        &sim,
        identity,
        ReplayStart::Save(std::fs::read(&save).unwrap()),
        30,
        1,
    );
    let path = dir.join("from-save.prvr");
    write_replay_file(&path, &replay, &SaveOptions::default()).unwrap();
    path
}

#[test]
fn a_replay_can_start_from_a_save_the_game_wrote() {
    // `run` writes a save at tick 30; a replay embedding it must resume there.
    let dir = scratch("replay_from_save");
    let path = replay_from_save(&dir);

    let out = game(&clean(), &["replay", p(&path), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Replay);
    assert_eq!(value["result"]["start"], "save");
    assert_eq!(value["result"]["ticks_run"], 40);
}

// --- inspect, query, diff, explain ---------------------------------------------------

/// A run of `ticks` ticks on seed 7 that writes a save, a replay, or both.
fn run_to(dir: &Path, name: &str, ticks: &str, save: bool, replay: bool) -> (PathBuf, PathBuf) {
    let (save_path, replay_path) = (
        dir.join(format!("{name}.prva")),
        dir.join(format!("{name}.prvr")),
    );
    let mut args = vec!["run", "--ticks", ticks, "--seed", SEED, "--format", "json"];
    if save {
        args.extend(["--save-out", p(&save_path)]);
    }
    if replay {
        args.extend(["--replay-out", p(&replay_path)]);
    }
    let out = game(&clean(), &args);
    assert_eq!(out.code, 0, "{}", out.stdout);
    (save_path, replay_path)
}

#[test]
fn inspect_describes_the_tables_of_a_save_and_the_systems_of_a_replay() {
    let dir = scratch("inspect");
    let (save, replay) = run_to(&dir, "run", "100", true, true);

    let out = game(&clean(), &["inspect", p(&save), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Inspect);
    let result = &value["result"];
    assert_eq!(result["state"]["kind"], "save");
    assert_eq!(result["state"]["tick"], 100);
    let names: Vec<&str> = result["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|table| table["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["ledger", "region"]);
    assert!(result["systems"].is_null(), "a save holds no simulation");
    let region = &result["tables"][1];
    assert_eq!(region["rows"], 3);
    assert_eq!(region["columns"][0]["name"], "income");
    assert_eq!(region["columns"][0]["ty"], "Fx");
    assert!(region["columns"][0]["chunk_rows"].as_u64().unwrap() > 0);
    assert!(result["memory"]["logs"].is_null(), "a save holds no log");
    assert_eq!(result["memory"]["tables"][1]["name"], "region");
    assert_eq!(result["memory"]["tables"][1]["rows"], 3);
    snapshot("inspect_save_json", value, Some(&dir));

    let out = game(
        &clean(),
        &["inspect", p(&replay), "--tick", "40", "--format", "json"],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Inspect);
    let result = &value["result"];
    assert_eq!(result["state"]["kind"], "replay");
    assert_eq!(result["state"]["tick"], 40, "played to --tick");
    assert_eq!(result["state"]["end_tick"], 100);
    assert_eq!(result["systems"][0]["name"], "earn");
    assert_eq!(result["systems"][0]["phase"], "decide");
    assert_eq!(result["resources"][0]["name"], "test.tuning");
    assert_eq!(result["memory"]["logs"]["tick_hashes"], 40);
    snapshot("inspect_replay_json", value, Some(&dir));
}

#[test]
fn a_save_and_a_replay_of_one_world_report_the_same_memory() {
    let dir = scratch("inspect_memory");
    // Commands write into chunks a backup still shares, so the played world
    // holds copies of them with less room than the loaded ones have.
    let replay = replay_with_commands(&dir);
    let save = dir.join("commands.prva");
    let memory = |file: &Path| {
        let out = game(&clean(), &["inspect", p(file), "--format", "json"]);
        assert_eq!(out.code, 0, "{}", out.stdout);
        let value = envelope(&out, OutputCommand::Inspect);
        value["result"]["memory"].clone()
    };
    let (saved, played) = (memory(&save), memory(&replay));
    assert_eq!(saved["tables"], played["tables"]);
    assert_eq!(saved["queue"], played["queue"]);
    // Only a replay has a simulation, and with it logs.
    assert!(saved["logs"].is_null(), "{saved}");
    let number = |value: &Value| value.as_u64().unwrap();
    assert_eq!(
        number(&played["total_bytes"]),
        number(&saved["total_bytes"])
            + number(&played["logs"]["command_bytes"])
            + number(&played["logs"]["tick_hash_bytes"])
    );
}

#[test]
fn inspect_can_look_at_one_table_and_says_which_it_does_not_know() {
    let dir = scratch("inspect_table");
    let (save, _) = run_to(&dir, "run", "10", true, false);
    let out = game(
        &clean(),
        &["inspect", p(&save), "--table", "ledger", "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Inspect);
    assert_eq!(value["result"]["tables"].as_array().unwrap().len(), 1);

    let out = game(
        &clean(),
        &["inspect", p(&save), "--table", "nope", "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Inspect);
    assert_failure(&out, &value, "query.rejected");
    assert_eq!(value["error"]["details"]["tables"][1], "region");
}

#[test]
fn a_state_must_be_a_file_the_game_wrote_and_a_tick_the_file_spans() {
    let dir = scratch("state_errors");
    let (save, replay) = run_to(&dir, "run", "50", true, true);

    // A replay spans start..=end; a save is at one tick.
    for (file, tick) in [(&replay, "51"), (&save, "49")] {
        let out = game(
            &clean(),
            &["inspect", p(file), "--tick", tick, "--format", "json"],
        );
        let value = envelope(&out, OutputCommand::Inspect);
        assert_failure(&out, &value, "state.tick_out_of_range");
    }
    // The tick a save is at is fine.
    let out = game(
        &clean(),
        &["inspect", p(&save), "--tick", "50", "--format", "json"],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);

    let garbage = dir.join("garbage");
    std::fs::write(&garbage, b"this is neither a save nor a replay").unwrap();
    let out = game(&clean(), &["inspect", p(&garbage), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Inspect);
    assert_failure(&out, &value, "save.invalid");

    let out = game(
        &clean(),
        &["inspect", p(&dir.join("missing")), "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Inspect);
    assert_failure(&out, &value, "io.read_failed");

    // A save of another game is refused by the loader.
    let strange = dir.join("strange.prva");
    std::fs::copy(&save, &strange).unwrap();
    let mut bytes = std::fs::read(&strange).unwrap();
    // The game id is the first string of the header: change one byte of it.
    let at = bytes
        .windows(9)
        .position(|window| window == b"test-game")
        .expect("the header names the game");
    bytes[at] = b'x';
    std::fs::write(&strange, &bytes).unwrap();
    let out = game(&clean(), &["inspect", p(&strange), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Inspect);
    // The header checksum catches the edit before the game id is compared.
    assert!(
        matches!(
            value["error"]["code"].as_str(),
            Some("save.invalid" | "save.identity_mismatch")
        ),
        "{value}"
    );
}

#[test]
fn query_filters_rows_with_a_rule_language_condition() {
    let dir = scratch("query");
    let (_, replay) = run_to(&dir, "run", "100", false, true);
    let query = |extra: &[&str]| {
        let mut args = vec!["query", p(&replay), "--table", "region", "--format", "json"];
        args.extend_from_slice(extra);
        game(&clean(), &args)
    };

    let out = query(&[]);
    let value = envelope(&out, OutputCommand::Query);
    assert_eq!(value["result"]["matched"], 3);
    assert_eq!(
        value["result"]["columns"],
        serde_json::json!(["income", "wealth", "open"])
    );

    let out = query(&[
        "--where",
        "region.income > 2 and region.open",
        "--select",
        "income,open",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Query);
    let result = &value["result"];
    assert_eq!(result["matched"], 2);
    assert_eq!(result["columns"], serde_json::json!(["income", "open"]));
    assert_eq!(result["rows"][0]["index"], 0);
    assert_eq!(
        result["rows"][0]["cells"][0],
        serde_json::json!({"kind": "fx", "value": "3"})
    );
    assert_eq!(result["rows"][1]["cells"][0]["value"], "5");
    snapshot("query_where_json", value, Some(&dir));

    // Ordered, limited: `matched` still counts every row.
    let out = query(&[
        "--where",
        "region.income > 2",
        "--select",
        "income",
        "--order-by",
        "income:desc",
        "--limit",
        "1",
    ]);
    let value = envelope(&out, OutputCommand::Query);
    assert_eq!(value["result"]["matched"], 2);
    assert_eq!(value["result"]["returned"], 1);
    assert_eq!(value["result"]["rows"][0]["cells"][0]["value"], "5");

    // The same question without a condition is answered by the storage layer.
    let out = query(&[
        "--select",
        "income",
        "--order-by",
        "income:desc",
        "--limit",
        "2",
    ]);
    let value = envelope(&out, OutputCommand::Query);
    assert_eq!(value["result"]["matched"], 3);
    assert_eq!(value["result"]["rows"][0]["cells"][0]["value"], "5");
    assert_eq!(value["result"]["rows"][1]["cells"][0]["value"], "3");

    // A later tick is another state.
    let out = query(&[
        "--tick",
        "10",
        "--select",
        "wealth",
        "--where",
        "region.open",
    ]);
    let value = envelope(&out, OutputCommand::Query);
    assert_eq!(value["result"]["state"]["tick"], 10);
}

#[test]
fn query_names_the_position_of_a_bad_condition_and_what_the_world_lacks() {
    let dir = scratch("query_errors");
    let (save, _) = run_to(&dir, "run", "10", true, false);
    let query = |extra: &[&str]| {
        let mut args = vec!["query", p(&save), "--format", "json"];
        args.extend_from_slice(extra);
        game(&clean(), &args)
    };

    let out = query(&[
        "--table",
        "region",
        "--where",
        "region.income > 1 and region.nope",
    ]);
    let value = envelope(&out, OutputCommand::Query);
    assert_failure(&out, &value, "query.invalid_expression");
    assert_eq!(
        value["error"]["details"]["rule_code"],
        "rules.unknown_field"
    );
    assert_eq!(value["error"]["details"]["line"], 1);
    assert_eq!(value["error"]["details"]["column"], 30);

    let out = query(&["--table", "region", "--where", "region.income"]);
    let value = envelope(&out, OutputCommand::Query);
    assert_failure(&out, &value, "query.invalid_expression");
    assert_eq!(
        value["error"]["details"]["rule_code"],
        "rules.not_condition"
    );

    for extra in [
        &["--table", "nope"][..],
        &["--table", "region", "--select", "nope"],
        &[
            "--table",
            "region",
            "--select",
            "nope",
            "--where",
            "region.open",
        ],
        &[
            "--table",
            "region",
            "--order-by",
            "nope",
            "--where",
            "region.open",
        ],
        &["--table", "region", "--order-by", "nope"],
    ] {
        let out = query(extra);
        let value = envelope(&out, OutputCommand::Query);
        assert_failure(&out, &value, "query.rejected");
    }

    // A limit of zero is a usage error, caught before anything runs.
    let out = query(&["--table", "region", "--limit", "0"]);
    let value = envelope(&out, OutputCommand::Query);
    assert_failure(&out, &value, "usage.invalid_arguments");
}

#[test]
fn diff_of_a_state_with_itself_is_empty() {
    let dir = scratch("diff_same");
    let (save, replay) = run_to(&dir, "run", "60", true, true);
    for file in [&save, &replay] {
        let out = game(&clean(), &["diff", p(file), p(file), "--format", "json"]);
        assert_eq!(out.code, 0, "{}", out.stdout);
        let value = envelope(&out, OutputCommand::Diff);
        assert_eq!(value["result"]["identical"], true);
        assert_eq!(value["result"]["changes"], serde_json::json!([]));
        assert_eq!(value["result"]["truncated"], false);
    }
    // A replay played to its end is the state its save holds.
    let out = game(
        &clean(),
        &["diff", p(&save), p(&replay), "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Diff);
    assert_eq!(value["result"]["identical"], true, "{value}");
}

#[test]
fn diff_lists_the_cells_that_differ() {
    let dir = scratch("diff_cells");
    let (early, _) = run_to(&dir, "early", "30", true, false);
    let (late, _) = run_to(&dir, "late", "60", true, false);
    let out = game(&clean(), &["diff", p(&early), p(&late), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Diff);
    let result = &value["result"];
    assert_eq!(result["identical"], false);
    let changes = result["changes"].as_array().unwrap();
    assert_eq!(
        changes[0],
        serde_json::json!({"kind": "tick", "before": 30, "after": 60})
    );
    let wealth: Vec<&Value> = changes
        .iter()
        .filter(|change| change["kind"] == "cell" && change["column"] == "wealth")
        .collect();
    assert_eq!(wealth.len(), 2, "two regions are open: {changes:#?}");
    assert_eq!(wealth[0]["table"], "region");
    assert_eq!(wealth[0]["before"]["kind"], "fx");
    snapshot("diff_json", value, Some(&dir));

    // A limit cuts the list and says so.
    let out = game(
        &clean(),
        &[
            "diff",
            p(&early),
            p(&late),
            "--limit",
            "2",
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Diff);
    assert_eq!(value["result"]["changes"].as_array().unwrap().len(), 2);
    assert_eq!(value["result"]["truncated"], true);
}

#[test]
fn explain_gives_the_value_of_every_subexpression() {
    let dir = scratch("explain_expr");
    let (save, _) = run_to(&dir, "run", "10", true, false);
    let explain = |extra: &[&str]| {
        let mut args = vec!["explain", p(&save), "--format", "json"];
        args.extend_from_slice(extra);
        game(&clean(), &args)
    };

    let out = explain(&["--expr", "region.income * 2 + 1", "--scope", "region=1"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Explain);
    let explanation = &value["result"]["explanation"];
    assert_eq!(explanation["target"], "expr");
    assert_eq!(explanation["value"], "11");
    assert_eq!(explanation["value_type"], "number");
    assert_eq!(explanation["reads"], serde_json::json!(["region.income"]));
    assert_eq!(explanation["tree"]["value"], "11");
    assert!(
        !explanation["tree"]["children"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    snapshot("explain_expr_json", value, Some(&dir));

    let out = explain(&[
        "--expr",
        "if(region.open, region.income, 0 - 1)",
        "--scope",
        "region=2",
    ]);
    let value = envelope(&out, OutputCommand::Explain);
    // `east` is closed: the branch not taken is shown with its value too.
    assert_eq!(value["result"]["explanation"]["value"], "-1");
    let tree = value["result"]["explanation"]["tree"].to_string();
    assert!(tree.contains("not_taken"), "{tree}");
}

#[test]
fn explain_refuses_what_it_cannot_explain() {
    let dir = scratch("explain_errors");
    let (save, _) = run_to(&dir, "run", "10", true, false);
    let explain = |extra: &[&str]| {
        let mut args = vec!["explain", p(&save), "--format", "json"];
        args.extend_from_slice(extra);
        game(&clean(), &args)
    };

    let out = explain(&["--expr", "region.income +"]);
    let value = envelope(&out, OutputCommand::Explain);
    assert_failure(&out, &value, "query.invalid_expression");

    let out = explain(&["--expr", "region.income", "--scope", "region=99"]);
    let value = envelope(&out, OutputCommand::Explain);
    assert_failure(&out, &value, "query.rejected");

    let out = explain(&["--expr", "region.income", "--scope", "country=0"]);
    let value = envelope(&out, OutputCommand::Explain);
    assert_failure(&out, &value, "query.invalid_expression");

    let out = explain(&["--expr", "region.income", "--scope", "oops"]);
    let value = envelope(&out, OutputCommand::Explain);
    assert_failure(&out, &value, "usage.invalid_arguments");

    // A save has no history to ask about.
    for extra in [&["--cell", "region:0:wealth"][..], &["--decisions"]] {
        let out = explain(extra);
        let value = envelope(&out, OutputCommand::Explain);
        assert_failure(&out, &value, "state.needs_replay");
    }

    // Exactly one question.
    let out = explain(&[]);
    let value = envelope(&out, OutputCommand::Explain);
    assert_failure(&out, &value, "usage.invalid_arguments");
    let out = explain(&["--expr", "1", "--decisions"]);
    let value = envelope(&out, OutputCommand::Explain);
    assert_failure(&out, &value, "usage.invalid_arguments");
}

#[test]
fn explain_names_what_wrote_a_cell_and_what_a_tick_decided() {
    let dir = scratch("explain_history");
    let replay = replay_with_commands(&dir);
    let explain = |extra: &[&str]| {
        let mut args = vec!["explain", p(&replay), "--format", "json"];
        args.extend_from_slice(extra);
        game(&clean(), &args)
    };

    // The wealth of an open region is written every day by `earn`.
    let out = explain(&["--cell", "region:1:wealth", "--tick", "20"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Explain);
    let cell = &value["result"]["explanation"];
    assert_eq!(cell["target"], "cell");
    assert_eq!(cell["writer"]["kind"], "effects");
    assert_eq!(cell["writer"]["system"], "earn");
    assert_eq!(cell["writer"]["tick"], 19);
    assert_eq!(cell["attribution_since"], 0);
    snapshot("explain_cell_json", value, Some(&dir));

    // The grants counter is only ever written by the `test.gift` command.
    let out = explain(&["--cell", "ledger:0:grants", "--tick", "20"]);
    let value = envelope(&out, OutputCommand::Explain);
    let writer = &value["result"]["explanation"]["writer"];
    assert_eq!(writer["kind"], "command");
    assert_eq!(writer["command"], "test.gift");
    assert_eq!(writer["issuer"], 1);

    // A cell nothing wrote has no writer.
    let out = explain(&["--cell", "region:2:income", "--tick", "20"]);
    let value = envelope(&out, OutputCommand::Explain);
    assert!(value["result"]["explanation"]["writer"].is_null());

    let out = explain(&["--cell", "region:99:wealth"]);
    let value = envelope(&out, OutputCommand::Explain);
    assert_failure(&out, &value, "query.rejected");
    let out = explain(&["--cell", "region:0"]);
    let value = envelope(&out, OutputCommand::Explain);
    assert_failure(&out, &value, "usage.invalid_arguments");

    // The first gift runs at the boundary of tick 3: playing to tick 4 decides it.
    let out = explain(&["--decisions", "--tick", "4"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Explain);
    let decisions = &value["result"]["explanation"];
    assert_eq!(decisions["target"], "decisions");
    assert_eq!(decisions["decided_tick"], 3);
    let list = decisions["decisions"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{list:#?}");
    assert_eq!(list[0]["kind"], "command");
    assert_eq!(list[0]["command"], "test.gift");
    assert_eq!(list[0]["outcome"], "applied");
    assert_eq!(list[0]["lane"], "external");
    snapshot("explain_decisions_json", value, Some(&dir));

    // A tick nothing was queued for has no decisions.
    let out = explain(&["--decisions", "--tick", "8"]);
    let value = envelope(&out, OutputCommand::Explain);
    assert_eq!(
        value["result"]["explanation"]["decisions"],
        serde_json::json!([])
    );

    // Nothing has been played at the start.
    let out = explain(&["--decisions", "--tick", "0"]);
    let value = envelope(&out, OutputCommand::Explain);
    assert_failure(&out, &value, "state.tick_out_of_range");
}

#[test]
fn a_command_plays_only_as_many_ticks_as_a_run_can_ask_for() {
    // A replay that claims to run for five million ticks: playing it to its end
    // would take as long as the claim says, so the commands that play a replay
    // to a state refuse it and name the way out.
    let dir = scratch("state_ceiling");
    let (_, replay_path) = run_to(&dir, "run", "50", false, true);
    let mut replay =
        parva_save::read_replay_file(&replay_path, &parva_save::Limits::default()).unwrap();
    replay.end_tick = 5_000_000;
    let long = dir.join("long.prvr");
    write_replay_file(&long, &replay, &SaveOptions::default()).unwrap();

    let out = game(&clean(), &["inspect", p(&long), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Inspect);
    assert_failure(&out, &value, "state.tick_out_of_range");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--tick"),
        "{value}"
    );
    // A tick within reach is played as usual.
    let out = game(
        &clean(),
        &["inspect", p(&long), "--tick", "20", "--format", "json"],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);

    // `bisect` plays a replay to its end, so it holds the same ceiling, alone
    // and next to a second replay; a tick range at the edge of a `u64` too.
    let out = game(&clean(), &["bisect", p(&long), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "state.tick_out_of_range");
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&replay_path),
            "--against",
            p(&long),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "the shorter replay is played: {}", out.stdout);
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&long),
            "--against",
            p(&long),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "state.tick_out_of_range");
    replay.end_tick = u64::MAX;
    let huge = dir.join("huge.prvr");
    write_replay_file(&huge, &replay, &SaveOptions::default()).unwrap();
    let out = game(&clean(), &["inspect", p(&huge), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Inspect);
    assert_failure(&out, &value, "state.tick_out_of_range");
}

#[test]
fn the_new_commands_print_for_people() {
    let dir = scratch("text");
    let (save, replay) = run_to(&dir, "run", "30", true, true);
    let cases: [(&[&str], &str); 5] = [
        (&["inspect", p(&save)], "table region (static, 3 row(s)"),
        (
            &[
                "query",
                p(&save),
                "--table",
                "region",
                "--where",
                "region.open",
            ],
            "2 of 2 row(s) of region at tick 30",
        ),
        (
            &["diff", p(&save), p(&replay)],
            "are the same state at tick 30",
        ),
        (
            &[
                "explain",
                p(&save),
                "--expr",
                "region.income + 1",
                "--scope",
                "region=0",
            ],
            "region.income + 1 = 4 (number) at tick 30",
        ),
        (
            &["explain", p(&replay), "--cell", "region:0:wealth"],
            "written in tick 29 by effects `earn`",
        ),
    ];
    for (args, expected) in cases {
        let out = game(&clean(), args);
        assert_eq!(out.code, 0, "{args:?}: {} {}", out.stdout, out.stderr);
        assert_eq!(out.stderr, "");
        assert!(out.stdout.contains(expected), "{args:?}: {}", out.stdout);
    }
    // And a failure goes to stderr, with its code.
    let out = game(&clean(), &["query", p(&save), "--table", "nope"]);
    assert_eq!(out.code, exit::USAGE);
    assert!(
        out.stderr.starts_with("error[query.rejected]"),
        "{}",
        out.stderr
    );
}

// --- bisect --against a replay that does not reproduce itself ----------------------

/// Writes a copy of `replay` whose recorded hash of `tick` is another one: a
/// recording this build does not reproduce from there on.
fn damaged_replay(replay: &Path, tick: u64, to: PathBuf) -> PathBuf {
    let mut recorded = read_replay_file(replay, &Limits::default()).unwrap();
    let mut hashes = recorded.tick_hashes.to_vec();
    hashes.iter_mut().find(|(at, _)| *at == tick).unwrap().1 ^= 1;
    recorded.tick_hashes = hashes.into();
    write_replay_file(&to, &recorded, &SaveOptions::default()).unwrap();
    to
}

fn bisect_against(replay: &Path, other: &Path) -> Value {
    let out = game(
        &clean(),
        &[
            "bisect",
            p(replay),
            "--against",
            p(other),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    envelope(&out, OutputCommand::Bisect)["result"].clone()
}

#[test]
fn bisect_against_says_which_replay_does_not_reproduce_itself() {
    let dir = scratch("bisect_unreproduced");
    let (replay, _) = recorded_run(&dir, &[]);
    let damaged = damaged_replay(&replay, 50, dir.join("damaged.prvr"));

    // Both as recorded: nothing to say.
    let result = bisect_against(&replay, &replay);
    assert_eq!(result["not_reproduced"], serde_json::json!([]));

    // Played here, the two agree at every tick; only the recording differs.
    for (first, second) in [(&replay, &damaged), (&damaged, &replay)] {
        let result = bisect_against(first, second);
        assert_eq!(result["diverged"], false, "{result}");
        assert_eq!(result["hashes_checked"], 100);
        let found = result["not_reproduced"].as_array().unwrap();
        assert_eq!(found.len(), 1, "{found:#?}");
        assert_eq!(found[0]["file"], p(&damaged));
        assert_eq!(found[0]["tick"], 50);
        assert_eq!(found[0]["window_start"], 50);
        assert_ne!(found[0]["recorded_hash"], found[0]["actual_hash"]);
        assert!(found[0]["error"].is_null());
    }

    // Both damaged, the first replay first.
    let other = damaged_replay(&replay, 7, dir.join("other.prvr"));
    let result = bisect_against(&damaged, &other);
    assert_eq!(result["not_reproduced"][0]["tick"], 50);
    assert_eq!(result["not_reproduced"][1]["tick"], 7);

    let out = game(&clean(), &["bisect", p(&replay), "--against", p(&damaged)]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("no divergence"), "{}", out.stdout);
    assert!(
        out.stdout.contains(&format!(
            "warning: {} does not reproduce its own recording: first differing hash at tick 50 (",
            p(&damaged)
        )),
        "{}",
        out.stdout
    );

    // Without `--against` there is nothing to list.
    let out = game(&clean(), &["bisect", p(&replay), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Bisect);
    assert!(value["result"]["not_reproduced"].is_null());
}

/// The comparison of the two replays ends at their first difference; each one is
/// still checked against its own hashes to its end.
#[test]
fn bisect_against_checks_each_replay_past_the_first_difference() {
    let dir = scratch("bisect_unreproduced_tail");
    let (replay, _) = recorded_run(&dir, &["--hash-interval", "10"]);
    let tweaked = dir.join("tweaked.prvr");
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "100",
            "--seed",
            SEED,
            "--scenario",
            "tweaked",
            "--hash-interval",
            "10",
            "--replay-out",
            p(&tweaked),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let damaged = damaged_replay(&tweaked, 70, dir.join("damaged.prvr"));

    let result = bisect_against(&replay, &damaged);
    assert_eq!(result["diverged"], true);
    assert_eq!(result["tick"], 0);
    assert_eq!(result["level"], "cell");
    let found = result["not_reproduced"].as_array().unwrap();
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(found[0]["file"], p(&damaged));
    assert_eq!(found[0]["tick"], 70);
    // Sparse hashes: the last one that matched was at tick 60.
    assert_eq!(found[0]["window_start"], 61);
}

// --- bisect below the tick ----------------------------------------------------------

#[test]
fn bisect_with_a_trace_names_the_column_and_the_rows_of_the_chunk() {
    let dir = scratch("bisect_chunk");
    let (replay, trace) = recorded_run(&dir, &[]);
    let out = game(
        &glitchy(),
        &[
            "bisect",
            p(&replay),
            "--trace",
            p(&trace),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Bisect);
    let result = &value["result"];
    assert_eq!(result["level"], "chunk");
    assert_eq!(result["tick"], GLITCH_TICK);
    let columns = result["columns"].as_array().unwrap();
    assert_eq!(columns.len(), 1, "{columns:#?}");
    assert_eq!(columns[0]["table"], "ledger");
    assert_eq!(columns[0]["column"], "grants");
    assert_eq!(columns[0]["chunks_differing"], 1);
    // The ledger has one row, so its one chunk covers the rows 0..1.
    assert_eq!(columns[0]["chunks"][0]["chunk"], 0);
    assert_eq!(columns[0]["chunks"][0]["row_start"], 0);
    assert_eq!(columns[0]["chunks"][0]["row_end"], 1);
    assert!(result["changes"].is_null(), "a trace has no cells");
    snapshot("bisect_chunk_json", value, Some(&dir));
}

#[test]
fn bisect_against_a_second_replay_names_the_cell_and_both_values() {
    let dir = scratch("bisect_cell");
    let (_, default) = run_to(&dir, "default", "100", false, true);
    let tweaked = dir.join("tweaked.prvr");
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "100",
            "--seed",
            SEED,
            "--scenario",
            "tweaked",
            "--replay-out",
            p(&tweaked),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);

    // The two runs differ in one cell, `ledger.grants` of row 0, from the start.
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&default),
            "--against",
            p(&tweaked),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Bisect);
    let result = &value["result"];
    assert_eq!(result["compared_against"], "replay");
    assert_eq!(result["diverged"], true);
    assert_eq!(result["tick"], 0);
    assert_eq!(result["exact"], true);
    assert_eq!(result["level"], "cell");
    assert_eq!(result["tables"][0]["table"], "ledger");
    let changes = result["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1, "{changes:#?}");
    assert_eq!(changes[0]["kind"], "cell");
    assert_eq!(changes[0]["table"], "ledger");
    assert_eq!(changes[0]["row"], 0);
    assert_eq!(changes[0]["column"], "grants");
    // `before` is the reference (the second replay), `after` the first.
    assert_eq!(
        changes[0]["before"],
        serde_json::json!({"kind": "unsigned", "value": 1})
    );
    assert_eq!(
        changes[0]["after"],
        serde_json::json!({"kind": "unsigned", "value": 0})
    );
    snapshot("bisect_cell_json", value, Some(&dir));

    // A replay against itself reproduces.
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&default),
            "--against",
            p(&default),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_eq!(value["result"]["diverged"], false);
    assert_eq!(value["result"]["hashes_checked"], 100);

    // The other replay may run on other content (`--against-content`).
    let alt = dir.join("alt.prvr");
    let alt_content = fixtures().join("content_alt");
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "100",
            "--seed",
            SEED,
            "--content",
            p(&alt_content),
            "--replay-out",
            p(&alt),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&default),
            "--against",
            p(&alt),
            "--against-content",
            p(&alt_content),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_eq!(value["result"]["diverged"], true, "{value}");
    assert_eq!(value["result"]["level"], "cell");
    // The first difference is in the content the regions were built from.
    assert_eq!(value["result"]["changes"][0]["table"], "region");
    assert_eq!(value["result"]["changes"][0]["column"], "income");
}

#[test]
fn bisect_against_needs_replays_that_start_together() {
    let dir = scratch("bisect_against_start");
    let (_, scenario) = run_to(&dir, "run", "100", false, true);
    let from_save = replay_from_save(&dir);
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&scenario),
            "--against",
            p(&from_save),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "usage.invalid_arguments");

    // A trace and a second replay are two answers to one question.
    let (_, trace) = recorded_run(&dir, &["--force"]);
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&scenario),
            "--against",
            p(&scenario),
            "--trace",
            p(&trace),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "usage.invalid_arguments");
}

#[test]
fn bisect_reads_only_a_trace_that_has_every_tick_in_the_current_format() {
    let dir = scratch("bisect_trace_format");
    let (replay, trace) = recorded_run(&dir, &[]);

    // The format of the first release of traces has no columns.
    let old = dir.join("old.json");
    std::fs::write(&old, br#"{"format": "parva-trace-1"}"#).unwrap();
    let out = game(
        &clean(),
        &["bisect", p(&replay), "--trace", p(&old), "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "trace.invalid");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("parva-trace-2"),
        "{value}"
    );

    // A trace with a tick missing cannot be folded into a state.
    let mut document: Value = serde_json::from_slice(&std::fs::read(&trace).unwrap()).unwrap();
    document["ticks"].as_array_mut().unwrap().remove(5);
    let gap = dir.join("gap.json");
    std::fs::write(&gap, serde_json::to_vec(&document).unwrap()).unwrap();
    let out = game(
        &clean(),
        &["bisect", p(&replay), "--trace", p(&gap), "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "trace.invalid");

    // A column that claims more chunks than a trace may have is refused before
    // anything is sized by it.
    let mut document: Value = serde_json::from_slice(&std::fs::read(&trace).unwrap()).unwrap();
    document["start"]["columns"][0]["chunk_rows"] = serde_json::json!(1);
    document["start"]["columns"][0]["len"] = serde_json::json!(1u64 << 40);
    document["start"]["columns"][0]["chunks"] = serde_json::json!([]);
    let huge = dir.join("huge.json");
    std::fs::write(&huge, serde_json::to_vec(&document).unwrap()).unwrap();
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&replay),
            "--trace",
            p(&huge),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "trace.invalid");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("ceiling"),
        "{value}"
    );

    // The ceiling is on all the columns together, and none of the numbers a
    // trace gives may wrap it: a later column, a sum of columns that each fit,
    // a size at the edge of what a `u64` holds, in the start and in a tick.
    let refused = |name: &str, edit: &dyn Fn(&mut Value)| {
        let mut document: Value = serde_json::from_slice(&std::fs::read(&trace).unwrap()).unwrap();
        edit(&mut document);
        let path = dir.join(name);
        std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
        let out = game(
            &clean(),
            &[
                "bisect",
                p(&replay),
                "--trace",
                p(&path),
                "--format",
                "json",
            ],
        );
        let value = envelope(&out, OutputCommand::Bisect);
        assert_failure(&out, &value, "trace.invalid");
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("ceiling"),
            "{name}: {value}"
        );
    };
    refused("later_max.json", &|document| {
        let column = &mut document["start"]["columns"][1];
        column["chunk_rows"] = serde_json::json!(1);
        column["len"] = serde_json::json!(u64::MAX);
        column["chunks"] = serde_json::json!([]);
    });
    refused("sum.json", &|document| {
        // Each of two columns fits the ceiling on its own; together they do not.
        for index in [0, 1] {
            let column = &mut document["start"]["columns"][index];
            column["chunk_rows"] = serde_json::json!(1);
            column["len"] = serde_json::json!(1u64 << 22);
            column["chunks"] = serde_json::json!([]);
        }
    });
    refused("one_past.json", &|document| {
        let column = &mut document["start"]["columns"][0];
        column["chunk_rows"] = serde_json::json!(1);
        column["len"] = serde_json::json!((1u64 << 22) + 1);
        column["chunks"] = serde_json::json!([]);
    });
    refused("edge_chunk_rows.json", &|document| {
        // One row per chunk at the largest length, and the other way round.
        let column = &mut document["start"]["columns"][2];
        column["chunk_rows"] = serde_json::json!(1);
        column["len"] = serde_json::json!(u64::MAX - 1);
        column["chunks"] = serde_json::json!([]);
    });
    refused("in_a_tick.json", &|document| {
        let mut entry = document["start"]["columns"][1].clone();
        entry["chunk_rows"] = serde_json::json!(1);
        entry["len"] = serde_json::json!(u64::MAX);
        entry["chunks"] = serde_json::json!([]);
        document["ticks"][3]["columns"] = serde_json::json!([entry]);
    });

    // A column whose chunk size is zero would divide by it.
    let mut document: Value = serde_json::from_slice(&std::fs::read(&trace).unwrap()).unwrap();
    document["start"]["columns"][0]["chunk_rows"] = serde_json::json!(0);
    let zero = dir.join("zero.json");
    std::fs::write(&zero, serde_json::to_vec(&document).unwrap()).unwrap();
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&replay),
            "--trace",
            p(&zero),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "trace.invalid");
}

#[test]
fn bisect_checks_that_a_trace_began_where_a_replay_from_a_save_did() {
    let dir = scratch("bisect_trace_save_start");
    let replay = replay_from_save(&dir);

    // A trace of a run that started from a scenario is not of this one.
    let (_, scenario_trace) = recorded_run(&dir, &[]);
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&replay),
            "--trace",
            p(&scenario_trace),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "trace.invalid");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("start")
    );

    // A trace of a run resumed from the very save the replay holds is.
    let save = dir.join("start.prva");
    let trace = dir.join("from-save.json");
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "40",
            "--from-save",
            p(&save),
            "--trace-out",
            p(&trace),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&replay),
            "--trace",
            p(&trace),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Bisect);
    assert_eq!(value["result"]["diverged"], false);
    assert_eq!(value["result"]["hashes_checked"], 40);

    // A trace of another save at the same tick, same seed, is not.
    let other_save = dir.join("other.prva");
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "30",
            "--seed",
            SEED,
            "--scenario",
            "rich",
            "--save-out",
            p(&other_save),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0);
    let other_trace = dir.join("other.json");
    let out = game(
        &clean(),
        &[
            "run",
            "--ticks",
            "40",
            "--from-save",
            p(&other_save),
            "--trace-out",
            p(&other_trace),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let out = game(
        &clean(),
        &[
            "bisect",
            p(&replay),
            "--trace",
            p(&other_trace),
            "--format",
            "json",
        ],
    );
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "trace.invalid");
}

// --- a run that swapped content -------------------------------------------------------

/// A replay of a run that swapped to `content_alt` at tick 30 and ran to 60;
/// with `embed` the replay carries the content it swapped to.
fn swapped_replay(dir: &Path, embed: bool) -> PathBuf {
    swapped_replay_of(TestGame::default(), dir, embed)
}

/// The same, recorded by `game_impl`.
fn swapped_replay_of(game_impl: TestGame, dir: &Path, embed: bool) -> PathBuf {
    let compile = |layer: &str| {
        let mut vfs = Vfs::new();
        vfs.add_layer("base", DiskSource::new(fixtures().join(layer)).unwrap())
            .unwrap();
        let db = game_impl
            .content_compiler()
            .unwrap()
            .build(&vfs)
            .unwrap()
            .db;
        (db, vfs)
    };
    let (db, _) = compile("content");
    let (alt, alt_vfs) = compile("content_alt");
    let mut sim = game_impl
        .build_sim(
            &db,
            7,
            SimStart::New {
                scenario: "default",
            },
        )
        .unwrap();
    for tick in 0..60u64 {
        if tick == 30 {
            sim.apply_content_swap(game_impl.bind_content(&alt).unwrap())
                .unwrap();
        }
        sim.step().unwrap();
    }
    let identity = SaveIdentity {
        game_id: game_impl.id().to_owned(),
        game_version: game_impl.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: game_impl.map_fingerprint(),
    };
    let mut replay = Replay::record(
        &sim,
        identity,
        ReplayStart::Scenario {
            id: "default".to_owned(),
        },
        0,
        1,
    );
    assert_eq!(replay.swaps.len(), 1);
    if embed {
        let bundle = parva_content::ContentBundle::from_vfs(&alt_vfs)
            .unwrap()
            .encode();
        assert!(replay.embed_content(*alt.fingerprint().as_bytes(), bundle));
    }
    let path = dir.join(if embed {
        "swapped.prvr"
    } else {
        "unembedded.prvr"
    });
    write_replay_file(&path, &replay, &SaveOptions::default()).unwrap();
    path
}

#[test]
fn a_replay_of_a_run_that_swapped_content_redoes_the_swap() {
    let dir = scratch("replay_swapped");
    let replay = swapped_replay(&dir, true);

    let out = game(&clean(), &["replay", p(&replay), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Replay);
    assert_eq!(value["result"]["verified"], true);
    assert_eq!(value["result"]["content_swaps"], 1);
    assert_eq!(value["result"]["hashes_checked"], 60);

    // Bisect plays it the same way: no divergence, and a build that glitches
    // after the swap is found after it.
    let out = game(&clean(), &["bisect", p(&replay), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Bisect);
    assert_eq!(value["result"]["diverged"], false);
    let out = game(&glitchy(), &["bisect", p(&replay), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Bisect);
    assert_eq!(value["result"]["tick"], GLITCH_TICK);

    // The states the commands look at are played with the swap too: the
    // content after it earns one more per open region and day.
    let out = game(
        &clean(),
        &["inspect", p(&replay), "--tick", "31", "--format", "json"],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let out = game(
        &clean(),
        &["diff", p(&replay), p(&replay), "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Diff);
    assert_eq!(value["result"]["identical"], true);
}

#[test]
fn a_game_that_panics_binding_content_is_the_games_fault_not_the_replays() {
    let dir = scratch("replay_bind_panic");
    let replay = swapped_replay(&dir, true);
    let broken = TestGame {
        bind_panic: true,
        ..TestGame::default()
    };
    for (args, command) in [
        (["replay", p(&replay)], OutputCommand::Replay),
        (["bisect", p(&replay)], OutputCommand::Bisect),
    ] {
        let mut argv = args.to_vec();
        argv.extend(["--format", "json"]);
        let out = game(&broken, &argv);
        let value = envelope(&out, command);
        assert_failure(&out, &value, "game.panicked");
        assert_eq!(value["error"]["details"]["callback"], "bind_content");
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("cannot bind this content"),
            "{value}"
        );
    }
    let out = game(
        &broken,
        &["inspect", p(&replay), "--tick", "40", "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Inspect);
    assert_failure(&out, &value, "game.panicked");
}

#[test]
fn a_swap_whose_content_is_not_in_the_replay_cannot_be_redone() {
    let dir = scratch("replay_swap_missing");
    let replay = swapped_replay(&dir, false);
    let out = game(&clean(), &["replay", p(&replay), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Replay);
    assert_failure(&out, &value, "replay.swap_failed");
    assert_eq!(value["error"]["details"]["tick"], 30);

    let out = game(&clean(), &["bisect", p(&replay), "--format", "json"]);
    let value = envelope(&out, OutputCommand::Bisect);
    assert_failure(&out, &value, "replay.swap_failed");
    assert_eq!(value["error"]["details"]["tick"], 30);

    let out = game(
        &clean(),
        &["inspect", p(&replay), "--tick", "40", "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Inspect);
    assert_failure(&out, &value, "replay.swap_failed");
    assert_eq!(value["error"]["details"]["swap"], 0);

    // Before the swap, the replay can still be played.
    let out = game(
        &clean(),
        &["inspect", p(&replay), "--tick", "30", "--format", "json"],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
}

// --- usage --------------------------------------------------------------------------

#[test]
fn a_bad_command_line_is_a_usage_error_in_the_requested_format() {
    let out = game(&clean(), &["run", "--format", "json"]); // no length
    assert_eq!(out.stderr, "");
    let value: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "usage.invalid_arguments");
    assert_eq!(out.code, exit::USAGE);
    // The command it was aimed at, so a caller can tell whose usage was wrong.
    assert_eq!(value["command"], "run");
    // It validates against the envelope of any command: same error shape.
    let validator = jsonschema::validator_for(&output_schema(OutputCommand::Run)).unwrap();
    assert!(validator.is_valid(&value));

    let out = game(
        &clean(),
        &["run", "--ticks", "5", "--bogus-flag", "--format=json"],
    );
    let value: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(value["error"]["code"], "usage.invalid_arguments");

    let out = game(
        &clean(),
        &["run", "--ticks", "5", "--years", "1", "--format", "json"],
    );
    assert_eq!(out.code, exit::USAGE);

    // In text mode the error goes to stderr.
    let out = game(&clean(), &["no-such-command", "--format", "json"]);
    let value: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(value["command"], "parse", "no command could be told");

    let out = game(&clean(), &["no-such-command"]);
    assert_eq!(out.code, exit::USAGE);
    assert_eq!(out.stdout, "");
    assert!(
        out.stderr.starts_with("error[usage.invalid_arguments]"),
        "{}",
        out.stderr
    );
}

#[test]
fn help_and_version_exit_zero() {
    for args in [&["--help"][..], &["run", "--help"], &["--version"]] {
        let out = game(&clean(), args);
        assert_eq!(out.code, 0, "{args:?}");
        assert!(!out.stdout.is_empty());
    }
    assert_eq!(tool(&["--help"]).code, 0);
}

// --- the catalogue ------------------------------------------------------------------

#[test]
fn the_codes_of_the_host_are_in_the_catalogue_with_the_exit_codes_it_documents() {
    // `parva_host` documents the exit code of each of its codes next to the code.
    for (code, exit_code) in [
        (parva_host::CODE_UNKNOWN_KEY, exit::INPUT),
        (parva_host::CODE_INVALID_VALUE, exit::INPUT),
        (parva_host::CODE_IO_FAILED, exit::INPUT),
        (parva_host::ModeError::CODE, exit::USAGE),
    ] {
        let entry = codes::find(code).unwrap_or_else(|| panic!("`{code}` is not catalogued"));
        assert_eq!(entry.exit, exit_code, "{code}");
    }
}

#[test]
fn the_catalogue_is_consistent() {
    let mut seen = std::collections::BTreeSet::new();
    for entry in CATALOGUE {
        assert!(seen.insert(entry.code), "{} appears twice", entry.code);
        assert_ne!(entry.exit, exit::OK, "{} must not exit 0", entry.code);
        assert!(
            exit::is_documented(entry.exit),
            "{} exits undocumented {}",
            entry.code,
            entry.exit
        );
        assert!(
            entry.code.contains('.'),
            "{} is not area.problem",
            entry.code
        );
        assert!(!entry.summary.is_empty());
    }
    let names: Vec<&str> = CATALOGUE.iter().map(|entry| entry.code).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "the catalogue is sorted by code");

    let mut diagnostics = std::collections::BTreeSet::new();
    for entry in codes::DIAGNOSTICS {
        assert!(
            diagnostics.insert(entry.code),
            "{} appears twice",
            entry.code
        );
        assert!(
            entry.code.contains('.'),
            "{} is not area.problem",
            entry.code
        );
        assert!(matches!(entry.severity, "error" | "warning"));
        assert!(!entry.summary.is_empty());
        assert!(
            codes::find(entry.code).is_none(),
            "{} is a command error code too",
            entry.code
        );
        assert!(
            !parva_content::catalogue()
                .iter()
                .any(|(code, _)| *code == entry.code),
            "{} is a content code too",
            entry.code
        );
    }
    let listed: Vec<&str> = codes::DIAGNOSTICS.iter().map(|entry| entry.code).collect();
    let mut sorted = listed.clone();
    sorted.sort_unstable();
    assert_eq!(listed, sorted, "the diagnostics are sorted by code");

    assert_eq!(exit::DOCUMENTED[0].0, 0);
    let exits: Vec<u8> = exit::DOCUMENTED.iter().map(|entry| entry.0).collect();
    let mut sorted_exits = exits.clone();
    sorted_exits.sort_unstable();
    sorted_exits.dedup();
    assert_eq!(exits, sorted_exits, "exit codes are ascending and unique");
}

// --- lab ------------------------------------------------------------------------------

#[test]
fn lab_run_reports_the_seeds_it_played() {
    let dir = scratch("lab");
    let experiment = dir.join("experiment.jsonc");
    std::fs::write(
        &experiment,
        r#"{ "name": "open", "years": 1, "seeds": { "count": 2 },
  "metrics": [ { "id": "open", "table": "region", "where": "region.open", "fold": "count" } ] }"#,
    )
    .unwrap();
    let out = dir.join("runs");
    let args = [
        "lab",
        "run",
        p(&experiment),
        "--out",
        p(&out),
        "--jobs",
        "2",
    ];
    let (code, value) = json_of(&clean(), OutputCommand::LabRun, &args);
    assert_eq!(code, 0, "{value}");
    snapshot("lab_run_json", value, Some(&dir));

    // Every failure of the command keeps to the published schema.
    let failure = |subject: &TestGame, args: &[&str], code: &str| {
        let mut argv = args.to_vec();
        argv.extend(["--format", "json"]);
        let out = game(subject, &argv);
        let value = envelope(&out, OutputCommand::LabRun);
        assert_failure(&out, &value, code);
    };
    std::fs::write(
        &experiment,
        r#"{ "name": "other", "years": 1, "seeds": { "count": 2 } }"#,
    )
    .unwrap();
    failure(&clean(), &args, "lab.output_mismatch");
    let mut forced = args.to_vec();
    forced.push("--force");
    failure(&panicky(), &forced, "lab.seed_failed");
    std::fs::write(&experiment, "{}").unwrap();
    failure(&clean(), &args, "lab.invalid_experiment");
}

#[test]
fn lab_report_judges_the_memory_gate() {
    let dir = scratch("lab-memory");
    let experiment = dir.join("experiment.jsonc");
    std::fs::write(
        &experiment,
        r#"{ "name": "soak", "years": 4, "sample_every_years": 1, "seeds": { "count": 1 },
  "memory": { "warmup_years": 1, "max_bytes_per_century": 1000000000000 } }"#,
    )
    .unwrap();
    let out = dir.join("runs");
    let lab = ["lab", "run", p(&experiment), "--out", p(&out)];
    assert_eq!(json_of(&clean(), OutputCommand::LabRun, &lab).0, 0);

    // Nothing was sampled, so the gate has nothing to judge.
    let report = ["lab", "report", p(&out), "--format", "json"];
    let failed = game(&clean(), &report);
    let value = envelope(&failed, OutputCommand::LabReport);
    assert_failure(&failed, &value, "lab.memory_gate_failed");

    let mut sampled = lab.to_vec();
    sampled.extend(["--sample-memory", "--force"]);
    let (code, value) = json_of(&clean(), OutputCommand::LabRun, &sampled);
    assert_eq!(code, 0, "{value}");
    assert!(value["result"]["memory"].is_string(), "{value}");
    // What is measured differs from call to call: only the schema is checked.
    let (code, value) = json_of(&clean(), OutputCommand::LabReport, &report[..3]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["memory"]["warmup_years"], 1);
}

#[test]
fn lab_report_and_compare_judge_the_runs() {
    let dir = scratch("lab-report");
    let experiment = dir.join("experiment.jsonc");
    let write = |most: u32| {
        std::fs::write(
            &experiment,
            format!(
                r#"{{ "name": "open", "years": 1, "seeds": {{ "count": 2 }},
  "metrics": [ {{ "id": "open", "table": "region", "where": "region.open", "fold": "count" }} ],
  "expect": [ {{ "metric": "open", "at": "end", "stat": "min", "min": {most} }} ] }}"#
            ),
        )
        .unwrap();
    };
    write(2);
    let out = dir.join("runs");
    let lab = ["lab", "run", p(&experiment), "--out", p(&out)];
    assert_eq!(json_of(&clean(), OutputCommand::LabRun, &lab).0, 0);

    let report = ["lab", "report", p(&out), "--csv"];
    let (code, value) = json_of(&clean(), OutputCommand::LabReport, &report);
    assert_eq!(code, 0, "{value}");
    snapshot("lab_report_json", value, Some(&dir));
    let compare = ["lab", "compare", p(&out), p(&out)];
    let (code, mut value) = json_of(&clean(), OutputCommand::LabCompare, &compare);
    assert_eq!(code, 0, "{value}");
    // The hash of the test executable differs from build to build.
    for side in ["a", "b"] {
        value["result"][side]["build"] = Value::from("<build>");
    }
    snapshot("lab_compare_json", value, Some(&dir));

    // Every failure of the commands keeps to the published schemas.
    let failure = |command: OutputCommand, args: &[&str], code: &str| {
        let mut argv = args.to_vec();
        argv.extend(["--format", "json"]);
        let out = game(&clean(), &argv);
        let value = envelope(&out, command);
        assert_failure(&out, &value, code);
    };
    write(3);
    assert_eq!(json_of(&clean(), OutputCommand::LabRun, &lab).0, 0);
    failure(OutputCommand::LabReport, &report, "lab.expectation_failed");
    let missing = dir.join("missing");
    failure(
        OutputCommand::LabReport,
        &["lab", "report", p(&missing)],
        "io.read_failed",
    );
    failure(
        OutputCommand::LabCompare,
        &["lab", "compare", p(&out), p(&dir)],
        "lab.output_mismatch",
    );
}

// --- capabilities and schema docs ----------------------------------------------------

fn scoped() -> TestGame {
    TestGame {
        scoped: true,
        ..TestGame::default()
    }
}

fn json_of(subject: &TestGame, command: OutputCommand, args: &[&str]) -> (u8, Value) {
    let mut argv = args.to_vec();
    argv.extend(["--format", "json"]);
    let out = game(subject, &argv);
    (out.code, envelope(&out, command))
}

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap())
        .collect()
}

#[test]
fn capabilities_lists_every_command_and_schema() {
    let (code, value) = json_of(&clean(), OutputCommand::Capabilities, &["capabilities"]);
    assert_eq!(code, 0, "{value}");
    let result = &value["result"];
    let commands: Vec<&str> = result["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|command| command["name"].as_str().unwrap())
        .collect();
    // Every command of the binary that has output is listed, and has a schema.
    for command in OutputCommand::ALL {
        let name = command.name();
        if !matches!(
            command,
            OutputCommand::BakeMap
                | OutputCommand::GenMap
                | OutputCommand::SaveDump
                | OutputCommand::LabRun
                | OutputCommand::LabReport
                | OutputCommand::LabCompare
        ) {
            assert!(
                commands.contains(&name),
                "{name} is not listed: {commands:?}"
            );
        }
        assert!(strings(&result["output_schemas"]).contains(&name), "{name}");
        assert_eq!(output_schema(command)["type"], "object", "{name}");
    }
    assert_eq!(commands.len(), OutputCommand::ALL.len() - 5);
    for command in result["commands"].as_array().unwrap() {
        // `lab` has no output of its own; its subcommands do.
        if command["name"] == "lab" {
            assert_eq!(command["output_schema"], Value::Null, "{command}");
            let schemas: Vec<&Value> = command["subcommands"]
                .as_array()
                .unwrap()
                .iter()
                .map(|subcommand| &subcommand["output_schema"])
                .collect();
            assert_eq!(schemas, ["lab-run", "lab-report", "lab-compare"]);
        } else {
            assert_eq!(command["output_schema"], command["name"], "{command}");
        }
    }
    let run = &result["commands"].as_array().unwrap()[0];
    let flags: Vec<&str> = run["arguments"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|argument| argument["flag"].as_str())
        .collect();
    for flag in [
        "--dry-run",
        "--force",
        "--shuffle-order",
        "--verify-caches",
        "--watch-content",
        "--inject-fault",
        "--autosave",
    ] {
        assert!(flags.contains(&flag), "{flag}: {flags:?}");
    }
    assert_eq!(result["content_kinds"], serde_json::json!(["region"]));
    assert_eq!(
        result["error_codes"].as_array().unwrap().len(),
        CATALOGUE.len()
    );
    assert_eq!(
        result["exit_codes"].as_array().unwrap().len(),
        exit::DOCUMENTED.len()
    );
    assert!(strings(&result["tool_commands"]).contains(&"bake-map"));

    // What an agent needs to write a command line without parsing help texts.
    let argument = |command: &str, name: &str| {
        let commands = result["commands"].as_array().unwrap();
        let command = commands
            .iter()
            .chain(
                commands
                    .iter()
                    .flat_map(|command| command["subcommands"].as_array().unwrap()),
            )
            .find(|known| known["name"] == command)
            .unwrap();
        command["arguments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|argument| argument["name"] == name)
            .unwrap()
            .clone()
    };
    let years = argument("run", "years");
    assert_eq!(years["value_type"], "integer");
    assert_eq!(
        years["range"],
        serde_json::json!({ "minimum": 0, "maximum": 10_000 })
    );
    assert_eq!(years["conflicts_with"], serde_json::json!(["--ticks"]));
    assert_eq!(
        argument("run", "seed")["range"]["maximum"],
        serde_json::json!(u64::MAX)
    );
    assert_eq!(
        argument("run", "from_save")["conflicts_with"],
        serde_json::json!(["--seed", "--scenario"])
    );
    assert_eq!(argument("run", "from_save")["file_access"], "read");
    assert_eq!(argument("run", "save_out")["file_access"], "write");
    assert_eq!(argument("run", "mode")["value_type"], "choice");
    assert_eq!(argument("run", "force")["value_type"], "switch");
    assert_eq!(argument("run", "settings")["value_type"], "string");
    assert_eq!(
        argument("explain", "cell")["conflicts_with"],
        serde_json::json!([
            "--expr",
            "--scope",
            "--decisions",
            "--event",
            "--actor",
            "--why",
            "--postings"
        ])
    );
    let content = argument("run", "content");
    assert_eq!(content["value_type"], "path");
    assert_eq!(content["range"], Value::Null);
    assert_eq!(argument("mcp", "work_dir")["file_access"], "read_write");
    assert_eq!(argument("report", "dir")["file_access"], "read_write");

    // `mcp` sums up a result of more than 48000 bytes, and `describe` would
    // then give a client no commands.
    let document = game(&clean(), &["capabilities", "--format", "json"]);
    assert!(
        document.stdout.len() < 48_000,
        "{} bytes",
        document.stdout.len()
    );

    let text = game(&clean(), &["capabilities"]);
    assert_eq!(text.code, 0);
    assert!(text.stdout.contains("test-rules"), "{}", text.stdout);
}

#[test]
fn schema_docs_and_rules_describe_the_game() {
    let (code, value) = json_of(&clean(), OutputCommand::Schema, &["schema", "docs"]);
    assert_eq!(code, 0, "{value}");
    let document = &value["result"]["document"];
    assert_eq!(document["content_kinds"][0]["kind"], "region");
    assert!(
        document["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|command| command["name"] == "test-rules")
    );

    let (code, value) = json_of(&scoped(), OutputCommand::Schema, &["schema", "rules"]);
    assert_eq!(code, 0, "{value}");
    let document = &value["result"]["document"];
    assert_eq!(document["scopes"][0]["name"], "region");
    let tables: Vec<&str> = document["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|table| table["name"].as_str().unwrap())
        .collect();
    assert_eq!(tables, ["ledger", "region"]);

    let text = game(&scoped(), &["schema", "rules"]);
    assert!(
        text.stdout.starts_with("# Rule vocabulary"),
        "{}",
        text.stdout
    );
    let text = game(&clean(), &["schema", "docs"]);
    assert!(text.stdout.contains("## `region`"), "{}", text.stdout);

    // The `parva` binary has no game to describe.
    for target in ["docs", "rules"] {
        let out = tool(&["schema", target, "--format", "json"]);
        let value = envelope(&out, OutputCommand::Schema);
        assert_failure(&out, &value, "usage.requires_game");
    }
}

// --- test-rules -------------------------------------------------------------------

/// A content layer with the regions of the test game and one label with rules.
fn label_layer(dir: &Path) -> PathBuf {
    let layer = dir.join("labels");
    std::fs::create_dir_all(&layer).unwrap();
    std::fs::copy(
        fixtures().join("content/regions.jsonc"),
        layer.join("regions.jsonc"),
    )
    .unwrap();
    std::fs::write(
        layer.join("labels.jsonc"),
        r#"{ "definitions": [ { "kind": "label", "id": "harvest", "data": {
            "title": "harvest.title",
            "when": { "all": [ "region.open", "region.wealth > 50" ] },
            "then": [ { "op": "add", "target": "region.wealth", "value": "0 - 10" } ]
        } } ] }"#,
    )
    .unwrap();
    layer
}

fn write_tests(dir: &Path, name: &str, tests: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!("// rule tests\n{{ \"tests\": [ {tests} ] }}\n"),
    )
    .unwrap();
    path
}

const PASSING: &str = r#"
{ "name": "rich and open", "world": { "region": { "0": { "wealth": 100, "open": true } } },
  "scopes": { "region": 0 }, "condition": "region.open and region.wealth > 50", "expect": true },
{ "name": "half", "world": { "region": { "0": { "wealth": 5 } } },
  "scopes": { "region": 0 }, "value": "region.wealth / 2", "expect": 2.5 },
{ "name": "the harvest costs ten", "world": { "region": { "0": { "wealth": 100 } } },
  "scopes": { "region": 0 },
  "effects": { "from": { "kind": "label", "id": "harvest", "field": "/then" } },
  "expect": { "writes": [ { "target": "region.wealth", "row": 0, "op": "add", "value": "-10" } ] } },
{ "name": "the trigger of content", "world": { "region": { "0": { "wealth": 100, "open": true } } },
  "scopes": { "region": 0 },
  "condition": { "from": { "kind": "label", "id": "harvest", "field": "/when" } },
  "expect": true }
"#;

#[test]
fn test_rules_runs_conditions_values_effects_and_content_rules() {
    let dir = scratch("rules_pass");
    let layer = label_layer(&dir);
    let folder = dir.join("tests");
    std::fs::create_dir_all(folder.join("nested")).unwrap();
    let tests = write_tests(&folder, "rules.jsonc", PASSING);
    write_tests(
        &folder.join("nested"),
        "more.json",
        r#"{ "name": "arithmetic", "value": "1 + 1", "expect": 2 }"#,
    );
    let run = |path: &Path| {
        json_of(
            &scoped(),
            OutputCommand::TestRules,
            &["test-rules", p(path), "--content", p(&layer)],
        )
    };
    let (code, value) = run(&tests);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["total"], 4);
    assert_eq!(value["result"]["passed"], 4);

    // A directory is searched, below it too.
    let (code, value) = run(&folder);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["total"], 5);
    // A content file is no test file.
    let (code, value) = run(&dir);
    assert_eq!(code, 3, "{value}");
    assert_eq!(value["error"]["code"], "rules.test_invalid");
}

#[test]
fn a_failing_rule_test_fails_the_command() {
    let dir = scratch("rules_fail");
    let tests = write_tests(
        &dir,
        "rules.jsonc",
        r#"
        { "name": "poor", "world": { "region": { "0": { "wealth": 1, "open": true } } },
          "scopes": { "region": 0 }, "condition": "region.wealth > 50", "expect": true },
        { "name": "no such column", "condition": "region.wheat > 1",
          "scopes": { "region": 0 }, "expect": true },
        { "name": "wrong value", "value": "1 + 1", "expect": 3 },
        { "name": "wrong writes", "world": { "region": { "0": {} } }, "scopes": { "region": 0 },
          "effects": [ { "op": "set", "target": "region.wealth", "value": "7" } ],
          "expect": {} }
        "#,
    );
    let (code, value) = json_of(
        &scoped(),
        OutputCommand::TestRules,
        &["test-rules", p(&tests)],
    );
    assert_eq!(code, 1, "{value}");
    assert_eq!(value["error"]["code"], "rules.test_failed");
    assert_eq!(value["result"]["failed"], 4);
    let message = |index: usize| {
        value["result"]["tests"][index]["message"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(message(0).contains("region.wealth > 50"), "{}", message(0));
    assert!(message(1).contains("wheat"), "{}", message(1));
    assert!(message(2).contains("expected 3, got 2"), "{}", message(2));
    assert!(
        message(3).contains("set region.wealth[0] 7"),
        "{}",
        message(3)
    );
    let text = game(&scoped(), &["test-rules", p(&tests)]);
    assert_eq!(text.code, 1);
    assert!(text.stdout.contains("FAIL"), "{}", text.stdout);
}

#[test]
fn a_test_file_that_cannot_be_used_is_refused() {
    let dir = scratch("rules_invalid");
    let cases = [
        ("syntax", "{ \"name\": }"),
        (
            "unknown_key",
            r#"{ "name": "x", "value": "1", "expect": 1, "wrld": {} }"#,
        ),
        ("no_rule", r#"{ "name": "x", "expect": 1 }"#),
        (
            "two_rules",
            r#"{ "name": "x", "value": "1", "condition": "true", "expect": 1 }"#,
        ),
        (
            "bad_row",
            r#"{ "name": "x", "value": "1", "expect": 1, "world": { "region": { "a": {} } } }"#,
        ),
        ("none", ""),
    ];
    for (name, tests) in cases {
        let path = write_tests(&dir, &format!("{name}.jsonc"), tests);
        let (code, value) = json_of(
            &scoped(),
            OutputCommand::TestRules,
            &["test-rules", p(&path)],
        );
        assert_eq!(code, 3, "{name}: {value}");
        assert_eq!(value["error"]["code"], "rules.test_invalid", "{name}");
    }
    let (_, value) = json_of(
        &scoped(),
        OutputCommand::TestRules,
        &["test-rules", p(&dir.join("absent.jsonc"))],
    );
    assert_eq!(value["error"]["code"], "io.read_failed");
}

// --- output guards and dry runs ---------------------------------------------------

#[test]
fn an_existing_output_is_replaced_only_with_force() {
    let dir = scratch("overwrite");
    let save = dir.join("run.prva");
    std::fs::write(&save, b"precious").unwrap();
    let args = ["run", "--ticks", "10", "--save-out", p(&save)];
    let (code, value) = json_of(&clean(), OutputCommand::Run, &args);
    assert_eq!(code, 2, "{value}");
    assert_eq!(value["error"]["code"], "io.would_overwrite");
    assert_eq!(value["error"]["details"]["kind"], "save");
    assert_eq!(std::fs::read(&save).unwrap(), b"precious");
    // The flag is a hint, not part of the message; text output shows both.
    let message = value["error"]["message"].as_str().unwrap();
    assert!(message.ends_with("the file exists"), "{message}");
    assert_eq!(
        value["error"]["details"]["hint"],
        "pass --force to replace it"
    );
    let text = game(&clean(), &args);
    assert_eq!(text.code, 2);
    assert!(
        text.stderr
            .contains(&format!("{message}; pass --force to replace it")),
        "{}",
        text.stderr
    );

    let mut forced = args.to_vec();
    forced.push("--force");
    let (code, value) = json_of(&clean(), OutputCommand::Run, &forced);
    assert_eq!(code, 0, "{value}");
    assert_ne!(std::fs::read(&save).unwrap(), b"precious");

    // Two outputs in one file would lose one of them.
    let both = dir.join("both");
    let (code, value) = json_of(
        &clean(),
        OutputCommand::Run,
        &[
            "run",
            "--ticks",
            "10",
            "--save-out",
            p(&both),
            "--replay-out",
            p(&both),
        ],
    );
    assert_eq!(code, 2, "{value}");
    assert_eq!(value["error"]["code"], "usage.invalid_arguments");
    assert!(!both.exists());

    // However the one file is spelled.
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    for other in [dir.join("./both"), dir.join("sub/../both")] {
        let (code, value) = json_of(
            &clean(),
            OutputCommand::Run,
            &[
                "run",
                "--ticks",
                "10",
                "--save-out",
                p(&both),
                "--replay-out",
                p(&other),
            ],
        );
        assert_eq!(code, 2, "{}: {value}", other.display());
        assert_eq!(value["error"]["code"], "usage.invalid_arguments");
        assert!(!both.exists());
    }

    let map = dir.join("map.prvm");
    std::fs::write(&map, b"old").unwrap();
    let source = tiny_map();
    let bake = ["bake-map", p(&source), "-o", p(&map), "--format", "json"];
    let out = tool(&bake);
    let value = envelope(&out, OutputCommand::BakeMap);
    assert_failure(&out, &value, "io.would_overwrite");
    assert_eq!(std::fs::read(&map).unwrap(), b"old");
    let mut forced = bake.to_vec();
    forced.push("--force");
    let out = tool(&forced);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_ne!(std::fs::read(&map).unwrap(), b"old");
}

#[test]
fn a_dry_run_writes_nothing() {
    let dir = scratch("dry_run");
    let data = dir.join("data");
    let save = dir.join("run.prva");
    let (code, value) = json_of(
        &clean(),
        OutputCommand::Run,
        &[
            "run",
            "--ticks",
            "10",
            "--data-dir",
            p(&data),
            "--save-out",
            p(&save),
            "--replay-out",
            p(&dir.join("run.prvr")),
            "--trace-out",
            p(&dir.join("run.json")),
            "--autosave",
            "--inject-fault",
            "panic@3",
            "--mode",
            "dev",
            "--dry-run",
        ],
    );
    assert_eq!(code, 0, "{value}");
    let result = &value["result"];
    assert_eq!(result["dry_run"], true);
    assert_eq!(result["ticks_run"], 0);
    assert_eq!(result["planned"]["ticks"], 10);
    assert_eq!(result["planned"]["end_tick"], 10);
    assert_eq!(result["planned"]["files"].as_array().unwrap().len(), 3);
    assert_eq!(result["files"], serde_json::json!([]));
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "nothing written"
    );

    let map = dir.join("map.prvm");
    let source = tiny_map();
    let out = tool(&[
        "bake-map",
        p(&source),
        "-o",
        p(&map),
        "--dry-run",
        "--format",
        "json",
    ]);
    let value = envelope(&out, OutputCommand::BakeMap);
    assert_eq!(out.code, 0, "{value}");
    assert_eq!(value["result"]["would_write"], p(&map));
    assert!(!map.exists());
}

// --- development flags ------------------------------------------------------------

/// The final hash of a run of 150 ticks with `extra` flags.
fn final_hash(subject: &TestGame, extra: &[&str]) -> Value {
    let mut args = vec!["run", "--ticks", "150", "--seed", SEED];
    args.extend_from_slice(extra);
    let (code, value) = json_of(subject, OutputCommand::Run, &args);
    assert_eq!(code, 0, "{extra:?}: {value}");
    value["result"]["final_hash"].clone()
}

#[test]
fn development_tools_do_not_change_the_hash() {
    let dir = scratch("dev_hashes");
    let plain = final_hash(&clean(), &[]);
    for extra in [
        &["--mode", "dev", "--shuffle-order", "7"][..],
        &["--mode", "dev", "--shuffle-order", "7:entities"],
        &["--mode", "dev", "--verify-caches"],
        &["--mode", "dev", "--watch-content"],
        &["--mode", "dev", "--set", "dev.attribution=true"],
        &["--mode", "dev", "--set", "dev.causality=1000"],
        &[
            "--autosave",
            "--set",
            "autosave.interval_ticks=30",
            "--data-dir",
            p(&dir),
        ],
    ] {
        assert_eq!(final_hash(&clean(), extra), plain, "{extra:?}");
    }
}

#[test]
fn development_flags_are_refused_in_release_mode() {
    let dir = scratch("release_mode");
    for extra in [
        &["--shuffle-order", "1"][..],
        &["--verify-caches"],
        &["--watch-content"],
        &["--inject-fault", "panic@3"],
        &["--set", "dev.shuffle=systems"],
    ] {
        let mut args = vec![
            "run",
            "--ticks",
            "10",
            "--mode",
            "release",
            "--data-dir",
            p(&dir),
        ];
        args.extend_from_slice(extra);
        let (code, value) = json_of(&clean(), OutputCommand::Run, &args);
        assert_eq!(code, 2, "{extra:?}: {value}");
        assert_eq!(value["error"]["code"], "mode.dev_only", "{extra:?}");
    }
    let (code, value) = json_of(
        &clean(),
        OutputCommand::Run,
        &["run", "--ticks", "10", "--set", "no.such_key=1"],
    );
    assert_eq!(code, 3, "{value}");
    assert_eq!(value["error"]["code"], "config.unknown_key");
}

#[test]
fn an_injected_fault_stops_the_run_and_leaves_a_crash_bundle() {
    for (kind, detail) in [("panic", "panic"), ("error", "tick_error")] {
        let dir = scratch(&format!("fault_{kind}"));
        let data = dir.join("data");
        let replay = dir.join("run.prvr");
        let fault = format!("{kind}@100");
        let (code, value) = json_of(
            &clean(),
            OutputCommand::Run,
            &[
                "run",
                "--ticks",
                "200",
                "--mode",
                "dev",
                "--data-dir",
                p(&data),
                "--replay-out",
                p(&replay),
                "--inject-fault",
                &fault,
            ],
        );
        assert_eq!(code, 1, "{kind}: {value}");
        assert_eq!(value["error"]["code"], "sim.failed");
        let details = &value["error"]["details"];
        assert_eq!(details["tick"], 100);
        assert_eq!(details["kind"], detail);
        assert_eq!(details["injected"], true);
        let bundle = PathBuf::from(details["crash_bundle"]["directory"].as_str().unwrap());
        assert!(bundle.starts_with(&data), "{}", bundle.display());
        assert!(bundle.join("replay.prvr").exists());
        // The run's own replay plays to the failure.
        let (code, value) = json_of(&clean(), OutputCommand::Replay, &["replay", p(&replay)]);
        assert_eq!(code, 0, "{value}");
        assert_eq!(value["result"]["hashes_checked"], 100);
    }
    let (code, value) = json_of(
        &clean(),
        OutputCommand::Run,
        &[
            "run",
            "--ticks",
            "10",
            "--mode",
            "dev",
            "--inject-fault",
            "panic@10",
        ],
    );
    assert_eq!(code, 2, "{value}");
    assert_eq!(value["error"]["code"], "usage.invalid_arguments");
}

#[test]
fn a_failed_run_leaves_a_crash_bundle_unless_recovery_is_off() {
    let dir = scratch("crash_bundle");
    let args = ["run", "--ticks", "100", "--data-dir", p(&dir)];
    let (_, value) = json_of(&panicky(), OutputCommand::Run, &args);
    assert_eq!(value["error"]["code"], "sim.failed");
    let bundle = value["error"]["details"]["crash_bundle"]["directory"]
        .as_str()
        .unwrap();
    let bundle_replay = Path::new(bundle).join("replay.prvr");
    // The bundle's replay reproduces the failure.
    let (code, replayed) = json_of(
        &panicky(),
        OutputCommand::Replay,
        &["replay", p(&bundle_replay)],
    );
    assert_eq!(code, 1, "{replayed}");
    assert_eq!(replayed["error"]["code"], "sim.failed");
    assert_eq!(
        replayed["error"]["details"]["tick"],
        value["error"]["details"]["tick"]
    );

    let mut off = args.to_vec();
    off.extend(["--set", "recovery.enabled=false"]);
    let (_, value) = json_of(&panicky(), OutputCommand::Run, &off);
    assert_eq!(value["error"]["details"]["crash_bundle"], Value::Null);
}

#[test]
fn a_shuffle_names_an_undeclared_event_access() {
    let dir = scratch("undeclared");
    let subject = TestGame {
        undeclared: true,
        ..TestGame::default()
    };
    // Without the shuffle it runs.
    final_hash(&subject, &[]);
    for extra in [&[][..], &["--autosave"]] {
        let mut args = vec![
            "run",
            "--ticks",
            "10",
            "--mode",
            "dev",
            "--data-dir",
            p(&dir),
            "--shuffle-order",
            "1",
        ];
        args.extend_from_slice(extra);
        let (code, value) = json_of(&subject, OutputCommand::Run, &args);
        assert_eq!(code, 1, "{extra:?}: {value}");
        assert_eq!(value["error"]["code"], "sim.undeclared_event_access");
    }
}

#[test]
fn a_wrong_cache_halts_a_verifying_run() {
    let dir = scratch("broken_cache");
    let subject = TestGame {
        broken_cache: true,
        ..TestGame::default()
    };
    final_hash(&subject, &[]);
    for extra in [&[][..], &["--autosave"]] {
        let mut args = vec![
            "run",
            "--ticks",
            "100",
            "--mode",
            "dev",
            "--data-dir",
            p(&dir),
            "--verify-caches",
        ];
        args.extend_from_slice(extra);
        let (code, value) = json_of(&subject, OutputCommand::Run, &args);
        assert_eq!(code, 1, "{extra:?}: {value}");
        assert_eq!(value["error"]["code"], "sim.cache_mismatch");
    }
}

#[test]
fn autosave_writes_numbered_saves_and_the_exit_save() {
    let dir = scratch("autosave");
    let (code, value) = json_of(
        &clean(),
        OutputCommand::Run,
        &[
            "run",
            "--ticks",
            "100",
            "--data-dir",
            p(&dir),
            "--autosave",
            "--set",
            "autosave.interval_ticks=30",
        ],
    );
    assert_eq!(code, 0, "{value}");
    let autosave = &value["result"]["autosave"];
    assert_eq!(autosave["failures"], serde_json::json!([]));
    assert!(!autosave["saves"].as_array().unwrap().is_empty(), "{value}");
    for save in autosave["saves"].as_array().unwrap() {
        assert!(Path::new(save["path"].as_str().unwrap()).exists());
    }
    assert!(Path::new(autosave["exit_save"].as_str().unwrap()).exists());
    // The log of the run is in the data directory too.
    assert!(
        std::fs::read_dir(dir.join("logs"))
            .unwrap()
            .next()
            .is_some()
    );
}

#[test]
fn autosave_lists_only_the_saves_that_are_still_there() {
    let dir = scratch("autosave_rotation");
    let (code, value) = json_of(
        &clean(),
        OutputCommand::Run,
        &[
            "run",
            "--ticks",
            "200",
            "--data-dir",
            p(&dir),
            "--autosave",
            "--set",
            "autosave.interval_ticks=1",
            "--set",
            "autosave.keep=2",
        ],
    );
    assert_eq!(code, 0, "{value}");
    let autosave = &value["result"]["autosave"];
    assert_eq!(autosave["failures"], serde_json::json!([]));
    let saves = autosave["saves"].as_array().unwrap();
    assert!((1..=2).contains(&saves.len()), "{value}");
    for save in saves {
        assert!(
            Path::new(save["path"].as_str().unwrap()).exists(),
            "{value}"
        );
    }
}

#[test]
fn an_exit_save_that_cannot_be_written_fails_the_run() {
    let dir = scratch("exit_save_blocked");
    let save = dir.join("final.prvs");
    let args = [
        "run",
        "--ticks",
        "5",
        "--data-dir",
        p(&dir),
        "--autosave",
        "--save-out",
        p(&save),
        "--force",
    ];
    let (code, value) = json_of(&clean(), OutputCommand::Run, &args);
    assert_eq!(code, 0, "{value}");
    // A directory where the file goes.
    let exit_save = PathBuf::from(value["result"]["autosave"]["exit_save"].as_str().unwrap());
    std::fs::remove_file(&exit_save).unwrap();
    std::fs::create_dir_all(exit_save.join("in-the-way")).unwrap();
    std::fs::remove_file(&save).unwrap();

    let (code, value) = json_of(&clean(), OutputCommand::Run, &args);
    assert_eq!(code, 3, "{value}");
    assert_eq!(value["error"]["code"], "io.write_failed");
    assert_eq!(value["error"]["details"]["kind"], "exit_save");
    // The other outputs are written all the same.
    assert!(save.is_file());
}

/// Runs a watching run of 300 ticks while `edit` changes the
/// content layer it watches.
fn watched_run(dir: &Path, edit: impl FnOnce(&Path) + Send) -> (Value, PathBuf) {
    let layer = dir.join("live");
    std::fs::create_dir_all(&layer).unwrap();
    std::fs::copy(
        fixtures().join("content/regions.jsonc"),
        layer.join("regions.jsonc"),
    )
    .unwrap();
    let replay = dir.join("run.prvr");
    let value = std::thread::scope(|scope| {
        scope.spawn(|| edit(&layer.join("regions.jsonc")));
        let (code, value) = json_of(
            &clean(),
            OutputCommand::Run,
            &[
                "run",
                "--ticks",
                "300",
                "--seed",
                SEED,
                "--mode",
                "dev",
                "--content",
                p(&layer),
                "--watch-content",
                "--ticks-per-second",
                "100",
                "--replay-out",
                p(&replay),
                "--save-out",
                p(&dir.join("run.prvs")),
            ],
        );
        assert_eq!(code, 0, "{value}");
        value
    });
    (value, replay)
}

#[test]
fn the_save_of_a_reloaded_run_belongs_to_the_swapped_content() {
    let dir = scratch("watch_save");
    let (value, _) = watched_run(&dir, |file| {
        std::thread::sleep(std::time::Duration::from_millis(800));
        std::fs::copy(fixtures().join("content_alt/regions.jsonc"), file).unwrap();
    });
    assert_eq!(
        value["result"]["watch"]["swaps"].as_array().unwrap().len(),
        1,
        "{value}"
    );
    let save = dir.join("run.prvs");
    let resume = |content: &Path| {
        json_of(
            &clean(),
            OutputCommand::Run,
            &[
                "run",
                "--ticks",
                "5",
                "--from-save",
                p(&save),
                "--content",
                p(content),
            ],
        )
    };
    // The layer now holds the content the run ended with.
    let (code, value) = resume(&dir.join("live"));
    assert_eq!(code, 0, "{value}");
    let (code, value) = resume(&fixtures().join("content"));
    assert_eq!(code, 5, "{value}");
    assert_eq!(value["error"]["code"], "save.identity_mismatch");
}

#[test]
fn watched_content_is_swapped_in_and_recorded() {
    let dir = scratch("watch_swap");
    let (value, replay) = watched_run(&dir, |file| {
        std::thread::sleep(std::time::Duration::from_millis(800));
        std::fs::copy(fixtures().join("content_alt/regions.jsonc"), file).unwrap();
    });
    let swaps = value["result"]["watch"]["swaps"].as_array().unwrap();
    assert_eq!(swaps.len(), 1, "{value}");
    let tick = swaps[0]["tick"].as_u64().unwrap();
    assert!(tick > 0 && tick < 300, "{value}");
    assert_eq!(value["result"]["watch"]["errors"], serde_json::json!([]));
    assert_eq!(value["result"]["commands"]["applied"], 0);

    let (code, replayed) = json_of(&clean(), OutputCommand::Replay, &["replay", p(&replay)]);
    assert_eq!(code, 0, "{replayed}");
    assert_eq!(replayed["result"]["hashes_checked"], 300);
    let recorded = parva_save::read_replay_file(&replay, &parva_save::Limits::default()).unwrap();
    assert_eq!(recorded.swaps.len(), 1);
}

#[test]
fn a_broken_content_change_keeps_the_old_content() {
    let dir = scratch("watch_broken");
    let (value, _) = watched_run(&dir, |file| {
        std::thread::sleep(std::time::Duration::from_millis(800));
        std::fs::write(file, "{ \"definitions\": [ { broken").unwrap();
    });
    let watch = &value["result"]["watch"];
    assert_eq!(watch["swaps"], serde_json::json!([]));
    let errors = watch["errors"].as_array().unwrap();
    assert!(!errors.is_empty(), "{value}");
    assert_eq!(errors[0]["code"], "swap.build_failed");
    assert!(!errors[0]["diagnostics"].as_array().unwrap().is_empty());
}

#[test]
fn a_game_that_panics_binding_watched_content_is_reported_as_such() {
    let dir = scratch("watch_bind_panic");
    let layer = dir.join("live");
    std::fs::create_dir_all(&layer).unwrap();
    let file = layer.join("regions.jsonc");
    std::fs::copy(fixtures().join("content/regions.jsonc"), &file).unwrap();
    let broken = TestGame {
        bind_panic: true,
        ..TestGame::default()
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(800));
            std::fs::copy(fixtures().join("content_alt/regions.jsonc"), &file).unwrap();
        });
        let (code, value) = json_of(
            &broken,
            OutputCommand::Run,
            &[
                "run",
                "--ticks",
                "300",
                "--mode",
                "dev",
                "--content",
                p(&layer),
                "--watch-content",
                "--ticks-per-second",
                "100",
            ],
        );
        assert_eq!(code, 1, "{value}");
        assert_eq!(value["error"]["code"], "game.panicked");
        assert_eq!(value["error"]["details"]["callback"], "bind_content");
    });
}

#[test]
fn bench_and_replay_hold_the_tick_ceiling() {
    for args in [["--ticks", "4000001"], ["--years", "10001"]] {
        let mut argv = vec!["bench"];
        argv.extend(args);
        let (code, value) = json_of(&clean(), OutputCommand::Bench, &argv);
        assert_eq!(code, 2, "{value}");
        assert_eq!(value["error"]["code"], "usage.invalid_arguments");
    }
    let dir = scratch("replay_ceiling");
    let (_, path) = run_to(&dir, "run", "50", false, true);
    let mut replay = parva_save::read_replay_file(&path, &parva_save::Limits::default()).unwrap();
    replay.end_tick = 5_000_000;
    let long = dir.join("long.prvr");
    write_replay_file(&long, &replay, &SaveOptions::default()).unwrap();
    let (code, value) = json_of(&clean(), OutputCommand::Replay, &["replay", p(&long)]);
    assert_eq!(code, 2, "{value}");
    assert_eq!(value["error"]["code"], "state.tick_out_of_range");
}

// --- validate: translations -------------------------------------------------------

#[test]
fn validate_checks_the_translations_of_the_layers() {
    let dir = scratch("translations");
    let layer = label_layer(&dir);
    let l10n = layer.join("l10n");
    std::fs::create_dir_all(l10n.join("tr")).unwrap();
    std::fs::write(
        l10n.join("en.ftl"),
        "harvest-title = Harvest\nextra = More\n",
    )
    .unwrap();
    std::fs::write(
        l10n.join("tr/main.ftl"),
        "harvest-title = Hasat\nunknown = Ne\n",
    )
    .unwrap();
    let args = ["validate", "--content", p(&layer)];
    let (code, value) = json_of(&scoped(), OutputCommand::Validate, &args);
    assert_eq!(code, 0, "{value}");
    let codes_of = |value: &Value| -> Vec<String> {
        value["result"]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|diagnostic| diagnostic["code"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        codes_of(&value),
        ["l10n.untranslated", "l10n.unknown_message"],
        "{value}"
    );

    // A text key the base locale lacks is an error on its own, and an
    // attribute does not stand in for it.
    std::fs::write(
        l10n.join("en.ftl"),
        "harvest =\n    .title = Harvest\nextra = More\n",
    )
    .unwrap();
    let (code, value) = json_of(&scoped(), OutputCommand::Validate, &args);
    assert_eq!(code, 4, "{value}");
    let missing = value["result"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|diagnostic| diagnostic["code"] == "content.missing_text_key")
        .unwrap_or_else(|| panic!("{value}"));
    assert_eq!(missing["severity"], "error", "{value}");

    // Without translations the content passes as it is.
    std::fs::rename(&l10n, dir.join("set-aside")).unwrap();
    let (code, value) = json_of(&scoped(), OutputCommand::Validate, &args);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["diagnostics"], serde_json::json!([]));
    std::fs::rename(dir.join("set-aside"), &l10n).unwrap();

    // A text key the base locale lacks, a syntax error.
    std::fs::write(l10n.join("en.ftl"), "other = Other\nbroken = {\n").unwrap();
    let (code, value) = json_of(&scoped(), OutputCommand::Validate, &args);
    assert_eq!(code, 4, "{value}");
    let found = codes_of(&value);
    assert!(
        found.contains(&"content.missing_text_key".to_owned()),
        "{value}"
    );
    assert!(found.contains(&"l10n.syntax".to_owned()), "{value}");
}

#[test]
fn validate_reports_a_translation_nested_too_deeply() {
    let dir = scratch("translations_deep");
    let layer = label_layer(&dir);
    std::fs::create_dir_all(layer.join("l10n")).unwrap();
    std::fs::write(
        layer.join("l10n/en.ftl"),
        format!("harvest-title = Harvest\nextra = {}\n", "{".repeat(20)),
    )
    .unwrap();
    let args = ["validate", "--content", p(&layer)];
    let (code, value) = json_of(&scoped(), OutputCommand::Validate, &args);
    assert_eq!(code, 4, "{value}");
    let found = value["result"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|diagnostic| diagnostic["code"] == "l10n.syntax")
        .unwrap_or_else(|| panic!("{value}"));
    assert_eq!(found["line"], 2, "{value}");
    assert!(
        found["file"].as_str().unwrap().ends_with("en.ftl"),
        "{value}"
    );
    assert!(
        found["message"].as_str().unwrap().contains("nested"),
        "{value}"
    );
}

#[test]
fn validate_reports_a_translation_past_the_placeable_ceiling() {
    let dir = scratch("translations_over");
    let layer = label_layer(&dir);
    std::fs::create_dir_all(layer.join("l10n")).unwrap();
    std::fs::write(
        layer.join("l10n/en.ftl"),
        format!(
            "harvest-title = Harvest\nx = x\nbig = {}\nextra = {{{{ big }}}}\n",
            "{x}".repeat(101)
        ),
    )
    .unwrap();
    let args = ["validate", "--content", p(&layer)];
    let (code, value) = json_of(&scoped(), OutputCommand::Validate, &args);
    assert_eq!(code, 4, "{value}");
    let found: Vec<_> = value["result"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|diagnostic| diagnostic["code"] == "l10n.syntax")
        .map(|diagnostic| (diagnostic["line"].clone(), diagnostic["message"].clone()))
        .collect();
    assert_eq!(found.len(), 2, "{value}");
    assert_eq!(found[0].0, 3, "{value}");
    assert_eq!(found[1].0, 4, "{value}");
    assert!(found[1].1.as_str().unwrap().contains("`extra`"), "{value}");
}

#[test]
fn a_layer_with_only_a_manifest_is_empty() {
    let dir = scratch("manifest_only");
    let layer = dir.join("mod");
    std::fs::create_dir_all(&layer).unwrap();
    std::fs::write(layer.join("layer.jsonc"), "{}").unwrap();
    let base = fixtures().join("content");
    let args = ["validate", "--content", p(&base), "--content", p(&layer)];
    let (code, value) = json_of(&clean(), OutputCommand::Validate, &args);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["diagnostics"][0]["code"], "layer.empty");

    // Translations are content.
    std::fs::create_dir_all(layer.join("l10n")).unwrap();
    std::fs::write(layer.join("l10n/en.ftl"), "hello = Hello\n").unwrap();
    let (code, value) = json_of(&clean(), OutputCommand::Validate, &args);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["result"]["diagnostics"], serde_json::json!([]));
}

// --- explain --actor ----------------------------------------------------------------

/// Gardeners keeping beds moist, played by `parva_ai`.
#[derive(Default)]
struct GardenGame {
    /// Every gate is shut: each watering is refused.
    shut: bool,
    /// The row function gives an order of its own besides its turn's.
    nudge: bool,
}

impl GardenGame {
    fn garden(&self) -> Garden {
        let mut garden = Garden::new(6, 12);
        garden.knobs.nudge = self.nudge;
        for bed in &mut garden.beds {
            bed.2 = self.shut;
        }
        garden
    }
}

impl Game for GardenGame {
    fn id(&self) -> &str {
        "garden-game"
    }

    fn version(&self) -> &str {
        "0.1.0"
    }

    fn content_compiler(&self) -> Result<ContentCompiler, BoxError> {
        let kinds = register_profiles(KindRegistry::new(), &garden::VOCABULARY)?;
        Ok(ContentCompiler::new(kinds, garden::schema())?)
    }

    fn default_content_layers(&self) -> Vec<ContentLayer> {
        Vec::new()
    }

    fn table_registry(&self) -> Result<TableRegistry, BoxError> {
        let mut registry = TableRegistry::new();
        registry
            .register::<garden::GardenerTable>()?
            .register::<garden::BedTable>()?
            .register::<garden::BedFrameTable>()?
            .register::<AiGoalTable>()?
            .register::<AiMemoryTable>()?;
        Ok(registry)
    }

    fn map_fingerprint(&self) -> [u8; 32] {
        [3; 32]
    }

    fn bind_content(&self, content: &ContentDb) -> Result<ContentSwap, BoxError> {
        Ok(ContentSwap::new(*content.fingerprint().as_bytes()))
    }

    fn build_sim(
        &self,
        _content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError> {
        let garden = self.garden();
        let world = match start {
            SimStart::New { .. } => garden.world(),
            SimStart::Loaded { world } => world,
        };
        Ok(garden.builder().seed(seed).build(world)?)
    }
}

const GARDEN_TICKS: u64 = 48;

/// A recorded run of the garden.
fn garden_replay(dir: &Path, shut: bool) -> PathBuf {
    let replay = dir.join("garden.prvr");
    let data = dir.join("data");
    let out = run_garden(
        shut,
        &[
            "run",
            "--data-dir",
            p(&data),
            "--ticks",
            &GARDEN_TICKS.to_string(),
            "--seed",
            SEED,
            "--replay-out",
            p(&replay),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    replay
}

fn run_garden(shut: bool, args: &[&str]) -> Out {
    run_as(&GardenGame { shut, nudge: false }, args)
}

fn run_as(game: &GardenGame, args: &[&str]) -> Out {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut argv = vec!["garden-game"];
    argv.extend_from_slice(args);
    let code = run_game(
        game,
        argv,
        &mut Io {
            out: &mut stdout,
            err: &mut stderr,
        },
    );
    Out {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    }
}

/// `explain <replay> --actor ... --format json`, checked against the schema.
fn explain_actor(replay: &Path, shut: bool, extra: &[&str]) -> (Out, Value) {
    let mut args = vec!["explain", p(replay), "--format", "json"];
    args.extend_from_slice(extra);
    let out = run_garden(shut, &args);
    let value = envelope(&out, OutputCommand::Explain);
    (out, value)
}

/// The decisions of gardener `row` at `tick`, or at the last tick it decided in.
fn decided(replay: &Path, shut: bool, row: u32, tick: Option<u64>) -> Value {
    let (actor, tick) = (row.to_string(), tick.map(|tick| tick.to_string()));
    let mut extra = vec!["--actor", actor.as_str()];
    if let Some(tick) = &tick {
        extra.extend(["--tick", tick]);
    }
    let (out, value) = explain_actor(replay, shut, &extra);
    assert_eq!(out.code, 0, "{}", out.stdout);
    value["result"]["explanation"].clone()
}

/// The first decision of a gardener the predicate takes.
fn find_decision(replay: &Path, shut: bool, wanted: impl Fn(&Value) -> bool) -> (Value, u32) {
    for tick in 1..GARDEN_TICKS - 1 {
        for row in 0..6 {
            let actor = row.to_string();
            let at = tick.to_string();
            let (out, value) = explain_actor(replay, shut, &["--actor", &actor, "--tick", &at]);
            if out.code == 0 && wanted(&value["result"]["explanation"]) {
                return (value, row);
            }
        }
    }
    panic!("no decision of the garden matches");
}

fn outcomes(explanation: &Value) -> Vec<&str> {
    let decisions = explanation["decisions"].as_array().unwrap();
    decisions
        .iter()
        .map(|decision| decision["outcome"].as_str().unwrap())
        .collect()
}

#[test]
fn explain_actor_shows_what_was_chosen_what_was_not_and_what_came_of_it() {
    let dir = scratch("explain_actor");
    let replay = garden_replay(&dir, false);
    let (value, row) = find_decision(&replay, false, |explanation| {
        explanation["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|decision| {
                let turn = &decision["turns"][0];
                turn["turn"] == "operation"
                    && !turn["chosen"].as_array().unwrap().is_empty()
                    && !turn["eliminated"].as_array().unwrap().is_empty()
            })
    });
    let explanation = &value["result"]["explanation"];
    assert_eq!(explanation["target"], "actor");
    assert_eq!(explanation["table"], "gardener");
    assert_eq!(explanation["row"], row);
    let decision = explanation["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|decision| decision["turns"][0]["turn"] == "operation")
        .unwrap();
    assert_eq!(decision["system"], "ai.operation");
    assert_eq!(decision["outcome"], "acted");

    // The score of the run, and the same one worked out again with its tree.
    let turn = &decision["turns"][0];
    let chosen = &turn["chosen"][0];
    assert_eq!(chosen["verdict"], "chosen");
    assert_eq!(chosen["name"], decision["chosen"][0]["name"]);
    assert_eq!(chosen["score"], decision["chosen"][0]["score"]);
    assert!(chosen["tree"]["value"].is_string(), "{chosen}");
    let eliminated = &turn["eliminated"][0];
    assert_ne!(eliminated["verdict"], "chosen");
    assert!(eliminated["rank"].as_u64().unwrap() >= 1);

    // The order ran at the next boundary.
    let order = &decision["orders"][0];
    assert_eq!(
        order["tick"],
        explanation["decided_tick"].as_u64().unwrap() + 1
    );
    assert_eq!(order["outcome"], "applied");
    assert_eq!(chosen["orders"][0], *order);
    snapshot("explain_actor_json", value, Some(&dir));

    // Asked without a tick, the last tick it decided in is explained.
    let last = decided(&replay, false, row, None);
    let last_tick = last["decided_tick"].as_u64().unwrap();
    assert_eq!(decided(&replay, false, row, Some(last_tick)), last);

    // The text form says the same.
    let actor = row.to_string();
    let out = run_garden(false, &["explain", p(&replay), "--actor", &actor]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(out.stdout.contains("ai."), "{}", out.stdout);
    assert!(out.stdout.contains("turn"), "{}", out.stdout);
}

#[test]
fn explain_actor_explains_a_turn_that_did_nothing_and_old_news() {
    let dir = scratch("explain_actor_nothing");
    let replay = garden_replay(&dir, false);
    let (value, _) = find_decision(&replay, false, |explanation| {
        outcomes(explanation).contains(&"nothing")
            && explanation["decisions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|decision| {
                    decision["outcome"] == "nothing" && decision["considered"].as_u64() > Some(0)
                })
    });
    let decision = value["result"]["explanation"]["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|decision| decision["outcome"] == "nothing")
        .unwrap()
        .clone();
    assert_eq!(decision["chosen"], serde_json::json!([]));
    assert_eq!(decision["orders"], serde_json::json!([]));
    let turn = &decision["turns"][0];
    assert!(!turn["eliminated"].as_array().unwrap().is_empty());

    // A gardener reads the beds of others from news that is days old.
    let (value, _) = find_decision(&replay, false, |explanation| {
        explanation.to_string().contains("\"source\":\"report\"")
    });
    let text = value.to_string();
    assert!(text.contains("\"source\":\"live\""), "{text}");
}

#[test]
fn explain_actor_says_why_an_order_was_refused() {
    let dir = scratch("explain_actor_refused");
    let replay = garden_replay(&dir, true);
    let (value, _) = find_decision(&replay, true, |explanation| {
        explanation.to_string().contains("\"outcome\":\"rejected\"")
    });
    let text = value.to_string();
    assert!(text.contains("garden.gate_shut"), "{text}");
}

/// A build with a row that fails: recorded by one that is not strict.
fn failing_rows(strict_rows: bool) -> TestGame {
    TestGame {
        bad_row: true,
        strict_rows,
        ..TestGame::default()
    }
}

#[test]
fn explain_actor_explains_a_row_that_failed() {
    let dir = scratch("explain_actor_failed");
    let replay = dir.join("bad.prvr");
    let recorded = [
        "run",
        "--ticks",
        "5",
        "--seed",
        SEED,
        "--replay-out",
        p(&replay),
    ];
    let out = game(&failing_rows(false), &recorded);
    assert_eq!(out.code, 0, "{}", out.stdout);
    // The text form of the run says so too.
    assert!(
        out.stdout.contains("row failures: bad_row: 5 row run(s)"),
        "{}",
        out.stdout
    );

    // A build that stops at a failed row still explains it.
    let strict = failing_rows(true);
    let explain = |actor: &str| {
        let args = ["explain", p(&replay), "--actor", actor, "--format", "json"];
        let out = game(&strict, &args);
        let value = envelope(&out, OutputCommand::Explain);
        assert_eq!(out.code, 0, "{}", out.stdout);
        value["result"]["explanation"]["decisions"][0].clone()
    };
    let failed = explain("1");
    assert_eq!(failed["system"], "bad_row");
    assert_eq!(failed["outcome"], "failed");
    let failure = failed["failure"].as_str().unwrap();
    assert!(failure.contains("the test game has a bad row"), "{failure}");
    let spared = explain("0");
    assert_eq!(spared["outcome"], "nothing");
    assert!(spared["failure"].is_null());

    let out = game(&strict, &["explain", p(&replay), "--actor", "1"]);
    assert!(out.stdout.contains("bad_row: failed"), "{}", out.stdout);
    assert!(out.stdout.contains("has a bad row"), "{}", out.stdout);
}

#[test]
fn explain_actor_finds_a_decision_the_ring_let_go_of() {
    let dir = scratch("explain_actor_crowd");
    let replay = dir.join("crowd.prvr");
    let crowd = TestGame {
        crowd: true,
        ..TestGame::default()
    };
    let recorded = [
        "run",
        "--ticks",
        "20",
        "--seed",
        SEED,
        "--replay-out",
        p(&replay),
    ];
    let out = game(&crowd, &recorded);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let explain = |extra: &[&str]| {
        let mut args = vec!["explain", p(&replay), "--format", "json"];
        args.extend_from_slice(extra);
        let out = game(&crowd, &args);
        let value = envelope(&out, OutputCommand::Explain);
        (out, value)
    };

    // The council decided in tick 0; the census pushed that out of the ring.
    let (out, value) = explain(&["--actor", "region=1"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let explanation = &value["result"]["explanation"];
    assert_eq!(explanation["decided_tick"], 0);
    assert_eq!(explanation["decisions"][0]["system"], "council");
    assert_eq!(explanation["decisions"][0]["outcome"], "nothing");
    // The same as asking for that tick.
    let (_, asked) = explain(&["--actor", "region=1", "--tick", "0"]);
    assert_eq!(asked["result"], value["result"]);

    for tick in ["5", "19"] {
        let (out, value) = explain(&["--actor", "region=1", "--tick", tick]);
        assert_failure(&out, &value, "state.no_decision");
        assert_eq!(
            value["error"]["details"]["decided_ticks"],
            serde_json::json!([0]),
            "tick {tick}"
        );
    }
    // Two tables have rows that decide.
    let (out, value) = explain(&["--actor", "1"]);
    assert_failure(&out, &value, "usage.invalid_arguments");
}

#[test]
fn explain_actor_shows_an_order_given_outside_the_turn() {
    let dir = scratch("explain_actor_nudge");
    let replay = dir.join("garden.prvr");
    let data = dir.join("data");
    let garden = GardenGame {
        shut: false,
        nudge: true,
    };
    let recorded = [
        "run",
        "--data-dir",
        p(&data),
        "--ticks",
        "12",
        "--seed",
        SEED,
        "--replay-out",
        p(&replay),
    ];
    let out = run_as(&garden, &recorded);
    assert_eq!(out.code, 0, "{}", out.stdout);
    // The last operation turn of gardener 0.
    let args = ["explain", p(&replay), "--actor", "0", "--format", "json"];
    let out = run_as(&garden, &args);
    let value = envelope(&out, OutputCommand::Explain);
    let decision = value["result"]["explanation"]["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|decision| decision["system"] == "ai.operation")
        .unwrap_or_else(|| panic!("{value}"))
        .clone();
    let orders = decision["orders"].as_array().unwrap();
    assert!(
        orders.iter().any(|order| order["command"] == "garden.open"),
        "{decision}"
    );
    let turns = decision["turns"].to_string();
    assert!(turns.contains("operation"), "{turns}");
    assert!(!turns.contains("garden.open"), "{turns}");

    let out = run_as(&garden, &["explain", p(&replay), "--actor", "0"]);
    assert!(out.stdout.contains("order garden.open"), "{}", out.stdout);
}

#[test]
fn explain_actor_refuses_what_it_cannot_explain() {
    let dir = scratch("explain_actor_errors");
    let replay = garden_replay(&dir, false);
    for (extra, code) in [
        (&["--actor", "bed=0"][..], "query.rejected"),
        (&["--actor", "99"], "query.rejected"),
        (&["--actor", "gardener"], "usage.invalid_arguments"),
        (&["--actor", "=1"], "usage.invalid_arguments"),
        (&["--actor", "1", "--decisions"], "usage.invalid_arguments"),
        (&["--actor", "1", "--tick", "48"], "state.tick_out_of_range"),
    ] {
        let (out, value) = explain_actor(&replay, false, extra);
        assert_failure(&out, &value, code);
    }

    // Nobody decides in tick 0: the systems start at tick 1.
    let (out, value) = explain_actor(&replay, false, &["--actor", "0", "--tick", "0"]);
    assert_failure(&out, &value, "state.no_decision");
    assert_eq!(
        value["error"]["details"]["decided_ticks"],
        serde_json::json!([])
    );

    // A save holds no history.
    let save = dir.join("garden.prvs");
    let data = dir.join("data");
    let out = run_garden(
        false,
        &[
            "run",
            "--data-dir",
            p(&data),
            "--ticks",
            "10",
            "--save-out",
            p(&save),
            "--format",
            "json",
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    for extra in [&["--actor", "1"][..], &["--actor", "1", "--tick", "4"]] {
        let (out, value) = explain_actor(&save, false, extra);
        assert_failure(&out, &value, "state.needs_replay");
    }

    // A game no system of which decides row by row has no actors.
    let (_, replay) = run_to(&dir, "plain", "10", false, true);
    let out = game(
        &clean(),
        &["explain", p(&replay), "--actor", "0", "--format", "json"],
    );
    let value = envelope(&out, OutputCommand::Explain);
    assert_failure(&out, &value, "query.rejected");
}

// --- the error stream with worker threads -------------------------------------------

/// Set in the child process of the test below.
const CHILD: &str = "PARVA_CLI_WORKER_PANIC_CHILD";

/// A row that panics on a worker thread writes nothing to the process's error
/// stream: the contract of `--format json` holds with `--threads` too. The
/// message of a panic goes to the real stream of the process, so the command
/// runs in a copy of this test binary whose streams can be read.
#[test]
fn a_row_that_panics_on_a_worker_leaves_the_error_stream_empty() {
    if std::env::var_os(CHILD).is_some() {
        let bad = TestGame {
            bad_row: true,
            ..TestGame::default()
        };
        let replay = scratch("worker_panic").join("bad.prvr");
        let failed = serde_json::json!([{ "system": "bad_row", "rows": 5 }]);
        let commands = [
            (
                vec![
                    "run",
                    "--ticks",
                    "5",
                    "--seed",
                    SEED,
                    "--replay-out",
                    p(&replay),
                ],
                OutputCommand::Run,
            ),
            (vec!["replay", p(&replay)], OutputCommand::Replay),
            (
                vec!["bench", "--ticks", "5", "--seed", SEED],
                OutputCommand::Bench,
            ),
        ];
        for (mut args, command) in commands {
            args.extend(["--threads", "4", "--format", "json"]);
            let out = game(&bad, &args);
            assert_eq!(out.code, 0, "{}", out.stdout);
            let value = envelope(&out, command);
            // The panic is not on the error stream; the result says it happened.
            assert_eq!(value["result"]["row_failures"], failed, "{args:?}");
        }
        assert_eq!(WORKER_PANICS.load(Ordering::SeqCst), 15);
        return;
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_row_that_panics_on_a_worker_leaves_the_error_stream_empty",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success(), "{stdout}");
    assert!(stdout.contains("1 passed"), "{stdout}");
    assert_eq!(String::from_utf8_lossy(&child.stderr), "");
}

// --- failed rows on the error paths -------------------------------------------------

/// Rows of `bad_row` fail every tick, and the game panics in tick 40.
fn failing_then_panicking() -> TestGame {
    TestGame {
        bad_row: true,
        panic: true,
        ..TestGame::default()
    }
}

fn bad_rows(rows: u64) -> Value {
    serde_json::json!([{ "system": "bad_row", "rows": rows }])
}

/// The failed rows of ticks `0..=PANIC_TICK`: the row system runs before the
/// system that panics.
const ROWS_AT_PANIC: u64 = PANIC_TICK + 1;

#[test]
fn a_replay_says_which_rows_failed_however_it_ends() {
    let dir = scratch("row_failures_replay");
    let replay = dir.join("bad.prvr");
    let recorded = [
        "run",
        "--ticks",
        "50",
        "--seed",
        SEED,
        "--replay-out",
        p(&replay),
    ];
    let out = game(&failing_rows(false), &recorded);
    assert_eq!(out.code, 0, "{}", out.stdout);

    let glitched = TestGame {
        bad_row: true,
        glitch: true,
        ..TestGame::default()
    };
    for (subject, code, rows) in [
        (failing_then_panicking(), "sim.failed", ROWS_AT_PANIC),
        (glitched, "replay.diverged", GLITCH_TICK + 1),
        // A strict build stops at the first failed row, and names it too.
        (failing_rows(true), "sim.failed", 1),
    ] {
        let (_, value) = json_of(&subject, OutputCommand::Replay, &["replay", p(&replay)]);
        assert_eq!(value["error"]["code"], code, "{value}");
        assert_eq!(value["result"]["row_failures"], bad_rows(rows), "{code}");
    }
    let out = game(&failing_then_panicking(), &["replay", p(&replay)]);
    assert!(
        out.stdout.contains("row failures: bad_row: 41 row run(s)"),
        "{}",
        out.stdout
    );

    // A swap that cannot be redone, at tick 30: its content is not there, or
    // the game panics binding it.
    let missing = swapped_replay_of(failing_rows(false), &scratch("row_failures_swap"), false);
    let embedded = swapped_replay_of(failing_rows(false), &scratch("row_failures_bind"), true);
    let broken = TestGame {
        bad_row: true,
        bind_panic: true,
        ..TestGame::default()
    };
    for (subject, replay, code) in [
        (failing_rows(false), &missing, "replay.swap_failed"),
        (broken, &embedded, "game.panicked"),
    ] {
        let (_, value) = json_of(&subject, OutputCommand::Replay, &["replay", p(replay)]);
        assert_eq!(value["error"]["code"], code, "{value}");
        assert_eq!(value["result"]["row_failures"], bad_rows(30), "{code}");
    }
}

#[test]
fn a_run_that_fails_says_which_rows_failed_until_then() {
    let dir = scratch("row_failures_run");
    let data = dir.join("data");
    let fails = |subject: &TestGame, extra: &[&str], code: &str| {
        let mut args = vec!["run", "--seed", SEED, "--data-dir", p(&data)];
        args.extend_from_slice(extra);
        let (_, value) = json_of(subject, OutputCommand::Run, &args);
        assert_eq!(value["error"]["code"], code, "{value}");
        assert!(value["result"].is_null(), "{value}");
        value["error"].clone()
    };
    let replay = dir.join("run.prvr");

    // A tick that panics, in the plain loop and in a host.
    let panicked = ["--ticks", "50", "--replay-out", p(&replay)];
    let hosted = ["--ticks", "50", "--autosave"];
    for extra in [&panicked[..], &hosted[..]] {
        let error = fails(&failing_then_panicking(), extra, "sim.failed");
        assert_eq!(error["details"]["row_failures"], bad_rows(ROWS_AT_PANIC));
        assert_eq!(error["details"]["kind"], "panic", "what was there stays");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains("; row runs that failed until then: 41 of `bad_row`"),
            "{message}"
        );
    }
    // The text form has the message only.
    let mut args = vec!["run", "--seed", SEED, "--data-dir", p(&data)];
    args.extend_from_slice(&hosted);
    let out = game(&failing_then_panicking(), &args);
    assert!(out.stderr.contains("41 of `bad_row`"), "{}", out.stderr);

    // A strict build fails the tick at the first failed row.
    let error = fails(&failing_rows(true), &["--ticks", "5"], "sim.failed");
    assert_eq!(error["details"]["row_failures"], bad_rows(1));

    // Failures after the last tick: a replay the run cannot give, a file that
    // cannot be written, an exit save that cannot be written.
    let bounded = TestGame {
        bad_row: true,
        bounded_log: true,
        ..TestGame::default()
    };
    let extra = ["--ticks", "10", "--replay-out", p(&replay), "--force"];
    let error = fails(&bounded, &extra, "replay.log_incomplete");
    assert_eq!(error["details"]["row_failures"], bad_rows(10));

    let taken = dir.join("taken.prvs");
    std::fs::create_dir_all(taken.join("in-the-way")).unwrap();
    let extra = ["--ticks", "5", "--save-out", p(&taken), "--force"];
    let error = fails(&failing_rows(false), &extra, "io.write_failed");
    assert_eq!(error["details"]["row_failures"], bad_rows(5));

    let args = ["run", "--ticks", "5", "--data-dir", p(&data), "--autosave"];
    let (code, value) = json_of(&failing_rows(false), OutputCommand::Run, &args);
    assert_eq!(code, 0, "{value}");
    let exit_save = PathBuf::from(value["result"]["autosave"]["exit_save"].as_str().unwrap());
    std::fs::remove_file(&exit_save).unwrap();
    std::fs::create_dir_all(exit_save.join("in-the-way")).unwrap();
    let extra = ["--ticks", "5", "--autosave"];
    let error = fails(&failing_rows(false), &extra, "io.write_failed");
    assert_eq!(error["details"]["kind"], "exit_save");
    assert_eq!(error["details"]["row_failures"], bad_rows(5));

    // With no failed row the list is empty and the message is as it was; an
    // error before the first tick says nothing about rows.
    let error = fails(&panicky(), &["--ticks", "50"], "sim.failed");
    assert_eq!(error["details"]["row_failures"], serde_json::json!([]));
    assert!(!error["message"].as_str().unwrap().contains("row runs"));
    let extra = ["--ticks", "5", "--scenario", "nowhere"];
    let error = fails(&failing_rows(false), &extra, "game.setup_failed");
    assert!(error["details"]["row_failures"].is_null(), "{error}");
}

#[test]
fn a_watching_run_that_fails_in_a_reload_says_which_rows_failed() {
    let dir = scratch("row_failures_watch");
    let layer = dir.join("live");
    std::fs::create_dir_all(&layer).unwrap();
    let file = layer.join("regions.jsonc");
    std::fs::copy(fixtures().join("content/regions.jsonc"), &file).unwrap();
    let broken = TestGame {
        bad_row: true,
        bind_panic: true,
        ..TestGame::default()
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(800));
            std::fs::copy(fixtures().join("content_alt/regions.jsonc"), &file).unwrap();
        });
        let (_, value) = json_of(
            &broken,
            OutputCommand::Run,
            &[
                "run",
                "--ticks",
                "300",
                "--mode",
                "dev",
                "--content",
                p(&layer),
                "--watch-content",
                "--ticks-per-second",
                "100",
            ],
        );
        assert_eq!(value["error"]["code"], "game.panicked", "{value}");
        let failures = &value["error"]["details"]["row_failures"];
        assert_eq!(failures[0]["system"], "bad_row", "{value}");
        assert!(failures[0]["rows"].as_u64() > Some(0), "{value}");
    });
}

#[test]
fn a_bench_that_fails_says_which_rows_failed_until_then() {
    // In the warm-up and in the timed ticks there is no result.
    for extra in [
        &["--warmup-ticks", "50", "--ticks", "1"][..],
        &["--ticks", "50"],
    ] {
        let mut args = vec!["bench", "--seed", SEED];
        args.extend_from_slice(extra);
        let (_, value) = json_of(&failing_then_panicking(), OutputCommand::Bench, &args);
        assert_eq!(value["error"]["code"], "sim.failed", "{value}");
        assert!(value["result"].is_null(), "{value}");
        assert_eq!(
            value["error"]["details"]["row_failures"],
            bad_rows(ROWS_AT_PANIC),
            "{extra:?}"
        );
    }
    // A budget that does not hold still has the measurements.
    let args = ["bench", "--ticks", "5", "--budget-p99-ns", "1"];
    let (_, value) = json_of(&failing_rows(false), OutputCommand::Bench, &args);
    assert_eq!(value["error"]["code"], "bench.budget_exceeded", "{value}");
    assert_eq!(value["result"]["row_failures"], bad_rows(5));
}
