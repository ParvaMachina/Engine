//! Row systems ([`SystemSpec::decide_each`]): each row decides on its own, so a
//! failing or a greedy row costs the others nothing, and the counters say what
//! happened.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Command, CommandOutcome, DayCalendar, DecideCtx,
    DecisionRecord, DecodeError, Denial, DenialValue, Effect, EffectSink, Issuer, Notification,
    Probe, ROW_COMMAND_LIMIT, ROW_FAILED_NOTIFICATION, ROW_FAILED_NOTIFICATION_LIMIT,
    RegistryError, RowFailure, RowId, Schedule, Sim, SimBuilder, SimConfig, SimError, Snapshot,
    SystemCounters, SystemError, SystemSpan, SystemSpec, TableAccessError, TickError, TickObserver,
    WorkBudget, World,
};

/// One decider. The plan columns say what its run does.
#[derive(parva_sim::Table)]
#[table(name = "actor", id = ActorId, kind = Dynamic)]
struct Actor {
    /// [`FINE`], [`SILENT`], [`ERRS`] or [`PANICS`].
    fault: u32,
    /// Commands it wants to ask for.
    wants: u32,
    /// What each command adds; not positive is refused.
    amount: i64,
    /// Gold received through commands.
    gold: i64,
    /// Times its effect was applied.
    marks: u32,
}

const FINE: u32 = 0;
/// Emits nothing: what a failed row must be equal to.
const SILENT: u32 = 1;
const ERRS: u32 = 2;
const PANICS: u32 = 3;

/// The work units one row has: one for each command it asks for.
const WORK: u32 = 40;

struct Mark {
    actor: ActorId,
}

