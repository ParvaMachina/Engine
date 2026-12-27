//! The tick loop: phase order, schedules, staggering, access enforcement,
//! scheduled events, invariants and registration errors.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use parva_sim::{
    Access, AccessError, AccessMode, ApplyCtx, Calendar, Date, DayCalendar, DecideCtx, Effect,
    EffectSink, EventError, EventHandler, EventKind, Fx, Invariant, RegistryError, RowId, Schedule,
    ScheduleError, SimBuilder, SimError, Slice, SystemError, SystemKey, SystemSpec, Table,
    TableAccessError, TickError, World,
};

use common::{AgentTable, LedgerTable, RegionId, RegionTable, ledger_id};

// --- a world of counters ------------------------------------------------------

#[derive(Table)]
#[table(name = "counters", id = CountersId, kind = Static)]
struct Counters {
    daily: u32,
    every_seven: u32,
    monthly: u32,
    yearly: u32,
}

#[derive(Table)]
#[table(name = "hits", id = HitId, kind = Static)]
struct Hits {
    hits: u32,
}

const KEYS: u32 = 100;

fn counters_world() -> World {
    let mut counters = CountersTable::new();
    counters
        .insert(Counters {
            daily: 0,
            every_seven: 0,
            monthly: 0,
            yearly: 0,
        })
        .unwrap();
    let mut hits = HitsTable::new();
    for _ in 0..KEYS {
        hits.insert(Hits { hits: 0 }).unwrap();
    }
    let mut world = World::new();
    world.insert(counters).unwrap();
    world.insert(hits).unwrap();
    world
}

fn bump(ctx: &mut ApplyCtx<'_>, which: fn(&mut CountersTable)) -> Result<(), SystemError> {
    which(ctx.table_mut::<CountersTable>()?);
    Ok(())
}

fn id0() -> CountersId {
    CountersId::new(0, 0)
}

fn count_daily(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    bump(ctx, |t| {
        let n = t.get_daily(id0()).unwrap();
        t.set_daily(id0(), n + 1);
    })
}
fn count_seven(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    bump(ctx, |t| {
        let n = t.get_every_seven(id0()).unwrap();
        t.set_every_seven(id0(), n + 1);
    })
}
fn count_monthly(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    bump(ctx, |t| {
        let n = t.get_monthly(id0()).unwrap();
        t.set_monthly(id0(), n + 1);
    })
}
fn count_yearly(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    bump(ctx, |t| {
        let n = t.get_yearly(id0()).unwrap();
        t.set_yearly(id0(), n + 1);
    })
}

struct Hit(HitId);

impl Effect for Hit {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let hits = ctx.table_mut::<HitsTable>()?;
        let n = hits.get_hits(self.0).unwrap();
        hits.set_hits(self.0, n + 1);
        Ok(())
    }
}

/// Every key the current slice owns is hit once.
fn hit_owned(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let hits = ctx.table::<HitsTable>()?;
    for id in hits.ids() {
        if ctx.owns(u64::from(id.index())) {
            out.emit(id.to_raw(), Hit(id));
        }
    }
    Ok(())
}

fn start_of(year: i32, month: u8, day: u8) -> parva_sim::Day {
    DayCalendar.day_of(Date::new(year, month, day)).unwrap()
}

fn counters_of(sim: &parva_sim::Sim) -> (u32, u32, u32, u32) {
    let t = sim.world().table::<CountersTable>().unwrap();
    (
        t.get_daily(id0()).unwrap(),
        t.get_every_seven(id0()).unwrap(),
        t.get_monthly(id0()).unwrap(),
        t.get_yearly(id0()).unwrap(),
    )
}

fn hit_counts(sim: &parva_sim::Sim) -> Vec<u32> {
    let t = sim.world().table::<HitsTable>().unwrap();
    t.ids().map(|id| t.get_hits(id).unwrap()).collect()
}

fn counter_builder(start: parva_sim::Day) -> SimBuilder {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).start_day(start);
    let counters = || Access::new().write::<CountersTable>();
    builder
        .add_system(SystemSpec::exclusive(
            "daily",
            Schedule::daily(),
            counters(),
            count_daily,
        ))
        .unwrap()
        .add_system(SystemSpec::exclusive(
            "seven",
            Schedule::every(7),
            counters(),
            count_seven,
        ))
        .unwrap()
        .add_system(SystemSpec::exclusive(
            "monthly",
            Schedule::monthly(),
            counters(),
            count_monthly,
        ))
        .unwrap()
        .add_system(SystemSpec::exclusive(
            "yearly",
            Schedule::yearly(),
            counters(),
            count_yearly,
        ))
        .unwrap();
    builder
}

#[test]
fn frequencies_run_on_their_ticks() {
    // 2000 is a leap year: 366 days.
    let mut sim = counter_builder(start_of(2000, 1, 1))
        .build(counters_world())
        .unwrap();
    sim.run(366).unwrap();
    // Every 7th tick of 0..=365: 0, 7, ..., 364.
    assert_eq!(counters_of(&sim), (366, 53, 12, 1));
    assert_eq!(sim.tick(), 366);
    assert_eq!(sim.date().unwrap(), Date::new(2001, 1, 1));
    // Tick 366 is 2001-01-01: month and year both start.
    sim.step().unwrap();
    assert_eq!(counters_of(&sim), (367, 53, 13, 2)); // 366 % 7 != 0
}

