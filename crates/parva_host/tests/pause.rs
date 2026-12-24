//! A host with a pause condition stops at the very tick something new waits, at any speed and
//! with nobody looking, and changes nothing of the simulation by it.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use parva_host::{
    FaultKind, FaultPlan, HeadlessOptions, Hold, Host, HostConfig, PauseCondition, PauseMemory,
    Session, Speed, Status, TimelineConfig, Until, run_headless,
};
use parva_save::{SaveOptions, encode_sim};
use parva_sim::{Fx, RowId, World};

use common::*;

const SEED: u64 = 0x5A15E;
/// A region waits once it is this rich. Only the open ones get richer, so they cross on
/// different ticks.
const RICH: i64 = 40;

fn rich(world: &World, keys: &mut BTreeSet<u64>) {
    let Some(regions) = world.table::<RegionTable>() else {
        return;
    };
    for id in regions.ids() {
        if regions
            .get_wealth(id)
            .is_some_and(|wealth| wealth >= Fx::from_int(RICH))
        {
            keys.insert(id.to_raw());
        }
    }
}

fn condition() -> PauseCondition {
    PauseCondition::new(rich)
}

/// The first `count` ticks at which something new waits, with what is new, from a direct run.
fn arrivals(count: usize) -> Vec<(u64, Vec<u64>)> {
    let condition = condition();
    let mut sim = sim(SEED);
    let mut seen = condition.waiting(sim.world());
    let mut arrivals = Vec::new();
    while arrivals.len() < count {
        assert!(sim.tick() < 200, "the regions do not get rich");
        sim.step().unwrap();
        let waiting = condition.waiting(sim.world());
        let new: Vec<u64> = waiting.difference(&seen).copied().collect();
        if !new.is_empty() {
            arrivals.push((sim.tick(), new));
        }
        seen = waiting;
    }
    arrivals
}

fn host_config() -> HostConfig {
    HostConfig {
        time_systems: false,
        ..HostConfig::default()
    }
}

fn watched_host() -> Host {
    let mut host = Host::new(sim(SEED), host_config()).unwrap();
    host.set_pause_condition(Some(condition()), PauseMemory::default());
    host
}

/// Runs frames until the host has no work left.
fn settle(host: &mut Host) {
    for _ in 0..1000 {
        if !host.has_work() {
            return;
        }
        host.frame(Duration::from_secs(1));
    }
    panic!("the host does not come to rest");
}

fn held(host: &Host) -> Hold {
    match host.status() {
        Status::Held(hold) => hold,
        other => panic!("not held: {other:?}"),
    }
}

fn speed(rate: u32) -> Speed {
    Speed::running(rate).unwrap()
}

#[test]
fn stepping_stops_at_the_tick_something_new_waits_and_drops_the_rest() {
    let first = arrivals(1).remove(0);
    let mut host = watched_host();
    host.step(150);
    settle(&mut host);

    assert_eq!(host.sim().tick(), first.0);
    assert_eq!(
        held(&host),
        Hold {
            tick: first.0,
            keys: first.1,
            resume: Speed::Paused
        }
    );
    // The tick it stopped at is published, and the other steps are gone.
    assert_eq!(host.view().latest().tick, first.0);
    assert!(!host.has_work());
    assert_eq!(host.frame(Duration::from_secs(60)).ticks_run, 0);
    assert_eq!(host.sim().world().hash(), reference_hash(SEED, first.0));
}

#[test]
fn a_running_host_stops_at_that_tick_and_runs_on_without_stopping_for_the_same() {
    let arrivals = arrivals(2);
    let mut host = watched_host();
    host.set_speed(speed(480));
    settle(&mut host);
    assert_eq!(host.sim().tick(), arrivals[0].0);
    assert_eq!(host.view().speed(), Speed::Paused);
    assert_eq!(held(&host).resume, speed(480));

    // Setting the speed ends the hold; what already waits does not stop the host again.
    host.set_speed(speed(480));
    assert_eq!(host.status(), Status::Running);
    assert!(host.pause_memory().hold.is_none());
    settle(&mut host);
    assert_eq!(host.sim().tick(), arrivals[1].0);
    assert_eq!(held(&host).keys, arrivals[1].1);
}

