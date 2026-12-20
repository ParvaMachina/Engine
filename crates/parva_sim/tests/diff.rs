//! The state diff: two worlds, the table, row and column that differ, found by
//! descending the Merkle tree rather than by comparing everything.

mod common;

use parva_sim::{
    CellChange, CellValue, Change, ColumnParts, Fx, HistoryEvery, HistoryTable, RowId, Table,
    World, diff,
};

use common::parts_of;

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
struct Country {
    treasury: Fx,
    population: u32,
    #[relation]
    ally: CountryId,
    #[history(len = 2, every = "monthly")]
    prestige: u32,
    #[save(skip)]
    #[derived]
    rank: u32,
}

#[derive(Table)]
#[table(name = "ledger", id = LedgerId, kind = Static)]
struct Ledger {
    entries: u32,
}

const COUNTRIES: u32 = 3_000; // three chunks of 1,024 rows

fn world() -> World {
    let mut table = CountryTable::new();
    for n in 0..COUNTRIES {
        table
            .insert(Country {
                treasury: Fx::from_int(i64::from(n)),
                population: n % 100,
                ally: CountryId::NONE,
                prestige: 0,
                rank: 0,
            })
            .unwrap();
    }
    let mut ledgers = LedgerTable::new();
    ledgers.insert(Ledger { entries: 0 }).unwrap();
    let mut world = World::new();
    world.insert(table).unwrap();
    world.insert(ledgers).unwrap();
    world
}

fn countries(world: &mut World) -> &mut CountryTable {
    world.table_mut::<CountryTable>().unwrap()
}

fn cell(
    table: &'static str,
    row: u32,
    generation: Option<u32>,
    column: &'static str,
    before: CellValue,
    after: CellValue,
) -> Change {
    Change::Cell(CellChange {
        table,
        row,
        generation,
        column,
        before,
        after,
    })
}

#[test]
fn equal_worlds_have_no_differences() {
    let a = world();
    let b = a.clone();
    let result = diff(&a, &b, 100);
    assert!(result.is_empty() && !result.truncated);
    // A world built twice the same way is the same state.
    assert!(diff(&world(), &world(), 100).is_empty());
}

#[test]
fn one_changed_cell_is_found_by_table_row_and_column() {
    let a = world();
    let mut b = a.clone();
    let id = countries(&mut b).ids().nth(1_500).unwrap();
    countries(&mut b).set_treasury(id, Fx::from_int(-7));

    let result = diff(&a, &b, 100);
    assert!(!result.truncated);
    assert_eq!(
        result.changes,
        [cell(
            "country",
            1_500,
            Some(0),
            "treasury",
            CellValue::Fx(Fx::from_int(1_500)),
            CellValue::Fx(Fx::from_int(-7)),
        )]
    );
    // The other direction swaps the two values.
    let back = diff(&b, &a, 100);
    assert_eq!(
        back.changes,
        [cell(
            "country",
            1_500,
            Some(0),
            "treasury",
            CellValue::Fx(Fx::from_int(-7)),
            CellValue::Fx(Fx::from_int(1_500)),
        )]
    );
}

#[test]
fn changes_in_several_chunks_and_columns_come_back_row_by_row() {
    let a = world();
    let mut b = a.clone();
    let ids: Vec<CountryId> = countries(&mut b).ids().collect();
    // Chunk 2, chunk 0, chunk 1; two columns on the middle row.
    countries(&mut b).set_population(ids[2_500], 77);
    countries(&mut b).set_treasury(ids[3], Fx::ZERO);
    countries(&mut b).set_population(ids[1_100], 1);
    countries(&mut b).set_treasury(ids[1_100], Fx::ONE);
    countries(&mut b).set_ally(ids[3], ids[0]);

    let result = diff(&a, &b, 100);
    let found: Vec<(u32, &str)> = result.cells().map(|c| (c.row, c.column)).collect();
    assert_eq!(
        found,
        [
            (3, "treasury"),
            (3, "ally"),
            (1_100, "treasury"),
            (1_100, "population"),
            (2_500, "population"),
        ]
    );
    let ally = result.cells().find(|c| c.column == "ally").unwrap();
    assert_eq!(ally.before, CellValue::Id(CountryId::NONE.to_raw()));
    assert_eq!(ally.after, CellValue::Id(ids[0].to_raw()));
}

