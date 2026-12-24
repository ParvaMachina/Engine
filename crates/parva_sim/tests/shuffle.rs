//! Order shuffling: systems that commute may run in any order and give the same
//! hash, conflicting ones keep their order, and a dependence the declarations do
//! not say shows up as a different hash.

mod common;

use std::sync::{Arc, Mutex};

use parva_sim::{
    Access, ApplyCtx, Boundary, DayCalendar, DecideCtx, Effect, EffectSink, EventHandler,
    EventKind, Fx, Schedule, Shuffle, Sim, SimBuilder, Stage, SystemError, SystemSpec, TickError,
    TickObserver,
};

use common::*;

const PINGED: EventKind = EventKind(40);

// --- effects ------------------------------------------------------------------------

/// Adds one to a region's wealth.
struct Bump {
    slot: u32,
}

impl Effect for Bump {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let regions = ctx.table_mut::<RegionTable>()?;
        let id = RegionId::new(self.slot, 0);
        if let Some(wealth) = regions.get_wealth(id) {
            regions.set_wealth(id, wealth + Fx::ONE);
        }
        Ok(())
    }
}

/// Counts in the ledger.
struct Count;

impl Effect for Count {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let ledgers = ctx.table_mut::<LedgerTable>()?;
        let now = ledgers.get_collected(ledger_id()).unwrap_or(0);
        ledgers.set_collected(ledger_id(), now + 1);
        Ok(())
    }
}

/// Ages agent zero by a tick.
struct Age;

impl Effect for Age {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let agents = ctx.table_mut::<AgentTable>()?;
        let id = AgentId::new(0, 0);
        if let Some(age) = agents.get_age(id) {
            agents.set_age(id, age + 1);
        }
        Ok(())
    }
}

/// Sets region zero's wealth to a fixed value: what runs last wins.
struct SetWealth(i64);

impl Effect for SetWealth {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let regions = ctx.table_mut::<RegionTable>()?;
        regions.set_wealth(RegionId::new(0, 0), Fx::from_int(self.0));
        Ok(())
    }
}

/// Sets the ledger's counter to a fixed value: what runs last wins.
struct SetCollected(u32);

impl Effect for SetCollected {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let ledgers = ctx.table_mut::<LedgerTable>()?;
        ledgers.set_collected(ledger_id(), self.0);
        Ok(())
    }
}

/// Schedules a `PINGED` event for the next tick carrying a number.
struct Ping(u32);

impl Effect for Ping {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let next = ctx.tick() + 1;
        ctx.schedule_event(next, 0, PINGED, self.0.to_le_bytes().to_vec())?;
        Ok(())
    }
}

fn pinged(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let value = u32::from_le_bytes(payload.try_into().unwrap());
    ctx.table_mut::<LedgerTable>()?
        .set_collected(ledger_id(), value);
    Ok(())
}

// --- systems ------------------------------------------------------------------------

fn bump_region(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(0, Bump { slot: 0 });
    Ok(())
}

fn count_ledger(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(0, Count);
    Ok(())
}

fn age_agent(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(0, Age);
    Ok(())
}

fn set_five(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(0, SetWealth(5));
    Ok(())
}

fn set_nine(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(0, SetWealth(9));
    Ok(())
}

fn ping_one(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(0, Ping(1));
    Ok(())
}

fn ping_two(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(0, Ping(2));
    Ok(())
}

/// Many entities of one system, each setting the counter to its own number.
fn set_by_entity(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    for entity in 1..=8u32 {
        out.emit(u64::from(entity), SetCollected(entity));
    }
    Ok(())
}

fn exclusive_region(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let regions = ctx.table_mut::<RegionTable>()?;
    let id = RegionId::new(1, 0);
    let wealth = regions.get_wealth(id).unwrap_or(Fx::ZERO);
    regions.set_wealth(id, wealth + Fx::ONE);
    Ok(())
}

fn exclusive_ledger(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let ledgers = ctx.table_mut::<LedgerTable>()?;
    let now = ledgers.get_deaths(ledger_id()).unwrap_or(0);
    ledgers.set_deaths(ledger_id(), now + 1);
    Ok(())
}

fn exclusive_agent(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let agents = ctx.table_mut::<AgentTable>()?;
    let id = AgentId::new(1, 0);
    let age = agents.get_age(id).unwrap_or(0);
    agents.set_age(id, age + 1);
    Ok(())
}

