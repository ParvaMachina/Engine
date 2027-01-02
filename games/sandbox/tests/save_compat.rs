//! Saves of earlier milestones load (ADR-018). The M1 save: the migration step,
//! what it changes and what it keeps, and the M1 map's provinces the carried rows
//! rely on. The M3a save: the orders of the AI that wait in its queue name their
//! system by key after the migration, and follow changed content and moved rows.
//! The M3a replay no longer reproduces.
//!
//! The fixtures were written by their milestones and are never regenerated.

mod common;

use std::path::PathBuf;

use common::*;
use parva_cli::{BoxError, Game, SimStart};
use parva_content::ContentDb;
use parva_det::StableHasher;
use parva_save::{
    Codec, Expect, Limits, LoadedSave, ManifestEntry, MigrationOp, MigrationStep, SaveIdentity,
    SaveOptions, SystemNaming, TableRegistry, encode_sim, load_save_file, read_save_header,
    write_save_file,
};
use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Command, CommandOutcome, CommandSource,
    EventHistoryTable, EventKind, InternalEnvelope, RowId, Schedule, Sim, SystemError, SystemKey,
    SystemSpec, TickError, World,
};
use sandbox::SandboxGame;
use sandbox::sim::assemble;
use sandbox::sim::commands::{DeclareWar, MoveArmy};
use sandbox::sim::events::{EVENT_M1_CONTENT, M1_EVENT_IDS};
use sandbox::sim::map::graph;
use sandbox::sim::tables::{ArmyTable, CountryId, CountryTable, ProvinceId};

/// The world hash of the M1 save, as its header records it.
const M1_HASH: u64 = 0x81b1_d755_8a76_294d;
/// The world hash of the M1 save brought to the current schema. It moved with
/// the columns and tables of M3b's AI (`0x3afd_a9bb_6f10_799f` before) and with
/// those of the economy (`0x36a7_5045_42ff_b596` before).
const MIGRATED_HASH: u64 = 0xb475_c714_95fe_6028;
/// The same world as the game resumes it: its economy made, its army summaries
/// worked out and its frames filled, none of which a migration step can say. It
/// moved with the content of the economy's cycle
/// (`0xa41b_8356_48e0_f9ea` before) and with the weaving sheds of every
/// province (`0x07ce_738c_618e_f1c4` before).
const RESUMED_HASH: u64 = 0xe24d_27cf_1893_771a;
/// The world hash after two more years of the migrated save. It moved with the
/// system keys of M3b (`0xc98f_a750_a12c_db96` before), with its AI
/// (`0xb65b_ae0b_58bf_9ab9` before) and with the economy of M4a
/// (`0x47ed_c10b_3e3e_ad92` before its tables, `0xc0c7_6568_985c_543e` before
/// its cycle, `0xe453_83c4_8574_ca3e` before the AI invested,
/// `0x29c4_6500_00b8_fcca` before the balance of the economy,
/// `0x6435_e3ef_bccb_bac1` before M4b's new gold and plague).
const CONTINUED_HASH: u64 = 0xc8bf_016d_e2dd_a6f2;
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
    assert_eq!((report.from_schema, report.to_schema), (1, 5));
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
        ManifestEntry::ColumnAdded {
            table: "province".to_owned(),
            column: "garrison_strength".to_owned(),
        },
        ManifestEntry::ColumnAdded {
            table: "country".to_owned(),
            column: "army_strength".to_owned(),
        },
        ManifestEntry::ColumnAdded {
            table: "province_frames".to_owned(),
            column: "population".to_owned(),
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
        "ai_goal",
        "ai_memory",
        "province_frames",
        "country_frames",
        "market",
        "market_good",
        "cohort",
        "workplace",
        "market_good_frames",
        "ledger_external",
        "ledger_line",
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
    assert_eq!(hash, hex(RESUMED_HASH));
    let again = load(&dir.join("migrated.prvs"), &db);
    assert!(again.migration.is_none(), "it is a current save now");
    assert_eq!(again.world.hash(), RESUMED_HASH);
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
    registry.set_save_schema(6).expect("a later schema");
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

// --- the orders of an M3a save (ADR-018) -------------------------------------------

fn m3a_fixture() -> PathBuf {
    manifest_dir().join("tests/fixtures/m3a/seed1.prvs")
}

/// A queued order by what it means, whatever rows its countries stand in.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Meaning {
    War {
        aggressor: u32,
        target: u32,
    },
    March {
        owner: u32,
        army: u64,
        destination: ProvinceId,
    },
}

fn tag_of(world: &World, id: CountryId) -> u32 {
    world
        .table::<CountryTable>()
        .and_then(|countries| countries.get_tag(id))
        .expect("a country")
}

fn decoded<C: Command>(payload: &[u8]) -> C {
    C::decode(&mut ByteReader::new(payload)).expect("the payload decodes")
}

