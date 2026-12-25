//! The timeline: seeking to tick N reaches the state a direct run to tick N
//! reaches, going on from a rewound state re-lives history, a new command forks
//! it, and thinning keeps the cost bounded without costing a seek its answer.

mod common;

use std::sync::Arc;
use std::time::Duration;

use parva_host::{
    Host, HostConfig, HostError, SeekError, Session, Status, Timeline, TimelineConfig,
    TimelineError,
};
use parva_sim::{
    CanonWriter, Command, CommandOutcome, CommandRecord, Issuer, Resource, Sim, TickError, Writer,
};

use common::*;

const SEED: u64 = 0x71AE;

/// A command to feed at its tick.
#[derive(Clone)]
struct Planned {
    tick: u64,
    issuer: u32,
    seq: u64,
    grant: Grant,
}

impl Planned {
    fn record(&self) -> CommandRecord {
        let mut payload = CanonWriter::new_vec();
        self.grant.encode(&mut payload);
        CommandRecord {
            tick: self.tick,
            issuer: Issuer(self.issuer),
            seq: self.seq,
            kind: Grant::KIND.to_owned(),
            payload: payload.into_inner(),
            outcome: CommandOutcome::Applied,
        }
    }
}

const fn grant(region: u32, amount: i64) -> Grant {
    Grant { region, amount }
}

/// Applied twice, refused once (region 3 is closed, and `submit_record` skips the
/// pre-validation that would stop it), applied again later.
fn plan() -> Vec<Planned> {
    vec![
        Planned {
            tick: 3,
            issuer: 1,
            seq: 1,
            grant: grant(2, 5),
        },
        Planned {
            tick: 45,
            issuer: 1,
            seq: 2,
            grant: grant(4, 7),
        },
        Planned {
            tick: 46,
            issuer: 2,
            seq: 1,
            grant: grant(3, 9),
        },
        Planned {
            tick: 130,
            issuer: 1,
            seq: 3,
            grant: grant(6, 11),
        },
    ]
}

fn fed(mut sim: Sim, plan: &[Planned]) -> Sim {
    for planned in plan {
        sim.submit_record(&planned.record()).unwrap();
    }
    sim
}

/// What a direct run of `ticks` ticks of the plan reaches.
fn reference(plan: &[Planned], ticks: u64) -> Sim {
    let mut sim = fed(sim(SEED), plan);
    sim.run(ticks).unwrap();
    sim
}

/// One step of a driven simulation, the way a host drives it.
fn drive(sim: &mut Sim, timeline: &mut Timeline, ticks: u64) {
    for _ in 0..ticks {
        timeline.before_tick(sim).unwrap();
        sim.step().unwrap();
        timeline.observe(sim);
    }
}

fn config(interval: u64) -> TimelineConfig {
    TimelineConfig {
        interval,
        ..TimelineConfig::default()
    }
}

/// A simulation driven to `ticks` with a timeline watching.
fn driven(plan: &[Planned], ticks: u64, interval: u64) -> (Sim, Timeline) {
    let mut sim = fed(sim(SEED), plan);
    let mut timeline = Timeline::new(&sim, config(interval)).unwrap();
    drive(&mut sim, &mut timeline, ticks);
    (sim, timeline)
}

fn assert_same_state(sim: &Sim, expected: &Sim, what: &str) {
    assert_eq!(sim.tick(), expected.tick(), "{what}: tick");
    assert_eq!(sim.world().hash(), expected.world().hash(), "{what}: hash");
    assert_eq!(
        sim.world().canonical_bytes(),
        expected.world().canonical_bytes(),
        "{what}: bytes"
    );
    assert_eq!(
        sim.hash_log().entries(),
        expected.hash_log().entries(),
        "{what}: hash log"
    );
    assert_eq!(
        sim.command_log().hash(),
        expected.command_log().hash(),
        "{what}: command log"
    );
    assert_eq!(sim.applied_seqs(), expected.applied_seqs(), "{what}: seqs");
}

// --- seek ---------------------------------------------------------------------------

