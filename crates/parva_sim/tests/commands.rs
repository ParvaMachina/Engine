//! Commands: two-stage validation, `Denial` explanations, atomic refusal,
//! `(tick, issuer, seq)` ordering, idempotency and the command log.

mod common;

use std::sync::Arc;

use parva_sim::{
    Access, ByteReader, CONTENT_SWAP_KIND, CanonWriter, ChooseOption, Command, CommandOutcome,
    CommandRegistry, CommandRegistryError, CommandSource, ContentSwap, DayCalendar, DecideCtx,
    DecisionOutcome, DecodeError, Denial, DenialValue, EffectSink, FieldKind, Fx, Issuer,
    LayoutError, PayloadLayout, PayloadSchema, RefMapper, Resource, RewindError, RowId, RowTable,
    Schedule, Sim, SimBuilder, SimConfig, SubmitError, SwapError, SystemError, SystemSpec,
    TickError, World, parse_content_swap_payload,
};

use common::{
    AddWealth, AgentId, AgentTable, Fragile, Gift, LedgerTable, Promise, RegionId, RegionTable,
    Roll, SetGold, Settle, ledger_id,
};

fn sim(seed: u64) -> Sim {
    common::full_builder(seed)
        .build(common::test_world())
        .unwrap()
}

/// Commands only: no systems, so nothing but commands changes the state.
fn bare_sim() -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .register_command::<Gift>()
        .unwrap()
        .register_command::<Settle>()
        .unwrap()
        .register_command::<Fragile>()
        .unwrap()
        .register_command::<SetGold>()
        .unwrap()
        .register_command::<Roll>()
        .unwrap();
    builder.build(common::test_world()).unwrap()
}

fn agent(index: u32) -> AgentId {
    AgentId::new(index, 0)
}

fn gold_of(sim: &Sim, id: AgentId) -> Option<Fx> {
    sim.world().table::<AgentTable>().unwrap().get_gold(id)
}

fn gift(agent_index: u32, amount: i64) -> Gift {
    Gift {
        agent: agent(agent_index),
        amount: Fx::from_int(amount),
    }
}

/// Everything that is simulation state: a hash that does not look at logs.
fn state(sim: &Sim) -> (u64, Vec<u8>) {
    (sim.world().hash(), sim.world().canonical_bytes())
}

#[test]
fn a_denied_submission_returns_the_denial_and_changes_nothing() {
    let mut sim = sim(1);
    let before = state(&sim);

    let error = sim.submit(Issuer(1), 1, gift(0, -5)).unwrap_err();
    let SubmitError::Denied(denial) = error else {
        panic!("expected a denial");
    };
    assert_eq!(denial.key, "gift.not_positive");
    assert_eq!(
        denial.params,
        [("amount".to_owned(), DenialValue::Fx(Fx::from_int(-5)))]
    );
    assert_eq!(denial.keys(), ["gift.not_positive", "gift.amount_rule"]);
    assert_eq!(denial.to_string(), "denied: gift.not_positive");

    let error = sim.submit(Issuer(1), 2, gift(999, 5)).unwrap_err();
    assert!(matches!(error, SubmitError::Denied(d) if d.key == "gift.no_such_agent"));

    assert_eq!(state(&sim), before);
    assert_eq!(sim.pending_commands(), 0, "nothing was queued");
    sim.step().unwrap();
    assert!(
        sim.command_log().is_empty(),
        "refused submissions are not logged"
    );
    // A refused sequence number stays usable.
    sim.submit(Issuer(1), 1, gift(0, 5)).unwrap();
}

#[test]
fn can_submit_explains_without_queueing() {
    let sim = sim(1);
    assert!(sim.can_submit(Issuer(1), &gift(0, 5)).is_ok());
    let denial = sim.can_submit(Issuer(1), &gift(0, 0)).unwrap_err();
    assert_eq!(denial.causes.len(), 1);
    assert_eq!(sim.pending_commands(), 0);
}

#[test]
fn the_boundary_check_is_authoritative() {
    // A plague at tick 2 kills every agent; the gift passed pre-validation at
    // tick 0 but is refused when its tick (5) arrives.
    let mut world = common::test_world();
    world.schedule_event(2, 0, common::PLAGUE, 100u64.to_le_bytes().to_vec());
    let mut sim = common::full_builder(1).build(world).unwrap();
    sim.submit_at(5, Issuer(1), 1, gift(0, 5)).unwrap();
    assert_eq!(sim.pending_commands(), 1);
    sim.run_until(5).unwrap();
    assert_eq!(sim.command_log().len(), 0, "not due yet");
    let report = sim.step().unwrap();
    assert_eq!((report.commands_applied, report.commands_rejected), (0, 1));
    let record = &sim.command_log().records()[0];
    assert_eq!(
        record.outcome,
        CommandOutcome::Rejected {
            key: "gift.no_such_agent".to_owned()
        }
    );
    assert_eq!((record.tick, record.issuer, record.seq), (5, Issuer(1), 1));
    assert_eq!(record.kind, "test.gift");
}

