//! Failure isolation: a failed tick never reaches readers or disk as a half-applied
//! state, and the crash bundle it leaves reproduces the failure.

mod common;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use parva_host::{
    AutosaveConfig, CrashBundle, FaultPlan, HaltReason, HeadlessError, HeadlessOptions, Host,
    HostConfig, HostError, PersistError, RecoveryConfig, Session, Status, Stopwatch, Until,
    run_headless, write_headless_bundle,
};
use parva_save::{
    Expect, Limits, Replay, ReplayError, ReplayStart, SaveError, SaveOptions, encode_replay,
    load_save_file, read_replay_file, verify_replay,
};
use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Command, CommandOutcome, DecideCtx, DecodeError,
    Denial, EffectSink, Fx, Issuer, Schedule, Sim, SimBuilder, Snapshot, SystemError, SystemSpec,
};

use common::*;

const SEED: u64 = 21;

fn host(fault: Fault, directory: &TestDir) -> Host {
    let mut host = Host::new(sim_with(SEED, fault), HostConfig::default()).unwrap();
    host.set_save_context(save_context());
    host.enable_recovery(RecoveryConfig::new(directory.path(), "test-build-1"))
        .unwrap();
    host
}

fn run_frames(host: &mut Host, ticks: u64) {
    host.step(ticks);
    while host.has_work() {
        host.frame(Duration::ZERO);
    }
}

fn grant(amount: i64) -> Grant {
    Grant { region: 0, amount }
}

/// A simulation rebuilt from `recovery.prvs` of a bundle, with the faulty system in place.
fn recovered_sim(bundle: &CrashBundle, fault: Fault) -> Sim {
    let loaded = load_save_file(
        &bundle.recovery_path(),
        &registry(),
        &Expect::default(),
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(loaded.header.tick, bundle.recovery_tick);
    assert_eq!(loaded.world.hash(), loaded.header.world_hash);
    let mut sim = builder(loaded.resume.seed, fault)
        .build(loaded.world)
        .unwrap();
    loaded.resume.apply_to(&mut sim);
    sim
}

#[test]
fn a_panicking_tick_leaves_a_bundle_whose_replay_fails_the_same_way() {
    let dir = TestDir::new("panic");
    let mut host = host(Fault::Panic, &dir);
    let view = host.view();

    run_frames(&mut host, 3);
    let published = view.latest();
    assert_eq!(published.tick, 3);
    // Commands for ticks 3 and 4, which the failing run executes before it panics at 5.
    view.submit(Issuer(1), 1, grant(7)).unwrap();
    host.frame(Duration::ZERO);
    view.submit(Issuer(1), 2, grant(9)).unwrap();
    run_frames(&mut host, 100);

    // The process survived and the readers kept the last complete boundary.
    match host.status() {
        Status::Halted(HaltReason::Panicked { tick, message }) => {
            assert_eq!(tick, FAULT_TICK);
            assert!(message.contains("scripted panic"), "{message}");
        }
        other => panic!("unexpected status: {other:?}"),
    }
    assert_eq!(
        view.latest().tick,
        3,
        "the frame that halted published nothing"
    );
    let last_published = view.latest();

    let bundle = view
        .take_crash_report()
        .expect("a report")
        .expect("a bundle");
    assert!(
        view.take_crash_report().is_none(),
        "taking empties the slot"
    );
    assert_eq!(bundle.failed_tick, FAULT_TICK);
    assert_eq!(bundle.recovery_tick, last_published.tick);
    assert_eq!(bundle.recovery_hash, last_published.hash);
    assert_eq!(bundle.sequence, 1);

    // One directory, named without a clock, and nothing half-written beside it.
    let names = dir.names();
    assert_eq!(names.len(), 1, "{names:?}");
    let expected = format!(
        "crash-000001-t{}-{:08x}",
        FAULT_TICK,
        last_published.hash >> 32
    );
    assert_eq!(names[0], expected);
    let bundle_dir = dir.path().join(&expected);
    let mut files = TestDir::names_of(&bundle_dir);
    files.sort();
    assert_eq!(
        files,
        [
            "log-tail.json",
            "manifest.json",
            "metrics.json",
            "recovery.prvs",
            "replay.prvr"
        ]
    );

    // The recovery save is the published state, and it loads.
    let mut sim = recovered_sim(&bundle, Fault::Panic);
    assert_eq!(sim.world().hash(), last_published.hash);

    // The replay starts there, ends on the failing tick, and reproduces the panic.
    let replay = read_replay_file(&bundle.replay_path(), &Limits::default()).unwrap();
    assert_eq!(replay.start_tick, last_published.tick);
    assert_eq!(replay.end_tick, FAULT_TICK + 1);
    assert!(matches!(replay.start, ReplayStart::Save(_)));
    assert!(
        replay
            .commands
            .iter()
            .all(|c| c.tick >= last_published.tick),
        "commands that ran before the recovery point are not in the replay"
    );
    let outcome = catch_unwind(AssertUnwindSafe(|| verify_replay(&mut sim, &replay)));
    let payload = outcome.expect_err("the replay panics at the failing tick");
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
        })
        .unwrap_or_default();
    assert!(message.contains("scripted panic"), "{message}");
}