#[test]
fn a_seek_reaches_the_state_a_direct_run_reaches() {
    let plan = plan();
    let (mut sim, mut timeline) = driven(&plan, 200, 30);
    assert_eq!(timeline.head(), 200);

    // Back and forth: before, on and between keyframes, across every command,
    // forward from a rewound state and back to the head.
    for target in [
        100, 0, 1, 29, 30, 31, 77, 130, 131, 46, 47, 45, 199, 200, 200, 3, 4,
    ] {
        let report = timeline.seek(&mut sim, target).unwrap();
        assert_eq!(report.to_tick, target);
        assert_same_state(
            &sim,
            &reference(&plan, target),
            &format!("seek to {target}"),
        );
    }
}

#[test]
fn a_backward_seek_replays_from_the_nearest_keyframe_only() {
    let plan = plan();
    let (mut sim, mut timeline) = driven(&plan, 200, 30);

    let report = timeline.seek(&mut sim, 95).unwrap();
    assert!(report.rewound);
    assert_eq!(report.from_tick, 200);
    assert_eq!(report.replay_from, 90);
    assert_eq!(report.replayed_ticks, 5);

    // Forward from where it is needs no keyframe when none is closer.
    let report = timeline.seek(&mut sim, 110).unwrap();
    assert!(!report.rewound);
    assert_eq!(report.replay_from, 95);
    assert_eq!(report.replayed_ticks, 15);
    assert_same_state(&sim, &reference(&plan, 110), "forward seek");

    // With a keyframe closer than the simulation (120), it starts there.
    let report = timeline.seek(&mut sim, 140).unwrap();
    assert!(report.rewound);
    assert_eq!(report.replay_from, 120);
    assert_eq!(report.replayed_ticks, 20);
    // The command at tick 130 was fed back on the way.
    assert_eq!(report.replayed_commands, 1);
    assert_same_state(
        &sim,
        &reference(&plan, 140),
        "forward seek through a keyframe",
    );

    // A seek to where it is does nothing.
    let report = timeline.seek(&mut sim, 140).unwrap();
    assert_eq!((report.replayed_ticks, report.rewound), (0, false));
}

#[test]
fn seeking_past_what_was_seen_or_before_what_was_kept_is_refused() {
    let mut warm = sim(SEED);
    warm.run(50).unwrap();
    let mut timeline = Timeline::new(&warm, config(10)).unwrap();
    drive(&mut warm, &mut timeline, 20);

    assert_eq!(
        timeline.seek(&mut warm, 71).unwrap_err(),
        SeekError::AheadOfTimeline {
            requested: 71,
            head: 70
        }
    );
    assert_eq!(
        timeline.seek(&mut warm, 10).unwrap_err(),
        SeekError::NoKeyframe {
            requested: 10,
            earliest: 50
        }
    );
    // A refused seek leaves the simulation alone.
    assert_eq!(warm.tick(), 70);
    assert_same_state(&warm, &reference(&[], 70), "after refusals");
    assert!(
        SeekError::NoKeyframe {
            requested: 0,
            earliest: 0
        }
        .leaves_state_intact()
    );
}

#[derive(Debug)]
struct Tag(u8);

impl Resource for Tag {
    const NAME: &'static str = "test.tag";

    fn fingerprint(&self) -> [u8; 32] {
        [self.0; 32]
    }
}

fn sim_with_tag(tag: u8) -> Sim {
    let mut builder = builder(SEED, Fault::None);
    builder.resource(Arc::new(Tag(tag))).unwrap();
    builder.build(test_world()).unwrap()
}

#[test]
fn a_keyframe_of_other_content_is_refused() {
    let mut first = sim_with_tag(1);
    let mut timeline = Timeline::new(&first, config(10)).unwrap();
    drive(&mut first, &mut timeline, 30);

    // The same game built with other resources: its state cannot be replayed from here.
    let mut other = sim_with_tag(2);
    other.run(30).unwrap();
    assert_eq!(
        timeline.seek(&mut other, 12).unwrap_err(),
        SeekError::ContentMismatch
    );
    assert_eq!(other.tick(), 30);
    // The one it was taken from seeks fine.
    timeline.seek(&mut first, 12).unwrap();
    assert_eq!(first.tick(), 12);
}

