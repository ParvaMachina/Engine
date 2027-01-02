//! Entity groups and template origins: engine tables that name rows of any table,
//! keep their pair indexes across a save, and declare their row references so a
//! save can rewrite them.

#![allow(missing_docs)]

mod common;

use std::sync::Arc;

use parva_sim::{
    ApplyCtx, ByteReader, CanonWriter, CellValue, Command, CommandOutcome, DayCalendar,
    DecodeError, Denial, DenialValue, GroupId, GroupMemberTable, GroupTable, Issuer, NO_DEF,
    PayloadError, RefMapper, RowId, RowRefColumn, Sim, SimBuilder, Snapshot, Table, TableTag,
    TagReader, TagSource, TaggedRow, TemplateOriginTable, World, add_framework_tables, framework,
    group_id,
};

use common::parts_of;

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Dynamic)]
pub struct Province {
    pub people: u32,
}

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
pub struct Country {
    pub people: u32,
}

fn world() -> World {
    let mut provinces = ProvinceTable::new();
    let mut countries = CountryTable::new();
    for _ in 0..4 {
        provinces.insert(Province { people: 1 }).unwrap();
        countries.insert(Country { people: 1 }).unwrap();
    }
    let mut world = World::new();
    world.insert(provinces).unwrap();
    world.insert(countries).unwrap();
    add_framework_tables(&mut world).unwrap();
    world
}

fn province(index: u32) -> TaggedRow {
    TaggedRow::of(ProvinceId::new(index, 0))
}

fn country(index: u32) -> TaggedRow {
    TaggedRow::of(CountryId::new(index, 0))
}

fn tag_of(name: &str) -> TableTag {
    TableTag::of(name)
}

/// One operation on groups or origins, so a test can drive the `ApplyCtx` API
/// through commands.
#[derive(Clone, Debug)]
enum Op {
    Create { def: u32, kind: u32, table: u32 },
    Add { group: u64, row: TaggedRow },
    Remove { group: u64, row: u64 },
    Delete { group: u64 },
    Record { row: TaggedRow, template: u32 },
    Forget { row: TaggedRow },
}

struct Do(Op);

impl Command for Do {
    const KIND: &'static str = "test.op";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        match &self.0 {
            Op::Create { def, kind, table } => {
                out.write_u8(0)
                    .write_u32(*def)
                    .write_u32(*kind)
                    .write_u32(*table);
            }
            Op::Add { group, row } => {
                out.write_u8(1)
                    .write_u64(*group)
                    .write_u32(row.table.0)
                    .write_u64(row.raw);
            }
            Op::Remove { group, row } => {
                out.write_u8(2).write_u64(*group).write_u64(*row);
            }
            Op::Delete { group } => {
                out.write_u8(3).write_u64(*group);
            }
            Op::Record { row, template } => {
                out.write_u8(4)
                    .write_u32(row.table.0)
                    .write_u64(row.raw)
                    .write_u32(*template);
            }
            Op::Forget { row } => {
                out.write_u8(5).write_u32(row.table.0).write_u64(row.raw);
            }
        }
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        let row = |input: &mut ByteReader<'_>| -> Result<TaggedRow, DecodeError> {
            Ok(TaggedRow::new(
                TableTag(input.read_u32()?),
                input.read_u64()?,
            ))
        };
        Ok(Do(match input.read_u8()? {
            0 => Op::Create {
                def: input.read_u32()?,
                kind: input.read_u32()?,
                table: input.read_u32()?,
            },
            1 => Op::Add {
                group: input.read_u64()?,
                row: row(input)?,
            },
            2 => Op::Remove {
                group: input.read_u64()?,
                row: input.read_u64()?,
            },
            3 => Op::Delete {
                group: input.read_u64()?,
            },
            4 => {
                let target = row(input)?;
                Op::Record {
                    row: target,
                    template: input.read_u32()?,
                }
            }
            5 => Op::Forget { row: row(input)? },
            _ => return Err(DecodeError::Invalid),
        }))
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let failed = |source: parva_sim::SystemError| {
            Denial::new("op.failed").with_param("why", DenialValue::Text(source.to_string()))
        };
        let changed = match &self.0 {
            Op::Create { def, kind, table } => {
                ctx.create_group(*def, *kind, TableTag(*table))
                    .map_err(failed)?;
                true
            }
            Op::Add { group, row } => ctx.add_member(group_id(*group), *row).map_err(failed)?,
            Op::Remove { group, row } => {
                ctx.remove_member(group_id(*group), *row).map_err(failed)?
            }
            Op::Delete { group } => ctx.delete_group(group_id(*group)).map_err(failed)?,
            Op::Record { row, template } => {
                ctx.record_template_origin(*row, *template)
                    .map_err(failed)?;
                true
            }
            Op::Forget { row } => ctx.forget_template_origin(*row).map_err(failed)?,
        };
        if changed {
            Ok(())
        } else {
            Err(Denial::new("op.nothing_changed"))
        }
    }
}