#[test]
fn a_failing_tick_leaves_a_bundle_whose_replay_reports_the_error() {
    let dir = TestDir::new("error");
    let mut host = host(Fault::Error, &dir);
    let view = host.view();
    run_frames(&mut host, 2);
    view.submit(Issuer(3), 1, grant(5)).unwrap();
    run_frames(&mut host, 100);
    assert!(matches!(
        host.status(),
        Status::Halted(HaltReason::TickFailed { .. })
    ));

    let bundle = view.take_crash_report().unwrap().unwrap();
    let mut sim = recovered_sim(&bundle, Fault::Error);
    let replay = read_replay_file(&bundle.replay_path(), &Limits::default()).unwrap();
    assert_eq!(replay.commands.len(), 1);
    match verify_replay(&mut sim, &replay) {
        Err(ReplayError::Tick(error)) => {
            assert!(error.to_string().contains("scripted failure"), "{error}");
        }
        other => panic!("expected the tick error, got {other:?}"),
    }
}

#[test]
fn the_manifest_and_the_other_files_say_what_happened() {
    let dir = TestDir::new("manifest");
    let mut host = host(Fault::Panic, &dir);
    run_frames(&mut host, 100);
    let bundle = host.view().take_crash_report().unwrap().unwrap();

    let manifest = std::fs::read_to_string(bundle.manifest_path()).unwrap();
    for needle in [
        "\"build_id\": \"test-build-1\"",
        "\"mode\": \"session\"",
        "\"game_id\": \"host-test\"",
        &format!("\"content_fingerprint\": \"{}\"", "11".repeat(32)),
        &format!("\"map_fingerprint\": \"{}\"", "22".repeat(32)),
        &format!("\"seed\": {SEED}"),
        "\"kind\": \"panic\"",
        &format!("\"tick\": {FAULT_TICK}"),
        "scripted panic",
        "\"start\": \"save\"",
        "\"recovery.prvs\"",
    ] {
        assert!(manifest.contains(needle), "missing {needle} in\n{manifest}");
    }
    // The backtrace of the panic was captured, not just its message.
    assert!(manifest.contains("\"backtrace\": \""), "{manifest}");
    assert_eq!(
        manifest.matches('{').count(),
        manifest.matches('}').count(),
        "braces balance"
    );

    let metrics = std::fs::read_to_string(bundle.directory.join("metrics.json")).unwrap();
    assert!(metrics.contains("\"ticks\": 5"), "{metrics}");
    assert!(
        metrics.contains("\"name\": \"income\""),
        "system times: {metrics}"
    );

    let tail = std::fs::read_to_string(bundle.directory.join("log-tail.json")).unwrap();
    assert!(tail.contains("\"tick_hashes\""), "{tail}");
    // No wall time anywhere in the names.
    assert!(
        bundle
            .directory
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("crash-000001-t5-")
    );
}

