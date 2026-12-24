//! A save of M1 loads into M2 (ADR-018): the migration step, what it changes and
//! what it keeps, and the M1 map's provinces the carried rows rely on.
//!
//! The fixture was written by M1 and is never regenerated.

mod common;

use std::path::PathBuf;

use common::*;
use parva_cli::{BoxError, Game, SimStart};
use parva_content::ContentDb;
use parva_det::StableHasher;
use parva_save::{
    Codec, Expect, Limits, LoadedSave, ManifestEntry, SaveIdentity, SaveOptions, encode_sim,
    load_save_file, read_save_header, write_save_file,
};
use parva_sim::{
    Access, ApplyCtx, CanonWriter, EventHistoryTable, RowId, Schedule, Sim, SystemError,
    SystemSpec, TickError,
};
use sandbox::SandboxGame;
use sandbox::sim::assemble;
use sandbox::sim::events::{EVENT_M1_CONTENT, M1_EVENT_IDS};
use sandbox::sim::map::graph;
use sandbox::sim::tables::CountryTable;

/// The world hash of the M1 save, as its header records it.
const M1_HASH: u64 = 0x81b1_d755_8a76_294d;
/// The world hash of the M1 save brought to M2.
const MIGRATED_HASH: u64 = 0x3afd_a9bb_6f10_799f;
/// The world hash after two more years of the migrated save.
const CONTINUED_HASH: u64 = 0xc98f_a750_a12c_db96;
/// The stable hash of the ids and keys of the provinces of M1's map.
const M1_PROVINCE_KEYS_HASH: u64 = 0x9280_7d17_4785_611e;

fn fixture() -> PathBuf {
    manifest_dir().join("tests/fixtures/m1/seed1-y10.prvs")
}

fn expect_current(db: &ContentDb) -> Expect {
    Expect {
        game_id: Some("sandbox".to_owned()),
        content_fingerprint: Some(*db.fingerprint().as_bytes()),
        map_fingerprint: Some(SandboxGame.map_fingerprint()),
    }
}

fn load(path: &std::path::Path, db: &ContentDb) -> LoadedSave {
    let registry = SandboxGame
        .content_registry(db)
        .expect("the registry builds");
    load_save_file(path, &registry, &expect_current(db), &Limits::default())
        .unwrap_or_else(|error| panic!("the save loads: {error}"))
}

#[test]
fn the_map_keeps_the_provinces_of_m1() {
    let graph = graph().expect("the map decodes");
    let mut hasher = StableHasher::new();
    for province in graph.provinces() {
        hasher.write(&province.id.0.to_le_bytes());
        hasher.write(province.key.as_bytes());
        hasher.write(&[0]);
    }
    assert_eq!(graph.provinces().len(), 710);
    assert_eq!(hasher.finish(), M1_PROVINCE_KEYS_HASH);
}

#[test]
fn the_migration_changes_what_it_lists_and_carries_the_rest() {
    let db = base_db();
    let header = read_save_header(&fixture(), &Limits::default()).expect("the header reads");
    assert_eq!(header.world_hash, M1_HASH);

    let loaded = load(&fixture(), &db);
    let report = loaded.migration.expect("an M1 save is migrated");
    assert_eq!((report.from_schema, report.to_schema), (1, 2));
    assert_eq!(report.source_hash, M1_HASH);
    assert_eq!(report.migrated_hash, loaded.world.hash());
    assert_eq!(report.migrated_hash, MIGRATED_HASH, "the migrated world");
    assert!(report.content_fingerprint_accepted);
    assert!(report.map_fingerprint_accepted);
    assert_eq!(report.unlisted_changes(), Vec::<(String, String)>::new());

    let mut expected = vec![
        ManifestEntry::TableDropped("setup".to_owned()),
        ManifestEntry::ColumnAdded {
            table: "country".to_owned(),
            column: "treasury_history".to_owned(),
        },
    ];
    for table in [
        "opinion",
        "event_history",
        "pending_choice",
        "process",
        "cooldown",
        "group",
        "group_member",
        "template_origin",
    ] {
        expected.push(ManifestEntry::TableAdded(table.to_owned()));
    }
    for entry in &expected {
        assert!(report.manifest.contains(entry), "{entry:?}");
    }

    // Every column of M1 that stays holds what it held.
    let mut carried = 0;
    for (column, before) in &report.roots_before {
        if column.0 == "setup" {
            continue;
        }
        assert_eq!(report.roots_after.get(column), Some(before), "{column:?}");
        carried += 1;
    }
    assert!(carried > 20, "{carried} columns");
}

#[test]
fn the_events_of_m1_are_still_in_the_content() {
    // The queue of an M1 save names an event by its index in M1, which
    // `M1_EVENT_IDS` turns into an id: the ids have to stay, wherever they are.
    let db = base_db();
    let events = db.events().expect("the events");
    for id in M1_EVENT_IDS {
        assert!(events.index_of(id).is_some(), "`{id}` is gone");
    }
}

