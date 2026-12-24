//! Effect IR: compile-time write sets, type rules, declared writable columns, planning
//! and explanation.

#![allow(missing_docs)]

mod common;

use std::collections::BTreeSet;

use common::{CountryTable, ProvinceTable, ctx, schema, scopes, world};
use parva_rules::{
    BlockKind, ColumnRef, EffectSpec, ErrorKind, ExplainKind, PlannedWrite, SchemaError, Value,
    WriteOp, compile_effects,
};
use parva_sim::{Fx, Table};

#[derive(Table)]
#[table(name = "lonely", id = LonelyId, kind = Static)]
pub struct Lonely {
    pub x: Fx,
}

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

// --- Declared writable columns (D6) ---------------------------------------------------------

fn column(table: &'static str, column: &'static str) -> ColumnRef {
    ColumnRef { table, column }
}

fn declared() -> parva_rules::Schema {
    schema()
        .writable::<CountryTable>(&["treasury", "stability"])
        .unwrap()
        .writable::<ProvinceTable>(&["level", "owner"])
        .unwrap()
}

#[test]
fn a_program_writing_an_undeclared_column_is_rejected_at_compile_time() {
    let schema = declared();
    // `population` and `coastal` are canonical and rule-readable, but not declared.
    let error = compile_effects(&[set("province.population", "1")], &schema).unwrap_err();
    assert_eq!(error.error.kind, ErrorKind::NotWritable);
    assert_eq!(error.error.kind.code(), "rules.not_writable");
    assert_eq!(error.location, "[0].target");
    assert!(
        error.error.message.contains("province.population"),
        "{error}"
    );
    assert!(error.error.message.contains("Schema::writable"), "{error}");
    // The span points at the target path.
    assert_eq!(error.error.span.start, 0);

    // Also inside a conditional, and for `add`.
    let nested = compile_effects(
        &[EffectSpec::If {
            condition: "true".into(),
            then: vec![add("actor.rank", "1")],
            otherwise: vec![],
        }],
        &schema,
    )
    .unwrap_err();
    assert_eq!(nested.location, "[0].then[0].target");
    assert_eq!(nested.error.kind, ErrorKind::NotWritable);

    // Declared columns compile and carry their write set.
    let program = compile_effects(
        &[add("actor.treasury", "1"), set("province.level", "2")],
        &schema,
    )
    .unwrap();
    let writes: Vec<String> = program
        .write_set()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(writes, ["country.treasury", "province.level"]);
}

#[test]
fn a_schema_without_declarations_keeps_the_permissive_rule() {
    let schema = schema();
    assert!(!schema.declares_writes());
    assert!(compile_effects(&[add("province.population", "1")], &schema).is_ok());
    assert!(schema.is_writable(column("country", "rank")));
    // Derived and `#[save(skip)]` columns are never writable.
    assert!(!schema.is_writable(column("province", "supply")));
    assert!(!schema.is_writable(column("province", "scratch")));
    assert!(!schema.is_writable(column("province", "missing")));
    let names: Vec<String> = schema
        .writable_columns()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        names,
        [
            "country.capital",
            "country.is_player",
            "country.rank",
            "country.stability",
            "country.treasury",
            "province.coastal",
            "province.level",
            "province.owner",
            "province.population"
        ]
    );
}

#[test]
fn declarations_are_checked_against_the_table_metadata() {
    let unknown = schema()
        .writable::<CountryTable>(&["treasury", "gold"])
        .unwrap_err();
    assert_eq!(
        unknown,
        SchemaError::UnknownColumn {
            table: "country",
            column: "gold"
        }
    );
    // Derived and `#[save(skip)]` columns cannot be declared writable.
    for name in ["supply", "scratch"] {
        assert_eq!(
            schema().writable::<ProvinceTable>(&[name]).unwrap_err(),
            SchemaError::NotCanonical {
                table: "province",
                column: name
            }
        );
    }
    // A table the schema does not contain.
    assert_eq!(
        schema().writable::<LonelyTable>(&["x"]).unwrap_err(),
        SchemaError::TableNotInSchema("lonely")
    );
}

#[test]
fn declarations_add_up_and_repeat_harmlessly() {
    let schema = schema()
        .writable::<CountryTable>(&["treasury"])
        .unwrap()
        .writable::<CountryTable>(&["treasury", "rank"])
        .unwrap();
    assert!(schema.declares_writes());
    let names: Vec<String> = schema
        .writable_columns()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(names, ["country.rank", "country.treasury"]);
    // Declaring nothing still closes the schema.
    let closed = schema.clone().writable::<ProvinceTable>(&[]).unwrap();
    assert!(closed.is_writable(column("country", "rank")));
    assert!(!closed.is_writable(column("province", "level")));
}

// --- Why a write was planned ----------------------------------------------------------------

