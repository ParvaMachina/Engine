//! `lab run`: the bytes it leaves do not depend on the number of threads or on
//! how often the work was interrupted, a bad experiment file is refused where
//! it is wrong, and a seed that fails does not stop the others.

mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};

use parva_cli::{Io, run_game};
use serde_json::{Value, json};

use common::*;

const EXPERIMENT: &str = r#"
// Comments and trailing commas are allowed.
{
  "name": "regions",
  "years": 2,
  "seeds": { "from": 5, "count": 7 },
  "sample_every_years": 1,
  "metrics": [
    { "id": "wealth-sum", "table": "region", "value": "region.wealth", "fold": "sum" },
    { "id": "wealth-min", "table": "region", "value": "region.wealth", "fold": "min" },
    { "id": "wealth-max", "table": "region", "value": "region.wealth", "fold": "max" },
    { "id": "wealth-mean", "table": "region", "value": "region.wealth + 1", "fold": "mean" },
    { "id": "open", "table": "region", "where": "region.open", "fold": "count" },
    { "id": "nobody", "table": "region", "where": "region.income > 1000", "value": "region.wealth", "fold": "max" },
  ],
  "expect": [
    { "metric": "open", "at": "end", "stat": "p95", "max": 2 },
    { "metric": "wealth-sum", "at": 1, "stat": "mean", "min": "0.5", "max": 100000 },
  ],
}
"#;

struct Out {
    code: u8,
    value: Value,
}

/// A fresh directory for one test's files.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("lab-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn experiment(dir: &Path, text: &str) -> PathBuf {
    let path = dir.join("experiment.jsonc");
    std::fs::write(&path, text).unwrap();
    path
}

fn run(game: &TestGame, args: &[&str]) -> Out {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut argv = vec!["test-game"];
    argv.extend_from_slice(args);
    argv.extend(["--format", "json"]);
    let code = run_game(
        game,
        argv,
        &mut Io {
            out: &mut stdout,
            err: &mut stderr,
        },
    );
    assert_eq!(String::from_utf8(stderr).unwrap(), "");
    Out {
        code,
        value: serde_json::from_slice(&stdout).expect("one JSON document"),
    }
}

fn lab(game: &TestGame, experiment: &Path, out: &Path, extra: &[&str]) -> Out {
    let mut args = vec!["lab", "run", p(experiment), "--out", p(out)];
    args.extend_from_slice(extra);
    run(game, &args)
}

fn ok(out: &Out) -> &Value {
    assert_eq!(out.code, 0, "{}", out.value);
    &out.value["result"]
}

fn bytes(dir: &Path) -> (Vec<u8>, Vec<u8>) {
    (
        std::fs::read(dir.join("manifest.json")).unwrap(),
        std::fs::read(dir.join("runs.jsonl")).unwrap(),
    )
}

