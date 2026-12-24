//! Evaluation semantics and the explanation tree.

mod common;

use common::{ACTOR_SCOPE, ctx, large_world, schema, scopes, world};
use parva_rules::{
    BlockKind, Ctx, ExplainKind, ExplainNode, MAX_EXPLAIN_ROWS, MemorySource, Quantifier,
    ScopeScanSpec, ScopeSwitchSpec, Trigger, TriggerSpec, Value, compile, compile_trigger,
};
use parva_sim::Fx;

fn eval(source: &str) -> Value {
    let data = world();
    let scopes = scopes();
    let program = compile(source, &schema()).unwrap();
    program.eval(&ctx(&data, &scopes))
}

#[test]
fn evaluation_follows_fixed_point_semantics() {
    assert_eq!(eval("actor.stability > 50"), Value::Bool(true));
    assert_eq!(
        eval("actor.stability - target.stability"),
        Value::Fx(Fx::from_int(25))
    );
    assert_eq!(eval("actor.treasury * 2"), Value::Fx(Fx::from_int(241)));
    assert_eq!(eval("actor.treasury"), Value::Fx(Fx::from_raw(1_205_000)));
    assert_eq!(eval("1 / 3"), Value::Fx(Fx::from_raw(3333)));
    assert_eq!(eval("0.1 + 0.2 == 0.3"), Value::Bool(true));
    assert_eq!(
        eval("actor.is_player and not province.coastal"),
        Value::Bool(false)
    );
    assert_eq!(
        eval("actor.is_player == province.coastal"),
        Value::Bool(true)
    );
    assert_eq!(eval("-province.level"), Value::Fx(Fx::from_int(-3)));
}

#[test]
fn relations_are_followed() {
    assert_eq!(
        eval("province.owner.stability"),
        Value::Fx(Fx::from_int(60))
    );
    assert_eq!(eval("province.owner == actor"), Value::Bool(true));
    assert_eq!(eval("province.owner == target"), Value::Bool(false));
    assert_eq!(eval("province"), Value::Row(Some(0)));
    assert_eq!(eval("target.capital"), Value::Row(Some(1)));
    assert_eq!(
        eval("target.capital.owner.treasury"),
        Value::Fx(Fx::from_int(80))
    );
    assert_eq!(
        eval("province.owner.capital.population * 2"),
        Value::Fx(Fx::from_int(2400))
    );
}

#[test]
fn the_language_is_total() {
    // Division by zero is defined by `Fx`; nothing panics.
    assert_eq!(eval("5 / 0"), Value::Fx(Fx::MAX));
    assert_eq!(eval("-5 / 0"), Value::Fx(Fx::MIN));
    assert_eq!(eval("0 / 0"), Value::Fx(Fx::ZERO));
    assert_eq!(
        eval("actor.stability / (target.stability - 35) > 0"),
        Value::Bool(true)
    );
    // Saturation instead of overflow.
    assert_eq!(
        eval("900000000000000 * 900000000000000"),
        Value::Fx(Fx::MAX)
    );
}

