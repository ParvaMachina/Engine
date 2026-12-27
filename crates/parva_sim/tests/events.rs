//! The event bus (ADR-009): publishing and subscribing, filters, chains, choices
//! that are commands, the event history, notifications and typed payloads.

#![allow(missing_docs)]

use std::collections::BTreeMap;
use std::sync::Arc;

use parva_sim::{
    Access, ApplyCtx, ChooseOption, Command, CommandOutcome, CommandSource, DayCalendar, DecideCtx,
    DecodeError, Denial, DenialValue, EffectSink, EventError, EventHandler, EventHistoryTable,
    EventKind, FieldKind, Issuer, KeyHalf, Notification, OpenChoice, PayloadError, PayloadLayout,
    PayloadSchema, PendingChoiceTable, RefMapper, RowTable, Schedule, Sim, SimBuilder, SimConfig,
    Snapshot, SystemError, SystemSpec, Table, TickError, World, choose_in_history, close_choice,
    decode_chosen, open_choice, record_event,
};
use parva_sim::{ByteReader, CanonWriter};
use parva_sim::{
    Fx, ProcessSpec, ProcessTable, TableTag, TaggedRow, add_framework_tables, register_processes,
};

#[derive(Table)]
#[table(name = "counter", id = CounterId, kind = Static)]
pub struct Counter {
    pub value: u64,
    pub first: u64,
    pub second: u64,
}

fn counter() -> CounterId {
    CounterId::new(0, 0)
}

const PING: EventKind = EventKind(1);
const LINK_A: EventKind = EventKind(2);
const LINK_B: EventKind = EventKind(3);
const OPEN: EventKind = EventKind(10);

fn world() -> World {
    let mut counters = CounterTable::new();
    counters
        .insert(Counter {
            value: 0,
            first: 0,
            second: 0,
        })
        .unwrap();
    let mut world = World::new();
    world.insert(counters).unwrap();
    world.insert(EventHistoryTable::new()).unwrap();
    world.insert(PendingChoiceTable::new()).unwrap();
    world
}

fn value(sim: &Sim) -> u64 {
    sim.world()
        .table::<CounterTable>()
        .unwrap()
        .get_value(counter())
        .unwrap()
}

fn writes_counter() -> Access {
    Access::new().write::<CounterTable>()
}

fn builder() -> SimBuilder {
    SimBuilder::new(Arc::new(DayCalendar))
}

// --- chains -------------------------------------------------------------------

fn link_a(ctx: &mut ApplyCtx<'_>, _payload: &[u8]) -> Result<(), SystemError> {
    let counters = ctx.table_mut::<CounterTable>()?;
    let now = counters.get_value(counter()).unwrap_or(0);
    counters.set_value(counter(), now + 1);
    ctx.publish(LINK_B, 0, vec![7])?;
    Ok(())
}

fn link_b(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let counters = ctx.table_mut::<CounterTable>()?;
    let now = counters.get_value(counter()).unwrap_or(0);
    counters.set_value(counter(), now + 10 * u64::from(payload[0]));
    ctx.notify(
        Notification::new("chain.done").param("payload", DenialValue::Int(i64::from(payload[0]))),
    );
    Ok(())
}

#[test]
fn a_chain_of_two_links_runs_within_the_tick() {
    let mut b = builder();
    b.add_event_handler(EventHandler::new(LINK_A, "a", writes_counter(), link_a))
        .unwrap()
        .add_event_handler(EventHandler::new(LINK_B, "b", writes_counter(), link_b))
        .unwrap();
    let mut world = world();
    world.schedule_event(0, 0, LINK_A, Vec::new());
    let mut sim = b.build(world).unwrap();
    let report = sim.step().unwrap();
    assert_eq!(report.events_run, 2);
    assert_eq!(value(&sim), 71);
    let batch = sim.drain_notifications();
    assert_eq!(batch.dropped, 0);
    assert_eq!(batch.items.len(), 1);
    assert_eq!(batch.items[0].key, "chain.done");
    assert_eq!(batch.items[0].tick, 0);
    assert_eq!(batch.items[0].params[0].1, DenialValue::Int(7));
    assert!(sim.world().events().is_empty());
}

// --- subscribers and filters ------------------------------------------------------

fn append_one(ctx: &mut ApplyCtx<'_>, _payload: &[u8]) -> Result<(), SystemError> {
    let counters = ctx.table_mut::<CounterTable>()?;
    let now = counters.get_value(counter()).unwrap_or(0);
    counters.set_value(counter(), now * 10 + 1);
    Ok(())
}

fn append_two(ctx: &mut ApplyCtx<'_>, _payload: &[u8]) -> Result<(), SystemError> {
    let counters = ctx.table_mut::<CounterTable>()?;
    let now = counters.get_value(counter()).unwrap_or(0);
    counters.set_value(counter(), now * 10 + 2);
    Ok(())
}

/// Accepts only a payload that starts with `1`.
fn payload_is_one(_ctx: &ApplyCtx<'_>, payload: &[u8]) -> bool {
    payload.first() == Some(&1)
}

/// Accepts only while the counter is still below ten (reads the world).
fn counter_below_ten(ctx: &ApplyCtx<'_>, _payload: &[u8]) -> bool {
    ctx.table::<CounterTable>()
        .ok()
        .and_then(|counters| counters.get_value(counter()))
        .is_some_and(|value| value < 10)
}

fn two_subscribers() -> SimBuilder {
    let mut b = builder();
    b.subscribe(
        EventHandler::new(PING, "first", writes_counter(), append_one).with_filter(payload_is_one),
    )
    .unwrap()
    .subscribe(EventHandler::new(
        PING,
        "second",
        writes_counter(),
        append_two,
    ))
    .unwrap();
    b
}

#[test]
fn subscribers_run_in_registration_order_and_a_filter_skips_one() {
    let mut world_a = world();
    world_a.schedule_event(0, 0, PING, vec![1]);
    let mut sim = two_subscribers().build(world_a).unwrap();
    let report = sim.step().unwrap();
    assert_eq!(value(&sim), 12, "first then second");
    assert_eq!(report.events_run, 2);

    let mut world_b = world();
    world_b.schedule_event(0, 0, PING, vec![0]);
    let mut sim = two_subscribers().build(world_b).unwrap();
    let report = sim.step().unwrap();
    assert_eq!(value(&sim), 2, "the filter skipped the first subscriber");
    assert_eq!(report.events_run, 1, "a skipped subscriber is not a call");
}

