//! The laboratory. `lab run`: the bytes it leaves do not depend on the number
//! of threads or on how often the work was interrupted, a bad experiment file is
//! refused where it is wrong, and a seed that fails does not stop the others.
//! `lab report` and `lab compare`: the numbers are those of the rows, a broken
//! expectation fails, and only a laboratory's directory is read or written.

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

/// The exit code, stdout and stderr of a command in text form.
fn text_of(game: &TestGame, args: &[&str]) -> (u8, String, String) {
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
    (
        code,
        String::from_utf8(stdout).unwrap(),
        String::from_utf8(stderr).unwrap(),
    )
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

/// The hint of a failed call: what to do about it, which is not part of the
/// message.
fn hint(out: &Out) -> &str {
    out.value["error"]["details"]["hint"].as_str().unwrap()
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
        let message = call.value["error"]["message"].as_str().unwrap();
        assert!(!message.contains("--force"), "{message}");
        format!("{message}; {}", hint(&call))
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
    assert!(message.contains("`lab run --force`"), "{message}");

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
            assert_eq!(hint(&call), "choose another directory", "{name}");
            assert!(!error.to_string().contains("--force"), "{name}: {error}");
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
        "memory.json",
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
    check(
        padding.clone() + &with("x", 1, 1, ""),
        "larger than 1048576 bytes",
    );
    // A file that is refused as a whole has no line and column.
    for (bytes, problem) in [
        (
            (padding + &with("x", 1, 1, "")).into_bytes(),
            "the file is larger than 1048576 bytes",
        ),
        (vec![b'{', 0xff, b'}'], "the file is not valid UTF-8"),
    ] {
        let file = dir.join("whole.jsonc");
        std::fs::write(&file, bytes).unwrap();
        let call = lab(&game, &file, &out, &[]);
        let message = failed_with(&call, 3, "lab.invalid_experiment");
        assert_eq!(message, format!("{}: {problem}", p(&file)));
        assert_eq!(call.value["error"]["details"], Value::Null);
    }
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
        (&["lab", "report"][..], "lab-report"),
        (&["lab", "compare", "one"][..], "lab-compare"),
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
    let memory = |section: &str| {
        format!(
            "{{ \"name\": \"x\", \"years\": 10, \"sample_every_years\": 2, \"seeds\": {{ \"count\": 1 }},\n\"memory\": {section} }}"
        )
    };
    check(&memory("[]"), 2, 11, "must be an object");
    check(&memory(r#"{ "warmup": 1 }"#), 2, 13, "warmup");
    check(&memory("{}"), 2, 11, "needs the key `warmup_years`");
    check(
        &memory(r#"{ "warmup_years": 11, "max_bytes_per_century": 1 }"#),
        2,
        29,
        "from 0 to 10",
    );
    check(
        &memory(r#"{ "warmup_years": 7, "max_bytes_per_century": 1 }"#),
        2,
        29,
        "the series has 2",
    );
    check(
        &memory(r#"{ "warmup_years": 6 }"#),
        2,
        11,
        "needs the key `max_bytes_per_century`",
    );
    check(
        &memory(r#"{ "warmup_years": 6, "max_bytes_per_century": -1 }"#),
        2,
        57,
        "whole number",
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

fn report(game: &TestGame, dir: &Path, extra: &[&str]) -> Out {
    let mut args = vec!["lab", "report", p(dir)];
    args.extend_from_slice(extra);
    run(game, &args)
}

fn compare(game: &TestGame, a: &Path, b: &Path, extra: &[&str]) -> Out {
    let mut args = vec!["lab", "compare", p(a), p(b)];
    args.extend_from_slice(extra);
    run(game, &args)
}

fn failed_with<'a>(out: &'a Out, exit: u8, code: &str) -> &'a str {
    assert_eq!(out.code, exit, "{}", out.value);
    assert_eq!(out.value["error"]["code"], code, "{}", out.value);
    out.value["error"]["message"].as_str().unwrap()
}

/// The values of metric `id` at sample `sample`, one per row.
fn column(rows: &[Value], id: &str, sample: usize) -> Vec<i64> {
    rows.iter()
        .map(|row| number(&row["series"][id][sample]))
        .collect()
}

/// An entry of a list, found by one of its fields.
fn entry<'a>(list: &'a Value, key: &str, wanted: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|item| item[key] == wanted)
        .unwrap_or_else(|| panic!("no {key} {wanted} in {list}"))
}

#[test]
fn a_report_is_the_distribution_of_the_runs_and_the_same_bytes_every_time() {
    let dir = scratch("report");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let (one, four) = (dir.join("one"), dir.join("four"));
    ok(&lab(&game, &file, &one, &["--jobs", "1"]));
    ok(&lab(&game, &file, &four, &["--jobs", "4"]));

    let call = report(&game, &one, &["--csv"]);
    let result = ok(&call);
    assert_eq!(call.value["command"], "lab-report");
    assert_eq!(result["total"], 7);
    assert_eq!(result["done"], 7);
    assert_eq!(result["complete"], true);
    assert_eq!(result["failed"], 0);
    assert_eq!(result["broken"], 0);
    assert_eq!(result["standard_error_points"], "18.8982");
    assert!(result["run_ms"].is_u64(), "{result}");

    // Against the rows: seven seeds, so the nearest ranks are whole rows.
    let rows = rows(&one);
    let mut wealth = column(&rows, "wealth-sum", 2);
    wealth.sort_unstable();
    let end = &entry(&result["metrics"], "id", "wealth-sum")["end"];
    assert_eq!(end["year"], 2);
    let distribution = &end["distribution"];
    assert_eq!(distribution["seeds"], 7);
    for (stat, rank) in [
        ("min", 0),
        ("p5", 0),
        ("p25", 1),
        ("p50", 3),
        ("p75", 5),
        ("p95", 6),
        ("max", 6),
    ] {
        assert_eq!(number(&distribution[stat]), wealth[rank], "{stat}");
    }
    assert_eq!(
        number(&distribution["mean"]),
        wealth.iter().sum::<i64>() / 7
    );
    let histogram: u64 = distribution["histogram"]
        .as_array()
        .unwrap()
        .iter()
        .map(|bin| bin.as_u64().unwrap())
        .sum();
    assert_eq!(histogram, 7);
    let nobody = &entry(&result["metrics"], "id", "nobody")["end"]["distribution"];
    assert_eq!(nobody["seeds"], 0);
    assert_eq!(nobody["p50"], Value::Null);
    assert_eq!(nobody["histogram"], json!([]));
    let expected = &result["expectations"];
    assert_eq!(expected[0]["metric"], "open");
    assert_eq!(expected[0]["year"], 2, "`end` is the last year");
    assert_eq!(expected[0]["value"], "2");
    assert_eq!(expected[0]["holds"], true);
    assert_eq!(expected[1]["year"], 1);

    let written: Value =
        serde_json::from_slice(&std::fs::read(one.join("report.json")).unwrap()).unwrap();
    assert_eq!(written["format"], "parva-lab-report-1");
    assert_eq!(written["expectations"], result["expectations"]);
    let samples = &entry(&written["metrics"], "id", "wealth-sum")["samples"];
    assert_eq!(samples.as_array().unwrap().len(), 3);
    assert_eq!(samples[2]["distribution"], *distribution);
    assert_eq!(samples[0]["distribution"]["max"], "0");

    let csv = std::fs::read_to_string(one.join("series.csv")).unwrap();
    let mut lines = csv.lines();
    assert_eq!(
        lines.next().unwrap(),
        "seed,year,wealth-sum,wealth-min,wealth-max,wealth-mean,open,nobody"
    );
    let first: Vec<&str> = lines.next().unwrap().split(',').collect();
    assert_eq!(first, ["5", "0", "0", "0", "0", "1", "2", ""]);
    assert_eq!(csv.lines().count(), 1 + 7 * 3);

    // The bytes depend on the runs only.
    let bytes = |dir: &Path| {
        (
            std::fs::read(dir.join("report.json")).unwrap(),
            std::fs::read(dir.join("series.csv")).unwrap(),
        )
    };
    let before = bytes(&one);
    ok(&report(&game, &four, &["--csv"]));
    assert_eq!(bytes(&four), before);
    ok(&report(&game, &one, &["--csv"]));
    assert_eq!(bytes(&one), before);

    // A `series.csv` that is not written again would be of other runs.
    let call = report(&game, &one, &[]);
    assert_eq!(ok(&call)["series"], Value::Null);
    assert!(!one.join("series.csv").exists());
}

#[test]
fn a_broken_expectation_fails_the_report_and_names_the_metric() {
    let dir = scratch("broken");
    let text = EXPERIMENT.replace("\"max\": 2 }", "\"max\": 1 }").replace(
        "\"expect\": [",
        r#""expect": [ { "metric": "nobody", "at": "end", "stat": "max", "max": 5 },"#,
    );
    let file = experiment(&dir, &text);
    let game = TestGame::default();
    let out = dir.join("out");
    ok(&lab(&game, &file, &out, &[]));

    let call = report(&game, &out, &[]);
    let message = failed_with(&call, 1, "lab.expectation_failed");
    assert!(
        message.contains("2 of 3") && message.contains("nobody max after year 2 is -"),
        "{message}"
    );
    let broken = &call.value["error"]["details"]["broken"];
    assert_eq!(broken.as_array().unwrap().len(), 2);
    assert_eq!(broken[0]["metric"], "nobody");
    assert_eq!(broken[0]["value"], Value::Null, "no value holds nothing");
    assert_eq!(broken[1]["metric"], "open");
    assert_eq!(broken[1]["value"], "2");
    assert_eq!(broken[1]["max"], "1");
    assert_eq!(call.value["result"]["broken"], 2);
    assert!(out.join("report.json").is_file(), "the report is written");

    // Other expectations need no other runs.
    experiment(&dir, EXPERIMENT);
    assert_eq!(ok(&lab(&game, &file, &out, &[]))["ran"], 0);
    assert!(!out.join("report.json").exists());
    assert_eq!(ok(&report(&game, &out, &[]))["broken"], 0);
}

#[test]
fn a_report_of_failed_and_missing_seeds_says_so() {
    let dir = scratch("report-failed");
    let file = experiment(
        &dir,
        r#"{ "name": "open", "years": 2, "sample_every_years": 1, "seeds": { "count": 3 },
  "metrics": [ { "id": "open", "table": "region", "where": "region.open", "fold": "count" } ] }"#,
    );
    let panicky = TestGame {
        panic: true,
        ..TestGame::default()
    };
    let failed = dir.join("failed");
    assert_eq!(lab(&panicky, &file, &failed, &[]).code, 1);
    let call = report(&panicky, &failed, &["--csv"]);
    let message = failed_with(&call, 1, "lab.seed_failed");
    assert!(message.contains("3 of 3"), "{message}");
    let result = &call.value["result"];
    assert_eq!(result["failed"], 3);
    assert_eq!(result["failures"][0]["seed"], 1);
    assert_eq!(result["failures"][0]["tick"], PANIC_TICK);
    assert_eq!(
        result["failures"][0]["reproduce"],
        format!("test-game run --seed 1 --ticks {}", PANIC_TICK + 1)
    );
    // Failed seeds are not part of a distribution; their series are.
    assert_eq!(result["metrics"][0]["end"]["distribution"]["seeds"], 0);
    assert_eq!(result["standard_error_points"], Value::Null);
    let csv = std::fs::read_to_string(failed.join("series.csv")).unwrap();
    assert_eq!(csv, "seed,year,open\n1,0,2\n2,0,2\n3,0,2\n");

    let game = TestGame::default();
    let partial = dir.join("partial");
    ok(&lab(&game, &file, &partial, &["--max-seconds", "0"]));
    let call = report(&game, &partial, &[]);
    let result = ok(&call);
    assert_eq!(result["done"], 1);
    assert_eq!(result["total"], 3);
    assert_eq!(result["complete"], false);
}

/// The names of the manifest's experiment a hostile edit changes, one at a time.
fn edited(manifest: &Value, pointer: &str, value: Value) -> String {
    let mut manifest = manifest.clone();
    *manifest.pointer_mut(pointer).unwrap() = value;
    manifest.to_string()
}

#[test]
fn only_a_laboratorys_directory_is_reported_on() {
    let dir = scratch("report-refused");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let out = dir.join("out");
    ok(&lab(&game, &file, &out, &[]));
    let good = dir.join("good");
    ok(&lab(&game, &file, &good, &[]));

    let refused = |directory: &Path, part: &str| {
        let before = directory.is_dir().then(|| contents(directory));
        for call in [
            report(&game, directory, &["--csv"]),
            compare(&game, directory, &good, &[]),
            compare(&game, &good, directory, &[]),
        ] {
            let message = failed_with(&call, 3, "lab.output_mismatch");
            assert!(message.contains(part), "{message}, not {part}");
            let error = &call.value["error"];
            assert!(!error.to_string().contains("--force"), "{error}");
        }
        assert_eq!(directory.is_dir().then(|| contents(directory)), before);
    };

    let missing = report(&game, &dir.join("missing"), &[]);
    failed_with(&missing, 3, "io.read_failed");
    failed_with(&report(&game, &file, &[]), 3, "io.read_failed");
    assert!(!dir.join("missing").exists());

    let empty = dir.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    refused(&empty, "no `manifest.json`");

    let manifest_path = out.join("manifest.json");
    let original = std::fs::read(&manifest_path).unwrap();
    let manifest: Value = serde_json::from_slice(&original).unwrap();
    let of_the_lab = "is not one this build reads";
    for (text, part) in [
        (r#"{"mine":1}"#.to_owned(), "is not one of the laboratory"),
        (
            edited(&manifest, "/format", json!("parva-lab-9")),
            of_the_lab,
        ),
        // What would make the report of a few rows arbitrarily large.
        (
            edited(&manifest, "/experiment/years", json!(4_000_000_000u32)),
            of_the_lab,
        ),
        (
            edited(&manifest, "/experiment/seeds/count", json!(u64::MAX)),
            of_the_lab,
        ),
        (
            edited(&manifest, "/sample_years", json!([0, 0, 0])),
            of_the_lab,
        ),
        // What would become a column of `series.csv`.
        (
            edited(&manifest, "/experiment/metrics/0/id", json!("a,b\nc")),
            of_the_lab,
        ),
        (
            edited(&manifest, "/experiment/expect/0/metric", json!("gone")),
            of_the_lab,
        ),
        (
            edited(&manifest, "/experiment/expect/0/max", json!("many")),
            of_the_lab,
        ),
        (
            edited(&manifest, "/game", json!("other")),
            "the game `other`",
        ),
    ] {
        std::fs::write(&manifest_path, text).unwrap();
        refused(&out, part);
    }
    std::fs::write(&manifest_path, &original).unwrap();

    let runs_path = out.join("runs.jsonl");
    let runs = std::fs::read_to_string(&runs_path).unwrap();
    std::fs::write(&runs_path, runs.replacen("\"2\"", "\"two\"", 1)).unwrap();
    let call = report(&game, &out, &[]);
    let message = failed_with(&call, 3, "lab.output_mismatch");
    assert!(message.contains("not a number"), "{message}");
    std::fs::write(&runs_path, &runs).unwrap();
    ok(&report(&game, &out, &[]));

    #[cfg(unix)]
    for name in ["report.json", "series.csv", "runs.jsonl"] {
        let path = out.join(name);
        let held = std::fs::read(&path).ok();
        let victim = dir.join("victim");
        std::fs::write(&victim, held.as_deref().unwrap_or(b"mine")).unwrap();
        let before = std::fs::read(&victim).unwrap();
        let _ = std::fs::remove_file(&path);
        std::os::unix::fs::symlink(&victim, &path).unwrap();
        for extra in [&[][..], &["--csv"]] {
            let call = report(&game, &out, extra);
            let message = failed_with(&call, 3, "lab.output_mismatch");
            assert!(message.contains("no plain file"), "{name}: {message}");
        }
        assert_eq!(std::fs::read(&victim).unwrap(), before, "{name}");
        assert!(path.symlink_metadata().unwrap().is_symlink(), "{name}");
        std::fs::remove_file(&path).unwrap();
        if let Some(bytes) = held {
            std::fs::write(&path, bytes).unwrap();
        }
    }
}

#[test]
fn two_directories_are_compared_seed_by_seed() {
    let dir = scratch("compare");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let (a, same) = (dir.join("a"), dir.join("same"));
    ok(&lab(&game, &file, &a, &[]));
    ok(&lab(&game, &file, &same, &["--jobs", "1"]));

    let call = compare(&game, &a, &same, &[]);
    let result = ok(&call);
    assert_eq!(call.value["command"], "lab-compare");
    assert_eq!(result["year"], 2);
    assert_eq!(result["paired"], 7);
    assert_eq!(result["only_in_a"], 0);
    assert_eq!(result["only_in_b"], 0);
    assert_eq!(result["failed_pairs"], 0);
    assert_eq!(result["same_final_hash"], 7);
    for compared in result["metrics"].as_array().unwrap() {
        assert_eq!(compared["increased"], 0, "{compared}");
        assert_eq!(compared["decreased"], 0, "{compared}");
        assert_eq!(compared["unchanged"], compared["pairs"]);
    }
    assert_eq!(entry(&result["metrics"], "id", "nobody")["pairs"], 0);
    assert_eq!(entry(&result["counters"], "id", "events_run")["pairs"], 7);

    // Seeds 8 to 14 against 5 to 11, one metric redefined, one new.
    let other = dir.join("other.jsonc");
    let text = EXPERIMENT
        .replace("\"from\": 5", "\"from\": 8")
        .replace("region.wealth + 1", "region.wealth + 2")
        .replace("\"nobody\"", "\"someone\"");
    std::fs::write(&other, text).unwrap();
    let b = dir.join("b");
    ok(&lab(&game, &other, &b, &[]));
    let call = compare(&game, &a, &b, &[]);
    let result = ok(&call);
    assert_eq!(result["paired"], 4);
    assert_eq!(result["only_in_a"], 3);
    assert_eq!(result["only_in_b"], 3);
    assert_eq!(result["same_final_hash"], 4, "the same seed ends the same");
    assert_eq!(result["redefined_metrics"], json!(["wealth-mean"]));
    assert_eq!(result["metrics_only_in_a"], json!(["nobody"]));
    assert_eq!(result["metrics_only_in_b"], json!(["someone"]));
    let wealth = entry(&result["metrics"], "id", "wealth-sum");
    assert_eq!(wealth["pairs"], 4);
    assert_eq!(wealth["unchanged"], 4);
    assert_eq!(wealth["difference"]["mean"], "0");

    // Other content: the differences are those of the same seeds' rows.
    let alt = fixtures().join("content_alt");
    let changed = dir.join("changed");
    ok(&lab(&game, &file, &changed, &["--content", p(&alt)]));
    let call = compare(&game, &a, &changed, &["--at", "1"]);
    let result = ok(&call);
    assert_eq!(result["year"], 1);
    assert_ne!(
        result["a"]["content_fingerprint"],
        result["b"]["content_fingerprint"]
    );
    let (first, second) = (rows(&a), rows(&changed));
    let (first, second) = (
        column(&first, "wealth-sum", 1),
        column(&second, "wealth-sum", 1),
    );
    let up = first.iter().zip(&second).filter(|(a, b)| b > a).count();
    let down = first.iter().zip(&second).filter(|(a, b)| b < a).count();
    let wealth = entry(&result["metrics"], "id", "wealth-sum");
    assert_eq!(wealth["increased"], up);
    assert_eq!(wealth["decreased"], down);
    assert_eq!(wealth["unchanged"], 7 - up - down);
    assert_eq!(
        number(&wealth["difference"]["max"]),
        second.iter().max().unwrap() - first.iter().max().unwrap()
    );

    // Runs of another length have no comparable totals.
    let short = dir.join("short.jsonc");
    std::fs::write(&short, EXPERIMENT.replace("\"years\": 2", "\"years\": 1")).unwrap();
    let shorter = dir.join("shorter");
    ok(&lab(&game, &short, &shorter, &[]));
    let call = compare(&game, &a, &shorter, &[]);
    let result = ok(&call);
    assert_eq!(result["year"], 1, "the last year both have");
    assert_eq!(result["same_final_hash"], Value::Null);
    assert_eq!(result["counters"], json!([]));
    let call = compare(&game, &a, &shorter, &["--at", "2"]);
    failed_with(&call, 2, "usage.invalid_arguments");

    // No seed in common: nothing to compare.
    let apart = dir.join("apart.jsonc");
    std::fs::write(&apart, EXPERIMENT.replace("\"from\": 5", "\"from\": 100")).unwrap();
    let far = dir.join("far");
    ok(&lab(&game, &apart, &far, &[]));
    let call = compare(&game, &a, &far, &[]);
    let message = failed_with(&call, 3, "lab.output_mismatch");
    assert!(message.contains("nothing to compare"), "{message}");
}

#[test]
fn a_report_of_fewer_runs_does_not_outlive_them() {
    let dir = scratch("stale");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let out = dir.join("out");
    let derived = ["report.json", "series.csv"];
    ok(&lab(&game, &file, &out, &["--max-seconds", "0"]));
    let call = report(&game, &out, &["--csv"]);
    assert_eq!(ok(&call)["done"], 1);
    for name in derived {
        assert!(out.join(name).is_file(), "{name}");
    }

    // A call that adds rows, even without completing them, removes both.
    assert_eq!(
        ok(&lab(&game, &file, &out, &["--max-seconds", "0"]))["ran"],
        1
    );
    for name in derived {
        assert!(!out.join(name).exists(), "{name} is of one run");
    }

    ok(&report(&game, &out, &["--csv"]));
    assert_eq!(ok(&lab(&game, &file, &out, &[]))["ran"], 5);
    for name in derived {
        assert!(!out.join(name).exists(), "{name} is of two runs");
    }

    // A call that plays nothing leaves them.
    ok(&report(&game, &out, &["--csv"]));
    assert_eq!(ok(&lab(&game, &file, &out, &[]))["ran"], 0);
    for name in derived {
        assert!(out.join(name).is_file(), "{name}");
    }
}

/// Changes the row of line `line` of `runs.jsonl`.
fn edit_row(dir: &Path, line: usize, change: impl FnOnce(&mut Value)) {
    let mut rows = rows(dir);
    change(&mut rows[line]);
    let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
    std::fs::write(dir.join("runs.jsonl"), text).unwrap();
}

/// Makes a row that of a seed that failed, its series kept: what leaves it out
/// is the error.
fn fail(row: &mut Value, message: &str) {
    row["final_hash"] = Value::Null;
    row["error"] = json!({ "tick": 3, "code": "sim.failed", "message": message });
}

#[test]
fn a_seed_that_failed_on_one_side_is_no_pair() {
    let dir = scratch("failed-pair");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let (clean, broken) = (dir.join("clean"), dir.join("broken"));
    ok(&lab(&game, &file, &clean, &[]));
    ok(&lab(&game, &file, &broken, &[]));
    edit_row(&broken, 1, |row| fail(row, "broke"));

    for (a, b) in [(&clean, &broken), (&broken, &clean)] {
        let call = compare(&game, a, b, &[]);
        let result = ok(&call);
        assert_eq!(result["paired"], 6);
        assert_eq!(result["failed_pairs"], 1);
        assert_eq!(result["only_in_a"], 0);
        assert_eq!(result["only_in_b"], 0);
        assert_eq!(result["same_final_hash"], 6);
        for id in ["wealth-sum", "open"] {
            assert_eq!(entry(&result["metrics"], "id", id)["pairs"], 6, "{id}");
        }
        assert_eq!(entry(&result["counters"], "id", "events_run")["pairs"], 6);
    }
    let call = compare(&game, &clean, &broken, &[]);
    assert_eq!(ok(&call)["b"]["failed"], 1);
}

#[test]
fn a_row_ends_in_a_hash_or_in_an_error() {
    let dir = scratch("row-end");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let out = dir.join("out");
    ok(&lab(&game, &file, &out, &[]));
    let runs = std::fs::read(out.join("runs.jsonl")).unwrap();
    type Change = fn(&mut Value);
    let neither: Change = |row| row["final_hash"] = Value::Null;
    let both: Change = |row| {
        row["error"] = json!({ "tick": 3, "code": "sim.failed", "message": "broke" });
    };
    for change in [neither, both] {
        edit_row(&out, 2, change);
        for call in [
            report(&game, &out, &[]),
            compare(&game, &out, &out, &[]),
            lab(&game, &file, &out, &[]),
        ] {
            let message = failed_with(&call, 3, "lab.output_mismatch");
            assert!(message.contains("line 3"), "{message}");
            assert!(!message.contains("--force"), "{message}");
            assert!(hint(&call).contains("`lab run --force`"), "{message}");
        }
        std::fs::write(out.join("runs.jsonl"), &runs).unwrap();
    }
}

#[test]
fn saturated_sums_are_marked() {
    let dir = scratch("saturated");
    // Each row fits; the sum of two does not.
    let file = experiment(
        &dir,
        r#"{ "name": "huge", "years": 1, "seeds": { "count": 2 },
  "metrics": [
    { "id": "huge", "table": "region", "value": "900000000000000", "fold": "sum" },
    { "id": "open", "table": "region", "where": "region.open", "fold": "count" }
  ] }"#,
    );
    let game = TestGame::default();
    let out = dir.join("out");
    ok(&lab(&game, &file, &out, &[]));

    let call = report(&game, &out, &[]);
    let metrics = &ok(&call)["metrics"];
    assert_eq!(entry(metrics, "id", "huge")["saturated_seeds"], 2);
    assert_eq!(entry(metrics, "id", "open")["saturated_seeds"], 0);

    let call = compare(&game, &out, &out, &[]);
    let result = ok(&call);
    assert_eq!(
        entry(&result["metrics"], "id", "huge")["saturated_pairs"],
        2
    );
    assert_eq!(
        entry(&result["metrics"], "id", "open")["saturated_pairs"],
        0
    );
    for counter in result["counters"].as_array().unwrap() {
        assert_eq!(counter["saturated_pairs"], 0, "{counter}");
    }

    // One side saturating is enough.
    edit_row(&out, 0, |row| row["saturated"] = json!([]));
    let other = dir.join("other");
    ok(&lab(&game, &file, &other, &[]));
    let call = compare(&game, &out, &other, &[]);
    assert_eq!(
        entry(&ok(&call)["metrics"], "id", "huge")["saturated_pairs"],
        2
    );

    let (_, stdout, _) = text_of(&game, &["lab", "report", p(&out)]);
    assert!(stdout.contains("(1 seed(s) saturated)"), "{stdout}");
    let (_, stdout, _) = text_of(&game, &["lab", "compare", p(&out), p(&out)]);
    assert!(stdout.contains("(1 pair(s) saturated)"), "{stdout}");
}

#[test]
fn the_text_of_a_report_says_what_it_was_judged_by() {
    let dir = scratch("report-text");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let out = dir.join("out");
    ok(&lab(&game, &file, &out, &["--max-seconds", "0"]));

    let (code, stdout, stderr) = text_of(&game, &["lab", "report", p(&out)]);
    assert_eq!((code, stderr.as_str()), (0, ""), "{stdout}");
    for line in [
        "regions: 1 of 7 seed(s) done, 0 failed; the standard error",
        "\nnot complete: judged by 1 of 7 seed(s)\n",
        "\nopen after year 2: p5 2, p50 2, p95 2, mean 2\n",
        "\n2 expectation(s), 0 broken\n",
        "\nreport in ",
    ] {
        assert!(stdout.contains(line), "{line:?} not in {stdout}");
    }

    ok(&lab(&game, &file, &out, &[]));
    experiment(&dir, &EXPERIMENT.replace("\"max\": 2 }", "\"max\": 1 }"));
    ok(&lab(&game, &file, &out, &[]));
    let (code, stdout, stderr) = text_of(&game, &["lab", "report", p(&out)]);
    assert_eq!(code, 1, "{stdout}");
    assert!(!stdout.contains("not complete"), "{stdout}");
    assert!(
        stdout.contains("\n  broken: open p95 after year 2 is 2, expected max 1\n"),
        "{stdout}"
    );
    assert!(
        stderr.starts_with("error[lab.expectation_failed]: 1 of 2"),
        "{stderr}"
    );
}

#[test]
fn the_text_of_a_comparison_names_what_was_left_out() {
    let dir = scratch("compare-text");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let whole = dir.join("whole");
    ok(&lab(&game, &file, &whole, &[]));
    let (code, stdout, stderr) = text_of(&game, &["lab", "compare", p(&whole), p(&whole)]);
    assert_eq!((code, stderr.as_str()), (0, ""), "{stdout}");
    assert!(
        stdout.contains("7 seed(s) compared after year 2, 7 end in the same world\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("\nopen: mean 2 -> 2 (0); 0 up, 0 down, 7 unchanged\n"),
        "{stdout}"
    );
    assert!(!stdout.contains("not "), "{stdout}");

    // Two of the seeds, one of them failed, and a metric of its own.
    let part = dir.join("part");
    let fewer = dir.join("fewer.jsonc");
    std::fs::write(&fewer, EXPERIMENT.replace("\"nobody\"", "\"someone\"")).unwrap();
    ok(&lab(&game, &fewer, &part, &["--max-seconds", "0"]));
    ok(&lab(&game, &fewer, &part, &["--max-seconds", "0"]));
    edit_row(&part, 1, |row| fail(row, "broke"));
    let (code, stdout, _) = text_of(&game, &["lab", "compare", p(&whole), p(&part)]);
    assert_eq!(code, 0, "{stdout}");
    for line in [
        "1 seed(s) compared",
        "\nnot compared: 5 seed(s) only in the first, 0 only in the second, 1 with a failed run\n",
        "\nthe second is not complete: 2 of 7 seed(s)\n",
        "\nnot compared, only in the first: nobody\n",
        "\nnot compared, only in the second: someone",
    ] {
        assert!(stdout.contains(line), "{line:?} not in {stdout}");
    }
    assert!(!stdout.contains("the first is not complete"), "{stdout}");
}

#[test]
fn text_of_a_directory_cannot_drive_the_terminal() {
    let dir = scratch("escapes");
    let file = experiment(&dir, EXPERIMENT);
    let game = TestGame::default();
    let out = dir.join("out");
    ok(&lab(&game, &file, &out, &[]));
    // An escape sequence and a line break in every text a directory carries.
    const HOSTILE: &str = "\u{1b}[2J\nforged";
    let manifest_path = out.join("manifest.json");
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest["experiment"]["name"] = json!(HOSTILE);
    std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    edit_row(&out, 0, |row| {
        row["commands"][HOSTILE] = json!({ "applied": 1, "rejected": 0 });
    });
    edit_row(&out, 1, |row| fail(row, HOSTILE));

    let harmless = |(code, stdout, stderr): (u8, String, String), expected: u8| {
        assert_eq!(code, expected, "{stdout}{stderr}");
        let text = stdout + &stderr;
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(!text.contains("\nforged"), "{text:?}");
        assert!(text.contains("\\u{1b}[2J\\nforged"), "{text:?}");
    };
    harmless(text_of(&game, &["lab", "report", p(&out)]), 1);
    harmless(text_of(&game, &["lab", "compare", p(&out), p(&out)]), 0);

    // JSON holds the text as it is.
    let call = report(&game, &out, &[]);
    assert_eq!(call.value["result"]["experiment"], HOSTILE);
    assert_eq!(call.value["result"]["failures"][0]["message"], HOSTILE);

    // The game's name is in the message that refuses it.
    manifest["game"] = json!(HOSTILE);
    std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    harmless(text_of(&game, &["lab", "report", p(&out)]), 3);
}

/// An experiment with a memory gate that any growth on this scale passes.
const SOAK: &str = r#"
{ "name": "soak", "years": 4, "sample_every_years": 1, "seeds": { "count": 2 },
  "metrics": [ { "id": "open", "table": "region", "where": "region.open", "fold": "count" } ],
  "memory": { "warmup_years": 1, "max_bytes_per_century": 1000000000000 } }
"#;

fn memory_log(dir: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join("memory.json")).unwrap()).unwrap()
}

fn sampled_seeds(dir: &Path) -> Vec<u64> {
    memory_log(dir)["seeds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|seed| seed["seed"].as_u64().unwrap())
        .collect()
}

#[test]
fn sampled_memory_has_a_file_of_its_own() {
    let dir = scratch("memory");
    let file = experiment(&dir, SOAK);
    let game = TestGame::default();
    let (plain, sampled) = (dir.join("plain"), dir.join("sampled"));

    let call = lab(&game, &file, &plain, &[]);
    assert_eq!(ok(&call)["memory"], Value::Null);
    let call = lab(&game, &file, &sampled, &["--sample-memory"]);
    let result = ok(&call);
    assert_eq!(result["jobs"], 1);
    assert_eq!(result["memory"], p(&sampled.join("memory.json")));
    assert_eq!(bytes(&plain), bytes(&sampled), "the runs do not know of it");

    let log = memory_log(&sampled);
    assert_eq!(log["format"], "parva-lab-memory-1");
    assert_eq!(log["supported"], cfg!(target_os = "linux"));
    assert_eq!(sampled_seeds(&sampled), [1, 2]);
    let samples = log["seeds"][0]["samples"].as_array().unwrap();
    let years: Vec<u64> = samples
        .iter()
        .map(|sample| sample["year"].as_u64().unwrap())
        .collect();
    assert_eq!(years, [0, 1, 2, 3, 4]);
    for sample in samples {
        assert!(sample["state_bytes"].as_u64().unwrap() > 0, "{sample}");
        assert_eq!(
            sample["rss_bytes"].as_u64().is_some(),
            cfg!(target_os = "linux"),
            "{sample}"
        );
    }
    assert!(samples[4]["log_bytes"].as_u64() > samples[0]["log_bytes"].as_u64());

    // The report is the same with and without samples, but for the envelope.
    let held = report(&game, &sampled, &[]);
    let memory = &ok(&held)["memory"];
    assert_eq!(memory["warmup_years"], 1);
    assert_eq!(memory["max_bytes_per_century"], 1_000_000_000_000u64);
    if cfg!(target_os = "linux") {
        assert_eq!(memory["holds"], true, "{memory}");
        assert_eq!(memory["seeds"], 2);
        assert_eq!(memory["problem"], Value::Null);
        assert!(memory["log_bytes_per_century"].as_i64().unwrap() > 0);
        assert!(memory["peak_rss_bytes"].as_u64().unwrap() > 0);
    } else {
        assert_eq!(memory["holds"], Value::Null, "{memory}");
        assert!(memory["problem"].as_str().unwrap().contains("Linux"));
    }
    let with_samples = std::fs::read(sampled.join("report.json")).unwrap();
    std::fs::remove_file(sampled.join("memory.json")).unwrap();
    let held = report(&game, &sampled, &[]);
    failed_with(&held, 8, "lab.memory_gate_failed");
    assert_eq!(
        std::fs::read(sampled.join("report.json")).unwrap(),
        with_samples
    );
}

#[test]
fn a_gate_without_samples_does_not_hold() {
    let dir = scratch("memory-gate");
    let file = experiment(&dir, SOAK);
    let game = TestGame::default();
    let out = dir.join("out");
    ok(&lab(&game, &file, &out, &[]));
    let held = report(&game, &out, &[]);
    failed_with(&held, 8, "lab.memory_gate_failed");
    let memory = &held.value["result"]["memory"];
    assert_eq!(memory["holds"], false);
    assert_eq!(memory["bytes_per_century"], Value::Null);
    // What to do is a hint, not part of the problem.
    let sample = "`lab run --force --sample-memory` samples every seed";
    assert_eq!(memory["problem"], "no memory was sampled");
    assert_eq!(memory["hint"], sample);
    assert_eq!(hint(&held), sample);
    let message = held.value["error"]["message"].as_str().unwrap();
    assert!(!message.contains("--sample-memory"), "{message}");
    assert_eq!(held.value["error"]["details"]["memory"], *memory);
    let (code, stdout, stderr) = text_of(&game, &["lab", "report", p(&out)]);
    assert_eq!(code, 8, "{stderr}");
    assert!(
        stdout.contains(&format!(
            "the gate of 1000000000000 bytes does not hold; no memory was sampled; {sample}"
        )),
        "{stdout}"
    );
    assert!(
        stderr.contains(&format!("no memory was sampled; {sample}")),
        "{stderr}"
    );

    // Nothing is played, so nothing is sampled: `--force` does it.
    let call = lab(&game, &file, &out, &["--sample-memory"]);
    assert_eq!(ok(&call)["ran"], 0);
    assert_eq!(ok(&call)["memory"], Value::Null);
    ok(&lab(&game, &file, &out, &["--sample-memory", "--force"]));
    assert_eq!(sampled_seeds(&out), [1, 2]);

    // The gate decides nothing about the rows: changing it plays no seed.
    let (_, runs) = bytes(&out);
    experiment(
        &dir,
        &SOAK.replace("\"warmup_years\": 1,", "\"warmup_years\": 2,"),
    );
    assert_eq!(ok(&lab(&game, &file, &out, &[]))["ran"], 0);
    assert_eq!(bytes(&out).1, runs);
    assert!(
        !out.join("report.json").exists(),
        "it was judged by the old one"
    );
    assert_eq!(sampled_seeds(&out), [1, 2]);

    // Without the section the samples are still reported, and nothing is judged.
    let without = SOAK.replace(
        "\"memory\": { \"warmup_years\": 1, \"max_bytes_per_century\": 1000000000000 }",
        "\"expect\": []",
    );
    experiment(&dir, &without);
    ok(&lab(&game, &file, &out, &[]));
    let held = report(&game, &out, &[]);
    let memory = &ok(&held)["memory"];
    assert_eq!(memory["warmup_years"], 1, "a quarter of the run");
    assert_eq!(memory["holds"], Value::Null);
    assert_eq!(memory["max_bytes_per_century"], Value::Null);
    if cfg!(target_os = "linux") {
        assert_eq!(memory.get("hint"), None, "nothing to add");
    }
    std::fs::remove_file(out.join("memory.json")).unwrap();
    assert_eq!(ok(&report(&game, &out, &[]))["memory"], Value::Null);
}

#[test]
fn a_seed_played_again_without_sampling_loses_its_samples() {
    let dir = scratch("memory-resume");
    let file = experiment(&dir, SOAK);
    let game = TestGame::default();
    let out = dir.join("out");
    ok(&lab(&game, &file, &out, &["--sample-memory"]));

    // The row of the second seed is deleted and played again.
    let runs = std::fs::read_to_string(out.join("runs.jsonl")).unwrap();
    let first = runs.lines().next().unwrap();
    std::fs::write(out.join("runs.jsonl"), format!("{first}\n")).unwrap();
    assert_eq!(ok(&lab(&game, &file, &out, &[]))["ran"], 1);
    assert_eq!(sampled_seeds(&out), [1]);
    if cfg!(target_os = "linux") {
        let held = report(&game, &out, &[]);
        failed_with(&held, 8, "lab.memory_gate_failed");
        let problem = held.value["result"]["memory"]["problem"].as_str().unwrap();
        assert!(problem.starts_with("1 of 2 seed(s)"), "{problem}");
        assert!(!problem.contains("--force"), "{problem}");
        let sample = "`lab run --force --sample-memory` samples every seed";
        assert_eq!(held.value["result"]["memory"]["hint"], sample);
        assert_eq!(hint(&held), sample);
        let (_, stdout, stderr) = text_of(&game, &["lab", "report", p(&out)]);
        for text in [stdout, stderr] {
            assert!(text.contains(&format!("{problem}; {sample}")), "{text}");
        }
    }

    // A file that is not the laboratory's is refused by the report and
    // replaced by the next run that plays a seed.
    std::fs::write(out.join("memory.json"), "mine").unwrap();
    failed_with(&report(&game, &out, &[]), 3, "lab.output_mismatch");
    std::fs::write(out.join("runs.jsonl"), format!("{first}\n")).unwrap();
    ok(&lab(&game, &file, &out, &["--sample-memory"]));
    assert_eq!(sampled_seeds(&out), [2]);
}

#[test]
fn a_soak_has_one_thread_and_few_samples() {
    let dir = scratch("memory-usage");
    let file = experiment(&dir, SOAK);
    let game = TestGame::default();
    let out = dir.join("out");
    let call = lab(&game, &file, &out, &["--sample-memory", "--jobs", "2"]);
    failed_with(&call, 2, "usage.invalid_arguments");
    assert!(!out.exists(), "nothing was written");

    let many = experiment(
        &dir,
        r#"{ "name": "x", "years": 1000, "sample_every_years": 1, "seeds": { "count": 100 } }"#,
    );
    let call = lab(&game, &many, &out, &["--sample-memory"]);
    failed_with(&call, 2, "usage.invalid_arguments");
    assert!(!out.exists(), "nothing was written");

    experiment(&dir, SOAK);
    ok(&lab(
        &game,
        &file,
        &out,
        &["--sample-memory", "--jobs", "1"],
    ));
}

#[test]
fn a_call_per_seed_gathers_the_samples_of_all() {
    let dir = scratch("memory-per-seed");
    let file = experiment(&dir, SOAK);
    let game = TestGame::default();
    let out = dir.join("out");
    for done in 1..=2 {
        let call = lab(
            &game,
            &file,
            &out,
            &["--sample-memory", "--max-seconds", "0"],
        );
        let result = ok(&call);
        assert_eq!(result["ran"], 1);
        assert_eq!(result["complete"], done == 2);
    }
    assert_eq!(sampled_seeds(&out), [1, 2]);
    let held = report(&game, &out, &[]);
    if cfg!(target_os = "linux") {
        assert_eq!(ok(&held)["memory"]["seeds"], 2);
        assert_eq!(ok(&held)["memory"]["holds"], true);
    }
}

/// Every column of the `engine` table, and the rates made from them.
const ENGINE: &str = r#"
{
  "name": "engine",
  "years": 1,
  "seeds": { "count": 4 },
  "metrics": [
    { "id": "decisions", "table": "engine", "value": "engine.decisions", "fold": "max" },
    { "id": "commands", "table": "engine", "value": "engine.commands", "fold": "max" },
    { "id": "rejected", "table": "engine", "value": "engine.rejected", "fold": "max" },
    { "id": "truncated", "table": "engine", "value": "engine.truncated", "fold": "max" },
    { "id": "row-errors", "table": "engine", "value": "engine.row_errors", "fold": "max" },
    { "id": "rejected-rate", "table": "engine", "where": "engine.commands > 0",
      "value": "engine.rejected * 100 / engine.commands", "fold": "max" },
    { "id": "rows", "table": "engine", "fold": "count" },
  ],
}
"#;

/// A game with a row system that cuts one row short and has one command of
/// another refused, every day, beside systems that run over no rows.
fn busy() -> TestGame {
    TestGame {
        busy: true,
        ..TestGame::default()
    }
}

#[test]
fn the_engine_table_holds_the_counters_of_the_simulation() {
    let dir = scratch("engine");
    let file = experiment(&dir, ENGINE);
    let (one, four) = (dir.join("one"), dir.join("four"));
    ok(&lab(&busy(), &file, &one, &["--jobs", "1"]));
    ok(&lab(&busy(), &file, &four, &["--jobs", "4"]));
    assert_eq!(bytes(&one), bytes(&four));
    // Three regions for 365 days; the system that runs over no rows is not a
    // decision. The command of the last day is not yet refused.
    assert_eq!(
        rows(&one)[0]["series"],
        json!({
            "decisions": ["0", "1095"],
            "commands": ["0", "365"],
            "rejected": ["0", "364"],
            "truncated": ["0", "365"],
            "row-errors": ["0", "0"],
            "rejected-rate": [null, "99.726"],
            "rows": ["1", "1"],
        })
    );

    let bad = experiment(
        &dir,
        r#"{ "name": "n", "years": 1, "seeds": { "count": 1 },
             "metrics": [ { "id": "m", "table": "engine", "value": "engine.nothing", "fold": "sum" } ] }"#,
    );
    let refused = lab(&busy(), &bad, &dir.join("bad"), &[]);
    assert_eq!(refused.value["error"]["code"], "lab.invalid_experiment");
    let unknown = experiment(
        &dir,
        r#"{ "name": "n", "years": 1, "seeds": { "count": 1 },
             "metrics": [ { "id": "m", "table": "nowhere", "fold": "count" } ] }"#,
    );
    let refused = lab(&busy(), &unknown, &dir.join("unknown"), &[]);
    let message = refused.value["error"]["message"].as_str().unwrap();
    assert!(message.ends_with("ledger, region, engine"), "{message}");
}

#[test]
fn the_lab_is_strict_whatever_the_build_is() {
    let dir = scratch("strict");
    let file = experiment(&dir, ENGINE);
    let game = TestGame {
        bad_row: true,
        strict_rows: false,
        ..TestGame::default()
    };
    let call = lab(&game, &file, &dir.join("out"), &[]);
    assert_eq!(
        call.value["error"]["code"], "lab.seed_failed",
        "{}",
        call.value
    );
    let result = &call.value["result"];
    assert_eq!(result["failed"], 4);
    assert_eq!(result["failures"][0]["tick"], 0);
    let message = result["failures"][0]["message"].as_str().unwrap();
    assert!(message.contains("bad_row"), "{message}");
}

#[test]
fn query_reads_the_engine_table_of_a_replay() {
    let dir = scratch("query-engine");
    let (replay, save) = (dir.join("run.prvr"), dir.join("run.prvs"));
    ok(&run(
        &busy(),
        &[
            "run",
            "--ticks",
            "10",
            "--replay-out",
            p(&replay),
            "--save-out",
            p(&save),
        ],
    ));
    let query = |file: &Path, extra: &[&str]| {
        let mut args = vec!["query", p(file), "--table", "engine"];
        args.extend_from_slice(extra);
        run(&busy(), &args)
    };

    let all = query(&replay, &[]);
    let result = ok(&all);
    assert_eq!(
        result["columns"],
        json!([
            "decisions",
            "commands",
            "rejected",
            "truncated",
            "row_errors"
        ])
    );
    assert_eq!(result["matched"], 1);
    let cells: Vec<u64> = result["rows"][0]["cells"]
        .as_array()
        .unwrap()
        .iter()
        .map(|cell| cell["value"].as_u64().unwrap())
        .collect();
    assert_eq!(cells, [30, 10, 9, 10, 0]);

    // At an earlier tick the counts are those up to there, and `--where` and
    // `--select` work as on any table.
    let early = query(
        &replay,
        &[
            "--tick",
            "4",
            "--select",
            "rejected",
            "--where",
            "engine.truncated == 4",
        ],
    );
    assert_eq!(
        ok(&early)["rows"][0]["cells"],
        json!([{ "kind": "unsigned", "value": 3 }])
    );
    assert_eq!(
        ok(&query(&replay, &["--where", "engine.row_errors > 0"]))["matched"],
        0
    );

    // A save holds a state and no simulation that counted anything.
    let refused = query(&save, &[]);
    assert_eq!(refused.value["error"]["code"], "state.needs_replay");
}

#[test]
fn a_games_own_engine_table_is_not_replaced_by_the_counters() {
    let dir = scratch("own-engine");
    let game = TestGame {
        own_engine: true,
        ..busy()
    };
    let file = experiment(
        &dir,
        r#"{ "name": "n", "years": 1, "seeds": { "count": 1 },
             "metrics": [ { "id": "power", "table": "engine", "value": "engine.power", "fold": "sum" } ] }"#,
    );
    ok(&lab(&game, &file, &dir.join("out"), &[]));
    assert_eq!(
        rows(&dir.join("out"))[0]["series"],
        json!({ "power": ["7", "7"] })
    );
    let counter = experiment(
        &dir,
        r#"{ "name": "n", "years": 1, "seeds": { "count": 1 },
             "metrics": [ { "id": "m", "table": "engine", "value": "engine.decisions", "fold": "sum" } ] }"#,
    );
    let refused = lab(&game, &counter, &dir.join("counter"), &[]);
    assert_eq!(refused.value["error"]["code"], "lab.invalid_experiment");

    let (replay, save) = (dir.join("run.prvr"), dir.join("run.prvs"));
    ok(&run(
        &game,
        &[
            "run",
            "--ticks",
            "3",
            "--replay-out",
            p(&replay),
            "--save-out",
            p(&save),
        ],
    ));
    // A table of the world is in a save too.
    for file in [&replay, &save] {
        let call = run(&game, &["query", p(file), "--table", "engine"]);
        assert_eq!(ok(&call)["columns"], json!(["power"]));
    }
}
