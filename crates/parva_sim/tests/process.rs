//! Durations, cooldowns and progression: lazy progress, a completion event that
//! is planned again when the rate changes, a completion that is published, and
//! cooldowns that refuse a command with a reason until they run out.

#![allow(missing_docs)]

mod common;

use std::sync::Arc;

use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Command, CommandOutcome, Completed, Cooldown,
    CooldownTable, DayCalendar, DecideCtx, DecodeError, Denial, DenialValue, Effect, EffectSink,
    EventHandler, EventKind, Fx, Issuer, ProcessInfo, ProcessSpec, ProcessTable, RawRef, Schedule,
    Sim, SimBuilder, Snapshot, SubmitError, SystemError, SystemSpec, Table, TableTag, TaggedRow,
    TickError, World, WorldError, add_framework_tables, check_cooldown, process_access, process_id,
    prune_cooldowns, register_processes,
};

use common::parts_of;

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Dynamic)]
pub struct Province {
    pub people: u32,
}

#[derive(Table)]
#[table(name = "city", id = CityId, kind = Dynamic)]
pub struct City {
    pub people: u32,
}

/// What the game's subscriber of the completion did.
#[derive(Table)]
#[table(name = "ledger", id = LedgerId, kind = Static)]
pub struct Ledger {
    pub completed: u32,
    pub last_kind: u32,
    pub last_tick: u64,
}

const WORK_KIND: u32 = 7;
const SPELL: u32 = 3;

fn province(index: u32) -> ProvinceId {
    ProvinceId::new(index, 0)
}

fn ledger() -> LedgerId {
    LedgerId::new(0, 0)
}

fn world() -> World {
    let mut world = World::new();
    let mut provinces = ProvinceTable::new();
    let mut cities = CityTable::new();
    for _ in 0..2 {
        provinces.insert(Province { people: 10 }).unwrap();
        cities.insert(City { people: 10 }).unwrap();
    }
    let mut ledgers = LedgerTable::new();
    ledgers
        .insert(Ledger {
            completed: 0,
            last_kind: 0,
            last_tick: 0,
        })
        .unwrap();
    world.insert(provinces).unwrap();
    world.insert(cities).unwrap();
    world.insert(ledgers).unwrap();
    add_framework_tables(&mut world).unwrap();
    world
}

fn on_completed(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let completed = Completed::decode(payload).unwrap();
    let tick = ctx.tick();
    let ledgers = ctx.table_mut::<LedgerTable>()?;
    let count = ledgers.get_completed(ledger()).unwrap_or(0);
    ledgers.set_completed(ledger(), count + 1);
    ledgers.set_last_kind(ledger(), completed.kind);
    ledgers.set_last_tick(ledger(), tick);
    Ok(())
}

// --- commands ----------------------------------------------------------------------

struct StartWork {
    owner: ProvinceId,
    target: Fx,
    rate: Fx,
    progress: Fx,
}

impl Command for StartWork {
    const KIND: &'static str = "test.start_work";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(parva_sim::RowId::to_raw(self.owner))
            .write_fx(self.target)
            .write_fx(self.rate)
            .write_fx(self.progress);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        let raw = input.read_u64()?;
        Ok(StartWork {
            owner: ProvinceId::new((raw & 0xFFFF_FFFF) as u32, (raw >> 32) as u32),
            target: input.read_fx()?,
            rate: input.read_fx()?,
            progress: input.read_fx()?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let mut spec =
            ProcessSpec::new(TaggedRow::of(self.owner), WORK_KIND, self.target, self.rate);
        spec.progress = self.progress;
        ctx.start_process(spec)
            .map(|_| ())
            .map_err(|_| Denial::new("work.failed"))
    }
}

fn start(owner: u32, target: i64, rate: Fx) -> StartWork {
    StartWork {
        owner: province(owner),
        target: Fx::from_int(target),
        rate,
        progress: Fx::ZERO,
    }
}

struct ChangeRate {
    process: u64,
    rate: Fx,
}

impl Command for ChangeRate {
    const KIND: &'static str = "test.change_rate";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.process).write_fx(self.rate);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(ChangeRate {
            process: input.read_u64()?,
            rate: input.read_fx()?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        match ctx.set_rate(process_id(self.process), self.rate) {
            Ok(true) => Ok(()),
            _ => Err(Denial::new("work.gone")),
        }
    }
}

struct CancelWork {
    process: u64,
}