#[test]
fn a_game_starting_mid_month_waits_for_the_next_one() {
    let mut sim = counter_builder(start_of(1444, 11, 11))
        .build(counters_world())
        .unwrap();
    sim.run(19).unwrap(); // Nov 11..=29
    assert_eq!(counters_of(&sim).2, 0);
    sim.run(2).unwrap(); // Nov 30, Dec 1
    assert_eq!(counters_of(&sim).2, 1);
}

fn hit_builder(start: parva_sim::Day, schedule: Schedule) -> SimBuilder {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).start_day(start);
    builder
        .add_system(SystemSpec::decide(
            "hit_owned",
            schedule,
            Access::new().write::<HitsTable>(),
            hit_owned,
        ))
        .unwrap();
    builder
}

#[test]
fn staggered_monthly_work_touches_each_key_once_a_month() {
    for (year, month, days) in [
        (2000, 1, 31u32),
        (2000, 2, 29),
        (2001, 2, 28),
        (2001, 4, 30),
    ] {
        let mut sim = hit_builder(start_of(year, month, 1), Schedule::monthly().staggered())
            .build(counters_world())
            .unwrap();
        sim.run(u64::from(days)).unwrap();
        assert!(
            hit_counts(&sim).iter().all(|&n| n == 1),
            "{year}-{month}: every key exactly once"
        );
        // The next month starts the cycle again.
        sim.run(1).unwrap();
        assert!(hit_counts(&sim).contains(&2));
    }
}

#[test]
fn staggered_work_is_flat_not_spiky() {
    // Unstaggered monthly work does everything on day one...
    let mut spiky = hit_builder(start_of(2000, 1, 1), Schedule::monthly())
        .build(counters_world())
        .unwrap();
    let first = spiky.step().unwrap();
    assert_eq!(first.effects_applied, KEYS);
    let second = spiky.step().unwrap();
    assert_eq!(second.effects_applied, 0);
    // ...staggered work spreads it: no day does more than ceil(keys / days).
    let mut flat = hit_builder(start_of(2000, 1, 1), Schedule::monthly().staggered())
        .build(counters_world())
        .unwrap();
    for _ in 0..31 {
        assert!(flat.step().unwrap().effects_applied <= KEYS.div_ceil(28));
    }
}

#[test]
fn staggered_work_has_a_fixed_cadence_and_idles_past_the_shortest_period() {
    // Key 30 owns day-of-month 3 (30 % 28 = 2), every month; never the 31st.
    let mut sim = hit_builder(start_of(2000, 1, 1), Schedule::monthly().staggered())
        .build(counters_world())
        .unwrap();
    let mut days_of_month = Vec::new();
    let mut idle = Vec::new();
    for _ in 0..91 {
        let date = sim.date().unwrap();
        let before = hit_counts(&sim)[30];
        let report = sim.step().unwrap();
        if hit_counts(&sim)[30] > before {
            days_of_month.push(date.day);
        }
        if report.effects_applied == 0 {
            idle.push((date.month, date.day));
        }
    }
    assert_eq!(days_of_month, [3, 3, 3]);
    // January 29..31, February 29 (leap year), March 29..31: nothing to do.
    assert_eq!(
        idle,
        [
            (1, 29),
            (1, 30),
            (1, 31),
            (2, 29),
            (3, 29),
            (3, 30),
            (3, 31)
        ]
    );

    // Yearly: the 366th day of a leap year is idle, and a key keeps its day of year.
    let mut sim = hit_builder(start_of(2000, 1, 1), Schedule::yearly().staggered())
        .build(counters_world())
        .unwrap();
    let mut last_day = 0;
    for tick in 0..366 {
        let report = sim.step().unwrap();
        last_day = if report.effects_applied == 0 {
            tick + 1
        } else {
            last_day
        };
    }
    assert_eq!(last_day, 366, "only the 366th day did nothing");
}

#[test]
fn staggered_yearly_and_periodic_work_touch_each_key_once_per_period() {
    let mut yearly = hit_builder(start_of(2001, 1, 1), Schedule::yearly().staggered())
        .build(counters_world())
        .unwrap();
    yearly.run(365).unwrap();
    assert!(hit_counts(&yearly).iter().all(|&n| n == 1));

    let mut periodic = hit_builder(start_of(2001, 1, 1), Schedule::every(10).staggered())
        .build(counters_world())
        .unwrap();
    periodic.run(10).unwrap();
    assert!(hit_counts(&periodic).iter().all(|&n| n == 1));
    periodic.run(10).unwrap();
    assert!(hit_counts(&periodic).iter().all(|&n| n == 2));
}

#[test]
fn slices_partition_the_keys() {
    let slices: Vec<Slice> = (0..7).map(|index| Slice::new(index, 7)).collect();
    for key in 0..100u64 {
        assert_eq!(slices.iter().filter(|s| s.contains(key)).count(), 1);
    }
    assert!(Slice::ALL.contains(12345));
    assert!(!Slice::new(0, 0).contains(0));
    assert_eq!(Slice::new(9, 7), Slice::new(2, 7));
}

// --- phases ------------------------------------------------------------------------