#[test]
fn a_command_that_refuses_after_writing_leaves_no_trace() {
    let mut with = sim(7);
    let mut without = sim(7);
    with.submit(Issuer(1), 1, Fragile { agent: agent(3) })
        .unwrap();
    // Run both for a while; the fragile command wrote gold, a counter and an
    // event before it refused, and none of it may survive.
    for _ in 0..10 {
        with.step().unwrap();
        without.step().unwrap();
        assert_eq!(state(&with), state(&without));
    }
    assert_ne!(gold_of(&with, agent(3)), Some(Fx::from_int(999)));
    let ledgers = with.world().table::<LedgerTable>().unwrap();
    assert_ne!(ledgers.get_deaths(ledger_id()), Some(77));
    assert_eq!(with.world().events().len(), without.world().events().len());

    assert_eq!(with.command_log().len(), 1);
    assert_eq!(
        with.command_log().records()[0].outcome,
        CommandOutcome::Rejected {
            key: "fragile.always".to_owned()
        }
    );
    assert!(without.command_log().is_empty());
    assert!(!with.is_halted(), "a refusal is not an error");
}

#[test]
fn an_applied_command_changes_state_and_is_logged() {
    let mut sim = bare_sim();
    let before = gold_of(&sim, agent(0)).unwrap();
    let ticket = sim.submit(Issuer(2), 1, gift(0, 5)).unwrap();
    assert_eq!((ticket.tick, ticket.issuer, ticket.seq), (0, Issuer(2), 1));
    // Not applied until the boundary.
    assert_eq!(gold_of(&sim, agent(0)), Some(before));
    let report = sim.step().unwrap();
    assert_eq!(report.commands_applied, 1);
    assert_eq!(gold_of(&sim, agent(0)), Some(before + Fx::from_int(5)));
    assert_eq!(
        sim.command_log().records()[0].outcome,
        CommandOutcome::Applied
    );
}

#[test]
fn commands_run_in_tick_issuer_seq_order_whatever_the_submission_order() {
    let submissions = [
        (3u64, 2u32, 1u64),
        (0, 5, 4),
        (3, 1, 9),
        (0, 5, 2),
        (0, 1, 7),
        (3, 2, 0),
        (1, 9, 3),
    ];
    let expected: Vec<(u64, u32, u64)> = {
        let mut sorted = submissions.to_vec();
        sorted.sort_unstable();
        sorted
    };
    for rotation in 0..submissions.len() {
        let mut sim = sim(1);
        for index in 0..submissions.len() {
            let (tick, issuer, seq) = submissions[(index + rotation) % submissions.len()];
            sim.submit_at(tick, Issuer(issuer), seq, gift(0, 1))
                .unwrap();
        }
        sim.run(4).unwrap();
        let ran: Vec<(u64, u32, u64)> = sim
            .command_log()
            .records()
            .iter()
            .map(|r| (r.tick, r.issuer.0, r.seq))
            .collect();
        assert_eq!(ran, expected, "rotation {rotation}");
    }
}

#[test]
fn issuer_and_seq_are_the_idempotency_key() {
    let mut sim = sim(1);
    sim.submit(Issuer(1), 5, gift(0, 1)).unwrap();
    assert_eq!(
        sim.submit(Issuer(1), 5, gift(1, 1)).unwrap_err(),
        SubmitError::Duplicate {
            issuer: Issuer(1),
            seq: 5
        }
    );
    // The same seq of another issuer is a different command.
    sim.submit(Issuer(2), 5, gift(1, 1)).unwrap();
    sim.step().unwrap();
    // Once applied, that seq and everything before it is stale for the issuer.
    assert_eq!(
        sim.submit(Issuer(1), 5, gift(0, 1)).unwrap_err(),
        SubmitError::Stale {
            issuer: Issuer(1),
            seq: 5
        }
    );
    assert!(matches!(
        sim.submit(Issuer(1), 3, gift(0, 1)).unwrap_err(),
        SubmitError::Stale { .. }
    ));
    sim.submit(Issuer(1), 6, gift(0, 1)).unwrap();
}