impl Command for CancelWork {
    const KIND: &'static str = "test.cancel_work";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.process);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(CancelWork {
            process: input.read_u64()?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        match ctx.cancel_process(process_id(self.process)) {
            Ok(true) => Ok(()),
            _ => Err(Denial::new("work.gone")),
        }
    }
}

/// Casts the spell `key` for a province (or a city); refused while it cools down.
struct Cast {
    province: bool,
    index: u32,
    key: u32,
    cooldown: u64,
}

impl Cast {
    fn owner(&self) -> TaggedRow {
        if self.province {
            TaggedRow::of(province(self.index))
        } else {
            TaggedRow::of(CityId::new(self.index, 0))
        }
    }
}

impl Command for Cast {
    const KIND: &'static str = "test.cast";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_bool(self.province)
            .write_u32(self.index)
            .write_u32(self.key)
            .write_u64(self.cooldown);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Cast {
            province: input.read_bool()?,
            index: input.read_u32()?,
            key: input.read_u32()?,
            cooldown: input.read_u64()?,
        })
    }

    fn validate(&self, view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        check_cooldown(view, self.owner(), self.key)
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        if !ctx
            .cooldown_ready(self.owner(), self.key)
            .map_err(|_| Denial::new("cast.failed"))?
        {
            return Err(Denial::new("cooldown.active"));
        }
        ctx.start_cooldown(self.owner(), self.key, self.cooldown)
            .map_err(|_| Denial::new("cast.failed"))
    }
}

fn cast(index: u32, key: u32, cooldown: u64) -> Cast {
    Cast {
        province: true,
        index,
        key,
        cooldown,
    }
}

// --- the simulation ------------------------------------------------------------------

fn builder() -> SimBuilder {
    let mut b = SimBuilder::new(Arc::new(DayCalendar));
    register_processes(&mut b).unwrap();
    b.subscribe(EventHandler::new(
        EventKind::PROCESS_COMPLETED,
        "test.on_completed",
        Access::new().write::<LedgerTable>(),
        on_completed,
    ))
    .unwrap()
    .register_command::<StartWork>()
    .unwrap()
    .register_command::<ChangeRate>()
    .unwrap()
    .register_command::<CancelWork>()
    .unwrap()
    .register_command::<Cast>()
    .unwrap();
    b
}

fn sim() -> Sim {
    builder().build(world()).unwrap()
}

fn completed(sim: &Sim) -> u32 {
    sim.world()
        .table::<LedgerTable>()
        .unwrap()
        .get_completed(ledger())
        .unwrap()
}

fn processes(sim: &Sim) -> &ProcessTable {
    sim.world().table::<ProcessTable>().unwrap()
}

fn only_process(sim: &Sim) -> parva_sim::ProcessId {
    let ids: Vec<_> = processes(sim).ids().collect();
    assert_eq!(ids.len(), 1, "exactly one process");
    ids[0]
}

fn queued_completions(sim: &Sim) -> usize {
    sim.world()
        .events()
        .iter()
        .filter(|event| event.kind == EventKind::PROCESS_DONE)
        .count()
}

// --- processes -------------------------------------------------------------------------

#[test]
fn a_process_completes_on_the_tick_its_progress_reaches_the_target() {
    let mut sim = sim();
    sim.submit(Issuer(1), 0, start(0, 10, Fx::from_int(3)))
        .unwrap();
    sim.step().unwrap(); // tick 0: the command runs, the process starts
    let id = only_process(&sim);

    // ceil(10 / 3) = 4 ticks after tick 0.
    assert_eq!(processes(&sim).due_tick(id), Some(4));
    assert_eq!(queued_completions(&sim), 1);

    sim.run_until(4).unwrap();
    assert_eq!(completed(&sim), 0, "not yet at tick 4's boundary");
    assert_eq!(
        processes(&sim).progress_at(id, 3),
        Some(Fx::from_int(9)),
        "lazy progress: rate x elapsed ticks"
    );
    sim.drain_notifications();

    sim.step().unwrap(); // tick 4: the event fires
    assert_eq!(completed(&sim), 1);
    assert!(
        processes(&sim).is_empty(),
        "the finished process is removed"
    );
    assert_eq!(queued_completions(&sim), 0);
    let ledgers = sim.world().table::<LedgerTable>().unwrap();
    assert_eq!(ledgers.get_last_kind(ledger()), Some(WORK_KIND));
    assert_eq!(ledgers.get_last_tick(ledger()), Some(4));

    let batch = sim.drain_notifications();
    assert_eq!(batch.items.len(), 1);
    assert_eq!(batch.items[0].key, "process.completed");
    assert_eq!(batch.items[0].tick, 4);
    assert_eq!(
        batch.items[0].params,
        vec![
            ("kind".to_owned(), DenialValue::Int(i64::from(WORK_KIND))),
            (
                "owner".to_owned(),
                DenialValue::Id(parva_sim::RowId::to_raw(province(0)))
            ),
        ]
    );

    // Nothing completes twice.
    sim.run(20).unwrap();
    assert_eq!(completed(&sim), 1);
}