#[test]
fn bundles_are_numbered_on_from_the_directory() {
    let dir = TestDir::new("numbering");
    for expected in 1..=3u64 {
        let mut host = host(Fault::Error, &dir);
        run_frames(&mut host, 100);
        let bundle = host.view().take_crash_report().unwrap().unwrap();
        assert_eq!(bundle.sequence, expected);
    }
    let names = dir.names();
    assert_eq!(names.len(), 3);
    assert!(names[2].starts_with("crash-000003-t5-"), "{names:?}");
}

#[test]
fn an_injected_fault_leaves_a_bundle_too() {
    let dir = TestDir::new("injected");
    let mut host = host(Fault::None, &dir);
    host.inject_fault(FaultPlan::panic_at(8));
    run_frames(&mut host, 100);
    let bundle = host.view().take_crash_report().unwrap().unwrap();
    assert_eq!(bundle.failed_tick, 8);
    // The state of the last frame that published: 8 ticks ran in the failing frame, none were published.
    assert_eq!(bundle.recovery_tick, 0);
    let sim = recovered_sim(&bundle, Fault::None);
    assert_eq!(sim.tick(), 0);
    let replay = read_replay_file(&bundle.replay_path(), &Limits::default()).unwrap();
    // The fault took the place of tick 8: the replay ends before it.
    assert_eq!(replay.end_tick, 8);
    assert_eq!(
        replay.tick_hashes.len(),
        8,
        "the ticks 0..8 ran and are recorded"
    );
}

/// Asks for a command of its own every tick, as an AI does.
fn bot(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.command(Issuer(9), grant(1));
    Ok(())
}

fn with_bot(fault: Fault) -> SimBuilder {
    let mut builder = builder(SEED, fault);
    builder
        .add_system(SystemSpec::decide(
            "bot",
            Schedule::daily(),
            Access::new(),
            bot,
        ))
        .unwrap();
    builder
}

/// Runs a game with internal commands into a failure after `published` ticks and
/// returns the replay of its bundle with the simulation to verify it on.
fn failed_bot_run(
    name: &str,
    fault: Fault,
    plan: Option<FaultPlan>,
    published: u64,
) -> (Replay, Sim, CrashBundle, TestDir) {
    let dir = TestDir::new(name);
    let sim = with_bot(fault).build(test_world()).unwrap();
    let mut host = Host::new(sim, HostConfig::default()).unwrap();
    host.set_save_context(save_context());
    host.enable_recovery(RecoveryConfig::new(dir.path(), "test-build-1"))
        .unwrap();
    if let Some(plan) = plan {
        host.inject_fault(plan);
    }
    run_frames(&mut host, published);
    run_frames(&mut host, 100);
    assert!(host.is_halted());
    let bundle = host.view().take_crash_report().unwrap().unwrap();
    let loaded = load_save_file(
        &bundle.recovery_path(),
        &registry(),
        &Expect::default(),
        &Limits::default(),
    )
    .unwrap();
    let mut recovered = with_bot(fault).build(loaded.world).unwrap();
    loaded.resume.apply_to(&mut recovered);
    let replay = read_replay_file(&bundle.replay_path(), &Limits::default()).unwrap();
    (replay, recovered, bundle, dir)
}

#[test]
fn the_replay_of_an_injected_fault_ends_before_it_and_verifies() {
    for plan in [FaultPlan::panic_at(8), FaultPlan::error_at(8)] {
        // From the start, from a later boundary, and from the fault tick itself.
        for published in [0, 3, 8] {
            let (replay, mut sim, bundle, _dir) =
                failed_bot_run("injected_bot", Fault::None, Some(plan), published);
            assert_eq!(bundle.failed_tick, 8);
            assert_eq!(replay.start_tick, published);
            assert_eq!(replay.end_tick, 8);
            if published < 8 {
                assert!(!replay.derived.is_empty(), "the bot's commands ran");
            }
            let report = verify_replay(&mut sim, &replay)
                .unwrap_or_else(|error| panic!("{plan:?} after {published}: {error}"));
            assert_eq!(report.derived_commands, replay.derived.len() as u64);
        }
    }
}