#[test]
fn the_interval_must_be_at_least_one_tick() {
    let sim = sim(SEED);
    let bad = TimelineConfig {
        interval: 0,
        ..TimelineConfig::default()
    };
    assert!(matches!(
        Timeline::new(&sim, bad),
        Err(TimelineError::InvalidConfig(_))
    ));
}

// --- re-living and forking ----------------------------------------------------------

#[test]
fn going_on_from_a_rewound_state_relives_the_recorded_history() {
    let plan = plan();
    let (mut sim, mut timeline) = driven(&plan, 200, 30);
    let original = reference(&plan, 200);

    timeline.seek(&mut sim, 100).unwrap();
    assert!(timeline.is_rewound(sim.tick()));
    drive(&mut sim, &mut timeline, 100);
    // The command of tick 130 ran again, and nothing was recorded twice.
    assert_same_state(&sim, &original, "relived");
    assert_eq!(timeline.stats().commands, plan.len());
    assert_eq!(timeline.head(), 200);

    // And beyond the old head the timeline just goes on.
    drive(&mut sim, &mut timeline, 20);
    assert_eq!(timeline.head(), 220);
    assert_same_state(&sim, &reference(&plan, 220), "past the old head");
}

#[test]
fn a_new_command_ends_the_recorded_history_after_it() {
    let plan = plan();
    let (mut sim, mut timeline) = driven(&plan, 200, 30);

    timeline.seek(&mut sim, 100).unwrap();
    // A command from outside, as the host hands it over: the future is gone.
    let newcomer = Planned {
        tick: 100,
        issuer: 9,
        seq: 1,
        grant: grant(8, 20),
    };
    sim.submit_record(&newcomer.record()).unwrap();
    timeline.fork(sim.tick());
    assert_eq!(timeline.head(), 100);
    assert!(timeline.keyframe_ticks().all(|tick| tick <= 100));

    drive(&mut sim, &mut timeline, 50);
    // The branch: the old commands before tick 100, the new one, and nothing of
    // the old tick 130.
    let mut branch: Vec<Planned> = plan.iter().filter(|p| p.tick < 100).cloned().collect();
    branch.push(newcomer);
    assert_same_state(&sim, &reference(&branch, 150), "forked");
    assert_eq!(timeline.head(), 150);
    assert_eq!(
        timeline.keyframe_ticks().collect::<Vec<_>>(),
        vec![0, 30, 60, 90, 120, 150]
    );

    // The new branch seeks like any other.
    timeline.seek(&mut sim, 120).unwrap();
    assert_same_state(&sim, &reference(&branch, 120), "seek on the branch");
}

// --- thinning -----------------------------------------------------------------------

/// A timeline of 400 ticks at interval 5 with `budget` and `recent_window`.
fn thinned_run(plan: &[Planned], budget_bytes: u64, recent_window: u64) -> (Sim, Timeline) {
    let mut sim = fed(sim(SEED), plan);
    let mut timeline = Timeline::new(
        &sim,
        TimelineConfig {
            interval: 5,
            budget_bytes,
            recent_window,
        },
    )
    .unwrap();
    drive(&mut sim, &mut timeline, 400);
    (sim, timeline)
}

/// A budget between what the first and the newest keyframe hold alone (the least
/// there can be) and what all of them hold: `1/parts` of the way up.
fn budget_between(plan: &[Planned], parts: u64) -> u64 {
    let (_, full) = thinned_run(plan, u64::MAX, 1_000);
    let (_, least) = thinned_run(plan, 1, 1_000);
    let (floor, ceiling) = (least.stats().held_bytes, full.stats().held_bytes);
    floor + (ceiling - floor) / parts
}

