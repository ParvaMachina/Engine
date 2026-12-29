//! The internal command lane (ADR-011): a decide system asks for a command, and
//! it runs at the next tick boundary, after the external lane, through the same
//! validate, apply and log path.

mod common;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Command, CommandOutcome, CommandSource, DayCalendar,
    DecideCtx, DecodeError, Denial, EffectSink, EventError, EventKind, Fx, InternalEnvelope,
    Issuer, Schedule, Sim, SimBuilder, SimConfig, SimError, Snapshot, SystemError, SystemKey,
    SystemSpec, TickError,
};

use common::{AgentId, AgentTable, Gift, Promise, RegionTable, Roll, SetGold};

fn agent(index: u32) -> AgentId {
    AgentId::new(index, 0)
}

fn gold_of(sim: &Sim, id: AgentId) -> Fx {
    sim.world()
        .table::<AgentTable>()
        .unwrap()
        .get_gold(id)
        .unwrap()
}

/// Tick 0: asks for a gift of five to agent 0 on behalf of issuer 1.
fn ask_gift(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        out.command(
            Issuer(1),
            Gift {
                agent: agent(0),
                amount: Fx::from_int(5),
            },
        );
    }
    Ok(())
}

/// Tick 0: asks for a gift the rules refuse.
fn ask_bad_gift(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        out.command(
            Issuer(1),
            Gift {
                agent: agent(0),
                amount: Fx::ZERO,
            },
        );
    }
    Ok(())
}

/// Tick 0: asks for gold to be set to 7, for issuer 2.
fn ask_set_gold(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        out.command(
            Issuer(2),
            SetGold {
                agent: agent(1),
                amount: Fx::from_int(7),
            },
        );
    }
    Ok(())
}

/// Tick 0: five gifts in one run.
fn ask_many(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        for index in 0..5 {
            out.command(
                Issuer(1),
                Gift {
                    agent: agent(index),
                    amount: Fx::from_int(i64::from(index) + 1),
                },
            );
        }
    }
    Ok(())
}

/// Every tick: an internal roll for slot 1.
fn ask_roll(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        out.command(Issuer(1), Roll { slot: 1 });
    }
    Ok(())
}

/// A builder with the test commands registered, plus `system` as a daily decide system.
fn builder_with(system: parva_sim::DecideFn, config: SimConfig) -> SimBuilder {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(config);
    builder
        .register_command::<Gift>()
        .unwrap()
        .register_command::<SetGold>()
        .unwrap()
        .register_command::<Roll>()
        .unwrap()
        .add_system(SystemSpec::decide(
            "ask",
            Schedule::daily(),
            Access::new(),
            system,
        ))
        .unwrap();
    builder
}

fn sim_with(system: parva_sim::DecideFn) -> Sim {
    builder_with(system, SimConfig::default())
        .build(common::test_world())
        .unwrap()
}

#[test]
fn a_command_a_system_asks_for_runs_at_the_next_boundary_in_the_internal_lane() {
    let mut sim = sim_with(ask_gift);
    let before = gold_of(&sim, agent(0));

    let first = sim.step().unwrap();
    assert_eq!(first.commands_applied, 0, "nothing runs in the asking tick");
    assert_eq!(gold_of(&sim, agent(0)), before);
    assert!(sim.command_log().is_empty());
    assert_eq!(
        sim.world().events().len(),
        1,
        "the command waits in the world's queue, where a save and the hash see it"
    );

    let second = sim.step().unwrap();
    assert_eq!(second.commands_applied, 1);
    assert_eq!(gold_of(&sim, agent(0)), before + Fx::from_int(5));
    assert!(
        sim.world().events().is_empty(),
        "the command left the queue"
    );

    let record = &sim.command_log().records()[0];
    assert_eq!(record.kind, "test.gift");
    assert_eq!(record.tick, 1);
    assert_eq!(record.issuer, Issuer(1));
    assert_eq!(record.seq, 0, "its position among the internal commands");
    assert_eq!(record.outcome, CommandOutcome::Applied);
    assert_eq!(
        sim.command_log().source(0),
        Some(CommandSource::Internal {
            system: SystemKey::of("ask")
        })
    );
}