struct Run {
    sim: Sim,
    seq: u64,
}

impl Run {
    fn new() -> Run {
        let mut b = SimBuilder::new(Arc::new(DayCalendar));
        b.register_command::<Do>().unwrap();
        Run {
            sim: b.build(world()).unwrap(),
            seq: 0,
        }
    }

    /// Runs `op` as a command in its own tick and returns how it ended.
    fn run(&mut self, op: Op) -> CommandOutcome {
        self.sim.submit(Issuer(1), self.seq, Do(op)).unwrap();
        self.seq += 1;
        self.sim.step().unwrap();
        self.sim
            .command_log()
            .records()
            .last()
            .unwrap()
            .outcome
            .clone()
    }

    fn ok(&mut self, op: Op) {
        assert_eq!(self.run(op), CommandOutcome::Applied);
    }

    fn rejected(&mut self, op: Op) -> String {
        match self.run(op) {
            CommandOutcome::Rejected { key } => key,
            CommandOutcome::Applied => panic!("expected a refusal"),
        }
    }

    fn create(&mut self, def: u32, table: &str) -> GroupId {
        self.ok(Op::Create {
            def,
            kind: 1,
            table: tag_of(table).0,
        });
        self.groups().find_def(def).expect("the group exists")
    }

    fn groups(&self) -> &GroupTable {
        self.sim.world().table::<GroupTable>().unwrap()
    }

    fn members(&self) -> &GroupMemberTable {
        self.sim.world().table::<GroupMemberTable>().unwrap()
    }

    fn origins(&self) -> &TemplateOriginTable {
        self.sim.world().table::<TemplateOriginTable>().unwrap()
    }
}

// --- groups ---------------------------------------------------------------------------

#[test]
fn a_group_lists_its_members_in_ascending_row_order() {
    let mut run = Run::new();
    let group = run.create(4, "province");
    for index in [2, 0, 3] {
        run.ok(Op::Add {
            group: group.to_raw(),
            row: province(index),
        });
    }
    assert_eq!(
        run.members().members(group),
        vec![province(0).raw, province(2).raw, province(3).raw]
    );
    assert_eq!(run.members().member_count(group), 3);
    assert!(run.members().has_member(group, province(2).raw));
    assert!(!run.members().has_member(group, province(1).raw));
    assert_eq!(run.groups().get_kind(group), Some(1));
    assert_eq!(
        run.groups().get_member_table(group),
        Some(tag_of("province").0)
    );
}

#[test]
fn a_member_is_added_once_and_only_from_the_groups_own_table() {
    let mut run = Run::new();
    let group = run.create(4, "province");
    run.ok(Op::Add {
        group: group.to_raw(),
        row: province(1),
    });
    assert_eq!(
        run.rejected(Op::Add {
            group: group.to_raw(),
            row: province(1)
        }),
        "op.nothing_changed",
        "already a member"
    );
    // A country with the same raw id is not a province.
    assert_eq!(
        run.rejected(Op::Add {
            group: group.to_raw(),
            row: country(1)
        }),
        "op.failed"
    );
    assert_eq!(
        run.rejected(Op::Add {
            group: group.to_raw(),
            row: TaggedRow::of(ProvinceId::NONE)
        }),
        "op.failed"
    );
    // A group that is not there.
    assert_eq!(
        run.rejected(Op::Add {
            group: GroupId::new(9, 0).to_raw(),
            row: province(1)
        }),
        "op.failed"
    );
    assert_eq!(run.members().members(group), vec![province(1).raw]);
}

#[test]
fn members_leave_and_a_deleted_group_takes_its_memberships_with_it() {
    let mut run = Run::new();
    let first = run.create(1, "province");
    let second = run.create(2, "province");
    for index in 0..3 {
        run.ok(Op::Add {
            group: first.to_raw(),
            row: province(index),
        });
    }
    run.ok(Op::Add {
        group: second.to_raw(),
        row: province(1),
    });

    run.ok(Op::Remove {
        group: first.to_raw(),
        row: province(1).raw,
    });
    assert_eq!(
        run.rejected(Op::Remove {
            group: first.to_raw(),
            row: province(1).raw
        }),
        "op.nothing_changed"
    );
    assert_eq!(
        run.members().members(first),
        vec![province(0).raw, province(2).raw]
    );

    run.ok(Op::Delete {
        group: first.to_raw(),
    });
    assert_eq!(run.groups().get_def(first), None, "the group is gone");
    assert_eq!(run.members().member_count(first), 0);
    assert_eq!(run.members().len(), 1, "the other group keeps its member");
    assert_eq!(run.members().members(second), vec![province(1).raw]);
    assert_eq!(
        run.rejected(Op::Delete {
            group: first.to_raw()
        }),
        "op.nothing_changed"
    );
}