impl Effect for Mark {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let actors = ctx.table_mut::<ActorTable>()?;
        if let Some(marks) = actors.get_marks(self.actor) {
            actors.set_marks(self.actor, marks + 1);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct Gain {
    actor: ActorId,
    amount: i64,
}

impl Command for Gain {
    const KIND: &'static str = "test.gain";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.actor.to_raw())
            .write_u64(self.amount.unsigned_abs());
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        let raw = input.read_u64()?;
        let amount = i64::try_from(input.read_u64()?).unwrap_or(0);
        Ok(Gain {
            actor: actor_id(raw),
            amount,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        if self.amount <= 0 {
            return Err(Denial::new("gain.not_positive"));
        }
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let actors = ctx
            .table_mut::<ActorTable>()
            .map_err(|_| Denial::new("test.access"))?;
        let gold = actors
            .get_gold(self.actor)
            .ok_or_else(|| Denial::new("gain.no_actor"))?;
        actors.set_gold(self.actor, gold + self.amount);
        Ok(())
    }
}

fn actor_id(raw: u64) -> ActorId {
    ActorId::new((raw & 0xFFFF_FFFF) as u32, (raw >> 32) as u32)
}

/// Emits an effect and its commands, and only then fails when the row is meant
/// to: what a failed row had emitted has to be gone.
fn act(
    ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    assert!(out.is_empty(), "a row starts with a sink of its own");
    assert_eq!(work.used(), 0, "and a budget of its own");
    let actors = ctx.table::<ActorTable>()?;
    let Some(raw) = ctx.row_raw("actor", row)? else {
        return Err(SystemError::Failed(format!("row {row} is not live")));
    };
    let id = actor_id(raw);
    let fault = actors.get_fault(id).unwrap_or(FINE);
    if fault == SILENT {
        return Ok(());
    }
    out.emit(raw, Mark { actor: id });
    let amount = actors.get_amount(id).unwrap_or(0);
    // A draw of the row's own, so that another row's fate cannot move it.
    let bonus = i64::from(u32::try_from(ctx.rng(raw, 1).next_below(100)).unwrap_or(0));
    for _ in 0..actors.get_wants(id).unwrap_or(0) {
        if !work.spend(1) {
            break;
        }
        out.command(
            Issuer(row),
            Gain {
                actor: id,
                amount: if amount > 0 { amount + bonus } else { amount },
            },
        );
    }
    match fault {
        ERRS => Err(SystemError::Failed("broken row".to_owned())),
        PANICS => panic!("broken row {row}"),
        _ => Ok(()),
    }
}

#[derive(Clone, Copy)]
struct Plan {
    fault: u32,
    wants: u32,
    amount: i64,
}

const PLAIN: Plan = Plan {
    fault: FINE,
    wants: 1,
    amount: 10,
};

fn world(plans: &[Plan]) -> World {
    let mut actors = ActorTable::new();
    for plan in plans {
        actors
            .insert(Actor {
                fault: plan.fault,
                wants: plan.wants,
                amount: plan.amount,
                gold: 0,
                marks: 0,
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(actors).unwrap();
    world
}

fn actor_access() -> Access {
    Access::new().write::<ActorTable>()
}

fn builder(schedule: Schedule, config: SimConfig) -> SimBuilder {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(config);
    builder
        .add_system(SystemSpec::decide_each::<ActorTable>(
            "actors",
            schedule,
            actor_access(),
            WORK,
            act,
        ))
        .unwrap()
        .register_command::<Gain>()
        .unwrap();
    builder
}

fn lenient() -> SimConfig {
    SimConfig {
        strict: false,
        ..SimConfig::default()
    }
}

fn strict() -> SimConfig {
    SimConfig {
        strict: true,
        ..SimConfig::default()
    }
}

fn sim(config: SimConfig, plans: &[Plan]) -> Sim {
    builder(Schedule::daily(), config)
        .build(world(plans))
        .unwrap()
}

/// `(gold, marks)` of every live actor, in row order.
fn outcome(sim: &Sim) -> Vec<(i64, u32)> {
    let actors = sim.world().table::<ActorTable>().unwrap();
    actors
        .ids()
        .map(|id| (actors.get_gold(id).unwrap(), actors.get_marks(id).unwrap()))
        .collect()
}

fn with_fault(fault: u32) -> Plan {
    Plan { fault, ..PLAIN }
}

#[test]
fn a_failing_and_a_panicking_row_leave_the_other_rows_untouched() {
    let mut faulty = vec![PLAIN; 8];
    faulty[2] = with_fault(ERRS);
    faulty[5] = with_fault(PANICS);
    let mut silent = vec![PLAIN; 8];
    silent[2] = with_fault(SILENT);
    silent[5] = with_fault(SILENT);

    let mut faulty = sim(lenient(), &faulty);
    let mut silent = sim(lenient(), &silent);
    let mut healthy = sim(lenient(), &[PLAIN; 8]);
    for sim in [&mut faulty, &mut silent, &mut healthy] {
        sim.run(5).unwrap();
        assert!(!sim.is_halted());
    }

    // Exactly the run in which the two rows did nothing at all.
    assert_eq!(outcome(&faulty), outcome(&silent));
    assert_eq!(
        faulty.command_log().records(),
        silent.command_log().records()
    );
    assert_eq!(outcome(&faulty)[2], (0, 0));
    assert_eq!(outcome(&faulty)[5], (0, 0));
    // And for the other rows, the run in which nothing failed.
    for row in [0, 1, 3, 4, 6, 7] {
        assert_eq!(outcome(&faulty)[row], outcome(&healthy)[row], "row {row}");
        assert!(outcome(&faulty)[row].0 > 0);
    }

    let notes = faulty.drain_notifications().items;
    assert_eq!(notes.len(), 10);
    let expected = |tick: u64, row: u32, reason: &str| {
        let mut note = Notification::new(ROW_FAILED_NOTIFICATION)
            .param("system", DenialValue::Text("actors".to_owned()))
            .param("reason", DenialValue::Text(reason.to_owned()))
            .subject(ActorId::new(row, 0));
        note.tick = tick;
        note
    };
    assert_eq!(notes[0], expected(0, 2, "broken row"));
    assert_eq!(notes[1], expected(0, 5, "panicked: broken row 5"));
}

#[test]
fn a_run_reports_only_its_first_failing_rows_and_counts_them_all() {
    // Every other row fails: more than are reported, among rows that do not.
    let plans: Vec<Plan> = (0..40)
        .map(|row| match row % 2 {
            0 => with_fault(ERRS),
            _ => PLAIN,
        })
        .collect();
    let mut sim = sim(lenient(), &plans);
    sim.run(2).unwrap();

    assert_eq!(sim.counters()[0].row_errors, 2 * 20);
    let batch = sim.drain_notifications();
    assert_eq!(batch.dropped, 0);
    let reported: Vec<_> = batch
        .items
        .iter()
        .map(|note| (note.tick, note.subjects[0].raw))
        .collect();
    let limit = u64::try_from(ROW_FAILED_NOTIFICATION_LIMIT).unwrap();
    // The first ones in row order, in each run anew.
    let expected: Vec<_> = (0..2)
        .flat_map(|tick| (0..limit).map(move |nth| (tick, 2 * nth)))
        .collect();
    assert_eq!(reported, expected);
}

#[test]
fn strict_mode_halts_on_the_first_failing_row() {
    for (fault, failure) in [
        (
            ERRS,
            RowFailure::Error(SystemError::Failed("broken row".to_owned())),
        ),
        (PANICS, RowFailure::Panic("broken row 2".to_owned())),
    ] {
        let mut plans = vec![PLAIN; 6];
        plans[2] = with_fault(fault);
        plans[4] = with_fault(fault);
        let mut sim = sim(strict(), &plans);
        let error = sim.step().unwrap_err();
        assert_eq!(
            error,
            TickError::Row {
                name: "actors",
                row: 2,
                failure,
            }
        );
        assert!(sim.is_halted());
        assert_eq!(sim.step(), Err(TickError::Halted));
        // Nothing of the tick was applied, and nothing is queued.
        assert_eq!(outcome(&sim), vec![(0, 0); 6]);
        assert!(sim.world().events().iter().next().is_none());
        // The rows before it and the row itself ran; the rest did not.
        assert_eq!(
            sim.counters(),
            [SystemCounters {
                decisions: 3,
                row_errors: 1,
                ..SystemCounters::default()
            }]
        );
    }
}

#[test]
fn strict_is_on_by_default_in_a_debug_build_and_can_be_switched() {
    assert_eq!(SimConfig::default().strict, cfg!(debug_assertions));
    let mut sim = sim(strict(), &[with_fault(ERRS)]);
    sim.set_strict(false);
    assert!(!sim.config().strict);
    sim.run(2).unwrap();
    sim.set_strict(true);
    assert!(matches!(sim.step(), Err(TickError::Row { row: 0, .. })));
}

#[test]
fn one_row_cannot_use_up_another_rows_commands() {
    // 100 rows that all ask for more than they get: far past the ceiling of a
    // whole system, which does not apply here.
    let mut plans = vec![
        Plan {
            wants: ROW_COMMAND_LIMIT,
            ..PLAIN
        };
        100
    ];
    plans[0].wants = 30;
    let config = SimConfig {
        internal_commands_per_system: 2,
        ..lenient()
    };
    let mut sim = sim(config, &plans);
    sim.run(2).unwrap();

    let first_tick: Vec<_> = sim
        .command_log()
        .records()
        .iter()
        .filter(|record| record.tick == 1)
        .collect();
    assert_eq!(first_tick.len(), 100 * 16);
    assert!(
        first_tick
            .iter()
            .all(|record| record.outcome == CommandOutcome::Applied)
    );
    for row in 0..100 {
        let own = first_tick
            .iter()
            .filter(|record| record.issuer == Issuer(row))
            .count();
        assert_eq!(own, 16, "row {row}");
    }
    // Only the greedy row was cut, once in each of the two ticks.
    assert_eq!(sim.counters()[0].truncated, 2);
    assert_eq!(sim.counters()[0].commands, 2 * 100 * 16);
    assert_eq!(sim.counters()[0].rejected, 0);
}

#[test]
fn a_row_cut_by_its_work_budget_keeps_what_it_did_within_it() {
    // A budget below the command limit, so that the budget is what cuts.
    const SMALL: u32 = 3;
    let run = |wants: u32| {
        let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(strict());
        builder
            .add_system(SystemSpec::decide_each::<ActorTable>(
                "actors",
                Schedule::daily(),
                actor_access(),
                SMALL,
                act,
            ))
            .unwrap()
            .register_command::<Gain>()
            .unwrap();
        let mut plans = vec![PLAIN; 3];
        plans[1].wants = wants;
        let mut sim = builder.build(world(&plans)).unwrap();
        sim.run(2).unwrap();
        sim
    };
    let cut = run(SMALL + 2);
    let fits = run(SMALL);

    // The cut row asked for as much as its budget, and it all happened.
    assert_eq!(cut.counters()[0].truncated, 2);
    assert_eq!(fits.counters()[0].truncated, 0);
    let commands: Vec<_> = cut
        .command_log()
        .records()
        .iter()
        .map(|record| (record.issuer, record.outcome.clone()))
        .collect();
    let applied = |row| (Issuer(row), CommandOutcome::Applied);
    assert_eq!(
        commands,
        [applied(0), applied(1), applied(1), applied(1), applied(2)]
    );
    let (gold, marks) = outcome(&cut)[1];
    assert!(gold >= 3 * 10, "{gold}");
    assert_eq!(marks, 2);
    // To the row and its neighbours it is the run of a row that wanted no more.
    assert_eq!(outcome(&cut), outcome(&fits));
    assert_eq!(cut.command_log().records(), fits.command_log().records());
}

/// Spends its budget in pieces, or cuts itself short.
fn budgeted(
    _ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    _out: &mut EffectSink,
) -> Result<(), SystemError> {
    assert_eq!((work.limit(), work.left()), (10, 10));
    match row {
        // Exactly the budget: nothing is cut.
        0 => assert!(work.spend(4) && work.spend(6) && work.spend(0)),
        // A piece that does not fit takes nothing; a smaller one still does.
        1 => {
            assert!(work.spend(8));
            assert!(!work.spend(3));
            assert_eq!((work.used(), work.left()), (8, 2));
            assert!(work.spend(2));
            assert!(work.is_truncated());
        }
        // A limit the row keeps itself.
        2 => work.truncate(),
        _ => assert!(!work.spend(u32::MAX)),
    }
    Ok(())
}

#[test]
fn a_row_that_runs_out_of_work_is_counted_as_truncated() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::decide_each::<ActorTable>(
            "budgeted",
            Schedule::daily(),
            Access::new().read::<ActorTable>(),
            10,
            budgeted,
        ))
        .unwrap();
    let mut sim = builder.build(world(&[PLAIN; 4])).unwrap();
    sim.step().unwrap();
    assert_eq!(
        sim.counters()[0],
        SystemCounters {
            decisions: 4,
            truncated: 3,
            ..SystemCounters::default()
        }
    );
}

fn refused_gain(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let actors = ctx.table::<ActorTable>()?;
    if let Some(id) = actors.ids().next() {
        out.command(
            Issuer(99),
            Gain {
                actor: id,
                amount: 0,
            },
        );
        out.command(
            Issuer(99),
            Gain {
                actor: id,
                amount: 1,
            },
        );
        out.command(
            Issuer(99),
            Gain {
                actor: id,
                amount: 1,
            },
        );
    }
    Ok(())
}

fn rest(_ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    Ok(())
}

/// Ten rows: one errs, one panics, one is greedy, one is refused, six are fine.
fn known_plans() -> Vec<Plan> {
    let mut plans = vec![PLAIN; 10];
    plans[1] = with_fault(ERRS);
    plans[3] = with_fault(PANICS);
    plans[4].wants = 25;
    plans[7].amount = 0;
    plans
}

#[test]
fn the_counters_match_a_known_scenario_and_a_rewind_clears_them() {
    let config = SimConfig {
        internal_commands_per_system: 2,
        ..lenient()
    };
    let mut builder = builder(Schedule::daily(), config);
    builder
        .add_system(SystemSpec::decide(
            "whole",
            Schedule::daily(),
            Access::new().read::<ActorTable>(),
            refused_gain,
        ))
        .unwrap()
        .add_system(SystemSpec::exclusive(
            "rest",
            Schedule::daily(),
            Access::new(),
            rest,
        ))
        .unwrap();
    let mut sim = builder.build(world(&known_plans())).unwrap();
    assert_eq!(sim.counters(), [SystemCounters::default(); 3]);
    let start = sim.world().clone();

    sim.run(3).unwrap();
    // Commands of one tick: 16 of the greedy row, one of the refused row and
    // of each of the six others. Those of the last tick still wait.
    let rows = SystemCounters {
        decisions: 30,
        commands: 3 * (16 + 7),
        rejected: 2,
        truncated: 3,
        row_errors: 6,
    };
    // The whole system: three asked, one over its ceiling of two and one that
    // does not validate, in each of the two boundaries so far.
    let whole = SystemCounters {
        decisions: 3,
        commands: 9,
        rejected: 4,
        truncated: 0,
        row_errors: 0,
    };
    assert_eq!(sim.counters(), [rows, whole, SystemCounters::default()]);

    let applied = sim.applied_seqs();
    sim.rewind_to(&start, &applied, &[], &[]).unwrap();
    assert_eq!(sim.counters(), [SystemCounters::default(); 3]);
    sim.run(3).unwrap();
    assert_eq!(sim.counters(), [rows, whole, SystemCounters::default()]);
}

/// Counts the systems that were about to run on a worker.
struct Pooled(Arc<AtomicUsize>);

impl TickObserver for Pooled {
    fn decide_span(&mut self, _system: u32, _name: &'static str) -> Option<Box<dyn SystemSpan>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        None
    }
}

fn many_plans() -> Vec<Plan> {
    (0..600)
        .map(|row| match row % 17 {
            3 => with_fault(ERRS),
            5 => with_fault(PANICS),
            7 => Plan { wants: 20, ..PLAIN },
            11 => Plan { amount: 0, ..PLAIN },
            _ => PLAIN,
        })
        .collect()
}

/// Two row systems side by side, so that a tick can go to the workers.
fn two_systems(config: SimConfig, plans: &[Plan], threads: u32) -> (Sim, Arc<AtomicUsize>) {
    let mut builder = builder(Schedule::daily(), config);
    builder
        .add_system(SystemSpec::decide_each::<ActorTable>(
            "actors.monthly",
            Schedule::monthly().staggered().starting_after(1),
            actor_access(),
            WORK,
            act,
        ))
        .unwrap();
    let mut sim = builder.build(world(plans)).unwrap();
    sim.set_threads(threads).unwrap();
    sim.set_dispatch_threshold(0);
    let pooled = Arc::new(AtomicUsize::new(0));
    sim.set_observer(Box::new(Pooled(Arc::clone(&pooled))));
    (sim, pooled)
}

#[test]
fn every_thread_count_gives_the_same_hashes_logs_and_counts() {
    let run = |threads: u32| {
        let (mut sim, pooled) = two_systems(lenient(), &many_plans(), threads);
        sim.run(40).unwrap();
        assert_eq!(pooled.load(Ordering::Relaxed) > 0, threads > 1);
        (
            sim.hash_log().clone(),
            sim.command_log().clone(),
            sim.counters().to_vec(),
            sim.drain_notifications(),
        )
    };
    let one = run(1);
    assert!(one.2[0].row_errors > 0 && one.2[0].truncated > 0 && one.2[0].rejected > 0);
    assert!(one.2[1].decisions > 0);
    for threads in [4, 8] {
        let other = run(threads);
        assert!(one.0 == other.0, "{threads} threads: hashes differ");
        assert!(one.1 == other.1, "{threads} threads: command logs differ");
        assert_eq!(one.2, other.2, "{threads} threads");
        assert_eq!(one.3, other.3, "{threads} threads");
    }
}

#[test]
fn strict_mode_fails_the_same_way_on_every_thread_count() {
    let run = |threads: u32| {
        let (mut sim, _) = two_systems(strict(), &many_plans(), threads);
        let error = sim.step().unwrap_err();
        (error, sim.counters().to_vec())
    };
    let one = run(1);
    assert!(matches!(one.0, TickError::Row { row: 3, .. }));
    for threads in [4, 8] {
        assert_eq!(run(threads), one, "{threads} threads");
    }
}

#[test]
fn a_staggered_row_system_runs_each_live_row_once_a_period_after_its_offset() {
    let mut builder = builder(Schedule::monthly().staggered().starting_after(1), strict());
    builder
        .add_system(SystemSpec::exclusive(
            "cull",
            Schedule::yearly(),
            Access::new().write::<ActorTable>(),
            |ctx| {
                let actors = ctx.table_mut::<ActorTable>()?;
                actors.remove(ActorId::new(9, 0));
                actors.remove(ActorId::new(40, 0));
                Ok(())
            },
        ))
        .unwrap();
    let plans = vec![Plan { wants: 0, ..PLAIN }; 100];
    let mut sim = builder.build(world(&plans)).unwrap();
    // 1 January: the offset keeps the system off the day, and two rows go.
    sim.step().unwrap();
    assert_eq!(sim.counters()[0].decisions, 0);
    // The rest of January and 1 February.
    sim.run(31).unwrap();
    assert_eq!(sim.counters()[0].decisions, 98);
    assert_eq!(outcome(&sim), vec![(0, 1); 98]);
}

#[test]
fn a_row_system_must_declare_the_table_it_runs_over() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    let error = builder
        .add_system(SystemSpec::decide_each::<ActorTable>(
            "blind",
            Schedule::daily(),
            Access::new(),
            1,
            act,
        ))
        .map(|_| ())
        .unwrap_err();
    assert_eq!(
        error,
        SimError::System(RegistryError::UndeclaredRowTable {
            name: "blind",
            table: "actor",
        })
    );
}

/// `live_rows` answers for every slot what `row_raw` answers, and only for a declared table.
fn look(ctx: &DecideCtx<'_>, _: &mut EffectSink) -> Result<(), SystemError> {
    let rows = ctx.live_rows("actor")?;
    let second = actor_id(rows.raw(1).expect("slot 1 holds a row"));
    assert_eq!(second, ActorId::new(1, 0));
    for slot in [0, 1, 2, u32::MAX] {
        assert_eq!(rows.raw(slot), ctx.row_raw("actor", slot)?, "{slot}");
    }
    assert_eq!(rows.raw(2), None, "past the last row");
    assert!(matches!(
        ctx.live_rows("purse"),
        Err(TableAccessError::Undeclared { table: "purse", .. })
    ));
    Ok(())
}

#[test]
fn the_live_rows_of_a_table_are_found_once_for_many_slots() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(strict());
    builder
        .add_system(SystemSpec::decide(
            "look",
            Schedule::daily(),
            Access::new().read::<ActorTable>(),
            look,
        ))
        .unwrap();
    builder
        .build(world(&[PLAIN, PLAIN]))
        .unwrap()
        .step()
        .unwrap();
}

// --- rows side by side ------------------------------------------------------------

/// More live rows than the rows of a system need to be split (16384,
/// [`Sim::set_threads`]).
const BALLAST: u32 = 20_000;

/// Rows that are only declared: they make a row system worth splitting.
#[derive(parva_sim::Table)]
#[table(name = "ballast", id = BallastId, kind = Static)]
struct Ballast {
    kilos: u32,
}

fn weighted(plans: &[Plan], ballast: u32) -> World {
    let mut world = world(plans);
    let mut table = BallastTable::new();
    for _ in 0..ballast {
        table.insert(Ballast { kilos: 1 }).unwrap();
    }
    world.insert(table).unwrap();
    world
}

/// One daily row system that declares the ballast: the only decide system of its
/// tick, so that the tick itself never goes to the workers.
fn lone(config: SimConfig, world: World, run: parva_sim::DecideRowFn, threads: u32) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(config);
    builder
        .add_system(SystemSpec::decide_each::<ActorTable>(
            "actors",
            Schedule::daily(),
            actor_access().read::<BallastTable>(),
            WORK,
            run,
        ))
        .unwrap()
        .register_command::<Gain>()
        .unwrap();
    let mut sim = builder.build(world).unwrap();
    sim.set_threads(threads).unwrap();
    sim
}

/// The names of the threads rows ran on, in the order they reported.
type Threads = Mutex<Vec<String>>;

fn thread_name() -> String {
    std::thread::current().name().unwrap_or_default().to_owned()
}

fn on_worker(name: &str) -> bool {
    name.starts_with("parva-decide-")
}

static SPLIT_SEEN: Threads = Mutex::new(Vec::new());

fn seen_split(
    _: &DecideCtx<'_>,
    _: u32,
    _: &mut WorkBudget,
    _: &mut EffectSink,
) -> Result<(), SystemError> {
    SPLIT_SEEN.lock().unwrap().push(thread_name());
    Ok(())
}

#[test]
fn rows_are_split_only_with_threads_rows_and_declared_work() {
    // `(rows, ballast, threads, whether a probe is installed)` and whether the
    // rows go to the workers.
    for ((rows, ballast, threads, probed), split) in [
        ((64, BALLAST, 4, false), true),
        ((64, BALLAST, 1, false), false),
        ((64, 100, 4, false), false),
        ((1, BALLAST, 4, false), false),
        ((64, BALLAST, 4, true), false),
    ] {
        SPLIT_SEEN.lock().unwrap().clear();
        let world = weighted(&vec![PLAIN; rows], ballast);
        let mut sim = lone(strict(), world, seen_split, threads);
        if probed {
            let probe: Probe = Arc::new(());
            sim.set_probe(Some(probe));
        }
        sim.step().unwrap();
        let seen = std::mem::take(&mut *SPLIT_SEEN.lock().unwrap());
        let case = (rows, ballast, threads, probed);
        assert_eq!(seen.len(), rows, "{case:?}");
        if split {
            assert!(seen.iter().all(|name| on_worker(name)), "{case:?}");
        } else {
            let caller = thread_name();
            assert!(seen.iter().all(|name| *name == caller), "{case:?}");
        }
    }
}

/// Folds `digit` into the marks of the first actor: the result says in which
/// order the effects were applied.
struct Fold {
    digit: u32,
}

impl Effect for Fold {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let first = ActorId::new(0, 0);
        let actors = ctx.table_mut::<ActorTable>()?;
        if let Some(marks) = actors.get_marks(first) {
            actors.set_marks(first, marks.wrapping_mul(31).wrapping_add(self.digit));
        }
        Ok(())
    }
}

