//! The memory gate of a soak catches a game that leaks and passes one that
//! does not.
//!
//! This file has one test on purpose: the resident set is that of the whole
//! process, so another test running beside it would be measured too.

mod common;

use std::path::{Path, PathBuf};

use parva_cli::{Io, run_game};
use serde_json::Value;

use common::*;

/// The test game keeps a few hundred bytes of logs a year, so its resident set
/// is flat; the leaking one loses 2 KiB a day, 73 MiB in 100 years.
const GATE: i64 = 8 << 20;

const EXPERIMENT: &str = r#"
{ "name": "soak", "years": 60, "sample_every_years": 2, "seeds": { "count": 2 },
  "memory": { "warmup_years": 20, "max_bytes_per_century": 8388608 } }
"#;

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("lab-soak");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(game: &TestGame, args: &[&str]) -> (u8, Value) {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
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
    (
        code,
        serde_json::from_slice(&stdout).expect("one JSON document"),
    )
}

/// Plays the soak of `game` and reports on it.
fn soak(game: &TestGame, experiment: &Path, out: &Path) -> (u8, Value) {
    let (experiment, out) = (experiment.to_str().unwrap(), out.to_str().unwrap());
    let (code, value) = run(
        game,
        &["lab", "run", experiment, "--out", out, "--sample-memory"],
    );
    assert_eq!(code, 0, "{value}");
    run(game, &["lab", "report", out])
}

#[test]
fn a_leak_fails_the_gate_and_a_game_without_one_passes() {
    let dir = scratch();
    let experiment = dir.join("soak.jsonc");
    std::fs::write(&experiment, EXPERIMENT).unwrap();
    let (clean, leaking) = (dir.join("clean"), dir.join("leaking"));
    let leaky = TestGame {
        leak: true,
        ..TestGame::default()
    };

    let (code, value) = soak(&TestGame::default(), &experiment, &clean);
    let memory = &value["result"]["memory"];
    println!("clean: {memory}");
    assert_eq!(code, 0, "{value}");
    let (leaked_code, leaked) = soak(&leaky, &experiment, &leaking);
    let leaked_memory = &leaked["result"]["memory"];
    println!("leaking: {leaked_memory}");

    // The state does not know of the leak: only the gate tells the two apart.
    assert_eq!(
        std::fs::read(clean.join("runs.jsonl")).unwrap(),
        std::fs::read(leaking.join("runs.jsonl")).unwrap()
    );
    if !cfg!(target_os = "linux") {
        assert_eq!(leaked_code, 0, "{leaked}");
        assert_eq!(memory["holds"], Value::Null);
        assert_eq!(leaked_memory["holds"], Value::Null);
        return;
    }
    assert_eq!(memory["holds"], true, "{memory}");
    assert_eq!(leaked_code, 8, "{leaked}");
    assert_eq!(leaked["error"]["code"], "lab.memory_gate_failed");
    assert_eq!(leaked_memory["holds"], false);
    let growth = |memory: &Value, field: &str| memory[field].as_i64().unwrap();
    assert!(growth(leaked_memory, "bytes_per_century") > GATE);
    // Neither the logs nor the state account for it.
    assert!(growth(leaked_memory, "log_bytes_per_century") < GATE);
    assert!(growth(leaked_memory, "state_bytes_per_century") < GATE);
}
