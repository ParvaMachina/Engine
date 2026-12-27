//! The causality log: every command at its boundary and every event subscriber
//! leaves one compact record, a refusal keeps its whole denial, and the log is
//! nothing the world can see.

mod common;

use std::sync::Arc;

use parva_sim::{
    Access, ApplyCtx, CanonWriter, Command, CommandRecord, CommandSource,
    DEFAULT_CAUSALITY_CAPACITY, DayCalendar, DecideCtx, Decision, DecisionOutcome, DenialValue,
    EffectSink, EventHandler, EventHistoryTable, EventKind, Fx, Issuer, Schedule, Sim, SimBuilder,
    SystemError, SystemKey, SystemSpec, World, record_event,
};

use common::*;

fn agent(index: u32) -> AgentId {
    AgentId::new(index, 0)
}

fn record_of<C: Command>(tick: u64, issuer: Issuer, seq: u64, command: &C) -> CommandRecord {
    let mut payload = CanonWriter::new_vec();
    command.encode(&mut payload);
    CommandRecord {
        tick,
        issuer,
        seq,
        kind: C::KIND.to_owned(),
        payload: payload.into_inner(),
        outcome: parva_sim::CommandOutcome::Applied,
    }
}

#[test]
fn the_log_changes_neither_the_state_nor_the_logs() {
    let mut plain = full_sim(0xCA5);
    let mut watched = full_sim(0xCA5);
    watched.set_causality(Some(DEFAULT_CAUSALITY_CAPACITY));
    for sim in [&mut plain, &mut watched] {
        sim.submit_at(
            3,
            Issuer(1),
            1,
            Gift {
                agent: agent(4),
                amount: Fx::from_int(2),
            },
        )
        .unwrap();
        sim.submit_at(5, Issuer(1), 2, Fragile { agent: agent(1) })
            .unwrap();
        sim.submit_at(7, Issuer(2), 1, Roll { slot: 2 }).unwrap();
        // Past the plague at tick 500.
        sim.run(600).unwrap();
    }
    assert_eq!(watched.world().hash(), plain.world().hash());
    assert_eq!(watched.hash_log().entries(), plain.hash_log().entries());
    assert_eq!(
        watched.world().canonical_bytes(),
        plain.world().canonical_bytes()
    );
    assert_eq!(watched.command_log().hash(), plain.command_log().hash());
    assert!(plain.causality().is_none());
    assert!(!watched.causality().unwrap().is_empty());
}

#[test]
fn an_applied_command_is_recorded_with_its_draws() {
    let mut sim = full_sim(1);
    sim.set_causality(Some(64));
    sim.submit_at(
        2,
        Issuer(3),
        11,
        Gift {
            agent: agent(0),
            amount: Fx::from_int(1),
        },
    )
    .unwrap();
    sim.submit_at(2, Issuer(3), 12, Roll { slot: 1 }).unwrap();
    sim.run(3).unwrap();

    let log = sim.causality().unwrap();
    let (record, gift) = log.command(Issuer(3), 11).next().unwrap();
    assert_eq!(record.tick, 2);
    assert_eq!(gift.kind, "test.gift");
    assert_eq!(gift.source, CommandSource::External);
    assert_eq!(gift.outcome, DecisionOutcome::Applied);
    assert_eq!(gift.rng_calls, 0);

    let (_, roll) = log.command(Issuer(3), 12).next().unwrap();
    assert_eq!(roll.kind, "test.roll");
    assert_eq!(roll.outcome, DecisionOutcome::Applied);
    // `Roll` takes one random stream; the dice of the record follow from
    // (issuer, seq) and the tick.
    assert_eq!(roll.rng_calls, 1);
    assert_eq!(
        roll.payload,
        record_of(2, Issuer(3), 12, &Roll { slot: 1 }).payload
    );
    // Ids run in decision order.
    assert!(record.id < log.command(Issuer(3), 12).next().unwrap().0.id);
}

