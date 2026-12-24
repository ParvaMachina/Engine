//! Content references survive a change of content: a save carries the ids of
//! the content it was made with, and a load rewrites the indices to the ids
//! the content has now.

mod common;

use std::collections::BTreeMap;

use parva_save::{
    EventMapContext, Expect, Limits, LoadedSave, ManifestEntry, MigrationOp, MigrationStep,
    SaveError, SaveOptions, SimResume, TableRegistry, dump_json, encode_snapshot, load_save,
};
use parva_sim::{
    CellValue, EventHistoryTable, EventKind, Group, GroupTable, PendingChoiceTable, Table, World,
};

use common::*;

const NONE: u32 = u32::MAX;

#[derive(Table)]
#[table(name = "settlement", id = SettlementId, kind = Dynamic)]
struct Settlement {
    culture: u32,
    faith: u32,
    size: u32,
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|id| (*id).to_owned()).collect()
}

fn aliases(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(old, new)| ((*old).to_owned(), (*new).to_owned()))
        .collect()
}

/// A registry declaring `culture` and `faith` as content references, with the
/// given ids as the current ones.
fn registry_with(cultures: &[&str], faiths: &[&str], renamed: &[(&str, &str)]) -> TableRegistry {
    let mut registry = TableRegistry::new();
    registry.register::<SettlementTable>().unwrap();
    registry
        .declare_content_ref("settlement", "culture", "culture")
        .unwrap()
        .declare_content_ref("settlement", "faith", "faith")
        .unwrap()
        .set_content_ids("culture", ids(cultures), aliases(renamed))
        .unwrap()
        .set_content_ids("faith", ids(faiths), BTreeMap::new())
        .unwrap();
    registry
}

/// Six settlements: the fourth is removed, so its slot is free.
fn world(rows: &[(u32, u32)]) -> World {
    let mut table = SettlementTable::new();
    let made: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(n, (culture, faith))| {
            table
                .insert(Settlement {
                    culture: *culture,
                    faith: *faith,
                    size: n as u32,
                })
                .unwrap()
        })
        .collect();
    table.remove(made[3]).unwrap();
    let mut world = World::new();
    world.insert(table).unwrap();
    world.set_tick(9);
    world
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

fn cells(loaded: &LoadedSave) -> Vec<(u32, u32)> {
    let table = loaded.world.table::<SettlementTable>().unwrap();
    table
        .ids()
        .map(|id| (table.get_culture(id).unwrap(), table.get_faith(id).unwrap()))
        .collect()
}

const ROWS: [(u32, u32); 6] = [(0, 0), (1, 1), (2, 0), (1, 1), (NONE, 1), (2, NONE)];

#[test]
fn the_same_ids_change_nothing() {
    let registry = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let original = world(&ROWS);
    let loaded = load(save(&original, &registry), &registry).unwrap();
    assert!(loaded.migration.is_none());
    assert_eq!(loaded.world.hash(), original.hash());
}

#[test]
fn indices_follow_their_ids_when_the_content_is_reordered_added_or_removed() {
    let old = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let bytes = save(&world(&ROWS), &old);

    // `mod` was added first, `b` and `c` swapped; faith `x` is gone but `y`
    // moved up. (Row 3 is free; the others use `a`, `b`, `c`, `y`.)
    let new = registry_with(&["mod", "c", "a", "b"], &["y", "z"], &[]);
    let error = load(bytes.clone(), &new).unwrap_err();
    assert!(
        matches!(&error, SaveError::MissingContentId { kind, id } if kind == "faith" && id == "x"),
        "{error}"
    );

    // Faith `x` is used by live rows: renamed instead of removed.
    let new = registry_with(&["mod", "c", "a", "b"], &["w", "y", "z"], &[]);
    let error = load(bytes.clone(), &new).unwrap_err();
    assert!(
        matches!(error, SaveError::MissingContentId { .. }),
        "{error}"
    );
    let new = {
        let mut registry = registry_with(&["mod", "c", "a", "b"], &["y", "z", "x2"], &[]);
        registry
            .set_content_ids("faith", ids(&["y", "z", "x2"]), aliases(&[("x", "x2")]))
            .unwrap();
        registry
    };
    let loaded = load(bytes, &new).unwrap();
    // a -> 2, b -> 3, c -> 1; x -> 2 (x2), y -> 0. Free slot untouched.
    assert_eq!(
        cells(&loaded),
        [(2, 2), (3, 0), (1, 2), (NONE, 0), (1, NONE)],
        "culture and faith of the five live rows"
    );
    let report = loaded.migration.as_ref().unwrap();
    assert!(report.manifest.iter().any(|entry| matches!(entry,
            ManifestEntry::ContentRemapped { table, column, kind }
                if table == "settlement" && column == "culture" && kind == "culture")));
    assert_eq!(report.unlisted_changes(), Vec::<(String, String)>::new());
    // Only the two reference columns changed; the size column did not.
    let size = ("settlement".to_owned(), "size".to_owned());
    assert_eq!(report.roots_before[&size], report.roots_after[&size]);
    assert_ne!(report.source_hash, report.migrated_hash);

    // The world was loaded against the current ids: saved again it is the
    // current content's save and loads as it is.
    let again = load(save(&loaded.world, &new), &new).unwrap();
    assert!(again.migration.is_none());
    assert_eq!(again.world.hash(), loaded.world.hash());
}

