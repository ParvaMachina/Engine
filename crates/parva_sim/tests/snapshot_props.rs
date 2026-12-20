//! Property tests for the storage layer (`proptest`).
//!
//! Random operation sequences are replayed against a plain model, and after
//! every step three properties are checked:
//!
//! 1. a snapshot never changes, whatever is written to the live column or
//!    world afterwards;
//! 2. the copy-on-write column holds exactly what a plain `Vec` model holds;
//! 3. the incremental hash (cached chunk and column hashes) equals the hash
//!    computed from scratch, and equals an independent restatement of the hash
//!    definition applied to the model.

use std::collections::BTreeMap;

use parva_det::{CanonWriter, Fx, StableHasher};
use parva_sim::{CellValue, Change, Column, Table, World, diff};
use proptest::prelude::*;

/// Independent restatement of the column hash definition.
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

/// Operations on a single column. Row selectors are reduced modulo the current
/// length, so every generated sequence is valid.
#[derive(Clone, Debug)]
enum ColumnOp {
    Set(usize, u64),
    Push(u64),
    Update(usize, u64),
    ChunksMut(u64),
    ChunkMut(usize, u64),
    Snapshot,
    ClearDirty,
    DropSnapshot(usize),
}

fn column_op() -> impl Strategy<Value = ColumnOp> {
    prop_oneof![
        3 => (any::<usize>(), 0..1_000u64).prop_map(|(row, value)| ColumnOp::Set(row, value)),
        1 => (0..1_000u64).prop_map(ColumnOp::Push),
        1 => (any::<usize>(), 0..50u64).prop_map(|(row, delta)| ColumnOp::Update(row, delta)),
        1 => (0..5u64).prop_map(ColumnOp::ChunksMut),
        1 => (any::<usize>(), 0..5u64).prop_map(|(chunk, delta)| ColumnOp::ChunkMut(chunk, delta)),
        1 => Just(ColumnOp::Snapshot),
        1 => Just(ColumnOp::ClearDirty),
        1 => any::<usize>().prop_map(ColumnOp::DropSnapshot),
    ]
}

/// One live column, its `Vec` model, and the snapshots taken so far with the
/// model contents each must keep.
struct ColumnCase {
    shift: u32,
    column: Column<u64>,
    model: Vec<u64>,
    snapshots: Vec<(Column<u64>, Vec<u64>)>,
    /// Model contents at the last `clear_dirty`.
    at_clear: Vec<u64>,
}

impl ColumnCase {
    fn new(shift: u32, initial: Vec<u64>) -> Self {
        ColumnCase {
            shift,
            column: Column::from_cells(shift, initial.iter().copied()),
            at_clear: initial.clone(),
            model: initial,
            snapshots: Vec::new(),
        }
    }

    fn rows_per_chunk(&self) -> usize {
        1usize << self.shift
    }

    fn apply(&mut self, op: &ColumnOp) {
        let rows = self.rows_per_chunk();
        match *op {
            ColumnOp::Set(row, value) if !self.model.is_empty() => {
                let row = row % self.model.len();
                self.model[row] = value;
                assert!(self.column.set(row, value));
            }
            ColumnOp::Update(row, delta) if !self.model.is_empty() => {
                let row = row % self.model.len();
                self.model[row] += delta;
                assert!(self.column.update(row, |cell| *cell += delta));
            }
            ColumnOp::Push(value) => {
                self.model.push(value);
                self.column.push(value);
            }
            ColumnOp::ChunksMut(delta) => {
                for cell in &mut self.model {
                    *cell += delta;
                }
                for chunk in self.column.chunks_mut() {
                    for cell in chunk {
                        *cell += delta;
                    }
                }
            }
            ColumnOp::ChunkMut(chunk, delta) if !self.model.is_empty() => {
                let chunk = chunk % self.column.chunk_count();
                for cell in self.model.chunks_mut(rows).nth(chunk).unwrap() {
                    *cell += delta;
                }
                for cell in self.column.chunk_mut(chunk).unwrap() {
                    *cell += delta;
                }
            }
            ColumnOp::Snapshot => {
                self.snapshots
                    .push((self.column.clone(), self.model.clone()));
            }
            ColumnOp::ClearDirty => {
                self.column.clear_dirty();
                self.at_clear = self.model.clone();
            }
            ColumnOp::DropSnapshot(at) if !self.snapshots.is_empty() => {
                let at = at % self.snapshots.len();
                self.snapshots.remove(at);
            }
            // Selectors on an empty column or snapshot list: nothing to do.
            _ => {}
        }
    }

