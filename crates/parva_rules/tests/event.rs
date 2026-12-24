//! Content events (ADR-009, ADR-016): compilation of definitions and recurring
//! actions, and the runtime running on a real simulation: pulses, chains,
//! choices that are commands, defaults at the deadline, AI choices, recurring
//! actions and typed payloads.

#![allow(missing_docs)]

use std::sync::Arc;

use parva_rules::event::{
    EventBinding, EventConfig, EventErrorKind, EventOptionSpec, EventRuntime, EventSet, EventSpec,
    OccurrenceSpec, RecurringSpec, compile_events, event_age_days, fire_layout,
};
use parva_rules::{
    Cause, ColumnRef, Condition, DataSource, Dropped, EffectSpec, EventTracer, Moment,
    PlannedWrite, Schema, StarterKind, Traced, TriggerSpec, Value, Watch, WriteOp,
};
use parva_sim::{
    Access, ApplyCtx, ChooseOption, CommandSource, DayCalendar, DecideCtx, DenialValue,
    EventHistoryTable, EventKind, Fx, Issuer, PayloadSchema, PendingChoiceTable, RefMapper,
    Reflect, Schedule, Sim, SimBuilder, SystemError, SystemSpec, Table, World,
};

#[derive(Table)]
#[table(name = "realm", id = RealmId, kind = Dynamic)]
pub struct Realm {
    pub stability: Fx,
    pub gold: Fx,
}

#[derive(Table)]
#[table(name = "town", id = TownId, kind = Static)]
pub struct Town {
    pub size: Fx,
}

fn schema() -> Schema {
    Schema::new(&[RealmTable::table_meta(), TownTable::table_meta()])
        .unwrap()
        .with_scope("actor", "realm")
        .unwrap()
        .with_scope("town", "town")
        .unwrap()
}

fn add(target: &str, value: &str) -> EffectSpec {
    EffectSpec::Add {
        target: target.into(),
        value: value.into(),
    }
}

fn chain(id: &str, delay_days: u32) -> EffectSpec {
    EffectSpec::TriggerEvent {
        id: id.into(),
        delay_days,
        scope: None,
    }
}

fn when(source: &str) -> Option<TriggerSpec> {
    Some(TriggerSpec::condition(source))
}

fn compile(events: &[EventSpec]) -> Result<EventSet, EventErrorKind> {
    compile_events(events, &[], &schema()).map_err(|error| *error.kind)
}

// --- compilation ----------------------------------------------------------------------

#[test]
fn definitions_are_checked_together() {
    let ok = EventSpec::new("a", "actor");
    assert!(compile(std::slice::from_ref(&ok)).is_ok());
    assert!(matches!(
        compile(&[ok.clone(), ok.clone()]),
        Err(EventErrorKind::DuplicateId)
    ));
    assert!(matches!(
        compile(&[EventSpec::new("a", "nowhere")]),
        Err(EventErrorKind::UnknownScope(scope)) if scope == "nowhere"
    ));
    // A chain to an event that does not exist.
    let lost = EventSpec {
        immediate: vec![chain("ghost", 1)],
        ..EventSpec::new("a", "actor")
    };
    assert!(matches!(compile(&[lost]), Err(EventErrorKind::UnknownEvent(id)) if id == "ghost"));
    // `had_event` of an event that does not exist.
    let asks = EventSpec {
        trigger: when("had_event(\"ghost\", 10)"),
        ..EventSpec::new("a", "actor")
    };
    assert!(matches!(
        compile(&[asks]),
        Err(EventErrorKind::UnknownEvent(_))
    ));
    // A chain fires for the row the effect gives; the target is scoped to `town`.
    let wrong = EventSpec {
        immediate: vec![chain("b", 1)],
        ..EventSpec::new("a", "actor")
    };
    let town_event = EventSpec {
        triggered_only: true,
        ..EventSpec::new("b", "town")
    };
    assert!(matches!(
        compile(&[wrong, town_event]),
        Err(EventErrorKind::WrongScopeTable {
            expected: "town",
            found: "realm",
            ..
        })
    ));
}

#[test]
fn a_chain_that_loops_without_delay_is_refused_and_one_with_delay_is_not() {
    let looping = |delay| {
        [
            EventSpec {
                immediate: vec![chain("b", 0)],
                triggered_only: true,
                ..EventSpec::new("a", "actor")
            },
            EventSpec {
                immediate: vec![chain("a", delay)],
                triggered_only: true,
                ..EventSpec::new("b", "actor")
            },
        ]
    };
    assert!(matches!(
        compile(&looping(0)),
        Err(EventErrorKind::ZeroDelayLoop(path)) if path == "a -> b -> a"
    ));
    assert!(compile(&looping(1)).is_ok());
}

