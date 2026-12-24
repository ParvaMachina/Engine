//! The host's submit path: `Busy` on a full queue, `Denied` on a bad command,
//! and the commands that do get through.

mod common;

use std::time::Duration;

use parva_host::{Host, HostConfig, Receipt, Session, SubmitError};
use parva_sim::{CommandOutcome, Fx, Issuer, SubmitError as SimSubmitError};

use common::*;

const SEED: u64 = 7;

fn host(capacity: usize) -> Host {
    Host::new(
        sim(SEED),
        HostConfig {
            command_capacity: capacity,
            ..HostConfig::default()
        },
    )
    .unwrap()
}

fn grant(region: u32, amount: i64) -> Grant {
    Grant { region, amount }
}

fn tick_once(host: &mut Host) {
    host.step(1);
    host.frame(Duration::ZERO);
}

#[test]
fn a_full_queue_answers_busy_and_recovers_after_a_frame() {
    let mut host = host(3);
    let view = host.view();
    for seq in 1..=3 {
        assert_eq!(
            view.submit(Issuer(1), seq, grant(0, 10)),
            Ok(Receipt {
                issuer: Issuer(1),
                seq
            })
        );
    }
    assert_eq!(view.sender().depth(), 3);
    assert_eq!(view.sender().capacity(), 3);
    assert_eq!(
        view.submit(Issuer(1), 4, grant(0, 10)),
        Err(SubmitError::Busy)
    );
    // Busy leaves the queue as it was: nothing was dropped, nothing was added.
    assert_eq!(view.sender().depth(), 3);

    host.frame(Duration::ZERO);
    assert_eq!(view.sender().depth(), 0);
    assert_eq!(host.metrics().queue_peak_depth, 3);
    assert!(view.submit(Issuer(1), 4, grant(0, 10)).is_ok());
}

#[test]
fn a_command_the_state_forbids_is_denied_with_its_explanation() {
    let host = host(8);
    let view = host.view();
    // Region 1 is closed, region 99 does not exist, zero is not an amount.
    let closed = view.submit(Issuer(1), 1, grant(1, 10)).unwrap_err();
    let SubmitError::Denied(denial) = closed else {
        panic!("expected a denial, got {closed:?}");
    };
    assert_eq!(denial.key, "grant.region_closed");

    let missing = view.submit(Issuer(1), 2, grant(99, 10)).unwrap_err();
    let SubmitError::Denied(denial) = missing else {
        panic!("expected a denial, got {missing:?}");
    };
    assert_eq!(denial.key, "grant.no_such_region");
    assert!(!denial.params.is_empty(), "the denial explains itself");

    let zero = view.submit(Issuer(1), 3, grant(0, 0)).unwrap_err();
    assert!(matches!(zero, SubmitError::Denied(d) if d.key == "grant.not_positive"));

    // Nothing reached the queue.
    assert_eq!(view.sender().depth(), 0);
    // `can_submit` says the same without queueing.
    assert!(view.can_submit(Issuer(1), &grant(0, 10)).is_ok());
    assert!(matches!(
        view.can_submit(Issuer(1), &grant(1, 10)),
        Err(SubmitError::Denied(_))
    ));
    assert_eq!(view.sender().depth(), 0);
}

#[test]
fn an_unregistered_command_kind_is_refused_up_front() {
    use parva_sim::{ApplyCtx, ByteReader, CanonWriter, Command, DecodeError, Denial, Snapshot};

    struct Unknown;
    impl Command for Unknown {
        const KIND: &'static str = "test.unknown";
        fn encode(&self, _out: &mut CanonWriter<Vec<u8>>) {}
        fn decode(_input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
            Ok(Unknown)
        }
        fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
            Ok(())
        }
        fn apply(&self, _ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
            Ok(())
        }
    }

    let host = host(4);
    assert_eq!(
        host.view().submit(Issuer(1), 1, Unknown),
        Err(SubmitError::UnregisteredKind("test.unknown".to_owned()))
    );
}

#[test]
fn an_accepted_command_applies_at_the_next_tick_boundary_and_is_logged() {
    let mut host = host(8);
    let view = host.view();
    let before = view
        .latest()
        .snapshot
        .table::<RegionTable>()
        .unwrap()
        .get_wealth(RegionId::new(0, 0))
        .unwrap();

    view.submit(Issuer(2), 1, grant(0, 1_000)).unwrap();
    // Queued, not yet applied: the published state has not moved.
    assert_eq!(view.latest().tick, 0);

    tick_once(&mut host);
    let after = view
        .latest()
        .snapshot
        .table::<RegionTable>()
        .unwrap()
        .get_wealth(RegionId::new(0, 0))
        .unwrap();
    assert!(after >= before + Fx::from_int(1_000));

    let sim = host.into_sim();
    let log = sim.command_log().records();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].kind, "test.grant");
    assert_eq!(log[0].tick, 0);
    assert_eq!(log[0].issuer, Issuer(2));
    assert_eq!(log[0].outcome, CommandOutcome::Applied);
}

#[test]
fn commands_apply_in_issuer_and_sequence_order_not_arrival_order() {
    let mut host = host(8);
    let view = host.view();
    // Submitted out of order on purpose.
    view.submit(Issuer(2), 1, grant(0, 3)).unwrap();
    view.submit(Issuer(1), 2, grant(0, 2)).unwrap();
    view.submit(Issuer(1), 1, grant(0, 1)).unwrap();
    tick_once(&mut host);
    let sim = host.into_sim();
    let order: Vec<(u32, u64)> = sim
        .command_log()
        .records()
        .iter()
        .map(|record| (record.issuer.0, record.seq))
        .collect();
    assert_eq!(order, vec![(1, 1), (1, 2), (2, 1)]);
}

