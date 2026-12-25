//! Shared helpers of the sandbox tests: content layers, simulations, the command
//! line run in-process, and scratch directories.

#![allow(dead_code, missing_docs)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use parva_cli::{Game, Io, SimStart, run_game};
use parva_content::{ContentDb, DiskSource, Vfs};
use parva_sim::{Date, Sim, Snapshot};
use sandbox::SandboxGame;
use sandbox::sim::calendar::{START_YEAR, calendar, start_day};
use sandbox::sim::setup::pack_tag;
use sandbox::sim::tables::{CountryId, CountryTable};
use serde_json::Value;

/// The seed of the golden runs.
pub const SEED: u64 = 1;

pub fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn base_layer() -> PathBuf {
    manifest_dir().join("content/base")
}

pub fn test_mod_layer() -> PathBuf {
    manifest_dir().join("content/mods/test_mod")
}

/// Compiles the content of `layers`, base first.
pub fn build_db(layers: &[PathBuf]) -> ContentDb {
    let compiler = SandboxGame.content_compiler().expect("the compiler builds");
    let mut vfs = Vfs::new();
    for layer in layers {
        let name = layer
            .file_name()
            .and_then(|name| name.to_str())
            .expect("a layer directory has a name");
        vfs.add_layer(name, DiskSource::new(layer).expect("the layer opens"))
            .expect("the layer is added");
    }
    compiler.build(&vfs).expect("the content is valid").db
}

pub fn base_db() -> ContentDb {
    build_db(&[base_layer()])
}

pub fn mod_db() -> ContentDb {
    build_db(&[base_layer(), test_mod_layer()])
}

/// A new simulation of the default scenario.
pub fn new_sim(db: &ContentDb, seed: u64) -> Sim {
    SandboxGame
        .build_sim(
            db,
            seed,
            SimStart::New {
                scenario: parva_cli::DEFAULT_SCENARIO,
            },
        )
        .expect("the simulation builds")
}

/// Ticks from the start to the first of January `years` years later.
pub fn ticks_for_years(years: i32) -> u64 {
    let day = calendar()
        .day_of(Date::new(START_YEAR + years, 1, 1))
        .expect("the date exists");
    u64::try_from(day.0 - start_day().0).expect("the date is not before the start")
}

/// The country whose content id is `tag`.
pub fn country(snapshot: &Snapshot, tag: &str) -> CountryId {
    let tag = pack_tag(tag).expect("a valid tag");
    let countries = snapshot.table::<CountryTable>().expect("the country table");
    countries
        .ids()
        .find(|id| countries.get_tag(*id) == Some(tag))
        .unwrap_or_else(|| panic!("no country with tag {tag}"))
}

pub struct Out {
    pub code: u8,
    pub stdout: String,
    pub stderr: String,
}

/// Runs the `sandbox` command line in-process.
pub fn sandbox(args: &[&str]) -> Out {
    run_on(&SandboxGame, args)
}

/// Runs the command line of `game` in-process.
pub fn run_on(game: &dyn Game, args: &[&str]) -> Out {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut argv = vec!["sandbox"];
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

/// A fresh directory for one test's files.
///
/// It lies below a directory of this process alone, so that two runs from one target directory
/// (two containers, two terminals) never remove each other's files.
pub fn scratch(name: &str) -> PathBuf {
    static OWN: OnceLock<(PathBuf, File)> = OnceLock::new();
    let (own, _lock) =
        OWN.get_or_init(|| claim(&Path::new(env!("CARGO_TARGET_TMPDIR")).join("sandbox-scratch")));
    let dir = own.join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory is created");
    dir
}

/// Claims a directory below `root` for this process and removes those of processes that are
/// over, so that runs do not pile up: a process holds the lock beside its directory for as long
/// as it lives, however it ends.
fn claim(root: &Path) -> (PathBuf, File) {
    std::fs::create_dir_all(root).expect("the scratch root is created");
    // Nobody sweeps while another process is between creating its lock and taking it.
    let guard = File::create(root.join("guard")).expect("the guard opens");
    guard.lock().expect("the guard is taken");
    for entry in std::fs::read_dir(root).expect("the scratch root is read") {
        let lock = entry.expect("an entry").path();
        if lock
            .extension()
            .is_some_and(|extension| extension == "lock")
            && File::open(&lock).is_ok_and(|file| file.try_lock().is_ok())
        {
            let _ = std::fs::remove_dir_all(lock.with_extension(""));
            let _ = std::fs::remove_file(&lock);
        }
    }
    // Process ids repeat from one container to the next: take the first name that is free.
    for n in 0.. {
        let dir = root.join(format!("{}-{n}", std::process::id()));
        let lock = File::options()
            .write(true)
            .create_new(true)
            .open(dir.with_extension("lock"));
        if let Ok(lock) = lock {
            lock.lock().expect("the lock of the new directory is taken");
            return (dir, lock);
        }
        assert!(n < 10_000, "no scratch directory below {}", root.display());
    }
    unreachable!("the loop returns or fails")
}

pub fn text(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 path")
}

/// A content layer in which a harvest failure is certain and leads to the peasants' demands.
pub fn chain_layer(name: &str) -> PathBuf {
    let dir = scratch(name);
    std::fs::write(dir.join("layer.jsonc"), r#"{ "namespace": "chain" }"#).expect("written");
    std::fs::write(
        dir.join("chain.jsonc"),
        r#"{ "definitions": [
  { "op": "patch", "kind": "event", "id": "harvest_failure",
    "patch": { "chance": "1", "trigger": "actor.treasury > -1000000",
      "immediate": [ { "op": "trigger_event", "id": "bread_riots", "delay_days": 1 } ] } },
  { "op": "patch", "kind": "event", "id": "bread_riots",
    "patch": { "immediate": [ { "op": "trigger_event", "id": "peasant_demands", "delay_days": 1 } ] } }
] }"#,
    )
    .expect("written");
    dir
}