/// The orders waiting in the queue of `world`: what each asks, the country its
/// issuer speaks for, and the envelope as it is.
fn waiting_orders(world: &World) -> Vec<(Meaning, u32, InternalEnvelope)> {
    world
        .events()
        .iter()
        .filter(|event| event.kind == EventKind::INTERNAL_COMMAND)
        .map(|event| {
            let envelope = InternalEnvelope::decode(event.payload).expect("an envelope");
            let slot = (envelope.issuer.0 & !(1 << 31)) - 1;
            let speaker = tag_of(world, CountryId::new(slot, 0));
            let meaning = if envelope.kind == DeclareWar::KIND {
                let war: DeclareWar = decoded(&envelope.payload);
                Meaning::War {
                    aggressor: tag_of(world, war.aggressor),
                    target: tag_of(world, war.target),
                }
            } else {
                assert_eq!(envelope.kind, MoveArmy::KIND);
                let march: MoveArmy = decoded(&envelope.payload);
                let owner = world
                    .table::<ArmyTable>()
                    .and_then(|armies| armies.get(march.army))
                    .expect("the army")
                    .owner;
                Meaning::March {
                    owner: tag_of(world, owner),
                    army: march.army.to_raw(),
                    destination: march.destination,
                }
            };
            (meaning, speaker, envelope)
        })
        .collect()
}

/// The base content with one more event at the head of the list, so that every
/// event has another index.
fn content_with_a_new_event(dir: &std::path::Path) -> PathBuf {
    const NEW_EVENT: &str = r#"    { "kind": "event", "id": "a_new_event",
      "data": {
        "title": "event.war_fever.title",
        "scope": "actor",
        "triggered_only": true,
        "immediate": [{ "op": "add", "target": "actor.stability", "value": "1" }],
      } },
"#;
    let layer = dir.join("base");
    std::fs::create_dir_all(&layer).expect("the layer directory");
    for entry in std::fs::read_dir(base_layer()).expect("the base layer") {
        let path = entry.expect("an entry").path();
        // The content files are at the top; `l10n/` holds no content.
        if path.is_file() {
            let name = path.file_name().expect("a file name");
            std::fs::copy(&path, layer.join(name)).expect("the file is copied");
        }
    }
    let events = layer.join("events.jsonc");
    let text = std::fs::read_to_string(&events).expect("the events read");
    let changed = text.replacen(
        "\"definitions\": [\n",
        &format!("\"definitions\": [\n{NEW_EVENT}"),
        1,
    );
    assert_ne!(changed, text);
    std::fs::write(&events, changed).expect("the events are written");
    layer
}

/// The registry of `db` with one more step: the countries in the reverse order.
fn registry_that_turns_the_countries(db: &ContentDb, world: &World) -> TableRegistry {
    let countries = world.table::<CountryTable>().expect("the countries");
    let mut keys: Vec<u64> = countries
        .ids()
        .filter_map(|id| countries.get_tag(id))
        .map(u64::from)
        .collect();
    keys.reverse();
    let mut registry = SandboxGame
        .content_registry(db)
        .expect("the registry builds");
    registry
        .set_save_schema(6)
        .expect("a later schema")
        .add_migration(MigrationStep {
            from: 5,
            to: 6,
            ops: vec![MigrationOp::RemapRows {
                table: "country".to_owned(),
                key_column: "tag".to_owned(),
                keys,
            }],
        })
        .expect("the step is added");
    registry
}

