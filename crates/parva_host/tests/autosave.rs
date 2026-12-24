//! Autosave with rotation, the exit save and the background save.

mod common;

use std::time::Duration;

use parva_host::{
    AutosaveConfig, Host, HostConfig, PersistError, SaveKind, SaveStall, Session, Stopwatch,
    autosave_file_name, autosave_number, exit_save_path, list_autosaves,
};
use parva_save::{Expect, Limits, load_save_file, read_save_header};
use parva_sim::Issuer;

use common::*;

const SEED: u64 = 33;

fn host(directory: &TestDir, keep: usize, interval: u64) -> Host {
    let mut host = Host::new(sim(SEED), HostConfig::default()).unwrap();
    host.set_save_context(save_context());
    host.enable_autosave(AutosaveConfig::new(directory.path(), keep, interval))
        .unwrap();
    host
}

fn run_frames(host: &mut Host, ticks: u64) {
    host.step(ticks);
    while host.has_work() {
        host.frame(Duration::ZERO);
    }
}

/// Runs `ticks` one at a time, waiting for every autosave to land, so what the
/// directory holds does not depend on how fast the writer thread is.
fn run_settled(host: &mut Host, ticks: u64) {
    for _ in 0..ticks {
        run_frames(host, 1);
        host.wait_for_saves();
    }
}

fn load(path: &std::path::Path) -> parva_save::LoadedSave {
    load_save_file(path, &registry(), &Expect::default(), &Limits::default()).unwrap()
}

#[test]
fn file_names_are_numbered_and_only_those_count() {
    assert_eq!(autosave_file_name(123), "autosave-000123.prvs");
    assert_eq!(autosave_file_name(1_234_567), "autosave-1234567.prvs");
    assert_eq!(autosave_number("autosave-000123.prvs"), Some(123));
    for other in [
        "autosave-.prvs",
        "autosave-12a.prvs",
        "autosave-000123.prvs.tmp-1-0",
        "exit.prvs",
        "autosave-000123",
    ] {
        assert_eq!(autosave_number(other), None, "{other}");
    }
}

#[test]
fn an_autosave_keeps_no_more_than_n_files_and_they_are_the_newest() {
    let dir = TestDir::new("rotation");
    let mut host = host(&dir, 3, 5);
    run_settled(&mut host, 60);

    // Twelve autosaves were written (every 5th tick from 5 to 60); three are left.
    let names = dir.names();
    assert_eq!(
        names,
        [
            "autosave-000010.prvs",
            "autosave-000011.prvs",
            "autosave-000012.prvs"
        ]
    );
    let kept = list_autosaves(dir.path());
    assert_eq!(
        kept.iter().map(|(number, _)| *number).collect::<Vec<_>>(),
        [10, 11, 12]
    );

    // The newest is the last due tick, and it loads to the hash a plain run reaches.
    let newest = load(&kept[2].1);
    assert_eq!(newest.header.tick, 60);
    assert_eq!(newest.header.world_hash, reference_hash(SEED, 60));
    assert_eq!(newest.world.hash(), newest.header.world_hash);
    let oldest = load(&kept[0].1);
    assert_eq!(oldest.header.tick, 50);
    assert_eq!(oldest.header.world_hash, reference_hash(SEED, 50));

    let outcomes = host.view().take_save_outcomes();
    assert_eq!(outcomes.len(), 12);
    assert!(
        outcomes
            .iter()
            .all(|outcome| outcome.kind == SaveKind::Autosave && outcome.result.is_ok())
    );
}

#[test]
fn numbering_goes_on_from_the_directory_across_hosts() {
    let dir = TestDir::new("numbering");
    {
        let mut first = host(&dir, 2, 1);
        run_settled(&mut first, 3);
    }
    assert_eq!(
        dir.names(),
        ["autosave-000002.prvs", "autosave-000003.prvs"]
    );
    // A second host (the game was restarted) numbers on, not from 1.
    let mut second = host(&dir, 2, 1);
    run_settled(&mut second, 1);
    assert_eq!(
        dir.names(),
        ["autosave-000003.prvs", "autosave-000004.prvs"]
    );
}

#[test]
fn a_clean_exit_writes_the_exit_save_beside_the_autosaves() {
    let dir = TestDir::new("exit");
    let mut host = host(&dir, 2, 1_000);
    run_frames(&mut host, 7);
    let path = host.write_exit_save().unwrap();
    assert_eq!(path, exit_save_path(dir.path()));
    let saved = load(&path);
    assert_eq!(saved.header.tick, 7);
    assert_eq!(saved.header.world_hash, reference_hash(SEED, 7));
    // Written again, it replaces the file.
    run_frames(&mut host, 3);
    host.write_exit_save().unwrap();
    assert_eq!(
        read_save_header(&path, &Limits::default()).unwrap().tick,
        10
    );
    assert_eq!(dir.names(), ["exit.prvs"]);
}