struct Mark(u32);

impl Effect for Mark {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let ledgers = ctx.table_mut::<LedgerTable>()?;
        let collected = ledgers.get_collected(ledger_id()).unwrap();
        ledgers.set_collected(ledger_id(), collected * 10 + self.0);
        Ok(())
    }
}

struct Store(u32);

impl Effect for Store {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let ledgers = ctx.table_mut::<LedgerTable>()?;
        ledgers.set_births(ledger_id(), self.0);
        Ok(())
    }
}

/// Registered first; emits entity 5 then entity 2.
fn first(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(5, Mark(1));
    out.emit(2, Mark(2));
    Ok(())
}

/// Registered second; emits entity 0, which would sort first if systems were not the primary key.
fn second(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(0, Mark(3));
    Ok(())
}

/// Reads the ledger during Decide and stores what it saw.
fn observe(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let seen = ctx
        .table::<LedgerTable>()?
        .get_collected(ledger_id())
        .unwrap();
    out.emit(0, Store(seen));
    Ok(())
}

/// Reads the ledger after the effects were applied and stores what it saw.
fn after(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let ledgers = ctx.table_mut::<LedgerTable>()?;
    let seen = ledgers.get_collected(ledger_id()).unwrap();
    ledgers.set_deaths(ledger_id(), seen);
    Ok(())
}

#[test]
fn decide_sees_the_snapshot_and_effects_apply_in_system_entity_seq_order() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    let ledger = || Access::new().write::<LedgerTable>();
    builder
        .add_system(SystemSpec::decide(
            "observe",
            Schedule::daily(),
            ledger(),
            observe,
        ))
        .unwrap()
        .add_system(SystemSpec::decide(
            "first",
            Schedule::daily(),
            ledger(),
            first,
        ))
        .unwrap()
        .add_system(SystemSpec::decide(
            "second",
            Schedule::daily(),
            ledger(),
            second,
        ))
        .unwrap()
        .add_system(SystemSpec::exclusive(
            "after",
            Schedule::daily(),
            ledger(),
            after,
        ))
        .unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();

    let report = sim.step().unwrap();
    assert_eq!(report.decide_systems_run, 3);
    assert_eq!(report.effects_applied, 4);
    assert_eq!(report.exclusive_systems_run, 1);
    let ledgers = sim.world().table::<LedgerTable>().unwrap();
    // `first` by entity (2 before 5), then `second`: digits 2, 1, 3.
    assert_eq!(ledgers.get_collected(ledger_id()), Some(213));
    // Observe saw the state before any effect of this tick.
    assert_eq!(ledgers.get_births(ledger_id()), Some(0));
    // The exclusive system ran after the effects.
    assert_eq!(ledgers.get_deaths(ledger_id()), Some(213));

    sim.step().unwrap();
    let ledgers = sim.world().table::<LedgerTable>().unwrap();
    assert_eq!(
        ledgers.get_births(ledger_id()),
        Some(213),
        "start of tick 1"
    );
    assert_eq!(ledgers.get_collected(ledger_id()), Some(213_213));
}

// --- access enforcement ----------------------------------------------------------

fn read_undeclared(ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    ctx.table::<RegionTable>()?;
    Ok(())
}

#[test]
fn undeclared_access_is_refused_and_halts_the_simulation() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::exclusive(
            "sneaky",
            Schedule::daily(),
            Access::new().write::<AgentTable>(),
            common::sneaky,
        ))
        .unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();
    let error = sim.step().unwrap_err();
    assert_eq!(
        error,
        TickError::System {
            name: "sneaky",
            source: SystemError::Table(TableAccessError::Undeclared {
                table: "region",
                mode: AccessMode::Write,
            }),
        }
    );
    assert!(sim.is_halted());
    assert_eq!(sim.step().unwrap_err(), TickError::Halted);
    assert_eq!(sim.tick(), 0, "the failed tick did not complete");

    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::decide(
            "peeker",
            Schedule::daily(),
            Access::new().read::<AgentTable>(),
            read_undeclared,
        ))
        .unwrap();
    let error = builder
        .build(common::test_world())
        .unwrap()
        .step()
        .unwrap_err();
    assert!(matches!(
        error,
        TickError::System {
            source: SystemError::Table(TableAccessError::Undeclared {
                mode: AccessMode::Read,
                ..
            }),
            ..
        }
    ));
}

#[test]
fn a_write_declaration_includes_the_read() {
    let access = Access::new().write::<AgentTable>().read::<RegionTable>();
    assert!(access.can_read("agent") && access.can_write("agent"));
    assert!(access.can_read("region") && !access.can_write("region"));
    assert!(!access.can_read("ledger"));
}

// --- registration -----------------------------------------------------------------

fn nothing(_ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    Ok(())
}

fn nothing_decide(_ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    Ok(())
}

fn exclusive(name: &'static str, schedule: Schedule, access: Access) -> SystemSpec {
    SystemSpec::exclusive(name, schedule, access, nothing)
}