/// Every row emits about one entity and asks as one issuer, a different number
/// of times: only the sequence numbers keep the rows apart.
fn crowd(
    _: &DecideCtx<'_>,
    row: u32,
    _: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    for turn in 0..=row % 3 {
        out.emit(
            0,
            Fold {
                digit: row * 3 + turn,
            },
        );
        out.command(
            Issuer(1),
            Gain {
                actor: ActorId::new(row, 0),
                amount: i64::from(turn) + 1,
            },
        );
    }
    Ok(())
}

#[test]
fn split_rows_apply_and_queue_in_row_order() {
    const ROWS: u32 = 300;
    let folded = (0..ROWS)
        .flat_map(|row| (0..=row % 3).map(move |turn| row * 3 + turn))
        .fold(0_u32, |marks, digit| {
            marks.wrapping_mul(31).wrapping_add(digit)
        });
    let run = |threads: u32| {
        let world = weighted(&vec![PLAIN; ROWS as usize], BALLAST);
        let mut sim = lone(strict(), world, crowd, threads);
        sim.run(2).unwrap();
        let marks = outcome(&sim)[0].1;
        let log: Vec<String> = sim
            .command_log()
            .sourced()
            .map(|entry| format!("{entry:?}"))
            .collect();
        (marks, log, sim.world().canonical_bytes())
    };
    let one = run(1);
    // Two ticks fold the same digits onto what the first left.
    assert_eq!(
        one.0,
        (0..ROWS)
            .flat_map(|row| (0..=row % 3).map(move |turn| row * 3 + turn))
            .fold(folded, |marks, digit| marks
                .wrapping_mul(31)
                .wrapping_add(digit))
    );
    assert!(!one.1.is_empty());
    for threads in [4, 8] {
        assert!(run(threads) == one, "{threads} threads");
    }
}

