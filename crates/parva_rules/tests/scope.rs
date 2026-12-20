//! Scope scans: quantifiers, filters, bindings, budgets and data sources that
//! cannot enumerate rows.

mod common;

use common::{ctx, large_world, schema, scopes, world};
use parva_det::Fx;
use parva_rules::{
    ColumnRef, Ctx, DataSource, MAX_SCOPE_ROWS, MAX_SCOPE_VISITS, MemorySource, Quantifier,
    ScopeScanSpec, TriggerSpec, Value, compile_trigger,
};

fn cond(source: &str) -> TriggerSpec {
    TriggerSpec::condition(source)
}

fn scan(
    scope: &str,
    filter: Option<&str>,
    quantifier: Quantifier,
    then: TriggerSpec,
) -> TriggerSpec {
    TriggerSpec::Scan {
        scan: ScopeScanSpec {
            scope: scope.to_string(),
            filter: filter.map(str::to_string),
            quantifier,
        },
        then: Box::new(then),
    }
}

/// Evaluates over `large_world` with the standard scope bindings.
fn holds(spec: &TriggerSpec) -> bool {
    let data = large_world();
    let scopes = scopes();
    compile_trigger(spec, &schema())
        .unwrap_or_else(|error| panic!("should compile: {error}"))
        .eval(&ctx(&data, &scopes))
}

#[test]
fn any_finds_one_matching_row() {
    // Provinces of `actor` (country 0): 0 (1200), 2 (500), 3 (30).
    let owned = Some("province.owner == actor");
    assert!(holds(&scan(
        "province",
        owned,
        Quantifier::Any,
        cond("province.population > 1000")
    )));
    assert!(!holds(&scan(
        "province",
        owned,
        Quantifier::Any,
        cond("province.population > 2000")
    )));
    // Without a filter every province is a candidate: province 4 (country 1) has level 4.
    assert!(holds(&scan(
        "province",
        None,
        Quantifier::Any,
        cond("province.level == 4")
    )));
}

#[test]
fn all_requires_every_accepted_row_and_holds_vacuously() {
    let owned = Some("province.owner == actor");
    assert!(holds(&scan(
        "province",
        owned,
        Quantifier::All,
        cond("province.level >= 1")
    )));
    // Province 3 (population 30) breaks it.
    assert!(!holds(&scan(
        "province",
        owned,
        Quantifier::All,
        cond("province.population > 100")
    )));
    // No row passes the filter: `all` holds, `any` does not.
    let nobody = Some("province.level > 100");
    assert!(holds(&scan(
        "province",
        nobody,
        Quantifier::All,
        cond("false")
    )));
    assert!(!holds(&scan(
        "province",
        nobody,
        Quantifier::Any,
        cond("true")
    )));
}

#[test]
fn at_least_counts_rows() {
    let owned = Some("province.owner == actor");
    let big = || cond("province.population > 100");
    // Provinces 0 and 2 qualify.
    assert!(holds(&scan(
        "province",
        owned,
        Quantifier::AtLeast(2),
        big()
    )));
    assert!(!holds(&scan(
        "province",
        owned,
        Quantifier::AtLeast(3),
        big()
    )));
    assert!(holds(&scan(
        "province",
        owned,
        Quantifier::AtLeast(0),
        cond("false")
    )));
    assert!(holds(&scan(
        "province",
        owned,
        Quantifier::AtLeast(1),
        big()
    )));
}

#[test]
fn scans_can_use_any_scope_and_keep_the_others_bound() {
    // `target` ranges over the countries; one has stability below 40.
    assert!(holds(&scan(
        "target",
        None,
        Quantifier::Any,
        cond("target.stability < 40 and target != actor")
    )));
    // The outer scope `actor` is still country 0 inside the scan.
    assert!(holds(&scan(
        "target",
        Some("target != actor"),
        Quantifier::All,
        cond("target.stability < actor.stability")
    )));
}

#[test]
fn scans_nest() {
    // Some country owns a province with population over 800 (countries 0 and 1 both
    // do: provinces 0 and 4), and every country owns at least one such province.
    let inner = || {
        scan(
            "province",
            Some("province.owner == target"),
            Quantifier::Any,
            cond("province.population > 800"),
        )
    };
    assert!(holds(&scan("target", None, Quantifier::All, inner())));
    // Raise the bar: only province 0 (1200) qualifies, so not every country has one.
    let inner = scan(
        "province",
        Some("province.owner == target"),
        Quantifier::Any,
        cond("province.population > 1000"),
    );
    assert!(!holds(&scan("target", None, Quantifier::All, inner)));
}

#[test]
fn an_empty_table_has_nothing_to_scan() {
    let data = MemorySource::new();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let any = compile_trigger(
        &scan("province", None, Quantifier::Any, cond("true")),
        &schema(),
    )
    .unwrap();
    let all = compile_trigger(
        &scan("province", None, Quantifier::All, cond("false")),
        &schema(),
    )
    .unwrap();
    assert!(!any.eval(&ctx));
    assert!(all.eval(&ctx));
}