#[test]
fn an_alias_follows_a_renamed_id() {
    let old = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let bytes = save(&world(&ROWS), &old);
    let new = registry_with(&["alpha", "b", "c"], &["x", "y"], &[("a", "alpha")]);
    let loaded = load(bytes.clone(), &new).unwrap();
    assert_eq!(cells(&loaded)[0], (0, 0));
    // Without the alias the id is gone, and row 0 uses it.
    let error = load(
        bytes,
        &registry_with(&["alpha", "b", "c"], &["x", "y"], &[]),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MissingContentId { kind, id } if kind == "culture" && id == "a"),
        "{error}"
    );
}

#[test]
fn an_id_nothing_live_refers_to_may_be_gone() {
    let old = registry_with(&["a", "b", "c", "unused"], &["x", "y"], &[]);
    let bytes = save(&world(&ROWS), &old);
    let loaded = load(bytes, &registry_with(&["a", "b", "c"], &["x", "y"], &[])).unwrap();
    // Every index kept its meaning: nothing had to change.
    assert_eq!(cells(&loaded)[1], (1, 1));
    assert!(loaded.migration.is_some(), "the id tables differed");
    assert_eq!(loaded.world.hash(), world(&ROWS).hash());
}

#[test]
fn a_free_slot_is_never_read_as_a_reference() {
    // Row 3 was removed: its cells hold the defaults (index 0). Dropping the
    // id at index 0 must not fail the load for that row, and must not change it.
    let old = registry_with(&["gone", "a", "b"], &["x", "y"], &[]);
    let rows = [(1, 0), (2, 1), (1, 1), (1, 1), (NONE, 1), (2, NONE)];
    let bytes = save(&world(&rows), &old);
    let new = registry_with(&["a", "b"], &["x", "y"], &[]);
    let loaded = load(bytes, &new).unwrap();
    assert_eq!(
        cells(&loaded),
        [(0, 0), (1, 1), (0, 1), (NONE, 1), (1, NONE)]
    );
    // (Both ways round: a live row that does use the dropped id does fail.)
    let rows = [(0, 0), (2, 1), (1, 1), (1, 1), (NONE, 1), (2, NONE)];
    let error = load(save(&world(&rows), &old), &new).unwrap_err();
    assert!(
        matches!(&error, SaveError::MissingContentId { id, .. } if id == "gone"),
        "{error}"
    );
}

/// What a caller that checks the content it loads into passes: the fingerprint
/// `identity()` saves are written with.
fn expecting_the_fingerprint() -> Expect {
    Expect {
        content_fingerprint: Some(identity().content_fingerprint),
        ..Expect::default()
    }
}

#[test]
fn a_save_without_the_id_table_is_taken_as_using_the_current_ids_when_the_content_matches() {
    // Made before the column was declared as a content reference.
    let mut plain = TableRegistry::new();
    plain.register::<SettlementTable>().unwrap();
    let bytes = save(&world(&ROWS), &plain);
    let registry = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    // The content fingerprint is the same: so are its ids.
    let loaded = load_save(
        bytes,
        &registry,
        &expecting_the_fingerprint(),
        &Limits::default(),
    )
    .unwrap();
    assert!(loaded.migration.is_none());
    assert_eq!(loaded.world.hash(), world(&ROWS).hash());
}

#[test]
fn a_save_without_the_id_table_is_refused_when_nobody_checked_the_content() {
    let mut plain = TableRegistry::new();
    plain.register::<SettlementTable>().unwrap();
    let bytes = save(&world(&ROWS), &plain);
    // The ids of the content now may be anything: with no fingerprint to compare,
    // reading the indices against them would be a guess.
    let registry = registry_with(&["c", "b", "a"], &["y", "x"], &[]);
    let error = load(bytes.clone(), &registry).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "content ids" && reason.contains("`culture`") && reason.contains("no content fingerprint")),
        "{error}"
    );

    // Giving the old ids is the way through, with or without the fingerprint.
    let provided = later(
        registry,
        vec![
            MigrationOp::ProvideContentIds {
                kind: "culture".into(),
                ids: ids(&["a", "b", "c"]),
            },
            MigrationOp::ProvideContentIds {
                kind: "faith".into(),
                ids: ids(&["x", "y"]),
            },
        ],
    );
    let loaded = load(bytes, &provided).unwrap();
    // culture a,b,c -> 2,1,0 ; faith x,y -> 1,0
    assert_eq!(cells(&loaded)[0], (2, 1));
    assert_eq!(cells(&loaded)[1], (1, 0));
}