#[test]
fn the_groups_of_a_row_are_found_by_table_and_membership() {
    let mut run = Run::new();
    let regions = run.create(1, "province");
    let coast = run.create(2, "province");
    let alliance = run.create(3, "country");
    for group in [regions, coast] {
        run.ok(Op::Add {
            group: group.to_raw(),
            row: province(0),
        });
    }
    run.ok(Op::Add {
        group: alliance.to_raw(),
        row: country(0),
    });
    assert_eq!(
        run.groups().groups_of(run.members(), province(0)),
        vec![regions, coast]
    );
    assert_eq!(
        run.groups().groups_of(run.members(), country(0)),
        vec![alliance],
        "the same raw id in another table is another row"
    );
    assert!(
        run.groups()
            .groups_of(run.members(), province(3))
            .is_empty()
    );
    assert_eq!(run.groups().find_def(3), Some(alliance));
    assert_eq!(run.groups().find_def(99), None);
}

#[test]
fn a_group_made_at_run_time_has_no_definition() {
    let mut run = Run::new();
    run.ok(Op::Create {
        def: NO_DEF,
        kind: 7,
        table: tag_of("country").0,
    });
    let group = run.groups().ids().next().unwrap();
    assert_eq!(run.groups().get_def(group), Some(NO_DEF));
    assert_eq!(run.groups().get_kind(group), Some(7));
}

// --- template origins ---------------------------------------------------------------------

#[test]
fn a_row_remembers_the_template_it_came_from() {
    let mut run = Run::new();
    assert_eq!(run.origins().template_of(province(0)), None);
    run.ok(Op::Record {
        row: province(0),
        template: 9,
    });
    // The same raw id in another table is another row.
    run.ok(Op::Record {
        row: country(0),
        template: 4,
    });
    assert_eq!(run.origins().template_of(province(0)), Some(9));
    assert_eq!(run.origins().template_of(country(0)), Some(4));
    assert_eq!(run.origins().template_of(province(1)), None);
    assert_eq!(run.origins().len(), 2);

    // Recording again replaces it.
    run.ok(Op::Record {
        row: province(0),
        template: 10,
    });
    assert_eq!(run.origins().template_of(province(0)), Some(10));
    assert_eq!(run.origins().len(), 2);

    run.ok(Op::Forget { row: province(0) });
    assert_eq!(run.origins().template_of(province(0)), None);
    assert_eq!(
        run.rejected(Op::Forget { row: province(0) }),
        "op.nothing_changed"
    );
    assert_eq!(
        run.rejected(Op::Record {
            row: TaggedRow::of(ProvinceId::NONE),
            template: 1
        }),
        "op.failed"
    );
}

#[test]
fn groups_and_origins_hash_and_save_like_any_other_state() {
    let mut run = Run::new();
    let group = run.create(4, "province");
    run.ok(Op::Add {
        group: group.to_raw(),
        row: province(2),
    });
    run.ok(Op::Add {
        group: group.to_raw(),
        row: province(0),
    });
    run.ok(Op::Record {
        row: country(3),
        template: 5,
    });

    let world = run.sim.world();
    assert_eq!(world.hash(), world.hash_from_scratch());

    let restored = GroupMemberTable::restore(&parts_of(run.members())).unwrap();
    assert_eq!(
        restored.members(group),
        vec![province(0).raw, province(2).raw],
        "the pair index is rebuilt from the key columns"
    );
    let restored = TemplateOriginTable::restore(&parts_of(run.origins())).unwrap();
    assert_eq!(restored.template_of(country(3)), Some(5));
    let restored = GroupTable::restore(&parts_of(run.groups())).unwrap();
    assert_eq!(restored.find_def(4), Some(group));

    // Same script, same state.
    let mut again = Run::new();
    let group = again.create(4, "province");
    again.ok(Op::Add {
        group: group.to_raw(),
        row: province(2),
    });
    again.ok(Op::Add {
        group: group.to_raw(),
        row: province(0),
    });
    again.ok(Op::Record {
        row: country(3),
        template: 5,
    });
    assert_eq!(again.sim.world().hash(), world.hash());
}

