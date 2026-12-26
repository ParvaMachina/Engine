//! Column, arena and hash behavior at known points (hand-picked cases; the
//! randomized equivalence checks live in `snapshot_props.rs`).

use parva_det::{CanonWriter, Fx, StableHasher};
use std::cmp::Ordering;

use parva_sim::{
    AnyColumn, Arena, Cell, CellValue, Column, MAX_CHUNK_SHIFT, MIN_CHUNK_SHIFT, Slice, ValueKind,
};

/// Independent restatement of the column hash definition (see `parva_sim::hash`).
fn model_root(cells: &[u64], rows_per_chunk: usize) -> u64 {
    let mut root = CanonWriter::new(StableHasher::new());
    root.write_len(cells.len()).write_len(rows_per_chunk);
    for chunk in cells.chunks(rows_per_chunk) {
        let mut leaf = CanonWriter::new(StableHasher::new());
        for cell in chunk {
            leaf.write_u64(*cell);
        }
        root.write_u64(leaf.into_inner().finish());
    }
    root.into_inner().finish()
}

fn column_of(shift: u32, len: u64) -> Column<u64> {
    Column::from_cells(shift, (0..len).map(|n| n * 10))
}

#[test]
fn rows_are_cut_into_fixed_size_chunks() {
    let column = column_of(2, 10); // 4 rows per chunk
    assert_eq!(column.len(), 10);
    assert_eq!(column.chunk_rows(), 4);
    assert_eq!(column.chunk_count(), 3);
    assert_eq!(column.chunk(0), Some(&[0, 10, 20, 30][..]));
    assert_eq!(column.chunk(2), Some(&[80, 90][..]));
    assert_eq!(column.chunk(3), None);
    assert_eq!(column.get(9), Some(&90));
    assert_eq!(column.get(10), None);
    assert_eq!(
        column.chunks().map(<[u64]>::len).collect::<Vec<_>>(),
        [4, 4, 2]
    );
    assert_eq!(column.to_vec(), (0..10).map(|n| n * 10).collect::<Vec<_>>());
}

#[test]
fn chunk_shift_is_clamped() {
    assert_eq!(
        Column::<u8>::with_chunk_shift(0).chunk_rows(),
        1 << MIN_CHUNK_SHIFT
    );
    assert_eq!(
        Column::<u8>::with_chunk_shift(99).chunk_rows(),
        1 << MAX_CHUNK_SHIFT
    );
    assert_eq!(Column::<u8>::new().chunk_rows(), 1024);
}

#[test]
fn push_fills_the_last_chunk_then_opens_a_new_one() {
    let mut column = Column::<u64>::with_chunk_shift(1); // 2 rows per chunk
    for n in 0..5 {
        column.push(n);
    }
    assert_eq!(column.len(), 5);
    assert_eq!(column.chunk_count(), 3);
    assert_eq!(column.to_vec(), [0, 1, 2, 3, 4]);
}

#[test]
fn set_get_update_and_bounds() {
    let mut column = column_of(2, 6);
    assert!(column.set(5, 7));
    assert!(!column.set(6, 7));
    assert_eq!(column.get(5), Some(&7));
    assert!(column.update(0, |cell| *cell += 100));
    assert!(!column.update(60, |cell| *cell += 100));
    assert_eq!(column.get(0), Some(&100));
    assert!(column.get_mut(99).is_none());
    assert!(column.chunk_mut(2).is_none());
}

#[test]
fn clone_is_a_pointer_copy_until_somebody_writes() {
    let mut live = column_of(2, 12); // 3 chunks
    let snapshot = live.clone();
    assert!(live.shares_storage(&snapshot));

    // Writing separates the column but copies only the written chunk.
    live.set(5, 999); // chunk 1
    assert!(!live.shares_storage(&snapshot));
    assert!(live.shares_chunk(&snapshot, 0));
    assert!(!live.shares_chunk(&snapshot, 1));
    assert!(live.shares_chunk(&snapshot, 2));
    assert_eq!(snapshot.get(5), Some(&50));
    assert_eq!(live.get(5), Some(&999));

    // A second write to the same chunk does not copy again.
    let before = live.chunk(1).unwrap().as_ptr();
    live.set(6, 1);
    assert_eq!(live.chunk(1).unwrap().as_ptr(), before);
}