#[test]
fn a_filter_reads_the_world_the_subscriber_would_run_in() {
    let mut b = builder();
    b.subscribe(
        EventHandler::new(PING, "gated", writes_counter(), append_two)
            .with_filter(counter_below_ten),
    )
    .unwrap();
    let mut world = world();
    for _ in 0..3 {
        world.schedule_event(0, 0, PING, Vec::new());
    }
    let mut sim = b.build(world).unwrap();
    sim.step().unwrap();
    // 0 -> 2 -> 22 (the third is refused: 22 >= 10).
    assert_eq!(value(&sim), 22);
}

#[test]
fn one_handler_registration_is_still_exclusive() {
    let mut b = builder();
    b.add_event_handler(EventHandler::new(PING, "one", writes_counter(), append_one))
        .unwrap();
    let error = b
        .add_event_handler(EventHandler::new(PING, "two", writes_counter(), append_two))
        .map(|_| ())
        .unwrap_err();
    assert!(matches!(
        error,
        parva_sim::SimError::Event(EventError::DuplicateKind(PING))
    ));
    // Subscribing is the many-parties form.
    b.subscribe(EventHandler::new(PING, "two", writes_counter(), append_two))
        .unwrap();
    assert_eq!(b.event_handlers().subscribers(PING).len(), 2);
}

#[test]
fn subscriber_calls_count_against_the_event_ceiling() {
    let mut b = builder().config(SimConfig {
        max_events_per_tick: 3,
        ..SimConfig::default()
    });
    for name in ["s1", "s2", "s3", "s4"] {
        b.subscribe(EventHandler::new(PING, name, writes_counter(), append_one))
            .unwrap();
    }
    let mut world = world();
    world.schedule_event(0, 0, PING, Vec::new());
    let mut sim = b.build(world).unwrap();
    let error = sim.step().unwrap_err();
    assert!(matches!(error, TickError::EventStorm { tick: 0, limit: 3 }));
}

fn draw_first(ctx: &mut ApplyCtx<'_>, _payload: &[u8]) -> Result<(), SystemError> {
    let draw = ctx.rng(0, 1).next_below(1_000_000);
    ctx.table_mut::<CounterTable>()?.set_first(counter(), draw);
    Ok(())
}

fn draw_second(ctx: &mut ApplyCtx<'_>, _payload: &[u8]) -> Result<(), SystemError> {
    let draw = ctx.rng(0, 1).next_below(1_000_000);
    ctx.table_mut::<CounterTable>()?.set_second(counter(), draw);
    Ok(())
}

#[test]
fn two_subscribers_do_not_replay_each_others_draws() {
    let mut b = builder().seed(5);
    b.subscribe(EventHandler::new(PING, "d1", writes_counter(), draw_first))
        .unwrap()
        .subscribe(EventHandler::new(PING, "d2", writes_counter(), draw_second))
        .unwrap();
    let mut world = world();
    world.schedule_event(0, 0, PING, Vec::new());
    let mut sim = b.build(world).unwrap();
    sim.step().unwrap();
    let counters = sim.world().table::<CounterTable>().unwrap();
    assert_ne!(
        counters.get_first(counter()).unwrap(),
        counters.get_second(counter()).unwrap()
    );
}

// --- choices are commands -----------------------------------------------------------

const OWNER: Issuer = Issuer(7);
const DEF: u32 = 3;
const SCOPE: u64 = 0;

/// Fires the event: opens a choice for the owner with options 0 and 2.
fn open(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let deadline = ctx.tick() + u64::from(payload[0]);
    let history = record_event(ctx, DEF, SCOPE, None)?;
    open_choice(
        ctx,
        OpenChoice {
            owner: OWNER,
            def: DEF,
            scope: SCOPE,
            history,
            options: 0b101,
            deadline,
            default_option: 0,
        },
    )?;
    Ok(())
}

fn resolve(ctx: &mut ApplyCtx<'_>, history: u64, option: u32) -> Result<(), SystemError> {
    let counters = ctx.table_mut::<CounterTable>()?;
    let now = counters.get_value(counter()).unwrap_or(0);
    counters.set_value(counter(), now + 100 * u64::from(option) + 1);
    choose_in_history(ctx, parva_sim::event_history_id(history), option)?;
    Ok(())
}

fn chosen(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let chosen = decode_chosen(payload).map_err(|error| SystemError::Failed(error.to_string()))?;
    resolve(ctx, chosen.history, chosen.option)
}

fn timed_out(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let raw = u64::from_le_bytes(
        payload
            .try_into()
            .map_err(|_| SystemError::Failed("bad".into()))?,
    );
    let Some(row) = close_choice(ctx, parva_sim::pending_choice_id(raw))? else {
        return Ok(());
    };
    resolve(
        ctx,
        parva_sim::RowId::to_raw(row.history),
        row.default_option,
    )
}

fn choice_access() -> Access {
    Access::new()
        .write::<CounterTable>()
        .write::<EventHistoryTable>()
        .write::<PendingChoiceTable>()
}

fn choice_builder() -> SimBuilder {
    let mut b = builder();
    b.register_command::<ChooseOption>()
        .unwrap()
        .add_event_handler(EventHandler::new(OPEN, "open", choice_access(), open))
        .unwrap()
        .add_event_handler(EventHandler::new(
            EventKind::CHOICE_CHOSEN,
            "chosen",
            choice_access(),
            chosen,
        ))
        .unwrap()
        .add_event_handler(EventHandler::new(
            EventKind::CHOICE_TIMEOUT,
            "timeout",
            choice_access(),
            timed_out,
        ))
        .unwrap();
    b
}

fn choice_sim(deadline_days: u8) -> Sim {
    let mut world = world();
    world.schedule_event(0, 0, OPEN, vec![deadline_days]);
    choice_builder().build(world).unwrap()
}