#[test]
fn old_keyframes_thin_out_first_and_a_seek_still_gets_its_answer() {
    let plan = plan();
    let budget = budget_between(&plan, 2);

    let (mut sim, mut timeline) = thinned_run(&plan, budget, 40);
    let stats = timeline.stats();
    assert!(stats.thinned > 0);
    assert!(!stats.over_budget);
    assert!(stats.held_bytes <= budget, "the budget is a ceiling");
    assert_eq!(stats.first_keyframe, 0, "the first keyframe is kept");
    let ticks: Vec<u64> = timeline.keyframe_ticks().collect();
    assert!(ticks.len() < 400 / 5 * 3 / 4, "thinned: {ticks:?}");
    // The old ones went first: everything inside the recent window stays dense.
    let recent: Vec<u64> = ticks.iter().copied().filter(|t| 400 - t <= 40).collect();
    assert_eq!(recent, vec![360, 365, 370, 375, 380, 385, 390, 395, 400]);
    // Older keyframes are further apart the older they are.
    let old: Vec<u64> = ticks.iter().copied().filter(|t| 400 - t > 40).collect();
    let gaps: Vec<u64> = old.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(
        gaps.first() >= gaps.last(),
        "gaps shrink towards the present: {gaps:?}"
    );

    for target in [0, 4, 17, 133, 250, 399, 400, 61] {
        timeline.seek(&mut sim, target).unwrap();
        assert_same_state(
            &sim,
            &reference(&plan, target),
            &format!("thinned, {target}"),
        );
    }
}

#[test]
fn the_budget_is_a_ceiling_even_inside_the_recent_window() {
    let plan = plan();
    // A budget nothing but the first and the newest keyframe can meet, and a
    // window that covers the whole run: old keyframes alone cannot satisfy it.
    let (mut sim, mut timeline) = thinned_run(&plan, 1, 1_000);
    let stats = timeline.stats();
    assert!(
        stats.over_budget,
        "even two keyframes pass a budget of one byte"
    );
    assert_eq!(timeline.keyframe_ticks().collect::<Vec<_>>(), vec![0, 400]);
    for target in [0, 77, 399, 400, 250] {
        timeline.seek(&mut sim, target).unwrap();
        assert_same_state(
            &sim,
            &reference(&plan, target),
            &format!("ceiling, {target}"),
        );
    }

    // And a budget that fits some of them keeps within it by dropping recent ones.
    let budget = budget_between(&plan, 3);
    let (_, timeline) = thinned_run(&plan, budget, 1_000);
    let stats = timeline.stats();
    assert!(stats.held_bytes <= budget && !stats.over_budget);
    assert!(stats.keyframes > 2);
}

#[test]
fn a_forward_seek_starts_from_a_keyframe_that_is_closer_than_the_simulation() {
    let plan = plan();
    let (mut sim, mut timeline) = driven(&plan, 400, 10);
    timeline.seek(&mut sim, 10).unwrap();
    let report = timeline.seek(&mut sim, 390).unwrap();
    // Not 380 ticks of replay from tick 10: the keyframe at 390 is right there.
    assert!(report.rewound);
    assert_eq!(report.replay_from, 390);
    assert_eq!(report.replayed_ticks, 0);
    assert_same_state(&sim, &reference(&plan, 390), "forward through a keyframe");

    // With the keyframe no closer than the simulation, it goes on from where it is.
    let report = timeline.seek(&mut sim, 395).unwrap();
    assert!(!report.rewound);
    assert_eq!(report.replay_from, 390);
    assert_eq!(report.replayed_ticks, 5);
}

/// `seq 1` is queued for a late tick and `seq 2` for an early one, so the later
/// seq runs first: a replay feeds them at their ticks, in that order, and must not
/// be turned away by the idempotency check the first run passed.
fn out_of_order_plan() -> Vec<Planned> {
    vec![
        Planned {
            tick: 50,
            issuer: 1,
            seq: 1,
            grant: grant(2, 5),
        },
        Planned {
            tick: 10,
            issuer: 1,
            seq: 2,
            grant: grant(4, 7),
        },
    ]
}

#[test]
fn a_replay_is_not_stopped_by_commands_whose_seq_ran_out_of_order() {
    let plan = out_of_order_plan();
    // One keyframe only, so a seek replays from tick 0 across both commands.
    let (mut sim, mut timeline) = driven(&plan, 80, 1_000);
    assert_eq!(sim.command_log().len(), 2);
    for target in [70, 5, 60, 80, 51, 10, 49] {
        timeline.seek(&mut sim, target).unwrap();
        assert_same_state(
            &sim,
            &reference(&plan, target),
            &format!("out of order, {target}"),
        );
    }
    // And re-living the history after a seek back feeds them again.
    timeline.seek(&mut sim, 5).unwrap();
    drive(&mut sim, &mut timeline, 75);
    assert_same_state(&sim, &reference(&plan, 80), "relived out of order");
}