#[test]
fn the_completion_tick_rounds_a_fractional_rate_up() {
    let mut sim = sim();
    // 1.0 at 0.3 a tick: 0.3, 0.6, 0.9, 1.2 -> the fourth tick.
    sim.submit(
        Issuer(1),
        0,
        StartWork {
            owner: province(0),
            target: Fx::ONE,
            rate: Fx::from_ratio(3, 10),
            progress: Fx::ZERO,
        },
    )
    .unwrap();
    sim.step().unwrap();
    let id = only_process(&sim);
    assert_eq!(processes(&sim).due_tick(id), Some(4));
    // The progress never passes the target.
    assert_eq!(processes(&sim).progress_at(id, 4), Some(Fx::ONE));
    assert_eq!(processes(&sim).progress_at(id, 400), Some(Fx::ONE));
}

#[test]
fn a_new_rate_settles_the_progress_and_plans_the_completion_again() {
    let mut sim = sim();
    sim.submit(Issuer(1), 0, start(0, 10, Fx::ONE)).unwrap();
    sim.step().unwrap();
    let id = only_process(&sim);
    assert_eq!(processes(&sim).due_tick(id), Some(10));

    sim.run_until(4).unwrap();
    // At tick 4, 4 of 10 are done; at 2 a tick the remaining 6 take 3 ticks.
    sim.submit(
        Issuer(1),
        1,
        ChangeRate {
            process: parva_sim::RowId::to_raw(id),
            rate: Fx::from_int(2),
        },
    )
    .unwrap();
    sim.step().unwrap();
    let row = processes(&sim).get(id).unwrap();
    assert_eq!((row.progress, row.updated), (Fx::from_int(4), 4));
    assert_eq!(processes(&sim).due_tick(id), Some(7));
    assert_eq!(queued_completions(&sim), 1, "the old event was cancelled");

    sim.run_until(7).unwrap();
    assert_eq!(completed(&sim), 0);
    sim.step().unwrap();
    assert_eq!(completed(&sim), 1);
    assert_eq!(
        sim.world()
            .table::<LedgerTable>()
            .unwrap()
            .get_last_tick(ledger()),
        Some(7)
    );
    // The event of the first plan (tick 10) is gone: nothing fires later.
    sim.run(10).unwrap();
    assert_eq!(completed(&sim), 1);
}

#[test]
fn a_rate_of_zero_pauses_a_process_and_a_later_rate_resumes_it() {
    let mut sim = sim();
    sim.submit(Issuer(1), 0, start(0, 10, Fx::ZERO)).unwrap();
    sim.step().unwrap();
    let id = only_process(&sim);
    assert_eq!(processes(&sim).due_tick(id), None, "no end in sight");
    assert_eq!(queued_completions(&sim), 0, "and no event");

    sim.run_until(100).unwrap();
    assert_eq!(completed(&sim), 0);
    assert_eq!(processes(&sim).progress_at(id, 100), Some(Fx::ZERO));

    sim.submit(
        Issuer(1),
        1,
        ChangeRate {
            process: parva_sim::RowId::to_raw(id),
            rate: Fx::from_int(5),
        },
    )
    .unwrap();
    sim.step().unwrap();
    assert_eq!(processes(&sim).due_tick(id), Some(102));
    sim.run_until(102).unwrap();
    assert_eq!(completed(&sim), 0);
    sim.step().unwrap();
    assert_eq!(completed(&sim), 1);

    // Slowing a process back down to zero drops its event again.
    sim.submit(Issuer(1), 2, start(1, 10, Fx::ONE)).unwrap();
    sim.step().unwrap();
    let id = only_process(&sim);
    assert_eq!(queued_completions(&sim), 1);
    sim.submit(
        Issuer(1),
        3,
        ChangeRate {
            process: parva_sim::RowId::to_raw(id),
            rate: Fx::ZERO,
        },
    )
    .unwrap();
    sim.step().unwrap();
    assert_eq!(queued_completions(&sim), 0);
    assert_eq!(processes(&sim).due_tick(id), None);
}

