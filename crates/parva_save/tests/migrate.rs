//! Older saves are migrated on load: a chain of steps over the raw document,
//! then the strict restore. The migrated world reaches the state a native one
//! has, what changed is listed by name, and nothing is skipped silently.

mod common;

use std::sync::Arc;

use parva_save::{
    Codec, EventMapContext, Expect, Limits, LoadedSave, ManifestEntry, MigrationOp,
    MigrationReport, MigrationStep, SaveError, SaveOptions, SimResume, TableRegistry,
    encode_container, encode_snapshot, load_save,
};
use parva_sim::{
    Access, ApplyCtx, CellValue, DayCalendar, EventKind, Fx, InternalEnvelope, Issuer, Schedule,
    Sim, SimBuilder, SystemError, SystemKey, SystemSpec, World,
};

use common::*;

/// The game as it was at save schema 1.
mod v1 {
    use parva_sim::{Fx, Table};

    #[derive(Table)]
    #[table(name = "country", id = CountryId, kind = Dynamic)]
    pub struct Country {
        pub treasury: Fx,
        pub tag: u32,
        pub legacy: u32,
    }

    #[derive(Table)]
    #[table(name = "province", id = ProvinceId, kind = Static)]
    pub struct Province {
        #[relation]
        pub owner: CountryId,
        pub size: u32,
    }
}

/// The game at save schema 2: `tag` became `ident`, `legacy` is gone, `treasury`
/// counts in half units, `stability` and the province `pop` (with its history)
/// are new, and there is a table of opinions.
mod v2 {
    use parva_sim::{Fx, Table};

    #[derive(Table)]
    #[table(name = "country", id = CountryId, kind = Dynamic)]
    pub struct Country {
        pub treasury: Fx,
        pub ident: u32,
        pub stability: u32,
    }

    #[derive(Table)]
    #[table(name = "province", id = ProvinceId, kind = Static)]
    pub struct Province {
        #[relation]
        pub owner: CountryId,
        pub size: u32,
        #[history(len = 3, every = "monthly")]
        pub pop: u32,
    }

    #[derive(Table)]
    #[table(name = "opinion", id = OpinionId, kind = Pair, key = (from, to))]
    #[allow(dead_code)] // only its table type is used: the world starts with no opinions
    pub struct Opinion {
        #[relation]
        pub from: CountryId,
        #[relation]
        pub to: CountryId,
        pub value: Fx,
    }
}

const PING: EventKind = EventKind(9);

fn registry_v1() -> TableRegistry {
    let mut registry = TableRegistry::new();
    registry
        .register::<v1::CountryTable>()
        .unwrap()
        .register::<v1::ProvinceTable>()
        .unwrap();
    registry
}

fn double(value: CellValue) -> CellValue {
    match value {
        CellValue::Fx(fx) => CellValue::Fx(fx.saturating_mul_int(2)),
        other => other,
    }
}

fn step_1_to_2() -> MigrationStep {
    MigrationStep {
        from: 1,
        to: 2,
        ops: vec![
            MigrationOp::MapColumn {
                table: "country".into(),
                column: "treasury".into(),
                f: double,
            },
            MigrationOp::RenameColumn {
                table: "country".into(),
                from: "tag".into(),
                to: "ident".into(),
            },
            MigrationOp::DropColumn {
                table: "country".into(),
                column: "legacy".into(),
            },
            MigrationOp::AddColumn {
                table: "country".into(),
                column: "stability".into(),
                default: CellValue::Unsigned(5),
            },
            MigrationOp::AddColumn {
                table: "province".into(),
                column: "pop".into(),
                default: CellValue::Unsigned(7),
            },
            MigrationOp::AddColumn {
                table: "province".into(),
                column: "pop_history".into(),
                default: CellValue::Series(Vec::new()),
            },
            MigrationOp::AddTable {
                table: parva_save::DocTable::from_table(&v2::OpinionTable::new()).unwrap(),
            },
        ],
    }
}

fn registry_v2_with(step: MigrationStep) -> TableRegistry {
    let mut registry = TableRegistry::new();
    registry
        .register::<v2::CountryTable>()
        .unwrap()
        .register::<v2::ProvinceTable>()
        .unwrap()
        .register::<v2::OpinionTable>()
        .unwrap()
        .set_save_schema(2)
        .unwrap()
        .add_migration(step)
        .unwrap();
    registry
}

fn registry_v2() -> TableRegistry {
    registry_v2_with(step_1_to_2())
}

fn world_v1() -> World {
    world_v1_with(true)
}