fn decide(name: &'static str, access: Access, run: parva_sim::DecideFn) -> SystemSpec {
    SystemSpec::decide(name, Schedule::daily(), access, run)
}

fn exclusive(name: &'static str, access: Access, run: parva_sim::ExclusiveFn) -> SystemSpec {
    SystemSpec::exclusive(name, Schedule::daily(), access, run)
}

fn region() -> Access {
    Access::new().write::<RegionTable>()
}

fn ledger() -> Access {
    Access::new().write::<LedgerTable>()
}

fn agents() -> Access {
    Access::new().write::<AgentTable>()
}

fn sim_of(specs: Vec<SystemSpec>) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(77);
    for spec in specs {
        builder.add_system(spec).unwrap();
    }
    builder
        .add_event_handler(EventHandler::new(PINGED, "pinged", ledger(), pinged))
        .unwrap();
    builder.build(test_world()).unwrap()
}

type Order = Arc<Mutex<Vec<(u64, &'static str)>>>;

/// Records the order the systems' effects and exclusive work begin in.
struct Recorder {
    order: Order,
    tick: u64,
}

impl TickObserver for Recorder {
    fn tick(&mut self, tick: u64, _boundary: Boundary) {
        self.tick = tick;
    }

    fn system(&mut self, _system: u32, name: &'static str, stage: Stage, boundary: Boundary) {
        if boundary == Boundary::Begin && matches!(stage, Stage::Effects | Stage::Exclusive) {
            self.order.lock().unwrap().push((self.tick, name));
        }
    }
}

fn watched(mut sim: Sim) -> (Sim, Order) {
    let order: Order = Arc::default();
    sim.set_observer(Box::new(Recorder {
        order: Arc::clone(&order),
        tick: 0,
    }));
    (sim, order)
}

/// The names in the order they began each tick.
fn per_tick(order: &Order, ticks: u64) -> Vec<Vec<&'static str>> {
    let order = order.lock().unwrap();
    (0..ticks)
        .map(|tick| {
            order
                .iter()
                .filter(|(at, _)| *at == tick)
                .map(|(_, name)| *name)
                .collect()
        })
        .collect()
}

const TICKS: u64 = 60;

// --- systems that commute -----------------------------------------------------------

fn commuting_decide() -> Vec<SystemSpec> {
    vec![
        decide("bump_region", region(), bump_region),
        decide("count_ledger", ledger(), count_ledger),
        decide("age_agent", agents(), age_agent),
    ]
}

#[test]
fn systems_that_commute_run_in_another_order_and_give_the_same_hash() {
    let mut plain = sim_of(commuting_decide());
    plain.run(TICKS).unwrap();

    let (mut shuffled, order) = watched(sim_of(commuting_decide()));
    shuffled.set_shuffle(Some(Shuffle::systems(0x5EED)));
    shuffled.run(TICKS).unwrap();

    assert_eq!(shuffled.world().hash(), plain.world().hash());
    assert_eq!(shuffled.hash_log().entries(), plain.hash_log().entries());
    assert_eq!(
        shuffled.world().canonical_bytes(),
        plain.world().canonical_bytes()
    );

    let orders = per_tick(&order, TICKS);
    let registered = vec!["bump_region", "count_ledger", "age_agent"];
    assert!(
        orders.iter().all(|names| names.len() == 3),
        "every system's effects run every tick"
    );
    assert!(
        orders.iter().any(|names| *names != registered),
        "the order really changed"
    );
    // The orders are not just a rotation: several different ones appear.
    let mut distinct = orders.clone();
    distinct.sort();
    distinct.dedup();
    assert!(distinct.len() > 2);
}

#[test]
fn the_same_seed_is_the_same_order_and_another_seed_another() {
    let run = |seed: u64| {
        let (mut sim, order) = watched(sim_of(commuting_decide()));
        sim.set_shuffle(Some(Shuffle::systems(seed)));
        sim.run(TICKS).unwrap();
        per_tick(&order, TICKS)
    };
    assert_eq!(run(1), run(1));
    assert_ne!(run(1), run(2));
}

