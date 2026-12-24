//! Write attribution: who wrote each cell last, exact to the cell, and nothing
//! the world can see.

mod common;

use parva_sim::{CommandSource, Fx, Issuer, Sim, Writer};

use common::*;

const GIFTER: Issuer = Issuer(5);

fn agent(index: u32) -> AgentId {
    AgentId::new(index, 0)
}

fn system_id(sim: &Sim, name: &str) -> u32 {
    sim.systems()
        .iter()
        .find(|system| system.name() == name)
        .unwrap()
        .id()
}

fn gift(sim: &mut Sim, tick: u64, seq: u64, to: u32, amount: i64) {
    sim.submit_at(
        tick,
        GIFTER,
        seq,
        Gift {
            agent: agent(to),
            amount: Fx::from_int(amount),
        },
    )
    .unwrap();
}

#[test]
fn attribution_changes_neither_the_state_nor_the_logs() {
    let mut plain = full_sim(0xA77);
    let mut watched = full_sim(0xA77);
    watched.set_attribution(true);
    for sim in [&mut plain, &mut watched] {
        gift(sim, 3, 1, 4, 2);
        sim.submit_at(
            10,
            Issuer(1),
            1,
            Settle {
                region: RegionId::new(2, 0),
                count: 3,
            },
        )
        .unwrap();
        // Past the plague (tick 500) and the census, with a refused command on the way.
        sim.submit_at(20, Issuer(1), 2, Fragile { agent: agent(1) })
            .unwrap();
        sim.run(600).unwrap();
    }
    assert_eq!(watched.world().hash(), plain.world().hash());
    assert_eq!(watched.world().hash(), watched.world().hash_from_scratch());
    assert_eq!(watched.hash_log().entries(), plain.hash_log().entries());
    assert_eq!(
        watched.world().canonical_bytes(),
        plain.world().canonical_bytes()
    );
    assert_eq!(watched.command_log().hash(), plain.command_log().hash());
    assert!(watched.attributed_cells() > 0);
    assert!(!watched.attribution_truncated());
    assert_eq!(plain.attributed_cells(), 0);
    assert!(!plain.attribution_enabled());
}

#[test]
fn a_command_is_named_with_its_issuer_sequence_and_lane() {
    let mut sim = full_sim(1);
    sim.set_attribution(true);
    gift(&mut sim, 2, 9, 3, 7);
    sim.run(3).unwrap();
    // Nothing else writes an agent's gold in these ticks: tax is monthly.
    let (tick, writer) = sim.last_writer("agent", 3, "gold").unwrap();
    assert_eq!(tick, 2);
    assert_eq!(
        writer,
        Writer::Command {
            issuer: GIFTER,
            seq: 9,
            kind: "test.gift",
            source: CommandSource::External,
        }
    );
    // Other agents were not touched.
    assert_eq!(sim.last_writer("agent", 4, "gold"), None);
}

#[test]
fn a_decide_systems_effects_and_an_exclusive_system_are_told_apart() {
    let mut sim = full_sim(2);
    sim.set_attribution(true);
    sim.run(1).unwrap();
    let income = system_id(&sim, "income");
    let ageing = system_id(&sim, "ageing");
    // The daily income system adds to region wealth through its effects.
    let (tick, writer) = sim.last_writer("region", 0, "wealth").unwrap();
    assert_eq!(tick, 0);
    assert_eq!(writer, Writer::Effects { system: income });
    // Ageing runs at tick 0 and makes every agent a month older.
    let (tick, writer) = sim.last_writer("agent", 7, "age").unwrap();
    assert_eq!(tick, 0);
    assert_eq!(writer, Writer::Exclusive { system: ageing });
}