fn history_options(sim: &Sim) -> Vec<(u64, u32)> {
    let table = sim.world().table::<EventHistoryTable>().unwrap();
    let mut rows: Vec<_> = table
        .ids()
        .map(|id| (table.get_tick(id).unwrap(), table.get_option(id).unwrap()))
        .collect();
    rows.sort_unstable();
    rows
}

fn pending(sim: &Sim) -> Vec<parva_sim::PendingChoiceId> {
    sim.world()
        .table::<PendingChoiceTable>()
        .unwrap()
        .ids()
        .collect()
}

#[test]
fn a_choice_is_a_command_and_resolves_the_event() {
    let mut sim = choice_sim(10);
    sim.step().unwrap();
    let id = pending(&sim)[0];
    // The wrong issuer and an option that is not offered are denied up front.
    let denied = sim
        .can_submit(
            Issuer(8),
            &ChooseOption {
                choice: id,
                option: 0,
            },
        )
        .unwrap_err();
    assert_eq!(denied.key, "choice.not_owner");
    let denied = sim
        .can_submit(
            OWNER,
            &ChooseOption {
                choice: id,
                option: 1,
            },
        )
        .unwrap_err();
    assert_eq!(denied.key, "choice.option_unavailable");

    sim.submit(
        OWNER,
        1,
        ChooseOption {
            choice: id,
            option: 2,
        },
    )
    .unwrap();
    sim.step().unwrap();
    assert!(pending(&sim).is_empty(), "the choice was closed");
    assert_eq!(value(&sim), 201);
    assert_eq!(
        history_options(&sim),
        vec![(0, 2)],
        "noted in the row of the firing"
    );
    let record = sim.command_log().records().last().unwrap();
    assert_eq!(record.kind, "engine.choose_option");
    assert_eq!(record.outcome, CommandOutcome::Applied);
    assert_eq!(
        sim.command_log().source(sim.command_log().len() - 1),
        Some(CommandSource::External)
    );
    // The deadline passes later and finds nothing to do.
    sim.run_until(20).unwrap();
    assert_eq!(value(&sim), 201);
    assert_eq!(history_options(&sim).len(), 1);
}

#[test]
fn an_unanswered_choice_takes_its_default_at_the_deadline() {
    let mut sim = choice_sim(5);
    sim.run_until(5).unwrap();
    assert_eq!(pending(&sim).len(), 1, "still waiting before the deadline");
    sim.step().unwrap();
    assert!(pending(&sim).is_empty());
    assert_eq!(value(&sim), 1);
    assert_eq!(history_options(&sim), vec![(0, 0)]);
}

/// An AI owner asks for its choice like a decide system asks for any command.
fn ai_picks(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let table = ctx.table::<PendingChoiceTable>()?;
    for id in table.ids() {
        if let Some(owner) = table.get_owner(id) {
            out.command(
                Issuer(owner),
                ChooseOption {
                    choice: id,
                    option: 2,
                },
            );
        }
    }
    Ok(())
}

#[test]
fn an_ai_choice_goes_through_the_internal_lane() {
    let mut b = choice_builder();
    b.add_system(SystemSpec::decide(
        "ai_picks",
        Schedule::daily(),
        Access::new().read::<PendingChoiceTable>(),
        ai_picks,
    ))
    .unwrap();
    let mut world = world();
    world.schedule_event(0, 0, OPEN, vec![30]);
    let mut sim = b.build(world).unwrap();
    // Tick 0 opens the choice and the system asks; tick 1 runs it.
    sim.run(2).unwrap();
    assert!(pending(&sim).is_empty());
    assert_eq!(
        history_options(&sim),
        vec![(0, 2)],
        "noted in the row of the firing"
    );
    let (record, source) = sim.command_log().sourced().next().unwrap();
    assert_eq!(record.kind, "engine.choose_option");
    assert!(matches!(source, CommandSource::Internal { .. }));
}

// --- the history --------------------------------------------------------------------

fn record_one(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    record_event(ctx, u32::from(payload[0]), u64::from(payload[1]), None).map(|_| ())
}

fn recorder(capacity: u32, events: &[(u64, Vec<u8>)]) -> Sim {
    let mut b = builder().config(SimConfig {
        event_history_capacity: capacity,
        ..SimConfig::default()
    });
    b.add_event_handler(EventHandler::new(
        PING,
        "record",
        Access::new().write::<EventHistoryTable>(),
        record_one,
    ))
    .unwrap();
    let mut world = world();
    for (tick, payload) in events {
        world.schedule_event(*tick, 0, PING, payload.clone());
    }
    b.build(world).unwrap()
}

#[test]
fn the_history_is_part_of_the_world_hash() {
    let mut quiet = recorder(8, &[]);
    let mut busy = recorder(8, &[(0, vec![1, 9])]);
    quiet.run(1).unwrap();
    busy.run(1).unwrap();
    assert_ne!(quiet.world().hash(), busy.world().hash());
    assert_eq!(busy.world().hash(), busy.world().hash_from_scratch());
    let table = busy.world().table::<EventHistoryTable>().unwrap();
    assert_eq!(table.latest_tick(1, 9), Some(0));
    assert_eq!(table.latest_tick(1, 8), None);
    assert_eq!(table.latest_tick(2, 9), None);
    assert_eq!(table.latest_tick_slot(1, 9), Some(0));

    // The same history gives the same hash, and it saves: it is ordinary tables.
    let mut again = recorder(8, &[(0, vec![1, 9])]);
    again.run(1).unwrap();
    assert_eq!(busy.world().hash(), again.world().hash());
    assert_eq!(
        busy.world().canonical_bytes(),
        again.world().canonical_bytes()
    );
}

#[test]
fn the_history_is_a_bounded_ring() {
    let events: Vec<(u64, Vec<u8>)> = (0..5u8)
        .map(|tick| (u64::from(tick), vec![tick, 1]))
        .collect();
    let mut sim = recorder(3, &events);
    sim.run(5).unwrap();
    let table = sim.world().table::<EventHistoryTable>().unwrap();
    assert_eq!(table.len(), 3);
    assert_eq!(table.latest_tick(0, 1), None, "the oldest went first");
    assert_eq!(table.latest_tick(1, 1), None);
    assert_eq!(table.latest_tick(2, 1), Some(2));
    assert_eq!(table.latest_tick(4, 1), Some(4));
}

