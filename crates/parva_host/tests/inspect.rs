//! `Session::inspect`: a read-only look at the running host. It reads the simulation's logs and the
//! timeline without stopping the session, and changes nothing: not the world hash, not the command
//! log, not the queue, not the session.

mod common;

use std::time::Duration;

use parva_host::{Host, HostConfig, HostError, Session, Speed, Stopwatch, TimelineConfig};
use parva_sim::Issuer;

use common::*;

const SEED: u64 = 7;

fn wait_until(mut done: impl FnMut() -> bool) {
    let started = Stopwatch::start();
    while !done() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the condition never held"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn paused_session() -> Session {
    let mut host = Host::new(sim(SEED), HostConfig::default()).unwrap();
    host.set_speed(Speed::Paused);
    host.enable_timeline(TimelineConfig {
        interval: 10,
        ..TimelineConfig::default()
    })
    .unwrap();
    Session::spawn_host(host).unwrap()
}

fn run(session: &Session, ticks: u64) {
    let target = session.latest().tick + ticks;
    session.step(ticks).unwrap();
    wait_until(|| session.latest().tick >= target);
}

#[test]
fn a_read_sees_the_logs_and_the_timeline_of_the_running_host() {
    let session = paused_session();
    session
        .submit(
            Issuer(1),
            1,
            Grant {
                region: 2,
                amount: 5,
            },
        )
        .unwrap();
    run(&session, 30);

    let (tick, commands, hashes, keyframes) = session
        .inspect(|host| {
            let sim = host.sim();
            (
                sim.tick(),
                sim.command_log().len(),
                sim.hash_log().len(),
                host.timeline()
                    .map(|t| t.keyframe_ticks().collect::<Vec<_>>()),
            )
        })
        .unwrap();
    assert_eq!(tick, 30);
    assert_eq!(commands, 1);
    assert_eq!(hashes, 30);
    assert_eq!(keyframes, Some(vec![0, 10, 20, 30]));
}

#[test]
fn reading_changes_nothing_and_leaves_the_run_byte_for_byte_the_same() {
    // Two sessions run the same commands to the same tick; one is read between every step.
    let plain = paused_session();
    let read = paused_session();
    for session in [&plain, &read] {
        session
            .submit(
                Issuer(1),
                1,
                Grant {
                    region: 2,
                    amount: 9,
                },
            )
            .unwrap();
    }
    for _ in 0..12 {
        run(&plain, 5);
        run(&read, 5);
        let before = read.latest().hash;
        for _ in 0..3 {
            let (tick, hash) = read
                .inspect(|host| (host.sim().tick(), host.sim().world().hash()))
                .unwrap();
            assert_eq!(tick, read.latest().tick);
            assert_eq!(hash, before, "a read does not move the world hash");
        }
    }
    let summary = |session: &Session| {
        session
            .inspect(|host| {
                (
                    host.sim().tick(),
                    host.sim().world().hash(),
                    host.sim().command_log().hash(),
                    host.sim().hash_log().entries().to_vec(),
                    host.sim().pending_commands(),
                )
            })
            .unwrap()
    };
    assert_eq!(summary(&plain), summary(&read));
    assert_eq!(read.latest().hash, plain.latest().hash);
}

#[test]
fn a_read_does_not_restart_the_session_or_close_its_queue() {
    let session = paused_session();
    let view = session.view().clone();
    for _ in 0..5 {
        session.inspect(|host| host.sim().tick()).unwrap();
    }
    // The same view still submits: a restart would have closed its queue.
    view.submit(
        Issuer(1),
        1,
        Grant {
            region: 0,
            amount: 1,
        },
    )
    .expect("the queue is open");
    run(&session, 2);
    assert_eq!(session.latest().tick, 2);
    assert!(!session.is_finished());
}

#[test]
fn a_read_that_panics_is_reported_and_the_session_carries_on() {
    let session = paused_session();
    let error = session
        .inspect(|_| -> u8 { panic!("the read broke") })
        .unwrap_err();
    assert!(
        matches!(&error, HostError::Inspect(message) if message.contains("the read broke")),
        "{error:?}"
    );
    run(&session, 3);
    assert_eq!(session.inspect(|host| host.sim().tick()).unwrap(), 3);
}

#[test]
fn a_read_works_while_the_session_runs() {
    let mut host = Host::new(sim(SEED), HostConfig::default()).unwrap();
    host.set_speed(Speed::running(500).unwrap());
    let session = Session::spawn_host(host).unwrap();
    wait_until(|| session.latest().tick >= 10);
    let tick = session.inspect(|host| host.sim().tick()).unwrap();
    assert!(tick >= 10);
    // The read ran between frames: the world it saw is at a tick boundary, and the session kept running.
    wait_until(|| session.latest().tick > tick);
}

#[test]
fn a_posted_read_answers_later_and_a_panic_in_it_only_drops_the_answer() {
    let session = paused_session();
    run(&session, 3);
    let (reply, answer) = std::sync::mpsc::channel();
    session
        .post_read(move |host| {
            let _ = reply.send(host.sim().tick());
        })
        .unwrap();
    assert_eq!(answer.recv_timeout(Duration::from_secs(30)), Ok(3));

    let (reply, answer) = std::sync::mpsc::channel::<u64>();
    session
        .post_read(move |_| {
            let _reply = reply;
            panic!("the read broke");
        })
        .unwrap();
    assert!(matches!(
        answer.recv_timeout(Duration::from_secs(30)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    ));
    run(&session, 2);
}

#[test]
fn the_speed_follows_the_requests_and_a_seek() {
    let session = paused_session();
    let view = session.view().clone();
    assert_eq!(view.speed(), Speed::Paused);
    let fast = Speed::running(200).unwrap();
    session.set_speed(fast).unwrap();
    // The request shows at once.
    assert_eq!(view.speed(), fast);
    wait_until(|| session.latest().tick >= 10);
    session.seek(5).unwrap();
    wait_until(|| view.speed() == Speed::Paused);
    assert_eq!(session.inspect(|host| host.sim().tick()).unwrap(), 5);
}
