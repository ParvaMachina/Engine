//! Typed event payloads: the references inside a queued event and inside the
//! `scope` columns of the engine's event tables follow a change of content or of
//! rows by themselves, because the event kinds declared where those references
//! are (`TableRegistry::declare_event_payloads`).

mod common;

use std::collections::BTreeMap;

use parva_save::{
    EventMapContext, Expect, Limits, LoadedSave, ManifestEntry, MigrationOp, MigrationStep,
    SaveError, SaveOptions, SimResume, TableRegistry, encode_snapshot, load_save,
};
use parva_sim::{
    Access, ApplyCtx, Chosen, EVENT_NONE_OPTION, EventHandler, EventHandlers, EventHistory,
    EventHistoryTable, EventKind, FieldKind, PayloadLayout, PendingChoice, PendingChoiceTable,
    RowId, SystemError, Table, World, chosen_layout, decode_chosen, encode_chosen, row_columns,
    timeout_layout,
};

use common::identity;

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Static)]
struct Country {
    key: u32,
}

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
struct Province {
    key: u32,
}

/// A kind whose payload holds no reference.
const NOTE: EventKind = EventKind(21);
/// A kind nobody declared anything about.
const OPAQUE: EventKind = EventKind(9);

/// The content and the rows a game has: a save is written with one `Setup` and
/// loaded into another.
#[derive(Clone, Copy)]
struct Setup {
    countries: [u32; 3],
    provinces: [u32; 3],
    /// The ids of the `event` content kind, in index order.
    events: [&'static str; 2],
}

const OLD: Setup = Setup {
    countries: [1, 2, 3],
    provinces: [10, 20, 30],
    events: ["fire", "flood"],
};
/// Content reordered, rows reordered.
const NEW: Setup = Setup {
    countries: [3, 1, 2],
    provinces: [20, 30, 10],
    events: ["flood", "fire"],
};
const NEW_CONTENT: Setup = Setup {
    events: ["flood", "fire"],
    ..OLD
};
const NEW_ROWS: Setup = Setup {
    countries: NEW.countries,
    provinces: NEW.provinces,
    ..OLD
};

impl Setup {
    fn index_of(&self, event: &str) -> u32 {
        self.events.iter().position(|id| *id == event).unwrap() as u32
    }

    /// The table each event is scoped to, by content index: fire is a country
    /// event, flood a province one.
    fn scope_tables(&self) -> Vec<&'static str> {
        self.events
            .iter()
            .map(|id| if *id == "fire" { "country" } else { "province" })
            .collect()
    }

    fn country(&self, key: u32) -> u32 {
        self.countries.iter().position(|k| *k == key).unwrap() as u32
    }

    fn province(&self, key: u32) -> u32 {
        self.provinces.iter().position(|k| *k == key).unwrap() as u32
    }

    fn reorder(&self) -> MigrationStep {
        let keys = |keys: &[u32]| keys.iter().map(|key| u64::from(*key)).collect();
        MigrationStep {
            from: 1,
            to: 2,
            ops: vec![
                MigrationOp::RemapRows {
                    table: "country".into(),
                    key_column: "key".into(),
                    keys: keys(&self.countries),
                },
                MigrationOp::RemapRows {
                    table: "province".into(),
                    key_column: "key".into(),
                    keys: keys(&self.provinces),
                },
            ],
        }
    }
}

/// A packed raw id: generation in the high half, slot in the low one.
fn raw(slot: u32, generation: u32) -> u64 {
    (u64::from(generation) << 32) | u64::from(slot)
}

fn noop(_: &mut ApplyCtx<'_>, _: &[u8]) -> Result<(), SystemError> {
    Ok(())
}

/// What the game registers: the engine's event kinds with their layouts, a
/// plain kind of its own, and the row columns of the engine tables.
fn handlers(scope_tables: Vec<&'static str>) -> EventHandlers {
    let mut handlers = EventHandlers::new();
    let kinds = [
        (
            EventKind::CHOICE_CHOSEN,
            "chosen",
            chosen_layout("event", scope_tables.clone()),
        ),
        (EventKind::CHOICE_TIMEOUT, "timeout", timeout_layout()),
        (
            NOTE,
            "note",
            PayloadLayout::plain(vec![FieldKind::U32, FieldKind::Fx]),
        ),
    ];
    for (kind, name, layout) in kinds {
        handlers
            .add(EventHandler::new(kind, name, Access::new(), noop).with_payload(layout))
            .unwrap();
    }
    for column in row_columns("event", scope_tables) {
        handlers.declare_row_column(column).unwrap();
    }
    handlers
}