#[test]
fn effects_explain_the_branch_taken_and_the_values() {
    let data = world();
    let scopes = scopes();
    let specs = [
        add("actor.treasury", "province.population * 0.1"),
        EffectSpec::If {
            condition: "province.coastal".into(),
            then: vec![add("province.owner.stability", "2")],
            otherwise: vec![set("province.level", "province.level + 1")],
        },
    ];
    let program = compile_effects(&specs, &schema()).unwrap();
    let ctx = ctx(&data, &scopes);
    let tree = program.explain(&ctx);
    assert_eq!(tree.kind, ExplainKind::Block(BlockKind::Effects));
    // The root counts the writes `plan` returns.
    assert_eq!(
        tree.value,
        Value::Fx(Fx::from_int(program.plan(&ctx).len() as i64))
    );
    assert_eq!(tree.children.len(), 2);

    let first = &tree.children[0];
    assert_eq!(first.text, "add actor.treasury");
    assert_eq!(first.value, Value::Fx(Fx::from_int(120)));
    // Its children: the row the target leads to, and the value expression.
    assert_eq!(first.children[0].value, Value::Row(Some(0)));
    assert_eq!(first.children[1].text, "province.population * 0.1");

    let branch = &tree.children[1];
    assert_eq!(branch.kind, ExplainKind::Block(BlockKind::Branch));
    assert_eq!(branch.text, "if province.coastal");
    assert_eq!(branch.value, Value::Bool(true));
    assert_eq!(branch.children[0].kind, ExplainKind::Condition);
    // Province 0 is coastal: `then` ran, `otherwise` did not (but is shown).
    assert_eq!(
        branch.children[1].kind,
        ExplainKind::Block(BlockKind::Effects)
    );
    assert_eq!(
        branch.children[1].children[0].text,
        "add province.owner.stability"
    );
    assert_eq!(branch.children[2].kind, ExplainKind::NotTaken);
    assert_eq!(branch.children[2].children[0].text, "set province.level");
}

#[test]
fn an_explained_write_through_no_row_says_it_is_dropped() {
    let data = world();
    let unbound = [None, Some(0), Some(1)];
    let program = compile_effects(&[add("actor.treasury", "1")], &schema()).unwrap();
    let tree = program.explain(&ctx(&data, &unbound));
    assert_eq!(tree.value, Value::Fx(Fx::ZERO));
    assert!(
        tree.children[0].text.contains("dropped"),
        "{}",
        tree.children[0].text
    );
}

// --- trigger_event -------------------------------------------------------------------

fn trigger_event(id: &str, delay_days: u32, scope: Option<&str>) -> EffectSpec {
    EffectSpec::TriggerEvent {
        id: id.into(),
        delay_days,
        scope: scope.map(Into::into),
    }
}

#[test]
fn trigger_event_is_planned_next_to_the_writes_and_not_as_one() {
    let data = world();
    let scopes = scopes();
    let specs = [
        add("actor.treasury", "1"),
        trigger_event("famine", 3, None),
        EffectSpec::If {
            condition: "province.coastal".into(),
            then: vec![trigger_event("storm", 0, Some("province"))],
            otherwise: vec![trigger_event("calm", 0, Some("province"))],
        },
        trigger_event("revolt", 9, Some("province.owner")),
    ];
    let program = compile_effects(&specs, &schema()).unwrap();
    let plan = program.plan_full(&ctx(&data, &scopes));
    assert_eq!(plan.writes.len(), 1);
    // `plan` still answers with the writes only.
    assert_eq!(program.plan(&ctx(&data, &scopes)), plan.writes);
    let planned: Vec<_> = plan
        .events
        .iter()
        .map(|event| (event.id.as_str(), event.delay_days, event.table, event.row))
        .collect();
    // No scope given: the primary one, `actor` (country 0). The coastal branch ran.
    assert_eq!(
        planned,
        [
            ("famine", 3, "country", 0),
            ("storm", 0, "province", 0),
            ("revolt", 9, "country", 0),
        ]
    );
    // The program lists what it can start, both branches included.
    let listed: Vec<_> = program
        .triggered_events()
        .iter()
        .map(|event| (event.id.as_str(), event.table))
        .collect();
    assert_eq!(
        listed,
        [
            ("famine", "country"),
            ("storm", "province"),
            ("calm", "province"),
            ("revolt", "country"),
        ]
    );
    // It is not a write: the write set holds only the treasury.
    assert_eq!(names(program.write_set()), ["country.treasury"]);
}

#[test]
fn a_chain_whose_scope_has_no_row_is_dropped() {
    let data = world();
    let unbound = [None, Some(0), Some(1)];
    let program = compile_effects(&[trigger_event("famine", 0, None)], &schema()).unwrap();
    assert!(program.plan_full(&ctx(&data, &unbound)).events.is_empty());
}

#[test]
fn trigger_event_is_checked_at_compile_time() {
    let at = |spec: EffectSpec| compile_effects(&[spec], &schema()).unwrap_err();
    // The scope must be a row, not a number.
    let error = at(trigger_event("famine", 0, Some("actor.treasury")));
    assert_eq!(error.location, "[0].scope");
    assert_eq!(error.error.kind, ErrorKind::Type);
    // And an expression that compiles.
    assert_eq!(
        at(trigger_event("famine", 0, Some("nobody"))).error.kind,
        ErrorKind::UnknownScope
    );
    assert_eq!(at(trigger_event("", 0, None)).error.kind, ErrorKind::Limit);
    // A schema with no scope has no primary one to default to.
    let bare =
        parva_rules::Schema::new(&[<LonelyTable as parva_sim::Reflect>::table_meta()]).unwrap();
    let error = compile_effects(&[trigger_event("famine", 0, None)], &bare).unwrap_err();
    assert_eq!(error.error.kind, ErrorKind::UnknownScope);
}

#[test]
fn trigger_event_is_explained_with_its_row() {
    let data = world();
    let scopes = scopes();
    let program = compile_effects(&[trigger_event("famine", 2, None)], &schema()).unwrap();
    let tree = program.explain(&ctx(&data, &scopes));
    assert_eq!(tree.children.len(), 1);
    let node = &tree.children[0];
    assert_eq!(node.kind, ExplainKind::Block(BlockKind::Write));
    assert!(node.text.starts_with("trigger_event famine (+2 days)"));
    assert_eq!(node.value, Value::Row(Some(0)));
}