/// A source that can read cells but not enumerate rows.
struct NoRows(MemorySource);

impl DataSource for NoRows {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        self.0.read(column, row)
    }
}

#[test]
fn a_source_that_cannot_enumerate_rows_scans_nothing() {
    let data = NoRows(world());
    let scopes = scopes();
    let ctx = Ctx::new(&data, &scopes);
    let any = compile_trigger(
        &scan("province", None, Quantifier::Any, cond("true")),
        &schema(),
    )
    .unwrap();
    assert!(!any.eval(&ctx));
}

fn provinces(count: u32) -> MemorySource {
    let mut data = world();
    for row in 0..count {
        data.set_row("province", "owner", row, Some(0));
        data.set_fx("province", "population", row, Fx::from_int(10));
    }
    data
}

#[test]
fn one_scan_fetches_at_most_the_row_ceiling() {
    let schema = schema();
    let scopes = scopes();
    // Exactly at the ceiling nothing is cut.
    let data = provinces(MAX_SCOPE_ROWS as u32);
    let all = compile_trigger(
        &scan(
            "province",
            None,
            Quantifier::All,
            cond("province.population > 5"),
        ),
        &schema,
    )
    .unwrap();
    let outcome = all.evaluate(&ctx(&data, &scopes));
    assert!(outcome.holds && !outcome.truncated);

    // One row more: the scan covers the first MAX_SCOPE_ROWS rows and says so. The extra
    // row (the last slot) would break the `all`, which is why truncation is reported.
    let mut data = provinces(MAX_SCOPE_ROWS as u32 + 1);
    data.set_fx(
        "province",
        "population",
        MAX_SCOPE_ROWS as u32,
        Fx::from_int(1),
    );
    let outcome = all.evaluate(&ctx(&data, &scopes));
    assert!(outcome.holds, "decided from the rows it saw");
    assert!(outcome.truncated);
}

#[test]
fn an_early_exit_beyond_the_row_ceiling_is_exact() {
    let schema = schema();
    let scopes = scopes();
    // One row more than the ceiling; the first row decides the answer.
    let data = provinces(MAX_SCOPE_ROWS as u32 + 1);
    let any = compile_trigger(
        &scan(
            "province",
            None,
            Quantifier::Any,
            cond("province.population > 5"),
        ),
        &schema,
    )
    .unwrap();
    let outcome = any.evaluate(&ctx(&data, &scopes));
    assert!(outcome.holds && !outcome.truncated);
    let all = compile_trigger(
        &scan(
            "province",
            None,
            Quantifier::All,
            cond("province.population > 50"),
        ),
        &schema,
    )
    .unwrap();
    let outcome = all.evaluate(&ctx(&data, &scopes));
    assert!(!outcome.holds && !outcome.truncated);
    // Reaching the end of the rows it has, the scan reports the cut.
    let none = compile_trigger(
        &scan(
            "province",
            None,
            Quantifier::Any,
            cond("province.population > 50"),
        ),
        &schema,
    )
    .unwrap();
    let outcome = none.evaluate(&ctx(&data, &scopes));
    assert!(!outcome.holds && outcome.truncated);
}

#[test]
fn nested_scans_share_one_visit_budget() {
    let schema = schema();
    let scopes = scopes();
    // 70 rows twice over: 70 + 70 * 70 = 4970 visits, more than the budget.
    let data = provinces(70);
    const _: () = assert!(70 + 70 * 70 > MAX_SCOPE_VISITS);
    let spec = scan(
        "province",
        None,
        Quantifier::All,
        scan(
            "province",
            None,
            Quantifier::All,
            cond("province.population > 5"),
        ),
    );
    let trigger = compile_trigger(&spec, &schema).unwrap();
    let outcome = trigger.evaluate(&ctx(&data, &scopes));
    assert!(outcome.truncated);
    assert!(outcome.holds);
    // The cut is a function of counts alone: evaluating again changes nothing.
    assert_eq!(outcome, trigger.evaluate(&ctx(&data, &scopes)));

    // A smaller world fits the budget and is exact.
    let data = provinces(30);
    let outcome = trigger.evaluate(&ctx(&data, &scopes));
    assert!(outcome.holds && !outcome.truncated);
}

#[test]
fn early_exit_spares_the_budget() {
    let scopes = scopes();
    let data = provinces(70);
    // `any` over a nested `any` that succeeds at once visits two rows in total.
    let spec = scan(
        "province",
        None,
        Quantifier::Any,
        scan("province", None, Quantifier::Any, cond("true")),
    );
    let trigger = compile_trigger(&spec, &schema()).unwrap();
    let outcome = trigger.evaluate(&ctx(&data, &scopes));
    assert!(outcome.holds && !outcome.truncated);
}