#[test]
fn missing_data_reads_as_defaults() {
    let schema = schema();
    let data = world();
    let program = |source: &str| compile(source, &schema).unwrap();

    // Unbound scope, scope past the slice, row without cells, `none` relation.
    let unbound = [None, Some(0), Some(1)];
    let ctx_unbound = Ctx::new(&data, &unbound);
    assert_eq!(
        program("actor.stability").eval(&ctx_unbound),
        Value::Fx(Fx::ZERO)
    );
    assert_eq!(
        program("actor.is_player").eval(&ctx_unbound),
        Value::Bool(false)
    );
    assert_eq!(program("actor").eval(&ctx_unbound), Value::Row(None));

    let short = [Some(0)];
    let ctx_short = Ctx::new(&data, &short);
    assert_eq!(
        program("target.stability").eval(&ctx_short),
        Value::Fx(Fx::ZERO)
    );

    let mut sparse = MemorySource::new();
    sparse.set_row("province", "owner", 0, None);
    let scopes = scopes();
    let ctx_sparse = Ctx::new(&sparse, &scopes);
    assert_eq!(
        program("province.owner.stability").eval(&ctx_sparse),
        Value::Fx(Fx::ZERO)
    );
    // "No row" equals nothing, not even another "no row": an ownerless province
    // is not owned by anyone, and an unbound scope owns nothing.
    let check = |source: &str, ctx: &Ctx<'_>| program(source).eval(ctx);
    assert_eq!(
        check("province.owner == actor", &ctx_sparse),
        Value::Bool(false)
    );
    assert_eq!(
        check("province.owner != actor", &ctx_sparse),
        Value::Bool(true)
    );
    let both_none = "province.owner == province.owner.capital.owner";
    assert_eq!(check(both_none, &ctx_sparse), Value::Bool(false));
    assert_eq!(
        check(
            "province.owner != province.owner.capital.owner",
            &ctx_sparse
        ),
        Value::Bool(true)
    );
    assert_eq!(
        check("province.owner == actor", &ctx_unbound),
        Value::Bool(false)
    );
    // A bound, existing row still equals itself.
    assert_eq!(
        check("province == province", &ctx_unbound),
        Value::Bool(true)
    );
}

#[test]
fn eval_helpers_are_type_safe() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let schema = schema();
    let number = compile("actor.stability", &schema).unwrap();
    let flag = compile("actor.is_player", &schema).unwrap();
    let row = compile("province.owner", &schema).unwrap();
    assert_eq!(number.eval_fx(&ctx), Fx::from_int(60));
    assert!(!number.eval_bool(&ctx));
    assert!(flag.eval_bool(&ctx));
    assert_eq!(flag.eval_fx(&ctx), Fx::ZERO);
    assert_eq!(row.eval_row(&ctx), Some(0));
    assert_eq!(number.eval_row(&ctx), None);
}

#[test]
fn explanation_agrees_with_evaluation() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let schema = schema();
    let sources = [
        "actor.stability > 50 and not province.coastal",
        "(actor.stability + target.stability) / 2 >= 40",
        "province.owner.stability > target.stability or false",
        "province.owner == target",
        "-province.population + 3 * province.level",
        "true and actor.treasury > 100",
        "province.owner.capital.coastal == actor.is_player",
        "province",
        "10 / 0",
    ];
    for source in sources {
        let program = compile(source, &schema).unwrap();
        let tree = program.explain(&ctx);
        assert_eq!(tree.value, program.eval(&ctx), "`{source}`");
        assert_eq!(tree.kind, ExplainKind::Expr);
    }
}

#[test]
fn explanation_tree_shows_why() {
    let data = world();
    let scopes = scopes();
    let program = compile("actor.stability > 50 and not province.coastal", &schema()).unwrap();
    let tree = program.explain(&ctx(&data, &scopes));
    // Both sides of `and` are shown, so "why false" is answerable: the left
    // side held, the right side did not.
    assert_eq!(tree.value, Value::Bool(false));
    assert_eq!(tree.children.len(), 2);
    assert_eq!(tree.children[0].text, "actor.stability > 50");
    assert_eq!(tree.children[0].value, Value::Bool(true));
    assert_eq!(tree.children[1].text, "not province.coastal");
    assert_eq!(tree.children[1].value, Value::Bool(false));
    // Paths are leaves holding the value read.
    let stability = &tree.children[0].children[0];
    assert_eq!(stability.text, "actor.stability");
    assert_eq!(stability.value, Value::Fx(Fx::from_int(60)));
    assert!(stability.children.is_empty());

    assert_eq!(
        tree.render(),
        "actor.stability > 50 and not province.coastal = false\n  \
           actor.stability > 50 = true\n    \
             actor.stability = 60\n    \
             50 = 50\n  \
           not province.coastal = false\n    \
             province.coastal = true\n"
    );
}

#[test]
fn folded_constants_are_single_leaves() {
    let data = world();
    let scopes = scopes();
    let program = compile("province.level + 2 * 50", &schema()).unwrap();
    let tree = program.explain(&ctx(&data, &scopes));
    assert_eq!(tree.value, Value::Fx(Fx::from_int(103)));
    assert_eq!(tree.children[1].text, "2 * 50");
    assert_eq!(tree.children[1].value, Value::Fx(Fx::from_int(100)));
    assert!(tree.children[1].children.is_empty());
}