#[test]
fn the_queue_is_bounded_and_time_does_not_run_backwards() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(SimConfig {
        command_queue_capacity: 2,
        ..SimConfig::default()
    });
    builder.register_command::<Gift>().unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();
    sim.submit(Issuer(1), 1, gift(0, 1)).unwrap();
    sim.submit(Issuer(1), 2, gift(0, 1)).unwrap();
    assert_eq!(
        sim.submit(Issuer(1), 3, gift(0, 1)).unwrap_err(),
        SubmitError::Busy
    );
    sim.step().unwrap();
    sim.submit(Issuer(1), 3, gift(0, 1)).unwrap();
    assert_eq!(
        sim.submit_at(0, Issuer(1), 4, gift(0, 1)).unwrap_err(),
        SubmitError::InThePast {
            requested: 0,
            current: 1
        }
    );
}

#[test]
fn unregistered_commands_and_halted_simulations_refuse_submissions() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder.register_command::<Gift>().unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();
    let error = sim
        .submit(
            Issuer(1),
            1,
            Settle {
                region: RegionId::new(0, 0),
                count: 1,
            },
        )
        .unwrap_err();
    assert_eq!(
        error,
        SubmitError::UnregisteredKind("test.settle".to_owned())
    );

    // A system that touches an undeclared table halts the simulation.
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(parva_sim::SystemSpec::exclusive(
            "sneaky",
            parva_sim::Schedule::daily(),
            parva_sim::Access::new(),
            common::sneaky,
        ))
        .unwrap()
        .register_command::<Gift>()
        .unwrap();
    let mut broken = builder.build(common::test_world()).unwrap();
    assert!(broken.step().is_err());
    assert_eq!(
        broken.submit(Issuer(1), 1, gift(0, 1)).unwrap_err(),
        SubmitError::Halted
    );
}

#[test]
fn commands_mutate_through_the_same_path_for_everyone() {
    // Settle adds agents; a second issuer (an "AI") uses the identical call.
    let mut sim = bare_sim();
    let before = sim.world().table::<AgentTable>().unwrap().len();
    sim.submit(
        Issuer(1),
        1,
        Settle {
            region: RegionId::new(2, 0),
            count: 3,
        },
    )
    .unwrap();
    sim.submit(
        Issuer(900),
        1,
        Settle {
            region: RegionId::new(3, 0),
            count: 2,
        },
    )
    .unwrap();
    sim.step().unwrap();
    assert_eq!(sim.world().table::<AgentTable>().unwrap().len(), before + 5);
    let denial = sim
        .submit(
            Issuer(1),
            2,
            Settle {
                region: RegionId::new(2, 0),
                count: 9,
            },
        )
        .unwrap_err();
    assert!(matches!(denial, SubmitError::Denied(d) if d.key == "settle.bad_count"));
    assert!(
        sim.world()
            .table::<RegionTable>()
            .unwrap()
            .contains(RegionId::new(7, 0))
    );
}

#[test]
fn log_records_round_trip_through_the_registry() {
    let mut original = sim(11);
    original.submit_at(2, Issuer(1), 1, gift(4, 3)).unwrap();
    original
        .submit_at(
            2,
            Issuer(1),
            2,
            Settle {
                region: RegionId::new(1, 0),
                count: 2,
            },
        )
        .unwrap();
    original
        .submit_at(4, Issuer(7), 1, Fragile { agent: agent(1) })
        .unwrap();
    original.run(8).unwrap();
    assert_eq!(original.command_log().len(), 3);

    let mut replay = sim(11);
    for record in original.command_log().records() {
        replay.submit_record(record).unwrap();
    }
    replay.run(8).unwrap();
    assert_eq!(replay.command_log(), original.command_log());
    assert_eq!(replay.hash_log(), original.hash_log());
    assert_eq!(replay.command_log().hash(), original.command_log().hash());
}

#[test]
fn the_registry_rejects_unknown_kinds_and_malformed_payloads() {
    let sim = sim(1);
    let registry = sim.command_registry();
    assert!(registry.contains("test.gift"));
    assert_eq!(
        registry.kinds().collect::<Vec<_>>(),
        [
            "test.fragile",
            "test.gift",
            "test.roll",
            "test.set_gold",
            "test.settle"
        ]
    );
    assert!(matches!(
        registry.decode("test.nothing", &[]),
        Err(CommandRegistryError::UnknownKind(_))
    ));
    let valid = {
        let mut writer = CanonWriter::new_vec();
        gift(1, 1).encode(&mut writer);
        writer.into_inner()
    };
    assert!(registry.decode("test.gift", &valid).is_ok());
    let truncated = &valid[..valid.len() - 1];
    assert_eq!(
        registry.decode("test.gift", truncated).err().unwrap(),
        CommandRegistryError::Decode {
            kind: "test.gift".to_owned(),
            source: DecodeError::UnexpectedEnd
        }
    );
    let mut padded = valid.clone();
    padded.push(0);
    assert!(matches!(
        registry.decode("test.gift", &padded),
        Err(CommandRegistryError::Decode {
            source: DecodeError::TrailingBytes,
            ..
        })
    ));
}