// --- notifications ------------------------------------------------------------------

fn shout(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    ctx.notify(Notification::new(format!("shout.{}", payload[0])));
    Ok(())
}

#[test]
fn notifications_are_bounded_and_drop_the_oldest() {
    let mut b = builder().config(SimConfig {
        max_notifications: 2,
        ..SimConfig::default()
    });
    b.add_event_handler(EventHandler::new(PING, "shout", Access::new(), shout))
        .unwrap();
    let mut world = world();
    for n in 0..5u8 {
        world.schedule_event(0, u64::from(n), PING, vec![n]);
    }
    let mut sim = b.build(world).unwrap();
    sim.step().unwrap();
    assert_eq!(sim.pending_notifications(), 2);
    let batch = sim.drain_notifications();
    let keys: Vec<_> = batch.items.iter().map(|n| n.key.as_str()).collect();
    assert_eq!(keys, ["shout.3", "shout.4"]);
    assert_eq!(batch.dropped, 3);
    let again = sim.drain_notifications();
    assert!(again.items.is_empty());
    assert_eq!(again.dropped, 0);
}

#[test]
fn notifications_are_not_state() {
    let run = |drain: bool| {
        let mut b = builder();
        b.add_event_handler(EventHandler::new(PING, "shout", Access::new(), shout))
            .unwrap();
        let mut world = world();
        world.schedule_event(0, 0, PING, vec![1]);
        let mut sim = b.build(world).unwrap();
        sim.step().unwrap();
        if drain {
            sim.drain_notifications();
        }
        sim.world().hash()
    };
    assert_eq!(run(true), run(false));
}

/// Raises a notification, then refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Noisy {
    refuse: bool,
}

impl Command for Noisy {
    const KIND: &'static str = "test.noisy";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_bool(self.refuse);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Noisy {
            refuse: input.read_bool()?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        ctx.notify(Notification::new("noisy"));
        if self.refuse {
            return Err(Denial::new("noisy.refused"));
        }
        Ok(())
    }
}

#[test]
fn a_refused_command_takes_its_notifications_with_it() {
    let mut b = builder();
    b.register_command::<Noisy>().unwrap();
    let mut sim = b.build(world()).unwrap();
    sim.submit(Issuer(1), 1, Noisy { refuse: true }).unwrap();
    sim.submit(Issuer(1), 2, Noisy { refuse: false }).unwrap();
    sim.step().unwrap();
    let batch = sim.drain_notifications();
    assert_eq!(batch.items.len(), 1, "only the applied command's");
    assert_eq!(batch.dropped, 0);
}

// --- typed payloads -----------------------------------------------------------------

/// The two events swapped places (`0 <-> 1`); rows of `province` move by
/// `+ 100`, rows of `country` by `+ 1000`.
struct Shift;

impl RefMapper for Shift {
    fn content(&mut self, kind: &str, index: u32) -> Result<u32, String> {
        match (kind, index) {
            ("event", 0) => Ok(1),
            ("event", 1) => Ok(0),
            ("event", other) => Err(format!("event {other} is gone")),
            _ => Err(format!("kind {kind}")),
        }
    }

    fn row(&mut self, table: &str, index: u32) -> Result<u32, String> {
        match table {
            "province" => Ok(index + 100),
            "country" => Ok(index + 1000),
            "event_history" => Ok(index + 5),
            other => Err(format!("table {other}")),
        }
    }
}

fn payload(def: u32, scope: u64, tail: u8) -> Vec<u8> {
    let mut out = CanonWriter::new_vec();
    out.write_u32(def).write_u64(scope).write_u8(tail);
    out.into_inner()
}

fn layout() -> PayloadLayout {
    PayloadLayout::new(vec![
        FieldKind::Content("event"),
        FieldKind::RowRaw(RowTable::Indexed {
            content_field: 0,
            tables: vec!["country", "province"],
        }),
        FieldKind::U8,
    ])
    .unwrap()
    .with_order_key(KeyHalf::Plain, KeyHalf::Content("event"))
}

#[test]
fn a_declared_payload_is_rewritten_reference_by_reference() {
    // Old event 1 is event 0 now, which scopes to `country`: the slot (low
    // half) moves, the generation stays, and so does the order key's index.
    let (key, new) = layout()
        .remap(1, &payload(1, (5 << 32) | 3, 9), &mut Shift)
        .unwrap();
    assert_eq!(key, 0);
    assert_eq!(new, payload(0, (5 << 32) | 1003, 9));
    // Old event 0 is event 1 now, which scopes to `province`.
    let (key, new) = layout().remap(0, &payload(0, 4, 0), &mut Shift).unwrap();
    assert_eq!(key, 1);
    assert_eq!(new, payload(1, 104, 0));
    // "No reference" is left alone and never reaches the mapper.
    let none = payload(u32::MAX, u64::from(u32::MAX), 0);
    let (key, same) = layout()
        .remap(u64::from(u32::MAX), &none, &mut Shift)
        .unwrap();
    assert_eq!(same, none);
    assert_eq!(key, u64::from(u32::MAX));
}

#[test]
fn a_malformed_payload_or_a_refusing_mapper_is_an_error() {
    let good = payload(1, 3, 9);
    assert!(matches!(
        layout().remap(0, &good[..good.len() - 1], &mut Shift),
        Err(PayloadError::Decode(DecodeError::UnexpectedEnd))
    ));
    let mut long = good.clone();
    long.push(0);
    assert!(matches!(
        layout().remap(0, &long, &mut Shift),
        Err(PayloadError::Decode(DecodeError::TrailingBytes))
    ));
    // The content no longer has event 5.
    assert_eq!(
        layout()
            .remap(0, &payload(5, 3, 0), &mut Shift)
            .unwrap_err(),
        PayloadError::Mapper("event 5 is gone".to_owned())
    );
    // A mapped content index with no table (a layout older than the content).
    let short = PayloadLayout::new(vec![
        FieldKind::Content("event"),
        FieldKind::RowSlot(RowTable::Indexed {
            content_field: 0,
            tables: vec!["country"],
        }),
    ])
    .unwrap();
    let mut two = CanonWriter::new_vec();
    two.write_u32(0).write_u32(3);
    assert!(matches!(
        short.remap(0, &two.into_inner(), &mut Shift),
        Err(PayloadError::NoTable { field: 1, index: 1 })
    ));
    struct Refuse;
    impl RefMapper for Refuse {
        fn content(&mut self, _: &str, _: u32) -> Result<u32, String> {
            Err("gone".to_owned())
        }
        fn row(&mut self, _: &str, _: u32) -> Result<u32, String> {
            Ok(0)
        }
    }
    assert_eq!(
        layout().remap(0, &good, &mut Refuse).unwrap_err(),
        PayloadError::Mapper("gone".to_owned())
    );
}