#[test]
fn explanation_survives_line_breaks() {
    let data = world();
    let scopes = scopes();
    let program = compile("actor.rank\n > 1", &schema()).unwrap();
    let tree = program.explain(&ctx(&data, &scopes));
    assert!(tree.render().starts_with("actor.rank  > 1 = true\n"));
}

#[test]
fn unbound_scope_index_matches_schema() {
    let schema = schema();
    assert_eq!(schema.scope_index("actor"), Some(ACTOR_SCOPE));
}

// --- The full explain tree: calls, `if`, events -------------------------------------------

#[test]
fn math_calls_show_their_operand() {
    let data = world();
    let scopes = scopes();
    let program = compile("floor(actor.treasury)", &schema()).unwrap();
    let tree = program.explain(&ctx(&data, &scopes));
    assert_eq!(tree.value, Value::Fx(Fx::from_int(120)));
    assert_eq!(tree.children.len(), 1);
    assert_eq!(tree.children[0].text, "actor.treasury");
    assert_eq!(tree.children[0].value, Value::Fx(Fx::from_ratio(241, 2)));
}

#[test]
fn if_shows_the_branch_taken_and_the_one_not_taken() {
    let data = world();
    let scopes = scopes();
    let schema = schema();
    let source = "if(province.coastal, actor.stability, target.stability)";
    let program = compile(source, &schema).unwrap();
    let tree = program.explain(&ctx(&data, &scopes));
    // Province 0 is coastal: the first branch is taken.
    assert_eq!(tree.value, Value::Fx(Fx::from_int(60)));
    assert_eq!(tree.value, program.eval(&ctx(&data, &scopes)));
    let kinds: Vec<ExplainKind> = tree.children.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [ExplainKind::Expr, ExplainKind::Expr, ExplainKind::NotTaken]
    );
    assert_eq!(tree.children[0].value, Value::Bool(true));
    assert_eq!(tree.children[1].text, "actor.stability");
    // The alternative still shows what it would have been.
    assert_eq!(tree.children[2].text, "target.stability");
    assert_eq!(tree.children[2].value, Value::Fx(Fx::from_int(35)));

    // Province 1 is not coastal: the other branch is taken.
    let other = [Some(0), Some(1), Some(1)];
    let tree = program.explain(&ctx(&data, &other));
    assert_eq!(tree.value, Value::Fx(Fx::from_int(35)));
    let kinds: Vec<ExplainKind> = tree.children.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [ExplainKind::Expr, ExplainKind::NotTaken, ExplainKind::Expr]
    );
}

#[test]
fn nested_ifs_and_calls_agree_with_evaluation() {
    let data = world();
    let scopes = scopes();
    let schema = schema();
    for source in [
        "if(actor.stability > 50, clamp(actor.treasury, 0, 100), abs(target.stability))",
        "if(province.coastal and actor.is_player, if(false, 1, 2), 3) + 1",
        "max(actor.rank, target.rank) - min(province.level, 2)",
        "round(sqrt(province.population))",
        "if(province.owner == actor, province.owner, target)",
    ] {
        let program = compile(source, &schema).unwrap();
        let tree = program.explain(&ctx(&data, &scopes));
        assert_eq!(tree.value, program.eval(&ctx(&data, &scopes)), "`{source}`");
    }
}

