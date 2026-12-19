//! Evaluation semantics and the explanation tree.

use parva_det::Fx;
use rule_compiler::{Ctx, Record, Schema, Scope, Value, compile};

fn records(schema: &Schema) -> (Record, Record) {
    let mut actor = Record::zeroed(schema, Scope::Actor);
    actor
        .set_fx(schema, Scope::Actor, "stability", Fx::from_int(60))
        .unwrap();
    actor
        .set_fx(schema, Scope::Actor, "wealth", Fx::from_ratio(241, 2))
        .unwrap();
    actor
        .set_fx(schema, Scope::Actor, "age", Fx::from_int(42))
        .unwrap();
    actor
        .set_bool(schema, Scope::Actor, "is_ruler", true)
        .unwrap();
    let mut target = Record::zeroed(schema, Scope::Target);
    target
        .set_fx(schema, Scope::Target, "stability", Fx::from_int(35))
        .unwrap();
    target
        .set_fx(schema, Scope::Target, "wealth", Fx::from_int(80))
        .unwrap();
    target
        .set_bool(schema, Scope::Target, "hostile", false)
        .unwrap();
    (actor, target)
}

fn eval(source: &str) -> Value {
    let schema = Schema::sample();
    let (actor, target) = records(&schema);
    let program = compile(source, &schema).unwrap();
    let ctx = Ctx {
        actor: &actor,
        target: &target,
    };
    program.eval(&ctx)
}

#[test]
fn evaluation_follows_fixed_point_semantics() {
    assert_eq!(eval("actor.stability > 50"), Value::Bool(true));
    assert_eq!(
        eval("actor.stability - target.stability"),
        Value::Fx(Fx::from_int(25))
    );
    assert_eq!(eval("actor.wealth * 2"), Value::Fx(Fx::from_int(241)));
    assert_eq!(eval("actor.wealth"), Value::Fx(Fx::from_raw(1_205_000)));
    assert_eq!(eval("1 / 3"), Value::Fx(Fx::from_raw(3333)));
    assert_eq!(eval("0.1 + 0.2 == 0.3"), Value::Bool(true));
    assert_eq!(
        eval("actor.is_ruler and not target.hostile"),
        Value::Bool(true)
    );
    assert_eq!(eval("actor.is_ruler == target.hostile"), Value::Bool(false));
    assert_eq!(eval("-actor.age"), Value::Fx(Fx::from_int(-42)));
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
fn explain_renders_the_expected_tree() {
    let schema = Schema::sample();
    let (actor, target) = records(&schema);
    let program = compile(
        "actor.stability > 50 and not target.hostile and actor.wealth - target.wealth * 2 < 1 + 1",
        &schema,
    )
    .unwrap();
    let ctx = Ctx {
        actor: &actor,
        target: &target,
    };
    let expected = "\
actor.stability > 50 and not target.hostile and actor.wealth - target.wealth * 2 < 1 + 1 = true
  actor.stability > 50 and not target.hostile = true
    actor.stability > 50 = true
      actor.stability = 60
      50 = 50
    not target.hostile = true
      target.hostile = false
  actor.wealth - target.wealth * 2 < 1 + 1 = true
    actor.wealth - target.wealth * 2 = -39.5
      actor.wealth = 120.5
      target.wealth * 2 = 160
        target.wealth = 80
        2 = 2
    1 + 1 = 2
";
    assert_eq!(program.explain(&ctx).render(), expected);
}

#[test]
fn explain_shows_why_a_condition_is_false() {
    let schema = Schema::sample();
    let (actor, target) = records(&schema);
    let program = compile(
        "(actor.age >= 18) and (actor.age < 40 or target.hostile)",
        &schema,
    )
    .unwrap();
    let ctx = Ctx {
        actor: &actor,
        target: &target,
    };
    let tree = program.explain(&ctx);
    let expected = "\
(actor.age >= 18) and (actor.age < 40 or target.hostile) = false
  (actor.age >= 18) = true
    actor.age = 42
    18 = 18
  (actor.age < 40 or target.hostile) = false
    actor.age < 40 = false
      actor.age = 42
      40 = 40
    target.hostile = false
";
    assert_eq!(tree.render(), expected);
    assert_eq!(tree.value, Value::Bool(false));
}

#[test]
fn explain_root_always_equals_eval() {
    let schema = Schema::sample();
    let (actor, target) = records(&schema);
    let ctx = Ctx {
        actor: &actor,
        target: &target,
    };
    let sources = [
        "actor.stability > 50 or actor.wealth / 0 > 1",
        "false and actor.wealth > 1",
        "actor.is_ruler == (target.stability < 10)",
        "-(actor.age * 3) + 7.25",
        "not (actor.age < 18 or actor.age > 65) and target.wealth <= 100",
    ];
    for source in sources {
        let program = compile(source, &schema).unwrap();
        assert_eq!(
            program.explain(&ctx).value,
            program.eval(&ctx),
            "`{source}`"
        );
    }
}

#[test]
fn folded_constants_show_as_one_leaf() {
    let schema = Schema::sample();
    let (actor, target) = records(&schema);
    let program = compile("actor.age + 2 * 50 > 30", &schema).unwrap();
    let ctx = Ctx {
        actor: &actor,
        target: &target,
    };
    let expected = "\
actor.age + 2 * 50 > 30 = true
  actor.age + 2 * 50 = 142
    actor.age = 42
    2 * 50 = 100
  30 = 30
";
    assert_eq!(program.explain(&ctx).render(), expected);
}

#[test]
fn short_records_read_as_zero() {
    let schema = Schema::sample();
    let program = compile("actor.stability == 0 and not target.hostile", &schema).unwrap();
    let empty = Record::default();
    let ctx = Ctx {
        actor: &empty,
        target: &empty,
    };
    assert!(program.eval_bool(&ctx));
}

#[test]
fn record_setters_validate_types() {
    let schema = Schema::sample();
    let mut actor = Record::zeroed(&schema, Scope::Actor);
    assert!(
        actor
            .set_bool(&schema, Scope::Actor, "stability", true)
            .is_err()
    );
    assert!(
        actor
            .set_fx(&schema, Scope::Actor, "is_ruler", Fx::ONE)
            .is_err()
    );
    assert!(
        actor
            .set_fx(&schema, Scope::Actor, "missing", Fx::ONE)
            .is_err()
    );
}

#[test]
fn explain_text_stays_on_one_line_per_node() {
    let schema = Schema::sample();
    let (actor, target) = records(&schema);
    let program = compile("actor.age > 1\nand\ttrue == true", &schema).unwrap();
    let ctx = Ctx {
        actor: &actor,
        target: &target,
    };
    let expected = "\
actor.age > 1 and true == true = true
  actor.age > 1 = true
    actor.age = 42
    1 = 1
  true == true = true
";
    assert_eq!(program.explain(&ctx).render(), expected);
}

#[test]
fn short_record_setter_reports_the_real_problem() {
    let schema = Schema::sample();
    let mut short = Record::default();
    let error = short
        .set_fx(&schema, Scope::Actor, "stability", Fx::ONE)
        .unwrap_err();
    assert!(error.contains("shorter than the schema"), "{error}");
    let error = short
        .set_fx(&schema, Scope::Actor, "missing", Fx::ONE)
        .unwrap_err();
    assert!(error.contains("unknown field"), "{error}");
}