/// Runs the migrated fixture on for `args`, writing a save to `out`, and returns
/// the final hash.
fn run_on_from_fixture(dir: &std::path::Path, args: &[&str], out: &str) -> String {
    let fixture = fixture();
    let save = dir.join(out);
    let mut all = vec![
        "run",
        "--headless",
        "--from-save",
        text(&fixture),
        "--data-dir",
        text(dir),
        "--save-out",
        text(&save),
        "--format",
        "json",
    ];
    all.extend_from_slice(args);
    let out = sandbox(&all);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    value["result"]["final_hash"]
        .as_str()
        .expect("a hash")
        .to_owned()
}

fn hex(hash: u64) -> String {
    format!("0x{hash:016x}")
}

#[test]
fn a_migrated_world_saves_and_loads() {
    let dir = scratch("compat_resave");
    let db = base_db();
    let hash = run_on_from_fixture(&dir, &["--ticks", "0"], "migrated.prvs");
    assert_eq!(hash, hex(MIGRATED_HASH));
    let again = load(&dir.join("migrated.prvs"), &db);
    assert!(again.migration.is_none(), "it is an M2 save now");
    assert_eq!(again.world.hash(), MIGRATED_HASH);
    assert_eq!(again.header.tick, 3652);
}

#[test]
fn a_migrated_world_runs_on_the_same_way_every_time() {
    let dir = scratch("compat_continue");
    let first = run_on_from_fixture(&dir, &["--years", "2"], "first.prvs");
    let second = run_on_from_fixture(&dir, &["--years", "2"], "second.prvs");
    assert_eq!(first, second);
    assert_eq!(first, hex(CONTINUED_HASH));
}

#[test]
fn a_save_of_a_later_schema_is_refused() {
    let dir = scratch("compat_future");
    let db = base_db();
    let sim = new_sim(&db, SEED);
    let mut registry = SandboxGame.table_registry().expect("the registry builds");
    registry.set_save_schema(3).expect("a later schema");
    let identity = SaveIdentity {
        game_id: "sandbox".to_owned(),
        game_version: SandboxGame.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: SandboxGame.map_fingerprint(),
    };
    let options = SaveOptions {
        codec: Codec::Zstd,
        limits: Limits::default(),
    };
    let bytes = encode_sim(&sim, &identity, &registry, &options).expect("the save encodes");
    let file = dir.join("later.prvs");
    write_save_file(&file, &bytes).expect("the save is written");

    let out = sandbox(&[
        "run",
        "--from-save",
        text(&file),
        "--ticks",
        "1",
        "--data-dir",
        text(&dir),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 5, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["error"]["code"], "save.invalid", "{value}");
}

/// Queues, on the second day, the effects M1 had drawn: a harvest failure in
/// Italy.
fn queue_m1_event(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if ctx.tick() != 1 {
        return Ok(());
    }
    let tag = sandbox::sim::setup::pack_tag("ita")
        .ok_or_else(|| SystemError::Failed("no tag".to_owned()))?;
    let countries = ctx.table::<CountryTable>()?;
    let Some(italy) = countries
        .ids()
        .find(|id| countries.get_tag(*id) == Some(tag))
    else {
        return Ok(());
    };
    let mut payload = CanonWriter::new_vec();
    payload.write_u32(0).write_u64(italy.to_raw());
    let due = ctx.tick() + 1;
    ctx.schedule_event(due, 0, EVENT_M1_CONTENT, payload.into_inner())?;
    Ok(())
}

fn sim_with_a_queued_m1_event(db: &ContentDb) -> Result<Sim, BoxError> {
    let (mut builder, world) = assemble(
        db,
        SEED,
        SimStart::New {
            scenario: parva_cli::DEFAULT_SCENARIO,
        },
    )?;
    builder.add_system(SystemSpec::exclusive(
        "queue_m1_event",
        Schedule::daily(),
        Access::new()
            .read::<CountryTable>()
            .schedules(&[EVENT_M1_CONTENT]),
        queue_m1_event,
    ))?;
    Ok(builder.build(world)?)
}

#[test]
fn a_content_event_m1_left_in_the_queue_still_happens() -> Result<(), TickError> {
    let db = base_db();
    let harvest = db.events().and_then(|set| set.index_of("harvest_failure"));
    let italy_harvests = |sim: &Sim| {
        let snapshot = sim.snapshot();
        let italy = country(&snapshot, "ita").to_raw();
        let history = snapshot
            .table::<EventHistoryTable>()
            .expect("the event history");
        history
            .ids()
            .filter(|id| history.get_def(*id) == harvest)
            .filter(|id| history.get_scope(*id) == Some(italy))
            .count()
    };
    let mut plain = new_sim(&db, SEED);
    let mut queued = sim_with_a_queued_m1_event(&db).expect("the simulation builds");
    plain.run_until(5)?;
    queued.run_until(5)?;
    assert_eq!(italy_harvests(&plain), 0);
    assert_eq!(italy_harvests(&queued), 1);
    Ok(())
}