#[test]
fn split_rows_leave_the_same_records_writers_and_counts() {
    let run = |threads: u32| {
        let world = weighted(&many_plans(), BALLAST);
        let mut sim = lone(lenient(), world, act, threads);
        sim.set_causality(Some(1_000_000));
        sim.set_attribution(true);
        sim.run(5).unwrap();
        let decisions: Vec<DecisionRecord> = sim.causality().unwrap().iter().cloned().collect();
        let writers: Vec<String> = (0..600)
            .map(|row| format!("{:?}", sim.last_writer("actor", row, "gold")))
            .collect();
        (
            sim.hash_log().clone(),
            sim.command_log().clone(),
            sim.counters().to_vec(),
            sim.drain_notifications(),
            decisions,
            writers,
        )
    };
    let one = run(1);
    assert!(one.2[0].row_errors > 0 && one.2[0].truncated > 0);
    assert!(!one.4.is_empty());
    for threads in [4, 8] {
        let other = run(threads);
        assert!(one.0 == other.0, "{threads} threads: hashes differ");
        assert!(one.1 == other.1, "{threads} threads: command logs differ");
        assert_eq!(one.2, other.2, "{threads} threads");
        assert_eq!(one.3, other.3, "{threads} threads");
        assert_eq!(one.4, other.4, "{threads} threads");
        assert_eq!(one.5, other.5, "{threads} threads");
    }
}