#[test]
fn registration_rejects_contradictory_declarations() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(exclusive("a", Schedule::daily(), Access::new()))
        .unwrap();

    let error = |result: Result<&mut SimBuilder, SimError>| result.err().unwrap();

    assert_eq!(
        error(builder.add_system(exclusive("a", Schedule::daily(), Access::new()))),
        SimError::System(RegistryError::DuplicateName("a"))
    );
    assert_eq!(
        error(builder.add_system(exclusive(
            "b",
            Schedule::daily(),
            Access::new().read::<AgentTable>().write::<AgentTable>()
        ))),
        SimError::System(RegistryError::Access {
            name: "b",
            source: AccessError::ReadAndWrite("agent"),
        })
    );
    assert_eq!(
        error(builder.add_system(exclusive(
            "c",
            Schedule::daily(),
            Access::new().read::<AgentTable>().read::<AgentTable>()
        ))),
        SimError::System(RegistryError::Access {
            name: "c",
            source: AccessError::DuplicateRead("agent"),
        })
    );
    assert_eq!(
        error(builder.add_system(exclusive(
            "d",
            Schedule::daily(),
            Access::new().write::<AgentTable>().write::<AgentTable>()
        ))),
        SimError::System(RegistryError::Access {
            name: "d",
            source: AccessError::DuplicateWrite("agent"),
        })
    );
    assert_eq!(
        error(builder.add_system(exclusive("e", Schedule::every(0), Access::new()))),
        SimError::System(RegistryError::Schedule {
            name: "e",
            source: ScheduleError::ZeroPeriod,
        })
    );
    assert_eq!(
        error(builder.add_system(SystemSpec::decide(
            "f",
            Schedule::daily().staggered(),
            Access::new(),
            nothing_decide
        ))),
        SimError::System(RegistryError::Schedule {
            name: "f",
            source: ScheduleError::StaggeredDaily,
        })
    );
    // Nothing was registered by the failures.
    assert_eq!(
        builder.build(common::test_world()).unwrap().systems().len(),
        1
    );
}

#[test]
fn build_checks_declared_tables_and_queued_events() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(exclusive(
            "ghost",
            Schedule::daily(),
            Access::new().write_named("ghost_table"),
        ))
        .unwrap();
    assert_eq!(
        builder.build(common::test_world()).unwrap_err(),
        SimError::UnknownTable {
            owner: "ghost",
            table: "ghost_table",
        }
    );

    // The test world queues a plague; no handler is registered.
    let builder = SimBuilder::new(Arc::new(DayCalendar));
    assert_eq!(
        builder.build(common::world_with_plague()).unwrap_err(),
        SimError::UnhandledQueuedEvent(common::PLAGUE)
    );
}

#[test]
fn duplicate_handlers_and_invariants_are_rejected() {
    let mut builder = common::full_builder(0);
    let handler = EventHandler::new(common::PLAGUE, "again", Access::new(), common::plague);
    assert_eq!(
        builder.add_event_handler(handler).err().unwrap(),
        SimError::Event(EventError::DuplicateKind(common::PLAGUE))
    );
    assert_eq!(
        builder
            .add_invariant(Invariant::new(
                "gold_is_not_negative",
                common::gold_is_not_negative
            ))
            .err()
            .unwrap(),
        SimError::DuplicateInvariant("gold_is_not_negative")
    );
}

#[test]
fn the_access_graph_lists_conflicting_systems() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(exclusive(
            "reads_agents",
            Schedule::daily(),
            Access::new().read::<AgentTable>(),
        ))
        .unwrap()
        .add_system(exclusive(
            "also_reads",
            Schedule::daily(),
            Access::new().read::<AgentTable>(),
        ))
        .unwrap()
        .add_system(exclusive(
            "writes_agents",
            Schedule::daily(),
            Access::new().write::<AgentTable>(),
        ))
        .unwrap()
        .add_system(exclusive(
            "writes_regions",
            Schedule::daily(),
            Access::new().write::<RegionTable>(),
        ))
        .unwrap();
    let sim = builder.build(common::test_world()).unwrap();
    let conflicts = sim.systems().conflicts();
    let pairs: Vec<(&str, &str, Vec<&str>)> = conflicts
        .iter()
        .map(|c| (c.first, c.second, c.tables.clone()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("reads_agents", "writes_agents", vec!["agent"]),
            ("also_reads", "writes_agents", vec!["agent"]),
        ]
    );
}

// --- events -------------------------------------------------------------------------

const PING: EventKind = EventKind(10);

/// Appends the payload's first byte to `collected` as a decimal digit.
fn ping(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let ledgers = ctx.table_mut::<LedgerTable>()?;
    let collected = ledgers.get_collected(ledger_id()).unwrap();
    ledgers.set_collected(ledger_id(), collected * 10 + u32::from(payload[0]));
    if payload[0] == 1 {
        // A handler may schedule more work for the same tick; it runs in the same drain.
        let tick = ctx.tick();
        ctx.schedule_event(tick, 0, PING, vec![9])?;
    }
    Ok(())
}

fn ping_builder() -> SimBuilder {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_event_handler(EventHandler::new(
            PING,
            "ping",
            Access::new().write::<LedgerTable>(),
            ping,
        ))
        .unwrap();
    builder
}

