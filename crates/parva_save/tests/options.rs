//! Event options are stored by their position in the event's option list
//! (`event_history.option`, `pending_choice.options` and `.default_option`, the
//! queued answer): a save carries the option ids, a load follows each option by
//! id, and whatever cannot be followed is refused, except in the history, which
//! only records the past. An option past its definition's list is neither
//! written nor loaded.

mod common;

use std::collections::BTreeMap;

use parva_save::{
    Codec, Container, ContainerKind, EventMapContext, Expect, Limits, LoadedSave, ManifestEntry,
    MigrationOp, MigrationStep, SaveError, SaveOptions, SavedEvent, Section, SimResume,
    TableRegistry, encode_container, encode_snapshot, load_save,
};
use parva_sim::{
    Access, ApplyCtx, Chosen, EVENT_NONE_OPTION, EventHandler, EventHandlers, EventHistory,
    EventHistoryTable, EventKind, PendingChoice, PendingChoiceTable, RowId, SystemError, Table,
    World, chosen_layout, decode_chosen, encode_chosen, row_columns,
};

use common::identity;

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Static)]
struct Country {
    key: u32,
}

/// The events of a content, each with its option ids, in index order.
type Events = &'static [(&'static str, &'static [&'static str])];

const OLD: Events = &[("fire", &["a", "b", "c"]), ("flood", &["x", "y"])];
const SECTION: &str = "option_ids/event";

