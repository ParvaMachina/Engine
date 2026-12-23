//! Typed event payloads: the references inside a queued event and inside the
//! `scope` columns of the engine's event tables follow a change of content or of
//! rows by themselves, because the event kinds declared where those references
//! are (`TableRegistry::declare_event_payloads`).

mod common;

use std::collections::BTreeMap;

use parva_save::{
    EventMapContext, Expect, Limits, LoadedSave, ManifestEntry, MigrationOp, MigrationStep,
    SaveError, SaveOptions, SimResume, TableRegistry, dump_json, encode_snapshot, load_save,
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
        .set_option_ids("event", vec![vec!["yes".into(), "no".into()]; 2])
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
        matches!(&error, SaveError::MissingContentId { kind, id } if kind == "event" && id == "fire"),
        "{error}"
    );
}

#[test]
fn an_inspection_reads_a_save_with_scope_tables_and_typed_events_as_written() {
    let original = world(&OLD);
    let bytes = save(&original, &registry(&OLD, None));
    let loaded = load(bytes, &bare_registry().for_inspection()).unwrap();
    assert!(loaded.migration.is_none());
    assert_eq!(loaded.world.hash(), original.hash());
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
    // A typo in the declared scope table of the fire event, in the save too: the
    // scope did not change, the table is simply not one of the game's.
    let typo = |setup: &Setup| {
        let tables = setup
            .events
            .iter()
            .map(|id| if *id == "fire" { "nation" } else { "province" })
            .collect();
        registry_with(setup, tables, None)
    };
    // The content is reordered, so the references are looked up in it.
    let bytes = save(&world(&OLD), &typo(&OLD));
    let error = load(bytes, &typo(&NEW_CONTENT)).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { reason, .. }
            if reason.contains("`nation`") && reason.contains("not a table of the game")),
        "{error}"
    );
}

// --- the table an event is scoped to ---------------------------------------------------

/// `OLD`'s events, but `fire` is a province event now (index 0 is `flood`: a
/// province event as before).
fn fire_scoped_to_provinces(setup: &Setup) -> Vec<&'static str> {
    setup.events.iter().map(|_| "province").collect()
}

#[test]
fn a_definition_moved_to_another_scope_table_refuses_the_load_with_its_id() {
    let bytes = save(&world(&OLD), &registry(&OLD, None));
    // Same rows, same ids, same order: only the table `fire` is scoped to differs.
    let moved = registry_with(&OLD, fire_scoped_to_provinces(&OLD), None);
    let error = load(bytes.clone(), &moved).unwrap_err();
    assert!(
        matches!(&error, SaveError::ScopeTableChanged { kind, id, saved, current, label }
            if kind == "event" && id == "fire" && saved == "country" && current == "province"
                && label.starts_with("column ")),
        "{error}"
    );

    // Reordered content does not move a scope: `fire` is still a country event
    // at its new index, so nothing is refused (and the references follow).
    assert!(load(bytes.clone(), &registry(&NEW_CONTENT, None)).is_ok());

    // The same refusal when the content moved at the same time: the id is what
    // is compared, not its index.
    let both = registry_with(&NEW_CONTENT, fire_scoped_to_provinces(&NEW_CONTENT), None);
    let error = load(bytes, &both).unwrap_err();
    assert!(
        matches!(&error, SaveError::ScopeTableChanged { id, .. } if id == "fire"),
        "{error}"
    );
}

#[test]
fn a_save_that_never_scoped_the_event_to_a_table_has_nothing_to_compare() {
    // Written by a game that declared no scope tables (no section in the file).
    let mut older = bare_registry();
    older
        .declare_content_ref("event_history", "def", "event")
        .unwrap()
        .declare_content_ref("pending_choice", "def", "event")
        .unwrap()
        .set_content_ids(
            "event",
            OLD.events.iter().map(|id| (*id).to_owned()).collect(),
            BTreeMap::new(),
        )
        .unwrap()
        .set_option_ids("event", vec![vec!["yes".into(), "no".into()]; 2])
        .unwrap();
    let bytes = save(&world_scoped(&OLD, false, |_| {}), &older);
    assert!(
        read_names(&bytes)
            .iter()
            .all(|name| !name.starts_with("scope_tables/")),
        "the older game wrote no scope sections"
    );
    // The game declares scope tables now, and moved fire to provinces: nothing says
    // what the save had, so it is read the way the game declares.
    let moved = registry_with(&OLD, fire_scoped_to_provinces(&OLD), None);
    assert!(load(bytes, &moved).is_ok());
}

