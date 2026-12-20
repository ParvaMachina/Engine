//! Headless runs and sessions: same hash without a clock, isolation between
//! runs, and survival of a failing tick.

mod common;

use std::time::Duration;

use parva_host::{
    HaltReason, HeadlessError, HeadlessOptions, Host, HostConfig, Session, Speed, Status,
    Stopwatch, Until, run_headless, run_headless_with,
};
use parva_sim::{Issuer, TickError};

use common::*;

const SEED: u64 = 0xBEEF;
const TICKS: u64 = 1_000;

/// Waits until `done` holds, with a generous deadline so a broken session
/// fails the test instead of hanging it.
fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let started = Stopwatch::start();
    while !done() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A host config whose frames are never cut short by the time budget, so tick
/// counts do not depend on how loaded the machine is.
fn unbudgeted() -> HostConfig {
    HostConfig {
        frame_budget: Duration::from_secs(60),
        ..HostConfig::default()
    }
}

fn fast_config() -> HostConfig {
    HostConfig {
        frame_interval: Duration::from_millis(1),
        frame_budget: Duration::from_secs(60),
        ..HostConfig::default()
    }
}

#[test]
fn headless_runs_a_thousand_ticks_to_the_hash_of_a_plain_run() {
    let expected = reference_hash(SEED, TICKS);

    let mut sim = sim(SEED);
    let report = run_headless(&mut sim, &HeadlessOptions::new(Until::Tick(TICKS))).unwrap();

    assert_eq!(report.start_tick, 0);
    assert_eq!(report.end_tick, TICKS);
    assert_eq!(report.ticks_run, TICKS);
    assert_eq!(report.final_hash, expected);
    assert_eq!(report.metrics.ticks, TICKS);
    assert_eq!(
        sim.hash_log().entries().len() as u64,
        TICKS,
        "every tick was logged"
    );
}

#[test]
fn headless_reads_no_clock_unless_asked_to_measure() {
    let mut untimed = sim(SEED);
    let report = run_headless(&mut untimed, &HeadlessOptions::new(Until::Ticks(TICKS))).unwrap();
    assert_eq!(
        report.metrics.tick_time.count, 0,
        "an untimed run records no durations"
    );

    let mut timed = sim(SEED);
    let measured = run_headless(
        &mut timed,
        &HeadlessOptions::new(Until::Ticks(TICKS)).measured(true),
    )
    .unwrap();
    assert_eq!(measured.metrics.tick_time.count, TICKS);
    assert!(measured.metrics.tick_time.p50_ns <= measured.metrics.tick_time.p99_ns);
    assert!(measured.metrics.tick_time.p99_ns <= measured.metrics.tick_time.max_ns);
    assert_eq!(
        measured.final_hash, report.final_hash,
        "measuring never changes the state"
    );
}

#[test]
fn headless_can_resume_and_stops_exactly_at_the_target() {
    let mut sim = sim(SEED);
    run_headless(&mut sim, &HeadlessOptions::new(Until::Tick(300))).unwrap();
    let again = run_headless(&mut sim, &HeadlessOptions::new(Until::Tick(300))).unwrap();
    assert_eq!(again.ticks_run, 0, "already there");
    let rest = run_headless(&mut sim, &HeadlessOptions::new(Until::Tick(TICKS))).unwrap();
    assert_eq!(rest.start_tick, 300);
    assert_eq!(rest.final_hash, reference_hash(SEED, TICKS));
}

#[test]
fn the_observer_sees_every_tick_in_order() {
    let mut sim = sim(SEED);
    let mut seen = Vec::new();
    run_headless_with(
        &mut sim,
        &HeadlessOptions::new(Until::Ticks(50)),
        |sim, report| {
            assert_eq!(sim.tick(), report.tick + 1);
            seen.push((report.tick, report.hash));
        },
    )
    .unwrap();
    assert_eq!(seen.len(), 50);
    assert!(seen.windows(2).all(|pair| pair[1].0 == pair[0].0 + 1));
    let logged: Vec<(u64, u64)> = sim
        .hash_log()
        .entries()
        .iter()
        .map(|entry| (entry.tick, entry.hash))
        .collect();
    assert_eq!(seen, logged);
}

#[test]
fn headless_reports_a_failing_tick_and_keeps_the_logs() {
    let mut sim = sim_with(SEED, Fault::Error);
    let error = run_headless(&mut sim, &HeadlessOptions::new(Until::Tick(100))).unwrap_err();
    match error {
        HeadlessError::Tick {
            tick,
            source: TickError::System { name, .. },
        } => {
            assert_eq!(tick, FAULT_TICK);
            assert_eq!(name, "fail");
        }
        other => panic!("unexpected error: {other}"),
    }
    assert_eq!(sim.hash_log().entries().len() as u64, FAULT_TICK);
    assert!(sim.is_halted());
}

