//! Read-set inference: the columns an expression can read, as `table.column`.

mod common;

use common::schema;
use parva_rules::{compile, compile_condition};

fn read_names(source: &str) -> Vec<String> {
    compile(source, &schema())
        .unwrap_or_else(|error| panic!("`{source}` should compile: {error}"))
        .read_names()
}

#[test]
fn read_sets_match_expectations() {
    // (expression, expected read set as sorted `table.column` names)
    let cases: &[(&str, &[&str])] = &[
        ("true", &[]),
        ("1 + 2 * 3 > 6", &[]),
        ("actor.stability > 50", &["country.stability"]),
        ("actor.is_player", &["country.is_player"]),
        ("not province.coastal", &["province.coastal"]),
        (
            "actor.stability > 50 and province.coastal == false",
            &["country.stability", "province.coastal"],
        ),
        // Following a relation reads the relation column and the far column.
        (
            "province.owner.stability > 50",
            &["country.stability", "province.owner"],
        ),
        // Two hops: owner, capital, and the final column.
        (
            "province.owner.capital.population > 1000",
            &["country.capital", "province.owner", "province.population"],
        ),
        // A bare scope reads nothing; comparing rows reads the relation.
        ("province.owner == actor", &["province.owner"]),
        ("actor == target", &[]),
        // Both sides of a repeated column count once.
        ("actor.rank > 1 and actor.rank < 9", &["country.rank"]),
        // The same column through two scopes of one table is one read.
        ("actor.stability > target.stability", &["country.stability"]),
        // The right side of `and` is read even though it may be skipped at run time.
        ("false and actor.treasury > 1", &["country.treasury"]),
        (
            "(actor.stability + target.stability) / 2 >= 40 and not actor.is_player",
            &["country.is_player", "country.stability"],
        ),
        (
            "province.population * 0.1 + actor.rank < 90 or province.coastal",
            &["country.rank", "province.coastal", "province.population"],
        ),
        // Folding the literal part must not lose the column read next to it.
        (
            "-province.level + (2 * 50) > 30 and 3 * 4 > 10",
            &["province.level"],
        ),
        (
            "not (province.level < 2 or province.level > 5) and target.treasury <= 100",
            &["country.treasury", "province.level"],
        ),
        // Derived columns are read like any other.
        ("province.supply > 0", &["province.supply"]),
    ];
    assert!(cases.len() >= 10);
    for (source, expected) in cases {
        assert_eq!(read_names(source), *expected, "read set of `{source}`");
    }
}

#[test]
fn read_set_is_a_sorted_set_of_column_refs() {
    let program = compile_condition(
        "province.owner.stability > actor.stability and province.owner.treasury > 0",
        &schema(),
    )
    .unwrap();
    let refs: Vec<(&str, &str)> = program
        .read_set()
        .iter()
        .map(|column| (column.table, column.column))
        .collect();
    assert_eq!(
        refs,
        [
            ("country", "stability"),
            ("country", "treasury"),
            ("province", "owner")
        ]
    );
}

#[test]
fn constant_subtrees_are_folded() {
    let schema = schema();
    let folded = compile("1 + 2 * 3 > 6 and true", &schema).unwrap();
    assert_eq!(folded.node_count(), 1);
    // The column read keeps its nodes (scope, read); `2 * 50` folds into one
    // constant: scope, read, const, add, const, compare.
    let partial = compile("province.level + 2 * 50 > 30", &schema).unwrap();
    assert_eq!(partial.node_count(), 6);
}

#[test]
fn compilation_is_deterministic() {
    let schema = schema();
    let source = "province.owner.stability > 30 and province.owner.capital.coastal";
    let a = compile(source, &schema).unwrap();
    let b = compile(source, &schema).unwrap();
    assert_eq!(a.nodes(), b.nodes());
    assert_eq!(a.read_set(), b.read_set());
}

#[test]
fn calls_and_conditionals_read_every_argument_and_branch() {
    let cases: &[(&str, &[&str])] = &[
        (
            "min(actor.stability, province.population) > 1",
            &["country.stability", "province.population"],
        ),
        (
            "clamp(actor.treasury, 0, target.stability) > 1",
            &["country.stability", "country.treasury"],
        ),
        (
            "abs(province.owner.stability) > 1",
            &["country.stability", "province.owner"],
        ),
        // Both branches count, whichever one a run takes.
        (
            "if(province.coastal, actor.treasury, target.stability) > 1",
            &["country.stability", "country.treasury", "province.coastal"],
        ),
        // A constant condition does not hide a branch from the read set.
        ("if(true, 1, actor.stability) > 0", &["country.stability"]),
        ("if(false, actor.stability, 1) > 0", &["country.stability"]),
        // Nested.
        (
            "if(actor.is_player, if(province.coastal, 1, province.level), 0) > 0",
            &["country.is_player", "province.coastal", "province.level"],
        ),
        // The clock and the event history are not table columns.
        ("tick() > 10 and year() < 2000", &[]),
        ("had_event(\"plague\", actor.rank)", &["country.rank"]),
    ];
    for (source, expected) in cases {
        assert_eq!(read_names(source), *expected, "read set of `{source}`");
    }
}
