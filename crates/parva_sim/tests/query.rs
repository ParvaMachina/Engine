//! The generic query API: tables and columns by name, cells as `CellValue`s.

use parva_sim::{
    CellValue, CmpOp, Dir, Fx, HistoryEvery, HistoryTable, MAX_QUERY_LIMIT, Query, QueryError,
    RowId, Table, World,
};

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
struct Country {
    treasury: Fx,
    population: u32,
    stable: bool,
    delta: i64,
    #[relation]
    ally: CountryId,
    #[history(len = 3, every = "monthly")]
    prestige: u32,
    #[save(skip)]
    #[derived]
    rank: u32,
}

#[derive(Table)]
#[table(name = "empty", id = EmptyId, kind = Static)]
#[allow(dead_code)]
struct Empty {
    marker: u8,
}

fn world() -> (World, Vec<CountryId>) {
    let mut table = CountryTable::new();
    // treasury: 50, 20, 20, 90, 5; population: 10..50; delta: -2..2
    let rows = [
        (50, 10, true),
        (20, 20, false),
        (20, 30, true),
        (90, 40, true),
        (5, 50, false),
    ];
    let mut ids = Vec::new();
    for (n, (treasury, population, stable)) in rows.into_iter().enumerate() {
        let ally = if n == 0 { CountryId::NONE } else { ids[0] };
        ids.push(
            table
                .insert(Country {
                    treasury: Fx::from_int(treasury),
                    population,
                    stable,
                    delta: n as i64 - 2,
                    ally,
                    prestige: n as u32,
                    rank: 100 + n as u32,
                })
                .unwrap(),
        );
    }
    table.sample_history(HistoryEvery::Monthly);
    let mut world = World::new();
    world.insert(table).unwrap();
    world.insert(EmptyTable::new()).unwrap();
    (world, ids)
}

fn slots(result: &parva_sim::QueryResult) -> Vec<u32> {
    result.rows.iter().map(|row| row.index).collect()
}

#[test]
fn a_bare_query_returns_every_live_row_with_every_column() {
    let (mut world, ids) = world();
    let result = world.query(&Query::new("country")).unwrap();
    assert_eq!(result.table, "country");
    assert_eq!(
        result.columns,
        [
            "treasury",
            "population",
            "stable",
            "delta",
            "ally",
            "prestige",
            "rank",
            "prestige_history"
        ]
    );
    assert_eq!(result.matched, 5);
    assert_eq!(slots(&result), [0, 1, 2, 3, 4]);
    let first = &result.rows[0];
    assert_eq!((first.index, first.generation), (0, 0));
    assert_eq!(first.cells[0], CellValue::Fx(Fx::from_int(50)));
    assert_eq!(first.cells[1], CellValue::Unsigned(10));
    assert_eq!(first.cells[2], CellValue::Bool(true));
    assert_eq!(first.cells[3], CellValue::Signed(-2));
    assert_eq!(first.cells[4], CellValue::Id(CountryId::NONE.to_raw()));
    // A column that is not canonical is still readable.
    assert_eq!(first.cells[6], CellValue::Unsigned(100));
    // So is the history ring, as a series, oldest first.
    assert_eq!(
        first.cells[7],
        CellValue::Series(vec![
            CellValue::Unsigned(0),
            CellValue::Unsigned(0),
            CellValue::Unsigned(0)
        ])
    );
    assert_eq!(result.rows[1].cells[4], CellValue::Id(ids[0].to_raw()));

    // Removed rows are not rows.
    let table = world.table_mut::<CountryTable>().unwrap();
    table.remove(ids[1]).unwrap();
    let result = world.query(&Query::new("country")).unwrap();
    assert_eq!(slots(&result), [0, 2, 3, 4]);
    assert_eq!(result.matched, 4);
}

#[test]
fn filters_combine_and_compare_by_kind() {
    let (world, ids) = world();
    let run = |query: Query| slots(&world.query(&query).unwrap());

    let poor = Query::new("country").filter("treasury", CmpOp::Lt, CellValue::Fx(Fx::from_int(30)));
    assert_eq!(run(poor.clone()), [1, 2, 4]);
    assert_eq!(
        run(poor
            .clone()
            .filter("stable", CmpOp::Eq, CellValue::Bool(true))),
        [2]
    );
    // Unsigned and signed integers compare by value, whichever the column.
    assert_eq!(
        run(Query::new("country").filter("population", CmpOp::Ge, CellValue::Signed(30))),
        [2, 3, 4]
    );
    assert_eq!(
        run(Query::new("country").filter("delta", CmpOp::Lt, CellValue::Unsigned(1))),
        [0, 1, 2]
    );
    assert_eq!(
        run(Query::new("country").filter("delta", CmpOp::Ne, CellValue::Signed(0))),
        [0, 1, 3, 4]
    );
    // An id column compares with an id.
    assert_eq!(
        run(Query::new("country").filter("ally", CmpOp::Eq, CellValue::Id(ids[0].to_raw()))),
        [1, 2, 3, 4]
    );
    assert_eq!(
        run(Query::new("country").filter("rank", CmpOp::Gt, CellValue::Unsigned(102))),
        [3, 4]
    );
    // Nothing matches.
    let none = world
        .query(&Query::new("country").filter("population", CmpOp::Gt, CellValue::Unsigned(99)))
        .unwrap();
    assert_eq!((none.matched, none.rows.len()), (0, 0));
}

