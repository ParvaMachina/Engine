//! A table of a fixed size (`TableRegistry::set_row_count`) or of a bounded one
//! (`set_max_row_count`): a save with another number of rows, or with more, is
//! refused before any of them is read, and none is written.

mod common;

use parva_save::{
    DocTable, Expect, Limits, LoadedSave, MigrationOp, MigrationStep, SaveError, TableRegistry,
    encode_sim, load_save,
};

use common::*;

fn load(bytes: Vec<u8>, registry: &TableRegistry) -> Result<LoadedSave, SaveError> {
    load_save(bytes, registry, &Expect::default(), &Limits::default())
}

fn with_regions(rows: u32) -> TableRegistry {
    let mut registry = registry();
    registry
        .set_row_count("region", u64::from(rows))
        .expect("the table is registered");
    registry
}

/// The save with one column of `region` a byte short: a load that reads the
/// column refuses it for that.
fn with_a_short_column() -> Vec<u8> {
    rewrite_save(&aged_save(), |sections, _| {
        section_named(sections, "table/region/col/wealth").raw.pop();
    })
}

fn assert_refused(result: Result<LoadedSave, SaveError>, rows: u32) {
    let error = result.expect_err("the save is refused");
    assert!(
        matches!(
            &error,
            SaveError::RowCount { table, expected, actual }
                if table == "region"
                    && *expected == u64::from(rows)
                    && *actual == u64::from(REGIONS)
        ),
        "{error}"
    );
}

#[test]
fn a_table_of_its_fixed_size_loads() {
    let loaded = load(aged_save(), &with_regions(REGIONS)).expect("the save loads");
    assert!(loaded.migration.is_none());
}

#[test]
fn more_or_fewer_rows_than_the_game_has_are_refused_before_they_are_read() {
    for rows in [REGIONS - 1, REGIONS + 1] {
        assert_refused(load(aged_save(), &with_regions(rows)), rows);
        assert!(matches!(
            load(with_a_short_column(), &registry()),
            Err(SaveError::ColumnMismatch { .. })
        ));
        assert_refused(load(with_a_short_column(), &with_regions(rows)), rows);
    }
}

#[test]
fn the_migrating_route_refuses_it_too_and_inspection_reads_it() {
    let mut registry = with_regions(REGIONS + 1);
    registry
        .set_save_schema(2)
        .expect("a schema")
        .add_migration(MigrationStep {
            from: 1,
            to: 2,
            ops: Vec::new(),
        })
        .expect("a step");
    assert_refused(load(with_a_short_column(), &registry), REGIONS + 1);
    let loaded = load(aged_save(), &registry.for_inspection()).expect("looking at it reads it");
    assert!(loaded.migration.is_some());
    let loaded = load(aged_save(), &with_regions(REGIONS - 1).for_inspection())
        .expect("looking at it reads it");
    assert!(loaded.migration.is_none());
}

#[test]
fn a_table_a_step_adds_is_held_to_the_count_as_the_step_made_it() {
    let step = |rows: u32| {
        let mut ledgers = LedgerTable::new();
        for _ in 0..rows {
            ledgers
                .insert(Ledger {
                    collected: 0,
                    births: 0,
                    deaths: 0,
                })
                .expect("room");
        }
        let mut registry = registry();
        registry
            .set_row_count("ledger", 2)
            .expect("registered")
            .set_save_schema(2)
            .expect("a schema")
            .add_migration(MigrationStep {
                from: 1,
                to: 2,
                ops: vec![
                    MigrationOp::DropTable {
                        table: "ledger".to_owned(),
                    },
                    MigrationOp::AddTable {
                        table: DocTable::from_table(&ledgers).expect("the table"),
                    },
                ],
            })
            .expect("a step");
        registry
    };
    // The file has one row; the step brings two.
    load(aged_save(), &step(2)).expect("the migrated save loads");
    let error = load(aged_save(), &step(3)).expect_err("three rows are not two");
    assert!(
        matches!(&error, SaveError::RowCount { table, expected: 2, actual: 3 } if table == "ledger"),
        "{error}"
    );
}

#[test]
fn a_world_of_another_size_is_not_written_and_only_a_registered_table_has_a_size() {
    let error = encode_sim(
        &aged_sim(),
        &identity(),
        &with_regions(REGIONS + 1),
        &options(),
    )
    .expect_err("the save is not written");
    assert!(matches!(error, SaveError::RowCount { .. }), "{error}");

    let mut registry = registry();
    let error = registry.set_row_count("ghost", 1).map(drop);
    assert!(matches!(error, Err(SaveError::Registry(_))), "{error:?}");
}

#[test]
fn an_upper_bound_refuses_more_rows_before_they_are_read_and_takes_fewer() {
    let bounded = |rows: u32| {
        let mut registry = registry();
        registry
            .set_max_row_count("region", u64::from(rows))
            .expect("the table is registered");
        registry
    };
    for rows in [REGIONS, REGIONS + 1] {
        load(aged_save(), &bounded(rows)).expect("the save loads");
    }
    for registry in [bounded(REGIONS - 1), bounded(REGIONS - 1).for_inspection()] {
        let error = load(with_a_short_column(), &registry).expect_err("too many rows");
        assert!(
            matches!(&error, SaveError::LimitExceeded { what, limit, actual }
                if what == "rows of `region`"
                    && *limit == u64::from(REGIONS - 1)
                    && *actual == u64::from(REGIONS)),
            "{error}"
        );
    }
    let error = encode_sim(&aged_sim(), &identity(), &bounded(REGIONS - 1), &options())
        .expect_err("the save is not written");
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");
}

#[test]
fn a_save_of_another_map_or_content_says_so_rather_than_its_size() {
    let registry = with_regions(REGIONS + 1);
    let load = |expect: Expect| load_save(aged_save(), &registry, &expect, &Limits::default());
    let error = load(Expect {
        map_fingerprint: Some([1; 32]),
        ..Expect::default()
    })
    .expect_err("another map");
    assert!(matches!(error, SaveError::MapMismatch), "{error}");
    let error = load(Expect {
        content_fingerprint: Some([1; 32]),
        ..Expect::default()
    })
    .expect_err("other content");
    assert!(matches!(error, SaveError::ContentMismatch), "{error}");
}
