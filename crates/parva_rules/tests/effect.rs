//! Effect IR: compile-time write sets, type rules and planning.

mod common;

use std::collections::BTreeSet;

use common::{ctx, schema, scopes, world};
use parva_rules::{EffectSpec, ErrorKind, PlannedWrite, Value, WriteOp, compile_effects};
use parva_sim::Fx;

fn set(target: &str, value: &str) -> EffectSpec {
    EffectSpec::Set {
        target: target.into(),
        value: value.into(),
    }
}

fn add(target: &str, value: &str) -> EffectSpec {
    EffectSpec::Add {
        target: target.into(),
        value: value.into(),
    }
}

fn names<'a>(columns: impl IntoIterator<Item = &'a parva_rules::ColumnRef>) -> Vec<String> {
    columns.into_iter().map(ToString::to_string).collect()
}

#[test]
fn write_and_read_sets_are_inferred() {
    let specs = [
        add("actor.treasury", "province.population * 0.1"),
        EffectSpec::If {
            condition: "province.coastal".into(),
            then: vec![add("province.owner.stability", "2")],
            otherwise: vec![set("province.level", "province.level + 1")],
        },
        set("province.owner", "target"),
    ];
    let program = compile_effects(&specs, &schema()).unwrap();
    // Both branches of the `if` count.
    assert_eq!(
        names(program.write_set()),
        [
            "country.stability",
            "country.treasury",
            "province.level",
            "province.owner"
        ]
    );
    assert_eq!(
        names(program.read_set()),
        [
            "province.coastal",
            "province.level",
            "province.owner",
            "province.population"
        ]
    );
    assert!(program.read_set().is_disjoint(&BTreeSet::new()));
}

#[test]
fn plan_evaluates_conditions_and_values() {
    let data = world();
    let scopes = scopes();
    let specs = [
        add("actor.treasury", "province.population * 0.1"),
        EffectSpec::If {
            condition: "province.coastal".into(),
            then: vec![add("province.owner.stability", "2")],
            otherwise: vec![set("province.level", "province.level + 1")],
        },
        set("province.owner", "target"),
    ];
    let program = compile_effects(&specs, &schema()).unwrap();
    let writes = program.plan(&ctx(&data, &scopes));
    assert_eq!(
        writes,
        [
            PlannedWrite {
                column: parva_rules::ColumnRef {
                    table: "country",
                    column: "treasury"
                },
                row: 0,
                op: WriteOp::Add,
                value: Value::Fx(Fx::from_int(120)),
            },
            PlannedWrite {
                column: parva_rules::ColumnRef {
                    table: "country",
                    column: "stability"
                },
                // `province.owner` is country 0.
                row: 0,
                op: WriteOp::Add,
                value: Value::Fx(Fx::from_int(2)),
            },
            PlannedWrite {
                column: parva_rules::ColumnRef {
                    table: "province",
                    column: "owner"
                },
                row: 0,
                op: WriteOp::Set,
                value: Value::Row(Some(1)),
            },
        ]
    );
}

#[test]
fn writes_through_a_missing_row_are_dropped() {
    let data = world();
    let unbound = [None, Some(0), Some(1)];
    let specs = [add("actor.treasury", "1"), add("target.treasury", "1")];
    let program = compile_effects(&specs, &schema()).unwrap();
    let writes = program.plan(&ctx(&data, &unbound));
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].row, 1);
}

#[test]
fn effect_errors_say_where() {
    let schema = schema();
    let check = |specs: &[EffectSpec]| compile_effects(specs, &schema).unwrap_err();

    let error = check(&[set("actor.treasury", "1"), add("province.coastal", "1")]);
    assert_eq!(error.location, "[1].target");
    assert_eq!(error.error.kind, ErrorKind::Type);

    // Derived columns are recomputed, not written.
    let error = check(&[set("province.supply", "1")]);
    assert_eq!(error.error.kind, ErrorKind::NotWritable);
    assert!(error.error.message.contains("derived"), "{error}");

    // `#[save(skip)]` columns are neither saved nor hashed: not writable either.
    let error = check(&[set("province.scratch", "1")]);
    assert_eq!(error.error.kind, ErrorKind::NotWritable);
    assert!(error.error.message.contains("canonical"), "{error}");
    assert_eq!(error.location, "[0].target");

    // Not a column.
    assert_eq!(
        check(&[set("province", "actor")]).error.kind,
        ErrorKind::NotWritable
    );
    assert_eq!(
        check(&[set("1 + 2", "3")]).error.kind,
        ErrorKind::NotWritable
    );

    // Value type must match the column.
    let error = check(&[set("actor.treasury", "true")]);
    assert_eq!(error.location, "[0].value");
    assert_eq!(error.error.kind, ErrorKind::Type);
    let error = check(&[set("province.owner", "province")]);
    assert_eq!(error.error.kind, ErrorKind::Type);

    // Conditions must be Bool, with the dedicated error.
    let error = check(&[EffectSpec::If {
        condition: "province.level".into(),
        then: vec![],
        otherwise: vec![add("actor.treasury", "true")],
    }]);
    assert_eq!(error.location, "[0].condition");
    assert_eq!(error.error.kind, ErrorKind::NotCondition);

    // Locations nest.
    let error = check(&[EffectSpec::If {
        condition: "true".into(),
        then: vec![],
        otherwise: vec![set("actor.nope", "1")],
    }]);
    assert_eq!(error.location, "[0].otherwise[0].target");
    assert_eq!(error.error.kind, ErrorKind::UnknownField);
}

#[test]
fn effect_limits_hold() {
    let schema = schema();
    let many: Vec<EffectSpec> = (0..300).map(|_| add("actor.treasury", "1")).collect();
    assert_eq!(
        compile_effects(&many, &schema).unwrap_err().error.kind,
        ErrorKind::Limit
    );
    let mut nested = vec![add("actor.treasury", "1")];
    for _ in 0..20 {
        nested = vec![EffectSpec::If {
            condition: "true".into(),
            then: nested,
            otherwise: vec![],
        }];
    }
    assert_eq!(
        compile_effects(&nested, &schema).unwrap_err().error.kind,
        ErrorKind::Limit
    );
}