#[test]
fn writes_with_no_snapshot_do_not_copy_chunks() {
    let mut column = column_of(2, 12);
    let ptr = column.chunk(2).unwrap().as_ptr();
    column.set(9, 1);
    assert_eq!(column.chunk(2).unwrap().as_ptr(), ptr);
}

#[test]
fn chunks_mut_writes_every_chunk() {
    let mut column = column_of(2, 10);
    let snapshot = column.clone();
    for chunk in column.chunks_mut() {
        for cell in chunk {
            *cell += 1;
        }
    }
    assert_eq!(
        column.to_vec(),
        (0..10).map(|n| n * 10 + 1).collect::<Vec<_>>()
    );
    assert_eq!(
        snapshot.to_vec(),
        (0..10).map(|n| n * 10).collect::<Vec<_>>()
    );
    assert_eq!(column.dirty_chunks().collect::<Vec<_>>(), [0, 1, 2]);
}

#[test]
fn dirty_flags_track_written_chunks_only() {
    let mut column = column_of(2, 12);
    // A fresh column has never been observed: everything is dirty.
    assert_eq!(column.dirty_chunks().collect::<Vec<_>>(), [0, 1, 2]);
    column.clear_dirty();
    assert_eq!(column.dirty_chunks().count(), 0);

    column.set(9, 1); // chunk 2
    column.set(0, 1); // chunk 0
    assert_eq!(column.dirty_chunks().collect::<Vec<_>>(), [0, 2]);
    assert!(column.is_dirty(2) && !column.is_dirty(1));

    // Clearing flags never unshares a chunk and never changes the hash.
    let snapshot = column.clone();
    let hash = column.root_hash();
    column.clear_dirty();
    assert!(column.shares_chunk(&snapshot, 0));
    assert!(column.shares_chunk(&snapshot, 1));
    assert!(column.shares_chunk(&snapshot, 2));
    assert_eq!(column.root_hash(), hash);
    assert_eq!(column.dirty_chunks().count(), 0);

    // The snapshot kept the flags it was taken with.
    assert_eq!(snapshot.dirty_chunks().collect::<Vec<_>>(), [0, 2]);

    // `push` dirties the last chunk (or the new one).
    column.push(5); // chunk 2 was full: a new chunk 3 opens
    assert_eq!(column.dirty_chunks().collect::<Vec<_>>(), [3]);
    for n in 0..4 {
        column.push(n); // fills chunk 3, then opens chunk 4
    }
    assert_eq!(column.dirty_chunks().collect::<Vec<_>>(), [3, 4]);
}

#[test]
fn hash_matches_the_documented_definition() {
    for shift in 1..=4 {
        for len in [0u64, 1, 2, 3, 5, 16, 17, 40] {
            let column = column_of(shift, len);
            let cells: Vec<u64> = (0..len).map(|n| n * 10).collect();
            let expected = model_root(&cells, 1 << shift);
            assert_eq!(column.root_hash(), expected, "shift {shift} len {len}");
            assert_eq!(column.root_hash_from_scratch(), expected);
        }
    }
}

#[test]
fn incremental_hash_equals_full_hash_after_writes() {
    let mut column = column_of(2, 20);
    let mut model: Vec<u64> = (0..20).map(|n| n * 10).collect();
    let _ = column.root_hash(); // warm every cache
    for step in 0..50u64 {
        let row = (step * 7 % 20) as usize;
        model[row] = step * 3;
        column.set(row, step * 3);
        assert_eq!(column.root_hash(), model_root(&model, 4));
        assert_eq!(column.root_hash(), column.root_hash_from_scratch());
    }
}