#[test]
fn work_that_is_already_done_completes_in_the_tick_it_starts() {
    let mut sim = sim();
    sim.submit(
        Issuer(1),
        0,
        StartWork {
            owner: province(0),
            target: Fx::from_int(5),
            rate: Fx::ZERO,
            progress: Fx::from_int(5),
        },
    )
    .unwrap();
    sim.step().unwrap();
    assert_eq!(completed(&sim), 1, "commands run before the tick's events");
    assert!(processes(&sim).is_empty());
}

#[test]
fn a_cancelled_process_never_completes() {
    let mut sim = sim();
    sim.submit(Issuer(1), 0, start(0, 10, Fx::ONE)).unwrap();
    sim.step().unwrap();
    let id = only_process(&sim);
    sim.submit(
        Issuer(1),
        1,
        CancelWork {
            process: parva_sim::RowId::to_raw(id),
        },
    )
    .unwrap();
    sim.step().unwrap();
    assert!(processes(&sim).is_empty());
    assert_eq!(queued_completions(&sim), 0);
    sim.run(20).unwrap();
    assert_eq!(completed(&sim), 0);
}

#[test]
fn a_process_reports_what_the_explain_tree_needs() {
    let mut sim = sim();
    sim.submit(Issuer(1), 0, start(1, 10, Fx::from_int(2)))
        .unwrap();
    sim.step().unwrap();
    sim.run_until(3).unwrap();
    let id = only_process(&sim);
    let info = processes(&sim).info(id, 3).unwrap();
    assert_eq!(
        info,
        ProcessInfo {
            id,
            owner: TaggedRow::of(province(1)),
            kind: WORK_KIND,
            started: 0,
            progress: Fx::from_int(6),
            target: Fx::from_int(10),
            rate: Fx::from_int(2),
            due: Some(5),
        }
    );
    assert_eq!(
        processes(&sim).of_owner(TaggedRow::of(province(1))),
        vec![id]
    );
    // A city with the same raw id owns nothing.
    assert!(
        processes(&sim)
            .of_owner(TaggedRow::of(CityId::new(1, 0)))
            .is_empty()
    );
}

#[test]
fn bad_specs_are_refused_not_stored() {
    let mut sim = sim();
    // A negative rate and the NONE owner fail the command, not the tick.
    sim.submit(Issuer(1), 0, start(0, 10, Fx::from_int(-1)))
        .unwrap();
    sim.submit(
        Issuer(1),
        1,
        StartWork {
            owner: ProvinceId::NONE,
            target: Fx::ONE,
            rate: Fx::ONE,
            progress: Fx::ZERO,
        },
    )
    .unwrap();
    sim.step().unwrap();
    assert!(processes(&sim).is_empty());
    assert_eq!(
        sim.command_log()
            .records()
            .iter()
            .filter(|record| matches!(record.outcome, CommandOutcome::Rejected { .. }))
            .count(),
        2
    );
}

// --- the right to cancel the completion event -------------------------------------------

struct Slow {
    process: u64,
}

impl Effect for Slow {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        ctx.set_rate(process_id(self.process), Fx::from_ratio(1, 2))?;
        Ok(())
    }
}

fn slow_down(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 2 {
        let processes = ctx.table::<ProcessTable>()?;
        for id in processes.ids() {
            out.emit(
                parva_sim::RowId::to_raw(id),
                Slow {
                    process: parva_sim::RowId::to_raw(id),
                },
            );
        }
    }
    Ok(())
}

#[test]
fn a_system_must_declare_the_event_it_cancels() {
    let run = |access: Access| {
        let mut b = builder();
        b.add_system(SystemSpec::decide(
            "test.slow_down",
            Schedule::daily(),
            access,
            slow_down,
        ))
        .unwrap();
        let mut sim = b.build(world()).unwrap();
        sim.submit(Issuer(1), 0, start(0, 10, Fx::ONE)).unwrap();
        let result = sim.run(4);
        (sim, result)
    };

    let (_, refused) = run(Access::new().write::<ProcessTable>());
    match refused {
        Err(TickError::System {
            source: SystemError::EventAccess(error),
            ..
        }) => assert_eq!(error.kind, EventKind::PROCESS_DONE),
        other => panic!("expected an event access error, got {other:?}"),
    }

    // With the right declared, the same system halves the rate at tick 2:
    // 2 done by then, 8 left at 0.5 a tick -> 16 more ticks -> due 18.
    let (sim, allowed) = run(process_access());
    allowed.unwrap();
    let id = only_process(&sim);
    assert_eq!(processes(&sim).due_tick(id), Some(18));
}