#[test]
fn strict_mode_halts_split_rows_at_the_first_failing_row() {
    for fault in [ERRS, PANICS] {
        let mut plans = vec![PLAIN; 200];
        plans[70] = with_fault(fault);
        plans[150] = with_fault(ERRS);
        let run = |threads: u32| {
            let mut sim = lone(strict(), weighted(&plans, BALLAST), act, threads);
            let error = sim.step().unwrap_err();
            (error, sim.counters().to_vec(), sim.is_halted())
        };
        let one = run(1);
        assert!(matches!(one.0, TickError::Row { row: 70, .. }));
        assert_eq!(one.1[0].decisions, 71);
        for threads in [4, 8] {
            assert_eq!(run(threads), one, "fault {fault}, {threads} threads");
        }
    }
}

/// Breaks the contract: the row fails only where it runs on a worker.
fn moody(
    _: &DecideCtx<'_>,
    row: u32,
    _: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    out.emit(
        u64::from(row),
        Mark {
            actor: ActorId::new(row, 0),
        },
    );
    if row == 3 && on_worker(&thread_name()) {
        return Err(SystemError::Failed("not on a worker".to_owned()));
    }
    Ok(())
}

/// The systems an observer was told ran a second time.
struct Repeats(Arc<Mutex<Vec<&'static str>>>);

impl TickObserver for Repeats {
    fn decide_repeated(&mut self, _system: u32, name: &'static str) {
        self.0.lock().unwrap().push(name);
    }
}

#[test]
fn a_row_that_fails_on_a_worker_only_runs_again_and_is_named() {
    for (threads, expected) in [(1, 0), (4, 5)] {
        let world = weighted(&[PLAIN; 8], BALLAST);
        let mut sim = lone(strict(), world, moody, threads);
        let repeated = Arc::new(Mutex::new(Vec::new()));
        sim.set_observer(Box::new(Repeats(Arc::clone(&repeated))));
        sim.run(5).expect("the second run of the rows succeeds");
        assert_eq!(
            *repeated.lock().unwrap(),
            vec!["actors"; expected],
            "{threads} threads"
        );
        assert_eq!(outcome(&sim), vec![(0, 5); 8]);
    }
}

#[test]
fn in_a_tick_on_the_workers_such_a_row_runs_again_with_its_phase() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(strict());
    builder
        .add_system(SystemSpec::decide_each::<ActorTable>(
            "actors",
            Schedule::daily(),
            actor_access().read::<BallastTable>(),
            WORK,
            moody,
        ))
        .unwrap()
        .add_system(SystemSpec::decide(
            "idle",
            Schedule::daily(),
            Access::new().read::<BallastTable>(),
            |_, _| Ok(()),
        ))
        .unwrap();
    let mut sim = builder.build(weighted(&[PLAIN; 8], BALLAST)).unwrap();
    sim.set_threads(4).unwrap();
    let repeated = Arc::new(Mutex::new(Vec::new()));
    sim.set_observer(Box::new(Repeats(Arc::clone(&repeated))));
    sim.run(5).expect("the second run of the phase succeeds");
    assert_eq!(*repeated.lock().unwrap(), ["actors"; 5]);
    assert_eq!(outcome(&sim), vec![(0, 5); 8]);
    assert_eq!(sim.counters()[0].decisions, 40);
}