#[test]
fn exclusive_systems_that_commute_are_shuffled_too() {
    let specs = || {
        vec![
            exclusive("ex_region", region(), exclusive_region),
            exclusive("ex_ledger", ledger(), exclusive_ledger),
            exclusive("ex_agent", agents(), exclusive_agent),
        ]
    };
    let mut plain = sim_of(specs());
    plain.run(TICKS).unwrap();

    let (mut shuffled, order) = watched(sim_of(specs()));
    shuffled.set_shuffle(Some(Shuffle::systems(9)));
    shuffled.run(TICKS).unwrap();

    assert_eq!(shuffled.world().hash(), plain.world().hash());
    let orders = per_tick(&order, TICKS);
    assert!(orders.iter().all(|names| names.len() == 3));
    assert!(
        orders
            .iter()
            .any(|names| *names != vec!["ex_region", "ex_ledger", "ex_agent"])
    );
}

// --- systems that conflict ----------------------------------------------------------

#[test]
fn systems_that_conflict_keep_their_order_whatever_the_seed() {
    let specs = || {
        vec![
            decide("set_five", region(), set_five),
            decide("set_nine", region(), set_nine),
            decide("count_ledger", ledger(), count_ledger),
        ]
    };
    let mut plain = sim_of(specs());
    plain.run(TICKS).unwrap();
    // The later system wins, as registered.
    assert_eq!(
        plain
            .world()
            .table::<RegionTable>()
            .unwrap()
            .get_wealth(RegionId::new(0, 0)),
        Some(Fx::from_int(9))
    );
    for seed in 0..20 {
        let (mut shuffled, order) = watched(sim_of(specs()));
        shuffled.set_shuffle(Some(Shuffle::systems(seed)));
        shuffled.run(TICKS).unwrap();
        assert_eq!(shuffled.world().hash(), plain.world().hash(), "seed {seed}");
        // The ledger system moved around them, but five always came before nine.
        for names in per_tick(&order, TICKS) {
            let five = names.iter().position(|n| *n == "set_five").unwrap();
            let nine = names.iter().position(|n| *n == "set_nine").unwrap();
            assert!(five < nine, "seed {seed}");
        }
    }
}

// --- the event queue ---------------------------------------------------------------

/// Schedules `kind` `after` ticks from now, with an order key and a number.
struct Plan {
    kind: EventKind,
    after: u64,
    key: u64,
    value: u32,
}

impl Effect for Plan {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let due = ctx.tick() + self.after;
        ctx.schedule_event(due, self.key, self.kind, self.value.to_le_bytes().to_vec())?;
        Ok(())
    }
}

fn ponged(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let value = u32::from_le_bytes(payload.try_into().unwrap());
    ctx.table_mut::<LedgerTable>()?
        .set_births(ledger_id(), value);
    Ok(())
}

const PONGED: EventKind = EventKind(41);

fn plan_late(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(
        0,
        Plan {
            kind: PINGED,
            after: 5,
            key: 3,
            value: 1,
        },
    );
    Ok(())
}

fn plan_later(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(
        0,
        Plan {
            kind: PONGED,
            after: 9,
            key: 7,
            value: 2,
        },
    );
    Ok(())
}

fn exclusive_plan_late(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let due = ctx.tick() + 5;
    ctx.schedule_event(due, 3, PINGED, 1u32.to_le_bytes().to_vec())?;
    Ok(())
}

fn exclusive_plan_later(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let due = ctx.tick() + 9;
    ctx.schedule_event(due, 7, PONGED, 2u32.to_le_bytes().to_vec())?;
    Ok(())
}

fn sim_with_events(specs: Vec<SystemSpec>) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(77);
    for spec in specs {
        builder.add_system(spec).unwrap();
    }
    builder
        .add_event_handler(EventHandler::new(PINGED, "pinged", ledger(), pinged))
        .unwrap()
        .add_event_handler(EventHandler::new(PONGED, "ponged", ledger(), ponged))
        .unwrap();
    builder.build(test_world()).unwrap()
}