#[test]
fn only_written_chunks_change_their_leaf_hash() {
    let mut column = column_of(2, 12);
    let before: Vec<_> = (0..3).map(|i| column.chunk_hash(i).unwrap()).collect();
    column.set(5, 12345); // chunk 1
    let after: Vec<_> = (0..3).map(|i| column.chunk_hash(i).unwrap()).collect();
    assert_eq!(before[0], after[0]);
    assert_ne!(before[1], after[1]);
    assert_eq!(before[2], after[2]);
    assert_eq!(column.chunk_hash(3), None);
}

#[test]
fn hash_is_independent_of_how_the_column_was_built() {
    let built: Column<u64> = column_of(2, 9);
    let mut pushed = Column::<u64>::with_chunk_shift(2);
    for n in 0..9 {
        pushed.push(n * 10);
    }
    assert_eq!(built, pushed);
    assert_eq!(built.root_hash(), pushed.root_hash());
    // Content and shape both matter.
    let mut other = pushed.clone();
    other.set(0, 1);
    assert_ne!(other.root_hash(), pushed.root_hash());
    assert_ne!(column_of(3, 9).root_hash(), built.root_hash());
}

#[test]
fn snapshot_hash_is_stable_while_the_live_column_moves_on() {
    let mut live = column_of(2, 12);
    let snapshot = live.clone();
    let frozen = snapshot.root_hash();
    live.set(3, 42);
    assert_ne!(live.root_hash(), frozen);
    assert_eq!(snapshot.root_hash(), frozen);
    assert_eq!(snapshot.root_hash_from_scratch(), frozen);
}

#[test]
fn chunk_bytes_are_what_the_leaf_hash_covers() {
    let column = column_of(2, 6);
    for chunk in 0..column.chunk_count() {
        let mut bytes = Vec::new();
        AnyColumn::write_chunk(&column, chunk, &mut bytes);
        assert_eq!(
            parva_det::hash_bytes(&bytes),
            column.chunk_hash(chunk).unwrap()
        );
    }
    let mut bytes = Vec::new();
    AnyColumn::write_chunk(&column, 1, &mut bytes);
    // Chunk 1 holds rows 4 and 5: two little-endian u64s.
    let mut expected = Vec::new();
    expected.extend_from_slice(&40u64.to_le_bytes());
    expected.extend_from_slice(&50u64.to_le_bytes());
    assert_eq!(bytes, expected);
    // Out-of-range chunks write nothing.
    let mut none = Vec::new();
    AnyColumn::write_chunk(&column, 9, &mut none);
    assert!(none.is_empty());
}

