//! Simulation -> presentation notifications ride on the publication (ADR-009):
//! the host collects what the simulation raised since the last one.

#![allow(missing_docs)]

use std::sync::Arc;
use std::time::Duration;

use parva_host::{Host, HostConfig};
use parva_sim::{
    Access, ApplyCtx, DayCalendar, DenialValue, Notification, Schedule, SimBuilder, SimConfig,
    SystemError, SystemSpec, World,
};

/// Every tick: "tick.passed" with the tick as its parameter.
fn announce(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let tick = ctx.tick();
    ctx.notify(Notification::new("tick.passed").param(
        "tick",
        DenialValue::Int(i64::try_from(tick).unwrap_or(i64::MAX)),
    ));
    Ok(())
}

fn host(max_notifications: u32) -> Host {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(SimConfig {
        max_notifications,
        ..SimConfig::default()
    });
    builder
        .add_system(SystemSpec::exclusive(
            "announce",
            Schedule::daily(),
            Access::new(),
            announce,
        ))
        .unwrap();
    let sim = builder.build(World::new()).unwrap();
    Host::new(sim, HostConfig::default()).unwrap()
}

fn ticks_of(host: &Host) -> Vec<i64> {
    host.view()
        .latest()
        .notifications
        .iter()
        .map(|note| match note.params[0].1 {
            DenialValue::Int(tick) => tick,
            _ => -1,
        })
        .collect()
}

fn run(host: &mut Host, ticks: u64) {
    host.step(ticks);
    host.frame(Duration::ZERO);
}

#[test]
fn a_publication_carries_the_notifications_since_the_previous_one() {
    let mut host = host(64);
    let first = host.view().latest();
    assert!(
        first.notifications.is_empty(),
        "nothing before the first tick"
    );

    run(&mut host, 3);
    let second = host.view().latest();
    assert_eq!(second.sequence, first.sequence + 1);
    assert_eq!(ticks_of(&host), [0, 1, 2]);
    assert_eq!(second.notifications[0].key, "tick.passed");
    assert_eq!(second.notifications[0].tick, 0);
    assert_eq!(second.dropped_notifications, 0);

    run(&mut host, 2);
    assert_eq!(ticks_of(&host), [3, 4], "only what is new");
}

#[test]
fn a_frame_without_ticks_publishes_nothing_and_keeps_the_notifications_for_the_next() {
    let mut host = host(64);
    run(&mut host, 1);
    let before = host.view().latest();
    host.frame(Duration::ZERO);
    let after = host.view().latest();
    assert_eq!(before.sequence, after.sequence);
    assert_eq!(ticks_of(&host), [0]);
}

#[test]
fn overflow_drops_the_oldest_and_counts_them() {
    let mut host = host(2);
    run(&mut host, 5);
    let published = host.view().latest();
    assert_eq!(ticks_of(&host), [3, 4]);
    assert_eq!(published.dropped_notifications, 3);

    run(&mut host, 1);
    let next = host.view().latest();
    assert_eq!(next.dropped_notifications, 0, "the counter starts over");
    assert_eq!(ticks_of(&host), [5]);
}

#[test]
fn notifications_do_not_reach_the_world_hash() {
    let mut loud = host(64);
    let mut quiet = host(0);
    run(&mut loud, 4);
    run(&mut quiet, 4);
    assert_eq!(loud.view().latest().hash, quiet.view().latest().hash);
    assert_eq!(quiet.view().latest().dropped_notifications, 4);
    assert!(quiet.view().latest().notifications.is_empty());
}