fn rows(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("runs.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn number(value: &Value) -> i64 {
    let text = value.as_str().unwrap();
    text.split('.').next().unwrap().parse().unwrap()
}

#[test]
fn one_thread_and_four_write_the_same_bytes() {
    let dir = scratch("jobs");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let (one, four) = (dir.join("one"), dir.join("four"));

    let first = lab(&game, &file, &one, &["--jobs", "1"]);
    let result = ok(&first);
    assert_eq!(result["total"], 7);
    assert_eq!(result["done"], 7);
    assert_eq!(result["ran"], 7);
    assert_eq!(result["complete"], true);
    assert_eq!(result["failed"], 0);
    assert_eq!(first.value["command"], "lab-run");

    ok(&lab(&game, &file, &four, &["--jobs", "4"]));
    assert_eq!(bytes(&one), bytes(&four));
    assert!(one.join("timing.json").is_file());

    let rows = rows(&one);
    let seeds: Vec<u64> = rows
        .iter()
        .map(|row| row["seed"].as_u64().unwrap())
        .collect();
    assert_eq!(seeds, [5, 6, 7, 8, 9, 10, 11], "in seed order");
    let manifest: Value = serde_json::from_slice(&bytes(&one).0).unwrap();
    assert_eq!(manifest["sample_years"], json!([0, 1, 2]));
    for row in &rows {
        assert_eq!(row["ticks"], 730);
        assert_eq!(row["error"], Value::Null);
        let series = &row["series"];
        assert_eq!(series["open"], json!(["2", "2", "2"]));
        assert_eq!(series["nobody"], json!([null, null, null]));
        assert_eq!(series["wealth-sum"][0], "0");
        assert_eq!(series["wealth-mean"][0], "1");
        // The closed region earns nothing, so it is the least of every sample.
        assert_eq!(series["wealth-min"], json!(["0", "0", "0"]));
        let (north_and_south, south) = (
            number(&series["wealth-sum"][2]),
            number(&series["wealth-max"][2]),
        );
        assert!((5 * 730..=7 * 730).contains(&south), "{south}");
        assert!(north_and_south > south);
    }
    assert!(
        rows.windows(2)
            .any(|pair| pair[0]["series"] != pair[1]["series"]),
        "seeds differ"
    );
}

#[test]
fn a_row_ends_in_the_hash_of_run() {
    let dir = scratch("hash");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    ok(&lab(&game, &file, &dir.join("out"), &[]));
    let row = &rows(&dir.join("out"))[1];
    let data = dir.join("data");
    let alone = run(
        &game,
        &["run", "--data-dir", p(&data), "--seed", "6", "--years", "2"],
    );
    assert_eq!(ok(&alone)["final_hash"], row["final_hash"]);
}

#[test]
fn an_interrupted_run_is_resumed_to_the_same_bytes() {
    let dir = scratch("resume");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let (whole, pieces) = (dir.join("whole"), dir.join("pieces"));
    ok(&lab(&game, &file, &whole, &["--jobs", "2"]));

    // No time budget still plays one seed, so every call makes progress.
    for done in 1..=2 {
        let call = lab(
            &game,
            &file,
            &pieces,
            &["--jobs", "4", "--max-seconds", "0"],
        );
        let result = ok(&call);
        assert_eq!(result["ran"], 1);
        assert_eq!(result["done"], done);
        assert_eq!(result["total"], 7);
        assert_eq!(result["complete"], false);
    }
    // What a killed process leaves: a row that was being written.
    let mut runs = std::fs::OpenOptions::new()
        .append(true)
        .open(pieces.join("runs.jsonl"))
        .unwrap();
    runs.write_all(br#"{"seed":7,"ticks":73"#).unwrap();
    drop(runs);

    let rest = lab(&game, &file, &pieces, &["--jobs", "3"]);
    let result = ok(&rest);
    assert_eq!(result["ran"], 5, "only the missing seeds");
    assert_eq!(result["complete"], true);
    assert_eq!(bytes(&whole), bytes(&pieces));

    let again = lab(&game, &file, &pieces, &[]);
    assert_eq!(ok(&again)["ran"], 0);
    assert_eq!(bytes(&whole), bytes(&pieces));

    // A longer budget than the run needs changes nothing.
    let timed = dir.join("timed");
    let call = lab(&game, &file, &timed, &["--max-seconds", "3600"]);
    assert_eq!(ok(&call)["complete"], true);
    assert_eq!(bytes(&whole), bytes(&timed));
}

#[test]
fn a_directory_of_other_runs_is_not_overwritten() {
    let dir = scratch("mismatch");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let out = dir.join("out");
    ok(&lab(&game, &file, &out, &[]));
    let before = bytes(&out);

    let other = dir.join("other.jsonc");
    std::fs::write(&other, EXPERIMENT.replace("\"years\": 2", "\"years\": 1")).unwrap();
    let refused = |out_dir: &Path, experiment: &Path, extra: &[&str]| {
        let call = lab(&game, experiment, out_dir, extra);
        assert_eq!(call.code, 3, "{}", call.value);
        assert_eq!(call.value["error"]["code"], "lab.output_mismatch");
        call.value["error"]["message"].as_str().unwrap().to_owned()
    };
    let message = refused(&out, &other, &[]);
    assert!(message.contains("experiment"), "{message}");
    assert_eq!(bytes(&out), before, "nothing was touched");

    let alt = fixtures().join("content_alt");
    let message = refused(&out, &file, &["--content", p(&alt)]);
    assert!(message.contains("content_fingerprint"), "{message}");

    let forced = lab(&game, &other, &out, &["--force"]);
    assert_eq!(ok(&forced)["ran"], 7);
    assert_ne!(bytes(&out), before);

    // A row that is none of this experiment's.
    let mut runs = std::fs::OpenOptions::new()
        .append(true)
        .open(out.join("runs.jsonl"))
        .unwrap();
    runs.write_all(b"not a row\n").unwrap();
    drop(runs);
    let message = refused(&out, &other, &[]);
    assert!(message.contains("line 8"), "{message}");
    assert!(message.contains("delete that line"), "{message}");

    // Deleting the line the message names keeps the others.
    let runs = std::fs::read_to_string(out.join("runs.jsonl")).unwrap();
    std::fs::write(out.join("runs.jsonl"), runs.replace("not a row\n", "")).unwrap();
    assert_eq!(ok(&lab(&game, &other, &out, &[]))["ran"], 0);
}

/// Every file of `dir` with its bytes, links not followed.
fn contents(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let bytes = if entry.file_type().unwrap().is_file() {
                std::fs::read(entry.path()).unwrap()
            } else {
                Vec::new()
            };
            (entry.file_name().into_string().unwrap(), bytes)
        })
        .collect();
    files.sort();
    files
}