/// A save whose `culture` cells point past the culture ids it lists: what a
/// writer would not produce, so it is written with eight ids and then given
/// `listed`.
fn forged_save(world: &World, listed: &[&str]) -> Vec<u8> {
    let longer = registry_with(&["a", "b", "c", "d", "e", "f", "g", "h"], &["x", "y"], &[]);
    let listed: Vec<String> = listed.iter().map(|id| (*id).to_owned()).collect();
    with_ids(&save(world, &longer), "content_ids/culture", &listed)
}

#[test]
fn a_save_that_could_not_be_loaded_is_not_written() {
    let registry = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let rows = [(0, 0), (7, 1), (2, 0), (1, 1), (NONE, 1), (2, NONE)];
    let error = encode_snapshot(
        &world(&rows).snapshot(),
        &SimResume::default(),
        &identity(),
        &registry,
        &SaveOptions::default(),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::ContentRefOutOfRange { table, column, row: 1, index: 7, kind, len: 3 }
            if table == "settlement" && column == "culture" && kind == "culture"),
        "{error}"
    );
}

#[test]
fn an_index_past_the_current_ids_is_refused_even_when_nothing_is_remapped() {
    let registry = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let rows = [(0, 0), (7, 1), (2, 0), (1, 1), (NONE, 1), (2, NONE)];
    let error = load(forged_save(&world(&rows), &["a", "b", "c"]), &registry).unwrap_err();
    assert!(
        matches!(&error, SaveError::ContentRefOutOfRange { table, column, row: 1, index: 7, kind, len: 3 }
            if table == "settlement" && column == "culture" && kind == "culture"),
        "{error}"
    );
}

#[test]
fn an_index_past_the_saved_ids_is_refused_when_remapping() {
    let rows = [(0, 0), (7, 1), (2, 0), (1, 1), (NONE, 1), (2, NONE)];
    let bytes = forged_save(&world(&rows), &["a", "b", "c"]);
    let error = load(bytes, &registry_with(&["c", "b", "a"], &["x", "y"], &[])).unwrap_err();
    assert!(
        matches!(
            &error,
            SaveError::ContentRefOutOfRange {
                index: 7,
                len: 3,
                ..
            }
        ),
        "{error}"
    );
}

#[test]
fn a_registry_that_declares_a_kind_needs_its_ids() {
    let mut registry = TableRegistry::new();
    registry.register::<SettlementTable>().unwrap();
    registry
        .declare_content_ref("settlement", "culture", "culture")
        .unwrap();
    let error = encode_snapshot(
        &world(&ROWS).snapshot(),
        &SimResume::default(),
        &identity(),
        &registry,
        &SaveOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(error, SaveError::Registry(_)), "{error}");

    let plain = {
        let mut plain = TableRegistry::new();
        plain.register::<SettlementTable>().unwrap();
        plain
    };
    let error = load(save(&world(&ROWS), &plain), &registry).unwrap_err();
    assert!(matches!(error, SaveError::Registry(_)), "{error}");
}

#[test]
fn only_u32_columns_of_registered_tables_can_be_content_references() {
    let mut registry = TableRegistry::new();
    registry.register::<SettlementTable>().unwrap();
    for (table, column, kind) in [
        ("nowhere", "culture", "culture"),
        ("settlement", "nothing", "culture"),
        ("settlement", "culture", ""),
        ("settlement", "culture", "a/b"),
    ] {
        assert!(
            matches!(
                registry.declare_content_ref(table, column, kind),
                Err(SaveError::Registry(_))
            ),
            "{table}.{column} {kind}"
        );
    }
    registry
        .declare_content_ref("settlement", "culture", "culture")
        .unwrap();
    assert!(matches!(
        registry.declare_content_ref("settlement", "culture", "faith"),
        Err(SaveError::Registry(_))
    ));
    // The same id twice makes an index ambiguous.
    assert!(matches!(
        registry.set_content_ids("culture", ids(&["a", "a"]), BTreeMap::new()),
        Err(SaveError::Registry(_))
    ));
}