#[test]
fn headless_turns_a_panic_into_an_error() {
    let mut sim = sim_with(SEED, Fault::Panic);
    let error = run_headless(&mut sim, &HeadlessOptions::new(Until::Tick(100))).unwrap_err();
    match error {
        HeadlessError::Panic { tick, message } => {
            assert_eq!(tick, FAULT_TICK);
            assert!(message.contains("scripted panic"), "message: {message}");
        }
        other => panic!("unexpected error: {other}"),
    }
}

#[test]
fn a_session_stepped_to_the_same_tick_has_the_same_hash() {
    let session = Session::spawn(sim(SEED), fast_config()).unwrap();
    assert_eq!(session.status(), Status::Paused);
    session.step(TICKS).unwrap();
    wait_for("the session to reach the target tick", || {
        session.latest().tick == TICKS
    });
    let published = session.latest();
    assert_eq!(published.hash, reference_hash(SEED, TICKS));
    assert_eq!(published.snapshot.hash(), published.hash);
    let sim = session.stop().unwrap();
    assert_eq!(sim.tick(), TICKS, "a paused session stops exactly there");
}

#[test]
fn a_running_session_publishes_the_hash_of_every_tick_it_reaches() {
    let config = HostConfig {
        speed: Speed::running(20_000).unwrap(),
        ..fast_config()
    };
    let session = Session::spawn(sim(SEED), config).unwrap();
    wait_for("the session to run 200 ticks", || {
        session.latest().tick >= 200
    });
    session.pause().unwrap();
    let sim = session.stop().unwrap();
    // Whatever tick it stopped at, the hash log is the plain run's hash log.
    let mut reference = common::sim(SEED);
    reference.run(sim.tick()).unwrap();
    assert_eq!(sim.hash_log().entries(), reference.hash_log().entries());
}

#[test]
fn independent_sessions_in_one_process_do_not_influence_each_other() {
    let seeds = [1u64, 2, 3, 0xFFFF_FFFF];
    let sessions: Vec<(u64, Session)> = seeds
        .iter()
        .map(|&seed| (seed, Session::spawn(sim(seed), fast_config()).unwrap()))
        .collect();
    // Interleave the requests so the sessions really overlap.
    for round in 0..10 {
        for (_, session) in &sessions {
            session.step(100).unwrap();
            if round % 3 == 0 {
                std::thread::yield_now();
            }
        }
    }
    // A headless run on this thread meanwhile.
    let mut alongside = sim(SEED);
    let alongside =
        run_headless(&mut alongside, &HeadlessOptions::new(Until::Tick(TICKS))).unwrap();
    assert_eq!(alongside.final_hash, reference_hash(SEED, TICKS));

    let mut hashes = Vec::new();
    for (seed, session) in &sessions {
        wait_for("a session to finish its steps", || {
            session.latest().tick == 1_000
        });
        let published = session.latest();
        assert_eq!(
            published.hash,
            reference_hash(*seed, 1_000),
            "seed {seed:#x} must match its solo run"
        );
        hashes.push(published.hash);
    }
    hashes.sort_unstable();
    hashes.dedup();
    assert_eq!(
        hashes.len(),
        seeds.len(),
        "different seeds give different worlds"
    );
}

#[test]
fn a_session_survives_a_failing_tick_and_keeps_its_last_snapshot() {
    let session = Session::spawn(sim_with(SEED, Fault::Error), fast_config()).unwrap();
    session.step(3).unwrap();
    wait_for("the first ticks", || session.latest().tick == 3);
    session.step(100).unwrap();
    wait_for("the session to halt", || {
        matches!(session.status(), Status::Halted(_))
    });
    match session.status() {
        Status::Halted(HaltReason::TickFailed { tick, message }) => {
            assert_eq!(tick, FAULT_TICK);
            assert!(message.contains("scripted failure"), "message: {message}");
        }
        other => panic!("unexpected status: {other:?}"),
    }
    // The failed frame published nothing: readers keep the last complete boundary.
    let published = session.latest();
    assert_eq!(published.tick, 3);
    assert_eq!(published.hash, reference_hash(SEED, 3));
    // Halted: commands are refused, the thread is still serving readers.
    let refused = session.submit(
        Issuer(1),
        1,
        Grant {
            region: 0,
            amount: 5,
        },
    );
    assert_eq!(refused.unwrap_err(), parva_host::SubmitError::Halted);
    assert!(!session.is_finished());
    let sim = session.stop().unwrap();
    assert!(sim.is_halted());
    assert_eq!(sim.hash_log().entries().len() as u64, FAULT_TICK);
}

