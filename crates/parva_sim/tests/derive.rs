//! `#[derive(Table)]`: generated tables, reverse indexes, reflection and the
//! canonical visitor.

use parva_sim::{
    AnyColumn, AnyTable, CellValue, ColumnMeta, DirtyChunk, Fx, Reflect, RowId, Table, TableKind,
    TableVisitor, World, WorldError, canonical_bytes,
};

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
struct Country {
    treasury: Fx,
    #[save(skip)]
    cached_rank: u32,
}

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
struct Province {
    #[relation]
    owner: CountryId,
    population: Fx,
    #[save(skip)]
    #[derived]
    supply: Fx,
}

#[derive(Table)]
#[table(name = "army", kind = Dynamic)]
struct Army {
    #[relation]
    owner: CountryId,
    strength: u32,
    morale: Fx,
}

fn country(treasury: i64) -> Country {
    Country {
        treasury: Fx::from_int(treasury),
        cached_rank: 0,
    }
}

fn province(owner: CountryId, population: i64) -> Province {
    Province {
        owner,
        population: Fx::from_int(population),
        supply: Fx::ZERO,
    }
}

#[test]
fn reflect_lists_every_column_with_its_flags() {
    let meta = ProvinceTable::table_meta();
    assert_eq!(meta.name, "province");
    assert_eq!(meta.kind, TableKind::Static);
    assert_eq!(meta.id_type, "ProvinceId");
    let expected = [
        ColumnMeta {
            name: "owner",
            ty: "CountryId",
            relation: Some("country"),
            canonical: true,
            derived: false,
        },
        ColumnMeta {
            name: "population",
            ty: "Fx",
            relation: None,
            canonical: true,
            derived: false,
        },
        ColumnMeta {
            name: "supply",
            ty: "Fx",
            relation: None,
            canonical: false,
            derived: true,
        },
    ];
    assert_eq!(meta.columns, expected);
    assert_eq!(
        meta.canonical_columns().map(|c| c.name).collect::<Vec<_>>(),
        ["owner", "population"]
    );
    assert_eq!(
        meta.relation_columns().map(|c| c.name).collect::<Vec<_>>(),
        ["owner"]
    );
    assert_eq!(meta.column("supply").map(|c| c.derived), Some(true));

    let country = CountryTable::table_meta();
    assert_eq!(country.kind, TableKind::Dynamic);
    // `#[save(skip)]` alone is not derived, but is not canonical either.
    let rank = country.column("cached_rank").unwrap();
    assert!(!rank.canonical && !rank.derived);
    assert_eq!(rank.ty, "u32");

    // Defaults: id `ArmyId`, table `ArmyTable`.
    assert_eq!(ArmyTable::table_meta().id_type, "ArmyId");
    assert_eq!(<ArmyId as RowId>::TABLE, "army");
}

/// Records which columns the canonical visitor reports.
#[derive(Default)]
struct Recorder {
    columns: Vec<String>,
    scalars: Vec<String>,
}

impl TableVisitor for Recorder {
    fn column(&mut self, meta: &ColumnMeta, _column: &dyn AnyColumn) {
        self.columns.push(meta.name.to_owned());
    }
    fn scalar(&mut self, name: &'static str, _value: u64) {
        self.scalars.push(name.to_owned());
    }
}

#[test]
fn canonical_visitor_skips_non_canonical_columns() {
    let mut recorder = Recorder::default();
    ProvinceTable::new().visit(&mut recorder);
    assert_eq!(
        recorder.columns,
        ["$generations", "$links", "owner", "population"]
    );
    assert_eq!(recorder.scalars, ["$free_head", "$live"]);
}

#[test]
fn save_bytes_and_hash_ignore_skipped_and_derived_columns() {
    let mut countries = CountryTable::new();
    let a = countries.insert(country(10)).unwrap();
    let mut provinces = ProvinceTable::new();
    let p = provinces.insert(province(a, 100)).unwrap();

    let bytes = canonical_bytes(&provinces);
    let mut world = World::new();
    world.insert(provinces.clone()).unwrap();
    let hash = world.hash();

    // A derived column is not part of the state.
    assert!(provinces.set_supply(p, Fx::from_int(7)));
    assert_eq!(canonical_bytes(&provinces), bytes);
    let mut other = World::new();
    other.insert(provinces.clone()).unwrap();
    assert_eq!(other.hash(), hash);

    // An authoritative column is.
    assert!(provinces.set_population(p, Fx::from_int(101)));
    assert_ne!(canonical_bytes(&provinces), bytes);
    let mut changed = World::new();
    changed.insert(provinces).unwrap();
    assert_ne!(changed.hash(), hash);
}

