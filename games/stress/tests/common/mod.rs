//! Shared helpers of the stress tests: maps made on the spot, scratch directories and the
//! command line run in-process.

#![allow(dead_code, missing_docs)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use parva_cli::Io;
use parva_mapbake::{bake, synth_source};
use serde_json::Value;
use stress::StressMap;

/// The seed of the maps and of the pinned run.
pub const SEED: u64 = 1;

/// The artifact of a synthetic map.
pub fn map_bytes(provinces: u32) -> Vec<u8> {
    let source = synth_source(provinces, SEED).expect("the province count is valid");
    bake(&source).expect("the synthetic map bakes").artifact
}

pub fn map(provinces: u32) -> Arc<StressMap> {
    StressMap::decode(&map_bytes(provinces)).expect("the map decodes")
}

/// A fresh directory for one test's files, apart for every test process.
pub fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("stress-scratch")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory is created");
    dir
}

/// Writes a synthetic map into `dir`.
pub fn map_file(dir: &Path, provinces: u32) -> String {
    let path = dir.join(format!("{provinces}.pmap"));
    std::fs::write(&path, map_bytes(provinces)).expect("the map is written");
    text(&path)
}

pub fn text(path: &Path) -> String {
    path.to_str().expect("a UTF-8 path").to_owned()
}

pub struct Out {
    pub code: u8,
    pub stdout: String,
    pub stderr: String,
}

/// Runs the `stress` command line in-process.
pub fn stress(args: &[&str]) -> Out {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut argv = vec!["stress"];
    argv.extend_from_slice(args);
    let code = stress::run(
        argv,
        &mut Io {
            out: &mut stdout,
            err: &mut stderr,
        },
    );
    Out {
        code,
        stdout: String::from_utf8(stdout).expect("stdout is text"),
        stderr: String::from_utf8(stderr).expect("stderr is text"),
    }
}

/// Parses the one JSON document of a `--format json` run.
pub fn document(out: &Out) -> Value {
    assert_eq!(out.stderr, "", "json mode keeps stderr empty");
    assert_eq!(
        out.stdout.lines().count(),
        1,
        "one document: {}",
        out.stdout
    );
    serde_json::from_str(&out.stdout).expect("stdout is JSON")
}

/// Runs a command that must succeed with `--format json` and returns its result.
pub fn result(args: &[&str]) -> Value {
    let mut args = args.to_vec();
    args.extend_from_slice(&["--format", "json"]);
    let out = stress(&args);
    assert_eq!(out.code, 0, "{args:?}: {}", out.stdout);
    document(&out)["result"].clone()
}

pub fn number(value: &Value, path: &str) -> u64 {
    value
        .pointer(path)
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("no number at {path} in {value}"))
}

pub fn hash(value: &Value) -> String {
    value["final_hash"].as_str().expect("a hash").to_owned()
}