#[test]
fn a_refusal_keeps_the_whole_denial() {
    let mut sim = full_sim(2);
    sim.set_causality(Some(64));
    // Refused by `apply`, after validation passed.
    sim.submit_at(1, Issuer(1), 1, Fragile { agent: agent(1) })
        .unwrap();
    // Refused at the boundary by `validate`: a record replayed without the
    // pre-validation that would have stopped it.
    let bad = Gift {
        agent: agent(2),
        amount: Fx::ZERO,
    };
    sim.submit_record(&record_of(1, Issuer(1), 2, &bad))
        .unwrap();
    sim.run(2).unwrap();

    let log = sim.causality().unwrap();
    let rejections: Vec<_> = log.rejections().collect();
    assert_eq!(rejections.len(), 2);

    let (_, fragile, denial) = rejections[0];
    assert_eq!(fragile.kind, "test.fragile");
    assert_eq!(denial.key, "fragile.always");

    let (record, gift, denial) = rejections[1];
    assert_eq!(record.tick, 1);
    assert_eq!(gift.rng_calls, 0);
    assert_eq!(denial.key, "gift.not_positive");
    assert_eq!(
        denial.params,
        vec![("amount".to_owned(), DenialValue::Fx(Fx::ZERO))]
    );
    assert_eq!(denial.causes.len(), 1);
    assert_eq!(denial.causes[0].key, "gift.amount_rule");
    // The command log says the same, in one key.
    assert!(matches!(
        &sim.command_log().records()[1].outcome,
        parva_sim::CommandOutcome::Rejected { key } if key == "gift.not_positive"
    ));
}

#[test]
fn an_event_subscriber_is_recorded_with_its_payload_and_draws() {
    let mut world = world_with_plague();
    world.schedule_event(4, 0, ROLL_EVENT, 3u32.to_le_bytes().to_vec());
    let mut sim = full_builder(3).build(world).unwrap();
    sim.set_causality(Some(64));
    sim.run(6).unwrap();

    let log = sim.causality().unwrap();
    let events: Vec<_> = log.events().collect();
    assert_eq!(events.len(), 1);
    let (record, event) = events[0];
    assert_eq!(record.tick, 4);
    assert_eq!(event.kind, ROLL_EVENT);
    assert_eq!(event.handler, "roll_event");
    assert_eq!(event.due, 4);
    assert_eq!(event.subscriber, 0);
    assert_eq!(event.payload, 3u32.to_le_bytes().to_vec());
    // `roll_event` draws once.
    assert_eq!(event.rng_calls, 1);
    assert!(event.fired.is_empty());
    assert_eq!(log.event(event.event_seq).count(), 1);
}

fn record_one(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    record_event(ctx, u32::from(payload[0]), u64::from(payload[1]), None).map(|_| ())
}

#[test]
fn an_event_that_fires_names_its_definition_and_scope_from_the_history() {
    const PING: EventKind = EventKind(1);
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_event_handler(EventHandler::new(
            PING,
            "record",
            Access::new().write::<EventHistoryTable>(),
            record_one,
        ))
        .unwrap();
    let mut world = World::new();
    world.insert(EventHistoryTable::new()).unwrap();
    world.schedule_event(0, 0, PING, vec![7, 42]);
    world.schedule_event(0, 1, PING, vec![8, 43]);
    world.schedule_event(1, 0, PING, vec![9, 44]);
    let mut sim = builder.build(world).unwrap();
    sim.set_causality(Some(16));
    sim.run(2).unwrap();

    let events: Vec<_> = sim.causality().unwrap().events().collect();
    assert_eq!(events.len(), 3);
    let firing = |index: usize| {
        let fired = &events[index].1.fired;
        assert_eq!(fired.len(), 1, "one row per subscriber call");
        (fired[0].history_seq, fired[0].def, fired[0].scope)
    };
    // Each record names the row *its* subscriber added, not the ones before.
    assert_eq!(firing(0), (0, 7, 42));
    assert_eq!(firing(1), (1, 8, 43));
    assert_eq!(firing(2), (2, 9, 44));
}

fn ask_gift(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        out.command(
            Issuer(9),
            Gift {
                agent: agent(0),
                amount: Fx::from_int(5),
            },
        );
    }
    Ok(())
}