#[test]
fn had_event_shows_the_event_age() {
    let schema = schema();
    let scopes = scopes();
    let program = compile("had_event(\"plague\", 30)", &schema).unwrap();

    let mut data = world();
    data.set_event_age("plague", "country", 0, 12);
    let tree = program.explain(&ctx(&data, &scopes));
    assert_eq!(tree.value, Value::Bool(true));
    assert_eq!(tree.children[0].value, Value::Fx(Fx::from_int(30)));
    let fact = &tree.children[1];
    assert_eq!(fact.kind, ExplainKind::Fact);
    assert_eq!(fact.value, Value::Fx(Fx::from_int(12)));
    assert!(fact.text.contains("plague"));

    // Fired, but too long ago: the age explains the "no".
    data.set_event_age("plague", "country", 0, 40);
    let tree = program.explain(&ctx(&data, &scopes));
    assert_eq!(tree.value, Value::Bool(false));
    assert_eq!(tree.children[1].value, Value::Fx(Fx::from_int(40)));

    // Never fired.
    let tree = program.explain(&ctx(&world(), &scopes));
    assert_eq!(tree.value, Value::Bool(false));
    assert_eq!(tree.children[1].value, Value::Bool(false));
    assert!(tree.children[1].text.contains("never fired"));

    // No row bound to the primary scope.
    let unbound = [None, Some(0), Some(1)];
    let tree = program.explain(&ctx(&data, &unbound));
    assert_eq!(tree.value, Value::Bool(false));
    assert!(tree.children[1].text.contains("no row"));
}

#[test]
fn clock_readings_are_leaves() {
    let mut data = world();
    data.set_moment(parva_rules::Moment {
        tick: 7,
        year: 1444,
        month: 11,
        day: 11,
    });
    let scopes = scopes();
    let program = compile("year() - 1400", &schema()).unwrap();
    let tree = program.explain(&ctx(&data, &scopes));
    assert_eq!(tree.value, Value::Fx(Fx::from_int(44)));
    assert_eq!(tree.children[0].text, "year()");
    assert_eq!(tree.children[0].value, Value::Fx(Fx::from_int(1444)));
    assert!(tree.children[0].children.is_empty());
}

// --- Why a trigger held or did not ----------------------------------------------------------

fn cond(source: &str) -> TriggerSpec {
    TriggerSpec::condition(source)
}

fn compiled(spec: &TriggerSpec) -> Trigger {
    compile_trigger(spec, &schema()).unwrap_or_else(|error| panic!("should compile: {error}"))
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

fn texts(nodes: &[&ExplainNode]) -> Vec<String> {
    nodes.iter().map(|node| node.text.clone()).collect()
}

#[test]
fn an_unfired_all_names_the_condition_that_failed_and_its_value() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let spec = TriggerSpec::All(vec![
        cond("actor.stability > 50"),
        cond("actor.treasury > 500"),
        cond("target.stability > 0"),
    ]);
    let trigger = compiled(&spec);
    let tree = trigger.explain(&ctx);
    assert_eq!(tree.kind, ExplainKind::Block(BlockKind::All));
    assert_eq!(tree.value, Value::Bool(false));
    assert_eq!(tree.value, Value::Bool(trigger.evaluate(&ctx).holds));

    // Evaluation stops at the second condition; the third is shown but marked not taken.
    let kinds: Vec<ExplainKind> = tree.children.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [
            ExplainKind::Condition,
            ExplainKind::Condition,
            ExplainKind::NotTaken
        ]
    );
    // The condition that did not hold, with the value that made it false.
    let unmet = tree.unmet();
    assert_eq!(texts(&unmet), ["actor.treasury > 500"]);
    assert_eq!(unmet[0].value, Value::Bool(false));
    assert_eq!(unmet[0].children[0].text, "actor.treasury");
    assert_eq!(
        unmet[0].children[0].value,
        Value::Fx(Fx::from_ratio(241, 2))
    );
    assert_eq!(unmet[0].children[1].value, Value::Fx(Fx::from_int(500)));
    assert_eq!(
        tree.render(),
        "all = false\n  \
           actor.stability > 50 = true\n    \
             actor.stability = 60\n    \
             50 = 50\n  \
           actor.treasury > 500 = false\n    \
             actor.treasury = 120.5\n    \
             500 = 500\n  \
           target.stability > 0 = true\n    \
             target.stability = 35\n    \
             0 = 0\n"
    );
}