#[test]
fn events_run_by_tick_then_order_key_then_insertion() {
    let mut world = common::test_world();
    world.schedule_event(2, 5, PING, vec![4]);
    world.schedule_event(1, 9, PING, vec![3]);
    world.schedule_event(1, 2, PING, vec![2]);
    world.schedule_event(1, 2, PING, vec![8]); // same key: insertion order
    let mut sim = ping_builder().build(world).unwrap();
    let report = sim.step().unwrap(); // tick 0: nothing due
    assert_eq!(report.events_run, 0);
    let report = sim.step().unwrap(); // tick 1: (1,2,#2) (1,2,#3) (1,9,#1)
    assert_eq!(report.events_run, 3);
    let collected = sim
        .world()
        .table::<LedgerTable>()
        .unwrap()
        .get_collected(ledger_id());
    assert_eq!(collected, Some(283));
    sim.step().unwrap(); // tick 2
    let collected = sim
        .world()
        .table::<LedgerTable>()
        .unwrap()
        .get_collected(ledger_id());
    assert_eq!(collected, Some(2834));
    assert!(sim.world().events().is_empty());
}

#[test]
fn a_handler_can_schedule_work_for_the_same_tick() {
    let mut world = common::test_world();
    world.schedule_event(0, 0, PING, vec![1]);
    let mut sim = ping_builder().build(world).unwrap();
    assert_eq!(sim.step().unwrap().events_run, 2);
    let collected = sim
        .world()
        .table::<LedgerTable>()
        .unwrap()
        .get_collected(ledger_id());
    assert_eq!(collected, Some(19));
}

#[test]
fn cancelled_events_never_fire_and_late_cancels_report_false() {
    let mut world = common::test_world();
    let keep = world.schedule_event(1, 0, PING, vec![5]);
    let drop = world.schedule_event(1, 1, PING, vec![6]);
    assert!(world.cancel_event(drop));
    assert!(!world.cancel_event(drop));
    let mut sim = ping_builder().build(world).unwrap();
    sim.run(2).unwrap();
    let collected = sim
        .world()
        .table::<LedgerTable>()
        .unwrap()
        .get_collected(ledger_id());
    assert_eq!(collected, Some(5));
    assert!(!sim.world().clone().cancel_event(keep), "already fired");
}

#[test]
fn a_runaway_handler_is_stopped_by_the_event_limit() {
    fn forever(ctx: &mut ApplyCtx<'_>, _payload: &[u8]) -> Result<(), SystemError> {
        let tick = ctx.tick();
        ctx.schedule_event(tick, 0, PING, Vec::new())?;
        Ok(())
    }
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(parva_sim::SimConfig {
        max_events_per_tick: 50,
        ..parva_sim::SimConfig::default()
    });
    builder
        .add_event_handler(EventHandler::new(PING, "forever", Access::new(), forever))
        .unwrap();
    let mut world = common::test_world();
    world.schedule_event(0, 0, PING, Vec::new());
    let mut sim = builder.build(world).unwrap();
    assert_eq!(
        sim.step().unwrap_err(),
        TickError::EventStorm { tick: 0, limit: 50 }
    );
    assert!(sim.is_halted());
}

#[test]
fn scheduling_an_event_without_a_handler_is_an_error() {
    fn bad(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        ctx.schedule_event(5, 0, EventKind(99), Vec::new())?;
        Ok(())
    }
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(exclusive("placeholder", Schedule::daily(), Access::new()))
        .unwrap();
    builder
        .add_system(SystemSpec::exclusive(
            "bad",
            Schedule::daily(),
            Access::new(),
            bad,
        ))
        .unwrap();
    let error = builder
        .build(common::test_world())
        .unwrap()
        .step()
        .unwrap_err();
    assert!(matches!(error, TickError::System { name: "bad", .. }));
}

#[test]
fn two_events_of_one_tick_draw_independent_randoms() {
    // Same tick, same handler, same entity and purpose: still different draws.
    let mut world = common::test_world();
    world.schedule_event(0, 0, common::ROLL_EVENT, 0u32.to_le_bytes().to_vec());
    world.schedule_event(0, 0, common::ROLL_EVENT, 1u32.to_le_bytes().to_vec());
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(3);
    builder
        .add_event_handler(EventHandler::new(
            common::ROLL_EVENT,
            "roll_event",
            Access::new().write::<RegionTable>(),
            common::roll_event,
        ))
        .unwrap();
    let mut sim = builder.build(world).unwrap();
    sim.step().unwrap();
    assert_ne!(common::wealth_of(&sim, 0), common::wealth_of(&sim, 1));
}

#[test]
fn the_queue_and_the_tick_are_part_of_the_state() {
    let base = common::test_world();
    let mut with_event = base.clone();
    with_event.schedule_event(3, 0, PING, vec![1]);
    assert_ne!(
        base.hash(),
        with_event.hash(),
        "queued events change the hash"
    );
    assert_ne!(base.canonical_bytes(), with_event.canonical_bytes());
    let mut cancelled = with_event.clone();
    let handle = cancelled.events().iter().next().unwrap().handle;
    cancelled.cancel_event(handle);
    // Same tables and an empty queue again, but the sequence counter moved on.
    assert_ne!(base.hash(), cancelled.hash());

    let mut later = base.clone();
    later.set_tick(1);
    assert_ne!(
        base.hash(),
        later.hash(),
        "the tick counter changes the hash"
    );
    assert_eq!(base.hash(), base.hash_from_scratch());
    assert_eq!(with_event.hash(), with_event.hash_from_scratch());
}