#[test]
fn registering_a_kind_twice_is_an_error() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder.register_command::<Gift>().unwrap();
    assert!(builder.register_command::<Gift>().is_err());
}

#[test]
fn byte_reader_reads_what_canon_writer_writes() {
    let mut writer = CanonWriter::new_vec();
    writer
        .write_u8(7)
        .write_bool(true)
        .write_u16(300)
        .write_u32(70_000)
        .write_u64(1 << 40)
        .write_i32(-5)
        .write_i64(-6)
        .write_fx(Fx::from_ratio(1, 4))
        .write_str("héllo")
        .write_bytes_prefixed(&[1, 2, 3]);
    let bytes = writer.into_inner();
    let mut reader = ByteReader::new(&bytes);
    assert_eq!(reader.read_u8(), Ok(7));
    assert_eq!(reader.read_bool(), Ok(true));
    assert_eq!(reader.read_u16(), Ok(300));
    assert_eq!(reader.read_u32(), Ok(70_000));
    assert_eq!(reader.read_u64(), Ok(1 << 40));
    assert_eq!(reader.read_i32(), Ok(-5));
    assert_eq!(reader.read_i64(), Ok(-6));
    assert_eq!(reader.read_fx(), Ok(Fx::from_ratio(1, 4)));
    assert_eq!(reader.read_str(), Ok("héllo"));
    assert_eq!(reader.read_bytes_prefixed(), Ok(&[1u8, 2, 3][..]));
    assert!(reader.is_empty());
    assert_eq!(reader.read_u8(), Err(DecodeError::UnexpectedEnd));
    assert_eq!(ByteReader::new(&[2]).read_bool(), Err(DecodeError::Invalid));
    // A length that claims more bytes than exist.
    let mut lying = CanonWriter::new_vec();
    lying.write_u64(100);
    assert_eq!(
        ByteReader::new(lying.as_bytes()).read_bytes_prefixed(),
        Err(DecodeError::UnexpectedEnd)
    );
    let denial = Denial::new("a").with_cause(Denial::new("b").with_cause(Denial::new("c")));
    assert_eq!(denial.keys(), ["a", "b", "c"]);
    let _ = World::new();
}

fn set_gold(agent_index: u32, amount: i64) -> SetGold {
    SetGold {
        agent: agent(agent_index),
        amount: Fx::from_int(amount),
    }
}

#[test]
fn same_tick_commands_apply_by_issuer_then_seq_not_by_arrival_or_seq_alone() {
    // Issuer 2 has the *lowest* seq, issuer 1 the highest: ordering by
    // `(issuer, seq)` ends with issuer 2's value, ordering by `seq` first with
    // issuer 1's, and arrival order depends on the permutation.
    let commands = [(2u32, 1u64, 20i64), (3, 4, 30), (1, 9, 10), (1, 10, 11)];
    let permutations: [[usize; 4]; 4] = [[0, 1, 2, 3], [3, 2, 1, 0], [2, 0, 3, 1], [1, 3, 0, 2]];
    for order in permutations {
        let mut sim = bare_sim();
        for index in order {
            let (issuer, seq, amount) = commands[index];
            sim.submit(Issuer(issuer), seq, set_gold(7, amount))
                .unwrap();
        }
        sim.step().unwrap();
        // Order of application: (1,9)=10, (1,10)=11, (2,1)=20, (3,4)=30.
        assert_eq!(
            gold_of(&sim, agent(7)),
            Some(Fx::from_int(30)),
            "order {order:?}"
        );
        let ran: Vec<(u32, u64)> = sim
            .command_log()
            .records()
            .iter()
            .map(|r| (r.issuer.0, r.seq))
            .collect();
        assert_eq!(ran, [(1, 9), (1, 10), (2, 1), (3, 4)]);
    }
    // Without issuer 3 the winner is issuer 2 (lowest seq, but higher issuer).
    let mut sim = bare_sim();
    sim.submit(Issuer(1), 10, set_gold(7, 11)).unwrap();
    sim.submit(Issuer(2), 1, set_gold(7, 20)).unwrap();
    sim.step().unwrap();
    assert_eq!(gold_of(&sim, agent(7)), Some(Fx::from_int(20)));
}