#[test]
fn relation_index_follows_inserts_and_setters() {
    let mut countries = CountryTable::new();
    let france = countries.insert(country(1)).unwrap();
    let spain = countries.insert(country(2)).unwrap();

    let mut provinces = ProvinceTable::new();
    let p0 = provinces.insert(province(france, 10)).unwrap();
    let p1 = provinces.insert(province(spain, 20)).unwrap();
    let p2 = provinces.insert(province(france, 30)).unwrap();
    let p3 = provinces.insert(province(CountryId::NONE, 40)).unwrap();

    assert_eq!(provinces.by_owner(france), [p0, p2]);
    assert_eq!(provinces.by_owner(spain), [p1]);
    // The `NONE` target is never indexed.
    assert_eq!(provinces.by_owner(CountryId::NONE), []);
    assert_eq!(provinces.get_owner(p3), Some(CountryId::NONE));

    // Moving a province updates both sides.
    assert!(provinces.set_owner(p0, spain));
    assert_eq!(provinces.by_owner(france), [p2]);
    assert_eq!(provinces.by_owner(spain), [p0, p1]);
    assert!(provinces.set_owner(p3, france));
    assert_eq!(provinces.by_owner(france), [p2, p3]);

    // The relation column and its index agree after every step: rebuilding from
    // the column gives the same answers.
    let mut rebuilt = provinces.clone();
    rebuilt.rebuild_indexes();
    for target in [france, spain, CountryId::NONE] {
        assert_eq!(rebuilt.by_owner(target), provinces.by_owner(target));
    }
}

#[test]
fn dynamic_tables_recycle_slots_with_new_generations() {
    let mut countries = CountryTable::new();
    let a = countries.insert(country(1)).unwrap();
    let b = countries.insert(country(2)).unwrap();
    let c = countries.insert(country(3)).unwrap();
    assert_eq!((a.index(), b.index(), c.index()), (0, 1, 2));
    assert!(countries.ids().eq([a, b, c]));

    // Remove returns the row; stale ids no longer resolve.
    let removed = countries.remove(b).unwrap();
    assert_eq!(removed.treasury, Fx::from_int(2));
    assert!(!countries.contains(b));
    assert_eq!(countries.get(b).map(|r| r.treasury), None);
    assert!(countries.remove(b).is_none());
    assert_eq!(countries.len(), 2);
    assert!(countries.ids().eq([a, c]));

    // LIFO: the next insert reuses the freed slot, with generation + 1.
    let d = countries.insert(country(4)).unwrap();
    assert_eq!(d.index(), b.index());
    assert_eq!(d.generation(), b.generation() + 1);
    assert_ne!(d, b);
    assert!(!countries.contains(b));
    assert_eq!(countries.get_treasury(d), Some(Fx::from_int(4)));
    assert_eq!(countries.slot_count(), 3);

    // Two frees: the later one is reused first.
    countries.remove(a).unwrap();
    countries.remove(c).unwrap();
    let e = countries.insert(country(5)).unwrap();
    let f = countries.insert(country(6)).unwrap();
    assert_eq!((e.index(), f.index()), (c.index(), a.index()));
    // Iteration stays in slot order whatever the allocation order was.
    assert!(countries.ids().eq([f, d, e]));
}

#[test]
fn removing_a_row_clears_its_relation_index_entry_and_cells() {
    let mut countries = CountryTable::new();
    let owner = countries.insert(country(1)).unwrap();
    let mut armies = ArmyTable::new();
    let a0 = armies
        .insert(Army {
            owner,
            strength: 5,
            morale: Fx::ONE,
        })
        .unwrap();
    let a1 = armies
        .insert(Army {
            owner,
            strength: 7,
            morale: Fx::ONE,
        })
        .unwrap();
    assert_eq!(armies.by_owner(owner), [a0, a1]);

    let gone = armies.remove(a0).unwrap();
    assert_eq!(gone.strength, 5);
    assert_eq!(armies.by_owner(owner), [a1]);
    // The freed slot holds defaults, so equal live content hashes equal.
    assert_eq!(armies.strength_column().get(0), Some(&0));
    assert_eq!(armies.owner_column().get(0), Some(&CountryId::NONE));

    // A reused slot reappears in the index under its new id.
    let a2 = armies
        .insert(Army {
            owner,
            strength: 9,
            morale: Fx::ONE,
        })
        .unwrap();
    assert_eq!(a2.index(), a0.index());
    assert_eq!(armies.by_owner(owner), [a2, a1]);
    assert_eq!(armies.get(a0).map(|r| r.strength), None);
}