/// The names of the sections of a save.
fn read_names(bytes: &[u8]) -> Vec<String> {
    dump_json(bytes.to_vec(), &Limits::default()).unwrap()["header"]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|section| section["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_step_that_dealt_with_the_references_accepts_the_change_for_the_ids_it_names() {
    let bytes = save(&world_scoped(&OLD, false, |_| {}), &registry(&OLD, None));
    let accept = |kind: &str, ids: &[&str]| MigrationStep {
        from: 1,
        to: 2,
        ops: vec![MigrationOp::AcceptScopeChange {
            kind: kind.into(),
            ids: ids.iter().map(|id| (*id).to_owned()).collect(),
        }],
    };
    let moved = |step| registry_with(&OLD, fire_scoped_to_provinces(&OLD), Some(step));

    // Naming `fire` lets the load through, as a migration.
    let loaded = load(bytes.clone(), &moved(accept("event", &["fire"]))).unwrap();
    assert_eq!(loaded.migration.as_ref().unwrap().to_schema, 2);

    // Naming the wrong id does not: `flood` did not move, `fire` did.
    let error = load(bytes.clone(), &moved(accept("event", &["flood"]))).unwrap_err();
    assert!(
        matches!(&error, SaveError::ScopeTableChanged { id, .. } if id == "fire"),
        "{error}"
    );

    // A kind the game does not declare, and an id the save does not have, are
    // mistakes of the step, not something to wave through.
    for step in [accept("ghost", &["fire"]), accept("event", &["storm"])] {
        let error = load(bytes.clone(), &moved(step)).unwrap_err();
        assert!(
            matches!(&error, SaveError::MigrationFailed { reason, .. }
                if reason.contains("AcceptScopeChange")),
            "{error}"
        );
    }
}

#[test]
fn the_dump_shows_the_scope_tables_a_save_was_written_with() {
    let bytes = save(&world(&OLD), &registry(&OLD, None));
    let dump = dump_json(bytes, &Limits::default()).unwrap();
    let columns = dump["scope_tables"]["event"].as_array().unwrap();
    let labels: Vec<&str> = columns
        .iter()
        .map(|column| column["label"].as_str().unwrap())
        .collect();
    assert!(labels.contains(&"column event_history.scope"), "{labels:?}");
    assert!(
        labels.contains(&"column pending_choice.scope"),
        "{labels:?}"
    );
    for column in columns {
        assert_eq!(column["tables"], serde_json::json!(["country", "province"]));
    }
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

// --- a damaged scope section -------------------------------------------------------------

/// Re-encodes a save with one section replaced.
fn with_section(bytes: &[u8], name: &str, raw: Vec<u8>) -> Vec<u8> {
    use parva_save::{Codec, Container, ContainerKind, Section, encode_container};
    let limits = Limits::default();
    let container = Container::parse(bytes.to_vec(), ContainerKind::Save, &limits).unwrap();
    let header = container.header().clone();
    let sections = header
        .sections
        .iter()
        .map(|entry| {
            let payload = if entry.name == name {
                raw.clone()
            } else {
                container.reader().bytes(&entry.name, u64::MAX).unwrap()
            };
            Section::new(entry.name.clone(), Codec::Zstd, payload)
        })
        .collect();
    encode_container(header, sections, &limits).unwrap()
}

#[derive(serde::Serialize)]
struct ForgedScope {
    label: String,
    tables: Vec<String>,
}

#[test]
fn a_forged_scope_section_is_refused_never_trusted() {
    let bytes = save(&world(&OLD), &registry(&OLD, None));
    let tables = vec!["country".to_owned(), "province".to_owned()];
    let twice = postcard::to_allocvec(&vec![
        ForgedScope {
            label: "column event_history.scope".into(),
            tables: tables.clone(),
        },
        ForgedScope {
            label: "column event_history.scope".into(),
            tables,
        },
    ])
    .unwrap();
    for (raw, wanted) in [(vec![0xFF; 3], ""), (twice, "twice")] {
        let forged = with_section(&bytes, "scope_tables/event", raw);
        let error = load(forged, &registry(&OLD, None)).unwrap_err();
        assert!(
            matches!(&error, SaveError::MalformedSection { section, reason }
                if section == "scope_tables/event" && reason.contains(wanted)),
            "{error}"
        );
    }
}

#[test]
fn a_scope_section_of_a_kind_the_game_does_not_declare_is_unknown_on_every_path() {
    let bytes = save(&world(&OLD), &registry(&OLD, None));
    let tables = vec!["country".to_owned()];
    let extra = postcard::to_allocvec(&vec![ForgedScope {
        label: "column event_history.scope".into(),
        tables,
    }])
    .unwrap();
    let forged = with_extra_section(&bytes, "scope_tables/foo", extra);
    // Without a migration, and with one that reads the raw document.
    for registry in [
        registry(&OLD, None),
        registry(&OLD, Some(NEW_ROWS.reorder())),
    ] {
        let error = load(forged.clone(), &registry).unwrap_err();
        assert!(
            matches!(&error, SaveError::UnknownSection(name) if name == "scope_tables/foo"),
            "{error}"
        );
    }
}

/// Re-encodes a save with one more section.
fn with_extra_section(bytes: &[u8], name: &str, raw: Vec<u8>) -> Vec<u8> {
    use parva_save::{Codec, Container, ContainerKind, Section, encode_container};
    let limits = Limits::default();
    let container = Container::parse(bytes.to_vec(), ContainerKind::Save, &limits).unwrap();
    let mut header = container.header().clone();
    let mut sections: Vec<Section> = header
        .sections
        .iter()
        .map(|entry| {
            let payload = container.reader().bytes(&entry.name, u64::MAX).unwrap();
            Section::new(entry.name.clone(), Codec::Zstd, payload)
        })
        .collect();
    sections.push(Section::new(name, Codec::Zstd, raw));
    header.sections.clear();
    encode_container(header, sections, &limits).unwrap()
}

#[test]
fn other_content_needs_a_scope_table_for_every_declaration_and_id() {
    use parva_save::{Container, ContainerKind};
    const SECTION: &str = "scope_tables/event";
    let game = || registry(&OLD, None);
    let load_expecting = |bytes: Vec<u8>, content: [u8; 32]| {
        let expect = Expect {
            content_fingerprint: Some(content),
            ..Expect::default()
        };
        load_save(bytes, &game(), &expect, &Limits::default())
    };
    let bytes = save(&world(&OLD), &game());
    load_expecting(bytes.clone(), [8; 32]).unwrap();

    // `(label, tables by content index)`, as the section holds them.
    let container =
        Container::parse(bytes.clone(), ContainerKind::Save, &Limits::default()).unwrap();
    let section = container.reader().bytes(SECTION, u64::MAX).unwrap();
    let columns: Vec<(String, Vec<String>)> = postcard::from_bytes(&section).unwrap();
    assert!(columns.len() > 1);

    let none = Vec::new();
    let one_less = columns[1..].to_vec();
    let mut short = columns.clone();
    short[0].1.pop();
    let empty = columns
        .iter()
        .map(|(label, _)| (label.clone(), Vec::new()))
        .collect();
    for damaged in [none, one_less, short, empty] {
        let damaged: Vec<(String, Vec<String>)> = damaged;
        let forged = with_section(&bytes, SECTION, postcard::to_allocvec(&damaged).unwrap());
        // With the content it was made with there is nothing to compare.
        load_expecting(forged.clone(), [7; 32]).unwrap();
        let error = load_expecting(forged, [8; 32]).unwrap_err();
        assert!(matches!(error, SaveError::ContentMismatch), "{error}");
    }
}