#[test]
fn a_roomy_budget_thins_nothing() {
    let plan = plan();
    let (_, timeline) = driven(&plan, 400, 10);
    let stats = timeline.stats();
    assert_eq!(stats.thinned, 0);
    assert!(!stats.over_budget);
    assert_eq!(stats.keyframes, 41);
    assert!(stats.held_bytes > 0);
    assert!(stats.held_bytes <= stats.budget_bytes);
}

// --- recovery from a halt -----------------------------------------------------------

#[test]
fn seeking_back_recovers_a_simulation_that_halted() {
    let mut sim = common::sim_with(SEED, Fault::Error);
    let mut timeline = Timeline::new(&sim, config(2)).unwrap();
    for _ in 0..FAULT_TICK {
        timeline.before_tick(&mut sim).unwrap();
        sim.step().unwrap();
        timeline.observe(&sim);
    }
    assert!(sim.step().is_err());
    assert!(sim.is_halted());

    // To the very tick it halted at: the state a direct run reaches there.
    timeline.seek(&mut sim, FAULT_TICK).unwrap();
    assert!(!sim.is_halted());
    let mut expected = common::sim_with(SEED, Fault::Error);
    expected.run(FAULT_TICK).unwrap();
    assert_same_state(&sim, &expected, "recovered at the fault tick");

    // And it fails again where it did, because that is what the game does.
    let error = sim.step().unwrap_err();
    assert!(matches!(error, TickError::System { .. }));
}

// --- the host -----------------------------------------------------------------------

fn host_with_timeline(config: TimelineConfig, fault: Fault) -> Host {
    let mut host = Host::new(common::sim_with(SEED, fault), HostConfig::default()).unwrap();
    host.enable_timeline(config).unwrap();
    host
}

fn run_host(host: &mut Host, ticks: u64) {
    host.step(ticks);
    while host.has_work() {
        host.frame(Duration::ZERO);
    }
}

#[test]
fn the_host_seeks_pauses_and_publishes_what_it_reached() {
    let mut host = host_with_timeline(config(10), Fault::None);
    let view = host.view();
    run_host(&mut host, 100);
    assert_eq!(view.latest().tick, 100);

    let report = host.seek(37).unwrap();
    assert_eq!(report.to_tick, 37);
    assert_eq!(host.status(), Status::Paused);
    assert!(!host.has_work());
    let published = view.latest();
    assert_eq!(published.tick, 37);
    assert_eq!(published.hash, reference_hash(SEED, 37));
    assert_eq!(host.sim().world().hash(), reference_hash(SEED, 37));

    // On from there, history re-lived: the same hash as an undisturbed run.
    run_host(&mut host, 63);
    assert_eq!(host.sim().world().hash(), reference_hash(SEED, 100));
    assert_eq!(view.latest().tick, 100);
}

#[test]
fn a_command_through_the_host_after_a_seek_forks_the_timeline() {
    let mut host = host_with_timeline(config(10), Fault::None);
    let view = host.view();
    run_host(&mut host, 60);
    host.seek(20).unwrap();
    assert_eq!(host.timeline().unwrap().head(), 60);

    view.submit(
        Issuer(1),
        1,
        Grant {
            region: 2,
            amount: 50,
        },
    )
    .unwrap();
    run_host(&mut host, 15);
    // Handed over at tick 20: everything recorded after it is gone.
    let timeline = host.timeline().unwrap();
    assert_eq!(timeline.head(), 35);
    assert!(timeline.keyframe_ticks().all(|tick| tick <= 35));

    // The grant changed the history: seek to its past and future.
    let grant_record = host.sim().command_log().records().first().unwrap().clone();
    assert_eq!(grant_record.tick, 20);
    assert_eq!(grant_record.outcome, CommandOutcome::Applied);
    let with_grant = host.sim().world().hash();
    assert_ne!(with_grant, reference_hash(SEED, 35));
    host.seek(10).unwrap();
    assert_eq!(host.sim().world().hash(), reference_hash(SEED, 10));
    host.seek(35).unwrap();
    assert_eq!(host.sim().world().hash(), with_grant);
}