#[test]
fn column_mut_writes_cells_without_changing_the_length() {
    let mut countries = CountryTable::new();
    let owner = countries.insert(country(1)).unwrap();
    let mut armies = ArmyTable::new();
    let ids: Vec<_> = (0..3)
        .map(|n| {
            armies
                .insert(Army {
                    owner,
                    strength: n,
                    morale: Fx::ONE,
                })
                .unwrap()
        })
        .collect();

    let mut writer = armies.strength_column_mut();
    assert_eq!(writer.len(), 3);
    assert!(writer.set(0, 10));
    assert!(!writer.set(3, 10), "no row beyond the arena's slots");
    assert!(writer.update(1, |cell| *cell += 5));
    for chunk in writer.chunks_mut() {
        for cell in chunk {
            *cell += 1;
        }
    }
    assert_eq!(writer.len(), 3);
    assert_eq!(armies.get_strength(ids[0]), Some(11));
    assert_eq!(armies.get_strength(ids[1]), Some(7));
    assert_eq!(armies.get_strength(ids[2]), Some(3));
    // Every column still matches the arena, so the next insert lines up.
    let next = armies
        .insert(Army {
            owner,
            strength: 42,
            morale: Fx::ONE,
        })
        .unwrap();
    assert_eq!(armies.get_strength(next), Some(42));
    assert_eq!(armies.strength_column().len(), armies.slot_count());
}

#[test]
fn relation_index_copies_only_the_touched_target_after_a_snapshot() {
    use parva_sim::RelationIndex;

    let mut index = RelationIndex::<ProvinceId>::new();
    let (a, b) = (CountryId::new(0, 0), CountryId::new(1, 0));
    for slot in 0..4 {
        index.add(RowId::to_raw(a), ProvinceId::new(slot, 0));
        index.add(RowId::to_raw(b), ProvinceId::new(slot + 10, 0));
    }
    let snapshot = index.clone();
    assert!(index.shares_target(&snapshot, RowId::to_raw(a)));
    assert!(index.shares_target(&snapshot, RowId::to_raw(b)));

    index.add(RowId::to_raw(a), ProvinceId::new(99, 0));
    assert!(!index.shares_target(&snapshot, RowId::to_raw(a)));
    assert!(index.shares_target(&snapshot, RowId::to_raw(b)));
    assert_eq!(snapshot.get(RowId::to_raw(a)).len(), 4);
    assert_eq!(index.get(RowId::to_raw(a)).len(), 5);

    // Removing the last source drops the target.
    for slot in 10..14 {
        index.remove(RowId::to_raw(b), ProvinceId::new(slot, 0));
    }
    assert_eq!(index.target_count(), 1);
    assert_eq!(snapshot.target_count(), 2);
}

#[test]
fn row_round_trip_and_setters() {
    let mut provinces = ProvinceTable::new();
    let id = provinces.insert(province(CountryId::NONE, 12)).unwrap();
    let row = provinces.get(id).unwrap();
    assert_eq!(row.population, Fx::from_int(12));
    assert!(provinces.set_population(id, Fx::from_int(13)));
    assert_eq!(provinces.get_population(id), Some(Fx::from_int(13)));
    // Unknown ids are rejected without touching anything.
    let ghost = ProvinceId::new(99, 0);
    assert!(!provinces.set_population(ghost, Fx::ONE));
    assert_eq!(provinces.get_population(ghost), None);
    assert_eq!(provinces.len(), 1);
    assert!(!provinces.is_empty());
}

#[test]
fn world_registers_tables_and_snapshots_them() {
    let mut world = World::new();
    world.insert(CountryTable::new()).unwrap();
    world.insert(ProvinceTable::new()).unwrap();
    assert_eq!(
        world.insert(CountryTable::new()),
        Err(WorldError::DuplicateTable("country"))
    );
    assert_eq!(
        world.table_names().collect::<Vec<_>>(),
        ["country", "province"]
    );
    assert!(world.table::<ArmyTable>().is_none());

    let france = world
        .table_mut::<CountryTable>()
        .unwrap()
        .insert(country(5))
        .unwrap();
    let before = world.snapshot();
    let before_hash = before.hash();
    assert_eq!(before_hash, world.hash());

    // Writing after the snapshot does not change what the snapshot sees.
    world
        .table_mut::<CountryTable>()
        .unwrap()
        .set_treasury(france, Fx::from_int(500));
    assert_eq!(
        world.table::<CountryTable>().unwrap().get_treasury(france),
        Some(Fx::from_int(500))
    );
    assert_eq!(
        before.table::<CountryTable>().unwrap().get_treasury(france),
        Some(Fx::from_int(5))
    );
    assert_eq!(before.hash(), before_hash);
    assert_ne!(world.hash(), before_hash);
    assert_eq!(world.hash(), world.hash_from_scratch());

    // Only the written table's hash moved.
    let moved: Vec<_> = world
        .table_hashes()
        .into_iter()
        .zip(before.table_hashes())
        .filter(|(a, b)| a != b)
        .map(|(a, _)| a.0)
        .collect();
    assert_eq!(moved, ["country"]);
}