#[test]
fn a_fired_trigger_explains_why_too() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let spec = TriggerSpec::Any(vec![
        cond("actor.treasury > 500"),
        cond("target.stability > 30"),
        cond("actor.is_player"),
    ]);
    let tree = compiled(&spec).explain(&ctx);
    assert_eq!(tree.value, Value::Bool(true));
    // `any` stops at the first child that holds.
    let kinds: Vec<ExplainKind> = tree.children.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [
            ExplainKind::Condition,
            ExplainKind::Condition,
            ExplainKind::NotTaken
        ]
    );
    assert_eq!(tree.children[1].value, Value::Bool(true));
}

#[test]
fn an_unfired_any_lists_every_alternative() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let spec = TriggerSpec::Any(vec![cond("actor.treasury > 500"), cond("target.rank < 3")]);
    let tree = compiled(&spec).explain(&ctx);
    assert_eq!(tree.value, Value::Bool(false));
    assert_eq!(
        texts(&tree.unmet()),
        ["actor.treasury > 500", "target.rank < 3"]
    );
}

#[test]
fn a_failed_and_names_the_operands_that_were_false() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let unmet = |source: &str| {
        let tree = compiled(&cond(source)).explain(&ctx);
        assert_eq!(tree.value, Value::Bool(false), "{source}");
        texts(&tree.unmet())
    };
    // The treasury is 120.5.
    assert_eq!(
        unmet("actor.treasury > 100 and actor.treasury > 500"),
        ["actor.treasury > 500"]
    );
    assert_eq!(
        unmet("actor.treasury > 900 and actor.treasury > 100 and actor.treasury > 500"),
        ["actor.treasury > 900", "actor.treasury > 500"]
    );
    // An `or` failed as a whole, alone or under an `and`.
    assert_eq!(
        unmet("actor.treasury > 100 and (actor.treasury > 500 or actor.treasury > 900)"),
        ["(actor.treasury > 500 or actor.treasury > 900)"]
    );
}

#[test]
fn a_not_that_failed_is_the_unmet_node() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let spec = TriggerSpec::Not(Box::new(cond("actor.is_player")));
    let tree = compiled(&spec).explain(&ctx);
    assert_eq!(tree.value, Value::Bool(false));
    let unmet = tree.unmet();
    assert_eq!(unmet.len(), 1);
    assert_eq!(unmet[0].kind, ExplainKind::Block(BlockKind::Not));
    // It failed because the condition below it held.
    assert_eq!(unmet[0].children[0].value, Value::Bool(true));
}

#[test]
fn a_switch_to_no_row_says_so() {
    let mut data = world();
    data.set_row("province", "owner", 0, None);
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let spec = TriggerSpec::Switch {
        switch: ScopeSwitchSpec {
            scope: "target".to_string(),
            from: "province.owner".to_string(),
        },
        then: Box::new(cond("target.stability > 0")),
    };
    let tree = compiled(&spec).explain(&ctx);
    assert_eq!(tree.value, Value::Bool(false));
    assert_eq!(tree.kind, ExplainKind::Block(BlockKind::Switch));
    assert_eq!(tree.children.len(), 1);
    assert_eq!(tree.children[0].text, "province.owner");
    assert_eq!(tree.children[0].value, Value::Row(None));
    assert_eq!(tree.unmet().len(), 1);

    // With an owner the body runs against the new row.
    let data = world();
    let tree = compiled(&spec).explain(&common::ctx(&data, &scopes));
    assert_eq!(tree.value, Value::Bool(true));
    assert_eq!(tree.children[0].value, Value::Row(Some(0)));
    assert_eq!(tree.children[1].text, "target.stability > 0");
}

