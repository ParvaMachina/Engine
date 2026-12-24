//! Temporal conditions: the clock and the event history, read through the data source.

mod common;

use common::{ctx, schema, scopes, world};
use parva_det::Fx;
use parva_rules::{Ctx, DataSource, ErrorKind, MemorySource, Moment, Schema, Value, compile};
use parva_sim::Reflect;

fn dated_world() -> MemorySource {
    let mut data = world();
    data.set_moment(Moment {
        tick: 400,
        year: 1066,
        month: 10,
        day: 14,
    });
    data.set_event_age("plague", "country", 0, 10);
    data.set_event_age("coronation", "country", 0, 0);
    data.set_event_age("plague", "country", 1, 3);
    data
}

fn holds(data: &MemorySource, scopes: &[Option<u32>], source: &str) -> bool {
    let program = compile(source, &schema())
        .unwrap_or_else(|error| panic!("`{source}` should compile: {error}"));
    let ctx = ctx(data, scopes);
    let value = program.eval(&ctx);
    assert_eq!(program.explain(&ctx).value, value, "explain of `{source}`");
    value.bool()
}

#[test]
fn clock_functions_read_the_moment_of_the_source() {
    let data = dated_world();
    let scopes = scopes();
    for (source, expected) in [
        ("tick() == 400", true),
        ("year() == 1066", true),
        ("year() >= 1000 and year() < 1100", true),
        ("month() == 10 and day() == 14", true),
        ("month() >= 10 and month() <= 12", true),
        ("day() > 14", false),
        ("tick() - 100 > 299", true),
        ("year() < 1066", false),
    ] {
        assert_eq!(holds(&data, &scopes, source), expected, "`{source}`");
    }
}

#[test]
fn a_source_without_a_clock_reads_zero() {
    let data = world();
    let scopes = scopes();
    assert!(holds(
        &data,
        &scopes,
        "tick() == 0 and year() == 0 and month() == 0"
    ));
    assert!(!holds(&data, &scopes, "year() >= 1"));
}

#[test]
fn had_event_matches_inside_the_window_inclusive() {
    let data = dated_world();
    let scopes = scopes();
    for (source, expected) in [
        ("had_event(\"plague\", 30)", true),
        ("had_event(\"plague\", 10)", true),
        ("had_event(\"plague\", 9)", false),
        // The window is rounded down: 9.9 days is 9.
        ("had_event(\"plague\", 9.9)", false),
        ("had_event(\"plague\", 10.9)", true),
        ("had_event(\"coronation\", 0)", true),
        // A negative window matches nothing, not even an event of today.
        ("had_event(\"coronation\", -1)", false),
        ("had_event(\"coronation\", -0.5)", false),
        // An event that never fired has no age.
        ("had_event(\"famine\", 100000)", false),
        // The window is an expression like any other.
        ("had_event(\"plague\", actor.rank * 5)", true),
        ("had_event(\"plague\", actor.rank * 4)", false),
    ] {
        assert_eq!(holds(&data, &scopes, source), expected, "`{source}`");
    }
}

#[test]
fn had_event_asks_about_the_primary_scope() {
    let data = dated_world();
    // Scope 0 (`actor`) bound to country 1: plague fired 3 days ago there, coronation never.
    let other = [Some(1), Some(0), Some(0)];
    assert!(holds(&data, &other, "had_event(\"plague\", 3)"));
    assert!(!holds(&data, &other, "had_event(\"plague\", 2)"));
    assert!(!holds(&data, &other, "had_event(\"coronation\", 50)"));
    // Unbound primary scope: no row, no history.
    let none = [None, Some(0), Some(0)];
    assert!(!holds(&data, &none, "had_event(\"plague\", 1000)"));
}

#[test]
fn programs_report_what_they_ask_the_clock_and_the_history() {
    let schema = schema();
    let pure = compile("actor.stability > 1", &schema).unwrap();
    assert!(!pure.uses_clock());
    assert!(pure.event_ids().is_empty());

    let program = compile(
        "year() > 1000 and had_event(\"plague\", 5) and not had_event(\"famine\", 5) \
         and had_event(\"plague\", 90)",
        &schema,
    )
    .unwrap();
    assert!(program.uses_clock());
    // Sorted, without duplicates.
    assert_eq!(program.event_ids(), ["famine", "plague"]);
    // Neither the clock nor the history is a table column.
    assert!(program.read_set().is_empty());
}

#[test]
fn clock_calls_are_never_folded() {
    let schema = schema();
    let program = compile("year() == 1066", &schema).unwrap();
    assert!(program.node_count() > 1);
    // The same program on two worlds gives two answers: it is not a constant.
    let scopes = scopes();
    let early = MemorySource::new();
    let late = dated_world();
    assert_eq!(program.eval(&Ctx::new(&early, &scopes)), Value::Bool(false));
    assert_eq!(program.eval(&Ctx::new(&late, &scopes)), Value::Bool(true));
}

#[test]
fn temporal_errors_point_at_the_problem() {
    let schema = schema();
    let rejected = |source: &str| compile(source, &schema).unwrap_err();

    let source = "had_event(plague, 3)";
    let error = rejected(source);
    // `plague` parses as a path, but the first argument must be a quoted id.
    assert_eq!(error.kind, ErrorKind::Type);
    assert_eq!(&source[error.span.start..error.span.end], "plague");

    let error = rejected("had_event(\"plague\")");
    assert_eq!(error.kind, ErrorKind::Syntax);
    assert!(error.message.contains("takes 2 arguments"), "{error}");

    let source = "had_event(\"plague\", true)";
    let error = rejected(source);
    assert_eq!(error.kind, ErrorKind::Type);
    assert_eq!(&source[error.span.start..error.span.end], "true");

    let error = rejected("year(1)");
    assert_eq!(error.kind, ErrorKind::Syntax);
    assert!(error.message.contains("takes 0 arguments"), "{error}");

    // A string is only an event id.
    let error = rejected("\"plague\"");
    assert_eq!(error.kind, ErrorKind::Type);
    assert!(error.message.contains("only allowed"), "{error}");

    // `had_event` needs a primary scope to ask about.
    let no_scopes = Schema::new(&[
        common::CountryTable::table_meta(),
        common::ProvinceTable::table_meta(),
    ])
    .unwrap();
    let error = compile("had_event(\"plague\", 5)", &no_scopes).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Type);
    assert!(error.message.contains("primary scope"), "{error}");
}

/// A data source that implements only the required method.
struct Bare;

impl DataSource for Bare {
    fn read(&self, _column: parva_rules::ColumnRef, _row: u32) -> Option<Value> {
        None
    }
}

#[test]
fn a_bare_data_source_has_no_clock_and_no_history() {
    let schema = schema();
    let scopes = [Some(0), Some(0), Some(0)];
    let ctx = Ctx::new(&Bare, &scopes);
    let program = compile("year() == 0 and not had_event(\"plague\", 100)", &schema).unwrap();
    assert!(program.eval_bool(&ctx));
    assert_eq!(Bare.moment(), Moment::default());
    assert!(Bare.rows("country", 10).is_empty());
    assert_eq!(
        Moment::default().field(parva_rules::ClockField::Day),
        Fx::ZERO
    );
}
