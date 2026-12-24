//! The engine's tag-named row references (`process.owner`, `cooldown.owner`,
//! `group_member.member`, `template_origin.owner`) follow the rows of the tables
//! they point at when a load renumbers them, and the content indices the
//! framework tables hold follow a change of content.

use std::collections::BTreeMap;

use parva_save::{
    Expect, Limits, LoadedSave, ManifestEntry, MigrationOp, MigrationStep, SaveError, SaveIdentity,
    SaveOptions, SimResume, TableRegistry, encode_snapshot, load_save,
};
use parva_sim::{
    CellValue, Cooldown, CooldownTable, Fx, Group, GroupId, GroupMember, GroupMemberTable,
    GroupTable, Process, ProcessTable, RawRef, RowRefColumn, Table, TableTag, TagSource,
    TemplateOrigin, TemplateOriginTable, World,
};

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
struct Province {
    key: u32,
}

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Static)]
struct Country {
    key: u32,
}

/// The rows a game has: the keys say which row is which, in slot order.
#[derive(Clone, Copy)]
struct Setup {
    provinces: [u32; 3],
    countries: [u32; 3],
    /// The `kind` of each group, in slot order (group 1 holds provinces, group 2
    /// countries).
    groups: [u32; 2],
}

const OLD: Setup = Setup {
    provinces: [10, 20, 30],
    countries: [1, 2, 3],
    groups: [1, 2],
};
const NEW: Setup = Setup {
    provinces: [20, 30, 10],
    countries: [3, 1, 2],
    groups: [2, 1],
};

impl Setup {
    fn province(&self, key: u32) -> u32 {
        self.provinces.iter().position(|k| *k == key).unwrap() as u32
    }

    fn country(&self, key: u32) -> u32 {
        self.countries.iter().position(|k| *k == key).unwrap() as u32
    }

    fn group(&self, kind: u32) -> GroupId {
        GroupId::new(
            self.groups.iter().position(|k| *k == kind).unwrap() as u32,
            0,
        )
    }

    fn reorder(&self) -> MigrationStep {
        let keys = |keys: &[u32]| keys.iter().map(|key| u64::from(*key)).collect();
        MigrationStep {
            from: 1,
            to: 2,
            ops: vec![
                MigrationOp::RemapRows {
                    table: "province".into(),
                    key_column: "key".into(),
                    keys: keys(&self.provinces),
                },
                MigrationOp::RemapRows {
                    table: "country".into(),
                    key_column: "key".into(),
                    keys: keys(&self.countries),
                },
                MigrationOp::RemapRows {
                    table: "group".into(),
                    key_column: "kind".into(),
                    keys: keys(&self.groups),
                },
            ],
        }
    }
}

/// A packed raw id: generation in the high half, slot in the low one.
fn raw(slot: u32, generation: u32) -> u64 {
    (u64::from(generation) << 32) | u64::from(slot)
}

fn tag(table: &str) -> TableTag {
    TableTag::of(table)
}

fn identity() -> SaveIdentity {
    SaveIdentity {
        game_id: "test-game".into(),
        game_version: "0.1.0".into(),
        content_fingerprint: [7; 32],
        map_fingerprint: [9; 32],
    }
}