#[test]
fn occurrence_options_and_periods_are_validated() {
    let drawn_and_chained = EventSpec {
        triggered_only: true,
        occurrence: OccurrenceSpec::Chance("0.5".into()),
        ..EventSpec::new("a", "actor")
    };
    assert!(matches!(
        compile(&[drawn_and_chained]),
        Err(EventErrorKind::Occurrence(_))
    ));
    let option = |id: &str| EventOptionSpec::new(id, vec![]);
    let twice = EventSpec {
        options: vec![option("x"), option("x")],
        ..EventSpec::new("a", "actor")
    };
    assert!(matches!(
        compile(&[twice]),
        Err(EventErrorKind::DuplicateOption(_))
    ));
    let bad_default = EventSpec {
        options: vec![option("x")],
        default_option: Some("y".into()),
        ..EventSpec::new("a", "actor")
    };
    assert!(matches!(
        compile(&[bad_default]),
        Err(EventErrorKind::UnknownDefaultOption(_))
    ));
    let many = EventSpec {
        options: (0..65).map(|n| option(&format!("o{n}"))).collect(),
        ..EventSpec::new("a", "actor")
    };
    assert!(matches!(
        compile(&[many]),
        Err(EventErrorKind::TooManyOptions)
    ));
    let bad_weight = EventSpec {
        options: vec![EventOptionSpec {
            ai_weight: "actor.nothing".into(),
            ..option("x")
        }],
        ..EventSpec::new("a", "actor")
    };
    let error = compile_events(&[bad_weight], &[], &schema()).unwrap_err();
    assert_eq!(error.location, "options[0].ai_weight");
    assert_eq!(error.subject, "a");

    let period = |every_days, offset_days| RecurringSpec {
        id: "r".into(),
        scope: "actor".into(),
        every_days,
        offset_days,
        trigger: None,
        effects: vec![],
    };
    for (every, offset) in [(0, 0), (3, 3)] {
        let error = compile_events(&[], &[period(every, offset)], &schema()).unwrap_err();
        assert!(matches!(*error.kind, EventErrorKind::BadPeriod));
    }
    assert!(compile_events(&[], &[period(3, 2)], &schema()).is_ok());
}

#[test]
fn the_set_knows_the_tables_it_reads_and_writes() {
    let set = compile(&[EventSpec {
        trigger: when("actor.stability < 50"),
        immediate: vec![add("actor.gold", "1")],
        ..EventSpec::new("a", "actor")
    }])
    .unwrap();
    assert_eq!(
        set.read_tables().iter().copied().collect::<Vec<_>>(),
        ["realm"]
    );
    assert_eq!(
        set.write_tables().iter().copied().collect::<Vec<_>>(),
        ["realm"]
    );
    assert_eq!(set.scope_tables(), ["realm"]);
    assert_eq!(set.index_of("a"), Some(0));
}

// --- the game side ---------------------------------------------------------------------

/// The realms and the history, as the rule language reads them.
struct Source<'a> {
    realms: &'a RealmTable,
    history: &'a EventHistoryTable,
    set: &'a EventSet,
    tick: u64,
}

impl DataSource for Source<'_> {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        let row = usize::try_from(row).ok()?;
        if column.table != "realm" {
            return None;
        }
        match column.column {
            "stability" => self
                .realms
                .stability_column()
                .get(row)
                .map(|v| Value::Fx(*v)),
            "gold" => self.realms.gold_column().get(row).map(|v| Value::Fx(*v)),
            _ => None,
        }
    }

    fn moment(&self) -> Moment {
        Moment {
            tick: self.tick,
            ..Moment::default()
        }
    }

    fn event_age(&self, id: &str, table: &'static str, row: u32) -> Option<u64> {
        // The row's current raw id: a recycled slot does not inherit a dead row's history.
        let (generation, live) = self.realms.slot_state(row)?;
        live.then_some(())?;
        let raw = (u64::from(generation) << 32) | u64::from(row);
        event_age_days(self.set, self.history, self.tick, id, table, raw)
    }

    fn rows(&self, table: &'static str, limit: usize) -> Vec<u32> {
        if table != "realm" {
            return Vec::new();
        }
        self.realms.ids().map(RealmId::index).take(limit).collect()
    }
}

fn decide_source<'a>(ctx: &'a DecideCtx<'_>) -> Box<dyn DataSource + 'a> {
    Box::new(Source {
        realms: ctx.table::<RealmTable>().expect("realm is declared"),
        history: ctx
            .table::<EventHistoryTable>()
            .expect("history is declared"),
        set: ctx
            .resource::<EventRuntime>()
            .expect("runtime is declared")
            .set(),
        tick: ctx.tick(),
    })
}

fn apply_source<'a>(ctx: &'a ApplyCtx<'_>) -> Box<dyn DataSource + 'a> {
    Box::new(Source {
        realms: ctx.table::<RealmTable>().expect("realm is declared"),
        history: ctx
            .table::<EventHistoryTable>()
            .expect("history is declared"),
        set: ctx
            .resource::<EventRuntime>()
            .expect("runtime is declared")
            .set(),
        tick: ctx.tick(),
    })
}

fn apply_writes(ctx: &mut ApplyCtx<'_>, writes: &[PlannedWrite]) -> Result<(), SystemError> {
    let realms = ctx.table_mut::<RealmTable>()?;
    for write in writes {
        let Some(id) = realms.ids().find(|id| id.index() == write.row) else {
            continue;
        };
        let value = write.value.fx();
        match write.column.column {
            "gold" => {
                let now = realms.get_gold(id).unwrap_or(Fx::ZERO);
                let next = if write.op == WriteOp::Add {
                    now + value
                } else {
                    value
                };
                realms.set_gold(id, next);
            }
            "stability" => {
                let now = realms.get_stability(id).unwrap_or(Fx::ZERO);
                let next = if write.op == WriteOp::Add {
                    now + value
                } else {
                    value
                };
                realms.set_stability(id, next);
            }
            _ => {}
        }
    }
    Ok(())
}

/// Realm slot `n` is controlled by issuer `n + 1`; even issuers are AI.
fn owner_of(_ctx: &ApplyCtx<'_>, table: &'static str, slot: u32) -> Option<Issuer> {
    (table == "realm").then_some(Issuer(slot + 1))
}