#[test]
fn a_command_is_asked_for_once_and_runs_once() {
    let mut sim = sim_with(ask_gift);
    sim.run(10).unwrap();
    assert_eq!(sim.command_log().len(), 1);
}

#[test]
fn external_commands_run_before_internal_ones_at_one_boundary() {
    let mut sim = sim_with(ask_set_gold);
    // Both write agent 1's gold; the internal lane runs last, so its value stays.
    sim.submit_at(
        1,
        Issuer(9),
        1,
        SetGold {
            agent: agent(1),
            amount: Fx::from_int(3),
        },
    )
    .unwrap();
    sim.run(2).unwrap();
    assert_eq!(gold_of(&sim, agent(1)), Fx::from_int(7));
    let sources: Vec<CommandSource> = sim
        .command_log()
        .sourced()
        .map(|(_, source)| source)
        .collect();
    assert_eq!(
        sources,
        [
            CommandSource::External,
            CommandSource::Internal {
                system: SystemKey::of("ask")
            }
        ]
    );
}

#[test]
fn a_refused_internal_command_is_logged_with_its_reason_and_costs_the_tick_nothing() {
    let mut sim = sim_with(ask_bad_gift);
    let before = sim.world().canonical_bytes();
    sim.step().unwrap();
    let report = sim.step().unwrap();
    assert_eq!(report.commands_rejected, 1);
    assert_eq!(report.commands_applied, 0);
    assert!(!sim.is_halted());
    let record = &sim.command_log().records()[0];
    assert_eq!(
        record.outcome,
        CommandOutcome::Rejected {
            key: "gift.not_positive".to_owned()
        }
    );
    // The refusal changed nothing but the tick counter.
    let after = sim.world().canonical_bytes();
    assert_eq!(before.len(), after.len());
    sim.run(5).unwrap();
}

/// Asks for a command the simulation never registered.
fn ask_unregistered(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        out.command(
            Issuer(1),
            common::Settle {
                region: common::RegionId::new(0, 0),
                count: 1,
            },
        );
    }
    Ok(())
}

#[test]
fn asking_for_an_unregistered_command_kind_is_a_wiring_bug_that_halts_the_tick() {
    let mut sim = sim_with(ask_unregistered);
    let error = sim.step().unwrap_err();
    assert!(
        matches!(&error, TickError::System { name: "ask", .. }),
        "unexpected error: {error}"
    );
    assert!(error.to_string().contains("test.settle"));
    assert!(sim.is_halted());
}

#[test]
fn a_system_that_asks_for_too_many_commands_has_the_excess_refused() {
    let mut sim = builder_with(
        ask_many,
        SimConfig {
            internal_commands_per_system: 2,
            ..SimConfig::default()
        },
    )
    .build(common::test_world())
    .unwrap();
    sim.run(2).unwrap();
    let outcomes: Vec<&CommandOutcome> = sim
        .command_log()
        .records()
        .iter()
        .map(|record| &record.outcome)
        .collect();
    assert_eq!(outcomes.len(), 5);
    assert_eq!(outcomes[0], &CommandOutcome::Applied);
    assert_eq!(outcomes[1], &CommandOutcome::Applied);
    for refused in &outcomes[2..] {
        assert_eq!(
            **refused,
            CommandOutcome::Rejected {
                key: "engine.internal_queue_full".to_owned()
            }
        );
    }
    // The refused ones changed nothing, and carry no payload.
    assert_eq!(gold_of(&sim, agent(0)), Fx::from_int(11));
    assert_eq!(gold_of(&sim, agent(1)), Fx::from_int(12));
    assert_eq!(gold_of(&sim, agent(2)), Fx::from_int(10));
    assert!(sim.command_log().records()[2].payload.is_empty());
    assert!(!sim.is_halted());
}