#[test]
fn order_and_limit_apply_after_the_filters_and_ties_keep_slot_order() {
    let (world, _) = world();
    let by_treasury = |dir, limit| {
        world
            .query(&Query::new("country").order_by("treasury", dir).limit(limit))
            .unwrap()
    };
    assert_eq!(slots(&by_treasury(Dir::Asc, 10)), [4, 1, 2, 0, 3]);
    // Slots 1 and 2 hold the same treasury: slot order breaks the tie in both directions.
    assert_eq!(slots(&by_treasury(Dir::Desc, 10)), [3, 0, 1, 2, 4]);

    let top_two = by_treasury(Dir::Desc, 2);
    assert_eq!(slots(&top_two), [3, 0]);
    assert_eq!(top_two.matched, 5, "`matched` counts past the limit");

    let result = world
        .query(
            &Query::new("country")
                .filter("stable", CmpOp::Eq, CellValue::Bool(true))
                .order_by("population", Dir::Desc)
                .select(["population", "treasury"])
                .limit(2),
        )
        .unwrap();
    assert_eq!(result.columns, ["population", "treasury"]);
    assert_eq!(slots(&result), [3, 2]);
    assert_eq!(result.matched, 3);
    assert_eq!(
        result.rows[0].cells,
        [CellValue::Unsigned(40), CellValue::Fx(Fx::from_int(90))]
    );
}

#[test]
fn a_snapshot_answers_like_the_world_and_keeps_answering_the_same() {
    let (mut world, ids) = world();
    let query = Query::new("country").order_by("treasury", Dir::Desc);
    let snapshot = world.snapshot();
    let before = snapshot.query(&query).unwrap();
    assert_eq!(world.query(&query).unwrap(), before);

    world
        .table_mut::<CountryTable>()
        .unwrap()
        .set_treasury(ids[4], Fx::from_int(1_000));
    assert_eq!(snapshot.query(&query).unwrap(), before);
    assert_eq!(slots(&world.query(&query).unwrap())[0], 4);
}

#[test]
fn an_empty_table_is_not_an_error() {
    let (world, _) = world();
    let result = world.query(&Query::new("empty")).unwrap();
    assert_eq!((result.matched, result.rows.len()), (0, 0));
    assert_eq!(result.columns, ["marker"]);
}

#[test]
fn bad_queries_are_errors_not_empty_results() {
    let (world, _) = world();
    let err = |query: Query| world.query(&query).unwrap_err();

    assert_eq!(
        err(Query::new("nation")),
        QueryError::UnknownTable("nation".into())
    );
    let unknown = |column: &str| QueryError::UnknownColumn {
        table: "country".into(),
        column: column.into(),
    };
    assert_eq!(
        err(Query::new("country").filter("gold", CmpOp::Eq, CellValue::Bool(true))),
        unknown("gold")
    );
    assert_eq!(err(Query::new("country").select(["gold"])), unknown("gold"));
    assert_eq!(
        err(Query::new("country").order_by("gold", Dir::Asc)),
        unknown("gold")
    );
    // The allocator's columns are internal, not part of the table's schema.
    assert_eq!(
        err(Query::new("country").select(["$links"])),
        unknown("$links")
    );

    assert_eq!(
        err(Query::new("country").filter("treasury", CmpOp::Eq, CellValue::Unsigned(1))),
        QueryError::TypeMismatch {
            column: "treasury".into(),
            expected: "fixed-point number",
            got: "unsigned integer",
        }
    );
    assert_eq!(
        err(Query::new("country").filter("stable", CmpOp::Eq, CellValue::Id(0))),
        QueryError::TypeMismatch {
            column: "stable".into(),
            expected: "bool",
            got: "row id",
        }
    );
    assert_eq!(
        err(Query::new("country").filter(
            "prestige_history",
            CmpOp::Eq,
            CellValue::Series(Vec::new())
        )),
        QueryError::NotComparable {
            column: "prestige_history".into()
        }
    );
    assert_eq!(
        err(Query::new("country").order_by("prestige_history", Dir::Asc)),
        QueryError::NotComparable {
            column: "prestige_history".into()
        }
    );
    assert_eq!(
        err(Query::new("country").limit(0)),
        QueryError::LimitOutOfRange(0)
    );
    assert_eq!(
        err(Query::new("country").limit(MAX_QUERY_LIMIT + 1)),
        QueryError::LimitOutOfRange(MAX_QUERY_LIMIT + 1)
    );
    assert!(
        world
            .query(&Query::new("country").limit(MAX_QUERY_LIMIT))
            .is_ok()
    );
}

#[test]
fn the_cell_values_of_every_kind_round_trip_through_a_query() {
    // One column of each kind: the kinds are what a query can compare.
    let (world, ids) = world();
    let result = world
        .query(&Query::new("country").select(["treasury", "population", "stable", "delta", "ally"]))
        .unwrap();
    let kinds: Vec<_> = result.rows[1].cells.iter().map(CellValue::kind).collect();
    use parva_sim::ValueKind::*;
    assert_eq!(kinds, [Fx, Unsigned, Bool, Signed, Id]);
    assert_eq!(result.rows[1].cells[4], CellValue::Id(ids[0].to_raw()));
}