#[test]
fn a_decide_systems_choice_is_a_command_of_the_internal_lane() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .register_command::<Gift>()
        .unwrap()
        .add_system(SystemSpec::decide(
            "ask",
            Schedule::daily(),
            Access::new(),
            ask_gift,
        ))
        .unwrap();
    let mut sim: Sim = builder.build(test_world()).unwrap();
    sim.set_causality(Some(16));
    sim.run(2).unwrap();

    let log = sim.causality().unwrap();
    let (record, gift) = log.commands().next().unwrap();
    // Asked for in tick 0, decided at the boundary of tick 1.
    assert_eq!(record.tick, 1);
    assert_eq!(gift.issuer, Issuer(9));
    assert_eq!(
        gift.source,
        CommandSource::Internal {
            system: SystemKey::of("ask")
        }
    );
    assert_eq!(gift.outcome, DecisionOutcome::Applied);
    assert!(matches!(record.decision, Decision::Command(_)));
}

#[test]
fn the_ring_keeps_the_newest_and_counts_what_it_dropped() {
    let mut sim = full_sim(5);
    sim.set_causality(Some(4));
    for seq in 1..=10u64 {
        sim.submit_at(seq, Issuer(1), seq, Roll { slot: 0 })
            .unwrap();
    }
    sim.run(12).unwrap();

    let log = sim.causality().unwrap();
    assert_eq!(log.capacity(), 4);
    assert_eq!(log.len(), 4);
    assert_eq!(log.dropped(), 6);
    let seqs: Vec<u64> = log.commands().map(|(_, command)| command.seq).collect();
    assert_eq!(seqs, vec![7, 8, 9, 10]);
    assert_eq!(log.at_tick(9).count(), 1);
    assert_eq!(log.at_tick(1).count(), 0);

    // Switching it off forgets; switching it on again starts empty.
    sim.set_causality(None);
    assert!(sim.causality().is_none());
    sim.set_causality(Some(4));
    assert!(sim.causality().unwrap().is_empty());
}

#[test]
fn switching_it_on_twice_keeps_the_log() {
    let mut sim = full_sim(6);
    sim.set_causality(Some(8));
    sim.submit(Issuer(1), 1, Roll { slot: 0 }).unwrap();
    sim.run(1).unwrap();
    sim.set_causality(Some(8));
    assert_eq!(sim.causality().unwrap().len(), 1);
}

// --- the dice ---------------------------------------------------------------------

/// The draw `Roll` and `roll_event` store: the first of `(ROLL_ENTITY, ROLL_PURPOSE)`, shifted.
fn stored_draw(coord: parva_sim::RngCoord, seed: u64, tick: u64) -> i64 {
    i64::try_from(coord.rng(seed, tick, ROLL_ENTITY, ROLL_PURPOSE).next_u64() >> 2).unwrap()
}

/// Nothing but the rolls: no system adds to the regions after them.
fn rolls_only(seed: u64) -> SimBuilder {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(seed);
    builder
        .register_command::<Roll>()
        .unwrap()
        .add_event_handler(EventHandler::new(
            ROLL_EVENT,
            "roll_event",
            Access::new().write::<RegionTable>(),
            roll_event,
        ))
        .unwrap();
    builder
}

fn raw_wealth(sim: &Sim, slot: u32) -> i64 {
    wealth_of(sim, slot).raw()
}

#[test]
fn a_commands_coordinate_reproduces_its_draw() {
    let mut sim = rolls_only(11).build(test_world()).unwrap();
    sim.set_causality(Some(16));
    // Two rolls in one tick, into different regions: the same entity and purpose,
    // so only the coordinate tells the draws apart.
    sim.submit_at(3, Issuer(1), 1, Roll { slot: 1 }).unwrap();
    sim.submit_at(3, Issuer(2), 1, Roll { slot: 2 }).unwrap();
    sim.run(4).unwrap();

    let seed = sim.config().seed;
    let rolls: Vec<_> = sim
        .causality()
        .unwrap()
        .commands()
        .map(|(record, command)| (record.tick, command.clone()))
        .collect();
    assert_eq!(rolls.len(), 2);
    assert_ne!(rolls[0].1.rng, rolls[1].1.rng, "two commands draw apart");
    for ((tick, command), slot) in rolls.iter().zip([1u32, 2]) {
        assert_eq!(command.rng_calls, 1);
        assert_eq!(command.rng.stream, u32::MAX, "the commands' stream");
        // The coordinate in the record gives back the very draw the command stored.
        assert_eq!(
            stored_draw(command.rng, seed, *tick),
            raw_wealth(&sim, slot)
        );
    }
    // Another seed is another draw at the same coordinate.
    assert_ne!(
        stored_draw(rolls[0].1.rng, seed + 1, 3),
        raw_wealth(&sim, 1)
    );
}