fn bare_registry() -> TableRegistry {
    let mut registry = TableRegistry::new();
    registry
        .register::<CountryTable>()
        .unwrap()
        .register::<ProvinceTable>()
        .unwrap()
        .register::<EventHistoryTable>()
        .unwrap()
        .register::<PendingChoiceTable>()
        .unwrap();
    registry
}

fn registry_with(
    setup: &Setup,
    scope_tables: Vec<&'static str>,
    step: Option<MigrationStep>,
) -> TableRegistry {
    let mut registry = bare_registry();
    registry
        .set_content_ids(
            "event",
            setup.events.iter().map(|id| (*id).to_owned()).collect(),
            BTreeMap::new(),
        )
        .unwrap()
        .declare_event_payloads(&handlers(scope_tables))
        .unwrap();
    if let Some(step) = step {
        registry
            .set_save_schema(2)
            .unwrap()
            .add_migration(step)
            .unwrap();
    }
    registry
}

fn registry(setup: &Setup, step: Option<MigrationStep>) -> TableRegistry {
    registry_with(setup, setup.scope_tables(), step)
}

/// The world a game with `setup` has: rows by key, two firings in the history,
/// one open choice, and a queue holding every kind of event.
fn world_with(setup: &Setup, queue_more: impl FnOnce(&mut World)) -> World {
    world_scoped(setup, true, queue_more)
}

/// [`world_with`]; `scoped: false` leaves the history rows without a scope row.
fn world_scoped(setup: &Setup, scoped: bool, queue_more: impl FnOnce(&mut World)) -> World {
    let (fire, flood) = (setup.index_of("fire"), setup.index_of("flood"));
    let mut countries = CountryTable::new();
    for key in setup.countries {
        countries.insert(Country { key }).unwrap();
    }
    let mut provinces = ProvinceTable::new();
    for key in setup.provinces {
        provinces.insert(Province { key }).unwrap();
    }
    let mut history = EventHistoryTable::new();
    let mut fired = |def, scope, option| {
        let scope = if scoped { scope } else { raw(u32::MAX, 0) };
        history
            .insert(EventHistory {
                seq: 0,
                tick: 5,
                def,
                scope,
                option,
            })
            .unwrap()
    };
    // Generations are kept as they are: 3 here, 0 there.
    let _fire_in_3 = fired(fire, raw(setup.country(3), 3), EVENT_NONE_OPTION);
    let flood_in_10 = fired(flood, raw(setup.province(10), 0), 1);
    let _fire_in_1 = fired(fire, raw(setup.country(1), 0), EVENT_NONE_OPTION);
    let mut pending = PendingChoiceTable::new();
    let open = pending
        .insert(PendingChoice {
            owner: 1,
            def: flood,
            scope: raw(setup.province(20), 0),
            history: flood_in_10,
            options: 0b11,
            deadline: 100,
            default_option: 0,
        })
        .unwrap();
    let mut world = World::new();
    world.insert(countries).unwrap();
    world.insert(provinces).unwrap();
    world.insert(history).unwrap();
    world.insert(pending).unwrap();
    // Two answers due the same tick: the order key is the definition's index,
    // so the order they fire in depends on the content's order.
    let chosen = |def, scope, option| {
        encode_chosen(Chosen {
            def,
            scope,
            history: flood_in_10.to_raw(),
            option,
        })
    };
    world.schedule_event(
        50,
        u64::from(fire),
        EventKind::CHOICE_CHOSEN,
        chosen(fire, raw(setup.country(2), 0), 0),
    );
    world.schedule_event(
        50,
        u64::from(flood),
        EventKind::CHOICE_CHOSEN,
        chosen(flood, raw(setup.province(30), 0), 1),
    );
    world.schedule_event(
        60,
        open.to_raw(),
        EventKind::CHOICE_TIMEOUT,
        open.to_raw().to_le_bytes().to_vec(),
    );
    let mut note = 7u32.to_le_bytes().to_vec();
    note.extend_from_slice(&5i64.to_le_bytes());
    world.schedule_event(70, 3, NOTE, note);
    queue_more(&mut world);
    world
}

fn world(setup: &Setup) -> World {
    world_with(setup, |_| {})
}