#[test]
fn the_replay_of_a_real_failure_still_reproduces_it_with_internal_commands() {
    let (replay, mut sim, bundle, _dir) = failed_bot_run("panic_bot", Fault::Panic, None, 3);
    assert_eq!(bundle.failed_tick, FAULT_TICK);
    assert_eq!(replay.end_tick, FAULT_TICK + 1);
    assert!(catch_unwind(AssertUnwindSafe(|| verify_replay(&mut sim, &replay))).is_err());

    let (replay, mut sim, bundle, _dir) = failed_bot_run("error_bot", Fault::Error, None, 3);
    assert_eq!(bundle.failed_tick, FAULT_TICK);
    assert_eq!(replay.end_tick, FAULT_TICK + 1);
    assert!(matches!(
        verify_replay(&mut sim, &replay),
        Err(ReplayError::Tick(_))
    ));
}

#[test]
fn a_halted_simulation_is_neither_saved_nor_published() {
    let dir = TestDir::new("halted");
    let saves = TestDir::new("halted-saves");
    let mut host = host(Fault::Error, &dir);
    host.enable_autosave(AutosaveConfig::new(saves.path(), 3, 1))
        .unwrap();
    run_frames(&mut host, 3);
    run_frames(&mut host, 100);
    host.wait_for_saves();
    assert!(matches!(host.status(), Status::Halted(_)));
    let autosaves_at_halt = saves.names();
    assert_eq!(autosaves_at_halt, ["autosave-000001.prvs"]);

    // Nothing more is written once halted, whatever is asked.
    assert!(matches!(
        host.save_in_background(saves.path().join("by-hand.prvs")),
        Err(PersistError::Halted)
    ));
    assert!(matches!(host.write_exit_save(), Err(PersistError::Halted)));
    host.frame(Duration::from_secs(1));
    host.wait_for_saves();
    assert_eq!(saves.names(), autosaves_at_halt);
    assert!(!saves.names().contains(&"exit.prvs".to_owned()));
    // The readers never saw past the last complete boundary.
    assert_eq!(host.view().latest().tick, 3);
}

#[test]
fn a_session_writes_the_bundle_on_its_own_thread() {
    let dir = TestDir::new("session");
    let host = host(Fault::Panic, &dir);
    let session = Session::spawn_host(host).unwrap();
    session.step(100).unwrap();
    let started = Stopwatch::start();
    let report = loop {
        if let Some(report) = session.view().take_crash_report() {
            break report;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "no bundle");
        std::thread::sleep(Duration::from_millis(2));
    };
    let bundle = report.unwrap();
    assert!(bundle.recovery_path().is_file());
    assert!(!session.is_finished());
    session.stop().unwrap();
}

#[test]
fn recovery_needs_a_save_context_and_a_live_host() {
    let dir = TestDir::new("config");
    let mut host = Host::new(sim(SEED), HostConfig::default()).unwrap();
    assert!(matches!(
        host.enable_recovery(RecoveryConfig::new(dir.path(), "b")),
        Err(HostError::InvalidConfig(_))
    ));
    host.set_save_context(save_context());
    host.inject_fault(FaultPlan::error_at(1));
    run_frames(&mut host, 5);
    assert!(host.is_halted());
    assert!(matches!(
        host.enable_recovery(RecoveryConfig::new(dir.path(), "b")),
        Err(HostError::InvalidConfig(_))
    ));
    // Without recovery a failure leaves no bundle and no report.
    assert!(host.view().take_crash_report().is_none());
    assert!(dir.names().is_empty());
}