#[test]
fn a_session_survives_a_panicking_tick() {
    let session = Session::spawn(sim_with(SEED, Fault::Panic), fast_config()).unwrap();
    session.step(100).unwrap();
    wait_for("the session to halt", || {
        matches!(session.status(), Status::Halted(_))
    });
    match session.status() {
        Status::Halted(HaltReason::Panicked { tick, message }) => {
            assert_eq!(tick, FAULT_TICK);
            assert!(message.contains("scripted panic"), "message: {message}");
        }
        other => panic!("unexpected status: {other:?}"),
    }
    assert_eq!(
        session.latest().tick,
        0,
        "nothing was published after the first frame halted"
    );
    assert!(session.stop().is_ok(), "the thread itself did not die");
}

#[test]
fn frames_are_bounded_by_the_tick_budget_and_the_catch_up_limit() {
    let config = HostConfig {
        speed: Speed::running(1_000).unwrap(),
        max_ticks_per_frame: 4,
        max_catch_up_ticks: 10,
        frame_budget: Duration::from_secs(60),
        ..HostConfig::default()
    };
    let mut host = Host::new(sim(SEED), config).unwrap();
    // One simulated second owes 1000 ticks; the debt is capped at 10 and the
    // frame runs only 4 of them.
    let first = host.frame(Duration::from_secs(1));
    assert_eq!(first.dropped_ticks, 990);
    assert_eq!(first.ticks_run, 4);
    assert!(first.published);
    let second = host.frame(Duration::ZERO);
    assert_eq!(second.ticks_run, 4);
    let third = host.frame(Duration::ZERO);
    assert_eq!(third.ticks_run, 2, "the rest of the capped debt");
    let idle = host.frame(Duration::ZERO);
    assert_eq!(idle.ticks_run, 0);
    assert!(!idle.published);
    assert_eq!(host.sim().tick(), 10);
    let metrics = host.metrics();
    assert_eq!(metrics.ticks, 10);
    assert_eq!(metrics.ticks_dropped, 990);
    assert_eq!(metrics.frames, 4);
}

#[test]
fn a_spent_time_budget_ends_a_frame_after_at_least_one_tick() {
    let config = HostConfig {
        speed: Speed::running(1_000).unwrap(),
        max_ticks_per_frame: 1_000,
        max_catch_up_ticks: 1_000,
        frame_budget: Duration::ZERO,
        ..HostConfig::default()
    };
    let mut host = Host::new(sim(SEED), config).unwrap();
    let report = host.frame(Duration::from_secs(1));
    assert_eq!(
        report.ticks_run, 1,
        "progress is guaranteed, then the budget cuts in"
    );
    assert!(report.over_budget);
    assert_eq!(host.metrics().frames_over_budget, 1);
}

#[test]
fn a_paused_host_runs_only_what_it_is_asked_to_step() {
    let mut host = Host::new(sim(SEED), unbudgeted()).unwrap();
    assert_eq!(host.frame(Duration::from_secs(10)).ticks_run, 0);
    host.step(20);
    let mut total = 0;
    for _ in 0..5 {
        total += host.frame(Duration::ZERO).ticks_run;
    }
    assert_eq!(total, 20);
    assert_eq!(host.sim().tick(), 20);
    host.set_speed(Speed::Paused);
    assert_eq!(host.status(), Status::Paused);
}

#[test]
fn published_snapshots_are_readable_while_the_simulation_moves_on() {
    let mut host = Host::new(sim(SEED), HostConfig::default()).unwrap();
    let view = host.view();
    let before = view.latest();
    assert_eq!(before.tick, 0);
    host.step(40);
    while host.has_work() {
        host.frame(Duration::ZERO);
    }
    let after = view.latest();
    assert_eq!(after.tick, 40);
    assert!(after.sequence > before.sequence);
    // The old snapshot is still the world at tick 0.
    assert_eq!(before.snapshot.tick(), 0);
    assert_ne!(before.hash, after.hash);
}

#[test]
fn metrics_count_tables_that_changed_between_publications() {
    let mut host = Host::new(sim(SEED), unbudgeted()).unwrap();
    host.step(3);
    host.frame(Duration::ZERO);
    let metrics = host.metrics();
    assert_eq!(metrics.ticks, 3);
    // The income system writes `region`; `ledger` is untouched. The tick counter
    // is part of the world hash, not of a table hash.
    assert_eq!(metrics.tables_changed_last, 1);
    assert!(metrics.effects_applied > 0);
}