#[test]
fn a_kind_the_game_no_longer_declares_is_not_skipped() {
    let old = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let bytes = save(&world(&ROWS), &old);
    let mut fewer = TableRegistry::new();
    fewer.register::<SettlementTable>().unwrap();
    fewer
        .declare_content_ref("settlement", "culture", "culture")
        .unwrap()
        .set_content_ids("culture", ids(&["a", "b", "c"]), BTreeMap::new())
        .unwrap();
    let error = load(bytes, &fewer).unwrap_err();
    assert!(
        matches!(&error, SaveError::UnknownSection(name) if name == "content_ids/faith"),
        "{error}"
    );
}

#[test]
fn the_dump_lists_the_id_tables() {
    let registry = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let dump = dump_json(save(&world(&ROWS), &registry), &Limits::default()).unwrap();
    assert_eq!(
        dump["content_ids"],
        serde_json::json!({ "culture": ["a", "b", "c"], "faith": ["x", "y"] })
    );
}

// --- together with a migration ----------------------------------------------------------

#[test]
fn a_migration_and_a_remap_in_one_load() {
    // Schema 1 knew cultures only; schema 2 adds the faith column (everyone
    // starts with faith index 1) and the cultures are reordered meanwhile.
    #[derive(Table)]
    #[table(name = "settlement", id = SettlementId, kind = Dynamic)]
    struct Early {
        culture: u32,
        size: u32,
    }
    let mut table = EarlyTable::new();
    for (n, culture) in [0u32, 1, 2, NONE].iter().enumerate() {
        table
            .insert(Early {
                culture: *culture,
                size: n as u32,
            })
            .unwrap();
    }
    let mut early_world = World::new();
    early_world.insert(table).unwrap();
    let mut early = TableRegistry::new();
    early.register::<EarlyTable>().unwrap();
    early
        .declare_content_ref("settlement", "culture", "culture")
        .unwrap()
        .set_content_ids("culture", ids(&["a", "b", "c"]), BTreeMap::new())
        .unwrap();
    let bytes = save(&early_world, &early);

    let mut late = registry_with(&["c", "a", "b"], &["x", "y"], &[]);
    late.set_save_schema(2)
        .unwrap()
        .add_migration(MigrationStep {
            from: 1,
            to: 2,
            ops: vec![MigrationOp::AddColumn {
                table: "settlement".into(),
                column: "faith".into(),
                default: CellValue::Unsigned(1),
            }],
        })
        .unwrap();
    // The save has no ids for `faith` (the kind is new): the content it was made
    // with is the one the caller expects, so the fingerprint says it is the same.
    let loaded = load_save(
        bytes,
        &late,
        &expecting_the_fingerprint(),
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(
        cells(&loaded),
        [(1, 1), (2, 1), (0, 1), (NONE, 1)],
        "a -> 1, b -> 2, c -> 0; the new column is untouched by the remap"
    );
    let report = loaded.migration.as_ref().unwrap();
    assert_eq!((report.from_schema, report.to_schema), (1, 2));
    assert_eq!(report.manifest.len(), 2);
    assert_eq!(report.unlisted_changes(), Vec::<(String, String)>::new());
    assert_eq!(loaded.header.save_schema, 2);
}

// --- events, fingerprints and missing id tables ---------------------------------------

const CULTURAL: EventKind = EventKind(7);

fn with_cultural_event(mut world: World, culture: u32) -> World {
    world.schedule_event(30, 0, CULTURAL, culture.to_le_bytes().to_vec());
    world
}

fn follow_the_culture(
    mut event: parva_save::SavedEvent,
    ctx: &EventMapContext<'_>,
) -> Result<parva_save::SavedEvent, String> {
    let old = u32::from_le_bytes(
        event
            .payload
            .as_slice()
            .try_into()
            .map_err(|_| "the payload is not an index".to_owned())?,
    );
    event.payload = ctx.content("culture", old)?.to_le_bytes().to_vec();
    Ok(event)
}

/// `new` as the current content, at save schema 2 with `ops` as the one step.
fn later(new: TableRegistry, ops: Vec<MigrationOp>) -> TableRegistry {
    let mut registry = new;
    registry
        .set_save_schema(2)
        .unwrap()
        .add_migration(MigrationStep {
            from: 1,
            to: 2,
            ops,
        })
        .unwrap();
    registry
}

#[test]
fn a_queued_event_is_refused_when_content_ids_move_unless_it_is_mapped_or_plain() {
    let old = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let bytes = save(&with_cultural_event(world(&ROWS), 2), &old);
    let new = || registry_with(&["c", "a", "b"], &["x", "y"], &[]);

    // The ids moved and the event may carry one: refused (also with no step at all).
    let error = load(bytes.clone(), &new()).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "events" && reason.contains("kind 7")),
        "{error}"
    );

    // Declared plain: it stays as it is.
    let mut plain = new();
    plain.declare_plain_events(&[CULTURAL.0]);
    let loaded = load(bytes.clone(), &plain).unwrap();
    assert_eq!(
        loaded.world.events().iter().next().unwrap().payload,
        2u32.to_le_bytes()
    );

    // Mapped by a step: it follows `c` to index 0.
    let mapped = later(
        new(),
        vec![MigrationOp::MapEvents {
            kind: CULTURAL.0,
            f: follow_the_culture,
        }],
    );
    let loaded = load(bytes.clone(), &mapped).unwrap();
    let event = loaded.world.events().iter().next().unwrap();
    assert_eq!(event.payload, 0u32.to_le_bytes());
    assert_eq!(cells(&loaded)[2].0, 0, "the row that held `c` follows too");

    // An id the content lost is the mapping's error, with the id in it.
    let gone = later(
        registry_with(&["a", "b"], &["x", "y"], &[]),
        vec![MigrationOp::MapEvents {
            kind: CULTURAL.0,
            f: follow_the_culture,
        }],
    );
    let error = load(bytes, &gone).unwrap_err();
    assert!(
        matches!(&error, SaveError::MissingContentId { id, .. } if id == "c"),
        "the tables fail first: {error}"
    );
}