#[test]
fn a_headless_failure_leaves_a_bundle_that_starts_from_the_scenario() {
    let dir = TestDir::new("headless");
    let mut sim = sim_with(SEED, Fault::Panic);
    let error = run_headless(&mut sim, &HeadlessOptions::new(Until::Tick(20))).unwrap_err();
    assert!(matches!(
        error,
        HeadlessError::Panic {
            tick: FAULT_TICK,
            ..
        }
    ));

    let context = save_context();
    let bundle = write_headless_bundle(
        &RecoveryConfig::new(dir.path(), "headless-build"),
        &context,
        &sim,
        ReplayStart::Scenario {
            id: "plain".to_owned(),
        },
        0,
        test_world().hash(),
        &error,
    )
    .unwrap();
    assert_eq!(bundle.failed_tick, FAULT_TICK);
    assert_eq!(bundle.recovery_tick, 0);
    assert!(
        !bundle.recovery_path().exists(),
        "a scenario start has no save"
    );

    let replay = read_replay_file(&bundle.replay_path(), &Limits::default()).unwrap();
    assert_eq!(
        replay.start,
        ReplayStart::Scenario {
            id: "plain".to_owned()
        }
    );
    assert_eq!(replay.end_tick, FAULT_TICK + 1);
    assert_eq!(replay.tick_hashes.len() as u64, FAULT_TICK);
    // The game builds the scenario again and the replay fails where the run did.
    let mut again = sim_with(SEED, Fault::Panic);
    assert!(catch_unwind(AssertUnwindSafe(|| verify_replay(&mut again, &replay))).is_err());

    let manifest = std::fs::read_to_string(bundle.manifest_path()).unwrap();
    assert!(manifest.contains("\"mode\": \"headless\""), "{manifest}");
    assert!(manifest.contains("\"scenario\": \"plain\""), "{manifest}");
    let metrics = std::fs::read_to_string(bundle.directory.join("metrics.json")).unwrap();
    assert!(metrics.contains("\"available\": false"), "{metrics}");
}

#[test]
fn a_bundle_that_cannot_be_written_is_reported_and_the_host_stays_halted() {
    let dir = TestDir::new("unwritable");
    // The configured directory is a file: nothing can be made inside it.
    let blocked = dir.path().join("crashes");
    std::fs::write(&blocked, b"a file").unwrap();
    let mut host = Host::new(sim_with(SEED, Fault::Panic), HostConfig::default()).unwrap();
    host.set_save_context(save_context());
    host.enable_recovery(RecoveryConfig::new(&blocked, "b"))
        .unwrap();
    run_frames(&mut host, 100);

    assert!(matches!(
        host.status(),
        Status::Halted(HaltReason::Panicked { .. })
    ));
    match host.view().take_crash_report() {
        Some(Err(PersistError::Io { .. })) => {}
        other => panic!("expected an I/O error, got {other:?}"),
    }
    assert_eq!(std::fs::read(&blocked).unwrap(), b"a file");
    // A directory that is made later works for the next failure.
    std::fs::remove_file(&blocked).unwrap();
    let mut again = Host::new(sim_with(SEED, Fault::Panic), HostConfig::default()).unwrap();
    again.set_save_context(save_context());
    again
        .enable_recovery(RecoveryConfig::new(&blocked, "b"))
        .unwrap();
    run_frames(&mut again, 100);
    assert!(again.view().take_crash_report().unwrap().is_ok());
}

#[test]
fn a_bundle_another_writer_has_open_is_not_touched_and_its_number_is_skipped() {
    let dir = TestDir::new("taken");
    // Another writer is part way through bundle 1 of this very failure.
    let first = {
        let mut host = host(Fault::Error, &dir);
        run_frames(&mut host, 100);
        host.view().take_crash_report().unwrap().unwrap()
    };
    let name = first
        .directory
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let in_flight = dir
        .path()
        .join(format!("{}.tmp", name.replace("000001", "000002")));
    std::fs::create_dir(&in_flight).unwrap();
    std::fs::write(in_flight.join("half.prvs"), b"half").unwrap();

    let mut host = host(Fault::Error, &dir);
    run_frames(&mut host, 100);
    let second = host.view().take_crash_report().unwrap().unwrap();
    assert_eq!(second.sequence, 3, "the number in flight is skipped");
    assert_eq!(std::fs::read(in_flight.join("half.prvs")).unwrap(), b"half");
}