#[test]
fn an_option_field_is_mapped_by_the_definition_as_it_was_written() {
    /// Definitions swap places; option `o` of the written definition `d` is
    /// `10 * d + o` now.
    struct Options;
    impl RefMapper for Options {
        fn content(&mut self, _: &str, index: u32) -> Result<u32, String> {
            Ok(1 - index)
        }
        fn row(&mut self, _: &str, index: u32) -> Result<u32, String> {
            Ok(index)
        }
        fn option(&mut self, kind: &str, content: u32, option: u32) -> Result<u32, String> {
            match (kind, option) {
                ("event", 9) => Err("option 9 is gone".to_owned()),
                ("event", _) => Ok(10 * content + option),
                _ => Err(format!("kind {kind}")),
            }
        }
    }
    let layout = PayloadLayout::new(vec![
        FieldKind::Content("event"),
        FieldKind::ContentOption { content_field: 0 },
    ])
    .unwrap();
    assert!(layout.has_references());
    let pair = |def, option| {
        let mut out = CanonWriter::new_vec();
        out.write_u32(def).write_u32(option);
        out.into_inner()
    };
    let (_, new) = layout.remap(0, &pair(1, 2), &mut Options).unwrap();
    assert_eq!(new, pair(0, 12));
    // No option, or no definition to have one, never reaches the mapper.
    let (_, same) = layout.remap(0, &pair(1, u32::MAX), &mut Options).unwrap();
    assert_eq!(same, pair(0, u32::MAX));
    struct Untouched;
    impl RefMapper for Untouched {
        fn content(&mut self, _: &str, index: u32) -> Result<u32, String> {
            Ok(index)
        }
        fn row(&mut self, _: &str, index: u32) -> Result<u32, String> {
            Ok(index)
        }
        fn option(&mut self, _: &str, _: u32, _: u32) -> Result<u32, String> {
            Err("asked".to_owned())
        }
    }
    let (_, same) = layout.remap(0, &pair(u32::MAX, 2), &mut Untouched).unwrap();
    assert_eq!(same, pair(u32::MAX, 2));
    assert_eq!(
        layout.remap(0, &pair(0, 9), &mut Options).unwrap_err(),
        PayloadError::Mapper("option 9 is gone".to_owned())
    );
    // A mapper that says nothing about options keeps them.
    let (_, kept) = layout.remap(0, &pair(0, 2), &mut Shift).unwrap();
    assert_eq!(kept, pair(1, 2));

    for bad in [
        vec![FieldKind::ContentOption { content_field: 0 }],
        vec![
            FieldKind::U32,
            FieldKind::ContentOption { content_field: 0 },
        ],
    ] {
        assert!(PayloadLayout::new(bad).is_err());
    }
}

#[test]
fn a_layout_must_name_an_earlier_content_field() {
    let bad = PayloadLayout::new(vec![FieldKind::RowSlot(RowTable::Indexed {
        content_field: 0,
        tables: vec!["a"],
    })]);
    assert!(bad.is_err());
    let not_content = PayloadLayout::new(vec![
        FieldKind::U32,
        FieldKind::RowSlot(RowTable::Indexed {
            content_field: 0,
            tables: vec!["a"],
        }),
    ]);
    assert!(not_content.is_err());
}

#[test]
fn an_event_kind_declares_its_layout_or_stays_opaque() {
    let mut b = builder();
    b.add_event_handler(
        EventHandler::new(PING, "declared", writes_counter(), append_one).with_payload(layout()),
    )
    .unwrap()
    .add_event_handler(EventHandler::new(
        LINK_A,
        "silent",
        writes_counter(),
        link_a,
    ))
    .unwrap()
    .add_event_handler(
        EventHandler::new(LINK_B, "plain", writes_counter(), link_b)
            .with_payload(PayloadLayout::plain(vec![FieldKind::U8])),
    )
    .unwrap();
    let handlers = b.event_handlers();
    assert_eq!(handlers.payload_schema(PING).layout(), Some(&layout()));
    assert_eq!(handlers.payload_schema(LINK_A), &PayloadSchema::Opaque);
    assert!(!handlers.payload_schema(LINK_A).is_plain());
    assert!(handlers.payload_schema(LINK_B).is_plain());
    assert_eq!(
        handlers.payload_schema(EventKind::INTERNAL_COMMAND),
        &PayloadSchema::Opaque
    );
    let kinds: BTreeMap<u32, bool> = handlers
        .payload_schemas()
        .map(|(kind, schema)| (kind.0, schema.is_plain()))
        .collect();
    assert_eq!(kinds, BTreeMap::from([(1, false), (3, true)]));

    // Another subscriber of the kind may not declare something else.
    let clash = b.subscribe(
        EventHandler::new(PING, "other", writes_counter(), append_two)
            .with_payload(PayloadLayout::plain(vec![FieldKind::U64])),
    );
    assert!(matches!(
        clash.map(|_| ()),
        Err(parva_sim::SimError::Event(EventError::PayloadConflict(
            PING
        )))
    ));
    // Restating the same layout, or not declaring, is fine.
    b.subscribe(
        EventHandler::new(PING, "same", writes_counter(), append_two).with_payload(layout()),
    )
    .unwrap()
    .subscribe(EventHandler::new(
        PING,
        "quiet",
        writes_counter(),
        append_two,
    ))
    .unwrap();
}