#[test]
fn identical_ids_leave_queued_events_alone() {
    let registry = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let original = with_cultural_event(world(&ROWS), 2);
    let loaded = load(save(&original, &registry), &registry).unwrap();
    assert!(loaded.migration.is_none());
    assert_eq!(loaded.world.hash(), original.hash());
}

// --- other content --------------------------------------------------------------------

/// What a game whose content changed expects: another content fingerprint.
fn expecting_other_content() -> Expect {
    Expect {
        content_fingerprint: Some([8; 32]),
        ..Expect::default()
    }
}

fn load_into_other_content(
    bytes: Vec<u8>,
    registry: &TableRegistry,
) -> Result<LoadedSave, SaveError> {
    load_save(
        bytes,
        registry,
        &expecting_other_content(),
        &Limits::default(),
    )
}

#[test]
fn a_save_of_other_content_loads_when_it_carries_every_id_table() {
    let old = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let bytes = save(&world(&ROWS), &old);

    // Reordered and extended: every index follows its id.
    let new = registry_with(&["c", "new", "b", "a"], &["x", "y"], &[]);
    let loaded = load_into_other_content(bytes.clone(), &new).unwrap();
    assert_eq!(loaded.header.content_fingerprint, [8; 32]);
    // a -> 3, c -> 0.
    assert_eq!(cells(&loaded)[0].0, 3);
    assert_eq!(cells(&loaded)[2].0, 0);
    let report = loaded.migration.as_ref().unwrap();
    assert!(report.content_fingerprint_accepted);
    assert!(!report.map_fingerprint_accepted);
    assert_eq!(report.unlisted_changes(), Vec::<(String, String)>::new());

    // Only values changed, no id moved: the load still says so.
    let same_ids = load_into_other_content(bytes, &old).unwrap();
    let report = same_ids.migration.as_ref().unwrap();
    assert!(report.content_fingerprint_accepted);
    assert!(report.manifest.is_empty());
    assert_eq!(same_ids.world.hash(), world(&ROWS).hash());
}

#[test]
fn a_save_of_other_content_is_refused_without_every_id_table() {
    // No table at all, and the table of one kind only.
    let mut none = TableRegistry::new();
    none.register::<SettlementTable>().unwrap();
    let mut one = TableRegistry::new();
    one.register::<SettlementTable>().unwrap();
    one.declare_content_ref("settlement", "culture", "culture")
        .unwrap()
        .set_content_ids("culture", ids(&["a", "b", "c"]), BTreeMap::new())
        .unwrap();
    for old in [&none, &one] {
        let bytes = save(&world(&ROWS), old);
        let new = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
        let error = load_into_other_content(bytes, &new).unwrap_err();
        assert!(matches!(error, SaveError::ContentMismatch), "{error}");
    }

    // A game that declares no content kind has nothing to prove its indices with.
    let bytes = save(&world(&ROWS), &none);
    let error = load_into_other_content(bytes, &none).unwrap_err();
    assert!(matches!(error, SaveError::ContentMismatch), "{error}");
}

#[test]
fn a_save_of_other_content_is_refused_when_an_id_it_uses_is_gone() {
    let old = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let bytes = save(&world(&ROWS), &old);
    let error =
        load_into_other_content(bytes, &registry_with(&["a", "b"], &["x", "y"], &[])).unwrap_err();
    assert!(
        matches!(&error, SaveError::MissingContentId { kind, id } if kind == "culture" && id == "c"),
        "{error}"
    );
}