/// The systems that declare event access are never swapped with one another,
/// however disjoint their tables: the queue hands out one sequence number to all.
#[test]
fn two_systems_that_schedule_events_are_no_false_alarm() {
    let specs = || {
        vec![
            decide("plan_late", region().schedules(&[PINGED]), plan_late),
            decide("plan_later", agents().schedules(&[PONGED]), plan_later),
            decide("count_ledger", ledger(), count_ledger),
        ]
    };
    let mut plain = sim_with_events(specs());
    plain.run(TICKS).unwrap();

    let mut moved_the_third = false;
    for seed in 0..24 {
        let (mut sim, order) = watched(sim_with_events(specs()));
        sim.set_shuffle(Some(Shuffle::systems(seed)));
        sim.run(TICKS).unwrap();
        assert_eq!(sim.world().hash(), plain.world().hash(), "seed {seed}");
        assert_eq!(
            sim.world().canonical_bytes(),
            plain.world().canonical_bytes(),
            "seed {seed}"
        );
        for names in per_tick(&order, TICKS) {
            let late = names.iter().position(|n| *n == "plan_late").unwrap();
            let later = names.iter().position(|n| *n == "plan_later").unwrap();
            assert!(
                late < later,
                "seed {seed}: the two schedulers kept their order"
            );
            let count = names.iter().position(|n| *n == "count_ledger").unwrap();
            moved_the_third |= count != 2;
        }
    }
    // What does not touch the queue is still free to move around them.
    assert!(moved_the_third);
}

#[test]
fn exclusive_systems_that_schedule_events_keep_their_order_too() {
    let specs = || {
        vec![
            exclusive(
                "plan_late",
                region().schedules(&[PINGED]),
                exclusive_plan_late,
            ),
            exclusive(
                "plan_later",
                agents().schedules(&[PONGED]),
                exclusive_plan_later,
            ),
            exclusive("ex_ledger", ledger(), exclusive_ledger),
        ]
    };
    let mut plain = sim_with_events(specs());
    plain.run(TICKS).unwrap();
    let mut moved_the_third = false;
    for seed in 0..24 {
        let (mut sim, order) = watched(sim_with_events(specs()));
        sim.set_shuffle(Some(Shuffle::systems(seed)));
        sim.run(TICKS).unwrap();
        assert_eq!(sim.world().hash(), plain.world().hash(), "seed {seed}");
        for names in per_tick(&order, TICKS) {
            let late = names.iter().position(|n| *n == "plan_late").unwrap();
            let later = names.iter().position(|n| *n == "plan_later").unwrap();
            assert!(late < later, "seed {seed}");
            moved_the_third |= names[2] != "ex_ledger";
        }
    }
    assert!(moved_the_third);
}

/// Even the same tick and order key (the sharpest case) is no alarm: the two
/// systems declare the queue, so they are serialized and the hash stays put.
#[test]
fn the_same_tick_and_order_key_is_no_alarm_either() {
    let specs = || {
        vec![
            decide("ping_one", region().schedules(&[PINGED]), ping_one),
            decide("ping_two", agents().schedules(&[PINGED]), ping_two),
        ]
    };
    let mut plain = sim_of(specs());
    plain.run(TICKS).unwrap();
    for seed in 0..24 {
        let mut sim = sim_of(specs());
        sim.set_shuffle(Some(Shuffle::systems(seed)));
        sim.run(TICKS).unwrap();
        assert_eq!(sim.world().hash(), plain.world().hash(), "seed {seed}");
    }
}

/// Schedules a `PONGED` event, but only once the ledger counted three: what it
/// does depends on what an earlier system of the same tick wrote, so a trial run
/// on the state the tick began with would never have seen it schedule.
struct PlanOnceCounted;

impl Effect for PlanOnceCounted {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let counted = ctx
            .table::<LedgerTable>()?
            .get_collected(ledger_id())
            .unwrap_or(0);
        if counted >= 3 && ctx.tick() < 10 {
            let due = ctx.tick() + 2;
            ctx.schedule_event(due, 1, PONGED, counted.to_le_bytes().to_vec())?;
        }
        Ok(())
    }
}

fn plan_once_counted(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(0, PlanOnceCounted);
    Ok(())
}

#[test]
fn a_system_that_schedules_depending_on_an_earlier_one_is_no_false_alarm() {
    let specs = || {
        vec![
            decide("count_ledger", ledger(), count_ledger),
            decide(
                "plan_once_counted",
                Access::new().read::<LedgerTable>().schedules(&[PONGED]),
                plan_once_counted,
            ),
            decide("plan_late", agents().schedules(&[PINGED]), plan_late),
        ]
    };
    let mut plain = sim_with_events(specs());
    plain.run(TICKS).unwrap();
    // It did schedule: the handler left what the counter was when it asked.
    let births = plain
        .world()
        .table::<LedgerTable>()
        .unwrap()
        .get_births(ledger_id())
        .unwrap();
    assert!(births >= 3, "the dependent system scheduled ({births})");

    for seed in 0..24 {
        let mut sim = sim_with_events(specs());
        sim.set_shuffle(Some(Shuffle::systems(seed)));
        sim.run(TICKS).unwrap();
        // Every tick's hash, not only the last: the sequence numbers the events
        // were given show in the queue until they fire.
        assert_eq!(
            sim.hash_log().entries(),
            plain.hash_log().entries(),
            "seed {seed}"
        );
    }
}