#[test]
fn the_engine_choice_kinds_have_layouts_a_save_can_follow() {
    let chosen = parva_sim::chosen_layout("event", vec!["country", "province"]);
    let payload = parva_sim::encode_chosen(parva_sim::Chosen {
        def: 0,
        scope: (2 << 32) | 6,
        history: (4 << 32) | 9,
        option: 1,
    });
    let (key, new) = chosen.remap(0, &payload, &mut Shift).unwrap();
    assert_eq!(key, 1);
    // The scope follows the table of the new index; the history row is a row of
    // `event_history`.
    assert_eq!(
        decode_chosen(&new).unwrap(),
        parva_sim::Chosen {
            def: 1,
            scope: (2 << 32) | 106,
            history: (4 << 32) | 14,
            option: 1,
        }
    );

    struct Rows;
    impl RefMapper for Rows {
        fn content(&mut self, _: &str, index: u32) -> Result<u32, String> {
            Ok(index)
        }
        fn row(&mut self, table: &str, index: u32) -> Result<u32, String> {
            assert_eq!(table, "pending_choice");
            Ok(index + 1)
        }
    }
    let timeout = parva_sim::timeout_layout();
    let raw = (3u64 << 32) | 4;
    let (key, new) = timeout.remap(raw, &raw.to_le_bytes(), &mut Rows).unwrap();
    assert_eq!(key, (3 << 32) | 5);
    assert_eq!(new, ((3u64 << 32) | 5).to_le_bytes());
    assert!(!chosen.fields().is_empty() && chosen.has_references());
}

// --- the engine tables' row columns ---------------------------------------------------

#[test]
fn the_scope_columns_of_the_engine_tables_are_declared_for_a_save() {
    let mut b = builder();
    for column in parva_sim::row_columns("event", vec!["country", "province"]) {
        b.declare_row_column(column).unwrap();
    }
    let columns = b.event_handlers().row_columns();
    assert_eq!(columns.len(), 2);
    assert_eq!(
        columns
            .iter()
            .map(|c| (c.table, c.column, c.content_column))
            .collect::<Vec<_>>(),
        [
            ("event_history", "scope", "def"),
            ("pending_choice", "scope", "def")
        ]
    );
    // The declaration is the same shape as the payload's: the table is the new
    // content index's, the slot moves, the generation stays.
    let history = &columns[0];
    assert_eq!(
        history.remap(0, (3 << 32) | 4, &mut Shift).unwrap(),
        (3 << 32) | 104
    );
    assert_eq!(history.remap(1, 4, &mut Shift).unwrap(), 1004);
    // The content index is the value the save wrote, NOT the mapped one: this
    // method maps it itself. Feeding it the mapped index (0 -> 1 here) maps it
    // twice and reads the row against the wrong table.
    let old_def = 0;
    let mapped_def = Shift.content("event", old_def).unwrap();
    assert_eq!(mapped_def, 1);
    assert_eq!(
        history.remap(old_def, 4, &mut Shift).unwrap(),
        104,
        "province"
    );
    assert_ne!(
        history.remap(mapped_def, 4, &mut Shift).unwrap(),
        104,
        "double-mapped: country's table"
    );
    // No content or no scope: left alone.
    assert_eq!(history.remap(u32::MAX, 7, &mut Shift).unwrap(), 7);
    let none = u64::from(u32::MAX);
    assert_eq!(history.remap(0, none, &mut Shift).unwrap(), none);
    assert_eq!(
        history.remap(9, 4, &mut Shift).unwrap_err(),
        PayloadError::Mapper("event 9 is gone".to_owned())
    );
    // Twice is an error.
    let again = parva_sim::row_columns("event", vec![]);
    assert!(matches!(
        b.declare_row_column(again[0].clone()).map(|_| ()),
        Err(parva_sim::SimError::Event(
            EventError::DuplicateRowColumn { .. }
        ))
    ));
    // The declaration is not state: nothing about it is in a world.
    assert_eq!(world().hash(), world().hash());
}

#[test]
fn a_layout_registered_malformed_is_refused() {
    let bad = PayloadLayout::plain(vec![FieldKind::RowSlot(RowTable::Indexed {
        content_field: 3,
        tables: vec!["a"],
    })]);
    let mut b = builder();
    let error = b
        .add_event_handler(
            EventHandler::new(PING, "bad", writes_counter(), append_one).with_payload(bad),
        )
        .map(|_| ())
        .unwrap_err();
    assert!(matches!(
        error,
        parva_sim::SimError::Event(EventError::BadLayout { kind: PING, .. })
    ));
    let empty_key =
        PayloadLayout::plain(vec![]).with_order_key(KeyHalf::Content(""), KeyHalf::Plain);
    assert!(empty_key.validate().is_err());
}

#[test]
fn the_ring_drops_the_earliest_recorded_even_within_one_tick() {
    // Five firings in one tick, room for three: the last three stay, whichever
    // slots the arena put them in.
    let events: Vec<(u64, Vec<u8>)> = (0..5u8).map(|n| (0, vec![n, 1])).collect();
    let mut sim = recorder(3, &events);
    sim.run(1).unwrap();
    let table = sim.world().table::<EventHistoryTable>().unwrap();
    let mut defs: Vec<u32> = table.ids().map(|id| table.get_def(id).unwrap()).collect();
    defs.sort_unstable();
    assert_eq!(defs, [2, 3, 4]);
}

#[test]
fn two_open_choices_of_one_event_note_their_own_history_rows() {
    let mut world = world();
    world.schedule_event(0, 0, OPEN, vec![50]);
    world.schedule_event(1, 0, OPEN, vec![50]);
    let mut sim = choice_builder().build(world).unwrap();
    sim.run(2).unwrap();
    let ids = pending(&sim);
    assert_eq!(ids.len(), 2);
    // Answer the newer one first, then the older: each option lands in its row.
    sim.submit(
        OWNER,
        1,
        ChooseOption {
            choice: ids[1],
            option: 2,
        },
    )
    .unwrap();
    sim.step().unwrap();
    sim.submit(
        OWNER,
        2,
        ChooseOption {
            choice: ids[0],
            option: 0,
        },
    )
    .unwrap();
    sim.step().unwrap();
    // Fired at ticks 0 and 1; the older choice got option 0, the newer option 2.
    assert_eq!(history_options(&sim), vec![(0, 0), (1, 2)]);
}

// --- what a subscriber draws from (ADR-010) -------------------------------------------