#[test]
fn world_hash_does_not_depend_on_registration_order() {
    let mut a = World::new();
    a.insert(CountryTable::new()).unwrap();
    a.insert(ProvinceTable::new()).unwrap();
    let mut b = World::new();
    b.insert(ProvinceTable::new()).unwrap();
    b.insert(CountryTable::new()).unwrap();
    assert_eq!(a.hash(), b.hash());
    assert_eq!(a.canonical_bytes(), b.canonical_bytes());
}

// The derive's output must satisfy `missing_docs` for public tables.
#[deny(missing_docs)]
mod documented {

    use parva_sim::Table;

    /// A public row.
    #[derive(Table)]
    #[table(name = "documented", kind = Dynamic)]
    pub struct Documented {
        /// Link to another row of the same table.
        #[relation]
        pub parent: DocumentedId,
        /// Payload.
        pub value: u32,
    }

    #[test]
    fn public_tables_are_documented() {
        let mut table = DocumentedTable::new();
        let root = table
            .insert(Documented {
                parent: DocumentedId::NONE,
                value: 1,
            })
            .unwrap();
        let child = table
            .insert(Documented {
                parent: root,
                value: 2,
            })
            .unwrap();
        assert_eq!(table.by_parent(root), [child]);
    }
}

#[test]
fn a_type_erased_table_exposes_its_columns_slots_and_chunk_hashes() {
    let mut countries = CountryTable::new();
    let a = countries.insert(country(10)).unwrap();
    let b = countries.insert(country(20)).unwrap();
    countries.remove(a).unwrap();
    let table: &dyn AnyTable = &countries;

    // Every declared column is reachable by name, canonical or not.
    for name in ["treasury", "cached_rank"] {
        assert!(table.column_by_name(name).is_some(), "{name}");
    }
    assert!(table.column_by_name("missing").is_none());
    // The allocator's columns are not declared columns.
    assert!(table.column_by_name("$links").is_none());

    let treasury = table.column_by_name("treasury").unwrap();
    assert_eq!(
        treasury.cell_value(1),
        Some(CellValue::Fx(Fx::from_int(20)))
    );
    // A removed row's cells are back at their defaults.
    assert_eq!(treasury.cell_value(0), Some(CellValue::Fx(Fx::ZERO)));
    // The erased column reports the same chunk hash the typed one does.
    assert_eq!(
        treasury.chunk_hash(0),
        countries.treasury_column().chunk_hash(0).unwrap()
    );

    assert_eq!(table.live_slot_list(), [(1, 0)]);
    assert_eq!(
        table.slot_info(0),
        Some((1, false)),
        "freed once: generation 1"
    );
    assert_eq!(table.slot_info(1), Some((0, true)));
    assert_eq!(table.slot_info(2), None);
    assert!(countries.contains(b));
}

#[test]
fn dirty_flags_are_open_on_the_table_and_on_the_world() {
    let mut world = World::new();
    world.insert(CountryTable::new()).unwrap();
    let countries = world.table_mut::<CountryTable>().unwrap();
    let id = countries.insert(country(1)).unwrap();

    let columns_of = |chunks: &[DirtyChunk]| -> Vec<&'static str> {
        chunks.iter().map(|chunk| chunk.column).collect()
    };
    // Canonical columns and the allocator are dirty; a skipped column is not part of the visit.
    assert_eq!(
        columns_of(&world.dirty_chunks()),
        ["$generations", "$links", "treasury"]
    );

    let hash = world.hash();
    let snapshot = world.snapshot();
    world.clear_dirty();
    assert!(world.dirty_chunks().is_empty());
    assert_eq!(world.hash(), hash, "dirty flags are not state");
    assert_eq!(
        snapshot.as_world().dirty_chunks().len(),
        3,
        "a snapshot keeps its own flags"
    );

    world
        .table_mut::<CountryTable>()
        .unwrap()
        .set_treasury(id, Fx::from_int(2));
    assert_eq!(
        world.dirty_chunks(),
        [DirtyChunk {
            table: "country",
            column: "treasury",
            chunk: 0
        }]
    );
    // Writing a non-canonical column dirties nothing the world reports.
    world.clear_dirty();
    world
        .table_mut::<CountryTable>()
        .unwrap()
        .set_cached_rank(id, 5);
    assert!(world.dirty_chunks().is_empty());
}

/// Compile-fail cases: `usize` (and other platform-dependent) fields are
/// rejected by the derive (ADR-010).
#[test]
fn rejected_field_types_do_not_compile() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/*.rs");
}