#[test]
fn a_measured_run_times_every_system_stage_and_counts_changed_chunks() {
    let mut sim = sim(SEED);
    let report = run_headless(
        &mut sim,
        &HeadlessOptions::new(Until::Ticks(200)).measured(true),
    )
    .unwrap();
    let metrics = &report.metrics;

    // `income` decides and applies its effects on every tick.
    let stages: Vec<(&str, parva_sim::Stage, u64)> = metrics
        .systems
        .iter()
        .map(|entry| (entry.name, entry.stage, entry.time.count))
        .collect();
    assert_eq!(
        stages,
        vec![
            ("income", parva_sim::Stage::Decide, 200),
            ("income", parva_sim::Stage::Effects, 200),
        ]
    );
    for entry in &metrics.systems {
        assert!(entry.time.p50_ns <= entry.time.p99_ns);
        assert!(entry.time.p99_ns <= entry.time.max_ns);
    }

    // Every tick pays income into the region table: at least one chunk changes.
    assert_eq!(metrics.chunks_changed.count, 200);
    assert!(metrics.chunks_changed.p50 >= 1);
    assert!(metrics.chunks_changed.max <= metrics.chunks_total);
    assert!(metrics.chunks_changed_total >= 200);

    // Measuring does not change the state, and the observer is removed again.
    assert_eq!(report.final_hash, reference_hash(SEED, 200));
    assert!(!sim.has_observer());

    // An untimed run reports none of it.
    let mut quiet = common::sim(SEED);
    let untimed = run_headless(&mut quiet, &HeadlessOptions::new(Until::Ticks(50))).unwrap();
    assert!(untimed.metrics.systems.is_empty());
    assert_eq!(untimed.metrics.chunks_changed.count, 0);
}

#[test]
fn a_measured_run_puts_back_the_observer_it_found() {
    use parva_sim::TickObserver;
    struct Mine;
    impl TickObserver for Mine {}

    let mut sim = sim(SEED);
    sim.set_observer(Box::new(Mine));
    run_headless(
        &mut sim,
        &HeadlessOptions::new(Until::Ticks(5)).measured(true),
    )
    .unwrap();
    assert!(sim.has_observer(), "the caller's observer is restored");
}

#[test]
fn a_host_reports_system_times_and_changed_chunks_per_publication() {
    let mut host = Host::new(sim(SEED), unbudgeted()).unwrap();
    host.step(10);
    host.frame(Duration::ZERO);
    let metrics = host.metrics();
    assert_eq!(metrics.systems.len(), 2);
    assert!(metrics.systems.iter().all(|entry| entry.time.count == 10));
    assert_eq!(metrics.chunks_changed.count, 1, "one publication");
    assert!(metrics.chunks_changed.last >= 1);
    assert_eq!(metrics.chunks_changed.last, metrics.chunks_changed_total);
    assert!(metrics.chunks_total >= 1);
    // Timing can be switched off.
    let config = HostConfig {
        time_systems: false,
        ..unbudgeted()
    };
    let mut quiet = Host::new(sim(SEED), config).unwrap();
    quiet.step(5);
    quiet.frame(Duration::ZERO);
    assert!(quiet.metrics().systems.is_empty());
    assert!(!quiet.sim().has_observer());
}

#[test]
fn a_host_does_not_silently_drop_the_observer_a_game_installed() {
    use parva_sim::TickObserver;
    struct Mine;
    impl TickObserver for Mine {}

    let mut watched = sim(SEED);
    watched.set_observer(Box::new(Mine));
    let error = Host::new(watched, unbudgeted()).unwrap_err();
    assert!(
        matches!(error, parva_host::HostError::InvalidConfig(_)),
        "{error}"
    );

    // Without system timing the game's observer stays, and stays on `stop`.
    let mut watched = sim(SEED);
    watched.set_observer(Box::new(Mine));
    let config = HostConfig {
        time_systems: false,
        ..unbudgeted()
    };
    let session = Session::spawn(watched, config).unwrap();
    assert!(session.stop().unwrap().has_observer());

    // The host's own timer is taken out again when the simulation is handed back.
    let session = Session::spawn(sim(SEED), unbudgeted()).unwrap();
    assert!(!session.stop().unwrap().has_observer());
    let host = Host::new(sim(SEED), unbudgeted()).unwrap();
    assert!(!host.into_sim().has_observer());
}