#[test]
fn internal_commands_are_ordered_by_system_issuer_and_emission() {
    let mut sim = sim_with(ask_many);
    sim.run(2).unwrap();
    let seqs: Vec<u64> = sim
        .command_log()
        .records()
        .iter()
        .map(|record| record.seq)
        .collect();
    assert_eq!(seqs, [0, 1, 2, 3, 4]);
    let agents: Vec<Fx> = (0..5).map(|index| gold_of(&sim, agent(index))).collect();
    let expected: Vec<Fx> = (0..5)
        .map(|index| Fx::from_int(11 + i64::from(index)))
        .collect();
    assert_eq!(agents, expected);
}

#[test]
fn an_internal_command_has_no_idempotency_key() {
    let mut sim = sim_with(ask_gift);
    sim.run(3).unwrap();
    // Issuer 1's internal command had seq 0; an external one with seq 0 is still new.
    assert!(sim.applied_seqs().is_empty());
    sim.submit(
        Issuer(1),
        0,
        Gift {
            agent: agent(0),
            amount: Fx::ONE,
        },
    )
    .expect("the external lane is untouched by the internal one");
}

#[test]
fn a_world_copied_between_the_ask_and_the_boundary_runs_on_the_same() {
    let build = || builder_with(ask_gift, SimConfig::default());
    let mut sim = build().build(common::test_world()).unwrap();
    sim.step().unwrap();
    // What a save and a load carry is the world: the pending command is in it.
    let copy = sim.world().clone();
    let mut silent = sim_with(|_, _| Ok(()));
    silent.step().unwrap();
    assert_ne!(
        copy.canonical_bytes(),
        silent.world().canonical_bytes(),
        "the queue is part of the canonical bytes"
    );
    let mut resumed = build().build(copy).unwrap();
    sim.run(5).unwrap();
    resumed.run(5).unwrap();
    assert_eq!(sim.world().hash(), resumed.world().hash());
    assert_eq!(
        sim.command_log().records(),
        resumed.command_log().records(),
        "the resumed run ran the command too"
    );
}

#[test]
fn the_pending_command_is_part_of_the_world_hash() {
    let mut asked = sim_with(ask_gift);
    let mut silent = sim_with(|_, _| Ok(()));
    asked.step().unwrap();
    silent.step().unwrap();
    assert_ne!(asked.world().hash(), silent.world().hash());
}

#[test]
fn a_replay_feeds_the_external_lane_only_and_derives_the_internal_one() {
    let mut original = sim_with(ask_gift);
    original
        .submit_at(
            3,
            Issuer(5),
            1,
            SetGold {
                agent: agent(2),
                amount: Fx::from_int(40),
            },
        )
        .unwrap();
    original.run(20).unwrap();
    assert_eq!(original.command_log().len(), 2);

    let mut replay = sim_with(ask_gift);
    for (record, source) in original.command_log().sourced() {
        if source == CommandSource::External {
            replay.submit_record(record).unwrap();
        }
    }
    replay.run(20).unwrap();
    assert_eq!(replay.hash_log().entries(), original.hash_log().entries());
    assert_eq!(
        replay.command_log(),
        original.command_log(),
        "the derived command is the recorded one, source and all"
    );
}

#[test]
fn an_internal_and_an_external_command_of_one_issuer_do_not_replay_each_others_draws() {
    let mut sim = sim_with(ask_roll);
    // The external roll lands at the same boundary and has the same (issuer, seq) as
    // the internal one: slot 0 and slot 1 must still differ.
    sim.submit_at(1, Issuer(1), 0, Roll { slot: 0 }).unwrap();
    sim.run(2).unwrap();
    let regions = sim.world().table::<RegionTable>().unwrap();
    let external = regions.get_wealth(common::RegionId::new(0, 0)).unwrap();
    let internal = regions.get_wealth(common::RegionId::new(1, 0)).unwrap();
    assert_ne!(external, Fx::ZERO);
    assert_ne!(internal, Fx::ZERO);
    assert_ne!(external, internal);
}