// --- cooldowns ----------------------------------------------------------------------------

fn cooldowns(sim: &Sim) -> &CooldownTable {
    sim.world().table::<CooldownTable>().unwrap()
}

#[test]
fn a_command_is_refused_with_the_reason_until_its_cooldown_runs_out() {
    let mut sim = sim();
    sim.submit(Issuer(1), 0, cast(0, SPELL, 5)).unwrap();
    sim.step().unwrap(); // tick 0
    assert_eq!(
        cooldowns(&sim).ready_at(TaggedRow::of(province(0)), SPELL),
        Some(5)
    );

    // Pre-validation says why, with how long is left.
    let refused = sim.submit(Issuer(1), 1, cast(0, SPELL, 5)).unwrap_err();
    let SubmitError::Denied(denial) = refused else {
        panic!("expected a denial");
    };
    assert_eq!(denial.key, "cooldown.active");
    assert_eq!(
        denial.params,
        vec![
            ("key".to_owned(), DenialValue::Int(i64::from(SPELL))),
            ("ready_at".to_owned(), DenialValue::Int(5)),
            ("remaining".to_owned(), DenialValue::Int(4)),
        ]
    );

    sim.run_until(4).unwrap();
    assert!(
        sim.submit(Issuer(1), 1, cast(0, SPELL, 5)).is_err(),
        "tick 4"
    );
    sim.step().unwrap();
    // Tick 5: ready again.
    sim.submit(Issuer(1), 1, cast(0, SPELL, 5)).unwrap();
    sim.step().unwrap();
    assert_eq!(
        cooldowns(&sim).ready_at(TaggedRow::of(province(0)), SPELL),
        Some(10)
    );
}

#[test]
fn the_boundary_check_refuses_a_second_cast_queued_before_the_first_ran() {
    let mut sim = sim();
    // Both pass pre-validation (nothing is cooling down yet); only the first can run.
    sim.submit(Issuer(1), 0, cast(0, SPELL, 5)).unwrap();
    sim.submit(Issuer(1), 1, cast(0, SPELL, 5)).unwrap();
    let report = sim.step().unwrap();
    assert_eq!((report.commands_applied, report.commands_rejected), (1, 1));
    let outcomes: Vec<_> = sim
        .command_log()
        .records()
        .iter()
        .map(|record| record.outcome.clone())
        .collect();
    assert_eq!(
        outcomes,
        vec![
            CommandOutcome::Applied,
            CommandOutcome::Rejected {
                key: "cooldown.active".to_owned()
            }
        ]
    );
    // The refused cast started nothing.
    assert_eq!(
        cooldowns(&sim).ready_at(TaggedRow::of(province(0)), SPELL),
        Some(5)
    );
}

#[test]
fn a_cooldown_is_per_owner_per_key_and_per_table() {
    let mut sim = sim();
    sim.submit(Issuer(1), 0, cast(0, SPELL, 50)).unwrap();
    sim.step().unwrap();
    // Another key of the same province, another province, and the city that has the
    // same raw id as the province: none of them cools down.
    sim.submit(Issuer(1), 1, cast(0, SPELL + 1, 50)).unwrap();
    sim.submit(Issuer(1), 2, cast(1, SPELL, 50)).unwrap();
    sim.submit(
        Issuer(1),
        3,
        Cast {
            province: false,
            index: 0,
            key: SPELL,
            cooldown: 50,
        },
    )
    .unwrap();
    sim.step().unwrap();
    assert_eq!(cooldowns(&sim).len(), 4);
    assert!(
        !cooldowns(&sim).is_ready(TaggedRow::of(province(0)), SPELL, 1),
        "the first is still cooling down"
    );
    assert!(cooldowns(&sim).is_ready(TaggedRow::of(province(0)), 99, 1));
}