#[test]
fn a_directory_that_is_not_the_laboratorys_is_left_alone() {
    let dir = scratch("foreign");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();

    let refused = |name: &str, files: &[(&str, &str)], part: &str| {
        let out = dir.join(name);
        std::fs::create_dir_all(&out).unwrap();
        for (file, text) in files {
            std::fs::write(out.join(file), text).unwrap();
        }
        let before = contents(&out);
        for extra in [&[][..], &["--force"]] {
            let call = lab(&game, &file, &out, extra);
            assert_eq!(call.code, 3, "{name}: {}", call.value);
            let error = &call.value["error"];
            assert_eq!(error["code"], "lab.output_mismatch", "{name}");
            let message = error["message"].as_str().unwrap();
            assert!(message.contains(part), "{name}: {message}");
            assert!(message.contains("choose another directory"), "{message}");
            assert!(!message.contains("--force"), "{name}: {message}");
            assert_eq!(contents(&out), before, "{name}");
        }
    };
    refused(
        "other-manifest",
        &[
            ("manifest.json", r#"{"mine":1}"#),
            ("report.json", "{}"),
            ("series.csv", "a,b"),
        ],
        "not one of the laboratory",
    );
    refused(
        "other-format",
        &[("manifest.json", r#"{"format":"parva-save"}"#)],
        "not one of the laboratory",
    );
    refused(
        "broken-manifest",
        &[("manifest.json", "{"), ("runs.jsonl", "")],
        "not one of the laboratory",
    );
    for name in ["runs.jsonl", "timing.json", "report.json", "series.csv"] {
        refused(name, &[(name, "mine")], "but no `manifest.json`");
    }
    std::fs::create_dir_all(dir.join("directory").join("manifest.json")).unwrap();
    refused("directory", &[], "no plain file");

    // Other files do not matter, and neither does what a call that was killed
    // while it wrote the first file left.
    let out = dir.join("unrelated");
    std::fs::create_dir_all(&out).unwrap();
    for name in ["notes.txt", "manifest.json.tmp-1-0"] {
        std::fs::write(out.join(name), "{").unwrap();
    }
    ok(&lab(&game, &file, &out, &[]));

    // A laboratory's directory is cleared, with what was made from its runs.
    for name in ["report.json", "series.csv"] {
        std::fs::write(out.join(name), "old").unwrap();
    }
    assert_eq!(ok(&lab(&game, &file, &out, &["--force"]))["ran"], 7);
    assert!(!out.join("report.json").exists());
    assert!(!out.join("series.csv").exists());
    assert!(out.join("notes.txt").is_file());
}

#[cfg(unix)]
#[test]
fn a_link_is_not_read_or_written_through() {
    let dir = scratch("links");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let out = dir.join("out");
    ok(&lab(&game, &file, &out, &[]));

    let victim = dir.join("victim");
    for name in [
        "manifest.json",
        "runs.jsonl",
        "timing.json",
        "report.json",
        "series.csv",
    ] {
        let path = out.join(name);
        let held = std::fs::read(&path).ok();
        match &held {
            Some(bytes) => std::fs::write(&victim, bytes).unwrap(),
            None => std::fs::write(&victim, "mine").unwrap(),
        }
        let before = std::fs::read(&victim).unwrap();
        let _ = std::fs::remove_file(&path);
        std::os::unix::fs::symlink(&victim, &path).unwrap();
        for extra in [&[][..], &["--force"]] {
            let call = lab(&game, &file, &out, extra);
            assert_eq!(call.code, 3, "{name}: {}", call.value);
            assert_eq!(call.value["error"]["code"], "lab.output_mismatch");
            assert_eq!(std::fs::read(&victim).unwrap(), before, "{name}");
            assert!(path.symlink_metadata().unwrap().is_symlink(), "{name}");
        }
        std::fs::remove_file(&path).unwrap();
        if let Some(bytes) = held {
            std::fs::write(&path, bytes).unwrap();
        }
    }
    assert_eq!(ok(&lab(&game, &file, &out, &[]))["ran"], 0);
}

#[test]
fn expectations_change_without_playing_the_seeds_again() {
    let dir = scratch("expect");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let out = dir.join("out");
    ok(&lab(&game, &file, &out, &[]));
    let (old_manifest, runs) = bytes(&out);
    let derived = ["report.json", "series.csv"];
    for name in derived {
        std::fs::write(out.join(name), "judged").unwrap();
    }
    ok(&lab(&game, &file, &out, &[]));
    for name in derived {
        assert!(out.join(name).is_file(), "nothing changed: {name} stays");
    }

    experiment(&dir, &EXPERIMENT.replace("\"max\": 2 }", "\"max\": 3 }"));
    let call = lab(&game, &file, &out, &[]);
    assert_eq!(ok(&call)["ran"], 0);
    let (manifest, kept) = bytes(&out);
    assert_eq!(kept, runs);
    assert_ne!(manifest, old_manifest);
    let manifest: Value = serde_json::from_slice(&manifest).unwrap();
    assert_eq!(manifest["experiment"]["expect"][0]["max"], "3");
    for name in derived {
        assert!(!out.join(name).exists(), "{name} is stale");
    }
}

#[test]
fn every_limit_of_an_experiment_is_enforced() {
    let dir = scratch("limits");
    let game = TestGame::default();
    let out = dir.join("out");
    let check = |text: String, part: &str| {
        let file = experiment(&dir, &text);
        let call = lab(&game, &file, &out, &[]);
        assert_eq!(call.code, 3, "{part}: {}", call.value);
        let error = &call.value["error"];
        assert_eq!(error["code"], "lab.invalid_experiment", "{error}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(part), "{message}, not {part}");
        assert!(!out.exists(), "nothing was written");
    };
    let with = |name: &str, years: u64, count: u64, rest: &str| {
        format!(
            r#"{{ "name": "{name}", "years": {years}, "seeds": {{ "count": {count} }}{rest} }}"#
        )
    };
    let metric = |id: &str| format!(r#"{{ "id": "{id}", "table": "region", "fold": "count" }}"#);
    let metrics = |count: usize| {
        let all: Vec<String> = (0..count)
            .map(|index| metric(&format!("m{index}")))
            .collect();
        format!(r#", "metrics": [{}]"#, all.join(","))
    };
    let long = "n".repeat(65);

    let padding = format!("//{}\n", " ".repeat(1 << 20));
    check(padding + &with("x", 1, 1, ""), "larger than 1048576 bytes");
    check(with(&long, 1, 1, ""), "1 to 64 characters");
    check(with("x", 10_001, 1, ""), "from 1 to 10000");
    check(with("x", 1, 100_001, ""), "from 1 to 100000");
    check(
        with("x", 1001, 1, r#", "sample_every_years": 1"#),
        "1002 samples, more than 1001",
    );
    check(with("x", 1, 1, &metrics(65)), "more than 64 entries");
    check(
        with("x", 1, 1, &format!(r#", "metrics": [{}]"#, metric(&long))),
        "`id` must be",
    );
    let expectation = r#"{ "metric": "m0", "at": "end", "stat": "max", "max": 1 }"#;
    let expectations = vec![expectation; 257].join(",");
    check(
        with(
            "x",
            1,
            1,
            &format!(r#"{}, "expect": [{expectations}]"#, metrics(1)),
        ),
        "more than 256 entries",
    );
    let many = format!(r#", "sample_every_years": 1{}"#, metrics(2));
    check(
        with("x", 100, 100_000, &many),
        "is 20200000, more than 20000000",
    );
    check(
        r#"{ "name": "x", "years": 1, "seeds": { "from": 18446744073709551615, "count": 2 } }"#
            .to_owned(),
        "`from` must be",
    );
}

#[test]
fn a_usage_error_names_the_command_it_was_aimed_at() {
    let game = TestGame::default();
    for (args, command) in [
        (&["lab", "run", "--bogus"][..], "lab-run"),
        (&["lab", "run"][..], "lab-run"),
        (&["lab", "bogus"][..], "parse"),
        (&["run", "--bogus"][..], "run"),
    ] {
        let call = run(&game, args);
        assert_eq!(call.code, 2, "{}", call.value);
        assert_eq!(call.value["command"], command, "{args:?}");
    }
}

#[test]
fn a_bad_experiment_is_refused_where_it_is_wrong_and_writes_nothing() {
    let dir = scratch("invalid");
    let game = TestGame::default();
    let out = dir.join("out");
    let check = |text: &str, line: u64, column: u64, part: &str| {
        let file = experiment(&dir, text);
        let call = lab(&game, &file, &out, &[]);
        assert_eq!(call.code, 3, "{}", call.value);
        let error = &call.value["error"];
        assert_eq!(error["code"], "lab.invalid_experiment", "{error}");
        let message = error["message"].as_str().unwrap();
        let place = format!("{}:{line}:{column}: ", p(&file));
        assert!(message.starts_with(&place), "{message}, not {place}");
        assert!(message.contains(part), "{message}");
        assert_eq!(error["details"]["line"], line);
        assert_eq!(error["details"]["column"], column);
        assert!(!out.exists(), "nothing was written");
    };
    let metric = |fields: &str| {
        format!(
            "{{\n\"name\": \"x\", \"years\": 1, \"seeds\": {{ \"count\": 1 }},\n\"metrics\": [\n{fields}\n] }}"
        )
    };

    // The column is that of the mistake inside the string, not of the string.
    check(
        &metric(
            r#"{ "id": "a", "table": "region", "where": "region.wealht > 1", "fold": "count" }"#,
        ),
        4,
        50,
        "wealht",
    );
    // An escape before the mistake counts as the characters it is written with.
    check(
        &metric(
            "{ \"id\": \"a\", \"table\": \"region\",\n  \"value\": \"region.income\\u0020+ nope\", \"fold\": \"sum\" }",
        ),
        5,
        34,
        "nope",
    );
    check(
        &metric(r#"{ "id": "a", "table": "region", "where": "region.wealth", "fold": "count" }"#),
        4,
        43,
        "Bool",
    );
    check(
        &metric(r#"{ "id": "a", "table": "region", "value": "region.open", "fold": "max" }"#),
        4,
        43,
        "expected",
    );
    check(
        &metric(r#"{ "id": "a", "table": "nation", "fold": "count" }"#),
        4,
        23,
        "nation",
    );
    check(
        &metric(r#"{ "id": "a", "table": "region", "fold": "count", "whre": "x" }"#),
        4,
        50,
        "whre",
    );
    check(
        &metric(r#"{ "id": "a", "table": "region", "fold": "median", "value": "1" }"#),
        4,
        41,
        "fold",
    );
    check("{\n  \"name\": \"x\",\n}}", 3, 2, "");
    check(
        "{ \"name\": \"x\", \"years\": 2.5, \"seeds\": { \"count\": 1 } }",
        1,
        25,
        "years",
    );

    let missing = lab(&game, &dir.join("no.jsonc"), &out, &[]);
    assert_eq!(missing.code, 3);
    assert_eq!(missing.value["error"]["code"], "io.read_failed");
}

#[test]
fn a_failed_seed_is_a_row_and_does_not_stop_the_others() {
    let dir = scratch("failed");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame {
        panic: true,
        ..TestGame::default()
    };
    let out = dir.join("out");
    let call = lab(&game, &file, &out, &["--jobs", "3"]);
    assert_eq!(call.code, 1, "{}", call.value);
    assert_eq!(call.value["error"]["code"], "lab.seed_failed");
    let result = &call.value["result"];
    assert_eq!(result["done"], 7);
    assert_eq!(result["complete"], true);
    assert_eq!(result["failed"], 7);
    let first = &result["failures"][0];
    assert_eq!(first["seed"], 5);
    assert_eq!(first["tick"], PANIC_TICK);
    assert_eq!(first["code"], "sim.failed");
    assert_eq!(
        first["reproduce"],
        format!("test-game run --seed 5 --ticks {}", PANIC_TICK + 1)
    );
    let row = &rows(&out)[0];
    assert_eq!(row["final_hash"], Value::Null);
    assert_eq!(row["ticks"], PANIC_TICK);
    assert_eq!(row["series"]["open"], json!(["2"]));

    // A recorded failure is a result: it is not played again, and still reported.
    let again = lab(&game, &file, &out, &[]);
    assert_eq!(again.code, 1);
    assert_eq!(again.value["result"]["ran"], 0);
    assert_eq!(again.value["result"]["failed"], 7);
}

#[test]
fn commands_and_events_are_counted() {
    let dir = scratch("counts");
    let file = experiment(
        &dir,
        r#"{ "name": "counts", "years": 1, "seeds": { "count": 2 } }"#,
    );
    let asking = TestGame {
        bounded_log: true,
        ..TestGame::default()
    };
    ok(&lab(&asking, &file, &dir.join("commands"), &[]));
    let row = &rows(&dir.join("commands"))[0];
    // One gift is asked for every day and runs a tick later.
    assert_eq!(
        row["commands"],
        json!({ "test.gift": { "applied": 364, "rejected": 0 } })
    );
    assert_eq!(row["series"], json!({}));

    let planning = TestGame {
        undeclared: true,
        ..TestGame::default()
    };
    ok(&lab(&planning, &file, &dir.join("events"), &[]));
    let row = &rows(&dir.join("events"))[0];
    assert_eq!(row["events_run"], 363);
}