    fn check(&self, step: usize, op: &ColumnOp) {
        let context = format!("step {step} after {op:?}");

        // 2. Same content as the Vec model.
        assert_eq!(
            self.column.to_vec(),
            self.model,
            "model mismatch, {context}"
        );
        assert_eq!(self.column.len(), self.model.len(), "{context}");
        for (row, expected) in self.model.iter().enumerate() {
            assert_eq!(self.column.get(row), Some(expected), "row {row}, {context}");
        }

        // 1. Snapshots are frozen.
        for (index, (snapshot, expected)) in self.snapshots.iter().enumerate() {
            assert_eq!(
                &snapshot.to_vec(),
                expected,
                "snapshot {index} changed, {context}"
            );
        }

        // 3. Incremental == scratch == model, for the live column and every snapshot.
        let rows = self.rows_per_chunk();
        let scratch = self.column.root_hash_from_scratch();
        assert_eq!(self.column.root_hash(), scratch, "live hash, {context}");
        assert_eq!(
            scratch,
            model_root(&self.model, rows),
            "model hash, {context}"
        );
        for (index, (snapshot, expected)) in self.snapshots.iter().enumerate() {
            assert_eq!(
                snapshot.root_hash(),
                snapshot.root_hash_from_scratch(),
                "snapshot {index} incremental hash, {context}"
            );
            assert_eq!(
                snapshot.root_hash(),
                model_root(expected, rows),
                "snapshot {index} model hash, {context}"
            );
        }

        // A chunk that is not dirty is unchanged since the last `clear_dirty`.
        for (index, chunk) in self.model.chunks(rows).enumerate() {
            let unchanged = self.at_clear.chunks(rows).nth(index) == Some(chunk);
            if !self.column.is_dirty(index) {
                assert!(unchanged, "clean chunk {index} changed, {context}");
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn column_matches_vec_model_and_snapshots_stay_frozen(
        shift in 1u32..=4,
        initial in proptest::collection::vec(0..1_000u64, 0..70),
        ops in proptest::collection::vec(column_op(), 0..120),
    ) {
        let mut case = ColumnCase::new(shift, initial);
        case.check(0, &ColumnOp::Snapshot);
        for (step, op) in ops.iter().enumerate() {
            case.apply(op);
            case.check(step + 1, op);
        }
    }
}

mod world_tables {
    use parva_sim::{Fx, Table};

    #[derive(Table)]
    #[table(name = "owner", kind = Dynamic)]
    pub struct Owner {
        pub treasury: Fx,
    }

    #[derive(Table)]
    #[table(name = "unit", kind = Dynamic)]
    pub struct Unit {
        #[relation]
        pub owner: OwnerId,
        pub strength: u32,
        pub morale: Fx,
        #[derived]
        pub cached_power: u64,
    }
}
use world_tables::{Owner, OwnerId, OwnerTable, Unit, UnitId, UnitTable};

type UnitModel = BTreeMap<UnitId, (OwnerId, u32, Fx)>;

fn read_units(table: &UnitTable) -> UnitModel {
    table
        .ids()
        .map(|id| {
            let row = table.get(id).unwrap();
            (id, (row.owner, row.strength, row.morale))
        })
        .collect()
}

/// Operations on the world. `owner` selectors: `0` is "no owner", otherwise one
/// of the four real owners; unit selectors are reduced modulo the live units.
#[derive(Clone, Debug)]
enum WorldOp {
    Insert {
        owner: u8,
        strength: u32,
        morale: i64,
    },
    Remove(usize),
    SetOwner(usize, u8),
    SetStrength(usize, u32),
    SetDerived(usize, u64),
    Snapshot,
}

fn world_op() -> impl Strategy<Value = WorldOp> {
    prop_oneof![
        3 => (0u8..6, 0..100u32, 0..20_000i64)
            .prop_map(|(owner, strength, morale)| WorldOp::Insert { owner, strength, morale }),
        1 => any::<usize>().prop_map(WorldOp::Remove),
        1 => (any::<usize>(), 0u8..6).prop_map(|(unit, owner)| WorldOp::SetOwner(unit, owner)),
        1 => (any::<usize>(), 0..100u32).prop_map(|(unit, strength)| WorldOp::SetStrength(unit, strength)),
        1 => (any::<usize>(), any::<u64>()).prop_map(|(unit, power)| WorldOp::SetDerived(unit, power)),
        1 => Just(WorldOp::Snapshot),
    ]
}

/// A full world, its model, and the snapshots with the model each must keep.
struct WorldCase {
    world: World,
    owners: Vec<OwnerId>,
    model: UnitModel,
    snapshots: Vec<(parva_sim::Snapshot, UnitModel, u64)>,
}

impl WorldCase {
    fn new() -> Self {
        let mut world = World::new();
        let mut owner_table = OwnerTable::new();
        let owners: Vec<_> = (0..4)
            .map(|n| {
                owner_table
                    .insert(Owner {
                        treasury: Fx::from_int(n),
                    })
                    .unwrap()
            })
            .collect();
        world.insert(owner_table).unwrap();
        world.insert(UnitTable::new()).unwrap();
        WorldCase {
            world,
            owners,
            model: UnitModel::new(),
            snapshots: Vec::new(),
        }
    }

    fn units(&mut self) -> &mut UnitTable {
        self.world.table_mut::<UnitTable>().unwrap()
    }

    fn owner(&self, selector: u8) -> OwnerId {
        match selector {
            0 => OwnerId::NONE,
            n => self.owners[(usize::from(n) - 1) % self.owners.len()],
        }
    }

    fn unit(&self, selector: usize) -> Option<UnitId> {
        let ids: Vec<_> = self.model.keys().copied().collect();
        (!ids.is_empty()).then(|| ids[selector % ids.len()])
    }

    fn apply(&mut self, op: &WorldOp) {
        match *op {
            WorldOp::Insert {
                owner,
                strength,
                morale,
            } => {
                let owner = self.owner(owner);
                let morale = Fx::from_raw(morale);
                let id = self
                    .units()
                    .insert(Unit {
                        owner,
                        strength,
                        morale,
                        cached_power: 0,
                    })
                    .unwrap();
                assert!(self.model.insert(id, (owner, strength, morale)).is_none());
            }
            WorldOp::Remove(selector) => {
                if let Some(id) = self.unit(selector) {
                    let removed = self.units().remove(id).unwrap();
                    let (owner, strength, morale) = self.model.remove(&id).unwrap();
                    assert_eq!(
                        (removed.owner, removed.strength, removed.morale),
                        (owner, strength, morale)
                    );
                }
            }
            WorldOp::SetOwner(selector, owner) => {
                if let Some(id) = self.unit(selector) {
                    let owner = self.owner(owner);
                    assert!(self.units().set_owner(id, owner));
                    self.model.get_mut(&id).unwrap().0 = owner;
                }
            }
            WorldOp::SetStrength(selector, strength) => {
                if let Some(id) = self.unit(selector) {
                    assert!(self.units().set_strength(id, strength));
                    self.model.get_mut(&id).unwrap().1 = strength;
                }
            }
            WorldOp::SetDerived(selector, power) => {
                // Derived columns change freely without touching the hash.
                if let Some(id) = self.unit(selector) {
                    assert!(self.units().set_cached_power(id, power));
                }
            }
            WorldOp::Snapshot => {
                let snapshot = self.world.snapshot();
                let hash = snapshot.hash();
                self.snapshots.push((snapshot, self.model.clone(), hash));
            }
        }
    }

    fn check(&self, step: usize, op: &WorldOp) {
        let context = format!("step {step} after {op:?}");
        let table = self.world.table::<UnitTable>().unwrap();

        // Same live rows, in id order, as the model.
        assert_eq!(read_units(table), self.model, "units vs model, {context}");
        assert_eq!(table.len(), self.model.len(), "{context}");

        // The reverse index agrees with the model for every owner (and NONE).
        for owner in self.owners.iter().copied().chain([OwnerId::NONE]) {
            let expected: Vec<UnitId> = self
                .model
                .iter()
                .filter(|(_, (o, _, _))| *o == owner && !owner.is_none())
                .map(|(id, _)| *id)
                .collect();
            assert_eq!(table.by_owner(owner), expected, "by_owner, {context}");
        }
        // ... and equals a rebuild from the columns.
        let mut rebuilt = table.clone();
        rebuilt.rebuild_indexes();
        for owner in &self.owners {
            assert_eq!(
                rebuilt.by_owner(*owner),
                table.by_owner(*owner),
                "{context}"
            );
        }

        // Incremental world hash == scratch hash.
        assert_eq!(
            self.world.hash(),
            self.world.hash_from_scratch(),
            "{context}"
        );

        // Snapshots are frozen: same rows, same hash, incremental == scratch.
        for (index, (snapshot, expected, hash)) in self.snapshots.iter().enumerate() {
            let frozen = snapshot.table::<UnitTable>().unwrap();
            assert_eq!(
                &read_units(frozen),
                expected,
                "snapshot {index} rows changed, {context}"
            );
            assert_eq!(
                snapshot.hash(),
                *hash,
                "snapshot {index} hash moved, {context}"
            );
            assert_eq!(snapshot.hash(), snapshot.hash_from_scratch(), "{context}");

            // The diff against the live world is empty exactly when the hashes
            // agree, and what it reports about a cell is what the two tables hold.
            let result = diff(snapshot.as_world(), &self.world, u32::MAX);
            assert!(!result.truncated, "{context}");
            assert_eq!(
                result.is_empty(),
                snapshot.hash() == self.world.hash(),
                "diff vs hash, snapshot {index}, {context}"
            );
            for change in &result.changes {
                let Change::Cell(cell) = change else { continue };
                if cell.column != "strength" {
                    continue;
                }
                let value = |table: &UnitTable| {
                    table
                        .strength_column()
                        .get(cell.row as usize)
                        .map(|value| CellValue::Unsigned(u64::from(*value)))
                };
                assert_eq!(value(frozen), Some(cell.before.clone()), "{context}");
                assert_eq!(value(table), Some(cell.after.clone()), "{context}");
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn world_matches_model_and_snapshots_stay_frozen(
        ops in proptest::collection::vec(world_op(), 0..150),
    ) {
        let mut case = WorldCase::new();
        case.check(0, &WorldOp::Snapshot);
        for (step, op) in ops.iter().enumerate() {
            case.apply(op);
            case.check(step + 1, op);
        }
    }

    /// Two worlds fed the same operations end bit-identical, whatever the
    /// snapshots taken along the way (a snapshot must not perturb the state).
    #[test]
    fn equal_histories_give_equal_hashes_and_bytes(
        ops in proptest::collection::vec(world_op(), 0..120),
    ) {
        let mut with_snapshots = WorldCase::new();
        let mut without = WorldCase::new();
        for op in &ops {
            with_snapshots.apply(op);
            without.apply(op);
            // The second world drops its snapshots at once, so its writes never copy a chunk.
            without.snapshots.clear();
        }
        prop_assert_eq!(with_snapshots.world.hash(), without.world.hash());
        prop_assert_eq!(
            with_snapshots.world.canonical_bytes(),
            without.world.canonical_bytes()
        );
    }
}