#[test]
fn a_halted_host_seeks_back_and_runs_again() {
    let mut host = host_with_timeline(config(2), Fault::Error);
    run_host(&mut host, 20);
    assert!(host.is_halted());
    assert!(matches!(host.status(), Status::Halted(_)));

    let report = host.seek(2).unwrap();
    assert_eq!(report.to_tick, 2);
    assert!(!host.is_halted());
    assert_eq!(host.status(), Status::Paused);
    assert_eq!(host.sim().tick(), 2);

    // It runs up to the fault again and halts there, the way the game does.
    run_host(&mut host, 20);
    assert!(host.is_halted());
    assert_eq!(host.sim().tick(), FAULT_TICK);
}

#[test]
fn without_a_timeline_a_seek_says_so_and_costs_nothing() {
    let mut host = Host::new(common::sim(SEED), HostConfig::default()).unwrap();
    run_host(&mut host, 5);
    assert_eq!(host.seek(2).unwrap_err(), SeekError::NoTimeline);
    assert!(host.timeline().is_none());
    assert_eq!(host.sim().tick(), 5);
    assert!(!host.is_halted());

    assert!(matches!(
        host.enable_timeline(TimelineConfig {
            interval: 0,
            ..TimelineConfig::default()
        }),
        Err(HostError::Timeline(TimelineError::InvalidConfig(_)))
    ));
}

#[test]
fn a_refused_seek_leaves_the_host_running() {
    let mut host = host_with_timeline(config(10), Fault::None);
    run_host(&mut host, 30);
    assert!(matches!(
        host.seek(99).unwrap_err(),
        SeekError::AheadOfTimeline { .. }
    ));
    assert!(!host.is_halted());
    assert_eq!(host.sim().tick(), 30);
}

#[test]
fn a_session_seeks_on_its_own_thread() {
    let mut host = host_with_timeline(config(10), Fault::None);
    host.set_speed(parva_host::Speed::Paused);
    let session = Session::spawn_host(host).unwrap();
    session.step(80).unwrap();
    wait_until(|| session.latest().tick == 80);

    session.seek(33).unwrap();
    let mut outcome = None;
    wait_until(|| {
        outcome = outcome.take().or_else(|| session.view().take_seek_result());
        outcome.is_some()
    });
    let outcome = outcome.unwrap();
    assert_eq!(outcome.unwrap().to_tick, 33);
    assert_eq!(session.latest().tick, 33);
    assert_eq!(session.latest().hash, reference_hash(SEED, 33));

    let stopped = session.stop().unwrap();
    assert_eq!(stopped.tick(), 33);
    assert_eq!(stopped.world().hash(), reference_hash(SEED, 33));
}

