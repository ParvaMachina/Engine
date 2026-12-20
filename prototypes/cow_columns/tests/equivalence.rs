//! The three column implementations must be indistinguishable from outside.

use cow_columns::{
    Column, CowColumn, DoubleBufferColumn, RowSel, VecColumn, Workload, World, WorldSnapshot,
    WorldSpec,
};

const SEED: u64 = 0xC0FFEE;
const CHUNK_SIZES: [usize; 3] = [256, 1024, 4096];
const WORKLOADS: [Workload; 3] = [Workload::P10, Workload::P10Scattered, Workload::P100];

fn cells<C: Column>(world: &World<C>) -> Vec<u64> {
    world
        .statics()
        .iter()
        .chain(world.dynamics())
        .flat_map(|column| (0..column.len()).map(|row| column.get(row)))
        .collect()
}

/// All cells a snapshot holds, in the same order as `cells`.
fn snapshot_cells<C: Column>(world: &World<C>, snapshot: &WorldSnapshot<C>) -> Vec<u64> {
    let static_rows = world.statics().iter().map(Column::len);
    let dynamic_rows = world.dynamics().iter().map(Column::len);
    snapshot
        .statics
        .iter()
        .chain(&snapshot.dynamics)
        .zip(static_rows.chain(dynamic_rows))
        .flat_map(|(column_snapshot, rows)| {
            (0..rows).map(|row| C::snapshot_get(column_snapshot, row))
        })
        .collect()
}

/// Runs the three implementations side by side for 1000 ticks.
///
/// With `hold_snapshots` every tick also takes a snapshot and keeps the
/// previous one alive, like the benchmark does: that makes every CoW chunk
/// shared at the start of the next tick, so the copy-on-write branch runs and
/// the live world must still match the baselines afterwards.
fn check_equivalence(hold_snapshots: bool) {
    let spec = WorldSpec::small();
    for chunk_rows in CHUNK_SIZES {
        for workload in WORKLOADS {
            let mut vec_world = World::<VecColumn>::new(spec, chunk_rows, SEED);
            let mut double_world = World::<DoubleBufferColumn>::new(spec, chunk_rows, SEED);
            let mut cow_world = World::<CowColumn>::new(spec, chunk_rows, SEED);
            let context = format!(
                "chunk {chunk_rows}, {}, hold_snapshots {hold_snapshots}",
                workload.name()
            );
            let mut held_double = double_world.snapshot();
            let mut held_cow = cow_world.snapshot();

            for tick in 0..1000 {
                vec_world.tick(tick, workload);
                double_world.tick(tick, workload);
                cow_world.tick(tick, workload);
                if hold_snapshots {
                    held_double = double_world.snapshot();
                    held_cow = cow_world.snapshot();
                }
                // Frequent checkpoints keep the CoW leaf cache honest: a stale
                // leaf would surface as a hash mismatch at the next one.
                if tick % 50 == 0 || tick == 999 {
                    let expected = vec_world.state_hash();
                    assert_eq!(
                        expected,
                        double_world.state_hash(),
                        "{context}, tick {tick}"
                    );
                    assert_eq!(expected, cow_world.state_hash(), "{context}, tick {tick}");
                    if hold_snapshots {
                        let expected_cells = cells(&vec_world);
                        assert_eq!(
                            expected_cells,
                            snapshot_cells(&double_world, &held_double),
                            "{context}, tick {tick}: double buffer snapshot"
                        );
                        assert_eq!(
                            expected_cells,
                            snapshot_cells(&cow_world, &held_cow),
                            "{context}, tick {tick}: cow snapshot"
                        );
                    }
                }
            }
            std::hint::black_box((&held_double, &held_cow));

            assert_eq!(
                vec_world.state_hash(),
                double_world.state_hash(),
                "{context}: double buffer"
            );
            assert_eq!(
                vec_world.state_hash(),
                cow_world.state_hash(),
                "{context}: cow"
            );
            assert_eq!(
                cells(&vec_world),
                cells(&double_world),
                "{context}: cells (double buffer)"
            );
            assert_eq!(
                cells(&vec_world),
                cells(&cow_world),
                "{context}: cells (cow)"
            );
        }
    }
}

#[test]
fn equivalence_after_1000_ticks() {
    check_equivalence(false);
}

#[test]
fn equivalence_after_1000_ticks_with_snapshots_held() {
    check_equivalence(true);
}

fn snapshot_stays_frozen<C: Column>(workload: Workload, chunk_rows: usize) {
    let mut world = World::<C>::new(WorldSpec::small(), chunk_rows, SEED);
    for tick in 0..10 {
        world.tick(tick, workload);
    }
    let frozen_cells = cells(&world);
    let hash_then = world.state_hash();
    let snapshot = world.snapshot();

    for tick in 10..40 {
        world.tick(tick, workload);
    }
    assert_ne!(
        hash_then,
        world.state_hash(),
        "the world must have moved on"
    );

    let from_snapshot: Vec<u64> = snapshot
        .statics
        .iter()
        .chain(&snapshot.dynamics)
        .enumerate()
        .flat_map(|(index, column_snapshot)| {
            let rows = if index < world.statics().len() {
                world.statics()[index].len()
            } else {
                world.dynamics()[index - world.statics().len()].len()
            };
            (0..rows).map(move |row| C::snapshot_get(column_snapshot, row))
        })
        .collect();
    assert_eq!(
        frozen_cells,
        from_snapshot,
        "{} snapshot changed after later writes ({}, chunk {chunk_rows})",
        C::NAME,
        workload.name()
    );
}

#[test]
fn snapshots_are_immutable() {
    for chunk_rows in CHUNK_SIZES {
        for workload in WORKLOADS {
            snapshot_stays_frozen::<VecColumn>(workload, chunk_rows);
            snapshot_stays_frozen::<DoubleBufferColumn>(workload, chunk_rows);
            snapshot_stays_frozen::<CowColumn>(workload, chunk_rows);
        }
    }
}

#[test]
fn cow_hash_is_incremental() {
    let mut world = World::<CowColumn>::new(WorldSpec::small(), 256, SEED);
    world.state_hash();
    let after_build = world.leaves_rehashed();
    assert_eq!(
        after_build,
        world.leaf_count(),
        "first hash builds every leaf"
    );

    // Tick 1 writes a contiguous 10% block of the dynamic rows and does not
    // touch the static table, so most leaves must stay cached.
    world.tick(1, Workload::P10);
    world.state_hash();
    let rehashed = world.leaves_rehashed() - after_build;
    assert!(rehashed > 0, "written chunks must be rehashed");
    assert!(
        rehashed < world.leaf_count() / 2,
        "rehashed {rehashed} of {} leaves",
        world.leaf_count()
    );

    // No write, no rehash.
    let before = world.leaves_rehashed();
    world.state_hash();
    assert_eq!(world.leaves_rehashed(), before);
}

fn single_cell_changes_hash<C: Column>() -> u64 {
    let mut column = C::new(1000, 256, |row| row as u64);
    let before = column.root_hash();
    column.update(
        RowSel {
            start: 777,
            end: 778,
            stride: 1,
        },
        |_, old| old + 1,
    );
    column.end_tick();
    assert_eq!(column.get(777), 778);
    assert_eq!(column.get(776), 776);
    let after = column.root_hash();
    assert_ne!(before, after);
    after
}

#[test]
fn one_cell_change_moves_the_root_identically() {
    let expected = single_cell_changes_hash::<VecColumn>();
    assert_eq!(expected, single_cell_changes_hash::<DoubleBufferColumn>());
    assert_eq!(expected, single_cell_changes_hash::<CowColumn>());
}