fn registry(step: Option<MigrationStep>) -> TableRegistry {
    let mut registry = TableRegistry::new();
    registry
        .register::<ProvinceTable>()
        .unwrap()
        .register::<CountryTable>()
        .unwrap()
        .register::<ProcessTable>()
        .unwrap()
        .register::<CooldownTable>()
        .unwrap()
        .register::<GroupTable>()
        .unwrap()
        .register::<GroupMemberTable>()
        .unwrap()
        .register::<TemplateOriginTable>()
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

fn process(owner_table: TableTag, owner: u64, kind: u32) -> Process {
    Process {
        owner_table: owner_table.0,
        owner,
        kind,
        started: 3,
        progress: Fx::from_int(1),
        rate: Fx::from_int(2),
        updated: 4,
        target: Fx::from_int(10),
        due: 9,
        due_seq: 1,
        plan: 1,
    }
}

/// The tables of a world, before they are put in it.
struct Tables {
    provinces: ProvinceTable,
    countries: CountryTable,
    processes: ProcessTable,
    cooldowns: CooldownTable,
    groups: GroupTable,
    members: GroupMemberTable,
    origins: TemplateOriginTable,
}

impl Tables {
    fn into_world(self) -> World {
        let mut world = World::new();
        world.insert(self.provinces).unwrap();
        world.insert(self.countries).unwrap();
        world.insert(self.processes).unwrap();
        world.insert(self.cooldowns).unwrap();
        world.insert(self.groups).unwrap();
        world.insert(self.members).unwrap();
        world.insert(self.origins).unwrap();
        world.set_tick(12);
        world
    }
}

/// The world a game with `setup` has: rows by key, and every framework table
/// holding references to them.
fn world(setup: &Setup) -> World {
    tables(setup).into_world()
}

fn tables(setup: &Setup) -> Tables {
    let mut provinces = ProvinceTable::new();
    for key in setup.provinces {
        provinces.insert(Province { key }).unwrap();
    }
    let mut countries = CountryTable::new();
    for key in setup.countries {
        countries.insert(Country { key }).unwrap();
    }

    let mut processes = ProcessTable::new();
    // Generation 3 is kept as it is; the middle row is built and removed again,
    // so the table has a free slot; the last one has no owner.
    processes
        .insert(process(tag("province"), raw(setup.province(10), 3), 1))
        .unwrap();
    let gone = processes
        .insert(process(tag("country"), raw(setup.country(1), 0), 2))
        .unwrap();
    processes
        .insert(process(tag("country"), raw(setup.country(2), 0), 3))
        .unwrap();
    processes
        .insert(process(tag("province"), raw(u32::MAX, 0), 4))
        .unwrap();
    processes.remove(gone).unwrap();

    let mut cooldowns = CooldownTable::new();
    for (table, slot, key) in [
        ("province", setup.province(20), 5),
        ("country", setup.country(3), 5),
        ("province", setup.province(30), 6),
    ] {
        cooldowns
            .upsert(Cooldown {
                owner: RawRef::from_raw(raw(slot, 0)),
                tagged_key: RawRef::tagged(key, tag(table)),
                ready: 100,
            })
            .unwrap();
    }

    let mut groups = GroupTable::new();
    for kind in setup.groups {
        let (def, member_table) = if kind == 1 {
            (0, tag("province"))
        } else {
            (1, tag("country"))
        };
        groups
            .insert(Group {
                def,
                kind,
                member_table: member_table.0,
            })
            .unwrap();
    }
    let mut members = GroupMemberTable::new();
    for (kind, slot) in [
        (1, setup.province(30)),
        (1, setup.province(10)),
        (2, setup.country(1)),
    ] {
        members
            .upsert(GroupMember {
                group: setup.group(kind),
                member: RawRef::from_raw(raw(slot, 0)),
            })
            .unwrap();
    }

    let mut origins = TemplateOriginTable::new();
    for (table, slot, template) in [
        ("province", setup.province(10), 1),
        ("country", setup.country(2), 0),
    ] {
        origins
            .upsert(TemplateOrigin {
                owner: RawRef::from_raw(raw(slot, 0)),
                tagged_key: RawRef::tagged(0, tag(table)),
                template,
            })
            .unwrap();
    }

    Tables {
        provinces,
        countries,
        processes,
        cooldowns,
        groups,
        members,
        origins,
    }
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

fn assert_is_native(loaded: &LoadedSave, setup: &Setup) {
    let native = world(setup);
    assert!(
        loaded.world.canonical_bytes() == native.canonical_bytes(),
        "the loaded world differs from the native one"
    );
    assert_eq!(loaded.world.hash(), native.hash());
}

#[test]
fn every_row_reference_of_the_framework_tables_follows_the_rows_that_moved() {
    let bytes = save(&world(&OLD), &registry(None));
    let loaded = load(bytes, &registry(Some(NEW.reorder()))).unwrap();

    // Processes, cooldowns, group members and template origins all name the
    // rows they named, in the new numbering; the generation (3) stayed.
    assert_is_native(&loaded, &NEW);
    let processes = loaded.world.table::<ProcessTable>().unwrap();
    let owners: Vec<(u32, u64)> = processes
        .ids()
        .map(|id| {
            (
                processes.get_owner_table(id).unwrap(),
                processes.get_owner(id).unwrap(),
            )
        })
        .collect();
    assert_eq!(
        owners,
        [
            (tag("province").0, raw(NEW.province(10), 3)),
            (tag("country").0, raw(NEW.country(2), 0)),
            (tag("province").0, raw(u32::MAX, 0)),
        ],
        "the same raw id means a province in one row and a country in the next"
    );

    // Both the reference and the columns it was read through are named.
    let report = loaded.migration.as_ref().unwrap();
    for (table, column) in [
        ("process", "owner"),
        ("cooldown", "owner"),
        ("group_member", "member"),
        ("template_origin", "owner"),
    ] {
        assert!(
            report.manifest.iter().any(|entry| matches!(entry,
                ManifestEntry::ColumnMapped { table: t, column: c } if t == table && c == column)),
            "{table}.{column} is in the manifest: {:?}",
            report.manifest
        );
    }
    assert_eq!(report.unlisted_changes(), Vec::<(String, String)>::new());
}

#[test]
fn a_member_follows_the_table_its_group_names_even_when_the_group_moved() {
    // Group 1 holds provinces, group 2 countries, and the groups swap slots: the
    // tag of a member is read through the (rewritten) relation to the moved group.
    let bytes = save(&world(&OLD), &registry(None));
    let loaded = load(bytes, &registry(Some(NEW.reorder()))).unwrap();
    let members = loaded.world.table::<GroupMemberTable>().unwrap();
    let rows: Vec<(u32, u64)> = members
        .ids()
        .map(|id| {
            (
                members.get_group(id).unwrap().index(),
                members.get_member(id).unwrap().raw(),
            )
        })
        .collect();
    let provinces = NEW.group(1).index();
    let countries = NEW.group(2).index();
    assert_eq!(
        rows,
        [
            (provinces, raw(NEW.province(30), 0)),
            (provinces, raw(NEW.province(10), 0)),
            (countries, raw(NEW.country(1), 0)),
        ]
    );
}

#[test]
fn a_save_that_needs_no_renumbering_is_not_touched() {
    let registry = registry(None);
    let original = world(&OLD);
    let loaded = load(save(&original, &registry), &registry).unwrap();
    assert!(loaded.migration.is_none());
    assert_eq!(loaded.world.hash(), original.hash());

    // A step that moves no row leaves the references where they are, too.
    let mut idle = registry_with_idle_step();
    idle.set_save_schema(2).unwrap();
    let loaded = load(save(&original, &registry), &idle).unwrap();
    assert_eq!(loaded.world.hash(), original.hash());
    let report = loaded.migration.unwrap();
    assert!(
        !report
            .manifest
            .iter()
            .any(|entry| matches!(entry, ManifestEntry::ColumnMapped { .. }))
    );
}

fn registry_with_idle_step() -> TableRegistry {
    let mut registry = registry(None);
    registry
        .add_migration(MigrationStep {
            from: 1,
            to: 2,
            ops: Vec::new(),
        })
        .unwrap();
    registry
}

#[test]
fn a_reference_to_a_table_no_tag_names_is_an_error_not_a_pass() {
    let mut stray = tables(&OLD);
    stray.processes = ProcessTable::new();
    stray
        .processes
        .insert(process(tag("fleet"), raw(1, 0), 1))
        .unwrap();
    let bytes = save(&stray.into_world(), &registry(None));
    let error = load(bytes, &registry(Some(NEW.reorder()))).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "row references" && reason.contains("`process.owner` row 0")
                && reason.contains("no table has the tag")),
        "{error}"
    );
}