#[test]
fn two_commands_of_one_tick_draw_independent_randoms() {
    let mut sim = bare_sim();
    // Same tick, same target entity, same purpose.
    sim.submit(Issuer(1), 1, Roll { slot: 0 }).unwrap();
    sim.submit(Issuer(2), 1, Roll { slot: 1 }).unwrap();
    sim.submit(Issuer(1), 2, Roll { slot: 2 }).unwrap();
    sim.step().unwrap();
    let draws = [
        common::wealth_of(&sim, 0),
        common::wealth_of(&sim, 1),
        common::wealth_of(&sim, 2),
    ];
    assert!(
        draws[0] != draws[1] && draws[0] != draws[2] && draws[1] != draws[2],
        "{draws:?}"
    );
    // Still deterministic: a second run draws the same numbers.
    let mut again = bare_sim();
    again.submit(Issuer(2), 1, Roll { slot: 1 }).unwrap();
    again.submit(Issuer(1), 2, Roll { slot: 2 }).unwrap();
    again.submit(Issuer(1), 1, Roll { slot: 0 }).unwrap();
    again.step().unwrap();
    assert_eq!(common::wealth_of(&again, 0), draws[0]);
    assert_eq!(common::wealth_of(&again, 1), draws[1]);
    assert_eq!(common::wealth_of(&again, 2), draws[2]);
}

#[test]
fn idempotency_is_checked_against_what_was_applied() {
    // Commands that reach the engine before their boundary may come in any
    // order; once a later seq of an issuer has been applied, an earlier seq
    // that arrives afterwards is stale.
    let mut early = bare_sim();
    early.submit_at(5, Issuer(1), 1, set_gold(0, 1)).unwrap();
    early.submit_at(0, Issuer(1), 2, set_gold(1, 1)).unwrap();
    early.run(6).unwrap();
    assert_eq!(early.command_log().len(), 2);

    let mut late = bare_sim();
    late.submit_at(0, Issuer(1), 2, set_gold(1, 1)).unwrap();
    late.step().unwrap();
    assert_eq!(
        late.submit_at(5, Issuer(1), 1, set_gold(0, 1)).unwrap_err(),
        SubmitError::Stale {
            issuer: Issuer(1),
            seq: 2 - 1
        }
    );
}

// --- content swaps -------------------------------------------------------------

/// A rate table: the sort of thing compiled content is.
#[derive(Debug)]
struct Rates {
    bonus: i64,
}

impl Resource for Rates {
    const NAME: &'static str = "test.rates";

    fn fingerprint(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out[..8].copy_from_slice(&self.bonus.to_le_bytes());
        out
    }
}

/// Another type under the same name.
struct Imposter;

impl Resource for Imposter {
    const NAME: &'static str = "test.rates";

    fn fingerprint(&self) -> [u8; 32] {
        [0; 32]
    }
}

struct Stranger;

impl Resource for Stranger {
    const NAME: &'static str = "test.stranger";

    fn fingerprint(&self) -> [u8; 32] {
        [0; 32]
    }
}

fn pay_bonus(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let rates = ctx.resource::<Rates>()?;
    out.emit(
        0,
        AddWealth {
            region: RegionId::new(0, 0),
            amount: Fx::from_int(rates.bonus),
        },
    );
    Ok(())
}

fn rates_sim(bonus: i64) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .resource(Arc::new(Rates { bonus }))
        .unwrap()
        .add_system(SystemSpec::decide(
            "pay_bonus",
            Schedule::daily(),
            Access::new().resource::<Rates>().write::<RegionTable>(),
            pay_bonus,
        ))
        .unwrap()
        .register_command::<Gift>()
        .unwrap();
    builder.build(common::test_world()).unwrap()
}

fn swap_to(bonus: i64, fingerprint: u8) -> ContentSwap {
    ContentSwap::new([fingerprint; 32]).with_resource(Arc::new(Rates { bonus }))
}

fn region0(sim: &Sim) -> Fx {
    sim.world()
        .table::<RegionTable>()
        .unwrap()
        .get_wealth(RegionId::new(0, 0))
        .unwrap()
}