#[test]
fn the_engine_reserves_the_kind_it_queues_internal_commands_under() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    let error = builder
        .add_event_handler(parva_sim::EventHandler::new(
            EventKind::INTERNAL_COMMAND,
            "squatter",
            Access::new(),
            |_, _| Ok(()),
        ))
        .map(|_| ())
        .unwrap_err();
    assert_eq!(
        error,
        SimError::Event(EventError::ReservedKind(EventKind::INTERNAL_COMMAND))
    );
}

/// Tick 0: asks for a command that breaks its promise.
fn ask_broken_promise(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        out.command(
            Issuer(1),
            Promise {
                agent: agent(0),
                broken: true,
            },
        );
    }
    Ok(())
}

#[test]
fn an_internal_command_that_breaks_its_promise_halts_the_simulation() {
    let mut builder = builder_with(ask_broken_promise, SimConfig::default());
    builder.register_command::<Promise>().unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();
    sim.step().unwrap();
    let error = sim.step().unwrap_err();
    assert!(
        matches!(
            &error,
            TickError::CommandApplyRefused {
                tick: 1,
                kind: "test.promise",
                ..
            }
        ),
        "{error}"
    );
    assert!(sim.is_halted());
    let (record, source) = sim.command_log().sourced().next().unwrap();
    assert!(matches!(source, CommandSource::Internal { .. }));
    assert_eq!(
        record.outcome,
        CommandOutcome::Rejected {
            key: "promise.broken".to_owned()
        }
    );
}

// --- the draws of an order (ADR-010) ----------------------------------------------

/// Tick 0: a roll into slot 0 for issuer 1.
fn ask_roll_first_slot(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        out.command(Issuer(1), Roll { slot: 0 });
    }
    Ok(())
}

/// Tick 0: rolls into slots 2 and 3 for issuer 1.
fn ask_two_rolls(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        out.command(Issuer(1), Roll { slot: 2 });
        out.command(Issuer(1), Roll { slot: 3 });
    }
    Ok(())
}

/// Tick 0: a roll for issuer 0, which runs before those of issuer 1, then the
/// two rolls of [`ask_two_rolls`].
fn ask_two_rolls_and_one_of_another_issuer(
    ctx: &DecideCtx<'_>,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        out.command(Issuer(0), Roll { slot: 4 });
    }
    ask_two_rolls(ctx, out)
}