#[test]
fn members_still_resolve_their_table_when_only_the_member_rows_moved() {
    // The groups keep their slots: the relation of every member still names the
    // group whose tag says which table the member is a row of.
    let mut step = NEW.reorder();
    step.ops
        .retain(|op| !matches!(op, MigrationOp::RemapRows { table, .. } if table == "group"));
    let bytes = save(&world(&OLD), &registry(None));
    let loaded = load(bytes, &registry(Some(step))).unwrap();
    let members = loaded.world.table::<GroupMemberTable>().unwrap();
    let first = members.ids().next().unwrap();
    assert_eq!(
        members.get_member(first).unwrap().raw(),
        raw(NEW.province(30), 0)
    );
}

#[test]
fn two_references_that_end_up_equal_are_a_duplicate_pair_not_a_silent_merge() {
    // A (careless) step that points two cooldowns at the same owner makes their
    // pairs equal: the pair index cannot be rebuilt.
    let mut equal = tables(&OLD);
    equal.cooldowns = CooldownTable::new();
    for owner in [raw(0, 0), raw(1, 0)] {
        equal
            .cooldowns
            .upsert(Cooldown {
                owner: RawRef::from_raw(owner),
                tagged_key: RawRef::tagged(5, tag("province")),
                ready: 1,
            })
            .unwrap();
    }
    let bytes = save(&equal.into_world(), &registry(None));
    let mut step = NEW.reorder();
    step.ops.push(MigrationOp::MapColumn {
        table: "cooldown".into(),
        column: "owner".into(),
        f: |_| CellValue::Id(raw(0, 0)),
    });
    let error = load(bytes, &registry(Some(step))).unwrap_err();
    assert!(
        matches!(&error, SaveError::Restore { table, reason }
            if table == "cooldown" && reason.contains("duplicate pair")),
        "{error}"
    );
}

