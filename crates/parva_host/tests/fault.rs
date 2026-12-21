//! Fault injection: a chosen tick fails on purpose, the host halts as it does
//! for a real failure, and what follows a halt can be tested against any game.

mod common;

use std::time::Duration;

use parva_host::{
    FaultKind, FaultPlan, HaltReason, Host, HostConfig, Session, Speed, Status, SubmitError,
    TimelineConfig,
};
use parva_sim::Issuer;

use common::*;

const SEED: u64 = 11;

fn host() -> Host {
    Host::new(sim(SEED), HostConfig::default()).unwrap()
}

fn run_frames(host: &mut Host, ticks: u64) {
    host.step(ticks);
    while host.has_work() {
        host.frame(Duration::ZERO);
    }
}

#[test]
fn an_injected_panic_halts_the_host_and_keeps_the_last_complete_snapshot() {
    let mut host = host();
    host.inject_fault(FaultPlan::panic_at(5));
    assert_eq!(host.pending_fault(), Some(FaultPlan::panic_at(5)));

    run_frames(&mut host, 3);
    assert_eq!(host.view().latest().tick, 3);
    run_frames(&mut host, 10);

    match host.status() {
        Status::Halted(HaltReason::Panicked { tick, message }) => {
            assert_eq!(tick, 5);
            assert!(
                message.contains("injected Panic fault at tick 5"),
                "{message}"
            );
        }
        other => panic!("unexpected status: {other:?}"),
    }
    // The frame that halted published nothing; the readers' snapshot is the last
    // complete boundary, which a reference run reproduces.
    let published = host.view().latest();
    assert_eq!(published.tick, 3);
    assert_eq!(published.hash, reference_hash(SEED, 3));
    assert_eq!(host.pending_fault(), None, "a fired plan is spent");
    assert_eq!(
        host.view().submit(
            Issuer(1),
            1,
            Grant {
                region: 0,
                amount: 1
            }
        ),
        Err(SubmitError::Halted)
    );
}

#[test]
fn an_injected_error_halts_with_a_tick_failure() {
    let mut host = host();
    host.inject_fault(FaultPlan::new(2, FaultKind::Error));
    run_frames(&mut host, 10);
    match host.status() {
        Status::Halted(HaltReason::TickFailed { tick, message }) => {
            assert_eq!(tick, 2);
            assert!(
                message.contains("injected Error fault at tick 2"),
                "{message}"
            );
        }
        other => panic!("unexpected status: {other:?}"),
    }
    assert_eq!(host.sim().tick(), 2);
}

#[test]
fn a_plan_for_a_tick_never_reached_stays_pending_until_cleared() {
    let mut host = host();
    host.inject_fault(FaultPlan::error_at(100));
    run_frames(&mut host, 10);
    assert_eq!(host.status(), Status::Paused);
    assert_eq!(host.pending_fault(), Some(FaultPlan::error_at(100)));
    host.clear_fault();
    assert_eq!(host.pending_fault(), None);
    run_frames(&mut host, 100);
    assert_eq!(host.status(), Status::Paused);
    assert_eq!(host.view().latest().hash, reference_hash(SEED, 110));
}

#[test]
fn a_run_without_a_plan_is_the_run_it_always_was() {
    let mut with_hook_idle = host();
    with_hook_idle.inject_fault(FaultPlan::panic_at(1_000));
    run_frames(&mut with_hook_idle, 50);
    assert_eq!(
        with_hook_idle.view().latest().hash,
        reference_hash(SEED, 50)
    );
}

#[test]
fn seeking_back_recovers_from_an_injected_fault_and_the_rerun_matches() {
    let mut host = host();
    host.enable_timeline(TimelineConfig::default()).unwrap();
    host.inject_fault(FaultPlan::panic_at(7));
    run_frames(&mut host, 20);
    assert!(matches!(host.status(), Status::Halted(_)));

    host.seek(4).unwrap();
    assert_eq!(host.status(), Status::Paused);
    run_frames(&mut host, 16);
    assert_eq!(host.status(), Status::Paused, "the plan was spent");
    assert_eq!(host.view().latest().tick, 20);
    assert_eq!(host.view().latest().hash, reference_hash(SEED, 20));
}

#[test]
fn a_session_takes_a_plan_and_survives_the_failure() {
    let session = Session::spawn(
        sim(SEED),
        HostConfig {
            speed: Speed::Paused,
            frame_interval: Duration::from_millis(1),
            ..HostConfig::default()
        },
    )
    .unwrap();
    session.inject_fault(FaultPlan::panic_at(6)).unwrap();
    session.step(100).unwrap();
    let started = parva_host::Stopwatch::start();
    while !matches!(session.status(), Status::Halted(_)) {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the session never halted"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!session.is_finished(), "the thread outlived the panic");
    let sim = session.stop().unwrap();
    assert_eq!(sim.tick(), 6);
}