#[test]
fn the_pending_orders_of_m3a_name_their_system_by_key() {
    let db = base_db();
    let loaded = load(&m3a_fixture(), &db);
    let orders = waiting_orders(&loaded.world);
    assert_eq!(orders.len(), 3);
    for (_, _, envelope) in &orders {
        assert_eq!(envelope.system, SystemKey::of("ai").0);
    }
    let report = loaded.migration.expect("an M3a save is migrated");
    assert_eq!((report.from_schema, report.to_schema), (2, 5));
    assert_eq!(report.migrated_hash, loaded.world.hash());
    assert!(
        report
            .manifest
            .contains(&ManifestEntry::QueuedCommandsKeyed { count: 3 })
    );
    assert_eq!(report.unlisted_changes(), Vec::<(String, String)>::new());

    let mut sim = SandboxGame
        .build_sim(
            &db,
            SEED,
            SimStart::Loaded {
                world: loaded.world,
            },
        )
        .expect("the simulation builds");
    sim.step().expect("a day runs");
    let asked: Vec<(&str, CommandOutcome)> = sim
        .command_log()
        .sourced()
        .filter_map(|(record, source)| match source {
            CommandSource::Internal { system } => {
                let name = sim.systems().by_key(system).expect("a system").name();
                Some((name, record.outcome.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(asked, vec![("ai", CommandOutcome::Applied); 3]);
}

#[test]
fn the_replay_of_m3a_diverges_on_this_build() {
    let replay = manifest_dir().join("tests/fixtures/m3a/seed1.prvr");
    let read = parva_save::read_replay_file(&replay, &Limits::default()).expect("it reads");
    assert!(!read.derived.is_empty(), "the AI sent orders");
    assert_eq!(
        read.derived_naming,
        SystemNaming::RegistrationIndex,
        "an M3a file is not taken for one that holds keys"
    );
    // It was recorded with the content of M3a, which has no AI profiles.
    let out = sandbox(&["replay", text(&replay), "--format", "json"]);
    assert_eq!(out.code, parva_cli::exit::CONTAINER, "{}", out.stdout);
    assert_eq!(document(&out)["error"]["code"], "save.identity_mismatch");
    let out = sandbox(&[
        "replay",
        text(&replay),
        "--ignore-identity",
        "--format",
        "json",
    ]);
    assert_eq!(out.code, parva_cli::exit::DIVERGED, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["error"]["code"], "replay.diverged", "{value}");
    // Already the first day: the world has tables M3a's did not.
    assert_eq!(value["result"]["divergence"]["tick"], 0, "{value}");
}

#[test]
fn the_pending_orders_of_m3a_go_to_the_right_rows_of_changed_content() {
    let dir = scratch("compat_m3a");
    let base = base_db();
    let changed = build_db(&[content_with_a_new_event(&dir)]);
    let original = load(&m3a_fixture(), &base);
    let asked = waiting_orders(&original.world);
    assert_eq!(asked.len(), 3);

    let registry = registry_that_turns_the_countries(&changed, &original.world);
    let moved = load_save_file(
        &m3a_fixture(),
        &registry,
        &expect_current(&changed),
        &Limits::default(),
    )
    .unwrap_or_else(|error| panic!("the save loads: {error}"));
    let carried = waiting_orders(&moved.world);
    let meanings = |orders: &[(Meaning, u32, InternalEnvelope)]| {
        orders
            .iter()
            .map(|(meaning, speaker, _)| (meaning.clone(), *speaker))
            .collect::<Vec<_>>()
    };
    assert_eq!(meanings(&carried), meanings(&asked));
    for ((_, _, before), (_, _, after)) in asked.iter().zip(&carried) {
        assert_ne!(before.issuer, after.issuer, "the countries did move");
        // A declaration of war names two countries; a march names none.
        assert_eq!(
            before.payload != after.payload,
            before.kind == DeclareWar::KIND,
            "{}",
            before.kind
        );
    }

    // They run as they would have, on the rows their countries are in now.
    let mut sim = SandboxGame
        .build_sim(&changed, SEED, SimStart::Loaded { world: moved.world })
        .expect("the simulation builds");
    sim.step().expect("a day runs");
    let outcomes: Vec<CommandOutcome> = sim
        .command_log()
        .sourced()
        .filter(|(_, source)| *source != CommandSource::External)
        .map(|(record, _)| record.outcome.clone())
        .collect();
    assert_eq!(outcomes, vec![CommandOutcome::Applied; 3]);
    let world = sim.world();
    let countries = world.table::<CountryTable>().expect("the countries");
    let armies = world.table::<ArmyTable>().expect("the armies");
    for (meaning, _, _) in &asked {
        match meaning {
            Meaning::War { aggressor, target } => {
                let side = countries
                    .ids()
                    .find(|id| countries.get_tag(*id) == Some(*aggressor))
                    .expect("the aggressor");
                assert_eq!(countries.get_at_war(side), Some(true));
                let enemy = countries.get_enemy(side).expect("an enemy");
                assert_eq!(countries.get_tag(enemy), Some(*target));
            }
            Meaning::March {
                owner,
                army,
                destination,
            } => {
                let army = armies
                    .ids()
                    .find(|id| id.to_raw() == *army)
                    .expect("the army");
                let army = armies.get(army).expect("the army");
                assert_eq!(countries.get_tag(army.owner), Some(*owner));
                assert_eq!(army.destination, *destination);
            }
        }
    }
}

#[test]
fn an_m3a_save_runs_for_a_year() {
    let dir = scratch("compat_m3a_year");
    let fixture = m3a_fixture();
    let out = sandbox(&[
        "run",
        "--headless",
        "--from-save",
        text(&fixture),
        "--years",
        "1",
        "--data-dir",
        text(&dir),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
}

#[test]
fn an_m3a_save_runs_in_changed_content_from_the_command_line() {
    let dir = scratch("compat_m3a_run");
    let changed = content_with_a_new_event(&dir);
    let fixture = m3a_fixture();
    let out = sandbox(&[
        "run",
        "--headless",
        "--from-save",
        text(&fixture),
        "--content",
        text(&changed),
        "--ticks",
        "30",
        "--data-dir",
        text(&dir),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_eq!(document(&out)["result"]["content_changed"], true);
}