#[test]
fn writers_sharing_a_directory_all_get_a_whole_bundle_of_their_own() {
    const WRITERS: usize = 8;
    let dir = TestDir::new("shared");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(WRITERS));
    let writers: Vec<_> = (0..WRITERS)
        .map(|_| {
            let barrier = barrier.clone();
            let path = dir.path().to_path_buf();
            std::thread::spawn(move || {
                // Each writer is a run of its own that failed the same way.
                let mut sim = sim_with(SEED, Fault::Panic);
                let error =
                    run_headless(&mut sim, &HeadlessOptions::new(Until::Tick(20))).unwrap_err();
                barrier.wait();
                write_headless_bundle(
                    &RecoveryConfig::new(path, "shared"),
                    &save_context(),
                    &sim,
                    ReplayStart::Scenario {
                        id: "plain".to_owned(),
                    },
                    0,
                    test_world().hash(),
                    &error,
                )
            })
        })
        .collect();
    let mut sequences: Vec<u64> = writers
        .into_iter()
        .map(|writer| {
            writer
                .join()
                .unwrap()
                .expect("every writer gets a bundle")
                .sequence
        })
        .collect();
    sequences.sort_unstable();
    sequences.dedup();
    assert_eq!(sequences.len(), WRITERS, "no two writers share a number");
    let names = dir.names();
    assert_eq!(names.len(), WRITERS, "{names:?}");
    for name in names {
        assert!(!name.ends_with(".tmp"), "{name}");
        assert!(dir.path().join(&name).join("manifest.json").is_file());
        assert!(dir.path().join(&name).join("replay.prvr").is_file());
    }
}

/// A host whose command log keeps one record, after two commands: one dropped.
fn bounded_host(fault: Fault, directory: &TestDir) -> Host {
    let mut sim = sim_with(SEED, fault);
    sim.set_command_log_limit(Some(1));
    let mut host = Host::new(sim, HostConfig::default()).unwrap();
    host.set_save_context(save_context());
    host.enable_recovery(RecoveryConfig::new(directory.path(), "test-build-1"))
        .unwrap();
    let view = host.view();
    for (seq, amount) in [(1, 7), (2, 9)] {
        view.submit(Issuer(1), seq, grant(amount)).unwrap();
        host.frame(Duration::ZERO);
        run_frames(&mut host, 1);
    }
    assert_eq!(host.sim().command_log().dropped(), 1);
    host
}

#[test]
fn a_replay_recorded_from_a_bounded_log_is_refused_when_written() {
    let dir = TestDir::new("bounded-record");
    let host = bounded_host(Fault::None, &dir);
    let replay = host.record_replay(
        save_context().identity.clone(),
        ReplayStart::Scenario { id: "s".into() },
        0,
        1,
    );
    assert_eq!(replay.dropped_records(), 1);
    assert!(matches!(
        encode_replay(&replay, &SaveOptions::default()),
        Err(SaveError::IncompleteCommandLog { dropped: 1 })
    ));
}

#[test]
fn a_crash_bundle_of_a_bounded_log_has_no_replay_and_says_why() {
    let dir = TestDir::new("bounded-bundle");
    let mut host = bounded_host(Fault::Panic, &dir);
    run_frames(&mut host, 100);
    let bundle = host
        .view()
        .take_crash_report()
        .expect("a report")
        .expect("a bundle all the same");

    assert!(!bundle.replay_path().exists());
    let mut files = TestDir::names_of(&bundle.directory);
    files.sort();
    assert_eq!(
        files,
        [
            "log-tail.json",
            "manifest.json",
            "metrics.json",
            "recovery.prvs"
        ]
    );
    let manifest = std::fs::read_to_string(bundle.manifest_path()).unwrap();
    assert!(manifest.contains("\"refused\""), "{manifest}");
    assert!(manifest.contains("command_log_limit"), "{manifest}");
    assert!(!manifest.contains("replay.prvr"), "{manifest}");
    // What the bundle does carry is good.
    let sim = recovered_sim(&bundle, Fault::Panic);
    assert_eq!(sim.world().hash(), bundle.recovery_hash);
}

// --- a command that panics in apply ------------------------------------------------

/// A command whose `apply` panics, after it wrote.
struct Detonate;

impl Command for Detonate {
    const KIND: &'static str = "test.detonate";

    fn encode(&self, _out: &mut CanonWriter<Vec<u8>>) {}

    fn decode(_input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Detonate)
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        if let Ok(regions) = ctx.table_mut::<RegionTable>() {
            regions.set_wealth(RegionId::new(0, 0), Fx::ZERO);
        }
        panic!("scripted apply panic");
    }
}