#[test]
fn snapshots_carry_the_tick_and_the_queue() {
    let mut world = common::test_world();
    world.schedule_event(1, 0, PING, vec![1]);
    let mut sim = ping_builder().build(world).unwrap();
    let before = sim.snapshot();
    let before_hash = before.hash();
    sim.run(3).unwrap();
    assert_eq!(before.tick(), 0);
    assert_eq!(
        before.events().len(),
        1,
        "the snapshot kept the queue it saw"
    );
    assert_eq!(before.hash(), before_hash);
    assert_eq!(sim.snapshot().tick(), 3);
    assert!(sim.snapshot().events().is_empty());
}

// --- invariants ---------------------------------------------------------------------

fn drain(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let agents = ctx.table_mut::<AgentTable>()?;
    let id = agents.ids().next().unwrap();
    agents.set_gold(id, Fx::from_int(-1));
    Ok(())
}

#[test]
fn a_violated_invariant_halts_before_the_hash_is_recorded() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::exclusive(
            "drain",
            Schedule::every(3),
            Access::new().write::<AgentTable>(),
            drain,
        ))
        .unwrap()
        .add_invariant(Invariant::new(
            "gold_is_not_negative",
            common::gold_is_not_negative,
        ))
        .unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();
    // Tick 0 runs `drain` (0 % 3 == 0).
    let error = sim.step().unwrap_err();
    let TickError::Invariant { tick, violation } = error else {
        panic!("expected an invariant error");
    };
    assert_eq!(tick, 0);
    assert_eq!(violation.name, "gold_is_not_negative");
    assert!(violation.message.contains("negative gold"));
    assert!(sim.hash_log().is_empty());
    assert!(sim.is_halted());
}

#[test]
fn invariants_can_be_checked_on_demand_and_less_often() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(parva_sim::SimConfig {
        invariant_interval: 0,
        ..parva_sim::SimConfig::default()
    });
    builder
        .add_system(SystemSpec::exclusive(
            "drain",
            Schedule::daily(),
            Access::new().write::<AgentTable>(),
            drain,
        ))
        .unwrap()
        .add_invariant(Invariant::new(
            "gold_is_not_negative",
            common::gold_is_not_negative,
        ))
        .unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();
    sim.run(2).unwrap(); // interval 0: never checks on its own
    assert!(sim.check_invariants().is_err());
}

// --- the loop ---------------------------------------------------------------------

#[test]
fn the_hash_log_records_every_completed_tick() {
    let mut sim = common::full_sim(5);
    sim.run(40).unwrap();
    assert_eq!(sim.hash_log().len(), 40);
    for (index, entry) in sim.hash_log().entries().iter().enumerate() {
        assert_eq!(entry.tick, index as u64);
    }
    let last = sim.hash_log().entries().last().unwrap();
    assert_eq!(last.hash, sim.world().hash());
    assert_eq!(sim.world().hash(), sim.world().hash_from_scratch());
    assert_eq!(
        sim.hash_log().hash_at(3),
        Some(sim.hash_log().entries()[3].hash)
    );
    assert_eq!(sim.hash_log().hash_at(40), None);
}

#[test]
fn running_in_pieces_equals_running_at_once() {
    let mut whole = common::full_sim(9);
    whole.run(400).unwrap();
    let mut pieces = common::full_sim(9);
    pieces.run(100).unwrap();
    pieces.run_until(250).unwrap();
    pieces.run_until(100).unwrap(); // already past: no-op
    pieces.run(150).unwrap();
    assert_eq!(whole.hash_log(), pieces.hash_log());
}

#[test]
fn the_plague_runs_on_its_schedule_and_reschedules_itself() {
    let mut sim = common::full_sim(1);
    sim.run(common::PLAGUE_PERIOD).unwrap();
    assert_eq!(sim.world().events().len(), 1, "queued for tick 500");
    sim.step().unwrap(); // tick 500
    let ledgers = sim.world().table::<LedgerTable>().unwrap();
    assert!(
        ledgers.get_deaths(ledger_id()).unwrap() > 0,
        "the plague killed someone"
    );
    let next = sim.world().events().iter().next().unwrap();
    assert_eq!(next.handle.tick, 2 * common::PLAGUE_PERIOD);
    // Staggered monthly tax: collected in whole passes over the live agents.
    assert!(ledgers.get_collected(ledger_id()).unwrap() > 0);
}

// --- event access (H5) ----------------------------------------------------------

/// The handle of the event the tests queue first: tick 5, order key 0.
const QUEUED_PING: parva_sim::EventHandle = parva_sim::EventHandle {
    tick: 5,
    order_key: 0,
    seq: 0,
};

/// Cancels the queued ping, reporting whether it was still there.
fn cancel_ping(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let cancelled = ctx.cancel_event(QUEUED_PING)?;
    let ledgers = ctx.table_mut::<LedgerTable>()?;
    ledgers.set_collected(ledger_id(), u32::from(cancelled));
    Ok(())
}