fn save(world: &World, registry: &TableRegistry) -> Vec<u8> {
    encode_snapshot(
        &world.snapshot(),
        &SimResume::default(),
        &identity(),
        registry,
        &SaveOptions::default(),
    )
    .unwrap()
}

fn load(bytes: Vec<u8>, registry: &TableRegistry) -> Result<LoadedSave, SaveError> {
    load_save(bytes, registry, &Expect::default(), &Limits::default())
}

/// The loaded world is the one a game with `setup` would have built itself.
fn assert_is_native(loaded: &LoadedSave, setup: &Setup) {
    let native = world(setup);
    assert!(
        loaded.world.canonical_bytes() == native.canonical_bytes(),
        "the loaded world differs from the native one"
    );
    assert_eq!(loaded.world.hash(), native.hash());
}

#[test]
fn typed_payloads_and_scope_columns_follow_reordered_content_and_rows() {
    let bytes = save(&world(&OLD), &registry(&OLD, None));
    let new = registry(&NEW, Some(NEW.reorder()));
    let loaded = load(bytes, &new).unwrap();

    // Table rows, scope columns (both tables), queued payloads and order keys
    // all point at what they pointed at, in the new numbering.
    assert_is_native(&loaded, &NEW);

    // Flood (now index 0) fires before fire (index 1): the order key is the
    // content index, and the queue came back in firing order.
    let defs: Vec<u32> = loaded
        .world
        .events()
        .iter()
        .filter(|event| event.kind == EventKind::CHOICE_CHOSEN)
        .map(|event| decode_chosen(event.payload).unwrap().def)
        .collect();
    assert_eq!(defs, [0, 1]);

    let report = loaded.migration.as_ref().unwrap();
    assert!(report.manifest.contains(&ManifestEntry::EventsMapped {
        kind: EventKind::CHOICE_CHOSEN.0,
        count: 2
    }));
    for table in ["event_history", "pending_choice"] {
        assert!(
            report.manifest.contains(&ManifestEntry::ColumnMapped {
                table: table.into(),
                column: "scope".into()
            }),
            "{table}.scope"
        );
    }
    assert!(
        report.unlisted_changes().is_empty(),
        "{:?}",
        report.unlisted_changes()
    );
}

#[test]
fn a_content_reorder_alone_rewrites_the_events_and_scope_columns() {
    let bytes = save(&world(&OLD), &registry(&OLD, None));
    // No step and no moved row: only the content ids changed (and the scope
    // tables, which follow the content, are looked up by the new index).
    let loaded = load(bytes, &registry(&NEW_CONTENT, None)).unwrap();
    assert_is_native(&loaded, &NEW_CONTENT);
}

#[test]
fn moved_rows_alone_rewrite_the_events_and_scope_columns() {
    let bytes = save(&world(&OLD), &registry(&OLD, None));
    let loaded = load(bytes, &registry(&NEW_ROWS, Some(NEW_ROWS.reorder()))).unwrap();
    assert_is_native(&loaded, &NEW_ROWS);
}

#[test]
fn the_columns_read_back_with_the_new_definition_and_the_old_scope_rows() {
    // The first test covers the order of the two rewrites: country and
    // province rows move differently there, so a scope looked up with an
    // already-mapped definition would land on the other table's mapping.
    let bytes = save(&world(&OLD), &registry(&OLD, None));
    let loaded = load(bytes, &registry(&NEW_CONTENT, None)).unwrap();
    let table = loaded.world.table::<EventHistoryTable>().unwrap();
    let scopes: Vec<(u32, u64)> = table
        .ids()
        .map(|id| (table.get_def(id).unwrap(), table.get_scope(id).unwrap()))
        .collect();
    // fire is index 1 now, flood 0; rows did not move.
    assert_eq!(
        scopes,
        [(1, raw(2, 3)), (0, raw(0, 0)), (1, raw(0, 0))],
        "def and scope after the load"
    );
}

#[test]
fn a_kind_that_declared_nothing_still_refuses_a_load_that_moved_content() {
    let opaque = world_with(&OLD, |world| {
        world.schedule_event(80, 0, OPAQUE, vec![1, 2, 3]);
    });
    let bytes = save(&opaque, &registry(&OLD, None));
    for new in [
        registry(&NEW, Some(NEW.reorder())),
        registry(&NEW_CONTENT, None),
        registry(&NEW_ROWS, Some(NEW_ROWS.reorder())),
    ] {
        let error = load(bytes.clone(), &new).unwrap_err();
        assert!(
            matches!(&error, SaveError::MigrationFailed { step, reason }
                if step == "events" && reason.contains("kind 9") && reason.contains("declare_event_payloads")),
            "{error}"
        );
    }

    // The engine's own internal commands are opaque too.
    let internal = world_with(&OLD, |world| {
        world.schedule_event(80, 0, EventKind::INTERNAL_COMMAND, vec![0; 8]);
    });
    let bytes = save(&internal, &registry(&OLD, None));
    let error = load(bytes, &registry(&NEW_CONTENT, None)).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, .. } if step == "events"),
        "{error}"
    );
}