#[test]
fn a_save_with_pair_keys_that_are_not_relations_round_trips_and_dumps() {
    // `cooldown`, `group_member` and `template_origin` key on `RawRef` cells.
    let registry = registry(None);
    let original = world(&OLD);
    let bytes = save(&original, &registry);
    let dump = parva_save::dump_json(bytes.clone(), &Limits::default()).unwrap();
    let columns = dump["tables"]["cooldown"]["columns"].to_string();
    assert!(columns.contains("tagged_key"), "{columns}");
    let loaded = load(bytes, &registry).unwrap();
    assert!(loaded.world.canonical_bytes() == original.canonical_bytes());
}

// --- content indices the framework tables hold --------------------------------------------

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|id| (*id).to_owned()).collect()
}

/// `registry(None)` with the `template` content kind declared for `group.def` and
/// `template_origin.template` (when `declared`), the ids being `templates`.
fn registry_with_templates(templates: &[&str], declared: bool) -> TableRegistry {
    let mut registry = registry(None);
    registry
        .set_content_ids("template", ids(templates), BTreeMap::new())
        .unwrap();
    if declared {
        registry
            .declare_content_ref("group", "def", "template")
            .unwrap()
            .declare_content_ref("template_origin", "template", "template")
            .unwrap();
    } else {
        registry.declare_content_kind("template").unwrap();
    }
    registry
}

#[test]
fn the_content_indices_of_groups_and_template_origins_follow_the_content_when_declared() {
    // Groups hold index 0 and 1; origins 1 and 0.
    let old = registry_with_templates(&["raid", "levy"], true);
    let bytes = save(&world(&OLD), &old);
    let new = registry_with_templates(&["levy", "raid"], true);
    let loaded = load(bytes, &new).unwrap();
    let groups = loaded.world.table::<GroupTable>().unwrap();
    let defs: Vec<u32> = groups.ids().map(|id| groups.get_def(id).unwrap()).collect();
    assert_eq!(defs, [1, 0]);
    let origins = loaded.world.table::<TemplateOriginTable>().unwrap();
    let templates: Vec<u32> = origins
        .ids()
        .map(|id| origins.get_template(id).unwrap())
        .collect();
    assert_eq!(templates, [0, 1]);
}