#[test]
fn a_session_that_exits_saves_and_one_that_stops_does_not() {
    let dir = TestDir::new("session-exit");
    let mut host = host(&dir, 2, 1_000);
    host.step(4);
    host.frame(Duration::ZERO);
    let session = Session::spawn_host(host).unwrap();
    let stopped = session.exit().unwrap();
    let path = stopped
        .exit_save
        .expect("an exit save was asked for")
        .unwrap();
    assert_eq!(load(&path).header.tick, 4);
    assert_eq!(stopped.sim.tick(), 4);

    let dir = TestDir::new("session-stop");
    let mut host = host_with_dir(&dir);
    host.step(4);
    host.frame(Duration::ZERO);
    let sim = Session::spawn_host(host).unwrap().stop().unwrap();
    assert_eq!(sim.tick(), 4);
    assert!(
        dir.names().is_empty(),
        "a plain stop (a swap) saves nothing"
    );

    // Without autosave there is nowhere to put an exit save.
    let session = Session::spawn(sim_without_saves(), HostConfig::default()).unwrap();
    let stopped = session.exit().unwrap();
    assert!(matches!(
        stopped.exit_save,
        Some(Err(PersistError::NotEnabled(_)))
    ));
}

fn host_with_dir(dir: &TestDir) -> Host {
    host(dir, 2, 1_000)
}

fn sim_without_saves() -> parva_sim::Sim {
    sim(SEED)
}

#[test]
fn a_background_save_carries_the_state_it_was_taken_at_while_the_simulation_runs_on() {
    let dir = TestDir::new("background");
    let mut host = host(&dir, 2, 10_000);
    let stall = SaveStall::new();
    host.stall_saves(stall.clone());
    run_frames(&mut host, 6);

    let path = dir.path().join("by-hand.prvs");
    host.save_in_background(&path).unwrap();
    assert!(host.is_saving());
    // One at a time: a second request, by hand or due, is turned away.
    assert!(matches!(
        host.save_in_background(dir.path().join("second.prvs")),
        Err(PersistError::InProgress)
    ));

    // The save is held back; the simulation does not wait for it.
    let before = host.view().latest().tick;
    run_frames(&mut host, 25);
    assert_eq!(host.view().latest().tick, before + 25);
    assert!(!path.exists(), "the file is not written yet");
    assert!(host.is_saving());

    stall.release();
    host.wait_for_saves();
    assert!(!host.is_saving());
    let saved = load(&path);
    assert_eq!(saved.header.tick, 6, "the tick of the moment it was taken");
    assert_eq!(saved.header.world_hash, reference_hash(SEED, 6));
    assert_eq!(saved.world.hash(), reference_hash(SEED, 6));
    assert!(host.sim().tick() >= 31, "the simulation went on");

    let outcomes = host.view().take_save_outcomes();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].tick, 6);
    assert_eq!(outcomes[0].world_hash, reference_hash(SEED, 6));
    assert_eq!(outcomes[0].kind, SaveKind::Manual);
    assert!(outcomes[0].result.is_ok());
    // And a new one can start again.
    host.save_in_background(dir.path().join("third.prvs"))
        .unwrap();
    host.wait_for_saves();
    assert!(dir.path().join("third.prvs").is_file());
}

#[test]
fn an_autosave_that_finds_the_writer_busy_waits_for_the_next_frame() {
    let dir = TestDir::new("busy");
    let mut host = host(&dir, 5, 1);
    let stall = SaveStall::new();
    host.stall_saves(stall.clone());
    // The first autosave is held; the ones due while it is held are not lost, they
    // wait, and exactly one more is started once the writer is free.
    run_frames(&mut host, 1);
    run_frames(&mut host, 5);
    assert!(host.is_saving());
    stall.release();
    host.wait_for_saves();
    assert_eq!(dir.names(), ["autosave-000001.prvs"]);
    run_frames(&mut host, 1);
    host.wait_for_saves();
    assert_eq!(
        dir.names(),
        ["autosave-000001.prvs", "autosave-000002.prvs"]
    );
    assert_eq!(
        load(&dir.path().join("autosave-000002.prvs")).header.tick,
        7
    );
}

#[test]
fn a_save_after_commands_has_the_marks_that_keep_them_from_applying_twice() {
    let dir = TestDir::new("marks");
    let mut host = host(&dir, 2, 10_000);
    host.view()
        .submit(
            Issuer(4),
            9,
            Grant {
                region: 0,
                amount: 3,
            },
        )
        .unwrap();
    run_frames(&mut host, 2);
    let path = dir.path().join("marks.prvs");
    host.save_in_background(&path).unwrap();
    host.wait_for_saves();
    let saved = load(&path);
    assert_eq!(saved.resume.seed, SEED);
    assert_eq!(saved.resume.applied_seqs, [(Issuer(4), 9)]);
}