static AGAIN_SEEN: Threads = Mutex::new(Vec::new());

fn seen_again(
    _: &DecideCtx<'_>,
    _: u32,
    _: &mut WorkBudget,
    _: &mut EffectSink,
) -> Result<(), SystemError> {
    AGAIN_SEEN.lock().unwrap().push(thread_name());
    Ok(())
}

fn fails_on_a_worker(_: &DecideCtx<'_>, _: &mut EffectSink) -> Result<(), SystemError> {
    if on_worker(&thread_name()) {
        return Err(SystemError::Failed("not on a worker".to_owned()));
    }
    Ok(())
}

#[test]
fn a_phase_that_runs_again_does_not_split_rows() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::decide_each::<ActorTable>(
            "actors",
            Schedule::daily(),
            actor_access().read::<BallastTable>(),
            WORK,
            seen_again,
        ))
        .unwrap()
        .add_system(SystemSpec::decide(
            "moody",
            Schedule::daily(),
            Access::new().read::<BallastTable>(),
            fails_on_a_worker,
        ))
        .unwrap();
    let mut sim = builder.build(weighted(&[PLAIN; 64], BALLAST)).unwrap();
    sim.set_threads(4).unwrap();
    sim.step().unwrap();
    let seen = std::mem::take(&mut *AGAIN_SEEN.lock().unwrap());
    // The try on the workers, then the run that counts.
    assert_eq!(seen.len(), 128);
    assert!(seen[..64].iter().all(|name| on_worker(name)));
    assert!(seen[64..].iter().all(|name| *name == thread_name()));
}