// --- undeclared use of the queue ----------------------------------------------------

#[test]
fn a_system_that_schedules_without_declaring_it_is_named() {
    // `plan_late` and `plan_later` touch the queue and say nothing about it.
    let specs = || {
        vec![
            decide("plan_late", region(), plan_late),
            decide("plan_later", agents(), plan_later),
        ]
    };
    // Without shuffling nothing is checked, and the run is what it always was.
    let mut plain = sim_with_events(specs());
    plain.run(TICKS).unwrap();
    let mut declared = sim_with_events(vec![
        decide("plan_late", region().schedules(&[PINGED]), plan_late),
        decide("plan_later", agents().schedules(&[PONGED]), plan_later),
    ]);
    declared.run(TICKS).unwrap();
    assert_eq!(declared.world().hash(), plain.world().hash());

    for seed in 0..8 {
        let mut sim = sim_with_events(specs());
        sim.set_shuffle(Some(Shuffle::systems(seed)));
        let error = sim.run(TICKS).unwrap_err();
        assert!(
            matches!(
                error,
                TickError::UndeclaredEventAccess { tick: 0, system }
                    if system == "plan_late" || system == "plan_later"
            ),
            "seed {seed}: {error}"
        );
        assert!(error.to_string().contains("declares no event access"));
        assert!(sim.is_halted());
    }
}

#[test]
fn an_exclusive_system_that_schedules_without_declaring_it_is_named_too() {
    let mut sim = sim_with_events(vec![
        exclusive("quiet", ledger(), exclusive_ledger),
        exclusive("plan_late", region(), exclusive_plan_late),
    ]);
    sim.set_shuffle(Some(Shuffle::systems(1)));
    assert_eq!(
        sim.run(TICKS).unwrap_err(),
        TickError::UndeclaredEventAccess {
            tick: 0,
            system: "plan_late"
        }
    );
    // The system that does not touch the queue is never named.
    let mut quiet = sim_with_events(vec![
        exclusive("quiet", ledger(), exclusive_ledger),
        exclusive("agent", agents(), exclusive_agent),
    ]);
    quiet.set_shuffle(Some(Shuffle::systems(1)));
    quiet.run(TICKS).unwrap();
}

// --- entities inside one system -----------------------------------------------------

#[test]
fn entities_are_permuted_only_when_asked() {
    let specs = || vec![decide("set_by_entity", ledger(), set_by_entity)];
    let collected = |sim: &Sim| {
        sim.world()
            .table::<LedgerTable>()
            .unwrap()
            .get_collected(ledger_id())
            .unwrap()
    };
    let mut plain = sim_of(specs());
    plain.run(1).unwrap();
    // Effects run in entity order: the highest entity writes last.
    assert_eq!(collected(&plain), 8);

    // A system-level shuffle leaves one system's entities alone.
    for seed in 0..10 {
        let mut sim = sim_of(specs());
        sim.set_shuffle(Some(Shuffle::systems(seed)));
        sim.run(1).unwrap();
        assert_eq!(collected(&sim), 8, "seed {seed}");
    }

    // With entities, the last writer changes with the seed, and a seed repeats.
    let finals: Vec<u32> = (0..10)
        .map(|seed| {
            let mut sim = sim_of(specs());
            sim.set_shuffle(Some(Shuffle::with_entities(seed)));
            sim.run(1).unwrap();
            collected(&sim)
        })
        .collect();
    assert!(finals.iter().any(|last| *last != 8));
    let mut again = sim_of(specs());
    again.set_shuffle(Some(Shuffle::with_entities(4)));
    again.run(1).unwrap();
    assert_eq!(collected(&again), finals[4]);
}

// --- what the engine hands out in order ---------------------------------------------

/// Takes an entity's place among the agents: founds one, after retiring the one
/// with the entity's number, and schedules two events. Nothing here depends on
/// another entity; only the allocators are shared.
struct Replace {
    entity: u32,
}