#[test]
fn a_session_saves_in_the_background_on_request() {
    let dir = TestDir::new("session-bg");
    let mut host = Host::new(sim(SEED), HostConfig::default()).unwrap();
    host.set_save_context(save_context());
    let session = Session::spawn_host(host).unwrap();
    session.step(5).unwrap();
    let started = Stopwatch::start();
    while session.latest().tick < 5 {
        assert!(started.elapsed() < Duration::from_secs(30), "no ticks");
        std::thread::sleep(Duration::from_millis(2));
    }
    let path = dir.path().join("asked.prvs");
    session.save_in_background(&path).unwrap();
    let outcomes = loop {
        let outcomes = session.view().take_save_outcomes();
        if !outcomes.is_empty() {
            break outcomes;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "no outcome");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].result.is_ok(), "{:?}", outcomes[0].result);
    assert_eq!(outcomes[0].tick, 5);
    session.stop().unwrap();
    assert_eq!(load(&path).header.tick, 5);
}

#[test]
fn a_save_without_a_context_says_so_and_bad_settings_are_refused() {
    let dir = TestDir::new("context");
    let mut host = Host::new(sim(SEED), HostConfig::default()).unwrap();
    assert!(matches!(
        host.save_in_background(dir.path().join("a.prvs")),
        Err(PersistError::NoContext)
    ));
    assert!(
        host.enable_autosave(AutosaveConfig::new(dir.path(), 1, 1))
            .is_err()
    );
    host.set_save_context(save_context());
    assert!(
        host.enable_autosave(AutosaveConfig::new(dir.path(), 0, 1))
            .is_err()
    );
    assert!(
        host.enable_autosave(AutosaveConfig::new(dir.path(), 1, 0))
            .is_err()
    );
    assert!(matches!(
        host.write_exit_save(),
        Err(PersistError::NotEnabled(_))
    ));
}

#[test]
fn rotation_leaves_files_that_are_not_numbered_autosaves_alone() {
    let dir = TestDir::new("foreign");
    for name in [
        "my.prvs",
        "autosave-old.prvs",
        "autosave-12a.prvs",
        "notes.txt",
    ] {
        std::fs::write(dir.path().join(name), b"keep me").unwrap();
    }
    let mut host = host(&dir, 2, 1);
    run_settled(&mut host, 6);
    assert_eq!(
        dir.names(),
        [
            "autosave-000005.prvs",
            "autosave-000006.prvs",
            "autosave-12a.prvs",
            "autosave-old.prvs",
            "my.prvs",
            "notes.txt"
        ]
    );
    assert_eq!(
        std::fs::read(dir.path().join("my.prvs")).unwrap(),
        b"keep me"
    );
}

#[test]
fn an_autosave_that_cannot_be_written_is_reported_and_the_game_goes_on() {
    let dir = TestDir::new("unwritable");
    let saves = dir.path().join("saves");
    let mut host = Host::new(sim(SEED), HostConfig::default()).unwrap();
    host.set_save_context(save_context());
    host.enable_autosave(AutosaveConfig::new(&saves, 2, 1))
        .unwrap();
    run_settled(&mut host, 2);
    assert_eq!(TestDir::names_of(&saves).len(), 2);
    let _ = host.view().take_save_outcomes();

    // The directory is gone (or is now a file): the writes fail, the host does not.
    std::fs::remove_dir_all(&saves).unwrap();
    std::fs::write(&saves, b"not a directory").unwrap();
    run_settled(&mut host, 3);
    assert_eq!(host.status(), parva_host::Status::Paused);
    assert!(!host.is_halted());
    assert_eq!(host.view().latest().tick, 5, "the ticks went on");
    let outcomes = host.view().take_save_outcomes();
    assert_eq!(outcomes.len(), 3, "one outcome per autosave that was due");
    assert!(
        outcomes
            .iter()
            .all(|outcome| matches!(outcome.result, Err(PersistError::Save(_))))
    );

    // Put the directory back: the autosave recovers on its own.
    std::fs::remove_file(&saves).unwrap();
    std::fs::create_dir(&saves).unwrap();
    run_settled(&mut host, 1);
    assert_eq!(TestDir::names_of(&saves).len(), 1);
    assert!(host.view().take_save_outcomes()[0].result.is_ok());
}

#[test]
fn a_failed_autosave_does_not_rotate_the_files_that_exist() {
    let dir = TestDir::new("no-rotation-on-failure");
    let mut host = host(&dir, 2, 1);
    run_settled(&mut host, 2);
    let before = dir.names();
    assert_eq!(before.len(), 2);
    // Make the next write fail by turning the next file name into a directory.
    std::fs::create_dir(dir.path().join(autosave_file_name(3))).unwrap();
    run_settled(&mut host, 1);
    let outcomes = host.view().take_save_outcomes();
    assert!(outcomes.last().unwrap().result.is_err());
    let mut expected = before;
    expected.push(autosave_file_name(3));
    expected.sort();
    assert_eq!(
        dir.names(),
        expected,
        "nothing was deleted by a failed write"
    );
}