#[test]
fn an_event_subscriber_is_named_with_the_event_and_the_slot_allocator_is_tracked() {
    let mut sim = full_sim(3);
    sim.set_attribution(true);
    sim.run_until(PLAGUE_PERIOD + 1).unwrap();
    let (tick, writer) = sim.last_writer("ledger", 0, "deaths").unwrap();
    assert_eq!(tick, PLAGUE_PERIOD);
    assert_eq!(
        writer,
        Writer::Event {
            kind: PLAGUE,
            seq: 0,
            subscriber: 0,
        }
    );
    // A removed row's generation moved: the allocator's columns are columns too.
    let removed: Vec<u32> = (0..AGENTS)
        .filter(|slot| {
            sim.last_writer("agent", *slot, "$generations")
                .is_some_and(|(tick, writer)| {
                    tick == PLAGUE_PERIOD && matches!(writer, Writer::Event { .. })
                })
        })
        .collect();
    assert!(!removed.is_empty());
}

#[test]
fn a_write_of_the_same_value_is_not_a_write() {
    let mut sim = full_sim(4);
    sim.set_attribution(true);
    // Agent 2 starts with ten gold: setting ten changes nothing.
    sim.submit(
        Issuer(1),
        1,
        SetGold {
            agent: agent(2),
            amount: Fx::from_int(10),
        },
    )
    .unwrap();
    sim.run(1).unwrap();
    assert_eq!(sim.last_writer("agent", 2, "gold"), None);

    sim.submit(
        Issuer(1),
        2,
        SetGold {
            agent: agent(2),
            amount: Fx::from_int(11),
        },
    )
    .unwrap();
    sim.run(1).unwrap();
    let (tick, writer) = sim.last_writer("agent", 2, "gold").unwrap();
    assert_eq!(tick, 1);
    assert!(matches!(writer, Writer::Command { seq: 2, .. }));
}

#[test]
fn a_refused_command_leaves_no_writer_behind() {
    let mut sim = full_sim(5);
    sim.set_attribution(true);
    // `Fragile` writes gold and the ledger, then refuses; the engine restores the state.
    sim.submit(Issuer(1), 1, Fragile { agent: agent(1) })
        .unwrap();
    sim.run(2).unwrap();
    // The monthly tax may well pay agent 1: what it must not be is the command.
    assert!(!matches!(
        sim.last_writer("agent", 1, "gold"),
        Some((_, Writer::Command { .. }))
    ));
    assert_eq!(sim.last_writer("ledger", 0, "deaths"), None);
    assert!(sim.command_log().records()[0].outcome != parva_sim::CommandOutcome::Applied);
}

#[test]
fn two_commands_of_one_tick_keep_their_own_cells() {
    let mut sim = full_sim(6);
    sim.set_attribution(true);
    gift(&mut sim, 0, 1, 1, 3);
    sim.submit(
        Issuer(8),
        4,
        Gift {
            agent: agent(2),
            amount: Fx::from_int(1),
        },
    )
    .unwrap();
    sim.run(1).unwrap();
    let first = sim.last_writer("agent", 1, "gold").unwrap().1;
    let second = sim.last_writer("agent", 2, "gold").unwrap().1;
    assert!(matches!(
        first,
        Writer::Command {
            issuer: Issuer(5),
            seq: 1,
            ..
        }
    ));
    assert!(matches!(
        second,
        Writer::Command {
            issuer: Issuer(8),
            seq: 4,
            ..
        }
    ));
}

#[test]
fn the_record_starts_where_attribution_was_switched_on_and_off_forgets_it() {
    let mut sim = full_sim(7);
    gift(&mut sim, 1, 1, 0, 2);
    sim.run(3).unwrap();
    sim.set_attribution(true);
    assert_eq!(sim.attribution_since(), 3);
    // What was written before is not attributed.
    assert_eq!(sim.last_writer("agent", 0, "gold"), None);
    gift(&mut sim, 4, 2, 0, 2);
    sim.run(3).unwrap();
    assert!(sim.last_writer("agent", 0, "gold").is_some());

    sim.set_attribution(false);
    assert!(!sim.attribution_enabled());
    assert_eq!(sim.last_writer("agent", 0, "gold"), None);
    assert_eq!(sim.attributed_cells(), 0);
}