#[test]
fn an_event_subscribers_coordinate_reproduces_its_draw() {
    let mut world = test_world();
    world.schedule_event(4, 0, ROLL_EVENT, 3u32.to_le_bytes().to_vec());
    let mut sim = rolls_only(12).build(world).unwrap();
    sim.set_causality(Some(16));
    sim.run_until(5).unwrap();
    let seed = sim.config().seed;
    let (record, event) = sim.causality().unwrap().events().next().unwrap();
    assert_eq!(record.tick, 4);
    assert_eq!(event.rng_calls, 1);
    assert_eq!(
        stored_draw(event.rng, seed, record.tick),
        raw_wealth(&sim, 3)
    );
    // The event's stream is not the commands' one.
    assert_ne!(event.rng.stream, u32::MAX);
}

#[test]
fn a_decide_systems_internal_roll_has_its_own_coordinate() {
    fn ask(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
        if ctx.tick() == 0 {
            out.command(Issuer(1), Roll { slot: 1 });
        }
        Ok(())
    }
    let mut builder = rolls_only(14);
    builder
        .add_system(SystemSpec::decide(
            "ask",
            Schedule::daily(),
            Access::new(),
            ask,
        ))
        .unwrap();
    let mut sim = builder.build(test_world()).unwrap();
    sim.set_causality(Some(8));
    // An external roll with the same (issuer, seq) as the internal one's position.
    sim.submit_at(1, Issuer(1), 0, Roll { slot: 2 }).unwrap();
    sim.run(3).unwrap();
    let seed = sim.config().seed;
    let commands: Vec<_> = sim
        .causality()
        .unwrap()
        .commands()
        .map(|(_, command)| command.clone())
        .collect();
    assert_eq!(commands.len(), 2);
    let internal = commands
        .iter()
        .find(|command| matches!(command.source, CommandSource::Internal { .. }))
        .unwrap();
    let external = commands
        .iter()
        .find(|command| command.source == CommandSource::External)
        .unwrap();
    assert_eq!(
        (internal.issuer, internal.seq),
        (external.issuer, external.seq)
    );
    assert_ne!(internal.rng, external.rng, "the lanes draw apart");
    assert_eq!(stored_draw(internal.rng, seed, 1), raw_wealth(&sim, 1));
    assert_eq!(stored_draw(external.rng, seed, 1), raw_wealth(&sim, 2));
}

#[test]
fn the_coordinate_is_recorded_for_a_refusal_and_never_costs_a_draw() {
    let mut sim = full_sim(13);
    sim.set_causality(Some(8));
    sim.submit_at(1, Issuer(1), 1, Fragile { agent: agent(1) })
        .unwrap();
    sim.run(2).unwrap();
    let (_, _, _) = sim.causality().unwrap().rejections().next().unwrap();
    let (_, command) = sim.causality().unwrap().commands().next().unwrap();
    // Reading the coordinate is not a draw.
    assert_eq!(command.rng_calls, 0);
    assert_eq!(command.rng.stream, u32::MAX);
    assert_ne!(command.rng.salt, 0);
}

fn record_from_a_system(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        record_event(ctx, 99, 99, None)?;
    }
    Ok(())
}

#[test]
fn a_history_row_written_outside_a_subscriber_is_not_the_next_subscribers() {
    const PING: EventKind = EventKind(1);
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::exclusive(
            "record_from_a_system",
            Schedule::daily(),
            Access::new().write::<EventHistoryTable>(),
            record_from_a_system,
        ))
        .unwrap()
        .add_event_handler(EventHandler::new(
            PING,
            "record",
            Access::new().write::<EventHistoryTable>(),
            record_one,
        ))
        .unwrap();
    let mut world = World::new();
    world.insert(EventHistoryTable::new()).unwrap();
    world.schedule_event(1, 0, PING, vec![7, 42]);
    let mut sim = builder.build(world).unwrap();
    sim.set_causality(Some(8));
    sim.run(2).unwrap();

    let events: Vec<_> = sim.causality().unwrap().events().collect();
    assert_eq!(events.len(), 1);
    let fired = &events[0].1.fired;
    // The system's row (def 99, written at tick 0) is not the subscriber's.
    assert_eq!(fired.len(), 1);
    assert_eq!((fired[0].def, fired[0].scope), (7, 42));
}