// --- the row references a save has to rewrite ---------------------------------------------

/// Moves every province up by 100 and every country up by 1000; a province past
/// 90 is gone.
struct Shift;

impl RefMapper for Shift {
    fn content(&mut self, _kind: &str, index: u32) -> Result<u32, String> {
        Ok(index)
    }

    fn row(&mut self, table: &str, index: u32) -> Result<u32, String> {
        match table {
            "province" if index > 90 => Err(format!("province {index} is gone")),
            "province" => Ok(index + 100),
            "country" => Ok(index + 1000),
            other => Err(format!("unexpected table {other}")),
        }
    }
}

const TABLES: [&str; 2] = ["province", "country"];

#[test]
fn a_row_reference_is_rewritten_in_the_table_its_tag_names() {
    let column = RowRefColumn {
        table: "process",
        column: "owner",
        source: TagSource::Column("owner_table"),
        pair_key: false,
    };
    let generation_two = |slot: u64| (2u64 << 32) | slot;
    assert_eq!(
        column
            .remap(tag_of("province"), generation_two(3), &TABLES, &mut Shift)
            .unwrap(),
        generation_two(103),
        "the slot moves, the generation stays"
    );
    assert_eq!(
        column
            .remap(tag_of("country"), generation_two(3), &TABLES, &mut Shift)
            .unwrap(),
        generation_two(1003),
        "the same raw id in another table moves differently"
    );
    // No row: left alone.
    let none = (1u64 << 32) | u64::from(u32::MAX);
    assert_eq!(
        column.remap(tag_of("province"), none, &TABLES, &mut Shift),
        Ok(none)
    );
    // A row the loaded world no longer has, and a table nobody has.
    assert!(matches!(
        column.remap(tag_of("province"), 95, &TABLES, &mut Shift),
        Err(PayloadError::Mapper(message)) if message.contains("gone")
    ));
    assert!(matches!(
        column.remap(tag_of("fleet"), 3, &TABLES, &mut Shift),
        Err(PayloadError::Mapper(message)) if message.contains("no table has the tag")
    ));
}

#[test]
fn every_declared_row_reference_names_columns_that_exist() {
    let mut world = world();
    parva_sim::contribution::add_tables(&mut world).unwrap();
    let columns = framework::row_ref_columns();
    let declared: Vec<_> = columns
        .iter()
        .map(|column| (column.table, column.column))
        .collect();
    assert_eq!(
        declared,
        vec![
            ("process", "owner"),
            ("cooldown", "owner"),
            ("group_member", "member"),
            ("template_origin", "owner"),
            ("contribution", "subject"),
        ]
    );
    // Which of them key a pair table: a rewrite of those invalidates its index.
    for column in &columns {
        let meta = world.any_table(column.table).unwrap().meta();
        let pair = meta.pair.map(|pair| (pair.first, pair.second));
        let is_key =
            pair.is_some_and(|(first, second)| column.column == first || column.column == second);
        assert_eq!(column.pair_key, is_key, "{column:?}");
    }
    for column in columns {
        let meta = world
            .any_table(column.table)
            .unwrap_or_else(|| panic!("table {}", column.table))
            .meta();
        assert!(meta.column(column.column).is_some(), "{column:?}");
        match column.source {
            TagSource::Column(tag) => {
                assert_eq!(meta.column(tag).map(|c| c.ty), Some("u32"), "{column:?}");
            }
            TagSource::KeyGeneration(key) => {
                assert_eq!(meta.column(key).map(|c| c.ty), Some("RawRef"), "{column:?}");
            }
            TagSource::Related {
                relation,
                table,
                column: tag,
            } => {
                assert_eq!(
                    meta.column(relation).and_then(|c| c.relation),
                    Some(table),
                    "{column:?}"
                );
                let tag_meta = world.any_table(table).unwrap().meta();
                assert_eq!(tag_meta.column(tag).map(|c| c.ty), Some("u32"));
            }
        }
    }
}

// --- the rewriting contract -------------------------------------------------------------------

/// Reads the cells of one live row of a table of a world, the way a save reads
/// the table it is loading.
struct RowReader<'a> {
    world: &'a World,
    table: &'static str,
    slot: usize,
}

impl RowReader<'_> {
    fn cell(world: &World, table: &str, column: &str, slot: usize) -> Option<CellValue> {
        world
            .any_table(table)?
            .column_by_name(column)?
            .cell_value(slot)
    }
}