impl Effect for Replace {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let due = ctx.tick() + 3;
        for value in [self.entity, self.entity + 100] {
            ctx.schedule_event(due, 0, PINGED, value.to_le_bytes().to_vec())?;
        }
        let agents = ctx.table_mut::<AgentTable>()?;
        let old = agents.ids().find(|id| id.index() == self.entity);
        if let Some(old) = old {
            agents.remove(old);
        }
        agents
            .insert(Agent {
                home: RegionId::new(self.entity % REGIONS, 0),
                gold: Fx::from_int(i64::from(self.entity)),
                age: 0,
            })
            .ok_or_else(|| SystemError::Failed("the table is full".to_owned()))?;
        Ok(())
    }
}

fn replace_by_entity(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    for entity in 0..8u32 {
        out.emit(u64::from(entity), Replace { entity });
    }
    Ok(())
}

/// Schedules one event for every entity.
fn ping_by_entity(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    for entity in 1..=8u32 {
        out.emit(u64::from(entity), Ping(entity));
    }
    Ok(())
}

fn assert_no_hash_moves(specs: impl Fn() -> Vec<SystemSpec>) {
    let mut plain = sim_of(specs());
    plain.run(10).unwrap();
    for seed in 0..24 {
        let mut sim = sim_of(specs());
        sim.set_shuffle(Some(Shuffle::with_entities(seed)));
        sim.run(10).unwrap();
        assert_eq!(
            sim.hash_log().entries(),
            plain.hash_log().entries(),
            "seed {seed}"
        );
        assert_eq!(
            sim.world().canonical_bytes(),
            plain.world().canonical_bytes(),
            "seed {seed}"
        );
    }
}

#[test]
fn entities_that_schedule_events_are_no_false_alarm() {
    assert_no_hash_moves(|| {
        vec![decide(
            "ping_by_entity",
            Access::new().schedules(&[PINGED]),
            ping_by_entity,
        )]
    });
}

#[test]
fn entities_that_take_and_free_rows_are_no_false_alarm() {
    assert_no_hash_moves(|| {
        vec![decide(
            "replace_by_entity",
            agents().schedules(&[PINGED]),
            replace_by_entity,
        )]
    });
}

/// Founds an agent carrying its entity's number. Which slot it gets is state,
/// so the entities that only take rows must keep their order.
struct Found {
    entity: u32,
}

impl Effect for Found {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        ctx.table_mut::<AgentTable>()?
            .insert(Agent {
                home: RegionId::new(self.entity % REGIONS, 0),
                gold: Fx::from_int(i64::from(self.entity)),
                age: self.entity,
            })
            .ok_or_else(|| SystemError::Failed("the table is full".to_owned()))?;
        Ok(())
    }
}

/// Retires the agent with its entity's number. The order the slots are freed in
/// is state (the free list), so the entities that only free rows must keep it.
struct Retire {
    entity: u32,
}

impl Effect for Retire {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let agents = ctx.table_mut::<AgentTable>()?;
        let id = agents.ids().find(|id| id.index() == self.entity);
        if let Some(id) = id {
            agents.remove(id);
        }
        Ok(())
    }
}

fn found_by_entity(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    for entity in 0..8u32 {
        out.emit(u64::from(entity), Found { entity });
    }
    Ok(())
}

fn retire_by_entity(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        for entity in 0..8u32 {
            out.emit(u64::from(entity), Retire { entity });
        }
    }
    Ok(())
}

#[test]
fn entities_that_only_take_rows_are_no_false_alarm() {
    assert_no_hash_moves(|| vec![decide("found_by_entity", agents(), found_by_entity)]);
}

#[test]
fn entities_that_only_free_rows_are_no_false_alarm() {
    assert_no_hash_moves(|| vec![decide("retire_by_entity", agents(), retire_by_entity)]);
}

/// Records the order it is applied in, and schedules an event carrying how many
/// were applied before it: a dependence between entities the probe must show,
/// although each of them takes a sequence number.
struct PingInTurn;

impl Effect for PingInTurn {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let ledgers = ctx.table_mut::<LedgerTable>()?;
        let before = ledgers.get_deaths(ledger_id()).unwrap_or(0);
        ledgers.set_deaths(ledger_id(), before + 1);
        let due = ctx.tick() + 30;
        ctx.schedule_event(due, 0, PINGED, before.to_le_bytes().to_vec())?;
        Ok(())
    }
}

fn ping_in_turn(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    for entity in 1..=8u32 {
        out.emit(u64::from(entity), PingInTurn);
    }
    Ok(())
}