fn owned(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn noop(_: &mut ApplyCtx<'_>, _: &[u8]) -> Result<(), SystemError> {
    Ok(())
}

/// The registry of a game with `events`; `options: false` gives no option ids.
fn registry(events: Events, options: bool) -> TableRegistry {
    let scope_tables = vec!["country"; events.len()];
    let mut handlers = EventHandlers::new();
    handlers
        .add(
            EventHandler::new(EventKind::CHOICE_CHOSEN, "chosen", Access::new(), noop)
                .with_payload(chosen_layout("event", scope_tables.clone())),
        )
        .unwrap();
    for column in row_columns("event", scope_tables) {
        handlers.declare_row_column(column).unwrap();
    }
    let ids: Vec<&str> = events.iter().map(|(id, _)| *id).collect();
    let mut registry = TableRegistry::new();
    registry
        .register::<CountryTable>()
        .unwrap()
        .register::<EventHistoryTable>()
        .unwrap()
        .register::<PendingChoiceTable>()
        .unwrap()
        .set_content_ids("event", owned(&ids), BTreeMap::new())
        .unwrap()
        .declare_event_payloads(&handlers)
        .unwrap();
    if options {
        let lists = events.iter().map(|(_, list)| owned(list)).collect();
        registry.set_option_ids("event", lists).unwrap();
    }
    registry
}

fn raw(slot: u32, generation: u32) -> u64 {
    (u64::from(generation) << 32) | u64::from(slot)
}

/// A world of [`OLD`]: `flood` was answered with `y`, a choice of `fire` is open
/// (`a` and `c` available, `c` the default), and an answer `x` is queued.
/// `choices: false` has the two firings only, with no option anywhere.
fn world(choices: bool) -> World {
    let mut countries = CountryTable::new();
    countries.insert(Country { key: 1 }).unwrap();
    let mut history = EventHistoryTable::new();
    let mut fired = |def, option| {
        history
            .insert(EventHistory {
                seq: 0,
                tick: 0,
                def,
                scope: raw(0, 0),
                option,
            })
            .unwrap()
    };
    let open = fired(0, EVENT_NONE_OPTION);
    let answered = fired(1, if choices { 1 } else { EVENT_NONE_OPTION });
    let mut pending = PendingChoiceTable::new();
    if choices {
        pending
            .insert(PendingChoice {
                owner: 1,
                def: 0,
                scope: raw(0, 0),
                history: open,
                options: 0b101,
                deadline: 100,
                default_option: 2,
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(countries).unwrap();
    world.insert(history).unwrap();
    world.insert(pending).unwrap();
    if choices {
        let answer = encode_chosen(Chosen {
            def: 1,
            scope: raw(0, 0),
            history: answered.to_raw(),
            option: 0,
        });
        world.schedule_event(50, 1, EventKind::CHOICE_CHOSEN, answer);
    }
    world
}

fn encode(world: &World, registry: &TableRegistry) -> Result<Vec<u8>, SaveError> {
    encode_snapshot(
        &world.snapshot(),
        &SimResume::default(),
        &identity(),
        registry,
        &SaveOptions::default(),
    )
}

fn save() -> Vec<u8> {
    encode(&world(true), &registry(OLD, true)).unwrap()
}

/// Loads expecting `content` (the save was made with `[7; 32]`).
fn load(bytes: Vec<u8>, events: Events, content: [u8; 32]) -> Result<LoadedSave, SaveError> {
    let expect = Expect {
        content_fingerprint: Some(content),
        ..Expect::default()
    };
    load_save(bytes, &registry(events, true), &expect, &Limits::default())
}

const SAME: [u8; 32] = [7; 32];
const OTHER: [u8; 32] = [8; 32];

/// The option ids the loaded world refers to: the history rows that have one,
/// the open choice (available ids, default) and the queued answer.
fn referred(loaded: &LoadedSave, events: Events) -> (Vec<String>, Vec<String>, String) {
    let name = |def: u32, option: u32| {
        let (event, list) = events[def as usize];
        format!("{event}/{}", list[option as usize])
    };
    let history = loaded.world.table::<EventHistoryTable>().unwrap();
    let chosen = history
        .ids()
        .filter_map(|id| {
            let option = history.get_option(id).unwrap();
            (option != EVENT_NONE_OPTION).then(|| name(history.get_def(id).unwrap(), option))
        })
        .collect();
    let pending = loaded.world.table::<PendingChoiceTable>().unwrap();
    let mut open = Vec::new();
    for id in pending.ids() {
        let def = pending.get_def(id).unwrap();
        let mask = pending.get_options(id).unwrap();
        let mut available: Vec<String> = (0..64)
            .filter(|bit| mask >> bit & 1 == 1)
            .map(|bit| name(def, bit))
            .collect();
        available.sort();
        open.extend(available);
        open.push(format!(
            "default {}",
            name(def, pending.get_default_option(id).unwrap())
        ));
    }
    let answer = loaded
        .world
        .events()
        .iter()
        .find(|event| event.kind == EventKind::CHOICE_CHOSEN)
        .map(|event| decode_chosen(event.payload).unwrap())
        .map(|answer| name(answer.def, answer.option))
        .unwrap();
    (chosen, open, answer)
}

#[test]
fn every_option_reference_follows_its_id() {
    const REORDERED: Events = &[("flood", &["y", "x"]), ("fire", &["c", "new", "a", "b"])];
    let loaded = load(save(), REORDERED, OTHER).unwrap();
    let (history, open, answer) = referred(&loaded, REORDERED);
    assert_eq!(history, ["flood/y"]);
    assert_eq!(open, ["fire/a", "fire/c", "default fire/c"]);
    assert_eq!(answer, "flood/x");

    // A caller that expects no fingerprint follows them too.
    let loaded = load_save(
        save(),
        &registry(REORDERED, true),
        &Expect::default(),
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(referred(&loaded, REORDERED), (history, open, answer));
}

#[test]
fn an_option_nothing_refers_to_may_go() {
    const WITHOUT_B: Events = &[("fire", &["a", "c"]), ("flood", &["x", "y"])];
    let loaded = load(save(), WITHOUT_B, OTHER).unwrap();
    let (_, open, _) = referred(&loaded, WITHOUT_B);
    assert_eq!(open, ["fire/a", "fire/c", "default fire/c"]);
}

#[test]
fn a_save_that_refers_to_a_removed_option_is_refused_with_its_id() {
    let cases: [(Events, &str); 3] = [
        // The default of the open choice.
        (&[("fire", &["a", "b"]), ("flood", &["x", "y"])], "fire/c"),
        // An available option that is not the default.
        (&[("fire", &["b", "c"]), ("flood", &["x", "y"])], "fire/a"),
        // The queued answer (renamed: options have no aliases).
        (
            &[("fire", &["a", "b", "c"]), ("flood", &["z", "y"])],
            "flood/x",
        ),
    ];
    for (events, lost) in cases {
        let error = load(save(), events, OTHER).unwrap_err();
        assert!(
            matches!(&error, SaveError::MissingContentId { kind, id }
                if kind == "event option" && id == lost),
            "{lost}: {error}"
        );
    }
}

#[test]
fn a_removed_option_left_only_in_the_history_is_forgotten_and_reported() {
    // `flood/y` was chosen once; nothing waits to apply it.
    const WITHOUT_Y: Events = &[("fire", &["a", "b", "c"]), ("flood", &["x"])];
    let forgotten = ManifestEntry::OptionsForgotten {
        table: "event_history".to_owned(),
        column: "option".to_owned(),
        kind: "event".to_owned(),
        options: owned(&["flood/y"]),
        cells: 1,
    };
    for loaded in [
        load(save(), WITHOUT_Y, OTHER).unwrap(),
        load_unchecked(save(), WITHOUT_Y).unwrap(),
    ] {
        let (history, open, answer) = referred(&loaded, WITHOUT_Y);
        assert!(history.is_empty(), "{history:?}");
        assert_eq!(open, ["fire/a", "fire/c", "default fire/c"]);
        assert_eq!(answer, "flood/x");
        // The row itself stays, naming no option.
        let table = loaded.world.table::<EventHistoryTable>().unwrap();
        let options: Vec<u32> = table
            .ids()
            .map(|id| table.get_option(id).unwrap())
            .collect();
        assert_eq!(options, [EVENT_NONE_OPTION, EVENT_NONE_OPTION]);

        let report = loaded.migration.as_ref().unwrap();
        assert!(
            report.manifest.contains(&forgotten),
            "{:?}",
            report.manifest
        );
        assert!(report.unlisted_changes().is_empty());

        // What was loaded is written and read back with nothing left to change.
        let again = encode(&loaded.world, &registry(WITHOUT_Y, true)).unwrap();
        assert!(
            load(again, WITHOUT_Y, SAME).unwrap().migration.is_none(),
            "a second load has something to change"
        );
    }
    assert!(forgotten.to_string().contains("flood/y"), "{forgotten}");
}

#[test]
fn an_option_past_its_list_is_neither_written_nor_loaded() {
    fn pending(world: &mut World) -> (&mut PendingChoiceTable, parva_sim::PendingChoiceId) {
        let table = world.table_mut::<PendingChoiceTable>().unwrap();
        let row = table.ids().next().unwrap();
        (table, row)
    }
    fn answer(world: &mut World, def: u32, option: u32) {
        let payload = encode_chosen(Chosen {
            def,
            scope: raw(0, 0),
            history: u64::MAX,
            option,
        });
        world.schedule_event(60, u64::from(def), EventKind::CHOICE_CHOSEN, payload);
    }
    // `fire` has three options, `flood` two. The name is the column refused.
    type Spoil = fn(&mut World);
    let cases: [(&str, Spoil); 4] = [
        ("options", |world| {
            let (table, row) = pending(world);
            table.set_options(row, 0b1101);
        }),
        ("default_option", |world| {
            let (table, row) = pending(world);
            table.set_default_option(row, 3);
        }),
        ("option", |world| {
            let history = world.table_mut::<EventHistoryTable>().unwrap();
            let row = history.ids().next().unwrap();
            history.set_option(row, 3);
        }),
        ("kind 4294967292", |world| answer(world, 1, 2)),
    ];
    for (at, spoil) in cases {
        let refused = |error: SaveError| {
            assert!(
                matches!(&error, SaveError::ContentRefOutOfRange { column, kind, .. }
                    if column == at && kind == "event option"),
                "{at}: {error}"
            );
        };
        let mut spoiled = world(true);
        spoil(&mut spoiled);
        refused(encode(&spoiled, &registry(OLD, true)).unwrap_err());

        // A game that gives no option ids writes it, with no list to hold it
        // to; one that does refuses it on the direct load too.
        let bytes = encode(&spoiled, &registry(OLD, false)).unwrap();
        refused(load(bytes.clone(), OLD, SAME).map(|_| ()).unwrap_err());
        load_save(
            bytes,
            &registry(OLD, true).for_inspection(),
            &Expect::default(),
            &Limits::default(),
        )
        .unwrap();
    }

    // A queued answer for a definition the content does not have.
    let mut spoiled = world(true);
    answer(&mut spoiled, 2, 0);
    let error = encode(&spoiled, &registry(OLD, true)).unwrap_err();
    assert!(
        matches!(&error, SaveError::ContentRefOutOfRange { table, kind, index: 2, len: 2, .. }
            if table == "sim/events" && kind == "event"),
        "{error}"
    );
}

#[test]
fn other_content_without_option_ids_refuses_a_save_that_holds_an_option() {
    let without = encode(&world(true), &registry(OLD, false)).unwrap();
    load(without.clone(), OLD, SAME).unwrap();
    let error = load(without, OLD, OTHER).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { reason, .. } if reason.contains("no option ids")),
        "{error}"
    );

    // Each kind of reference alone is enough.
    let mut only_history = world(false);
    let history = only_history.table_mut::<EventHistoryTable>().unwrap();
    let row = history.ids().next().unwrap();
    history.set_option(row, 0);
    let mut only_answer = world(false);
    only_answer.schedule_event(
        50,
        1,
        EventKind::CHOICE_CHOSEN,
        encode_chosen(Chosen {
            def: 1,
            scope: raw(0, 0),
            history: u64::MAX,
            option: 0,
        }),
    );
    for held in [only_history, only_answer] {
        let bytes = encode(&held, &registry(OLD, false)).unwrap();
        let error = load(bytes, OLD, OTHER).unwrap_err();
        assert!(error.to_string().contains("no option ids"), "{error}");
    }

    // A game that stops giving them cannot follow the ones a save has.
    let expect = Expect {
        content_fingerprint: Some(OTHER),
        ..Expect::default()
    };
    let error = load_save(save(), &registry(OLD, false), &expect, &Limits::default()).unwrap_err();
    assert!(error.to_string().contains("no option ids"), "{error}");

    // With no option anywhere there is nothing to follow.
    let bytes = encode(&world(false), &registry(OLD, false)).unwrap();
    load(bytes, OLD, OTHER).unwrap();
}

/// The save with its option table replaced by `lists`.
fn with_options(lists: &[Vec<String>]) -> Vec<u8> {
    with_option_bytes(postcard::to_allocvec(&lists).unwrap())
}

/// The save with its option id section replaced by `raw`.
fn with_option_bytes(raw: Vec<u8>) -> Vec<u8> {
    with_section(SECTION, raw)
}

/// The save with the section `name` replaced by `raw`.
fn with_section(name: &str, raw: Vec<u8>) -> Vec<u8> {
    let limits = Limits::default();
    let container = Container::parse(save(), ContainerKind::Save, &limits).unwrap();
    let mut header = container.header().clone();
    let sections: Vec<Section> = header
        .sections
        .iter()
        .map(|entry| {
            let payload = if entry.name == name {
                raw.clone()
            } else {
                container.reader().bytes(&entry.name, u64::MAX).unwrap()
            };
            Section::new(entry.name.clone(), Codec::Raw, payload)
        })
        .collect();
    header.sections.clear();
    encode_container(header, sections, &limits).unwrap()
}

#[test]
fn a_damaged_option_table_is_refused() {
    let many: Vec<String> = (0..65).map(|n| n.to_string()).collect();
    for lists in [
        vec![owned(&["a", "b", "c"])],
        vec![owned(&["a", "a"]), owned(&["x", "y"])],
        vec![many, owned(&["x", "y"])],
    ] {
        for content in [SAME, OTHER] {
            let error = load(with_options(&lists), OLD, content);
            // The same content with untouched cells may be restored directly,
            // but never past a table it cannot read.
            let error = error.map(|_| ()).unwrap_err();
            assert!(error.to_string().contains(SECTION), "{error}");
        }
    }

    // A list shorter than what the cells refer to.
    let error = load(
        with_options(&[owned(&["a"]), owned(&["x", "y"])]),
        OLD,
        OTHER,
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::ContentRefOutOfRange { kind, len: 1, .. } if kind == "event option"),
        "{error}"
    );
}

/// The lists of one section share a ceiling, for options and scope tables alike
/// (32 and 8 times `max_list_names`): each list being short does not bound them
/// together.
#[test]
fn the_lists_of_a_section_have_a_ceiling_together() {
    let limits = Limits {
        max_list_names: 2,
        ..Limits::default()
    };
    let expect = Expect {
        content_fingerprint: Some(SAME),
        ..Expect::default()
    };
    let load = |bytes| load_save(bytes, &registry(OLD, true), &expect, &limits);
    load(save()).unwrap();

    // Two lists, each within what a choice can hold, 65 options together.
    let numbered = |count: usize| (0..count).map(|at| at.to_string()).collect::<Vec<_>>();
    let error = load(with_options(&[numbered(40), numbered(25)]))
        .map(|_| ())
        .unwrap_err();
    assert!(
        matches!(error, SaveError::LimitExceeded { limit: 64, .. }),
        "{error}"
    );
    assert!(error.to_string().contains(SECTION), "{error}");

    let scopes: Vec<(String, Vec<String>)> = vec![("z".to_owned(), owned(&["country"; 17]))];
    let error = load(with_section(
        "scope_tables/event",
        postcard::to_allocvec(&scopes).unwrap(),
    ))
    .map(|_| ())
    .unwrap_err();
    assert!(
        matches!(error, SaveError::LimitExceeded { limit: 16, .. }),
        "{error}"
    );
    assert!(error.to_string().contains("scope_tables/event"), "{error}");
}

#[test]
fn the_default_ceiling_covers_option_lists() {
    // One list that declares 8,388,609 names: refused on the count alone.
    let claim = vec![2, 0x81, 0x80, 0x80, 0x04];
    let expect = Expect {
        content_fingerprint: Some(SAME),
        ..Expect::default()
    };
    let error = load_save(
        with_option_bytes(claim),
        &registry(OLD, true),
        &expect,
        &Limits::default(),
    )
    .map(|_| ())
    .unwrap_err();
    assert!(
        matches!(
            error,
            SaveError::LimitExceeded {
                limit: 8_388_608,
                ..
            }
        ),
        "{error}"
    );
}

/// A save of [`world`] under `registry`, with `max_list_names` as the ceiling.
fn written(registry: &TableRegistry, max_list_names: u64) -> Result<(), SaveError> {
    encode_snapshot(
        &world(false).snapshot(),
        &SimResume::default(),
        &identity(),
        registry,
        &SaveOptions {
            limits: Limits {
                max_list_names,
                ..Limits::default()
            },
            ..SaveOptions::default()
        },
    )
    .map(|_| ())
}

fn refused_to_write(registry: &TableRegistry, max_list_names: u64, what: &str) {
    let error = written(registry, max_list_names).unwrap_err();
    assert!(
        matches!(error, SaveError::LimitExceeded { .. }),
        "{what}: {error}"
    );
    assert!(error.to_string().contains(what), "{error}");
}

/// What the reader would refuse is not written.
#[test]
fn lists_over_their_ceiling_together_are_not_written() {
    // Two ids, and 80 options in their two lists.
    let mut many = registry(OLD, false);
    let numbered: Vec<String> = (0..40).map(|at| at.to_string()).collect();
    many.set_option_ids("event", vec![numbered.clone(), numbered])
        .unwrap();
    written(&many, 3).unwrap();
    refused_to_write(&many, 2, "options of content kind");
    refused_to_write(&many, 1, "ids of content kind");

    // Nine declarations of two tables each.
    let mut declared = registry(OLD, false);
    let mut handlers = EventHandlers::new();
    for at in 0..6 {
        handlers
            .add(
                EventHandler::new(EventKind(1000 + at), "scoped", Access::new(), noop)
                    .with_payload(chosen_layout("event", vec!["country"; 2])),
            )
            .unwrap();
    }
    declared.declare_event_payloads(&handlers).unwrap();
    written(&declared, 3).unwrap();
    refused_to_write(&declared, 2, "scope tables of all content kinds");

    // Two content kinds, neither over that ceiling by itself: six names and twelve.
    let mut two = registry(OLD, false);
    let mut handlers = EventHandlers::new();
    for at in 0..6 {
        handlers
            .add(
                EventHandler::new(EventKind(1000 + at), "scoped", Access::new(), noop)
                    .with_payload(chosen_layout("other", vec!["country"; 2])),
            )
            .unwrap();
    }
    two.set_content_ids("other", owned(&["a", "b"]), BTreeMap::new())
        .unwrap()
        .declare_event_payloads(&handlers)
        .unwrap();
    written(&two, 3).unwrap();
    refused_to_write(&two, 2, "scope tables of all content kinds");

    // Nine content kinds of two ids each, over the ceiling of all of them.
    let mut kinds = registry(OLD, false);
    for at in 0..8 {
        let kind = format!("k{at}");
        kinds.declare_content_kind(&kind).unwrap();
        kinds
            .set_content_ids(&kind, owned(&["a", "b"]), BTreeMap::new())
            .unwrap();
    }
    written(&kinds, 3).unwrap();
    refused_to_write(&kinds, 2, "ids of all content kinds");
}

/// As many definitions as the content loader takes, with everything a save lists
/// for them: the ids, a table under each of the engine's four declarations and two
/// options each. It is written, loaded and dumped under the default ceilings; one
/// definition more is not written.
#[test]
fn a_save_of_the_largest_content_is_written_and_loaded() {
    const DEFINITIONS: usize = 262_144;
    let registry = |definitions: usize| {
        let scope_tables = vec!["country"; definitions];
        let mut handlers = EventHandlers::new();
        // The two payload layouts of the engine's events that name a scope row.
        for kind in [EventKind::FIRE, EventKind::CHOICE_CHOSEN] {
            handlers
                .add(
                    EventHandler::new(kind, "scoped", Access::new(), noop)
                        .with_payload(chosen_layout("event", scope_tables.clone())),
                )
                .unwrap();
        }
        for column in row_columns("event", scope_tables) {
            handlers.declare_row_column(column).unwrap();
        }
        let ids = (0..definitions).map(|at| format!("e{at}")).collect();
        let mut options = vec![owned(&["a", "b"]); definitions];
        options[0] = owned(&["a", "b", "c"]);
        options[1] = owned(&["x", "y"]);
        let mut registry = TableRegistry::new();
        registry
            .register::<CountryTable>()
            .unwrap()
            .register::<EventHistoryTable>()
            .unwrap()
            .register::<PendingChoiceTable>()
            .unwrap()
            .set_content_ids("event", ids, BTreeMap::new())
            .unwrap()
            .declare_event_payloads(&handlers)
            .unwrap()
            .set_option_ids("event", options)
            .unwrap();
        registry
    };
    let largest = registry(DEFINITIONS);
    let bytes = encode(&world(false), &largest).unwrap();
    let expect = Expect {
        content_fingerprint: Some(SAME),
        ..Expect::default()
    };
    load_save(bytes.clone(), &largest, &expect, &Limits::default()).unwrap();
    let dumped = parva_save::dump_json(bytes, &Limits::default()).unwrap();
    assert_eq!(
        dumped["content_ids"]["event"].as_array().unwrap().len(),
        DEFINITIONS
    );

    let error = encode(&world(false), &registry(DEFINITIONS + 1)).unwrap_err();
    assert!(
        matches!(error, SaveError::LimitExceeded { limit: 262_144, .. }),
        "{error}"
    );
}

#[test]
fn a_save_whose_options_do_not_fit_the_ids_is_not_written() {
    const SHORT: Events = &[("fire", &["a"]), ("flood", &["x", "y"])];
    let error = encode(&world(true), &registry(SHORT, true)).unwrap_err();
    assert!(
        matches!(&error, SaveError::ContentRefOutOfRange { kind, len: 1, .. } if kind == "event option"),
        "{error}"
    );

    let mut one_list = registry(OLD, false);
    one_list
        .set_option_ids("event", vec![owned(&["a"])])
        .unwrap();
    let error = encode(&world(true), &one_list).unwrap_err();
    assert!(matches!(error, SaveError::Registry(_)), "{error}");

    let twice = registry(OLD, false)
        .set_option_ids("event", vec![owned(&["a", "a"])])
        .map(|_| ());
    assert!(matches!(twice, Err(SaveError::Registry(_))));
}

#[test]
fn an_inspection_reads_the_options_as_written() {
    let loaded = load_save(
        save(),
        &registry(OLD, false).for_inspection(),
        &Expect::default(),
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(loaded.world.hash(), world(true).hash());
}

/// Loads with no content fingerprint expected.
fn load_unchecked(bytes: Vec<u8>, events: Events) -> Result<LoadedSave, SaveError> {
    load_save(
        bytes,
        &registry(events, true),
        &Expect::default(),
        &Limits::default(),
    )
}

#[test]
fn with_no_fingerprint_expected_a_save_without_option_ids_is_not_read_by_position() {
    // The same events in the same order, every option list turned around: no id
    // table differs, so nothing but the missing fingerprint speaks.
    const TURNED: Events = &[("fire", &["c", "b", "a"]), ("flood", &["y", "x"])];
    let without = encode(&world(true), &registry(OLD, false)).unwrap();
    for events in [TURNED, OLD] {
        let error = load_unchecked(without.clone(), events).unwrap_err();
        assert!(error.to_string().contains("no option ids"), "{error}");
    }

    // A queued answer alone, and a queued command (which may be one), too.
    for (kind, payload) in [
        (
            EventKind::CHOICE_CHOSEN,
            encode_chosen(Chosen {
                def: 1,
                scope: raw(0, 0),
                history: u64::MAX,
                option: 0,
            }),
        ),
        (EventKind::INTERNAL_COMMAND, vec![1, 2, 3]),
    ] {
        let mut queued = world(false);
        queued.schedule_event(50, 1, kind, payload);
        let bytes = encode(&queued, &registry(OLD, false)).unwrap();
        load(bytes.clone(), OLD, SAME).unwrap();
        assert!(load_unchecked(bytes, OLD).is_err(), "{kind:?}");
    }

    // With no option anywhere there is nothing to misread.
    let bytes = encode(&world(false), &registry(OLD, false)).unwrap();
    let loaded = load_unchecked(bytes, TURNED).unwrap();
    assert!(loaded.migration.is_none());
}

/// Rewrites the queued answer the way a game's own step would.
fn map_answer(mut event: SavedEvent, context: &EventMapContext<'_>) -> Result<SavedEvent, String> {
    let mut answer = decode_chosen(&event.payload).map_err(|error| error.to_string())?;
    answer.option = context.option("event", answer.def, answer.option)?;
    answer.def = context.content("event", answer.def)?;
    event.payload = encode_chosen(answer);
    event.order_key = u64::from(answer.def);
    Ok(event)
}

#[test]
fn a_step_that_rewrites_a_queued_answer_can_follow_its_option() {
    const TURNED: Events = &[("flood", &["y", "x"]), ("fire", &["c", "b", "a"])];
    const LOST: Events = &[("fire", &["a", "b", "c"]), ("flood", &["y"])];
    let load_mapped = |events: Events| {
        let mut new = registry(events, true);
        new.set_save_schema(2)
            .unwrap()
            .add_migration(MigrationStep {
                from: 1,
                to: 2,
                ops: vec![MigrationOp::MapEvents {
                    kind: EventKind::CHOICE_CHOSEN.0,
                    f: map_answer,
                }],
            })
            .unwrap();
        let expect = Expect {
            content_fingerprint: Some(OTHER),
            ..Expect::default()
        };
        load_save(save(), &new, &expect, &Limits::default())
    };
    let loaded = load_mapped(TURNED).unwrap();
    let (_, _, answer) = referred(&loaded, TURNED);
    assert_eq!(answer, "flood/x");

    let error = load_mapped(LOST).unwrap_err();
    assert!(error.to_string().contains("flood/x"), "{error}");
}

#[test]
fn an_option_list_is_read_no_further_than_a_choice_holds() {
    // Two definitions; the first list declares 66 ids: 65 empty ones and one
    // that is not UTF-8. A reader that stops at the ceiling never gets to it, so
    // a small section of countless empty ids cannot take memory without bound.
    let mut raw = vec![2, 66];
    raw.extend([0; 65]);
    raw.extend([1, 0xFF]);
    raw.push(0);
    let error = load(with_option_bytes(raw), OLD, SAME)
        .map(|_| ())
        .unwrap_err();
    assert!(
        error.to_string().contains("Serde Deserialization Error"),
        "{error}"
    );
}