fn world_v1_with(events: bool) -> World {
    let mut countries = v1::CountryTable::new();
    let ids: Vec<_> = (0..5u32)
        .map(|n| {
            countries
                .insert(v1::Country {
                    treasury: Fx::from_int(10 * i64::from(n)),
                    tag: 100 + n,
                    legacy: n,
                })
                .unwrap()
        })
        .collect();
    countries.remove(ids[2]).unwrap();
    let mut provinces = v1::ProvinceTable::new();
    for n in 0..7u32 {
        provinces
            .insert(v1::Province {
                owner: ids[(n % 5) as usize],
                size: 50 + n,
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(countries).unwrap();
    world.insert(provinces).unwrap();
    world.set_tick(400);
    if events {
        world.schedule_event(500, 0, PING, vec![1, 2, 3]);
        // The engine's own kind, which a migration must leave where it is.
        world.schedule_event(401, 4, EventKind::INTERNAL_COMMAND, vec![9, 9]);
    }
    world
}

/// The same world as the game at schema 2 would have built it.
fn world_v2() -> World {
    world_v2_with(true)
}

fn world_v2_with(events: bool) -> World {
    let mut countries = v2::CountryTable::new();
    let ids: Vec<_> = (0..5u32)
        .map(|n| {
            countries
                .insert(v2::Country {
                    treasury: Fx::from_int(20 * i64::from(n)),
                    ident: 100 + n,
                    stability: 5,
                })
                .unwrap()
        })
        .collect();
    countries.remove(ids[2]).unwrap();
    let mut provinces = v2::ProvinceTable::new();
    for n in 0..7u32 {
        provinces
            .insert(v2::Province {
                owner: ids[(n % 5) as usize],
                size: 50 + n,
                pop: 7,
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(countries).unwrap();
    world.insert(provinces).unwrap();
    world.insert(v2::OpinionTable::new()).unwrap();
    world.set_tick(400);
    if events {
        world.schedule_event(500, 0, PING, vec![1, 2, 3]);
        world.schedule_event(401, 4, EventKind::INTERNAL_COMMAND, vec![9, 9]);
    }
    world
}

fn save(world: &World, registry: &TableRegistry) -> Vec<u8> {
    encode_snapshot(
        &world.snapshot(),
        &SimResume {
            seed: 11,
            applied_seqs: Vec::new(),
        },
        &identity(),
        registry,
        &SaveOptions::default(),
    )
    .unwrap()
}

fn save_v1() -> Vec<u8> {
    save(&world_v1(), &registry_v1())
}

fn load_with(
    bytes: Vec<u8>,
    registry: &TableRegistry,
    expect: &Expect,
) -> Result<LoadedSave, SaveError> {
    load_save(bytes, registry, expect, &Limits::default())
}

fn load_v2(bytes: Vec<u8>) -> LoadedSave {
    load_with(bytes, &registry_v2(), &Expect::default()).unwrap()
}

fn report(loaded: &LoadedSave) -> &MigrationReport {
    loaded.migration.as_ref().expect("the save was migrated")
}

/// The hash of the migrated world. A change to the migration or to the
/// canonical form moves it, which is the point: it is pinned (on every OS the
/// same: the hash is platform-independent).
const MIGRATED_HASH: u64 = 0xf3b149820cf5932d;

#[test]
fn a_save_one_schema_back_is_migrated_to_the_state_a_native_world_has() {
    let old = world_v1();
    let loaded = load_v2(save_v1());

    // (1) the file arrived intact, checked on the old shape before anything ran;
    // (2) the migrated world is the one the new game would have built, with a
    //     hash that is pinned;
    let native = world_v2();
    assert_eq!(report(&loaded).source_hash, old.hash());
    assert!(
        loaded.world.canonical_bytes() == native.canonical_bytes(),
        "the migrated world differs from the native one"
    );
    assert_eq!(loaded.world.hash(), native.hash());
    assert_eq!(loaded.world.hash(), MIGRATED_HASH, "pinned migrated hash");
    assert_ne!(loaded.world.hash(), old.hash(), "the state did change");
    assert_eq!(report(&loaded).migrated_hash, loaded.world.hash());
    assert_eq!(
        (report(&loaded).from_schema, report(&loaded).to_schema),
        (1, 2)
    );

    // The header says what the world is now.
    assert_eq!(loaded.header.save_schema, 2);
    assert_eq!(loaded.header.world_hash, loaded.world.hash());
    assert_eq!(loaded.header.tick, 400);
    assert_eq!(loaded.resume.seed, 11);

    // The queue, the engine's internal kind included, is where it was.
    let events = |world: &World| {
        world
            .events()
            .iter()
            .map(|e| (e.handle, e.kind, e.payload.to_vec()))
            .collect::<Vec<_>>()
    };
    assert_eq!(events(&loaded.world), events(&old));
    assert!(
        events(&loaded.world)
            .iter()
            .any(|(_, kind, payload)| *kind == EventKind::INTERNAL_COMMAND && payload == &[9, 9])
    );
}

#[test]
fn a_migrated_save_saved_again_loads_without_migrating_and_to_the_same_hash() {
    let first = load_v2(save_v1());
    // (3) save the migrated world, load it again.
    let bytes = save(&first.world, &registry_v2());
    let second = load_with(bytes, &registry_v2(), &Expect::default()).unwrap();
    assert!(second.migration.is_none());
    assert_eq!(second.header.save_schema, 2);
    assert_eq!(second.world.hash(), first.world.hash());
    assert_eq!(
        second.world.canonical_bytes(),
        first.world.canonical_bytes()
    );
}

fn grow(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let countries = ctx.table_mut::<v2::CountryTable>()?;
    let ids: Vec<_> = countries.ids().collect();
    for id in ids {
        let stability = countries.get_stability(id).unwrap_or(0);
        countries.set_stability(id, stability + 1);
        let treasury = countries.get_treasury(id).unwrap_or(Fx::ZERO);
        countries.set_treasury(id, treasury + Fx::ONE);
    }
    Ok(())
}

fn sim_around(world: World) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(11);
    builder
        .add_system(SystemSpec::exclusive(
            "grow",
            Schedule::daily(),
            Access::new().write::<v2::CountryTable>(),
            grow,
        ))
        .unwrap();
    builder.build(world).unwrap()
}

#[test]
fn running_on_from_a_migrated_save_is_repeatable_and_matches_a_native_run() {
    // (4) the same save, loaded twice, runs to the same hash, and so does the
    // world a native game would have had.
    let run = |world: World| {
        let mut sim = sim_around(world);
        for _ in 0..40 {
            sim.step().unwrap();
        }
        sim.world().hash()
    };
    // (no queued events here: the test game has no handlers for them)
    let save = || save(&world_v1_with(false), &registry_v1());
    let first = run(load_v2(save()).world);
    let second = run(load_v2(save()).world);
    assert_eq!(first, second);
    assert_eq!(first, run(world_v2_with(false)));
}

#[test]
fn the_report_names_what_changed_and_nothing_else_changed() {
    let loaded = load_v2(save_v1());
    let report = report(&loaded);

    let listed: Vec<String> = report.manifest.iter().map(ToString::to_string).collect();
    assert_eq!(
        listed,
        [
            "rewrote column `country.treasury`",
            "renamed column `country.tag` to `ident`",
            "dropped column `country.legacy`",
            "added column `country.stability`",
            "added column `province.pop`",
            "added column `province.pop_history`",
            "added table `opinion`",
        ]
    );
    assert!(
        report
            .manifest
            .contains(&ManifestEntry::TableAdded("opinion".into()))
    );

    // (projection) every column both versions have, unchanged in type and not
    // named by the manifest, has the same root before and after.
    assert_eq!(report.unlisted_changes(), Vec::<(String, String)>::new());
    for key in [
        ("province", "owner"),
        ("province", "size"),
        ("province", "$generations"),
        ("country", "$generations"),
        ("country", "$links"),
    ] {
        let key = (key.0.to_owned(), key.1.to_owned());
        assert_eq!(
            report.roots_before[&key], report.roots_after[&key],
            "{key:?}"
        );
    }
    // ... and the ones the steps changed did change.
    let treasury = ("country".to_owned(), "treasury".to_owned());
    assert_ne!(
        report.roots_before[&treasury],
        report.roots_after[&treasury]
    );
    // A renamed column keeps its cells, so its root is the one it had.
    assert_eq!(
        report.roots_before[&("country".to_owned(), "tag".to_owned())],
        report.roots_after[&("country".to_owned(), "ident".to_owned())]
    );
}

#[test]
fn a_change_the_manifest_does_not_name_is_reported_as_unlisted() {
    let loaded = load_v2(save_v1());
    let mut forged = report(&loaded).clone();
    let key = ("province".to_owned(), "size".to_owned());
    forged.roots_after.insert(key.clone(), 1);
    assert_eq!(forged.unlisted_changes(), vec![key]);
}

#[test]
fn a_container_version_1_file_reads_as_save_schema_1_and_migrates() {
    // What the first milestone wrote: no save schema in the header.
    let v1_file = rewrite_save(&save_v1(), |_, header| header.format_version = 1);
    let header = parva_save::Container::parse(
        v1_file.clone(),
        parva_save::ContainerKind::Save,
        &Limits::default(),
    )
    .unwrap()
    .header()
    .clone();
    assert_eq!((header.format_version, header.save_schema), (1, 1));

    // A game that is still at schema 1 loads it as it is.
    let same = load_with(v1_file.clone(), &registry_v1(), &Expect::default()).unwrap();
    assert!(same.migration.is_none());
    assert_eq!(same.world.hash(), world_v1().hash());

    // A game at schema 2 migrates it.
    let loaded = load_v2(v1_file);
    assert_eq!(loaded.world.hash(), world_v2().hash());
    assert_eq!(report(&loaded).from_schema, 1);
}

#[test]
fn a_save_from_a_newer_schema_is_unsupported() {
    let mut newer = registry_v1();
    newer.set_save_schema(5).unwrap();
    let bytes = save(&world_v1(), &newer);
    let error = load_with(bytes, &registry_v2(), &Expect::default()).unwrap_err();
    assert!(
        matches!(&error, SaveError::UnsupportedVersion { what, found: 5, supported: 2 }
            if what == "save schema"),
        "{error}"
    );
}

#[test]
fn a_section_from_a_newer_schema_is_unsupported() {
    let bytes = rewrite_save(&save_v1(), |sections, _| {
        section_named(sections, "table/country/col/treasury").schema_version = 9;
    });
    let error = load_with(bytes, &registry_v1(), &Expect::default()).unwrap_err();
    assert!(
        matches!(&error, SaveError::UnsupportedVersion { what, found: 9, supported: 1 }
            if what.contains("table/country/col/treasury")),
        "{error}"
    );
    // Section schema 0 never existed.
    let bytes = rewrite_save(&save_v1(), |sections, _| {
        section_named(sections, "sim/events").schema_version = 0;
    });
    let error = load_with(bytes, &registry_v1(), &Expect::default()).unwrap_err();
    assert!(
        matches!(&error, SaveError::InvalidSectionTable(reason)
            if reason.contains("sim/events") && reason.contains("schema version 0")),
        "{error}"
    );
}

#[test]
fn a_gap_in_the_chain_is_no_migration_path() {
    // Schema 3 is wanted, there is a step 1 -> 2 only.
    let mut registry = registry_v2();
    registry.set_save_schema(3).unwrap();
    let error = load_with(save_v1(), &registry, &Expect::default()).unwrap_err();
    assert!(
        matches!(error, SaveError::NoMigrationPath { from: 1, to: 3 }),
        "{error}"
    );

    // No steps at all.
    let mut bare = TableRegistry::new();
    bare.register::<v2::CountryTable>().unwrap();
    bare.set_save_schema(2).unwrap();
    let error = load_with(save_v1(), &bare, &Expect::default()).unwrap_err();
    assert!(
        matches!(error, SaveError::NoMigrationPath { from: 1, to: 2 }),
        "{error}"
    );
}

#[test]
fn steps_chain_across_several_schemas() {
    // 1 -> 2 as before, then 2 -> 3 which only renames a column.
    let mut registry = registry_v2();
    registry.set_save_schema(3).unwrap();
    registry
        .add_migration(MigrationStep {
            from: 2,
            to: 3,
            ops: Vec::new(),
        })
        .unwrap();
    let loaded = load_with(save_v1(), &registry, &Expect::default()).unwrap();
    assert_eq!(loaded.header.save_schema, 3);
    assert_eq!(loaded.world.hash(), world_v2().hash());
    assert_eq!(
        (report(&loaded).from_schema, report(&loaded).to_schema),
        (1, 3)
    );
    // A step that jumps over a schema is a step like any other.
    let mut jumping = registry_v2();
    jumping.set_save_schema(4).unwrap();
    jumping
        .add_migration(MigrationStep {
            from: 2,
            to: 4,
            ops: Vec::new(),
        })
        .unwrap();
    assert!(load_with(save_v1(), &jumping, &Expect::default()).is_ok());
}

#[test]
fn the_registry_refuses_nonsense_steps() {
    let mut registry = registry_v2();
    for (from, to) in [(0, 1), (2, 2), (3, 2)] {
        assert!(
            matches!(
                registry.add_migration(MigrationStep {
                    from,
                    to,
                    ops: Vec::new()
                }),
                Err(SaveError::Registry(_))
            ),
            "{from} -> {to}"
        );
    }
    assert!(matches!(
        registry.add_migration(step_1_to_2()),
        Err(SaveError::Registry(_))
    ));
    assert!(matches!(
        registry.set_save_schema(0),
        Err(SaveError::Registry(_))
    ));
}

#[test]
fn loading_stays_strict_a_column_is_never_skipped_or_defaulted() {
    // The tables changed but the game still says schema 1: no migration runs,
    // and the unknown and missing columns are an error.
    let mut lax = TableRegistry::new();
    lax.register::<v2::CountryTable>()
        .unwrap()
        .register::<v2::ProvinceTable>()
        .unwrap()
        .register::<v2::OpinionTable>()
        .unwrap();
    let error = load_with(save_v1(), &lax, &Expect::default()).unwrap_err();
    assert!(
        matches!(
            error,
            SaveError::TableMismatch(_) | SaveError::ColumnMismatch { .. }
        ),
        "{error}"
    );

    // A step that forgot to add a column the table declares.
    let mut forgetful = step_1_to_2();
    forgetful
        .ops
        .retain(|op| !matches!(op, MigrationOp::AddColumn { column, .. } if column == "stability"));
    let error = load_with(save_v1(), &registry_v2_with(forgetful), &Expect::default()).unwrap_err();
    assert!(
        matches!(&error, SaveError::ColumnMismatch { table, column, reason }
            if table == "country" && column == "stability" && reason.contains("missing")),
        "{error}"
    );

    // A step that left a column behind the table no longer declares.
    let mut leaving = step_1_to_2();
    leaving
        .ops
        .retain(|op| !matches!(op, MigrationOp::DropColumn { .. }));
    let error = load_with(save_v1(), &registry_v2_with(leaving), &Expect::default()).unwrap_err();
    assert!(
        matches!(&error, SaveError::ColumnMismatch { table, column, .. }
            if table == "country" && column == "legacy"),
        "{error}"
    );

    // A step that forgot the new table.
    let mut no_table = step_1_to_2();
    no_table
        .ops
        .retain(|op| !matches!(op, MigrationOp::AddTable { .. }));
    let error = load_with(save_v1(), &registry_v2_with(no_table), &Expect::default()).unwrap_err();
    assert!(
        matches!(&error, SaveError::TableMismatch(table) if table == "opinion"),
        "{error}"
    );
}

#[test]
fn a_step_that_cannot_apply_is_a_failure_naming_the_step() {
    for op in [
        MigrationOp::DropTable {
            table: "ghost".into(),
        },
        MigrationOp::DropColumn {
            table: "country".into(),
            column: "ghost".into(),
        },
        MigrationOp::RenameColumn {
            table: "country".into(),
            from: "tag".into(),
            to: "treasury".into(),
        },
        MigrationOp::AddColumn {
            table: "country".into(),
            column: "treasury".into(),
            default: CellValue::Fx(Fx::ZERO),
        },
        MigrationOp::DropColumn {
            table: "country".into(),
            column: "$links".into(),
        },
    ] {
        let step = MigrationStep {
            from: 1,
            to: 2,
            ops: vec![op.clone()],
        };
        let error = load_with(save_v1(), &registry_v2_with(step), &Expect::default()).unwrap_err();
        assert!(
            matches!(&error, SaveError::MigrationFailed { step, .. } if step == "1 -> 2"),
            "{op:?}: {error}"
        );
    }

    // A mapping that returns a value of another kind is refused, not wrapped.
    let step = MigrationStep {
        from: 1,
        to: 2,
        ops: vec![MigrationOp::MapColumn {
            table: "country".into(),
            column: "treasury".into(),
            f: |_| CellValue::Bool(true),
        }],
    };
    let error = load_with(save_v1(), &registry_v2_with(step), &Expect::default()).unwrap_err();
    assert!(
        matches!(&error, SaveError::ColumnMismatch { column, .. } if column == "treasury"),
        "{error}"
    );
}

#[test]
fn the_file_is_checked_on_its_old_shape_before_any_step_runs() {
    // A cell changes behind the header's back; every checksum is valid again.
    let tampered = rewrite_save(&save_v1(), |sections, _| {
        section_named(sections, "table/province/col/size").raw[0] ^= 0x01;
    });
    // Even with a step that would fail, the integrity error comes first.
    let mut failing = step_1_to_2();
    failing.ops.insert(
        0,
        MigrationOp::DropTable {
            table: "ghost".into(),
        },
    );
    let error = load_with(tampered, &registry_v2_with(failing), &Expect::default()).unwrap_err();
    let expected = world_v1().hash();
    assert!(
        matches!(error, SaveError::WorldHashMismatch { expected: e, actual } if e == expected && actual != expected),
        "{error}"
    );
}

#[test]
fn a_step_must_accept_old_fingerprints_explicitly() {
    let current = Expect {
        content_fingerprint: Some([8; 32]),
        map_fingerprint: Some([10; 32]),
        ..Expect::default()
    };
    // The save carries [7; 32] and [9; 32]. Nothing accepts them.
    let error = load_with(save_v1(), &registry_v2(), &current).unwrap_err();
    assert!(matches!(error, SaveError::ContentMismatch), "{error}");

    let accepting = |content: [u8; 32], map: [u8; 32]| {
        let mut step = step_1_to_2();
        step.ops.push(MigrationOp::AcceptFingerprints {
            content: vec![[1; 32], content],
            map: vec![map],
        });
        // The queue holds two events; this test is about the fingerprints. The
        // internal command cannot be declared plain, only rewritten by a step.
        step.ops.push(MigrationOp::MapEvents {
            kind: EventKind::INTERNAL_COMMAND.0,
            f: |event, _| Ok(event),
        });
        let mut registry = registry_v2_with(step);
        registry.declare_plain_events(&[PING.0]);
        registry
    };
    // Accepting the wrong content fingerprint changes nothing.
    let error = load_with(save_v1(), &accepting([6; 32], [9; 32]), &current).unwrap_err();
    assert!(matches!(error, SaveError::ContentMismatch), "{error}");
    // The content is accepted, the map is not.
    let error = load_with(save_v1(), &accepting([7; 32], [6; 32]), &current).unwrap_err();
    assert!(matches!(error, SaveError::MapMismatch), "{error}");

    let loaded = load_with(save_v1(), &accepting([7; 32], [9; 32]), &current).unwrap();
    // The migrated header carries the fingerprints the game has now.
    assert_eq!(loaded.header.content_fingerprint, [8; 32]);
    assert_eq!(loaded.header.map_fingerprint, [10; 32]);
    assert!(report(&loaded).content_fingerprint_accepted);
    assert!(report(&loaded).map_fingerprint_accepted);
    assert_eq!(loaded.world.hash(), world_v2().hash());

    // A save made with the current ones needs no acceptance.
    let matching = Expect {
        content_fingerprint: Some([7; 32]),
        map_fingerprint: Some([9; 32]),
        ..Expect::default()
    };
    let loaded = load_with(save_v1(), &registry_v2(), &matching).unwrap();
    assert!(!report(&loaded).content_fingerprint_accepted);
}

#[test]
fn migrating_works_whatever_the_sections_are_compressed_with() {
    for codec in [Codec::Raw, Codec::Zstd, Codec::Lz4] {
        let options = SaveOptions {
            codec,
            ..SaveOptions::default()
        };
        let bytes = encode_snapshot(
            &world_v1().snapshot(),
            &SimResume::default(),
            &identity(),
            &registry_v1(),
            &options,
        )
        .unwrap();
        let loaded = load_with(bytes, &registry_v2(), &Expect::default()).unwrap();
        assert_eq!(loaded.world.hash(), world_v2().hash(), "{codec:?}");
    }
}

// --- reordering rows ----------------------------------------------------------------

mod rows {
    use parva_sim::Table;

    #[derive(Table)]
    #[table(name = "province", id = ProvinceId, kind = Static)]
    pub struct Province {
        pub key: u32,
        pub size: u32,
    }

    #[derive(Table)]
    #[table(name = "army", id = ArmyId, kind = Dynamic)]
    pub struct Army {
        #[relation]
        pub at: ProvinceId,
        pub strength: u32,
    }
}

fn rows_registry(step: Option<MigrationStep>) -> TableRegistry {
    let mut registry = TableRegistry::new();
    registry
        .register::<rows::ProvinceTable>()
        .unwrap()
        .register::<rows::ArmyTable>()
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

fn rows_world(order: &[u32], armies_at: &[(u32, u32)], free_an_army: bool) -> World {
    let mut provinces = rows::ProvinceTable::new();
    let ids: Vec<_> = order
        .iter()
        .map(|key| {
            provinces
                .insert(rows::Province {
                    key: *key,
                    size: key / 10,
                })
                .unwrap()
        })
        .collect();
    let mut armies = rows::ArmyTable::new();
    for (key, strength) in armies_at {
        let at = ids[order.iter().position(|k| k == key).unwrap()];
        let _ = armies.insert(rows::Army {
            at,
            strength: *strength,
        });
    }
    if free_an_army {
        let first = armies.ids().next().unwrap();
        armies.remove(first);
    }
    let mut world = World::new();
    world.insert(provinces).unwrap();
    world.insert(armies).unwrap();
    world
}

fn remap_step(keys: Vec<u64>) -> MigrationStep {
    MigrationStep {
        from: 1,
        to: 2,
        ops: vec![MigrationOp::RemapRows {
            table: "province".into(),
            key_column: "key".into(),
            keys,
        }],
    }
}

#[test]
fn reordered_rows_carry_every_relation_to_them_along() {
    let armies = [(10, 1), (30, 2), (40, 3), (30, 4)];
    let old = rows_world(&[10, 20, 30, 40], &armies, false);
    let bytes = save(&old, &rows_registry(None));

    let new_order = [30u32, 10, 40, 20];
    let loaded = load_with(
        bytes,
        &rows_registry(Some(remap_step(
            new_order.iter().map(|k| u64::from(*k)).collect(),
        ))),
        &Expect::default(),
    )
    .unwrap();
    // What the game builds from the reordered data: provinces in the new order,
    // the same armies standing in the same places.
    let native = rows_world(&new_order, &armies, false);
    assert!(loaded.world.canonical_bytes() == native.canonical_bytes());
    assert_eq!(loaded.world.hash(), native.hash());

    let report = report(&loaded);
    assert!(
        report.manifest.iter().any(|entry| matches!(entry,
            ManifestEntry::RowsRemapped { table, relations }
                if table == "province" && relations == &[("army".to_owned(), "at".to_owned())])),
        "{:?}",
        report.manifest
    );
    // The army table's own cells are not what was named: only `at` moved.
    assert_eq!(report.unlisted_changes(), Vec::<(String, String)>::new());
    let strength = ("army".to_owned(), "strength".to_owned());
    assert_eq!(
        report.roots_before[&strength],
        report.roots_after[&strength]
    );
    let at = ("army".to_owned(), "at".to_owned());
    assert_ne!(report.roots_before[&at], report.roots_after[&at]);
}

#[test]
fn rows_cannot_be_reordered_by_keys_that_do_not_fit() {
    let armies = [(10, 1)];
    let bytes = save(
        &rows_world(&[10, 20, 30], &armies, false),
        &rows_registry(None),
    );
    for (keys, what) in [
        (vec![10, 20], "keys for the"),
        (vec![10, 20, 99], "is not in"),
        (vec![10, 20, 20], "is not in"),
    ] {
        let error = load_with(
            bytes.clone(),
            &rows_registry(Some(remap_step(keys))),
            &Expect::default(),
        )
        .unwrap_err();
        assert!(
            matches!(&error, SaveError::MigrationFailed { reason, .. } if reason.contains(what)),
            "{what}: {error}"
        );
    }

    // Two provinces with the same key cannot be told apart.
    let duplicate = save(
        &rows_world(&[10, 10, 30], &armies, false),
        &rows_registry(None),
    );
    let error = load_with(
        duplicate,
        &rows_registry(Some(remap_step(vec![10, 30, 10]))),
        &Expect::default(),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { reason, .. } if reason.contains("twice")),
        "{error}"
    );

    // A table with a free slot would scramble its free list.
    let mut armies_table = rows::ArmyTable::new();
    let first = armies_table
        .insert(rows::Army {
            at: rows::ProvinceId::new(0, 0),
            strength: 1,
        })
        .unwrap();
    armies_table
        .insert(rows::Army {
            at: rows::ProvinceId::new(0, 0),
            strength: 2,
        })
        .unwrap();
    armies_table.remove(first);
    let mut world = World::new();
    world.insert(rows::ProvinceTable::new()).unwrap();
    world.insert(armies_table).unwrap();
    let bytes = save(&world, &rows_registry(None));
    let step = MigrationStep {
        from: 1,
        to: 2,
        ops: vec![MigrationOp::RemapRows {
            table: "army".into(),
            key_column: "strength".into(),
            keys: vec![2, 1],
        }],
    };
    let error = load_with(bytes, &rows_registry(Some(step)), &Expect::default()).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { reason, .. } if reason.contains("free slots")),
        "{error}"
    );
}

// --- containers other tools build ----------------------------------------------------

#[test]
fn a_hand_built_container_loads_through_the_same_door() {
    // The loader does not care who built the sections.
    let bytes = save_v1();
    let container =
        parva_save::Container::parse(bytes, parva_save::ContainerKind::Save, &Limits::default())
            .unwrap();
    let header = container.header().clone();
    let sections: Vec<_> = header
        .sections
        .iter()
        .map(|entry| {
            parva_save::Section::new(
                entry.name.clone(),
                Codec::Raw,
                container.reader().bytes(&entry.name, u64::MAX).unwrap(),
            )
        })
        .collect();
    let rebuilt = encode_container(header, sections, &Limits::default()).unwrap();
    let loaded = load_with(rebuilt, &registry_v2(), &Expect::default()).unwrap();
    assert_eq!(loaded.world.hash(), world_v2().hash());
}

// --- what a new column holds in a free slot ---------------------------------------------

mod grown {
    pub mod before {
        use parva_sim::{Fx, Table};

        #[derive(Table)]
        #[table(name = "country", id = CountryId, kind = Dynamic)]
        pub struct Country {
            pub treasury: Fx,
        }
    }

    pub mod after {
        use parva_sim::{Fx, Table};

        #[derive(Table)]
        #[table(name = "country", id = CountryId, kind = Dynamic)]
        pub struct Country {
            pub treasury: Fx,
            #[relation]
            pub ally: CountryId,
            #[history(len = 2, every = "monthly")]
            pub mood: Fx,
        }
    }
}

#[test]
fn a_new_column_holds_its_default_in_occupied_slots_and_the_types_default_in_free_ones() {
    use grown::{after, before};

    let mut old = before::CountryTable::new();
    let ids: Vec<_> = (0..4)
        .map(|n| {
            old.insert(before::Country {
                treasury: Fx::from_int(n),
            })
            .unwrap()
        })
        .collect();
    old.remove(ids[1]).unwrap();
    let mut world = World::new();
    world.insert(old).unwrap();
    let mut old_registry = TableRegistry::new();
    old_registry.register::<before::CountryTable>().unwrap();
    let bytes = save(&world, &old_registry);

    let mut new_registry = TableRegistry::new();
    new_registry
        .register::<after::CountryTable>()
        .unwrap()
        .set_save_schema(2)
        .unwrap()
        .add_migration(MigrationStep {
            from: 1,
            to: 2,
            ops: vec![
                MigrationOp::AddColumn {
                    table: "country".into(),
                    column: "ally".into(),
                    // Everyone allied with row 0, generation 0.
                    default: CellValue::Id(0),
                },
                MigrationOp::AddColumn {
                    table: "country".into(),
                    column: "mood".into(),
                    default: CellValue::Fx(Fx::from_int(3)),
                },
                MigrationOp::AddColumn {
                    table: "country".into(),
                    column: "mood_history".into(),
                    default: CellValue::Series(Vec::new()),
                },
            ],
        })
        .unwrap();
    let loaded = load_with(bytes, &new_registry, &Expect::default()).unwrap();

    let mut native = after::CountryTable::new();
    let ids: Vec<_> = (0..4)
        .map(|n| {
            native
                .insert(after::Country {
                    treasury: Fx::from_int(n),
                    ally: after::CountryId::new(0, 0),
                    mood: Fx::from_int(3),
                })
                .unwrap()
        })
        .collect();
    native.remove(ids[1]).unwrap();
    let mut expected = World::new();
    expected.insert(native).unwrap();
    assert!(loaded.world.canonical_bytes() == expected.canonical_bytes());
    assert_eq!(loaded.world.hash(), expected.hash());
}

#[test]
fn damaged_sections_never_get_through_the_migration_and_none_panics() {
    let bytes = save_v1();
    let container = parva_save::Container::parse(
        bytes.clone(),
        parva_save::ContainerKind::Save,
        &Limits::default(),
    )
    .unwrap();
    let sections: Vec<(String, u64)> = container
        .header()
        .sections
        .iter()
        .map(|entry| (entry.name.clone(), entry.raw_len))
        .collect();
    let mut tried = 0;
    for (name, len) in sections {
        for offset in [0, len / 2, len.saturating_sub(1)] {
            if len == 0 {
                continue;
            }
            let broken = rewrite_save(&bytes, |sections, _| {
                section_named(sections, &name).raw[offset as usize] ^= 0x5A;
            });
            let result = load_with(broken, &registry_v2(), &Expect::default());
            assert!(result.is_err(), "{name} byte {offset} went unnoticed");
            tried += 1;
        }
    }
    assert!(tried > 20, "{tried}");

    // A section that is missing, or one too many.
    let missing = rewrite_save(&bytes, |sections, _| {
        sections.retain(|section| section.name != "table/country/col/tag");
    });
    assert!(load_with(missing, &registry_v2(), &Expect::default()).is_err());
    let extra = rewrite_save(&bytes, |sections, _| {
        sections.push(parva_save::Section::new("bogus/extra", Codec::Raw, vec![1]));
    });
    assert!(matches!(
        load_with(extra, &registry_v2(), &Expect::default()),
        Err(SaveError::UnknownSection(_))
    ));
}

// --- queued events ----------------------------------------------------------------------

const AIMED: EventKind = EventKind(5);

/// A queued event whose payload is a province index (and its order key).
fn aimed(world: &mut World, tick: u64, province: u32) {
    world.schedule_event(
        tick,
        u64::from(province),
        AIMED,
        province.to_le_bytes().to_vec(),
    );
}

fn aim_at_the_new_row(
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
    let new = ctx.row("province", old)?;
    event.payload = new.to_le_bytes().to_vec();
    event.order_key = u64::from(new);
    Ok(event)
}

fn rows_with_events() -> (Vec<u8>, [u32; 4], [(u32, u32); 4]) {
    let armies = [(10, 1), (30, 2), (40, 3), (30, 4)];
    let mut world = rows_world(&[10, 20, 30, 40], &armies, false);
    // Province 0 (key 10) then province 2 (key 30), the same tick.
    aimed(&mut world, 50, 0);
    aimed(&mut world, 50, 2);
    (save(&world, &rows_registry(None)), [30, 10, 40, 20], armies)
}

fn rows_registry_with(ops: Vec<MigrationOp>, plain: &[u32]) -> TableRegistry {
    let mut registry = rows_registry(Some(MigrationStep {
        from: 1,
        to: 2,
        ops,
    }));
    registry.declare_plain_events(plain);
    registry
}

fn reorder_op(order: &[u32]) -> MigrationOp {
    MigrationOp::RemapRows {
        table: "province".into(),
        key_column: "key".into(),
        keys: order.iter().map(|key| u64::from(*key)).collect(),
    }
}

#[test]
fn a_queued_event_that_may_point_at_a_moved_row_refuses_the_load() {
    let (bytes, order, _) = rows_with_events();
    let registry = rows_registry_with(vec![reorder_op(&order)], &[]);
    let error = load_with(bytes, &registry, &Expect::default()).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "events" && reason.contains("kind 5") && reason.contains("tick 50")),
        "{error}"
    );
}

#[test]
fn a_plain_event_kind_may_stay_in_the_queue_when_rows_move() {
    let (bytes, order, armies) = rows_with_events();
    let registry = rows_registry_with(vec![reorder_op(&order)], &[5]);
    let loaded = load_with(bytes, &registry, &Expect::default()).unwrap();
    // The events are exactly as they were: the game said they point at nothing.
    let mut native = rows_world(&order, &armies, false);
    aimed(&mut native, 50, 0);
    aimed(&mut native, 50, 2);
    assert!(loaded.world.canonical_bytes() == native.canonical_bytes());
}

#[test]
fn events_are_rewritten_to_follow_the_rows_and_come_back_in_firing_order() {
    let (bytes, order, armies) = rows_with_events();
    let registry = rows_registry_with(
        vec![
            reorder_op(&order),
            MigrationOp::MapEvents {
                kind: AIMED.0,
                f: aim_at_the_new_row,
            },
        ],
        &[],
    );
    let loaded = load_with(bytes, &registry, &Expect::default()).unwrap();

    // Old row 0 (key 10) is row 1 now, old row 2 (key 30) is row 0. Scheduled
    // in the same order, so the sequence numbers are the same; the one at row 0
    // now fires first.
    let mut native = rows_world(&order, &armies, false);
    aimed(&mut native, 50, 1);
    aimed(&mut native, 50, 0);
    assert!(loaded.world.canonical_bytes() == native.canonical_bytes());
    assert_eq!(loaded.world.hash(), native.hash());
    let fired: Vec<_> = loaded
        .world
        .events()
        .iter()
        .map(|e| e.payload.to_vec())
        .collect();
    assert_eq!(
        fired,
        [0u32.to_le_bytes().to_vec(), 1u32.to_le_bytes().to_vec()]
    );

    assert!(
        report(&loaded)
            .manifest
            .contains(&ManifestEntry::EventsMapped { kind: 5, count: 2 })
    );
}

#[test]
fn a_reordering_applied_twice_is_followed_through_both() {
    let (bytes, order, _) = rows_with_events();
    // keys [10,20,30,40] -> [30,10,40,20] -> back to [10,20,30,40]
    let registry = rows_registry_with(
        vec![
            reorder_op(&order),
            reorder_op(&[10, 20, 30, 40]),
            MigrationOp::MapEvents {
                kind: AIMED.0,
                f: aim_at_the_new_row,
            },
        ],
        &[],
    );
    let loaded = load_with(bytes, &registry, &Expect::default()).unwrap();
    let payloads: Vec<_> = loaded
        .world
        .events()
        .iter()
        .map(|e| e.payload.to_vec())
        .collect();
    assert_eq!(
        payloads,
        [0u32.to_le_bytes().to_vec(), 2u32.to_le_bytes().to_vec()]
    );
}

#[test]
fn a_failing_or_careless_event_mapping_is_a_failure_not_a_guess() {
    let (bytes, order, _) = rows_with_events();
    let with = |f: parva_save::EventMapFn| {
        rows_registry_with(
            vec![
                reorder_op(&order),
                MigrationOp::MapEvents { kind: AIMED.0, f },
            ],
            &[],
        )
    };
    let error = load_with(
        bytes.clone(),
        &with(|_, _| Err("no".to_owned())),
        &Expect::default(),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { reason, .. } if reason.contains("tick 50") && reason.contains("no")),
        "{error}"
    );
    let error = load_with(
        bytes.clone(),
        &with(|mut event, _| {
            event.seq += 100;
            Ok(event)
        }),
        &Expect::default(),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { reason, .. } if reason.contains("seq or kind")),
        "{error}"
    );
    // A payload that is not an index of this table is the mapping's own error.
    let error = load_with(
        bytes.clone(),
        &with(|mut event, ctx| {
            event.order_key = u64::from(ctx.row("province", 99)?);
            Ok(event)
        }),
        &Expect::default(),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { reason, .. } if reason.contains("row 99")),
        "{error}"
    );
    // Two mappings for one kind.
    let twice = rows_registry_with(
        vec![
            reorder_op(&order),
            MigrationOp::MapEvents {
                kind: AIMED.0,
                f: aim_at_the_new_row,
            },
            MigrationOp::MapEvents {
                kind: AIMED.0,
                f: aim_at_the_new_row,
            },
        ],
        &[],
    );
    assert!(matches!(
        load_with(bytes, &twice, &Expect::default()),
        Err(SaveError::MigrationFailed { .. })
    ));
}