#[test]
fn a_column_that_is_not_state_is_not_compared() {
    let a = world();
    let mut b = a.clone();
    let id = countries(&mut b).ids().next().unwrap();
    countries(&mut b).set_rank(id, 9);
    assert_eq!(a.hash(), b.hash());
    assert!(diff(&a, &b, 10).is_empty());
}

#[test]
fn only_the_table_that_changed_is_reported() {
    let a = world();
    let mut b = a.clone();
    let ledger = b.table_mut::<LedgerTable>().unwrap();
    let id = ledger.ids().next().unwrap();
    ledger.set_entries(id, 4);
    let result = diff(&a, &b, 10);
    assert_eq!(
        result.changes,
        [cell(
            "ledger",
            0,
            Some(0),
            "entries",
            CellValue::Unsigned(0),
            CellValue::Unsigned(4)
        )]
    );
}

#[test]
fn history_changes_show_up_as_series() {
    let a = world();
    let mut b = a.clone();
    let id = countries(&mut b).ids().nth(5).unwrap();
    countries(&mut b).set_prestige(id, 4);
    // Sampling touches every live row; look at one.
    countries(&mut b).sample_history(HistoryEvery::Monthly);
    let result = diff(&a, &b, 10_000);
    let ring = result
        .cells()
        .find(|c| c.row == 5 && c.column == "prestige_history")
        .expect("row 5's ring changed");
    assert_eq!(
        ring.before,
        CellValue::Series(vec![CellValue::Unsigned(0), CellValue::Unsigned(0)])
    );
    assert_eq!(
        ring.after,
        CellValue::Series(vec![CellValue::Unsigned(0), CellValue::Unsigned(4)])
    );
}

#[test]
fn added_rows_are_one_record_and_the_allocator_shows() {
    let a = world();
    let mut b = a.clone();
    for _ in 0..2 {
        countries(&mut b)
            .insert(Country {
                treasury: Fx::ONE,
                population: 1,
                ally: CountryId::NONE,
                prestige: 0,
                rank: 0,
            })
            .unwrap();
    }
    let result = diff(&a, &b, 100);
    assert!(result.changes.contains(&Change::RowsAdded {
        table: "country",
        from_slot: COUNTRIES,
        count: 2,
    }));
    assert!(result.changes.contains(&Change::Scalar {
        table: "country",
        name: "$live",
        before: u64::from(COUNTRIES),
        after: u64::from(COUNTRIES) + 2,
    }));
    // No cell of the added rows is listed.
    assert_eq!(result.cells().count(), 0);

    let reverse = diff(&b, &a, 100);
    assert!(reverse.changes.contains(&Change::RowsRemoved {
        table: "country",
        from_slot: COUNTRIES,
        count: 2,
    }));
}

#[test]
fn a_removed_row_is_visible_even_when_its_cells_were_already_defaults() {
    let mut a = world();
    let blank = countries(&mut a)
        .insert(Country {
            treasury: Fx::ZERO,
            population: 0,
            ally: CountryId::NONE,
            prestige: 0,
            rank: 0,
        })
        .unwrap();
    let mut b = a.clone();
    countries(&mut b).remove(blank).unwrap();

    assert_ne!(a.hash(), b.hash());
    let result = diff(&a, &b, 100);
    // Only the slot allocator differs: the row's own cells are all defaults.
    let columns: Vec<_> = result.cells().map(|c| (c.row, c.column)).collect();
    assert_eq!(
        columns,
        [(COUNTRIES, "$generations"), (COUNTRIES, "$links")]
    );
    assert!(
        result
            .changes
            .iter()
            .any(|change| matches!(change, Change::Scalar { name: "$live", .. }))
    );
    let generation = result.cells().next().unwrap();
    assert_eq!(generation.before, CellValue::Unsigned(0));
    assert_eq!(generation.after, CellValue::Unsigned(1));
}

#[test]
fn a_table_one_world_lacks_is_a_single_record() {
    let a = world();
    let mut b = World::new();
    b.insert(CountryTable::new()).unwrap();
    let result = diff(&a, &b, 100);
    assert!(
        result
            .changes
            .contains(&Change::TableRemoved { table: "ledger" })
    );
    assert!(
        diff(&b, &a, 100)
            .changes
            .contains(&Change::TableAdded { table: "ledger" })
    );
}