#[test]
fn cells_have_one_canonical_form() {
    fn bytes<T: Cell>(value: T) -> Vec<u8> {
        let mut writer = CanonWriter::new_vec();
        value.write_canon(&mut writer);
        writer.as_bytes().to_vec()
    }
    assert_eq!(bytes(0x01u8), [1]);
    assert_eq!(bytes(0x0201u16), [1, 2]);
    assert_eq!(bytes(1u32), [1, 0, 0, 0]);
    assert_eq!(bytes(1u64), [1, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(bytes(-1i32), [255; 4]);
    assert_eq!(bytes(-2i64), [254, 255, 255, 255, 255, 255, 255, 255]);
    assert_eq!(bytes(true), [1]);
    assert_eq!(bytes(Fx::ONE), 10_000i64.to_le_bytes());
    assert_eq!(<Fx as Cell>::TYPE_NAME, "Fx");
    assert_eq!(<u32 as Cell>::TYPE_NAME, "u32");
}

#[test]
fn arena_reuses_freed_slots_last_in_first_out() {
    let mut arena = Arena::new();
    let a = arena.alloc().unwrap();
    let b = arena.alloc().unwrap();
    let c = arena.alloc().unwrap();
    assert!(a.fresh && b.fresh && c.fresh);
    assert_eq!([a.index, b.index, c.index], [0, 1, 2]);
    assert_eq!(arena.live_count(), 3);

    assert!(arena.free(a.index, a.generation));
    assert!(arena.free(c.index, c.generation));
    assert!(
        !arena.free(c.index, c.generation),
        "double free is rejected"
    );
    assert!(!arena.is_alive(a.index, a.generation));
    assert_eq!(arena.live_slots().collect::<Vec<_>>(), [(1, 0)]);

    let d = arena.alloc().unwrap();
    let e = arena.alloc().unwrap();
    assert_eq!((d.index, d.generation, d.fresh), (2, 1, false));
    assert_eq!((e.index, e.generation, e.fresh), (0, 1, false));
    let f = arena.alloc().unwrap();
    assert_eq!((f.index, f.generation, f.fresh), (3, 0, true));
    assert_eq!(
        arena.live_slots().collect::<Vec<_>>(),
        [(0, 1), (1, 0), (2, 1), (3, 0)]
    );
    assert_eq!(arena.slot_count(), 4);
    assert_eq!(arena.live_count(), 4);

    // A stale id never matches the new occupant of its slot.
    assert!(!arena.is_alive(a.index, a.generation));
    assert!(!arena.free(a.index, a.generation));
    assert!(!arena.is_alive(99, 0));
}

#[test]
fn arena_state_is_hashed_like_any_column() {
    use parva_sim::{ColumnMeta, TableVisitor};

    #[derive(Default)]
    struct Seen(Vec<(String, u64)>);
    impl TableVisitor for Seen {
        fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
            self.0.push((meta.name.to_owned(), column.root_hash()));
        }
        fn scalar(&mut self, name: &'static str, value: u64) {
            self.0.push((name.to_owned(), value));
        }
    }

    let mut arena = Arena::new();
    let first = arena.alloc().unwrap();
    arena.alloc().unwrap();
    let mut before = Seen::default();
    arena.visit(&mut before);
    arena.free(first.index, first.generation);
    let mut after = Seen::default();
    arena.visit(&mut after);
    let names: Vec<_> = after.0.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["$generations", "$links", "$free_head", "$live"]);
    // Freeing changes generations, links, the free head and the live count.
    for (b, a) in before.0.iter().zip(&after.0) {
        assert_ne!(b.1, a.1, "{} did not change", b.0);
    }
}

#[test]
fn a_type_erased_column_reads_cells_as_values_and_reports_dirty_chunks() {
    let mut column = Column::from_cells(1, [1u32, 2, 3, 4, 5]); // 2 rows per chunk
    let erased: &dyn AnyColumn = &column;
    assert_eq!(erased.cell_value(0), Some(CellValue::Unsigned(1)));
    assert_eq!(erased.cell_value(4), Some(CellValue::Unsigned(5)));
    assert_eq!(erased.cell_value(5), None);
    assert!((0..3).all(|chunk| erased.is_dirty(chunk)));
    assert!(!erased.is_dirty(3), "no such chunk");

    column.clear_dirty();
    column.set(2, 9); // chunk 1
    let erased: &dyn AnyColumn = &column;
    assert_eq!(
        (0..3)
            .map(|chunk| erased.is_dirty(chunk))
            .collect::<Vec<_>>(),
        [false, true, false]
    );

    // Every built-in cell type has a value; the values keep the type's meaning.
    assert_eq!(true.to_value(), CellValue::Bool(true));
    assert_eq!((-3i32).to_value(), CellValue::Signed(-3));
    assert_eq!(u64::MAX.to_value(), CellValue::Unsigned(u64::MAX));
    assert_eq!(Fx::from_int(2).to_value(), CellValue::Fx(Fx::from_int(2)));
}