#[test]
fn a_dependence_between_entities_that_schedule_still_shows() {
    let specs = || {
        vec![decide(
            "ping_in_turn",
            ledger().schedules(&[PINGED]),
            ping_in_turn,
        )]
    };
    let order_of = |sim: &Sim| -> Vec<Vec<u8>> {
        sim.world()
            .events()
            .iter()
            .map(|event| event.payload.to_vec())
            .collect()
    };
    let mut plain = sim_of(specs());
    plain.run(1).unwrap();
    let moved = (0..10).any(|seed| {
        let mut sim = sim_of(specs());
        sim.set_shuffle(Some(Shuffle::with_entities(seed)));
        sim.run(1).unwrap();
        // The sequence numbers are still the eight of entity order.
        let mut seqs: Vec<u64> = sim
            .world()
            .events()
            .iter()
            .map(|event| event.handle.seq)
            .collect();
        seqs.sort_unstable();
        assert_eq!(seqs, (0..8).collect::<Vec<u64>>(), "seed {seed}");
        order_of(&sim) != order_of(&plain)
    });
    assert!(moved);
}

/// Schedules only when nothing was counted before it: how many events a tick's
/// entities schedule depends on their order.
struct PingIfFirst(u32);

impl Effect for PingIfFirst {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let ledgers = ctx.table_mut::<LedgerTable>()?;
        let before = ledgers.get_collected(ledger_id()).unwrap_or(0);
        ledgers.set_collected(ledger_id(), before.max(self.0));
        if before < self.0 {
            let due = ctx.tick() + 30;
            ctx.schedule_event(due, 0, PINGED, self.0.to_le_bytes().to_vec())?;
        }
        Ok(())
    }
}

fn ping_if_first(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    for entity in 1..=8u32 {
        out.emit(u64::from(entity), PingIfFirst(entity));
    }
    Ok(())
}

#[test]
fn a_shuffled_order_that_schedules_more_never_repeats_a_sequence_number() {
    // In entity order all eight schedule; in most other orders fewer do, and in
    // none more. Run it the other way round as well: highest first in entity
    // order, so that shuffled orders schedule more than were set aside.
    fn ping_if_first_down(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
        for entity in 1..=8u32 {
            out.emit(u64::from(entity), PingIfFirst(9 - entity));
        }
        Ok(())
    }
    for run in [ping_if_first as parva_sim::DecideFn, ping_if_first_down] {
        let specs = || vec![decide("ping_if_first", ledger().schedules(&[PINGED]), run)];
        let mut plain = sim_of(specs());
        plain.run(1).unwrap();
        let mut differs = false;
        for seed in 0..10 {
            let mut sim = sim_of(specs());
            sim.set_shuffle(Some(Shuffle::with_entities(seed)));
            sim.run(1).unwrap();
            let mut seqs: Vec<u64> = sim
                .world()
                .events()
                .iter()
                .map(|event| event.handle.seq)
                .collect();
            let scheduled = seqs.len();
            seqs.sort_unstable();
            seqs.dedup();
            assert_eq!(seqs.len(), scheduled, "seed {seed}");
            differs |= sim.world().hash() != plain.world().hash();
        }
        assert!(differs);
    }
}

// --- the full game ------------------------------------------------------------------

#[test]
fn the_full_test_game_gives_one_hash_under_any_shuffle() {
    let mut plain = full_sim(0x5AFE);
    plain.run(600).unwrap();
    for seed in [1, 2, 3, 0xDEAD] {
        let mut sim = full_sim(0x5AFE);
        sim.set_shuffle(Some(Shuffle::systems(seed)));
        sim.run(600).unwrap();
        assert_eq!(sim.world().hash(), plain.world().hash(), "seed {seed}");
        assert_eq!(sim.hash_log().entries(), plain.hash_log().entries());
    }
    assert_eq!(plain.shuffle(), None);
}

#[test]
fn switching_it_off_goes_back_to_registration_order() {
    let (mut sim, order) = watched(sim_of(commuting_decide()));
    sim.set_shuffle(Some(Shuffle::systems(5)));
    sim.run(10).unwrap();
    sim.set_shuffle(None);
    sim.run(10).unwrap();
    let orders = per_tick(&order, 20);
    for names in &orders[10..] {
        assert_eq!(*names, vec!["bump_region", "count_ledger", "age_agent"]);
    }
}
