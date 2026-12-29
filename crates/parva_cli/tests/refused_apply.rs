//! A command that refuses in `apply` although it declared it never does
//! (`Command::APPLY_NEVER_REFUSES`) halts the run; the replay in the crash bundle
//! of that run fails the same way.

use std::path::PathBuf;
use std::sync::Arc;

use parva_host::{
    HeadlessError, HeadlessOptions, RecoveryConfig, SaveContext, Until, run_headless,
    write_headless_bundle,
};
use parva_save::{
    Limits, ReplayError, ReplayStart, SaveIdentity, TableRegistry, read_replay_file, verify_replay,
};
use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Command, DayCalendar, DecideCtx, DecodeError,
    Denial, EffectSink, Fx, Issuer, Schedule, Sim, SimBuilder, Snapshot, SystemError, SystemSpec,
    Table, TickError, World,
};

const SEED: u64 = 5;

#[derive(Table)]
#[table(name = "purse", id = PurseId, kind = Static)]
struct Purse {
    gold: Fx,
}

/// Takes gold; says `apply` never refuses, and refuses an overdraft after it has
/// written it.
struct Spend {
    amount: i64,
}

impl Command for Spend {
    const KIND: &'static str = "test.spend";
    const APPLY_NEVER_REFUSES: bool = true;

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_i64(self.amount);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Spend {
            amount: input.read_i64()?,
        })
    }

    fn validate(&self, _: &Snapshot, _: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let purses = ctx
            .table_mut::<PurseTable>()
            .map_err(|_| Denial::new("spend.unavailable"))?;
        let id = PurseId::new(0, 0);
        let left = purses.get_gold(id).unwrap_or(Fx::ZERO) - Fx::from_int(self.amount);
        purses.set_gold(id, left);
        if left < Fx::ZERO {
            return Err(Denial::new("spend.overdrawn"));
        }
        Ok(())
    }
}

/// At tick 2, asks for more than the purse holds.
fn overspend(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 2 {
        out.command(Issuer(9), Spend { amount: 1_000 });
    }
    Ok(())
}

fn world() -> World {
    let mut purses = PurseTable::new();
    purses
        .insert(Purse {
            gold: Fx::from_int(10),
        })
        .unwrap();
    let mut world = World::new();
    world.insert(purses).unwrap();
    world
}

/// With `greedy`, a system of the game asks for the overdraft itself.
fn sim(greedy: bool) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(SEED);
    builder.register_command::<Spend>().unwrap();
    if greedy {
        builder
            .add_system(SystemSpec::decide(
                "overspend",
                Schedule::daily(),
                Access::new(),
                overspend,
            ))
            .unwrap();
    }
    builder.build(world()).unwrap()
}

fn context() -> SaveContext {
    let mut registry = TableRegistry::new();
    registry.register::<PurseTable>().unwrap();
    SaveContext::new(
        SaveIdentity {
            game_id: "test".to_owned(),
            game_version: "0".to_owned(),
            content_fingerprint: [0; 32],
            map_fingerprint: [0; 32],
        },
        registry,
    )
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("refused_apply-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Runs `sim` until it halts, writes the crash bundle, replays it on a fresh
/// simulation and returns the error of the run, that of the replay, and the
/// bundle's `log-tail.json`.
fn crash_and_replay(name: &str, mut run: Sim, greedy: bool) -> (TickError, ReplayError, String) {
    let error = run_headless(&mut run, &HeadlessOptions::new(Until::Tick(10))).unwrap_err();
    let HeadlessError::Tick { source, .. } = &error else {
        panic!("a tick error, not {error}");
    };
    let bundle = write_headless_bundle(
        &RecoveryConfig::new(scratch(name), "test-build"),
        &context(),
        &run,
        ReplayStart::Scenario {
            id: "purse".to_owned(),
        },
        0,
        world().hash(),
        &error,
    )
    .unwrap();
    let replay = read_replay_file(&bundle.replay_path(), &Limits::default()).unwrap();
    let replayed = verify_replay(&mut sim(greedy), &replay).unwrap_err();
    let tail = std::fs::read_to_string(bundle.directory.join("log-tail.json")).unwrap();
    (source.clone(), replayed, tail)
}

fn assert_same_refusal(run: &TickError, replayed: &ReplayError, tick: u64) {
    assert!(
        matches!(run, TickError::CommandApplyRefused { tick: at, .. } if *at == tick),
        "{run}"
    );
    assert!(
        matches!(replayed, ReplayError::Tick(error) if error == run),
        "{replayed}"
    );
}

#[test]
fn the_bundle_of_an_external_command_that_halted_the_run_replays_the_refusal() {
    let mut run = sim(false);
    run.submit(Issuer(1), 1, Spend { amount: 4 }).unwrap();
    for _ in 0..3 {
        run.step().unwrap();
    }
    run.submit(Issuer(1), 2, Spend { amount: 1_000 }).unwrap();
    let (error, replayed, tail) = crash_and_replay("external", run, false);
    assert_same_refusal(&error, &replayed, 3);
    assert!(tail.contains("rejected: spend.overdrawn"), "{tail}");
}

#[test]
fn the_bundle_of_an_internal_command_that_halted_the_run_replays_the_refusal() {
    let (error, replayed, tail) = crash_and_replay("internal", sim(true), true);
    // The replay derives the command again and halts before the logs are
    // compared.
    assert_same_refusal(&error, &replayed, 3);
    assert!(tail.contains("rejected: spend.overdrawn"), "{tail}");
}