#[test]
fn a_save_that_needs_no_remapping_is_not_refused_for_an_opaque_event() {
    let opaque = world_with(&OLD, |world| {
        world.schedule_event(80, 0, OPAQUE, vec![1, 2, 3]);
    });
    let bytes = save(&opaque, &registry(&OLD, None));

    // Same content, same rows: restored as it is.
    let loaded = load(bytes.clone(), &registry(&OLD, None)).unwrap();
    assert!(loaded.migration.is_none());
    assert_eq!(loaded.world.hash(), opaque.hash());

    // A schema step that moves nothing: migrated, still not refused.
    let step = MigrationStep {
        from: 1,
        to: 2,
        ops: vec![],
    };
    let loaded = load(bytes, &registry(&OLD, Some(step))).unwrap();
    assert!(loaded.migration.is_some());
    assert_eq!(loaded.world.events().iter().count(), 5);
}

#[test]
fn a_map_events_step_still_wins_over_the_declared_layout() {
    let bytes = save(&world(&OLD), &registry(&OLD, None));
    let mut step = NEW_ROWS.reorder();
    step.ops.push(MigrationOp::MapEvents {
        kind: EventKind::CHOICE_CHOSEN.0,
        f: |event, _: &EventMapContext<'_>| Ok(event),
    });
    let loaded = load(bytes, &registry(&NEW_ROWS, Some(step))).unwrap();
    // The step left the answers as they were: the layout did not touch them.
    let scopes: Vec<u64> = loaded
        .world
        .events()
        .iter()
        .filter(|event| event.kind == EventKind::CHOICE_CHOSEN)
        .map(|event| decode_chosen(event.payload).unwrap().scope)
        .collect();
    assert_eq!(scopes, [raw(OLD.country(2), 0), raw(OLD.province(30), 0)]);
}

/// A world whose only trace of the events is the queue: no history, no choice.
/// `chosen` is the payload of one answer of the fire event.
fn queue_only(setup: &Setup, chosen: impl FnOnce(Vec<u8>) -> Vec<u8>) -> World {
    let fire = setup.index_of("fire");
    let mut countries = CountryTable::new();
    for key in setup.countries {
        countries.insert(Country { key }).unwrap();
    }
    let mut provinces = ProvinceTable::new();
    for key in setup.provinces {
        provinces.insert(Province { key }).unwrap();
    }
    let mut world = World::new();
    world.insert(countries).unwrap();
    world.insert(provinces).unwrap();
    world.insert(EventHistoryTable::new()).unwrap();
    world.insert(PendingChoiceTable::new()).unwrap();
    let payload = encode_chosen(Chosen {
        def: fire,
        scope: raw(setup.country(2), 0),
        history: u64::from(u32::MAX),
        option: 0,
    });
    world.schedule_event(
        50,
        u64::from(fire),
        EventKind::CHOICE_CHOSEN,
        chosen(payload),
    );
    world
}

#[test]
fn a_live_history_row_whose_content_is_gone_is_a_missing_content_id() {
    let bytes = save(&world(&OLD), &registry(&OLD, None));
    let gone = Setup {
        events: ["flood", "storm"],
        ..OLD
    };
    let error = load(
        bytes,
        &registry_with(&gone, vec!["province", "province"], None),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MissingContentId { kind, id } if kind == "event" && id == "fire"),
        "{error}"
    );
}

#[test]
fn a_row_without_a_scope_gets_the_same_refusal() {
    // The fire firing has no scope row: the row column has nothing to rewrite,
    // yet its definition is gone all the same.
    let world = world_scoped(&OLD, false, |_| {});
    let bytes = save(&world, &registry(&OLD, None));
    let gone = Setup {
        events: ["flood", "storm"],
        ..OLD
    };
    let error = load(
        bytes,
        &registry_with(&gone, vec!["province", "province"], None),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MissingContentId { kind, id } if kind == "event" && id == "fire"),
        "{error}"
    );
}