#[test]
fn queued_events_are_left_alone_when_nothing_they_could_point_at_moved() {
    // The ordinary migration of this file carries events through untouched.
    let loaded = load_v2(save_v1());
    assert!(loaded.world.events().iter().count() == 2);
}

#[test]
fn a_table_the_game_does_not_have_is_an_error_for_event_mappings() {
    let (bytes, order, _) = rows_with_events();
    let with = |f: parva_save::EventMapFn| {
        rows_registry_with(
            vec![
                reorder_op(&order),
                MigrationOp::MapEvents { kind: AIMED.0, f },
            ],
            &[],
        )
    };
    // A misspelled name is an error, whatever the index (even "no row").
    for index in [0, 99, u32::MAX] {
        let error = load_with(
            bytes.clone(),
            &with(match index {
                0 => |mut event, ctx| {
                    event.order_key = u64::from(ctx.row("provnce", 0)?);
                    Ok(event)
                },
                99 => |mut event, ctx| {
                    event.order_key = u64::from(ctx.row("provnce", 99)?);
                    Ok(event)
                },
                _ => |mut event, ctx| {
                    event.order_key = u64::from(ctx.row("provnce", u32::MAX)?);
                    Ok(event)
                },
            }),
            &Expect::default(),
        )
        .unwrap_err();
        assert!(
            matches!(&error, SaveError::MigrationFailed { reason, .. }
                if reason.contains("`provnce`") && reason.contains("not a table of the game")),
            "{index}: {error}"
        );
    }
    // A table of the game that no step reordered keeps its indices.
    let loaded = load_with(
        bytes,
        &with(|mut event, ctx| {
            event.order_key =
                u64::from(ctx.row("army", 3)?) + u64::from(ctx.row("army", u32::MAX)?);
            Ok(event)
        }),
        &Expect::default(),
    )
    .unwrap();
    assert!(
        loaded
            .world
            .events()
            .iter()
            .all(|event| event.handle.order_key == 3 + u64::from(u32::MAX))
    );
}