/// What the regions hold after the rolls of the named decide systems, registered
/// in that order, have run.
fn rolls_of(systems: &[(&'static str, parva_sim::DecideFn)]) -> Vec<Fx> {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder.register_command::<Roll>().unwrap();
    for &(name, run) in systems {
        builder
            .add_system(SystemSpec::decide(
                name,
                Schedule::daily(),
                Access::new(),
                run,
            ))
            .unwrap();
    }
    let mut sim = builder.build(common::test_world()).unwrap();
    sim.run(2).unwrap();
    let regions = sim.world().table::<RegionTable>().unwrap();
    (0..5)
        .map(|index| regions.get_wealth(common::RegionId::new(index, 0)).unwrap())
        .collect()
}

#[test]
fn a_new_system_that_orders_for_the_same_issuer_moves_no_other_systems_draws() {
    let alone = rolls_of(&[("ask", ask_roll)]);
    // The newcomer's order runs first at the boundary and speaks for the same issuer.
    let joined = rolls_of(&[
        ("idle", |_, _| Ok(())),
        ("newcomer", ask_roll_first_slot),
        ("ask", ask_roll),
    ]);
    assert_ne!(alone[1], Fx::ZERO);
    assert_eq!(joined[1], alone[1]);
    assert_ne!(joined[0], Fx::ZERO);
    assert_ne!(joined[0], joined[1], "the two orders draw apart");
}

#[test]
fn the_orders_of_one_issuer_are_counted_apart_from_those_of_others() {
    let alone = rolls_of(&[("ask", ask_two_rolls)]);
    assert_ne!(
        alone[2], alone[3],
        "the first and the second order draw apart"
    );
    let beside = rolls_of(&[("ask", ask_two_rolls_and_one_of_another_issuer)]);
    assert_eq!(beside[2..4], alone[2..4]);
    assert_ne!(beside[4], Fx::ZERO);
}

#[test]
fn the_queue_and_the_log_name_the_asking_system_by_key() {
    let mut builder = builder_with(ask_gift, SimConfig::default());
    builder
        .add_system(SystemSpec::decide(
            "idle",
            Schedule::daily(),
            Access::new(),
            |_, _| Ok(()),
        ))
        .unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();
    sim.step().unwrap();
    let envelope = sim
        .world()
        .events()
        .iter()
        .find(|event| event.kind == EventKind::INTERNAL_COMMAND)
        .map(|event| InternalEnvelope::decode(event.payload).unwrap())
        .expect("a queued order");
    assert_eq!(envelope.system, SystemKey::of("ask").0);

    // A build where the system stands elsewhere logs the same source.
    let mut moved = SimBuilder::new(Arc::new(DayCalendar));
    moved.register_command::<Gift>().unwrap();
    for name in ["idle", "ask"] {
        moved
            .add_system(SystemSpec::decide(
                name,
                Schedule::daily(),
                Access::new(),
                |_, _| Ok(()),
            ))
            .unwrap();
    }
    let mut moved = moved.build(sim.world().clone()).unwrap();
    moved.step().unwrap();
    let asked = CommandSource::Internal {
        system: SystemKey::of("ask"),
    };
    assert_eq!(moved.command_log().source(0), Some(asked));
    let found = moved.systems().by_key(SystemKey::of("ask")).unwrap();
    assert_eq!((found.name(), found.id()), ("ask", 1));

    // And one without it runs the order all the same, under the key it came with.
    let mut gone = SimBuilder::new(Arc::new(DayCalendar));
    gone.register_command::<Gift>().unwrap();
    let mut gone = gone.build(sim.world().clone()).unwrap();
    assert_eq!(gone.step().unwrap().commands_applied, 1);
    assert_eq!(gone.command_log().source(0), Some(asked));
    assert!(gone.systems().by_key(SystemKey::of("ask")).is_none());
}

// --- a panic in apply (ADR-018) ---------------------------------------------------

/// A command whose `apply` panics.
struct Explode;

impl Command for Explode {
    const KIND: &'static str = "test.explode";

    fn encode(&self, _out: &mut CanonWriter<Vec<u8>>) {}

    fn decode(_input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Explode)
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, _ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        panic!("scripted apply panic");
    }
}

fn ask_explode(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        out.command(Issuer(2), Explode);
    }
    Ok(())
}

fn step_into_the_panic(sim: &mut Sim) {
    let payload = catch_unwind(AssertUnwindSafe(|| sim.step())).expect_err("apply panics");
    assert_eq!(
        payload.downcast_ref::<&str>(),
        Some(&"scripted apply panic"),
        "the panic is the command's own"
    );
}

#[test]
fn a_command_that_panics_in_apply_is_on_record_in_either_lane() {
    let panicked = CommandOutcome::Rejected {
        key: "engine.apply_panicked".to_owned(),
    };

    let mut builder = builder_with(|_, _| Ok(()), SimConfig::default());
    builder.register_command::<Explode>().unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();
    sim.submit(Issuer(1), 4, Explode).unwrap();
    step_into_the_panic(&mut sim);
    let (record, source) = sim.command_log().sourced().next().unwrap();
    assert_eq!(source, CommandSource::External);
    assert_eq!(
        (record.tick, record.issuer, record.seq, record.kind.as_str()),
        (0, Issuer(1), 4, "test.explode")
    );
    assert_eq!(record.outcome, panicked);

    let mut builder = builder_with(ask_explode, SimConfig::default());
    builder.register_command::<Explode>().unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();
    sim.step().unwrap();
    step_into_the_panic(&mut sim);
    assert_eq!(sim.command_log().len(), 1);
    let (record, source) = sim.command_log().sourced().next().unwrap();
    assert_eq!(
        source,
        CommandSource::Internal {
            system: SystemKey::of("ask")
        }
    );
    assert_eq!((record.tick, record.issuer), (1, Issuer(2)));
    assert_eq!(record.outcome, panicked);
}