/// Adds the draw to `value`, and keeps the draws of the last two runs in
/// `first` (the newest) and `second`.
fn keep_draw(ctx: &mut ApplyCtx<'_>, _payload: &[u8]) -> Result<(), SystemError> {
    let draw = ctx.rng(0, 1).next_below(1_000_000);
    let counters = ctx.table_mut::<CounterTable>()?;
    let before = counters.get_first(counter()).unwrap_or(0);
    counters.set_second(counter(), before);
    counters.set_first(counter(), draw);
    Ok(())
}

/// Tick 1: schedules an event of another kind, due before the pings.
fn schedule_early(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if ctx.tick() == 1 {
        ctx.schedule_event(2, 0, LINK_B, Vec::new())?;
    }
    Ok(())
}

/// Tick 1: schedules the two pings of tick 3, with the payloads in the value
/// column (one byte each).
fn schedule_pings(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if ctx.tick() == 1 {
        let payloads = ctx
            .table::<CounterTable>()?
            .get_value(counter())
            .unwrap_or(0);
        for payload in [payloads / 256, payloads % 256] {
            ctx.schedule_event(3, 0, PING, vec![u8::try_from(payload).unwrap()])?;
        }
    }
    Ok(())
}

fn idle(_ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    Ok(())
}

fn scheduler(name: &'static str, kind: EventKind, run: parva_sim::ExclusiveFn) -> SystemSpec {
    SystemSpec::exclusive(
        name,
        Schedule::daily(),
        writes_counter().schedules(&[kind]),
        run,
    )
}

/// What the subscriber "keeper" drew for the two pings, and their sequence
/// numbers. `crowded` registers a system that does nothing and one that takes a
/// number from the queue's counter before the pings are scheduled.
fn kept(crowded: bool, payloads: [u8; 2]) -> ((u64, u64), Vec<u64>) {
    let mut b = builder().seed(11);
    if crowded {
        b.add_system(SystemSpec::exclusive(
            "idle",
            Schedule::daily(),
            Access::new(),
            idle,
        ))
        .unwrap()
        .add_system(scheduler("early", LINK_B, schedule_early))
        .unwrap()
        .add_event_handler(EventHandler::new(LINK_B, "other", Access::new(), |_, _| {
            Ok(())
        }))
        .unwrap();
    }
    b.add_system(scheduler("pinger", PING, schedule_pings))
        .unwrap()
        .subscribe(EventHandler::new(
            PING,
            "keeper",
            writes_counter(),
            keep_draw,
        ))
        .unwrap();
    let mut world = world();
    world.table_mut::<CounterTable>().unwrap().set_value(
        counter(),
        u64::from(payloads[0]) * 256 + u64::from(payloads[1]),
    );
    let mut sim = b.build(world).unwrap();
    sim.set_causality(Some(16));
    sim.run(5).unwrap();
    let seqs = sim
        .causality()
        .unwrap()
        .iter()
        .filter_map(|record| match &record.decision {
            parva_sim::Decision::Event(event) if event.handler == "keeper" => Some(event.event_seq),
            _ => None,
        })
        .collect();
    let counters = sim.world().table::<CounterTable>().unwrap();
    let draws = (
        counters.get_second(counter()).unwrap(),
        counters.get_first(counter()).unwrap(),
    );
    (draws, seqs)
}

#[test]
fn scheduling_an_unrelated_event_moves_no_draw() {
    let (alone, seqs) = kept(false, [1, 2]);
    assert_ne!(alone.0, alone.1);
    let (crowded, moved) = kept(true, [1, 2]);
    assert_eq!(seqs, [0, 1]);
    assert_eq!(moved, [1, 2], "the pings' numbers moved");
    assert_eq!(crowded, alone, "and their draws did not");
}

#[test]
fn identical_events_of_one_tick_draw_apart() {
    let ((first, second), _) = kept(false, [1, 1]);
    assert_ne!(first, second);
    // The first of the two draws what a single such event draws.
    assert_eq!(first, kept(false, [1, 2]).0.0);
}

#[test]
fn another_subscriber_of_the_kind_moves_no_draw_and_takes_no_taken_name() {
    let drawn = |earlier: bool| {
        let mut b = builder().seed(11);
        if earlier {
            b.subscribe(EventHandler::new(
                PING,
                "earlier",
                writes_counter(),
                append_one,
            ))
            .unwrap();
        }
        b.subscribe(EventHandler::new(
            PING,
            "keeper",
            writes_counter(),
            keep_draw,
        ))
        .unwrap();
        let mut world = world();
        world.schedule_event(0, 0, PING, Vec::new());
        let mut sim = b.build(world).unwrap();
        sim.step().unwrap();
        let counters = sim.world().table::<CounterTable>().unwrap();
        counters.get_first(counter()).unwrap()
    };
    assert_eq!(drawn(true), drawn(false));

    let mut b = builder();
    b.subscribe(EventHandler::new(
        PING,
        "twin",
        writes_counter(),
        append_one,
    ))
    .unwrap();
    let error = b
        .subscribe(EventHandler::new(
            PING,
            "twin",
            writes_counter(),
            append_two,
        ))
        .err()
        .unwrap();
    assert_eq!(
        error,
        parva_sim::SimError::Event(EventError::SubscriberCollision {
            kind: PING,
            name: "twin",
            other: "twin",
        })
    );
    // The same name may listen to another kind.
    b.subscribe(EventHandler::new(LINK_B, "twin", writes_counter(), link_b))
        .unwrap();
}

#[test]
fn a_world_with_waiting_events_draws_the_same_after_a_copy() {
    let build = || {
        let mut b = builder().seed(11);
        b.subscribe(EventHandler::new(
            PING,
            "keeper",
            writes_counter(),
            keep_draw,
        ))
        .unwrap();
        b
    };
    let mut world = world();
    for payload in [1, 1, 2] {
        world.schedule_event(3, 0, PING, vec![payload]);
    }
    let mut whole = build().build(world.clone()).unwrap();
    let mut before = build().build(world).unwrap();
    before.run(2).unwrap();
    // What a save and a load carry is the world.
    let mut after = build().build(before.world().clone()).unwrap();
    whole.run(5).unwrap();
    after.run(3).unwrap();
    assert_eq!(whole.world().hash(), after.world().hash());
}