#[test]
fn cell_values_compare_by_meaning_and_refuse_nonsense() {
    use CellValue::*;
    assert_eq!(Unsigned(3).compare(&Unsigned(4)), Some(Ordering::Less));
    // Mixed signedness compares by mathematical value, with no wrap-around.
    assert_eq!(
        Unsigned(u64::MAX).compare(&Signed(-1)),
        Some(Ordering::Greater)
    );
    assert_eq!(Signed(-1).compare(&Unsigned(0)), Some(Ordering::Less));
    assert_eq!(
        Fx(parva_det::Fx::ONE).compare(&Fx(parva_det::Fx::ZERO)),
        Some(Ordering::Greater)
    );
    assert_eq!(Bool(false).compare(&Bool(true)), Some(Ordering::Less));
    assert_eq!(Id(7).compare(&Id(7)), Some(Ordering::Equal));
    // Different kinds and series do not compare.
    assert_eq!(Unsigned(1).compare(&Fx(parva_det::Fx::ONE)), None);
    assert_eq!(Id(1).compare(&Unsigned(1)), None);
    assert_eq!(Series(vec![]).compare(&Series(vec![])), None);

    assert!(ValueKind::Unsigned.comparable_with(ValueKind::Signed));
    assert!(!ValueKind::Fx.comparable_with(ValueKind::Unsigned));
    assert!(!ValueKind::Series.comparable_with(ValueKind::Series));
}

#[test]
fn update_rows_leaves_what_an_update_for_each_row_leaves() {
    // Ascending, unsorted, repeated, past the end (of the column and of its
    // last chunk), one chunk only, and nothing at all.
    let cases: [&[usize]; 6] = [
        &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9],
        &[9, 1, 8, 1, 0],
        &[5, 5, 5],
        &[10, 11, 400, 2],
        &[4, 6],
        &[],
    ];
    for rows in cases {
        let mut one_by_one = column_of(2, 10); // 4 rows per chunk
        one_by_one.clear_dirty();
        let mut at_once = one_by_one.clone();
        let before = one_by_one.clone();

        for &row in rows {
            one_by_one.update(row, |cell| *cell = *cell * 3 + row as u64);
        }
        at_once.update_rows(rows, |row, cell| *cell = *cell * 3 + row as u64);

        assert_eq!(at_once, one_by_one, "{rows:?}");
        assert_eq!(
            at_once.dirty_chunks().collect::<Vec<_>>(),
            one_by_one.dirty_chunks().collect::<Vec<_>>(),
            "{rows:?}"
        );
        for chunk in 0..before.chunk_count() {
            assert_eq!(
                at_once.shares_chunk(&before, chunk),
                one_by_one.shares_chunk(&before, chunk),
                "{rows:?}, chunk {chunk}"
            );
        }
        assert_eq!(at_once.root_hash(), at_once.root_hash_from_scratch());
        assert_eq!(at_once.root_hash(), one_by_one.root_hash());
        // The snapshot never moves.
        assert_eq!(before, column_of(2, 10));
    }
}

#[test]
fn update_rows_that_writes_nothing_keeps_the_storage_shared() {
    let mut column = column_of(2, 10);
    let snapshot = column.clone();
    column.update_rows(&[10, 99], |_, cell| *cell = 0);
    column.update_rows(&[], |_, cell| *cell = 0);
    assert!(column.shares_storage(&snapshot));
}

#[test]
fn arena_walks_the_slots_a_slice_owns() {
    let mut arena = Arena::new();
    // Three chunks of the allocator's columns, with holes and reused slots.
    let slots: Vec<_> = (0..2500).map(|_| arena.alloc().unwrap()).collect();
    for slot in slots.iter().filter(|slot| slot.index % 11 < 3) {
        assert!(arena.free(slot.index, slot.generation));
    }
    for _ in 0..100 {
        arena.alloc().unwrap();
    }

    let slices = [
        Slice::ALL,
        Slice::new(0, 7),
        Slice::new(6, 7),
        Slice::new(3, 28),
        Slice::new(1024, 1025),
        Slice::new(2499, 2500),
        Slice::new(4000, 5000),
        Slice::new(0, u64::MAX),
        Slice::new(u64::MAX - 1, u64::MAX),
        Slice::new(0, 0),
    ];
    for slice in slices {
        let filtered: Vec<_> = arena
            .live_slots()
            .filter(|(index, _)| slice.contains(u64::from(*index)))
            .collect();
        let stepped: Vec<_> = arena.live_slots_in(slice).collect();
        assert_eq!(stepped, filtered, "{slice:?}");
    }
    assert_eq!(Arena::new().live_slots_in(Slice::ALL).count(), 0);
}