fn cancelling_sim(access: Access) -> parva_sim::Sim {
    let mut builder = ping_builder();
    builder
        .add_system(SystemSpec::exclusive(
            "cancel_ping",
            Schedule::daily(),
            access.write::<LedgerTable>(),
            cancel_ping,
        ))
        .unwrap();
    let mut world = common::test_world();
    assert_eq!(world.schedule_event(5, 0, PING, vec![1]), QUEUED_PING);
    builder.build(world).unwrap()
}

#[test]
fn a_system_cancels_only_the_event_kinds_it_declared() {
    let mut sim = cancelling_sim(Access::new());
    let error = sim.step().unwrap_err();
    assert_eq!(
        error,
        TickError::System {
            name: "cancel_ping",
            source: SystemError::EventAccess(parva_sim::EventAccessError { kind: PING }),
        }
    );
    assert!(sim.is_halted());
    assert!(
        sim.world().events().contains(QUEUED_PING),
        "the refused cancel left the event queued"
    );

    let mut allowed = cancelling_sim(Access::new().events(&[PING]));
    allowed.step().unwrap();
    assert!(!allowed.world().events().contains(QUEUED_PING));
    let collected = allowed
        .world()
        .table::<LedgerTable>()
        .unwrap()
        .get_collected(ledger_id());
    assert_eq!(collected, Some(1));
}

#[test]
fn cancelling_an_event_that_is_gone_is_not_a_declaration_matter() {
    // The handle names nothing: there is no kind to check, and `false` is the answer.
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::exclusive(
            "cancel_ping",
            Schedule::daily(),
            Access::new().write::<LedgerTable>(),
            cancel_ping,
        ))
        .unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();
    sim.step().unwrap();
    let collected = sim
        .world()
        .table::<LedgerTable>()
        .unwrap()
        .get_collected(ledger_id());
    assert_eq!(collected, Some(0));
}

#[test]
fn an_event_kind_is_declared_once() {
    assert_eq!(
        Access::new().events(&[PING, PING]).validate(),
        Err(AccessError::DuplicateEvent(PING))
    );
}

// --- chunk-wise writes and slices ----------------------------------------------

/// Three chunks of the default size.
const WIDE_ROWS: u32 = 2_500;

#[derive(Table)]
#[table(name = "wide", id = WideId, kind = Dynamic)]
struct Wide {
    first: u32,
    second: u32,
}

fn wide_world() -> World {
    let mut wide = WideTable::new();
    for n in 0..WIDE_ROWS {
        wide.insert(Wide {
            first: n,
            second: n * 2,
        })
        .unwrap();
    }
    for n in (0..WIDE_ROWS).step_by(13) {
        wide.remove(WideId::new(n, 0)).unwrap();
    }
    let mut world = World::new();
    world.insert(wide).unwrap();
    world
}

struct GrowRow(WideId);

impl Effect for GrowRow {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let wide = ctx.table_mut::<WideTable>()?;
        let row = self.0.index() as usize;
        wide.first_column_mut().update(row, |value| *value += 1);
        // Every third row keeps its value: an unchanged cell is nobody's write.
        if !row.is_multiple_of(3) {
            wide.second_column_mut().update(row, |value| *value += 1);
        }
        Ok(())
    }
}

struct GrowChunk(Vec<usize>);

impl Effect for GrowChunk {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let wide = ctx.table_mut::<WideTable>()?;
        wide.first_column_mut()
            .update_rows(&self.0, |_, value| *value += 1);
        wide.second_column_mut().update_rows(&self.0, |row, value| {
            if !row.is_multiple_of(3) {
                *value += 1;
            }
        });
        Ok(())
    }
}

fn grow_by_row(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    for id in ctx.table::<WideTable>()?.ids() {
        out.emit(u64::from(id.index()), GrowRow(id));
    }
    Ok(())
}

fn grow_by_chunk(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let wide = ctx.table::<WideTable>()?;
    let chunk_rows = wide.first_column().chunk_rows();
    let rows: Vec<usize> = wide.ids().map(|id| id.index() as usize).collect();
    for chunk in rows.chunk_by(|a, b| a / chunk_rows == b / chunk_rows) {
        out.emit(chunk[0] as u64, GrowChunk(chunk.to_vec()));
    }
    Ok(())
}

#[test]
fn chunk_wise_effects_leave_the_state_and_the_writers_of_row_effects() {
    let run = |run: parva_sim::DecideFn| {
        let mut builder = SimBuilder::new(Arc::new(DayCalendar));
        builder
            .add_system(SystemSpec::decide(
                "grow",
                Schedule::daily(),
                Access::new().write::<WideTable>(),
                run,
            ))
            .unwrap();
        let mut sim = builder.build(wide_world()).unwrap();
        sim.set_attribution(true);
        let report = sim.step().unwrap();
        (sim, report.effects_applied)
    };
    let (by_row, row_effects) = run(grow_by_row);
    let (by_chunk, chunk_effects) = run(grow_by_chunk);

    assert!(chunk_effects < row_effects);
    assert_eq!(chunk_effects, 3);
    assert_eq!(by_chunk.world().hash(), by_row.world().hash());
    assert_eq!(
        by_chunk.world().hash(),
        by_chunk.world().hash_from_scratch()
    );
    assert_eq!(by_chunk.attributed_cells(), by_row.attributed_cells());
    for row in 0..WIDE_ROWS {
        for column in ["first", "second"] {
            assert_eq!(
                by_chunk.last_writer("wide", row, column),
                by_row.last_writer("wide", row, column),
                "{column} of row {row}"
            );
        }
    }
    assert!(by_row.last_writer("wide", 1, "second").is_some());
    assert_eq!(by_row.last_writer("wide", 3, "second"), None);
}