// --- queued commands that name their system by index (MigrationOp::KeyQueuedCommands) ---

fn order(system: u32) -> InternalEnvelope {
    InternalEnvelope {
        issuer: Issuer(3),
        system,
        overflow: false,
        kind: "test.order".to_owned(),
        payload: vec![1, 2, 3],
    }
}

/// A save of schema 1 with `queued` as the payload of a waiting command, and the
/// registry whose step keys it.
fn save_with_a_queued_command(queued: Vec<u8>) -> (Vec<u8>, TableRegistry) {
    let mut world = world_v1_with(false);
    world.schedule_event(401, 0, EventKind::INTERNAL_COMMAND, queued);
    let mut step = step_1_to_2();
    step.ops.push(MigrationOp::KeyQueuedCommands {
        systems: vec!["first".to_owned(), "second".to_owned()],
    });
    (save(&world, &registry_v1()), registry_v2_with(step))
}

#[test]
fn a_queued_command_names_its_system_by_key_after_the_step() {
    let (bytes, registry) = save_with_a_queued_command(order(1).encode());
    let loaded = load_with(bytes, &registry, &Expect::default()).unwrap();
    let queued: Vec<InternalEnvelope> = loaded
        .world
        .events()
        .iter()
        .filter(|event| event.kind == EventKind::INTERNAL_COMMAND)
        .map(|event| InternalEnvelope::decode(event.payload).unwrap())
        .collect();
    assert_eq!(queued, [order(SystemKey::of("second").0)]);
    let report = report(&loaded);
    assert!(
        report
            .manifest
            .contains(&ManifestEntry::QueuedCommandsKeyed { count: 1 })
    );
    assert_eq!(report.unlisted_changes(), Vec::<(String, String)>::new());
}

#[test]
fn a_queued_command_the_step_cannot_key_refuses_the_load() {
    for (queued, needle) in [
        (order(2).encode(), "names system 2, and the step lists 2"),
        (vec![9, 9], "cannot be read back"),
    ] {
        let (bytes, registry) = save_with_a_queued_command(queued);
        match load_with(bytes, &registry, &Expect::default()) {
            Err(SaveError::MigrationFailed { step, reason }) => {
                assert_eq!(step, "1 -> 2");
                assert!(reason.contains(needle), "{reason}");
            }
            other => panic!("expected a migration failure, got {other:?}"),
        }
    }
}