#[test]
fn a_save_of_other_content_is_refused_for_an_event_nobody_can_check() {
    let old = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let bytes = save(&with_cultural_event(world(&ROWS), 2), &old);

    // No id moved, but the content is not the same: an opaque payload could
    // hold anything.
    let error = load_into_other_content(bytes.clone(), &old).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "events" && reason.contains("kind 7")),
        "{error}"
    );

    let mut plain = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    plain.declare_plain_events(&[CULTURAL.0]);
    load_into_other_content(bytes, &plain).unwrap();
}

#[test]
fn a_mapped_index_past_the_saved_ids_is_refused_even_when_no_id_moved() {
    let registry = || {
        later(
            registry_with(&["a", "b", "c"], &["x", "y"], &[]),
            vec![MigrationOp::MapEvents {
                kind: CULTURAL.0,
                f: follow_the_culture,
            }],
        )
    };
    let old = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let bytes = save(&with_cultural_event(world(&ROWS), 3), &old);
    let error = load(bytes, &registry()).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "events" && reason.contains("past the 3 ids")),
        "{error}"
    );
}

#[test]
fn a_step_can_accept_other_content_too() {
    let old = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let bytes = save(&world(&ROWS), &old);
    let accepting = later(
        registry_with(&["c", "b", "a"], &["x", "y"], &[]),
        vec![MigrationOp::AcceptFingerprints {
            content: vec![[7; 32]],
            map: Vec::new(),
        }],
    );
    let loaded = load_into_other_content(bytes, &accepting).unwrap();
    assert_eq!(cells(&loaded)[0].0, 2);
    assert!(
        loaded
            .migration
            .as_ref()
            .unwrap()
            .content_fingerprint_accepted
    );
}

#[test]
fn an_inspection_reads_the_save_as_written_and_writes_none() {
    let old = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let original = world(&ROWS);
    let bytes = save(&original, &old);

    // With no ids at hand, or with ids of other content: the same world.
    let mut declared = TableRegistry::new();
    declared.register::<SettlementTable>().unwrap();
    declared
        .declare_content_ref("settlement", "culture", "culture")
        .unwrap();
    let mut plain = TableRegistry::new();
    plain.register::<SettlementTable>().unwrap();
    let other = registry_with(&["c"], &["y"], &[]);
    for registry in [&declared, &plain, &other] {
        let loaded = load(bytes.clone(), &registry.for_inspection()).unwrap();
        assert!(loaded.migration.is_none());
        assert_eq!(loaded.world.hash(), original.hash());
    }

    let error = encode_snapshot(
        &original.snapshot(),
        &SimResume::default(),
        &identity(),
        &old.for_inspection(),
        &SaveOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(error, SaveError::Registry(_)), "{error}");

    // The save's own id table still bounds its indices.
    let short = with_ids(&bytes, "content_ids/culture", &ids(&["a"]));
    let error = load(short, &declared.for_inspection()).unwrap_err();
    assert!(
        matches!(error, SaveError::ContentRefOutOfRange { .. }),
        "{error}"
    );
}