impl TagReader for RowReader<'_> {
    fn own(&self, column: &str) -> Option<CellValue> {
        RowReader::cell(self.world, self.table, column, self.slot)
    }

    fn related(&self, relation: &str, table: &str, column: &str) -> Option<CellValue> {
        let CellValue::Id(raw) = self.own(relation)? else {
            return None;
        };
        let slot = usize::try_from(raw & 0xFFFF_FFFF).ok()?;
        RowReader::cell(self.world, table, column, slot)
    }
}

fn declared(table: &str) -> RowRefColumn {
    framework::row_ref_columns()
        .into_iter()
        .find(|column| column.table == table)
        .unwrap()
}

#[test]
fn a_save_rewrites_every_live_row_with_the_unmapped_value_and_the_tag_the_row_names() {
    let mut run = Run::new();
    let regions = run.create(1, "province");
    let alliance = run.create(2, "country");
    for index in [0, 2] {
        run.ok(Op::Add {
            group: regions.to_raw(),
            row: province(index),
        });
    }
    run.ok(Op::Add {
        group: alliance.to_raw(),
        row: country(2),
    });
    run.ok(Op::Record {
        row: country(3),
        template: 5,
    });
    run.ok(Op::Record {
        row: province(1),
        template: 6,
    });
    let world = run.sim.world();

    // group_member.member: the tag comes from the group the row belongs to, so the
    // province members and the country member move differently.
    let column = declared("group_member");
    assert_eq!(
        column.source,
        TagSource::Related {
            relation: "group",
            table: "group",
            column: "member_table"
        }
    );
    let mut moved = Vec::new();
    for slot in 0..3 {
        let reader = RowReader {
            world,
            table: "group_member",
            slot,
        };
        let old = match reader.own("member").unwrap() {
            CellValue::Id(raw) => raw,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            column.tag(&reader).unwrap(),
            if old == country(2).raw && slot == 2 {
                tag_of("country")
            } else {
                tag_of("province")
            }
        );
        moved.push(column.remap_row(&reader, old, &TABLES, &mut Shift).unwrap());
    }
    assert_eq!(moved, vec![100, 102, 1002]);

    // template_origin.owner: the tag is the generation half of the row's own key.
    let column = declared("template_origin");
    let mut moved = Vec::new();
    for slot in 0..2 {
        let reader = RowReader {
            world,
            table: "template_origin",
            slot,
        };
        let CellValue::Id(old) = reader.own("owner").unwrap() else {
            panic!()
        };
        moved.push(column.remap_row(&reader, old, &TABLES, &mut Shift).unwrap());
    }
    assert_eq!(moved, vec![1003, 101]);

    // The unmapped value is the input: handing the result back in maps it twice
    // (here the mapper refuses the province it lands on).
    let reader = RowReader {
        world,
        table: "template_origin",
        slot: 1,
    };
    assert!(column.remap_row(&reader, 101, &TABLES, &mut Shift).is_err());
}

/// A row of `process` / `cooldown` as plain numbers.
struct Fixed(Vec<(&'static str, u64)>);

impl TagReader for Fixed {
    fn own(&self, column: &str) -> Option<CellValue> {
        self.0
            .iter()
            .find(|(name, _)| *name == column)
            .map(|(_, value)| CellValue::Unsigned(*value))
    }

    fn related(&self, _relation: &str, _table: &str, _column: &str) -> Option<CellValue> {
        None
    }
}

#[test]
fn the_tag_of_a_process_owner_and_a_cooldown_owner_is_read_from_their_own_row() {
    let process = declared("process");
    let reader = Fixed(vec![("owner_table", u64::from(tag_of("country").0))]);
    assert_eq!(process.tag(&reader).unwrap(), tag_of("country"));
    assert_eq!(
        process.remap_row(&reader, 7, &TABLES, &mut Shift).unwrap(),
        1007
    );

    let cooldown = declared("cooldown");
    assert!(cooldown.pair_key);
    let key = parva_sim::RawRef::tagged(3, tag_of("province")).raw();
    let reader = Fixed(vec![("tagged_key", key)]);
    assert_eq!(cooldown.tag(&reader).unwrap(), tag_of("province"));
    assert_eq!(
        cooldown.remap_row(&reader, 7, &TABLES, &mut Shift).unwrap(),
        107
    );

    // A row with no reference is left alone, without reading anything.
    let none = u64::from(u32::MAX);
    assert_eq!(
        cooldown.remap_row(&Fixed(Vec::new()), none, &TABLES, &mut Shift),
        Ok(none)
    );
    // A tag that cannot be read is an error, not a silent keep.
    assert!(matches!(
        process.remap_row(&Fixed(Vec::new()), 7, &TABLES, &mut Shift),
        Err(PayloadError::Mapper(message)) if message.contains("could not be read")
    ));
}
