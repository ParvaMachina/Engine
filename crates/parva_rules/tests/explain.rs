//! Evaluation semantics and the explanation tree.

mod common;

use common::{ACTOR_SCOPE, ctx, schema, scopes, world};
use parva_rules::{Ctx, ExplainKind, MemorySource, Value, compile};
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