#[test]
fn a_table_walks_the_live_rows_of_a_slice() {
    let world = wide_world();
    let wide = world.table::<WideTable>().unwrap();
    for slice in [
        Slice::ALL,
        Slice::new(0, 28),
        Slice::new(13, 28),
        Slice::new(0, 13),
        Slice::new(0, 0),
    ] {
        let filtered: Vec<WideId> = wide
            .ids()
            .filter(|id| slice.contains(u64::from(id.index())))
            .collect();
        assert_eq!(
            wide.ids_in(slice).collect::<Vec<_>>(),
            filtered,
            "{slice:?}"
        );
    }
}

// --- system keys ------------------------------------------------------------------

#[test]
fn a_system_key_is_the_same_in_every_build() {
    // Saves hold it: this value may not move.
    assert_eq!(SystemKey::of("ai"), SystemKey(0x7f6f_b9a3));
}

/// Two names with one key: a birthday search, which finds them among some
/// hundred thousand names.
fn colliding_names() -> (&'static str, &'static str) {
    let mut seen = BTreeMap::new();
    for n in 0u32.. {
        let name = format!("system-{n}");
        if let Some(first) = seen.insert(SystemKey::of(&name), name.clone()) {
            return (first.leak(), name.leak());
        }
    }
    unreachable!("there are fewer keys than names");
}

#[test]
fn registration_rejects_a_key_that_is_taken_or_reserved() {
    let (first, second) = colliding_names();
    assert_ne!(first, second);
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(exclusive(first, Schedule::daily(), Access::new()))
        .unwrap();
    let error = builder
        .add_system(exclusive(second, Schedule::daily(), Access::new()))
        .err()
        .unwrap();
    assert_eq!(
        error,
        SimError::System(RegistryError::KeyCollision {
            name: second,
            other: first,
        })
    );
    // A name whose key is the stream the commands draw from (found by search).
    let error = builder
        .add_system(exclusive("s6574487947", Schedule::daily(), Access::new()))
        .err()
        .unwrap();
    assert_eq!(
        error,
        SimError::System(RegistryError::ReservedKey("s6574487947"))
    );
    let sim = builder.build(common::test_world()).unwrap();
    assert_eq!(sim.systems().len(), 1);
    let system = sim.systems().by_key(SystemKey::of(first)).unwrap();
    assert_eq!(system.name(), first);
    assert_eq!(system.key(), SystemKey::of(first));
    assert!(sim.systems().by_key(SystemKey::of("absent")).is_none());
}

/// Writes a draw taken while the effect applies into region 1.
struct DrawInEffect {
    decided: Fx,
}

impl Effect for DrawInEffect {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let applied = draw(ctx.rng(1, 2).next_u64());
        let regions = ctx.table_mut::<RegionTable>()?;
        regions.set_wealth(RegionId::new(0, 0), self.decided);
        regions.set_wealth(RegionId::new(1, 0), applied);
        Ok(())
    }
}

fn draw(value: u64) -> Fx {
    Fx::from_raw(i64::try_from(value >> 2).unwrap())
}

fn drawing_decide(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let decided = draw(ctx.rng(1, 1).next_u64());
    out.emit(0, DrawInEffect { decided });
    Ok(())
}

fn drawing_exclusive(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let value = draw(ctx.rng(1, 1).next_u64());
    ctx.table_mut::<RegionTable>()?
        .set_wealth(RegionId::new(2, 0), value);
    Ok(())
}

/// The three draws after three ticks of the systems named in `order`; `idle` in
/// a name makes a system that does nothing.
fn draws_of(order: &[&'static str]) -> [Fx; 3] {
    let write = || Access::new().write::<RegionTable>();
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(7);
    for &name in order {
        let spec = match name {
            "decide" | "decide-renamed" => {
                SystemSpec::decide(name, Schedule::daily(), write(), drawing_decide)
            }
            "exclusive" => {
                SystemSpec::exclusive(name, Schedule::daily(), write(), drawing_exclusive)
            }
            _ => exclusive(name, Schedule::daily(), Access::new()),
        };
        builder.add_system(spec).unwrap();
    }
    let mut sim = builder.build(common::test_world()).unwrap();
    sim.run(3).unwrap();
    let regions = sim.world().table::<RegionTable>().unwrap();
    [0, 1, 2].map(|index| regions.get_wealth(RegionId::new(index, 0)).unwrap())
}

#[test]
fn adding_or_moving_a_system_changes_no_other_systems_draws() {
    let plain = draws_of(&["decide", "exclusive"]);
    assert_eq!(plain, draws_of(&["idle", "decide", "idle-2", "exclusive"]));
    assert_eq!(plain, draws_of(&["exclusive", "decide"]));
    // The price of naming by name: a renamed system draws anew.
    let renamed = draws_of(&["decide-renamed", "exclusive"]);
    assert_ne!(plain[0], renamed[0]);
    assert_ne!(plain[1], renamed[1]);
    assert_eq!(plain[2], renamed[2]);
}