#[test]
fn a_hold_that_is_stepped_past_keeps_the_speed_to_go_back_to() {
    let arrivals = arrivals(2);
    let mut host = watched_host();
    host.set_speed(speed(30));
    settle(&mut host);
    host.step(150);
    settle(&mut host);

    assert_eq!(host.sim().tick(), arrivals[1].0);
    let hold = held(&host);
    assert_eq!(hold.tick, arrivals[0].0);
    assert_eq!(hold.resume, speed(30));
    let mut keys = [arrivals[0].1.clone(), arrivals[1].1.clone()].concat();
    keys.sort_unstable();
    assert_eq!(hold.keys, keys);
}

#[test]
fn a_speed_asked_for_without_having_seen_the_hold_leaves_it_in_force() {
    let first = arrivals(1).remove(0).0;
    let mut host = watched_host();
    host.set_speed(speed(480));
    settle(&mut host);
    let shown = held(&host);

    // Asked at a game that looked as running: nothing shown, or an earlier stop.
    let earlier = Hold {
        tick: shown.tick - 1,
        ..shown.clone()
    };
    for (asked, known) in [
        (speed(8), None),
        (speed(30), Some(&earlier)),
        (Speed::Paused, None),
    ] {
        host.request_speed(asked, known);
        assert_eq!(held(&host).resume, asked);
        assert_eq!(host.view().speed(), Speed::Paused);
        assert_eq!(host.frame(Duration::from_secs(1)).ticks_run, 0);
    }
    assert_eq!(host.sim().tick(), first);

    // Asked by somebody who saw it, whatever speed it goes back to by now.
    host.request_speed(speed(8), Some(&shown));
    assert_eq!(host.status(), Status::Running);
    assert_eq!(host.view().speed(), speed(8));

    // With no hold in force it sets the speed.
    host.request_speed(speed(30), None);
    assert_eq!(host.view().speed(), speed(30));
}

#[test]
fn the_condition_changes_nothing_of_the_simulation() {
    let end = arrivals(3)[2].0 + 5;
    let bytes = |watched: bool| {
        let mut host = Host::new(sim(SEED), host_config()).unwrap();
        if watched {
            host.set_pause_condition(Some(condition()), PauseMemory::default());
        }
        host.view()
            .submit(
                parva_sim::Issuer(1),
                1,
                Grant {
                    region: 2,
                    amount: 3,
                },
            )
            .unwrap();
        let mut holds = 0;
        while host.sim().tick() < end {
            host.step(end - host.sim().tick());
            settle(&mut host);
            holds += u32::from(matches!(host.status(), Status::Held(_)));
        }
        let sim = host.into_sim();
        let save = encode_sim(&sim, &identity(), &registry(), &SaveOptions::default()).unwrap();
        (
            holds,
            sim.world().hash(),
            sim.command_log().hash(),
            sim.hash_log().entries().to_vec(),
            save,
        )
    };
    let (watched, plain) = (bytes(true), bytes(false));
    assert!(watched.0 >= 2, "the watched run was held");
    assert_eq!(plain.0, 0);
    assert_eq!(watched.1, plain.1);
    assert_eq!(watched.2, plain.2);
    assert_eq!(watched.3, plain.3);
    assert!(watched.4 == plain.4, "the saves differ");
}

#[test]
fn a_condition_set_while_something_waits_pauses_a_running_host_unless_it_was_seen() {
    let arrivals = arrivals(2);
    let first = arrivals[0].0;
    let rich_sim = || {
        let mut sim = sim(SEED);
        sim.run(first).unwrap();
        sim
    };
    let config = HostConfig {
        speed: speed(8),
        ..host_config()
    };

    let mut host = Host::new(rich_sim(), config.clone()).unwrap();
    host.set_pause_condition(Some(condition()), PauseMemory::default());
    assert_eq!(held(&host).resume, speed(8));
    assert_eq!(host.frame(Duration::from_secs(10)).ticks_run, 0);
    let memory = host.pause_memory().clone();

    // A host that takes its place keeps the hold, and does not pause again when it runs.
    let paused = HostConfig {
        speed: Speed::Paused,
        ..config.clone()
    };
    let mut next = Host::new(rich_sim(), paused).unwrap();
    next.set_pause_condition(Some(condition()), memory.clone());
    assert_eq!(held(&next).resume, speed(8));
    let mut running = Host::new(rich_sim(), config.clone()).unwrap();
    running.set_pause_condition(Some(condition()), memory);
    assert_eq!(running.status(), Status::Running);

    // Removing the condition releases a held host, which stays paused.
    next.set_pause_condition(None, PauseMemory::default());
    assert_eq!(next.status(), Status::Paused);
    assert!(next.pause_memory().seen.is_empty());

    // Set while the host is paused: what waits then does not stop it when it runs.
    let mut quiet = Host::new(rich_sim(), host_config()).unwrap();
    quiet.set_pause_condition(Some(condition()), PauseMemory::default());
    assert_eq!(quiet.status(), Status::Paused);
    quiet.set_speed(speed(8));
    settle(&mut quiet);
    assert_eq!(quiet.sim().tick(), arrivals[1].0);
    assert_eq!(held(&quiet).keys, arrivals[1].1);
}

