//! The command line contract: every command's `--format json` output matches a
//! snapshot and its published JSON Schema, and every failure carries a code of
//! the catalogue and a non-zero, documented exit code.
//!
//! Commands run in-process through the library entry points with in-memory
//! output, on the test game of `common`. Paths and timings are normalised
//! before a snapshot is taken: they are the only parts of an output that
//! depend on the machine.

mod common;

use std::path::{Path, PathBuf};

use parva_cli::codes::{self, CATALOGUE};
use parva_cli::{Game, Io, OutputCommand, SimStart, exit, output_schema, run_game, run_tools};
use parva_content::{DiskSource, Vfs};
use parva_save::{Replay, ReplayStart, SaveIdentity, SaveOptions, write_replay_file};
use parva_sim::Issuer;
use serde_json::Value;

use common::*;

const SEED: &str = "7";

struct Out {
    code: u8,
    stdout: String,
    stderr: String,
}

fn game(game: &TestGame, args: &[&str]) -> Out {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut argv = vec!["test-game"];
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

/// Replaces what depends on the machine: the scratch directory, the crate
/// directory, path separators and timings.
fn normalise(value: &mut Value, scratch: Option<&Path>) {
    const TIMINGS: [&str; 5] = ["total_ns", "ticks_per_second", "p50_ns", "p99_ns", "max_ns"];
    match value {
        Value::String(text) => {
            let mut result = text.replace('\\', "/");
            if let Some(scratch) = scratch {
                result = result.replace(&scratch.to_str().unwrap().replace('\\', "/"), "<tmp>");
            }
            let manifest = env!("CARGO_MANIFEST_DIR").replace('\\', "/");
            *text = result.replace(&manifest, "<crate>");
        }
        Value::Array(items) => items.iter_mut().for_each(|item| normalise(item, scratch)),
        Value::Object(map) => {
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

/// A replay with commands in its log, written the way a game would.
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

#[test]
fn a_replay_can_start_from_a_save_the_game_wrote() {
    // `run` writes a save at tick 30; a replay embedding it must resume there.
    let dir = scratch("replay_from_save");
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

    let out = game(&clean(), &["replay", p(&path), "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = envelope(&out, OutputCommand::Replay);
    assert_eq!(value["result"]["start"], "save");
    assert_eq!(value["result"]["ticks_run"], 40);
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