// --- the numbers the engine's own events carry (ADR-010) ------------------------------

const WORK_OWNER: u64 = 5;

/// The subject, at tick 3: a choice about `SCOPE`, due at tick 7 unless answered,
/// and a piece of work for row `WORK_OWNER`, done at tick 7.
fn start_subject(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if ctx.tick() == 3 {
        let history = record_event(ctx, DEF, SCOPE, None)?;
        open_choice(
            ctx,
            OpenChoice {
                owner: OWNER,
                def: DEF,
                scope: SCOPE,
                history,
                options: 0b101,
                deadline: 7,
                default_option: 0,
            },
        )?;
        start_work(ctx, WORK_OWNER)?;
    }
    Ok(())
}

/// Somebody else, before the subject: a line of history, a choice about another
/// row and work for another owner, all due when the subject's are.
fn start_unrelated(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if ctx.tick() == 2 {
        let history = record_event(ctx, DEF + 1, SCOPE + 1, None)?;
        open_choice(
            ctx,
            OpenChoice {
                owner: Issuer(8),
                def: DEF + 1,
                scope: SCOPE + 1,
                history,
                options: 0b1,
                deadline: 7,
                default_option: 0,
            },
        )?;
        start_work(ctx, WORK_OWNER + 1)?;
    }
    Ok(())
}

fn start_work(ctx: &mut ApplyCtx<'_>, owner: u64) -> Result<(), SystemError> {
    let owner = TaggedRow::new(TableTag::of("counter"), owner);
    ctx.start_process(ProcessSpec::new(owner, 1, Fx::from_int(4), Fx::from_int(1)))?;
    Ok(())
}

/// The subject's events as a subscriber saw them: kind, the salt of its draws,
/// and the payload with its row numbers. With `crowded`, somebody else took
/// numbers first; with `answered`, the subject's choice is answered at tick 4.
fn subject_events(crowded: bool, answered: bool) -> Vec<(EventKind, u64, Vec<u8>)> {
    let mut b = choice_builder();
    register_processes(&mut b).unwrap();
    let access = || {
        choice_access()
            .write::<ProcessTable>()
            .schedules(&[EventKind::CHOICE_TIMEOUT, EventKind::PROCESS_DONE])
    };
    if crowded {
        b.add_system(SystemSpec::exclusive(
            "unrelated",
            Schedule::daily(),
            access(),
            start_unrelated,
        ))
        .unwrap();
    }
    b.add_system(SystemSpec::exclusive(
        "subject",
        Schedule::daily(),
        access(),
        start_subject,
    ))
    .unwrap();
    for kind in [
        EventKind::CHOICE_CHOSEN,
        EventKind::CHOICE_TIMEOUT,
        EventKind::PROCESS_DONE,
        EventKind::PROCESS_COMPLETED,
    ] {
        b.subscribe(EventHandler::new(kind, "keeper", Access::new(), |_, _| {
            Ok(())
        }))
        .unwrap();
    }
    let mut world = world();
    add_framework_tables(&mut world).unwrap();
    let mut sim = b.build(world).unwrap();
    sim.set_causality(Some(64));
    sim.run(4).unwrap();
    if answered {
        let choice = sim
            .world()
            .table::<PendingChoiceTable>()
            .unwrap()
            .ids()
            .find(|&id| {
                sim.world()
                    .table::<PendingChoiceTable>()
                    .unwrap()
                    .get_def(id)
                    == Some(DEF)
            })
            .expect("the subject's choice waits");
        sim.submit(OWNER, 1, ChooseOption { choice, option: 2 })
            .unwrap();
    }
    sim.run(6).unwrap();

    // Which events are the subject's: by what they are about, not by number.
    let subject_owner = |raw: &[u8]| raw == WORK_OWNER.to_le_bytes();
    let mut choice_rows = Vec::new();
    let mut process_rows = Vec::new();
    let mut seen = Vec::new();
    for record in sim.causality().unwrap().iter() {
        let parva_sim::Decision::Event(event) = &record.decision else {
            continue;
        };
        if event.handler != "keeper" {
            continue;
        }
        let ours = match event.kind {
            EventKind::CHOICE_CHOSEN => decode_chosen(&event.payload).unwrap().def == DEF,
            // The subject's deadline and work are the later of two.
            EventKind::CHOICE_TIMEOUT => {
                choice_rows.push(event.payload.clone());
                choice_rows.len() == if crowded { 2 } else { 1 }
            }
            EventKind::PROCESS_DONE => {
                process_rows.push(event.payload.clone());
                process_rows.len() == if crowded { 2 } else { 1 }
            }
            EventKind::PROCESS_COMPLETED => subject_owner(&event.payload[8..16]),
            _ => false,
        };
        if ours {
            seen.push((event.kind, event.rng.salt, event.payload.clone()));
        }
    }
    seen
}

#[test]
fn the_rows_of_unrelated_choices_and_work_move_no_draw() {
    for answered in [true, false] {
        let alone = subject_events(false, answered);
        let crowded = subject_events(true, answered);
        let kinds: Vec<EventKind> = alone.iter().map(|(kind, _, _)| *kind).collect();
        let mut expected = vec![
            EventKind::CHOICE_TIMEOUT,
            EventKind::PROCESS_DONE,
            EventKind::PROCESS_COMPLETED,
        ];
        if answered {
            expected.insert(0, EventKind::CHOICE_CHOSEN);
        }
        assert_eq!(kinds.len(), expected.len(), "{kinds:?}");
        let mut moved = Vec::new();
        for kind in expected {
            let of = |events: &[(EventKind, u64, Vec<u8>)]| {
                events
                    .iter()
                    .find(|(found, _, _)| *found == kind)
                    .map(|(_, salt, payload)| (*salt, payload.clone()))
                    .unwrap_or_else(|| panic!("no {kind:?}"))
            };
            let (alone, crowded) = (of(&alone), of(&crowded));
            assert_ne!(alone.1, crowded.1, "{kind:?} carries another number");
            if alone.0 != crowded.0 {
                moved.push(kind);
            }
        }
        assert_eq!(moved, [], "answered: {answered}");
    }
}