/// At [`FAULT_TICK`]: orders the command that panics.
fn order_detonation(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == FAULT_TICK {
        out.command(Issuer(2), Detonate);
    }
    Ok(())
}

fn detonating_builder(seed: u64, ordered_by_a_system: bool) -> SimBuilder {
    let mut builder = builder(seed, Fault::None);
    builder.register_command::<Detonate>().unwrap();
    if ordered_by_a_system {
        builder
            .add_system(SystemSpec::decide(
                "detonator",
                Schedule::daily(),
                Access::new(),
                order_detonation,
            ))
            .unwrap();
    }
    builder
}

fn detonating_host(ordered_by_a_system: bool, dir: &TestDir) -> Host {
    let sim = detonating_builder(SEED, ordered_by_a_system)
        .build(test_world())
        .unwrap();
    let mut host = Host::new(sim, HostConfig::default()).unwrap();
    host.set_save_context(save_context());
    host.enable_recovery(RecoveryConfig::new(dir.path(), "test-build-1"))
        .unwrap();
    host
}

/// Loads the recovery point of `bundle`, replays it and expects the panic.
fn assert_replay_panics_the_same_way(
    bundle: &CrashBundle,
    ordered_by_a_system: bool,
    replay: &Replay,
) {
    let loaded = load_save_file(
        &bundle.recovery_path(),
        &registry(),
        &Expect::default(),
        &Limits::default(),
    )
    .unwrap();
    let mut sim = detonating_builder(loaded.resume.seed, ordered_by_a_system)
        .build(loaded.world)
        .unwrap();
    loaded.resume.apply_to(&mut sim);
    let payload = catch_unwind(AssertUnwindSafe(|| verify_replay(&mut sim, replay)))
        .expect_err("the replay panics");
    assert_eq!(
        payload.downcast_ref::<&str>(),
        Some(&"scripted apply panic")
    );
    let record = sim.command_log().records().last().unwrap();
    assert_eq!(record.kind, Detonate::KIND);
    assert_eq!(
        record.outcome,
        CommandOutcome::Rejected {
            key: "engine.apply_panicked".to_owned()
        }
    );
}

fn detonated(host: &Host) -> (CrashBundle, Replay) {
    match host.status() {
        Status::Halted(HaltReason::Panicked { message, .. }) => {
            assert!(message.contains("scripted apply panic"), "{message}");
        }
        other => panic!("unexpected status: {other:?}"),
    }
    let bundle = host.view().take_crash_report().unwrap().unwrap();
    let replay = read_replay_file(&bundle.replay_path(), &Limits::default()).unwrap();
    assert_eq!(replay.end_tick, bundle.failed_tick + 1);
    (bundle, replay)
}

#[test]
fn a_submitted_command_that_panics_is_in_the_replay_of_the_bundle() {
    let dir = TestDir::new("apply-external");
    let mut host = detonating_host(false, &dir);
    run_frames(&mut host, 3);
    host.view().submit(Issuer(1), 1, Detonate).unwrap();
    run_frames(&mut host, 100);

    let (bundle, replay) = detonated(&host);
    assert_eq!(bundle.failed_tick, 3);
    assert!(replay.commands.iter().any(|c| c.kind == Detonate::KIND));
    assert_replay_panics_the_same_way(&bundle, false, &replay);
}

#[test]
fn an_ordered_command_that_panics_is_in_the_replay_of_the_bundle() {
    // Once with the order given inside the replay, once with it waiting in the
    // queue of the recovery save.
    for published in [3, FAULT_TICK + 1] {
        let dir = TestDir::new("apply-internal");
        let mut host = detonating_host(true, &dir);
        run_frames(&mut host, published);
        run_frames(&mut host, 100);

        let (bundle, replay) = detonated(&host);
        assert_eq!(bundle.failed_tick, FAULT_TICK + 1);
        assert_eq!(bundle.recovery_tick, published);
        assert!(
            replay
                .derived
                .iter()
                .any(|d| d.command.kind == Detonate::KIND)
        );
        assert_replay_panics_the_same_way(&bundle, true, &replay);
    }
}