#[test]
fn a_swap_applies_at_the_boundary_before_the_commands_and_is_logged() {
    let mut sim = rates_sim(1);
    sim.run(2).unwrap();
    sim.submit(Issuer(1), 1, gift(0, 5)).unwrap();
    sim.apply_content_swap(swap_to(5, 9)).unwrap();
    assert_eq!(sim.world().resource::<Rates>().unwrap().bonus, 5);
    sim.step().unwrap();
    // Two ticks at 1, then the tick of the swap at 5.
    assert_eq!(region0(&sim), Fx::from_int(7));

    let records: Vec<_> = sim.command_log().sourced().collect();
    assert_eq!(records.len(), 2);
    let (swap, source) = records[0];
    assert_eq!(source, CommandSource::Engine);
    assert_eq!(swap.kind, CONTENT_SWAP_KIND);
    assert_eq!(swap.tick, 2);
    assert_eq!(swap.seq, 0);
    assert_eq!(swap.outcome, CommandOutcome::Applied);
    assert_eq!(parse_content_swap_payload(&swap.payload), Some([9; 32]));
    // The swap comes before the command of the same boundary.
    assert_eq!(records[1].1, CommandSource::External);
    assert_eq!(records[1].0.tick, 2);
}

#[test]
fn queued_commands_run_with_the_new_resources_and_a_second_swap_has_the_next_seq() {
    let mut sim = rates_sim(1);
    sim.submit_at(3, Issuer(1), 1, gift(0, 1)).unwrap();
    sim.run(1).unwrap();
    sim.apply_content_swap(swap_to(2, 1)).unwrap();
    assert_eq!(sim.pending_commands(), 1, "the swap leaves the queue alone");
    sim.run(1).unwrap();
    sim.apply_content_swap(swap_to(3, 2)).unwrap();
    sim.run(2).unwrap();
    let swaps: Vec<_> = sim
        .command_log()
        .sourced()
        .filter(|(_, source)| *source == CommandSource::Engine)
        .map(|(record, _)| (record.tick, record.seq))
        .collect();
    assert_eq!(swaps, [(1, 0), (2, 1)]);
    // Ticks 0 to 3 pay 1, 2, 3, 3.
    assert_eq!(region0(&sim), Fx::from_int(9));
    assert!(
        sim.command_log()
            .records()
            .iter()
            .any(|r| r.kind == Gift::KIND)
    );
}

#[test]
fn a_swap_moves_no_hash_by_itself_and_a_run_without_swaps_has_none_in_its_log() {
    // A swap to resources that compute the same thing: the world is the same.
    let mut plain = rates_sim(3);
    plain.run(6).unwrap();
    let mut swapped = rates_sim(3);
    swapped.run(2).unwrap();
    swapped.apply_content_swap(swap_to(3, 7)).unwrap();
    swapped.run(4).unwrap();
    assert_eq!(swapped.world().hash(), plain.world().hash());
    assert_eq!(swapped.hash_log(), plain.hash_log());
    // The log is what records the swap.
    assert_ne!(swapped.command_log().hash(), plain.command_log().hash());
    assert!(plain.command_log().is_empty());
    assert!(
        plain
            .command_log()
            .sourced()
            .all(|(_, source)| source != CommandSource::Engine)
    );
}

#[test]
fn a_snapshot_taken_before_a_swap_keeps_its_resources() {
    let mut sim = rates_sim(1);
    let before = sim.snapshot();
    sim.apply_content_swap(swap_to(4, 1)).unwrap();
    assert_eq!(before.resource::<Rates>().unwrap().bonus, 1);
    assert_eq!(sim.snapshot().resource::<Rates>().unwrap().bonus, 4);
    assert_ne!(
        before.resource_fingerprints(),
        sim.snapshot().resource_fingerprints()
    );
}

#[test]
fn a_swap_that_cannot_apply_changes_nothing() {
    let mut sim = rates_sim(1);
    let refused = [
        (ContentSwap::new([1; 32]), SwapError::Empty),
        (
            ContentSwap::new([1; 32])
                .with_resource(Arc::new(Rates { bonus: 2 }))
                .with_resource(Arc::new(Rates { bonus: 3 })),
            SwapError::Duplicate("test.rates"),
        ),
        (
            ContentSwap::new([1; 32]).with_resource(Arc::new(Stranger)),
            SwapError::Unknown("test.stranger"),
        ),
        (
            ContentSwap::new([1; 32]).with_resource(Arc::new(Imposter)),
            SwapError::TypeMismatch("test.rates"),
        ),
        // One good value does not carry a bad one along.
        (
            ContentSwap::new([1; 32])
                .with_resource(Arc::new(Rates { bonus: 8 }))
                .with_resource(Arc::new(Stranger)),
            SwapError::Unknown("test.stranger"),
        ),
    ];
    for (swap, error) in refused {
        assert_eq!(sim.check_content_swap(&swap), Err(error));
        assert_eq!(sim.apply_content_swap(swap), Err(error));
        assert_eq!(sim.world().resource::<Rates>().unwrap().bonus, 1);
        assert!(sim.command_log().is_empty(), "{error}");
    }
}