/// Re-encodes a save with `ids` as the content of the id section `name`.
fn with_ids(bytes: &[u8], name: &str, ids: &[String]) -> Vec<u8> {
    use parva_save::{Codec, Container, ContainerKind, Section, encode_container};
    let limits = Limits::default();
    let container = Container::parse(bytes.to_vec(), ContainerKind::Save, &limits).unwrap();
    let mut header = container.header().clone();
    let sections: Vec<Section> = header
        .sections
        .iter()
        .map(|entry| {
            let payload = if entry.name == name {
                postcard::to_allocvec(&ids).unwrap()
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
fn a_save_without_id_tables_is_refused_when_its_content_was_accepted_as_different() {
    // Made before the columns were declared as content references.
    let mut plain = TableRegistry::new();
    plain.register::<SettlementTable>().unwrap();
    let bytes = save(&world(&ROWS), &plain);
    let expect = Expect {
        content_fingerprint: Some([8; 32]),
        ..Expect::default()
    };
    let accept = || MigrationOp::AcceptFingerprints {
        content: vec![[7; 32]],
        map: Vec::new(),
    };
    let current = || registry_with(&["c", "b", "a"], &["y", "x"], &[]);
    let load_with_ops = |ops: Vec<MigrationOp>| {
        parva_save::load_save(
            bytes.clone(),
            &later(current(), ops),
            &expect,
            &Limits::default(),
        )
    };

    let error = load_with_ops(vec![accept()]).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "content ids" && reason.contains("ProvideContentIds")),
        "{error}"
    );

    // The step says what the content used to be.
    let loaded = load_with_ops(vec![
        accept(),
        MigrationOp::ProvideContentIds {
            kind: "culture".into(),
            ids: ids(&["a", "b", "c"]),
        },
        MigrationOp::ProvideContentIds {
            kind: "faith".into(),
            ids: ids(&["x", "y"]),
        },
    ])
    .unwrap();
    // culture a,b,c -> 2,1,0 ; faith x,y -> 1,0
    assert_eq!(cells(&loaded)[0], (2, 1));
    assert_eq!(cells(&loaded)[1], (1, 0));

    // Misuse: a kind nobody declares, one the save already has, one listed twice.
    for op in [
        MigrationOp::ProvideContentIds {
            kind: "ghost".into(),
            ids: ids(&["a"]),
        },
        MigrationOp::ProvideContentIds {
            kind: "culture".into(),
            ids: ids(&["a", "a"]),
        },
    ] {
        let error = load_with_ops(vec![
            accept(),
            op,
            MigrationOp::ProvideContentIds {
                kind: "faith".into(),
                ids: ids(&["x", "y"]),
            },
        ])
        .unwrap_err();
        assert!(
            matches!(error, SaveError::MigrationFailed { .. }),
            "{error}"
        );
    }
    let declared = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let with_tables = save(&world(&ROWS), &declared);
    let error = parva_save::load_save(
        with_tables,
        &later(
            current(),
            vec![MigrationOp::ProvideContentIds {
                kind: "culture".into(),
                ids: ids(&["a", "b", "c"]),
            }],
        ),
        &Expect::default(),
        &Limits::default(),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { reason, .. } if reason.contains("already has")),
        "{error}"
    );
}

// --- content that only events refer to, and accepted fingerprints ----------------------

fn follow_the_rule(
    mut event: parva_save::SavedEvent,
    ctx: &EventMapContext<'_>,
) -> Result<parva_save::SavedEvent, String> {
    let old = u32::from_le_bytes(
        event
            .payload
            .as_slice()
            .try_into()
            .map_err(|_| "the payload is not an index".to_owned())?,
    );
    event.payload = ctx.content("rule", old)?.to_le_bytes().to_vec();
    Ok(event)
}

fn accepting_the_old_content() -> MigrationOp {
    MigrationOp::AcceptFingerprints {
        content: vec![[7; 32]],
        map: Vec::new(),
    }
}

fn new_content_expected() -> Expect {
    Expect {
        content_fingerprint: Some([8; 32]),
        ..Expect::default()
    }
}

/// The settlements' registry plus a content kind that only events refer to.
fn with_rules(mut registry: TableRegistry, rules: &[&str]) -> TableRegistry {
    registry
        .declare_content_kind("rule")
        .unwrap()
        .set_content_ids("rule", ids(rules), BTreeMap::new())
        .unwrap();
    registry
}

fn rule_event(world: World, rule: u32) -> World {
    let mut world = world;
    world.schedule_event(30, 0, CULTURAL, rule.to_le_bytes().to_vec());
    world
}

#[test]
fn a_kind_only_events_refer_to_is_declared_saved_and_mapped() {
    let old = with_rules(
        registry_with(&["a", "b", "c"], &["x", "y"], &[]),
        &["r1", "r2", "r3"],
    );
    let bytes = save(&rule_event(world(&ROWS), 2), &old);
    // The id table of the rule kind is in the save.
    let dump = dump_json(bytes.clone(), &Limits::default()).unwrap();
    assert_eq!(
        dump["content_ids"]["rule"],
        serde_json::json!(["r1", "r2", "r3"])
    );

    // The rules were reordered; r3 is first now. Same tables, new content.
    let new = later(
        with_rules(
            registry_with(&["a", "b", "c"], &["x", "y"], &[]),
            &["r3", "r1", "r2"],
        ),
        vec![
            accepting_the_old_content(),
            MigrationOp::MapEvents {
                kind: CULTURAL.0,
                f: follow_the_rule,
            },
        ],
    );
    let loaded = parva_save::load_save(
        bytes.clone(),
        &new,
        &new_content_expected(),
        &Limits::default(),
    )
    .unwrap();
    let event = loaded.world.events().iter().next().unwrap();
    assert_eq!(event.payload, 0u32.to_le_bytes(), "r3 is index 0 now");

    // A rule that is gone is the mapping's error, with its id.
    let gone = later(
        with_rules(
            registry_with(&["a", "b", "c"], &["x", "y"], &[]),
            &["r1", "r2"],
        ),
        vec![
            accepting_the_old_content(),
            MigrationOp::MapEvents {
                kind: CULTURAL.0,
                f: follow_the_rule,
            },
        ],
    );
    let error = parva_save::load_save(bytes, &gone, &new_content_expected(), &Limits::default())
        .unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { reason, .. } if reason.contains("r3")),
        "{error}"
    );
}