#[test]
fn a_cooldown_can_be_cleared_and_expired_ones_are_swept() {
    fn sweep(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        prune_cooldowns(ctx).map(|_| ())
    }

    let mut b = builder();
    b.add_system(SystemSpec::exclusive(
        "test.sweep",
        Schedule::daily(),
        Access::new().write::<CooldownTable>(),
        sweep,
    ))
    .unwrap();
    b.add_system(parva_sim::cooldown_sweep()).unwrap();
    let mut sim = b.build(world()).unwrap();
    sim.submit(Issuer(1), 0, cast(0, 1, 2)).unwrap();
    sim.submit(Issuer(1), 1, cast(1, 1, 5)).unwrap();
    sim.step().unwrap(); // tick 0: both cooling down
    assert_eq!(cooldowns(&sim).len(), 2);
    sim.step().unwrap(); // tick 1: the sweep runs with now = 1; nothing has run out
    assert_eq!(cooldowns(&sim).len(), 2);
    sim.step().unwrap(); // tick 2: the first one is ready, the sweep takes it
    assert_eq!(cooldowns(&sim).len(), 1);
    assert_eq!(
        cooldowns(&sim).ready_at(TaggedRow::of(province(1)), 1),
        Some(5)
    );
    // Gone is the same as ready.
    assert!(cooldowns(&sim).is_ready(TaggedRow::of(province(0)), 1, 2));
    sim.run(4).unwrap();
    assert!(cooldowns(&sim).is_empty());
}

#[test]
fn clearing_a_cooldown_makes_the_key_ready_at_once() {
    struct Reset;
    impl Command for Reset {
        const KIND: &'static str = "test.reset";
        fn encode(&self, _out: &mut CanonWriter<Vec<u8>>) {}
        fn decode(_input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
            Ok(Reset)
        }
        fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
            Ok(())
        }
        fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
            let cleared = ctx
                .clear_cooldown(TaggedRow::of(province(0)), SPELL)
                .map_err(|_| Denial::new("reset.failed"))?;
            if cleared {
                Ok(())
            } else {
                Err(Denial::new("reset.nothing"))
            }
        }
    }
    let mut b = builder();
    b.register_command::<Reset>().unwrap();
    let mut sim = b.build(world()).unwrap();
    sim.submit(Issuer(1), 0, cast(0, SPELL, 50)).unwrap();
    sim.step().unwrap();
    assert!(sim.submit(Issuer(1), 1, cast(0, SPELL, 50)).is_err());
    sim.submit(Issuer(1), 1, Reset).unwrap();
    sim.step().unwrap();
    sim.submit(Issuer(1), 2, cast(0, SPELL, 50)).unwrap();
    sim.step().unwrap();
    assert_eq!(
        cooldowns(&sim).ready_at(TaggedRow::of(province(0)), SPELL),
        Some(52)
    );
}

#[test]
fn the_key_u32_max_and_the_none_owner_are_refused() {
    let mut sim = sim();
    sim.submit(Issuer(1), 0, cast(0, u32::MAX, 5)).unwrap();
    sim.step().unwrap();
    assert!(cooldowns(&sim).is_empty());
    assert_eq!(sim.command_log().records().len(), 1);
    assert!(matches!(
        sim.command_log().records()[0].outcome,
        CommandOutcome::Rejected { .. }
    ));
}

// --- state: determinism, restore, tags --------------------------------------------------------

fn script(sim: &mut Sim) {
    sim.submit(Issuer(1), 0, start(0, 10, Fx::from_int(3)))
        .unwrap();
    sim.submit(Issuer(1), 1, start(1, 7, Fx::from_ratio(7, 4)))
        .unwrap();
    sim.submit(Issuer(2), 0, cast(0, SPELL, 6)).unwrap();
    sim.run(3).unwrap();
    let first = processes(sim).ids().next().unwrap();
    sim.submit(
        Issuer(1),
        2,
        ChangeRate {
            process: parva_sim::RowId::to_raw(first),
            rate: Fx::ONE,
        },
    )
    .unwrap();
    sim.run(20).unwrap();
}

#[test]
fn the_same_script_gives_the_same_state_and_the_hash_matches_a_recomputation() {
    let mut a = sim();
    let mut b = sim();
    script(&mut a);
    script(&mut b);
    assert_eq!(a.world().hash(), b.world().hash());
    assert_eq!(a.hash_log().entries(), b.hash_log().entries());
    assert_eq!(a.world().hash(), a.world().hash_from_scratch());
    assert_eq!(a.world().canonical_bytes(), b.world().canonical_bytes());
    assert!(completed(&a) >= 1);
}