#[test]
fn a_queued_payload_that_names_content_the_new_content_lacks_is_refused() {
    // Only the queue refers to `fire`: the tables do not get in the way.
    let bytes = save(&queue_only(&OLD, |p| p), &registry(&OLD, None));
    let gone = Setup {
        events: ["flood", "storm"],
        ..OLD
    };
    let error = load(
        bytes,
        &registry_with(&gone, vec!["province", "province"], None),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "events" && reason.contains("kind 4294967292") && reason.contains("`fire`")),
        "{error}"
    );
}

#[test]
fn a_queued_payload_that_does_not_follow_its_layout_is_refused_not_passed() {
    for broken in [
        (|mut p: Vec<u8>| {
            p.pop();
            p
        }) as fn(Vec<u8>) -> Vec<u8>,
        |mut p| {
            p.push(0);
            p
        },
        |_| Vec::new(),
    ] {
        let bytes = save(&queue_only(&OLD, broken), &registry(&OLD, None));
        let error = load(bytes, &registry(&NEW_CONTENT, None)).unwrap_err();
        assert!(
            matches!(&error, SaveError::MigrationFailed { step, reason }
                if step == "events" && reason.contains("does not follow its layout")),
            "{error}"
        );
    }
}

#[test]
fn the_internal_command_kind_cannot_be_declared_plain() {
    let internal = world_with(&OLD, |world| {
        world.schedule_event(80, 0, EventKind::INTERNAL_COMMAND, vec![0; 8]);
    });
    let mut old = registry(&OLD, None);
    old.declare_plain_events(&[EventKind::INTERNAL_COMMAND.0]);
    let bytes = save(&internal, &old);
    let mut new = registry(&NEW_CONTENT, None);
    new.declare_plain_events(&[EventKind::INTERNAL_COMMAND.0]);
    let error = load(bytes.clone(), &new).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "events" && reason.contains("kind 4294967295")),
        "{error}"
    );
    // A step that rewrites it by hand is the one way through.
    let mut step = NEW_ROWS.reorder();
    step.ops.push(MigrationOp::MapEvents {
        kind: EventKind::INTERNAL_COMMAND.0,
        f: |event, _: &EventMapContext<'_>| Ok(event),
    });
    let mut new = registry(&NEW_ROWS, Some(step));
    new.declare_plain_events(&[EventKind::INTERNAL_COMMAND.0]);
    assert!(load(bytes, &new).is_ok());
}

#[test]
fn a_scope_table_the_game_does_not_have_is_an_error_not_a_pass() {
    let bytes = save(&world(&OLD), &registry(&OLD, None));
    // A typo in the declared scope table of the fire event.
    let new = registry_with(&NEW_CONTENT, vec!["province", "nation"], None);
    let error = load(bytes, &new).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { reason, .. }
            if reason.contains("`nation`") && reason.contains("not a table of the game")),
        "{error}"
    );
}

#[test]
fn declaring_event_payloads_checks_what_it_declares() {
    let handlers = handlers(OLD.scope_tables());

    // A row column of a table the game did not register.
    let mut registry = TableRegistry::new();
    registry.register::<CountryTable>().unwrap();
    let error = registry.declare_event_payloads(&handlers).unwrap_err();
    assert!(
        matches!(&error, SaveError::Registry(reason) if reason.contains("event_history")),
        "{error}"
    );

    // A kind already declared plain whose layout holds references.
    let mut registry = bare_registry();
    registry.declare_plain_events(&[EventKind::CHOICE_CHOSEN.0]);
    let error = registry.declare_event_payloads(&handlers).unwrap_err();
    assert!(
        matches!(&error, SaveError::Registry(reason) if reason.contains("declared plain")),
        "{error}"
    );

    // A `def` column already declared as another content kind.
    let mut registry = bare_registry();
    registry
        .declare_content_ref("event_history", "def", "other")
        .unwrap();
    let error = registry.declare_event_payloads(&handlers).unwrap_err();
    assert!(
        matches!(&error, SaveError::Registry(reason) if reason.contains("`other`")),
        "{error}"
    );

    // Declaring twice (or after declaring the `def` columns by hand) is fine.
    let mut registry = bare_registry();
    registry
        .declare_content_ref("event_history", "def", "event")
        .unwrap();
    registry.declare_event_payloads(&handlers).unwrap();
    registry.declare_event_payloads(&handlers).unwrap();
}