#[test]
fn the_tick_counter_and_the_event_queue_are_compared() {
    let a = world();
    let mut b = a.clone();
    b.set_tick(12);
    b.schedule_event(40, 0, parva_sim::EventKind(1), vec![1]);
    let result = diff(&a, &b, 100);
    assert_eq!(
        result.changes,
        [
            Change::Tick {
                before: 0,
                after: 12
            },
            Change::Events
        ]
    );
}

#[test]
fn the_limit_truncates_and_says_so() {
    let a = world();
    let mut b = a.clone();
    let ids: Vec<CountryId> = countries(&mut b).ids().collect();
    for id in ids.iter().take(10) {
        countries(&mut b).set_population(*id, 500);
    }
    let all = diff(&a, &b, 100);
    assert_eq!(all.cells().count(), 10);
    assert!(!all.truncated);

    let few = diff(&a, &b, 4);
    assert_eq!(few.changes.len(), 4);
    assert!(few.truncated);
    assert_eq!(few.changes, all.changes[..4]);

    // Exactly at the limit is not truncated.
    let exact = diff(&a, &b, 10);
    assert_eq!(exact.changes.len(), 10);
    assert!(!exact.truncated);
    assert!(diff(&a, &b, 0).truncated);
}

fn rechunked(table: &CountryTable, rows: u32) -> CountryTable {
    let mut parts = parts_of(table);
    for column in std::iter::once(&mut parts.generations)
        .chain(std::iter::once(&mut parts.links))
        .chain(parts.columns.iter_mut())
    {
        let column: &mut ColumnParts = column;
        column.chunk_rows = rows;
    }
    CountryTable::restore(&parts).unwrap()
}

#[test]
fn different_chunking_is_reported_and_cells_are_still_compared() {
    let a = world();
    let table = a.table::<CountryTable>().unwrap();
    let mut b = World::new();
    b.insert(rechunked(table, 256)).unwrap();
    b.insert(a.table::<LedgerTable>().unwrap().clone()).unwrap();
    assert_ne!(a.hash(), b.hash(), "the chunk size is part of the hash");

    let result = diff(&a, &b, 100);
    let chunked: Vec<_> = result
        .changes
        .iter()
        .filter_map(|change| match change {
            Change::ChunkRows {
                column,
                before,
                after,
                ..
            } => Some((*column, *before, *after)),
            _ => None,
        })
        .collect();
    assert!(chunked.contains(&("treasury", 1024, 256)));
    assert_eq!(result.cells().count(), 0, "same cells, other chunking");

    // And a changed cell is still found across the two chunkings.
    let id = countries(&mut b).ids().nth(2_000).unwrap();
    countries(&mut b).set_population(id, 123);
    let result = diff(&a, &b, 100);
    let cells: Vec<_> = result.cells().map(|c| (c.row, c.column)).collect();
    assert_eq!(cells, [(2_000, "population")]);
}

/// Whatever is done to a world, the diff says "nothing" exactly when the hash
/// does, and names a cell when it does not.
#[test]
fn the_diff_is_empty_exactly_when_the_hashes_are_equal() {
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let a = world();
    let mut b = a.clone();
    for step in 0..60u64 {
        let ids: Vec<CountryId> = countries(&mut b).ids().collect();
        let id = ids[(next() % ids.len() as u64) as usize];
        match next() % 4 {
            0 => {
                countries(&mut b).set_treasury(id, Fx::from_int((next() % 5) as i64));
            }
            1 => {
                countries(&mut b).set_population(id, (next() % 3) as u32);
            }
            2 => {
                let _ = countries(&mut b).remove(id);
            }
            _ => {
                let _ = countries(&mut b).insert(Country {
                    treasury: Fx::ZERO,
                    population: 0,
                    ally: CountryId::NONE,
                    prestige: 0,
                    rank: 0,
                });
            }
        }
        let result = diff(&a, &b, 100_000);
        assert_eq!(
            result.is_empty(),
            a.hash() == b.hash(),
            "step {step}: {:?}",
            result.changes.first()
        );
        assert!(!result.truncated);
    }
}