#[test]
fn a_load_that_remaps_content_names_the_framework_column_nobody_declared() {
    let old = registry_with_templates(&["raid", "levy"], false);
    let bytes = save(&world(&OLD), &old);
    let error = load(
        bytes.clone(),
        &registry_with_templates(&["levy", "raid"], false),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "content ids" && reason.contains("`group.def`")
                && reason.contains("declare_content_ref")),
        "{error}"
    );
    // The same ids need no remapping, so nothing is refused.
    assert!(load(bytes, &registry_with_templates(&["raid", "levy"], false)).is_ok());
}

// --- a game's own references ---------------------------------------------------------------

#[derive(Table)]
#[table(name = "task", id = TaskId, kind = Dynamic)]
struct Task {
    target_table: u32,
    target: u64,
}

fn tasks(setup: &Setup) -> World {
    let mut world = world(setup);
    let mut tasks = TaskTable::new();
    tasks
        .insert(Task {
            target_table: tag("province").0,
            target: raw(setup.province(20), 0),
        })
        .unwrap();
    world.insert(tasks).unwrap();
    world
}

fn task_column() -> RowRefColumn {
    RowRefColumn {
        table: "task",
        column: "target",
        source: TagSource::Column("target_table"),
        pair_key: false,
    }
}

#[test]
fn a_game_declares_its_own_row_references() {
    let with_tasks = |step: Option<MigrationStep>, declare: bool| {
        let mut registry = registry(step);
        registry.register::<TaskTable>().unwrap();
        if declare {
            registry.declare_row_refs(&[task_column()]).unwrap();
        }
        registry
    };
    let bytes = save(&tasks(&OLD), &with_tasks(None, true));

    let loaded = load(bytes.clone(), &with_tasks(Some(NEW.reorder()), true)).unwrap();
    let native = tasks(&NEW);
    assert!(loaded.world.canonical_bytes() == native.canonical_bytes());

    // Undeclared, the column is the game's own business: it stays as it was.
    let loaded = load(bytes, &with_tasks(Some(NEW.reorder()), false)).unwrap();
    let table = loaded.world.table::<TaskTable>().unwrap();
    let id = table.ids().next().unwrap();
    assert_eq!(table.get_target(id), Some(raw(OLD.province(20), 0)));
}

#[test]
fn declaring_a_row_reference_checks_what_it_declares() {
    let mut registry = registry(None);
    registry.register::<TaskTable>().unwrap();
    let wrong = |column: RowRefColumn| {
        let mut registry = registry.clone();
        registry.declare_row_refs(&[column]).unwrap_err()
    };
    let reason = |error: SaveError| match error {
        SaveError::Registry(reason) => reason,
        other => panic!("{other}"),
    };
    assert!(
        reason(wrong(RowRefColumn {
            table: "ghost",
            ..task_column()
        }))
        .contains("not registered")
    );
    assert!(
        reason(wrong(RowRefColumn {
            column: "target_table",
            ..task_column()
        }))
        .contains("packed row id")
    );
    assert!(
        reason(wrong(RowRefColumn {
            source: TagSource::Column("target"),
            ..task_column()
        }))
        .contains("tag column")
    );
    assert!(
        reason(wrong(RowRefColumn {
            table: "process",
            column: "owner",
            source: TagSource::Column("owner_table"),
            pair_key: false,
        }))
        .contains("already declared")
    );
    // Declared twice: the second one is refused and the registry stays as it was.
    registry.declare_row_refs(&[task_column()]).unwrap();
    assert!(registry.declare_row_refs(&[task_column()]).is_err());
}