fn fail(_: &mut parva_sim::ApplyCtx<'_>) -> Result<(), SystemError> {
    Err(SystemError::Failed("scripted failure".to_owned()))
}

#[test]
fn a_halted_simulation_takes_no_swap() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .resource(Arc::new(Rates { bonus: 1 }))
        .unwrap()
        .add_system(SystemSpec::exclusive(
            "fail",
            Schedule::daily(),
            Access::new(),
            fail,
        ))
        .unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();
    assert!(sim.step().is_err());
    assert!(sim.is_halted());
    assert_eq!(
        sim.apply_content_swap(swap_to(2, 1)),
        Err(SwapError::Halted)
    );
    assert_eq!(sim.world().resource::<Rates>().unwrap().bonus, 1);
}

#[test]
fn a_state_from_before_a_swap_cannot_be_rewound_to() {
    // The glass box keeps keyframes taken with the old resources; after a swap
    // they are not this simulation's any more.
    let mut sim = rates_sim(1);
    sim.run(2).unwrap();
    let before = sim.world().clone();
    sim.apply_content_swap(swap_to(2, 1)).unwrap();
    sim.run(2).unwrap();
    assert_eq!(
        sim.rewind_to(&before, &[], &[], &[]).unwrap_err(),
        RewindError::ContentMismatch
    );
    // A state taken after the swap is fine.
    let after = sim.world().clone();
    sim.run(1).unwrap();
    sim.rewind_to(&after, &[], &[], &[]).unwrap();
}

#[test]
fn the_swap_payload_reads_back_and_refuses_anything_else() {
    let payload = parva_sim::content_swap_payload(&[3; 32]);
    assert_eq!(parse_content_swap_payload(&payload), Some([3; 32]));
    assert_eq!(parse_content_swap_payload(&[]), None);
    assert_eq!(
        parse_content_swap_payload(&payload[..payload.len() - 1]),
        None
    );
    let mut longer = payload.clone();
    longer.push(0);
    assert_eq!(parse_content_swap_payload(&longer), None);
}

#[test]
fn a_rewind_keeps_the_swaps_made_at_the_boundary_of_its_state_and_nothing_after() {
    let mut sim = rates_sim(1);
    sim.run(2).unwrap();
    sim.apply_content_swap(swap_to(2, 1)).unwrap();
    // The state a keyframe takes right after the swap.
    let keyframe = sim.world().clone();
    sim.submit(Issuer(1), 1, gift(0, 1)).unwrap();
    sim.run(3).unwrap();
    sim.apply_content_swap(swap_to(2, 1)).unwrap();
    let log: Vec<_> = sim
        .command_log()
        .sourced()
        .map(|(record, source)| (record.clone(), source))
        .collect();
    assert_eq!(log.len(), 3);

    sim.rewind_to(&keyframe, &[], &log, &[]).unwrap();
    // The swap at the keyframe's own tick stays; the command that ran at that tick
    // after it, and the later swap, are history that has not happened yet.
    let kept: Vec<_> = sim
        .command_log()
        .sourced()
        .map(|(record, source)| (record.tick, source))
        .collect();
    assert_eq!(kept, [(2, CommandSource::Engine)]);
}

fn promise_sim() -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder.register_command::<Promise>().unwrap();
    builder.build(common::test_world()).unwrap()
}

#[test]
fn a_command_that_never_refuses_applies_and_is_logged_like_any_other() {
    let mut sim = promise_sim();
    let kept = Promise {
        agent: agent(2),
        broken: false,
    };
    sim.submit(Issuer(1), 1, kept).unwrap();
    let report = sim.step().unwrap();
    assert_eq!((report.commands_applied, report.commands_rejected), (1, 0));
    assert_eq!(gold_of(&sim, agent(2)), Some(Fx::from_int(999)));
    assert_eq!(
        sim.command_log().records()[0].outcome,
        CommandOutcome::Applied
    );
}