fn is_ai(issuer: Issuer) -> bool {
    issuer.0.is_multiple_of(2)
}

fn binding() -> EventBinding {
    EventBinding {
        decide_source,
        apply_source,
        apply_writes,
        owner_of,
        is_ai,
    }
}

fn config() -> EventConfig {
    EventConfig {
        pulse_days: 1,
        ..EventConfig::default()
    }
}

/// Realm 0 (human, issuer 1): stability 40, realm 1 (AI, issuer 2): stability 70;
/// both with 100 gold.
fn world() -> World {
    let mut realms = RealmTable::new();
    for stability in [40, 70] {
        realms
            .insert(Realm {
                stability: Fx::from_int(stability),
                gold: Fx::from_int(100),
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(realms).unwrap();
    world.insert(TownTable::new()).unwrap();
    world.insert(EventHistoryTable::new()).unwrap();
    world.insert(PendingChoiceTable::new()).unwrap();
    world
}

fn builder(
    events: &[EventSpec],
    recurring: &[RecurringSpec],
    seed: u64,
) -> (SimBuilder, EventRuntime) {
    let set = compile_events(events, recurring, &schema()).unwrap();
    let runtime = EventRuntime::new(set, binding(), config(), [7; 32]).unwrap();
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(seed);
    runtime.install(&mut builder).unwrap();
    (builder, runtime)
}

fn sim(events: &[EventSpec], recurring: &[RecurringSpec]) -> Sim {
    builder(events, recurring, 1).0.build(world()).unwrap()
}

fn realm(sim: &Sim, slot: u32) -> (Fx, Fx) {
    let realms = sim.world().table::<RealmTable>().unwrap();
    let id = realms.ids().find(|id| id.index() == slot).unwrap();
    (
        realms.get_stability(id).unwrap(),
        realms.get_gold(id).unwrap(),
    )
}

fn history(sim: &Sim) -> Vec<(u64, u32, u32)> {
    let table = sim.world().table::<EventHistoryTable>().unwrap();
    let mut rows: Vec<_> = table
        .ids()
        .map(|id| {
            (
                table.get_tick(id).unwrap(),
                table.get_def(id).unwrap(),
                table.get_option(id).unwrap(),
            )
        })
        .collect();
    rows.sort_unstable();
    rows
}

fn keys(sim: &mut Sim) -> Vec<String> {
    sim.drain_notifications()
        .items
        .into_iter()
        .map(|note| note.key)
        .collect()
}

// --- runtime: pulses and chains ---------------------------------------------------------

fn famine_and_relief() -> Vec<EventSpec> {
    vec![
        EventSpec {
            trigger: when("actor.stability < 50"),
            immediate: vec![add("actor.gold", "-10"), chain("relief", 2)],
            once: true,
            ..EventSpec::new("famine", "actor")
        },
        EventSpec {
            immediate: vec![add("actor.gold", "5")],
            triggered_only: true,
            ..EventSpec::new("relief", "actor")
        },
    ]
}

#[test]
fn a_drawn_event_fires_and_chains_a_second_one_days_later() {
    let mut sim = sim(&famine_and_relief(), &[]);
    // Tick 0 draws it, tick 1 fires it.
    sim.run(2).unwrap();
    assert_eq!(realm(&sim, 0).1, Fx::from_int(90));
    assert_eq!(history(&sim), [(1, 0, u32::MAX)]);
    assert_eq!(keys(&mut sim), ["event.fired"]);
    // The chain: two days after tick 1.
    sim.run_until(3).unwrap();
    assert_eq!(realm(&sim, 0).1, Fx::from_int(90));
    sim.run_until(4).unwrap();
    assert_eq!(realm(&sim, 0).1, Fx::from_int(95));
    assert_eq!(history(&sim), [(1, 0, u32::MAX), (3, 1, u32::MAX)]);
    assert_eq!(keys(&mut sim), ["event.fired"]);
    // The other realm's stability is high: nothing for it, and `once` holds the
    // first one back although its trigger still holds.
    sim.run_until(20).unwrap();
    assert_eq!(realm(&sim, 1).1, Fx::from_int(100));
    assert_eq!(history(&sim).len(), 2);
}

#[test]
fn a_cooldown_lets_the_event_fire_again_later() {
    let events = vec![EventSpec {
        trigger: when("actor.stability < 50"),
        immediate: vec![add("actor.gold", "1")],
        cooldown_days: 5,
        ..EventSpec::new("tick", "actor")
    }];
    let mut sim = sim(&events, &[]);
    sim.run_until(12).unwrap();
    // Drawn at tick 0, fires at 1; allowed again at age 5 (tick 6), fires at 7.
    let ticks: Vec<u64> = history(&sim).into_iter().map(|row| row.0).collect();
    assert_eq!(ticks, [1, 7]);
}

#[test]
fn an_event_the_world_no_longer_allows_does_not_fire_when_it_comes_due() {
    // Drawn at tick 0, due at tick 3, but the trigger stops holding on the way:
    // a recurring action raises the stability at tick 1.
    let events = vec![EventSpec {
        trigger: when("actor.stability < 50"),
        immediate: vec![add("actor.gold", "1000")],
        delay_days: 3,
        ..EventSpec::new("late", "actor")
    }];
    let recurring = [RecurringSpec {
        id: "heal".into(),
        scope: "actor".into(),
        every_days: 100,
        offset_days: 1,
        trigger: None,
        effects: vec![add("actor.stability", "30")],
    }];
    let mut sim = sim(&events, &recurring);
    sim.run_until(10).unwrap();
    assert_eq!(realm(&sim, 0).1, Fx::from_int(100));
    assert!(history(&sim).is_empty());
}

#[test]
fn chance_and_mean_time_decide_how_often() {
    let never = EventSpec {
        occurrence: OccurrenceSpec::Chance("0".into()),
        immediate: vec![add("actor.gold", "1")],
        ..EventSpec::new("never", "actor")
    };
    let always = EventSpec {
        occurrence: OccurrenceSpec::MeanDays("0".into()),
        once: true,
        immediate: vec![add("actor.gold", "10")],
        ..EventSpec::new("always", "actor")
    };
    let mut sim = sim(&[never, always], &[]);
    sim.run_until(5).unwrap();
    // `always` fired once for each realm; `never` did not.
    assert_eq!(realm(&sim, 0).1, Fx::from_int(110));
    assert_eq!(realm(&sim, 1).1, Fx::from_int(110));
    assert!(history(&sim).iter().all(|row| row.1 == 1));
}

#[test]
fn the_same_seed_gives_the_same_world_and_a_draw_depends_on_it() {
    let events = vec![EventSpec {
        occurrence: OccurrenceSpec::Chance("0.2".into()),
        immediate: vec![add("actor.gold", "1")],
        ..EventSpec::new("maybe", "actor")
    }];
    let run = |seed| {
        let mut sim = builder(&events, &[], seed).0.build(world()).unwrap();
        sim.run_until(60).unwrap();
        (
            sim.world().hash(),
            sim.world().hash_from_scratch(),
            history(&sim).len(),
        )
    };
    let first = run(1);
    assert_eq!(first, run(1));
    assert_eq!(first.0, first.1);
    assert_ne!(first.2, 0, "a fifth of 120 draws is not zero");
    assert_ne!(first.0, run(2).0);
}

// --- runtime: choices -------------------------------------------------------------------

fn council() -> Vec<EventSpec> {
    vec![EventSpec {
        trigger: when("actor.stability >= 0"),
        once: true,
        options: vec![
            EventOptionSpec {
                ai_weight: "1".into(),
                ..EventOptionSpec::new("tax", vec![add("actor.gold", "100")])
            },
            EventOptionSpec {
                ai_weight: "0".into(),
                ..EventOptionSpec::new("spare", vec![add("actor.stability", "10")])
            },
            EventOptionSpec {
                trigger: when("actor.gold > 1000"),
                ai_weight: "5".into(),
                ..EventOptionSpec::new("vault", vec![add("actor.gold", "1")])
            },
        ],
        default_option: Some("spare".into()),
        choice_timeout_days: Some(5),
        ..EventSpec::new("council", "actor")
    }]
}

fn pending(sim: &Sim) -> Vec<(parva_sim::PendingChoiceId, u32, u64, u64)> {
    let table = sim.world().table::<PendingChoiceTable>().unwrap();
    table
        .ids()
        .map(|id| {
            (
                id,
                table.get_owner(id).unwrap(),
                table.get_options(id).unwrap(),
                table.get_deadline(id).unwrap(),
            )
        })
        .collect()
}

#[test]
fn an_event_with_options_opens_a_choice_the_owner_answers_with_a_command() {
    let mut sim = sim(&council(), &[]);
    sim.run(2).unwrap();
    // Realm 0 belongs to issuer 1 (a human); the vault option is not available.
    let choices = pending(&sim);
    let (id, owner, options, deadline) = choices.iter().copied().find(|c| c.1 == 1).unwrap();
    assert_eq!((owner, options, deadline), (1, 0b011, 6));
    let notes = sim.drain_notifications().items;
    let opened = notes
        .iter()
        .find(|note| note.key == "event.choice")
        .unwrap();
    assert_eq!(
        opened.params[0],
        ("event".to_owned(), DenialValue::Text("council".into()))
    );
    assert_eq!(opened.subjects[0].table, "realm");

    // Nobody else may answer, and not with an option that is not offered.
    assert_eq!(
        sim.can_submit(
            Issuer(3),
            &ChooseOption {
                choice: id,
                option: 1
            }
        )
        .unwrap_err()
        .key,
        "choice.not_owner"
    );
    assert_eq!(
        sim.can_submit(
            Issuer(1),
            &ChooseOption {
                choice: id,
                option: 2
            }
        )
        .unwrap_err()
        .key,
        "choice.option_unavailable"
    );
    sim.submit(
        Issuer(1),
        1,
        ChooseOption {
            choice: id,
            option: 1,
        },
    )
    .unwrap();
    sim.step().unwrap();
    assert_eq!(
        realm(&sim, 0).0,
        Fx::from_int(50),
        "the option's effects ran"
    );
    assert!(pending(&sim).iter().all(|c| c.1 != 1));
    assert!(
        history(&sim).contains(&(1, 0, 1)),
        "the history notes the option"
    );
    assert!(keys(&mut sim).contains(&"event.resolved".to_owned()));
    // The deadline comes and finds nothing to do.
    sim.run_until(10).unwrap();
    assert_eq!(realm(&sim, 0).0, Fx::from_int(50));
}

#[test]
fn an_unanswered_choice_takes_the_default_option_at_the_deadline() {
    let mut sim = sim(&council(), &[]);
    sim.run_until(6).unwrap();
    assert!(pending(&sim).iter().any(|c| c.1 == 1), "still waiting");
    sim.step().unwrap();
    assert!(pending(&sim).iter().all(|c| c.1 != 1));
    assert_eq!(realm(&sim, 0).0, Fx::from_int(50), "the default is `spare`");
    assert!(history(&sim).contains(&(1, 0, 1)));
}

#[test]
fn an_ai_owner_chooses_through_the_internal_lane_by_weight() {
    let mut sim = sim(&council(), &[]);
    sim.run_until(4).unwrap();
    // Realm 1 belongs to issuer 2, an AI: `tax` is the only option with weight.
    assert_eq!(realm(&sim, 1).1, Fx::from_int(200));
    assert!(pending(&sim).iter().all(|c| c.1 != 2));
    let record = sim
        .command_log()
        .sourced()
        .find(|(record, _)| record.issuer == Issuer(2))
        .unwrap();
    assert_eq!(record.0.kind, "engine.choose_option");
    assert!(matches!(record.1, CommandSource::Internal { .. }));
    assert!(history(&sim).contains(&(1, 0, 0)));
}

#[test]
fn a_scope_with_no_owner_takes_the_default_option_at_once() {
    fn nobody(_ctx: &ApplyCtx<'_>, _table: &'static str, _slot: u32) -> Option<Issuer> {
        None
    }
    let set = compile_events(&council(), &[], &schema()).unwrap();
    let runtime = EventRuntime::new(
        set,
        EventBinding {
            owner_of: nobody,
            ..binding()
        },
        config(),
        [1; 32],
    )
    .unwrap();
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    runtime.install(&mut builder).unwrap();
    let mut sim = builder.build(world()).unwrap();
    sim.run(2).unwrap();
    assert!(pending(&sim).is_empty());
    assert_eq!(realm(&sim, 0).0, Fx::from_int(50));
    assert_eq!(realm(&sim, 1).0, Fx::from_int(80));
}

// --- recurring actions and removed rows -------------------------------------------------

#[test]
fn a_recurring_action_runs_on_its_days_for_the_rows_that_pass() {
    let recurring = [RecurringSpec {
        id: "stipend".into(),
        scope: "actor".into(),
        every_days: 3,
        offset_days: 1,
        trigger: when("actor.stability > 50"),
        effects: vec![add("actor.gold", "1")],
    }];
    let mut sim = sim(&[], &recurring);
    // Ticks 1, 4 and 7 of 0..=7.
    sim.run_until(8).unwrap();
    assert_eq!(
        realm(&sim, 0).1,
        Fx::from_int(100),
        "stability 40 fails the trigger"
    );
    assert_eq!(realm(&sim, 1).1, Fx::from_int(103));
}

#[test]
fn an_event_queued_for_a_row_that_is_gone_does_nothing() {
    let (builder, _) = builder(&famine_and_relief(), &[], 1);
    let mut world = world();
    let victim = {
        let realms = world.table_mut::<RealmTable>().unwrap();
        let id = realms.ids().find(|id| id.index() == 0).unwrap();
        realms.remove(id).unwrap();
        // The raw id the event was queued with, generation 0.
        u64::from(id.index())
    };
    let mut payload = parva_sim::CanonWriter::new_vec();
    payload.write_u32(1).write_u64(victim).write_u8(1);
    world.schedule_event(0, 1, EventKind::FIRE, payload.into_inner());
    let mut sim = builder.build(world).unwrap();
    sim.run(2).unwrap();
    assert!(history(&sim).is_empty());
    assert!(sim.world().events().is_empty());
}

// --- typed payloads ---------------------------------------------------------------------

#[test]
fn the_engine_kinds_declare_layouts_a_save_can_follow() {
    let (builder, runtime) = builder(&famine_and_relief(), &[], 1);
    let handlers = builder.event_handlers();
    let tables = runtime.set().scope_tables();
    assert_eq!(
        handlers.payload_schema(EventKind::FIRE),
        &PayloadSchema::Declared(fire_layout("event", tables.clone()))
    );
    for kind in [EventKind::CHOICE_CHOSEN, EventKind::CHOICE_TIMEOUT] {
        assert!(handlers.payload_schema(kind).layout().is_some());
        assert!(
            handlers
                .payload_schema(kind)
                .layout()
                .unwrap()
                .has_references()
        );
    }
    // A queued firing follows the content when the two events swap places.
    struct Swap;
    impl RefMapper for Swap {
        fn content(&mut self, kind: &str, index: u32) -> Result<u32, String> {
            assert_eq!(kind, "event");
            Ok(1 - index)
        }
        fn row(&mut self, table: &str, index: u32) -> Result<u32, String> {
            assert_eq!(table, "realm");
            Ok(index + 1)
        }
    }
    let layout = handlers.payload_schema(EventKind::FIRE).layout().unwrap();
    let mut old = parva_sim::CanonWriter::new_vec();
    old.write_u32(0).write_u64(2 << 32).write_u8(1);
    let (key, new) = layout.remap(0, &old.into_inner(), &mut Swap).unwrap();
    let mut expected = parva_sim::CanonWriter::new_vec();
    expected.write_u32(1).write_u64((2 << 32) | 1).write_u8(1);
    assert_eq!(key, 1);
    assert_eq!(new, expected.into_inner());
    // The game's own kinds stay opaque until the game declares them.
    assert_eq!(
        handlers.payload_schema(EventKind(5)),
        &PayloadSchema::Opaque
    );
}

#[test]
fn the_runtime_is_a_resource_with_the_contents_identity() {
    let (_, runtime) = builder(&famine_and_relief(), &[], 1);
    let fingerprint = parva_sim::Resource::fingerprint(&runtime);
    assert_eq!(fingerprint, [7; 32]);
    let error = EventRuntime::new(
        EventSet::default(),
        binding(),
        EventConfig {
            pulse_days: 0,
            ..EventConfig::default()
        },
        [0; 32],
    );
    assert!(error.is_err());
}

#[test]
fn the_runtime_declares_the_access_it_needs() {
    // A table the runtime forgot to declare is refused by the context and halts
    // the tick, so a long run through every system and handler is the check.
    let mut sim = sim(&famine_and_relief(), &[]);
    sim.run_until(10).unwrap();
    assert!(!sim.is_halted());
}

#[test]
fn a_chain_loop_counts_the_delay_of_the_event_it_starts() {
    let pair = |a_delay, b_delay| {
        [
            EventSpec {
                immediate: vec![chain("b", 0)],
                triggered_only: true,
                delay_days: a_delay,
                ..EventSpec::new("a", "actor")
            },
            EventSpec {
                immediate: vec![chain("a", 0)],
                triggered_only: true,
                delay_days: b_delay,
                ..EventSpec::new("b", "actor")
            },
        ]
    };
    assert!(matches!(
        compile(&pair(0, 0)),
        Err(EventErrorKind::ZeroDelayLoop(_))
    ));
    // Each start waits for the delay of the event it starts: not a zero-delay loop.
    assert!(compile(&pair(5, 5)).is_ok());
    assert!(compile(&pair(0, 5)).is_ok());
}

#[test]
fn a_row_that_took_a_dead_rows_slot_does_not_inherit_its_history() {
    let events = vec![EventSpec {
        immediate: vec![add("actor.gold", "1000")],
        once: true,
        ..EventSpec::new("windfall", "actor")
    }];
    let mut world = world();
    {
        // The first realm got the windfall, then died; a new one took its slot.
        let history = world.table_mut::<EventHistoryTable>().unwrap();
        history
            .insert(parva_sim::EventHistory {
                seq: 0,
                tick: 0,
                def: 0,
                scope: 0,
                option: u32::MAX,
            })
            .unwrap();
        let realms = world.table_mut::<RealmTable>().unwrap();
        let dead = realms.ids().find(|id| id.index() == 0).unwrap();
        realms.remove(dead).unwrap();
        let born = realms
            .insert(Realm {
                stability: Fx::from_int(40),
                gold: Fx::from_int(100),
            })
            .unwrap();
        assert_eq!((born.index(), born.generation()), (0, 1));
    }
    let mut sim = builder(&events, &[], 1).0.build(world).unwrap();
    sim.run_until(3).unwrap();
    // The newcomer gets its own windfall (the history of the dead row is not its
    // own); the other realm too.
    assert_eq!(realm(&sim, 0).1, Fx::from_int(1100));
    assert_eq!(realm(&sim, 1).1, Fx::from_int(1100));
}

#[test]
fn install_declares_the_row_columns_of_the_engine_tables() {
    let (builder, runtime) = builder(&famine_and_relief(), &[], 1);
    let columns = builder.event_handlers().row_columns();
    assert_eq!(columns.len(), 2);
    for column in columns {
        assert_eq!(column.column, "scope");
        assert_eq!(column.content_column, "def");
        assert_eq!(column.content_kind, runtime.config().content_kind);
        assert_eq!(column.scope_tables, runtime.set().scope_tables());
    }
    let tables: Vec<_> = columns.iter().map(|column| column.table).collect();
    assert_eq!(tables, ["event_history", "pending_choice"]);
}

// --- runtime: the budget of chained firings per tick ------------------------------------

/// `seed` is drawn once for the first realm and starts `fork`, which starts
/// itself twice a day later: the queue doubles every day. The compiler of
/// events accepts it (refusing it is the content layer's job).
fn forking_chain() -> Vec<EventSpec> {
    vec![
        EventSpec {
            trigger: when("actor.stability < 50"),
            immediate: vec![chain("fork", 1)],
            once: true,
            ..EventSpec::new("seed", "actor")
        },
        EventSpec {
            immediate: vec![add("actor.gold", "1"), chain("fork", 1), chain("fork", 1)],
            triggered_only: true,
            ..EventSpec::new("fork", "actor")
        },
    ]
}

fn sim_with(events: &[EventSpec], budget: u32, seed: u64) -> Sim {
    let set = compile_events(events, &[], &schema()).unwrap();
    let config = EventConfig {
        chain_fire_budget: budget,
        ..config()
    };
    let runtime = EventRuntime::new(set, binding(), config, [7; 32]).unwrap();
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(seed);
    runtime.install(&mut builder).unwrap();
    builder.build(world()).unwrap()
}

/// Firings recorded at each tick.
fn firings_per_tick(sim: &Sim) -> std::collections::BTreeMap<u64, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for (tick, _, _) in history(sim) {
        *counts.entry(tick).or_insert(0) += 1;
    }
    counts
}

#[test]
fn the_budget_cannot_exceed_what_the_history_ring_can_count() {
    // The firings of a tick are counted in the ring, so a ring of 16 rows caps
    // the budget at 16 however large it is set.
    let set = compile_events(&forking_chain(), &[], &schema()).unwrap();
    let config = EventConfig {
        chain_fire_budget: u32::MAX,
        ..config()
    };
    let runtime = EventRuntime::new(set, binding(), config, [7; 32]).unwrap();
    let mut builder = SimBuilder::new(Arc::new(DayCalendar))
        .seed(1)
        .config(parva_sim::SimConfig {
            event_history_capacity: 16,
            ..parva_sim::SimConfig::default()
        });
    runtime.install(&mut builder).unwrap();
    let mut sim = builder.build(world()).unwrap();
    sim.run(40).unwrap();
    let counts = firings_per_tick(&sim);
    assert!(counts.values().all(|count| *count <= 16), "{counts:?}");
    assert_eq!(counts.values().max().copied(), Some(16));
}

#[test]
fn the_budget_bounds_a_forking_chain_and_tells_the_presentation() {
    let budget = 8;
    let mut sim = sim_with(&forking_chain(), budget, 1);
    sim.run(60).unwrap();
    assert!(!sim.is_halted());
    let counts = firings_per_tick(&sim);
    // Never more than the budget in a tick, and the chain did reach it.
    assert!(
        counts.values().all(|count| *count <= budget as usize),
        "{counts:?}"
    );
    assert_eq!(counts.values().max().copied(), Some(budget as usize));
    // The queue stays small: at most about twice the budget is waiting.
    assert!(sim.world().events().len() <= 2 * budget as usize + 2);
    let notes = keys(&mut sim);
    assert!(notes.iter().any(|key| key == "event.chain_dropped"));
    assert!(notes.iter().any(|key| key == "event.fired"));
}

#[test]
fn what_the_budget_drops_is_decided_by_the_queue_order_and_is_reproducible() {
    let run = || {
        let mut sim = sim_with(&forking_chain(), 8, 1);
        sim.run(40).unwrap();
        (
            sim.world().hash(),
            sim.world().hash_from_scratch(),
            history(&sim),
        )
    };
    let first = run();
    assert_eq!(first, run());
    assert_eq!(first.0, first.1);
}

#[test]
fn a_run_within_the_budget_is_bit_for_bit_what_it_was_without_one() {
    let run = |budget| {
        let mut sim = sim_with(&famine_and_relief(), budget, 1);
        sim.run_until(60).unwrap();
        (sim.world().hash(), history(&sim), keys(&mut sim))
    };
    let default = run(EventConfig::default().chain_fire_budget);
    assert_eq!(default, run(u32::MAX));
    assert_eq!(default, run(2));
    assert!(!default.1.is_empty());
    assert!(default.2.iter().all(|key| key != "event.chain_dropped"));
}

#[test]
fn a_budget_of_zero_drops_chains_but_not_what_the_pulse_draws() {
    let mut sim = sim_with(&famine_and_relief(), 0, 1);
    sim.run_until(20).unwrap();
    // `famine` was drawn and fired; its chained `relief` was dropped.
    assert_eq!(history(&sim), [(1, 0, u32::MAX)]);
    let notes = keys(&mut sim);
    assert!(notes.iter().any(|key| key == "event.fired"));
    assert!(notes.iter().any(|key| key == "event.chain_dropped"));
    assert_eq!(realm(&sim, 0).1, Fx::from_int(90));
}

// --- tracing ------------------------------------------------------------------------------

/// Plays `ticks` ticks with a tracer on the last one that watches `event` for
/// realm 0, and checks that the run is the run without it.
fn traced(events: &[EventSpec], recurring: &[RecurringSpec], ticks: u64, event: &str) -> Traced {
    let mut plain = sim(events, recurring);
    plain.run_until(ticks).unwrap();
    let watch = Watch {
        event: event.into(),
        slot: 0,
    };
    let tracer = Arc::new(EventTracer::new(ticks - 1, Some(watch)));
    let mut sim = sim(events, recurring);
    sim.set_probe(Some(tracer.clone()));
    sim.run_until(ticks).unwrap();
    assert_eq!(sim.hash_log().entries(), plain.hash_log().entries());
    assert_eq!(sim.world().hash(), plain.world().hash());
    tracer.traced()
}

#[test]
fn a_tracer_says_which_recurring_action_asked_for_an_event_or_why_it_did_not() {
    let relief = EventSpec {
        triggered_only: true,
        ..EventSpec::new("relief", "actor")
    };
    let weekly = |trigger: &str| {
        [RecurringSpec {
            id: "aid".into(),
            scope: "actor".into(),
            every_days: 7,
            offset_days: 0,
            trigger: when(trigger),
            effects: vec![
                add("actor.gold", "0"),
                EffectSpec::If {
                    condition: "actor.stability < 50".into(),
                    then: vec![chain("relief", 1)],
                    otherwise: vec![],
                },
            ],
        }]
    };
    let events = std::slice::from_ref(&relief);

    // The action's trigger does not hold: nothing runs, and the tracer says so.
    let held_back = traced(events, &weekly("actor.gold > 1000"), 3, "relief");
    let [run] = held_back.starters.as_slice() else {
        panic!("one starter: {held_back:?}");
    };
    assert_eq!(run.starter.kind, StarterKind::Recurring);
    assert!(!run.started);
    assert!(!run.conditions[0].met(), "{run:?}");
    assert!(held_back.last_firing.is_none());

    // It holds: the way to the event is the trigger, then the `if`.
    let started = traced(events, &weekly("actor.gold > 10"), 3, "relief");
    let [run] = started.starters.as_slice() else {
        panic!("one starter: {started:?}");
    };
    assert!(run.started);
    assert_eq!(run.tick, 0);
    assert!(run.conditions.len() == 2 && run.conditions.iter().all(Condition::met));
    let firing = started.last_firing.expect("relief came due");
    assert_eq!((firing.tick, firing.dropped), (1, None));
    assert!(matches!(&firing.cause, Cause::Chain(Some(by)) if by.starter.id == "aid"));
}

#[test]
fn a_recurring_trigger_is_shown_with_the_values_it_was_decided_on() {
    let relief = EventSpec {
        triggered_only: true,
        ..EventSpec::new("relief", "actor")
    };
    let action = |id: &str, effect: EffectSpec| RecurringSpec {
        id: id.into(),
        scope: "actor".into(),
        every_days: 7,
        offset_days: 0,
        trigger: when("actor.gold > 50"),
        effects: vec![effect],
    };
    // Both decide on 100 gold; the first has spent it when the second applies.
    let recurring = [
        action("a_spend", add("actor.gold", "-80")),
        action("b_ask", chain("relief", 1)),
    ];
    let events = std::slice::from_ref(&relief);
    for ticks in [1, 3] {
        let seen = traced(events, &recurring, ticks, "relief");
        let [run] = seen.starters.as_slice() else {
            panic!("one starter: {seen:?}");
        };
        assert!(run.started);
        let [trigger] = run.conditions.as_slice() else {
            panic!("the trigger alone: {run:?}");
        };
        assert!(trigger.met(), "{run:?}");
        assert_eq!(
            trigger.tree.children[0].value,
            Value::Fx(Fx::from_int(100)),
            "{run:?}"
        );
    }
}

/// Removes the first realm on the second day.
fn raze(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if ctx.tick() == 1 {
        let realms = ctx.table_mut::<RealmTable>()?;
        let first = realms.ids().find(|id| id.index() == 0);
        if let Some(first) = first {
            realms.remove(first);
        }
    }
    Ok(())
}

#[test]
fn a_tracer_says_that_the_row_of_a_queued_event_was_gone() {
    // Drawn at tick 0, due at tick 3, and the realm goes at tick 1.
    let events = [EventSpec {
        trigger: when("actor.stability < 50"),
        delay_days: 3,
        ..EventSpec::new("late", "actor")
    }];
    let watch = Watch {
        event: "late".into(),
        slot: 0,
    };
    let tracer = Arc::new(EventTracer::new(3, Some(watch)));
    let mut builder = builder(&events, &[], 1).0;
    builder
        .add_system(SystemSpec::exclusive(
            "raze",
            Schedule::daily(),
            Access::new().write::<RealmTable>(),
            raze,
        ))
        .unwrap();
    let mut sim = builder.build(world()).unwrap();
    sim.set_probe(Some(tracer.clone()));
    sim.run_until(4).unwrap();
    let seen = tracer.traced();
    let [firing] = seen.firings.as_slice() else {
        panic!("one firing: {seen:?}");
    };
    assert_eq!(firing.dropped, Some(Dropped::RowGone));
    assert_eq!(firing.evaluation, None);
    assert!(matches!(&firing.cause, Cause::Pulse(Some(_))));
}

#[test]
fn a_tracer_says_that_an_event_was_dropped_when_it_came_due() {
    // Drawn at tick 0, due at tick 3; the trigger stops holding on the way.
    let events = [EventSpec {
        trigger: when("actor.stability < 50"),
        delay_days: 3,
        ..EventSpec::new("late", "actor")
    }];
    let recurring = [RecurringSpec {
        id: "heal".into(),
        scope: "actor".into(),
        every_days: 100,
        offset_days: 1,
        trigger: None,
        effects: vec![add("actor.stability", "30")],
    }];
    let seen = traced(&events, &recurring, 4, "late");
    let [firing] = seen.firings.as_slice() else {
        panic!("one firing: {seen:?}");
    };
    assert_eq!(firing.dropped, Some(Dropped::NotAllowed));
    assert!(!firing.evaluation.as_ref().expect("evaluated").holds());
    assert!(matches!(&firing.cause, Cause::Pulse(Some(draw)) if draw.evaluation.holds()));
    let standing = seen.standing.expect("the standing");
    assert!(!standing.evaluation.holds());
}

// --- order shuffling --------------------------------------------------------------------

/// The runtime's systems and handlers declare the events they schedule, so a game
/// that shuffles the order of its systems is not stopped at the first pulse, and the
/// shuffled run reaches the hash the plain one does.
#[test]
fn the_runtime_declares_the_events_it_schedules_so_shuffling_runs_clean() {
    // Pulses draw `famine`, which chains `relief`; `council` opens a choice that
    // times out; a recurring action starts a chain of its own.
    let mut events = famine_and_relief();
    events.extend(council());
    let recurring = [RecurringSpec {
        id: "relief_every_week".into(),
        scope: "actor".into(),
        every_days: 7,
        offset_days: 2,
        trigger: None,
        effects: vec![chain("relief", 1)],
    }];

    let plain_sim = |seed| {
        let mut sim = builder(&events, &recurring, seed).0.build(world()).unwrap();
        sim.run_until(40).unwrap();
        sim
    };
    for seed in [1, 2, 3] {
        let plain = plain_sim(seed);
        assert!(!history(&plain).is_empty(), "events fired");
        for shuffle_seed in 0..8 {
            let mut shuffled = builder(&events, &recurring, seed).0.build(world()).unwrap();
            shuffled.set_shuffle(Some(parva_sim::Shuffle::systems(shuffle_seed)));
            // `TickError::UndeclaredEventAccess` would be the error here.
            shuffled.run_until(40).unwrap();
            assert_eq!(
                shuffled.world().hash(),
                plain.world().hash(),
                "seed {seed}, shuffle {shuffle_seed}"
            );
            assert_eq!(
                shuffled.hash_log().entries(),
                plain.hash_log().entries(),
                "seed {seed}, shuffle {shuffle_seed}"
            );
        }
    }
}