#[test]
fn a_seek_counts_what_waits_at_its_target_as_seen() {
    let arrivals = arrivals(2);
    let first = arrivals[0].0;
    let mut host = watched_host();
    host.enable_timeline(TimelineConfig::default()).unwrap();
    host.set_speed(speed(480));
    settle(&mut host);

    // Back to before it: the same thing waits anew.
    host.seek(first - 1).unwrap();
    assert_eq!(host.status(), Status::Paused);
    assert!(host.pause_memory().hold.is_none());
    host.set_speed(speed(480));
    settle(&mut host);
    assert_eq!(host.sim().tick(), first);
    assert_eq!(held(&host).tick, first);

    // To the tick itself: it is there already, and running on goes to the next.
    host.seek(first).unwrap();
    assert_eq!(host.status(), Status::Paused);
    host.set_speed(speed(480));
    settle(&mut host);
    assert_eq!(host.sim().tick(), arrivals[1].0);
}

#[test]
fn a_failed_tick_halts_as_always_and_a_seek_from_it_holds_again() {
    let first = arrivals(1).remove(0).0;
    let mut host = watched_host();
    host.enable_timeline(TimelineConfig::default()).unwrap();
    host.inject_fault(FaultPlan::new(first - 1, FaultKind::Error));
    host.step(150);
    settle(&mut host);
    assert!(matches!(host.status(), Status::Halted(_)), "{host:?}");

    host.seek(0).unwrap();
    host.set_speed(speed(480));
    settle(&mut host);
    assert_eq!(held(&host).tick, first);
}

#[test]
fn a_headless_run_of_the_same_simulation_does_not_stop() {
    let end = arrivals(2)[1].0 + 3;
    let mut host = watched_host();
    host.step(end);
    settle(&mut host);
    assert!(host.sim().tick() < end);

    let mut sim = host.into_sim();
    let report = run_headless(&mut sim, &HeadlessOptions::new(Until::Tick(end))).unwrap();
    assert_eq!(report.end_tick, end);
    assert_eq!(report.final_hash, reference_hash(SEED, end));
}

#[test]
fn a_condition_that_panics_is_removed_and_the_host_runs_on() {
    let mut host = Host::new(sim(SEED), host_config()).unwrap();
    host.set_pause_condition(
        Some(PauseCondition::new(|world, _| {
            assert!(world.tick() < 3, "scripted");
        })),
        PauseMemory::default(),
    );
    host.step(10);
    settle(&mut host);
    assert_eq!(host.sim().tick(), 10);
    assert_eq!(host.status(), Status::Paused);
}

#[test]
fn a_session_nobody_reads_stops_at_the_tick_at_the_highest_speed() {
    let first = arrivals(1).remove(0);
    let mut host = Host::new(sim(SEED), host_config()).unwrap();
    host.set_pause_condition(Some(condition()), PauseMemory::default());
    let session = Session::spawn_host(host).unwrap();
    session.set_speed(speed(480)).unwrap();

    // Nothing reads the session meanwhile: what a minimised window does to its game.
    std::thread::sleep(Duration::from_millis(1500));

    match session.status() {
        Status::Held(hold) => assert_eq!((hold.tick, hold.keys), (first.0, first.1.clone())),
        other => panic!("{other:?}"),
    }
    assert_eq!(session.latest().tick, first.0);
    // A request from somebody who was not shown the hold does not read as running even for a
    // moment, and does not end it.
    session.request_speed(speed(8), None).unwrap();
    assert_eq!(session.view().speed(), Speed::Paused);
    let stopped = session.stop_for_restart().unwrap();
    assert_eq!(stopped.sim.tick(), first.0);
    assert_eq!(stopped.pause.hold.map(|hold| hold.resume), Some(speed(8)));
}