fn wait_until(condition: impl FnMut() -> bool) {
    let mut condition = condition;
    for _ in 0..2000 {
        if condition() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out");
}

// --- the other tools across a seek --------------------------------------------------

#[test]
fn attribution_and_causality_follow_a_rewind() {
    let plan = plan();
    let mut sim = fed(sim(SEED), &plan);
    sim.set_attribution(true);
    sim.set_causality(Some(256));
    let mut timeline = Timeline::new(&sim, config(10)).unwrap();
    drive(&mut sim, &mut timeline, 100);
    // The grant of tick 45 wrote region 4's wealth; income wrote it daily too, so
    // the last writer is a later tick's effects, and the command is in the log.
    assert!(sim.causality().unwrap().command(Issuer(1), 2).count() > 0);

    timeline.seek(&mut sim, 40).unwrap();
    // The records of the ticks taken back are gone, those before stay.
    let log = sim.causality().unwrap();
    assert!(log.iter().all(|record| record.tick < 40));
    assert_eq!(log.command(Issuer(1), 1).count(), 1);
    assert_eq!(log.command(Issuer(1), 2).count(), 0);
    // Attribution starts again at the tick the state was put back at.
    assert_eq!(sim.attribution_since(), 40);
    assert!(sim.attribution_enabled());

    // A jump forward through a keyframe (the one at 90) skips the ticks between:
    // what was taken back is not recorded again, and the replayed ticks are
    // attributed from the keyframe on.
    timeline.seek(&mut sim, 99).unwrap();
    let (tick, writer) = sim.last_writer("region", 4, "wealth").unwrap();
    assert!(tick >= 90);
    assert!(matches!(
        writer,
        Writer::Effects { .. } | Writer::Command { .. }
    ));
    assert_eq!(sim.causality().unwrap().command(Issuer(1), 2).count(), 0);
    assert_eq!(sim.attribution_since(), 90);
}

#[test]
fn seeking_twice_over_the_same_commands_gives_the_same_state() {
    // The same `(issuer, seq)` fed twice to one queue is a `Duplicate`; a seek
    // clears the queue first, so replaying a recorded command never hits that.
    let plan = plan();
    let (mut sim, mut timeline) = driven(&plan, 60, 10);
    timeline.seek(&mut sim, 5).unwrap();
    timeline.seek(&mut sim, 60).unwrap();
    assert_same_state(&sim, &reference(&plan, 60), "twice over the same commands");
}

// --- a bounded command log --------------------------------------------------------

/// The plan on a simulation whose command log keeps one record: three of the
/// four commands drop out of it, so a timeline cannot have seen them all.
fn bounded(plan: &[Planned]) -> Sim {
    let mut sim = fed(sim(SEED), plan);
    sim.set_command_log_limit(Some(1));
    sim
}

#[test]
fn a_seek_is_refused_once_the_command_log_dropped_records() {
    let plan = plan();
    let mut sim = bounded(&plan);
    let mut timeline = Timeline::new(&sim, config(30)).unwrap();
    drive(&mut sim, &mut timeline, 200);
    let hash = sim.world().hash();

    // Without the refusal this seek "succeeds" into another world.
    for tick in [10, 200] {
        let error = timeline.seek(&mut sim, tick).unwrap_err();
        assert!(
            matches!(error, SeekError::LogDropped { dropped } if dropped > 0),
            "{error}"
        );
        assert!(error.leaves_state_intact());
        assert!(error.to_string().contains("command_log_limit"), "{error}");
    }
    assert_eq!((sim.tick(), sim.world().hash()), (200, hash));

    // Lifting the limit brings no record back.
    sim.set_command_log_limit(None);
    drive(&mut sim, &mut timeline, 1);
    assert!(matches!(
        timeline.seek(&mut sim, 10),
        Err(SeekError::LogDropped { .. })
    ));
}

#[test]
fn a_seek_sees_records_that_dropped_before_the_timeline_looked() {
    let plan = plan();
    let mut sim = bounded(&plan);
    let mut timeline = Timeline::new(&sim, config(30)).unwrap();
    // Nothing observes: the drop is noticed by the seek itself.
    sim.run(200).unwrap();
    assert!(matches!(
        timeline.seek(&mut sim, 0),
        Err(SeekError::LogDropped { .. })
    ));
}

#[test]
fn records_dropped_before_a_timeline_started_do_not_stop_it() {
    let plan = plan();
    let mut sim = bounded(&plan);
    sim.run(100).unwrap();
    assert!(sim.command_log().dropped() > 0);
    sim.set_command_log_limit(None);

    // What it needs to replay starts here.
    let mut timeline = Timeline::new(&sim, config(30)).unwrap();
    drive(&mut sim, &mut timeline, 100);
    timeline.seek(&mut sim, 140).unwrap();
    assert_eq!(
        sim.world().hash(),
        reference(&plan, 140).world().hash(),
        "the right world"
    );
}

#[test]
fn a_host_with_a_bounded_log_refuses_to_seek() {
    let mut host = Host::new(bounded(&plan()), HostConfig::default()).unwrap();
    host.enable_timeline(config(30)).unwrap();
    host.step(200);
    while host.has_work() {
        host.frame(Duration::ZERO);
    }
    assert!(matches!(host.seek(10), Err(SeekError::LogDropped { .. })));
    assert_eq!(host.sim().tick(), 200);
    assert!(!matches!(host.status(), Status::Halted(_)));
}
