//! Function calls and the conditional expression: values, totality, folding,
//! read sets and agreement between `eval` and `explain`.

mod common;

use common::{ctx, schema, scopes, world};
use parva_det::Fx;
use parva_rules::{Ty, Value, compile};

fn eval(source: &str) -> Value {
    let schema = schema();
    let data = world();
    let scopes = scopes();
    let program = compile(source, &schema)
        .unwrap_or_else(|error| panic!("`{source}` should compile: {error}"));
    let ctx = ctx(&data, &scopes);
    let value = program.eval(&ctx);
    // Explaining is evaluation plus a record: the root value must agree.
    assert_eq!(
        program.explain(&ctx).value,
        value,
        "explain disagrees with eval for `{source}`"
    );
    value
}

fn number(source: &str) -> Fx {
    match eval(source) {
        Value::Fx(value) => value,
        other => panic!("`{source}` should be a number, got {other:?}"),
    }
}

fn boolean(source: &str) -> bool {
    match eval(source) {
        Value::Bool(value) => value,
        other => panic!("`{source}` should be a bool, got {other:?}"),
    }
}

#[test]
fn min_max_and_clamp() {
    // (source, expected as raw fixed-point units: value * 10_000)
    let cases: &[(&str, i64)] = &[
        ("min(actor.stability, 50)", 500_000),
        ("max(target.stability, 50)", 500_000),
        ("min(1, 2)", 10_000),
        ("max(-1, -2)", -10_000),
        ("max(0.5, 0.25)", 5_000),
        ("clamp(actor.treasury, 0, 100)", 1_000_000),
        ("clamp(-5, 0, 10)", 0),
        ("clamp(5, 0, 10)", 50_000),
        // With the bounds swapped the upper bound wins.
        ("clamp(5, 10, 0)", 0),
        ("min(max(1, actor.rank), 5)", 20_000),
        // Division by zero is defined, so a call over it is total as well.
        ("min(1 / 0, 5)", 50_000),
    ];
    for &(source, raw) in cases {
        assert_eq!(number(source), Fx::from_raw(raw), "`{source}`");
    }
}

#[test]
fn rounding_and_roots() {
    let cases: &[(&str, i64)] = &[
        ("abs(-3.5)", 35_000),
        ("abs(3.5)", 35_000),
        ("abs(0)", 0),
        ("floor(1.5)", 10_000),
        ("floor(-1.5)", -20_000),
        ("floor(2)", 20_000),
        ("ceil(1.5)", 20_000),
        ("ceil(-1.5)", -10_000),
        ("ceil(2)", 20_000),
        ("ceil(0.0001)", 10_000),
        ("round(2.5)", 30_000),
        ("round(2.4999)", 20_000),
        ("round(-2.5)", -20_000),
        ("round(-2.5001)", -30_000),
        ("sqrt(16)", 40_000),
        ("sqrt(2)", 14_142),
        ("sqrt(-4)", 0),
        ("sqrt(0)", 0),
    ];
    for &(source, raw) in cases {
        assert_eq!(number(source), Fx::from_raw(raw), "`{source}`");
    }
    // Composition with the rest of the language.
    assert_eq!(number("floor(actor.treasury) + 1"), Fx::from_int(121));
    assert_eq!(number("round(province.population / 7)"), Fx::from_int(171));
}

#[test]
fn conditional_expression() {
    assert_eq!(number("if(true, 1, 2)"), Fx::from_int(1));
    assert_eq!(number("if(false, 1, 2)"), Fx::from_int(2));
    assert_eq!(number("if(actor.is_player, 10, 20)"), Fx::from_int(10));
    assert_eq!(number("if(target.is_player, 10, 20)"), Fx::from_int(20));
    assert_eq!(
        number("if(actor.stability > 50, actor.treasury, target.treasury)"),
        Fx::from_ratio(241, 2)
    );
    assert!(boolean("if(province.coastal, actor.is_player, false)"));
    assert!(!boolean(
        "if(not province.coastal, true, actor.stability < 10)"
    ));
    // Nested, and inside arithmetic.
    assert_eq!(
        number("1 + if(actor.rank > 5, 100, if(actor.rank > 1, 10, 1))"),
        Fx::from_int(11)
    );
    // The branches can be rows; comparing them is the usual row comparison.
    assert!(boolean(
        "if(actor.is_player, province.owner, target) == actor"
    ));
    assert!(boolean(
        "if(not actor.is_player, province.owner, target) == target"
    ));
}

#[test]
fn conditional_picks_one_branch_even_when_the_other_would_be_extreme() {
    // The unchosen branch is not evaluated; both are total anyway.
    assert_eq!(number("if(true, 1, 1 / 0)"), Fx::ONE);
    assert_eq!(number("if(false, 1 / 0, 2)"), Fx::from_int(2));
}

#[test]
fn constant_calls_fold_and_column_reads_do_not_disappear() {
    let schema = schema();
    for source in [
        "min(1, 2)",
        "if(true, 3, 4)",
        "sqrt(16) + abs(-1)",
        "clamp(5, 0, 3)",
    ] {
        let program = compile(source, &schema).unwrap();
        assert_eq!(program.node_count(), 1, "`{source}` folds to one constant");
    }
    // A constant condition does not fold away a branch that reads columns: the
    // read set stays the set of columns the source mentions.
    let program = compile("if(true, 1, actor.stability)", &schema).unwrap();
    assert_eq!(program.read_names(), ["country.stability"]);
    // The root is the last node, as for every program.
    let last = program.nodes().len() - 1;
    assert!(matches!(program.nodes()[last], parva_rules::Node::If(..)));
}

#[test]
fn call_results_have_the_right_types() {
    let schema = schema();
    let province = schema.table_index("province").unwrap();
    for (source, ty) in [
        ("min(1, 2)", Ty::Fx),
        ("round(actor.treasury)", Ty::Fx),
        ("if(true, 1, 2)", Ty::Fx),
        ("if(true, true, false)", Ty::Bool),
        ("if(actor.is_player, province, province)", Ty::Row(province)),
        ("tick()", Ty::Fx),
        ("had_event(\"plague\", 30)", Ty::Bool),
    ] {
        assert_eq!(compile(source, &schema).unwrap().ty(), ty, "`{source}`");
    }
}

#[test]
fn clamp_explains_its_two_steps_without_repeating_the_call() {
    let schema = schema();
    let data = world();
    let scopes = scopes();
    // actor.stability is 60: the lower step keeps 60, the upper bound cuts it to 50.
    let program = compile("clamp(actor.stability, 0, 50)", &schema).unwrap();
    let tree = program.explain(&ctx(&data, &scopes));
    assert_eq!(tree.text, "clamp(actor.stability, 0, 50)");
    assert_eq!(tree.value, Value::Fx(Fx::from_int(50)));
    let inner = &tree.children[0];
    assert_eq!(inner.text, "actor.stability, 0");
    assert_eq!(inner.value, Value::Fx(Fx::from_int(60)));
    // No node below the root repeats the whole call's text.
    fn texts(node: &parva_rules::ExplainNode, out: &mut Vec<String>) {
        out.push(node.text.clone());
        for child in &node.children {
            texts(child, out);
        }
    }
    let mut all = Vec::new();
    texts(&tree, &mut all);
    assert_eq!(
        all.iter()
            .filter(|text| *text == "clamp(actor.stability, 0, 50)")
            .count(),
        1
    );
}
