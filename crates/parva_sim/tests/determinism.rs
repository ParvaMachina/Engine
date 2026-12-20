//! Determinism: the same seed and command log give the same state at every
//! tick; a different seed does not; submission order does not matter.

mod common;

use parva_det::rng_u64;
use parva_sim::{CommandOutcome, CommandRecord, Fx, Issuer, Sim};

use common::{AgentId, Fragile, Gift, RegionId, SetGold, Settle};

const TICKS: u64 = 3650;

/// One scheduled command of the scripted run.
#[derive(Clone, Debug)]
struct Planned {
    tick: u64,
    issuer: u32,
    seq: u64,
    action: Action,
}

#[derive(Clone, Debug)]
enum Action {
    Gift(u32, i64),
    Settle(u32, u32),
    Fragile(u32),
    SetGold(u32, i64),
    /// Refused at submission (not positive); never reaches the log.
    BadGift,
}

/// A deterministic script: about a hundred commands over ten years from
/// three issuers, some of which the plague will have made impossible, plus
/// every ~200 ticks a bundle of order-sensitive commands that share a tick.
///
/// Sequence numbers are one global counter in tick order, so inside a bundle
/// the issuer that comes first in `(issuer, seq)` order has the *highest* seq:
/// ordering by seq, by arrival, or by issuer alone each ends on a different
/// gold value.
fn script() -> Vec<Planned> {
    let mut raw: Vec<(u64, u32, Action)> = Vec::new();
    let mut tick = 3u64;
    let mut n = 0u64;
    while tick < TICKS {
        let issuer = u32::try_from(rng_u64(1, n, 0) % 3).unwrap();
        let pick = rng_u64(1, n, 1);
        let action = match pick % 6 {
            0..=2 => Action::Gift(
                u32::try_from(pick >> 8 & 0x3F).unwrap(),
                1 + i64::try_from(pick >> 16 & 7).unwrap(),
            ),
            3 => Action::Settle(
                u32::try_from(pick >> 8 & 7).unwrap(),
                1 + u32::try_from(pick >> 16 & 3).unwrap(),
            ),
            4 => Action::Fragile(u32::try_from(pick >> 8 & 0x3F).unwrap()),
            _ => Action::BadGift,
        };
        raw.push((tick, issuer, action));
        tick += 1 + rng_u64(1, n, 2) % 70;
        n += 1;
    }
    for bundle_tick in (100..TICKS).step_by(211) {
        let agent = u32::try_from(bundle_tick % 40).unwrap();
        // Pushed in this order, so issuer 2 gets the lowest seq, issuer 0 the highest.
        for (issuer, amount) in [(2, 5), (1, 9), (1, 11), (0, 7)] {
            raw.push((bundle_tick, issuer, Action::SetGold(agent, amount)));
        }
    }
    raw.sort_by_key(|(tick, _, _)| *tick); // stable: keeps the push order within a tick
    raw.into_iter()
        .zip(1u64..)
        .map(|((tick, issuer, action), seq)| Planned {
            tick,
            issuer,
            seq,
            action,
        })
        .collect()
}

/// Submits one planned command. `true` when the engine accepted it.
fn submit(sim: &mut Sim, command: &Planned) -> bool {
    let issuer = Issuer(command.issuer);
    let result = match command.action {
        Action::Gift(agent, amount) => sim
            .submit_at(
                command.tick,
                issuer,
                command.seq,
                Gift {
                    agent: AgentId::new(agent, 0),
                    amount: Fx::from_int(amount),
                },
            )
            .map(drop),
        Action::Settle(region, count) => sim
            .submit_at(
                command.tick,
                issuer,
                command.seq,
                Settle {
                    region: RegionId::new(region, 0),
                    count,
                },
            )
            .map(drop),
        Action::Fragile(agent) => sim
            .submit_at(
                command.tick,
                issuer,
                command.seq,
                Fragile {
                    agent: AgentId::new(agent, 0),
                },
            )
            .map(drop),
        Action::SetGold(agent, amount) => sim
            .submit_at(
                command.tick,
                issuer,
                command.seq,
                SetGold {
                    agent: AgentId::new(agent, 0),
                    amount: Fx::from_int(amount),
                },
            )
            .map(drop),
        Action::BadGift => sim
            .submit_at(
                command.tick,
                issuer,
                command.seq,
                Gift {
                    agent: AgentId::new(0, 0),
                    amount: Fx::ZERO,
                },
            )
            .map(drop),
    };
    result.is_ok()
}

fn run_scripted(seed: u64, order: &[Planned]) -> Sim {
    let mut sim = common::full_sim(seed);
    for command in order {
        submit(&mut sim, command);
    }
    sim.run(TICKS).unwrap();
    sim
}

/// A deterministic shuffle (Fisher-Yates over the counter-based RNG).
fn shuffled(commands: &[Planned], salt: u64) -> Vec<Planned> {
    let mut out = commands.to_vec();
    for i in (1..out.len()).rev() {
        let j =
            usize::try_from(rng_u64(salt, u64::try_from(i).unwrap(), 0) % (i as u64 + 1)).unwrap();
        out.swap(i, j);
    }
    out
}