#[test]
fn a_command_that_refuses_although_it_said_it_never_does_halts_the_simulation() {
    let mut sim = promise_sim();
    let broken = Promise {
        agent: agent(2),
        broken: true,
    };
    sim.set_causality(Some(8));
    sim.submit(Issuer(4), 7, broken).unwrap();
    assert_eq!(
        sim.step().unwrap_err(),
        TickError::CommandApplyRefused {
            tick: 0,
            issuer: Issuer(4),
            seq: 7,
            kind: "test.promise",
            key: "promise.broken".to_owned(),
        }
    );
    assert!(sim.is_halted());
    // The command that halted the run is on record: without it a replay of the
    // log would run through.
    let record = &sim.command_log().records()[0];
    assert_eq!(
        (record.issuer, record.seq, record.kind.as_str()),
        (Issuer(4), 7, Promise::KIND)
    );
    assert_eq!(
        record.outcome,
        CommandOutcome::Rejected {
            key: "promise.broken".to_owned()
        }
    );
    let (_, decision) = sim.causality().unwrap().commands().next().unwrap();
    assert_eq!(
        decision.outcome,
        DecisionOutcome::Rejected(Denial::new("promise.broken"))
    );
    // No copy of the state was kept: what the command wrote is still there.
    assert_eq!(gold_of(&sim, agent(2)), Some(Fx::from_int(999)));
    assert_eq!(sim.step().unwrap_err(), TickError::Halted);
    let kept = Promise {
        agent: agent(2),
        broken: false,
    };
    assert_eq!(
        sim.submit(Issuer(4), 8, kept).unwrap_err(),
        SubmitError::Halted
    );
}

/// A command whose layout is `$layout`.
macro_rules! laid_out {
    ($name:ident, $layout:expr) => {
        struct $name;

        impl Command for $name {
            const KIND: &'static str = stringify!($name);
            const PAYLOAD: PayloadSchema = PayloadSchema::Declared($layout);

            fn encode(&self, _: &mut CanonWriter<Vec<u8>>) {}

            fn decode(_: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
                Ok($name)
            }

            fn validate(&self, _: &parva_sim::Snapshot, _: Issuer) -> Result<(), Denial> {
                Ok(())
            }

            fn apply(&self, _: &mut parva_sim::ApplyCtx<'_>) -> Result<(), Denial> {
                Ok(())
            }
        }
    };
}

laid_out!(
    OptionOfNothing,
    PayloadLayout::from_static(&[FieldKind::U64, FieldKind::RowOption { row_field: 0 }])
);
laid_out!(
    OptionBeforeItsRow,
    PayloadLayout::from_static(&[
        FieldKind::RowOption { row_field: 1 },
        FieldKind::RowRaw(RowTable::Fixed("agent")),
    ])
);

#[test]
fn a_command_layout_is_checked_when_the_command_is_registered() {
    let mut registry = CommandRegistry::new();
    for error in [
        registry.register::<OptionOfNothing>().unwrap_err(),
        registry.register::<OptionBeforeItsRow>().unwrap_err(),
    ] {
        assert!(
            matches!(
                error,
                CommandRegistryError::Layout {
                    source: LayoutError::BadRowField { .. },
                    ..
                }
            ),
            "{error}"
        );
    }
    assert_eq!(registry.kinds().count(), 0);
    registry.register::<Gift>().unwrap();
    registry.register::<ChooseOption>().unwrap();
    // `Gift` declared nothing; the engine's own command did.
    let declared: Vec<&str> = registry.payload_layouts().map(|(kind, _)| kind).collect();
    assert_eq!(declared, [ChooseOption::KIND]);
}

/// Moves every row by ten and every option named by a row by one.
struct Shift {
    asked: Vec<(String, u64, u16)>,
}

impl RefMapper for Shift {
    fn content(&mut self, _: &str, index: u32) -> Result<u32, String> {
        Ok(index)
    }

    fn row(&mut self, _: &str, index: u32) -> Result<u32, String> {
        Ok(index + 10)
    }

    fn row_option(&mut self, table: &str, row: u64, option: u16) -> Result<u16, String> {
        self.asked.push((table.to_owned(), row, option));
        Ok(option + 1)
    }
}

#[test]
fn the_layout_of_a_choice_reads_what_the_command_writes() {
    let command = ChooseOption {
        choice: parva_sim::pending_choice_id((3 << 32) | 4),
        option: 2,
    };
    let mut payload = CanonWriter::new_vec();
    command.encode(&mut payload);
    let PayloadSchema::Declared(layout) = ChooseOption::PAYLOAD else {
        panic!("the choice declares its layout");
    };
    let mut shift = Shift { asked: Vec::new() };
    let (key, moved) = layout.remap(0, &payload.into_inner(), &mut shift).unwrap();
    assert_eq!(key, 0);
    // The option is asked for by the row as it was written.
    assert_eq!(
        shift.asked,
        [("pending_choice".to_owned(), (3 << 32) | 4, 2)]
    );
    let moved = ChooseOption::decode(&mut ByteReader::new(&moved)).unwrap();
    assert_eq!(moved.choice.to_raw(), (3 << 32) | 14);
    assert_eq!(moved.option, 3);
}