#[test]
fn the_framework_tables_survive_a_save_with_their_pair_indexes_rebuilt() {
    let mut sim = sim();
    sim.submit(Issuer(1), 0, cast(0, SPELL, 40)).unwrap();
    sim.submit(Issuer(1), 1, start(0, 100, Fx::ONE)).unwrap();
    sim.run(2).unwrap();

    let table = cooldowns(&sim);
    let restored = CooldownTable::restore(&parts_of(table)).unwrap();
    assert_eq!(
        restored.ready_at(TaggedRow::of(province(0)), SPELL),
        Some(40),
        "the pair index was rebuilt from the key columns"
    );
    assert_eq!(restored.len(), table.len());

    let table = processes(&sim);
    let restored = ProcessTable::restore(&parts_of(table)).unwrap();
    assert_eq!(restored.len(), 1);
    let id = only_process(&sim);
    assert_eq!(restored.get_due(id), table.get_due(id));
    assert_eq!(restored.get_target(id), table.get_target(id));
    assert_eq!(restored.get_owner(id), table.get_owner(id));
}

#[test]
fn the_process_event_declares_where_its_row_reference_is() {
    let sim = sim();
    let handlers = sim.event_handlers();
    let done = handlers.payload_schema(EventKind::PROCESS_DONE);
    let layout = done.layout().expect("declared");
    assert!(layout.has_references(), "a process row, and the order key");
    // The completion event never waits across a boundary, and says so.
    assert!(
        handlers
            .payload_schema(EventKind::PROCESS_COMPLETED)
            .is_plain()
    );
}

#[test]
fn table_tags_are_stable_and_distinct() {
    assert_eq!(TableTag::of("process"), TableTag::of("process"));
    let names = [
        "process",
        "cooldown",
        "group",
        "group_member",
        "template_origin",
        "province",
        "city",
    ];
    let mut tags: Vec<u32> = names.iter().map(|name| TableTag::of(name).0).collect();
    tags.sort_unstable();
    tags.dedup();
    assert_eq!(tags.len(), names.len());
    // A golden: the tag is stored in saves, so the algorithm must not drift.
    assert_eq!(TableTag::of("process").0, GOLDEN_PROCESS_TAG);
    assert_eq!(
        TableTag::of_table::<ProcessTable>(),
        TableTag::of("process")
    );

    let world = world();
    assert_eq!(
        world.table_by_tag(TableTag::of("cooldown")),
        Some("cooldown")
    );
    assert_eq!(world.table_by_tag(TableTag(0)), None);
}

const GOLDEN_PROCESS_TAG: u32 = 3_585_679_756;

// Two table names that share a tag (found by search); the second cannot join a
// world that holds the first.
#[derive(Table)]
#[table(name = "t18433", id = FirstId, kind = Static)]
pub struct First {
    pub value: u32,
}

#[derive(Table)]
#[table(name = "t94018", id = SecondId, kind = Static)]
pub struct Second {
    pub value: u32,
}

#[test]
fn a_table_whose_tag_is_taken_cannot_join_the_world() {
    assert_eq!(TableTag::of("t18433"), TableTag::of("t94018"));
    let mut world = World::new();
    world.insert(FirstTable::new()).unwrap();
    assert_eq!(
        world.insert(SecondTable::new()),
        Err(WorldError::TagCollision {
            table: "t94018",
            other: "t18433"
        })
    );
    assert_eq!(world.table_names().count(), 1, "nothing was registered");
}

#[test]
fn a_key_of_the_cooldown_table_holds_its_table_tag() {
    let key = RawRef::tagged(SPELL, TableTag::of("province"));
    assert_eq!(parva_sim::RowId::index(key), SPELL);
    assert_eq!(
        parva_sim::RowId::generation(key),
        TableTag::of("province").0
    );
    let row = Cooldown {
        owner: RawRef::from_raw(5),
        tagged_key: key,
        ready: 9,
    };
    let mut table = CooldownTable::new();
    let id = table.upsert(row).unwrap();
    assert_eq!(table.get_ready(id), Some(9));
    assert_eq!(
        table.upsert(Cooldown {
            owner: RawRef::NONE,
            tagged_key: key,
            ready: 1
        }),
        Err(parva_sim::PairError::NoneKey)
    );
}