#[test]
fn mapping_a_kind_the_game_never_declared_is_an_error_not_the_same_index() {
    // Nothing declares `rule`: the mapping would have returned the old index.
    let registry = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let bytes = save(&rule_event(world(&ROWS), 2), &registry);
    let new = later(
        registry_with(&["a", "b", "c"], &["x", "y"], &[]),
        vec![
            accepting_the_old_content(),
            MigrationOp::MapEvents {
                kind: CULTURAL.0,
                f: follow_the_rule,
            },
        ],
    );
    let error = parva_save::load_save(bytes, &new, &new_content_expected(), &Limits::default())
        .unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "events" && reason.contains("`rule` is not declared")),
        "{error}"
    );
}

#[test]
fn accepting_a_different_fingerprint_makes_every_undeclared_event_answer_for_itself() {
    // No id moved and no row moved: only the fingerprints differ, and a step
    // said that is fine. The queued event could point at anything.
    let registry = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
    let bytes = save(&rule_event(world(&ROWS), 2), &registry);
    let load_with_ops = |ops: Vec<MigrationOp>, plain: &[u32], expect: &Expect| {
        let mut new = later(registry_with(&["a", "b", "c"], &["x", "y"], &[]), ops);
        new.declare_plain_events(plain);
        parva_save::load_save(bytes.clone(), &new, expect, &Limits::default())
    };

    let error = load_with_ops(
        vec![accepting_the_old_content()],
        &[],
        &new_content_expected(),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "events" && reason.contains("kind 7")),
        "{error}"
    );
    // Declared plain: it passes. Mapped: it passes. Not accepted: nothing to answer for.
    assert!(
        load_with_ops(
            vec![accepting_the_old_content()],
            &[CULTURAL.0],
            &new_content_expected()
        )
        .is_ok()
    );
    assert!(
        load_with_ops(
            vec![
                accepting_the_old_content(),
                MigrationOp::MapEvents {
                    kind: CULTURAL.0,
                    f: follow_the_culture,
                }
            ],
            &[],
            &new_content_expected()
        )
        .is_ok()
    );
    assert!(load_with_ops(Vec::new(), &[], &Expect::default()).is_ok());

    // The same for a map fingerprint a step accepts.
    let map_expected = Expect {
        map_fingerprint: Some([10; 32]),
        ..Expect::default()
    };
    let accepting_the_old_map = MigrationOp::AcceptFingerprints {
        content: Vec::new(),
        map: vec![[9; 32]],
    };
    let error = load_with_ops(vec![accepting_the_old_map], &[], &map_expected).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, .. } if step == "events"),
        "{error}"
    );
}

#[test]
fn an_event_only_kind_needs_a_valid_name_and_its_ids() {
    let mut registry = TableRegistry::new();
    registry.register::<SettlementTable>().unwrap();
    for name in ["", "a/b"] {
        assert!(matches!(
            registry.declare_content_kind(name),
            Err(SaveError::Registry(_))
        ));
    }
    registry.declare_content_kind("rule").unwrap();
    // Declared, but no ids given: saving refuses.
    let error = encode_snapshot(
        &world(&ROWS).snapshot(),
        &SimResume::default(),
        &identity(),
        &registry,
        &SaveOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(error, SaveError::Registry(_)), "{error}");
}

#[test]
fn other_content_is_refused_for_an_undeclared_engine_content_column() {
    // The ids are the same, so only the fingerprint says the content differs,
    // and no id table says whether the index a group holds still means what it
    // did: an undeclared column must not load without a word.
    let registry = |declared: bool| {
        let mut registry = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
        registry.register::<GroupTable>().unwrap();
        if declared {
            registry
                .declare_content_ref("group", "def", "faith")
                .unwrap();
        }
        registry
    };
    let mut groups = GroupTable::new();
    groups
        .insert(Group {
            def: 1,
            kind: 0,
            member_table: 0,
        })
        .unwrap();
    let mut held = world(&ROWS);
    held.insert(groups).unwrap();

    let bytes = save(&held, &registry(false));
    load(bytes.clone(), &registry(false)).unwrap();
    let error = load_into_other_content(bytes, &registry(false)).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { reason, .. } if reason.contains("`group.def`")),
        "{error}"
    );
    load_into_other_content(save(&held, &registry(true)), &registry(true)).unwrap();

    // The event tables are the engine's too: without the event declarations
    // nothing declares their `def`.
    let events = || {
        let mut registry = registry_with(&["a", "b", "c"], &["x", "y"], &[]);
        registry
            .register::<EventHistoryTable>()
            .unwrap()
            .register::<PendingChoiceTable>()
            .unwrap();
        registry
    };
    let mut held = world(&ROWS);
    held.insert(EventHistoryTable::new()).unwrap();
    held.insert(PendingChoiceTable::new()).unwrap();
    let error = load_into_other_content(save(&held, &events()), &events()).unwrap_err();
    assert!(error.to_string().contains("`event_history.def`"), "{error}");
}