#[test]
fn what_the_simulation_refuses_later_lands_in_the_refusal_log() {
    let mut host = host(8);
    let view = host.view();
    view.submit(Issuer(1), 1, grant(0, 5)).unwrap();
    view.submit(Issuer(1), 1, grant(0, 5)).unwrap(); // same (issuer, seq)
    tick_once(&mut host);
    let refusals = view.take_refusals();
    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0].issuer, Issuer(1));
    assert_eq!(refusals[0].seq, 1);
    assert_eq!(refusals[0].kind, "test.grant");
    assert!(matches!(
        refusals[0].error,
        SimSubmitError::Duplicate { .. }
    ));
    assert_eq!(host.metrics().submissions_refused, 1);
    assert!(view.take_refusals().is_empty(), "taking empties the log");

    // The same issuer replaying an old sequence number is stale once applied.
    view.submit(Issuer(1), 1, grant(0, 5)).unwrap();
    tick_once(&mut host);
    let refusals = view.take_refusals();
    assert_eq!(refusals.len(), 1);
    assert!(matches!(refusals[0].error, SimSubmitError::Stale { .. }));
}

#[test]
fn pre_validation_follows_the_latest_published_snapshot() {
    // The ledger counts grants; here we only need the validator to see new state.
    let mut host = host(8);
    let view = host.view();
    assert!(view.can_submit(Issuer(1), &grant(0, 5)).is_ok());
    // Region 0 stays open, so the verdict is stable across ticks...
    host.step(5);
    host.frame(Duration::ZERO);
    assert!(view.can_submit(Issuer(1), &grant(0, 5)).is_ok());
    // ...and a region that never existed stays denied.
    assert!(view.can_submit(Issuer(1), &grant(REGIONS, 5)).is_err());
}

#[test]
fn submitting_after_the_host_is_gone_says_closed() {
    let host = host(4);
    let view = host.view();
    drop(host);
    assert_eq!(
        view.submit(Issuer(1), 1, grant(0, 5)),
        Err(SubmitError::Closed)
    );
}

#[test]
fn senders_work_from_many_threads_at_once() {
    let mut host = host(64);
    let view = host.view();
    std::thread::scope(|scope| {
        for issuer in 1..=4u32 {
            let view = view.clone();
            scope.spawn(move || {
                for seq in 1..=10u64 {
                    view.submit(Issuer(issuer), seq, grant(0, 1)).unwrap();
                }
            });
        }
    });
    assert_eq!(view.sender().depth(), 40);
    tick_once(&mut host);
    let sim = host.into_sim();
    assert_eq!(sim.command_log().records().len(), 40);
    assert!(
        sim.command_log()
            .records()
            .iter()
            .all(|record| record.outcome == CommandOutcome::Applied)
    );
}

/// What the simulation counted as grants: one per applied `Grant`.
fn grants_applied(sim: &parva_sim::Sim) -> u32 {
    sim.snapshot()
        .table::<LedgerTable>()
        .unwrap()
        .get_grants(ledger_id())
        .unwrap()
}

#[test]
fn a_host_that_stops_hands_its_queued_commands_to_the_simulation() {
    let host = host(8);
    let view = host.view();
    for seq in 1..=5 {
        view.submit(Issuer(1), seq, grant(0, 10)).unwrap();
    }
    assert_eq!(view.sender().depth(), 5);

    let mut sim = host.into_sim();
    assert_eq!(sim.pending_commands(), 5, "nothing was lost with the host");
    // The queue is closed: a sender that outlived the host is told so.
    assert_eq!(
        view.submit(Issuer(1), 6, grant(0, 10)),
        Err(SubmitError::Closed)
    );
    sim.step().unwrap();
    assert_eq!(grants_applied(&sim), 5);
}

#[test]
fn commands_accepted_while_a_session_stops_are_kept_or_refused_never_lost() {
    const SUBMITTERS: u32 = 4;
    const PER_SUBMITTER: u64 = 400;
    for round in 0..8u64 {
        let session = Session::spawn(
            sim(SEED + round),
            HostConfig {
                command_capacity: 64,
                ..HostConfig::default()
            },
        )
        .unwrap();
        let view = session.view().clone();
        let submitters: Vec<_> = (1..=SUBMITTERS)
            .map(|issuer| {
                let view = view.clone();
                std::thread::spawn(move || {
                    let mut accepted = 0u32;
                    let mut seq = 1;
                    while seq <= PER_SUBMITTER {
                        match view.submit(Issuer(issuer), seq, grant(0, 1)) {
                            Ok(_) => {
                                accepted += 1;
                                seq += 1;
                            }
                            Err(SubmitError::Busy) => std::thread::yield_now(),
                            Err(SubmitError::Closed) => break,
                            Err(other) => panic!("unexpected refusal: {other:?}"),
                        }
                    }
                    accepted
                })
            })
            .collect();
        // Stop while the submitters are still going.
        std::thread::sleep(Duration::from_millis(1 + round));
        let mut sim = session.stop().unwrap();
        let accepted: u32 = submitters
            .into_iter()
            .map(|submitter| submitter.join().unwrap())
            .sum();
        assert!(view.take_refusals().is_empty());

        sim.step().unwrap();
        assert_eq!(
            grants_applied(&sim),
            accepted,
            "round {round}: every accepted command reached the simulation"
        );
    }
}