#[test]
fn a_scan_lists_the_rows_it_looked_at() {
    let data = large_world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    // Provinces 0..4 have levels 3, 1, 2, 1, 4; the filter keeps levels of at least 2.
    let spec = scan(
        "province",
        Some("province.level >= 2"),
        Quantifier::Any,
        cond("province.population > 5000"),
    );
    let trigger = compiled(&spec);
    let tree = trigger.explain(&ctx);
    assert_eq!(tree.kind, ExplainKind::Block(BlockKind::Scan));
    assert_eq!(tree.value, Value::Bool(false));
    assert_eq!(tree.value, Value::Bool(trigger.evaluate(&ctx).holds));
    let rows: Vec<(ExplainKind, &str)> = tree
        .children
        .iter()
        .map(|row| (row.kind, row.text.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            (ExplainKind::Block(BlockKind::Row), "province #0"),
            (ExplainKind::Block(BlockKind::Rejected), "province #1"),
            (ExplainKind::Block(BlockKind::Row), "province #2"),
            (ExplainKind::Block(BlockKind::Rejected), "province #3"),
            (ExplainKind::Block(BlockKind::Row), "province #4"),
        ]
    );
    // A rejected row shows the filter's value; an accepted row the filter and the body.
    assert_eq!(tree.children[1].children[0].value, Value::Bool(false));
    assert_eq!(tree.children[0].children.len(), 2);
    // Every accepted row failed the body, and each says with which value.
    let unmet = tree.unmet();
    assert_eq!(unmet.len(), 3);
    assert_eq!(unmet[0].children[0].value, Value::Fx(Fx::from_int(1200)));
}

#[test]
fn a_scan_stops_where_evaluation_stops() {
    let data = large_world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    // `all`: province 1 belongs to country 1, which breaks it.
    let all = compiled(&scan(
        "province",
        None,
        Quantifier::All,
        cond("province.owner == actor"),
    ));
    let tree = all.explain(&ctx);
    assert_eq!(tree.value, Value::Bool(false));
    assert_eq!(tree.children.len(), 2);
    let unmet = tree.unmet();
    assert_eq!(unmet.len(), 1);
    assert_eq!(unmet[0].text, "province.owner == actor");
    assert_eq!(unmet[0].children[0].value, Value::Row(Some(1)));

    // `any`: province 0 already matches.
    let any = compiled(&scan(
        "province",
        None,
        Quantifier::Any,
        cond("province.owner == actor"),
    ));
    let tree = any.explain(&ctx);
    assert_eq!(tree.value, Value::Bool(true));
    assert_eq!(tree.children.len(), 1);

    // No row at all: the scan itself is the unmet node.
    let empty = compiled(&scan("province", None, Quantifier::Any, cond("true")));
    let tree = empty.explain(&common::ctx(&MemorySource::new(), &scopes));
    assert_eq!(tree.value, Value::Bool(false));
    assert!(tree.children.is_empty());
    assert_eq!(tree.unmet().len(), 1);
}

#[test]
fn a_long_scan_is_summarised() {
    let mut data = world();
    for row in 0..100 {
        data.set_fx("province", "level", row, Fx::from_int(1));
    }
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let trigger = compiled(&scan(
        "province",
        None,
        Quantifier::Any,
        cond("province.level > 5"),
    ));
    let tree = trigger.explain(&ctx);
    assert_eq!(tree.value, Value::Bool(false));
    assert_eq!(tree.children.len(), MAX_EXPLAIN_ROWS + 1);
    let summary = tree.children.last().unwrap();
    assert_eq!(summary.kind, ExplainKind::Fact);
    assert_eq!(summary.value, Value::Fx(Fx::from_int(100 - 64)));
}

#[test]
fn trigger_explanations_agree_with_evaluation_everywhere() {
    let data = large_world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let specs = [
        TriggerSpec::All(vec![]),
        TriggerSpec::Any(vec![]),
        TriggerSpec::All(vec![
            cond("actor.stability > 50"),
            TriggerSpec::Not(Box::new(cond("province.coastal"))),
        ]),
        scan(
            "province",
            Some("province.owner == actor"),
            Quantifier::AtLeast(2),
            cond("province.level >= 2"),
        ),
        scan(
            "province",
            None,
            Quantifier::All,
            scan("target", None, Quantifier::Any, cond("target.rank > 5")),
        ),
        TriggerSpec::Switch {
            switch: ScopeSwitchSpec {
                scope: "target".to_string(),
                from: "province.owner".to_string(),
            },
            then: Box::new(cond("target.stability > actor.stability")),
        },
    ];
    for spec in &specs {
        let trigger = compiled(spec);
        let tree = trigger.explain(&ctx);
        assert_eq!(
            tree.value,
            Value::Bool(trigger.evaluate(&ctx).holds),
            "{spec:?}"
        );
    }
}