#[test]
fn the_script_exercises_every_outcome() {
    let sim = run_scripted(1, &script());
    let log = sim.command_log();
    assert!(log.len() > 50, "{} commands", log.len());
    let applied = log
        .records()
        .iter()
        .filter(|r| r.outcome == CommandOutcome::Applied)
        .count();
    let rejected = log.len() - applied;
    assert!(
        applied > 10 && rejected > 0,
        "applied {applied}, rejected {rejected}"
    );
    assert!(
        !sim.world()
            .table::<common::AgentTable>()
            .unwrap()
            .is_empty()
    );
    let ledgers = sim.world().table::<common::LedgerTable>().unwrap();
    assert!(
        ledgers.get_deaths(common::ledger_id()).unwrap() > 0,
        "plagues happened"
    );
    assert!(
        ledgers.get_births(common::ledger_id()).unwrap() > 0,
        "censuses happened"
    );
}

#[test]
fn same_seed_and_commands_give_the_same_hash_every_tick() {
    let script = script();
    let a = run_scripted(42, &script);
    let b = run_scripted(42, &script);
    assert_eq!(a.tick(), TICKS);
    assert_eq!(a.hash_log().len(), usize::try_from(TICKS).unwrap());
    assert_eq!(a.hash_log().entries(), b.hash_log().entries());
    assert_eq!(a.hash_log().first_divergence(b.hash_log()), None);
    assert_eq!(a.command_log(), b.command_log());
    assert_eq!(a.world().canonical_bytes(), b.world().canonical_bytes());
    // The incremental hash never drifts from the from-scratch one.
    assert_eq!(a.world().hash(), a.world().hash_from_scratch());
    assert_eq!(
        a.world().hash(),
        a.hash_log().entries().last().unwrap().hash
    );
}

#[test]
fn a_different_seed_gives_a_different_final_hash() {
    let script = script();
    let a = run_scripted(42, &script);
    let b = run_scripted(43, &script);
    assert_ne!(a.world().hash(), b.world().hash());
    // They already diverge on the very first tick (the daily income draws randoms).
    assert_eq!(a.hash_log().first_divergence(b.hash_log()), Some(0));
}

#[test]
fn a_different_command_log_gives_a_different_run() {
    let script = script();
    let full = run_scripted(42, &script);
    let fewer = run_scripted(42, &script[..script.len() - 25]);
    assert_ne!(full.world().hash(), fewer.world().hash());
    let first = fewer.hash_log().first_divergence(full.hash_log()).unwrap();
    assert!(
        first >= script[script.len() - 25].tick,
        "diverges only once the missing commands are due"
    );
}

#[test]
fn submission_order_does_not_change_the_run() {
    let script = script();
    let reference = run_scripted(42, &script);
    for salt in 1..=4u64 {
        let order = shuffled(&script, salt);
        assert_ne!(
            order
                .iter()
                .map(|c| (c.tick, c.issuer, c.seq))
                .collect::<Vec<_>>(),
            script
                .iter()
                .map(|c| (c.tick, c.issuer, c.seq))
                .collect::<Vec<_>>(),
            "the shuffle must actually reorder"
        );
        let run = run_scripted(42, &order);
        assert_eq!(
            run.hash_log().entries(),
            reference.hash_log().entries(),
            "salt {salt}"
        );
        assert_eq!(run.command_log(), reference.command_log(), "salt {salt}");
    }
}

#[test]
fn the_command_log_is_a_complete_replay_recipe() {
    let original = run_scripted(42, &script());
    let mut replay = common::full_sim(42);
    // Feed the log back in reverse: order of submission is irrelevant.
    let records: Vec<CommandRecord> = original
        .command_log()
        .records()
        .iter()
        .rev()
        .cloned()
        .collect();
    for record in &records {
        replay.submit_record(record).unwrap();
    }
    replay.run(TICKS).unwrap();
    assert_eq!(replay.hash_log().entries(), original.hash_log().entries());
    assert_eq!(replay.command_log(), original.command_log());
}

#[test]
fn snapshots_taken_along_the_way_do_not_change_the_run() {
    let script = script();
    let reference = run_scripted(42, &script);

    let mut observed = common::full_sim(42);
    for command in &script {
        submit(&mut observed, command);
    }
    let mut kept = Vec::new();
    for tick in 0..TICKS {
        if tick % 97 == 0 {
            kept.push((observed.snapshot(), observed.world().hash()));
        }
        observed.step().unwrap();
    }
    assert_eq!(
        observed.hash_log().entries(),
        reference.hash_log().entries()
    );
    // Every snapshot still reads exactly what it saw.
    for (snapshot, hash) in &kept {
        assert_eq!(snapshot.hash(), *hash);
        assert_eq!(snapshot.hash(), snapshot.hash_from_scratch());
    }
}
