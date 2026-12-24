//! Triggers: structure, scope switches, static dependencies, ceilings and the
//! location of errors.

mod common;

use common::{ctx, large_world, schema, scopes, world};
use parva_rules::{
    ErrorKind, MAX_SCOPE_DEPTH, MAX_TRIGGER_NESTING, MAX_TRIGGER_NODES, Moment, Quantifier,
    ScopeScanSpec, ScopeSwitchSpec, Trigger, TriggerSpec, compile_trigger,
};

fn compiled(spec: &TriggerSpec) -> Trigger {
    compile_trigger(spec, &schema()).unwrap_or_else(|error| panic!("should compile: {error}"))
}

fn cond(source: &str) -> TriggerSpec {
    TriggerSpec::condition(source)
}

fn holds(spec: &TriggerSpec) -> bool {
    let data = world();
    let scopes = scopes();
    compiled(spec).eval(&ctx(&data, &scopes))
}

fn not(inner: TriggerSpec) -> TriggerSpec {
    TriggerSpec::Not(Box::new(inner))
}

fn switch(scope: &str, from: &str, then: TriggerSpec) -> TriggerSpec {
    TriggerSpec::Switch {
        switch: ScopeSwitchSpec {
            scope: scope.to_string(),
            from: from.to_string(),
        },
        then: Box::new(then),
    }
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

#[test]
fn leaves_and_blocks() {
    assert!(holds(&cond("actor.stability > 50")));
    assert!(!holds(&cond("actor.stability > 80")));
    // Empty blocks: `all` of nothing holds, `any` of nothing does not.
    assert!(holds(&TriggerSpec::All(vec![])));
    assert!(!holds(&TriggerSpec::Any(vec![])));
    assert!(holds(&TriggerSpec::All(vec![
        cond("actor.stability > 50"),
        cond("province.coastal"),
    ])));
    assert!(!holds(&TriggerSpec::All(vec![
        cond("actor.stability > 50"),
        cond("not province.coastal"),
    ])));
    assert!(holds(&TriggerSpec::Any(vec![
        cond("actor.stability > 80"),
        cond("province.coastal"),
    ])));
    assert!(!holds(&TriggerSpec::Any(vec![
        cond("actor.stability > 80"),
        cond("not province.coastal"),
    ])));
    assert!(holds(&not(cond("actor.stability > 80"))));
    assert!(!holds(&not(cond("actor.stability > 50"))));
    // Blocks nest.
    assert!(holds(&TriggerSpec::All(vec![
        TriggerSpec::Any(vec![cond("false"), cond("true")]),
        not(TriggerSpec::All(vec![cond("true"), cond("false")])),
    ])));
}

#[test]
fn a_scope_switch_rebinds_the_scope_for_the_nested_trigger() {
    // `target` is country 1 (stability 35) in the standard bindings; the switch
    // points it at the owner of the province, country 0 (stability 60).
    let spec = switch("target", "province.owner", cond("target.stability > 50"));
    assert!(holds(&spec));
    // Without the switch `target.stability > 50` is false.
    assert!(!holds(&cond("target.stability > 50")));
    // Other scopes are untouched inside the switch.
    let spec = switch(
        "target",
        "province.owner",
        cond("target == actor and province.owner == target"),
    );
    assert!(holds(&spec));
    // Switches nest: capital of the owner.
    let spec = switch(
        "province",
        "province.owner.capital",
        cond("province.population > 1000"),
    );
    assert!(holds(&spec));
}

#[test]
fn a_switch_to_no_row_fails_and_its_negation_holds() {
    let mut data = world();
    data.set_row("province", "owner", 0, None);
    let scopes = scopes();
    let spec = switch("target", "province.owner", cond("true"));
    let trigger = compiled(&spec);
    assert!(!trigger.eval(&ctx(&data, &scopes)));
    assert!(compiled(&not(spec)).eval(&ctx(&data, &scopes)));
}

#[test]
fn switch_targets_are_type_checked() {
    let schema = schema();
    let rejected = |spec: &TriggerSpec| compile_trigger(spec, &schema).unwrap_err();

    // A number is not a row.
    let error = rejected(&switch("target", "province.population", cond("true")));
    assert_eq!(error.error.kind, ErrorKind::Type);
    assert_eq!(error.location, "switch.from");
    assert!(error.error.message.contains("row of `country`"), "{error}");

    // A row of the wrong table: `target` is a country, `province` a province.
    let error = rejected(&switch("target", "province", cond("true")));
    assert_eq!(error.error.kind, ErrorKind::Type);
    assert_eq!(error.location, "switch.from");
    assert!(error.error.message.contains("row of `province`"), "{error}");

    // Unknown scope names the available ones.
    let error = rejected(&switch("nowhere", "actor", cond("true")));
    assert_eq!(error.error.kind, ErrorKind::UnknownScope);
    assert_eq!(error.location, "switch.scope");
    assert!(error.error.message.contains("available: actor"), "{error}");

    // Errors inside the expression keep the expression's own position.
    let error = rejected(&switch("target", "province.nope", cond("true")));
    assert_eq!(error.error.kind, ErrorKind::UnknownField);
    assert_eq!(error.location, "switch.from");
}

#[test]
fn errors_carry_the_path_of_the_offending_part() {
    let schema = schema();
    let rejected = |spec: &TriggerSpec| compile_trigger(spec, &schema).unwrap_err();

    let error = rejected(&cond("actor.stability"));
    assert_eq!(error.location, "condition");
    assert_eq!(error.error.kind, ErrorKind::NotCondition);

    let spec = TriggerSpec::All(vec![
        cond("true"),
        TriggerSpec::Any(vec![cond("true"), cond("actor.rank + 1")]),
    ]);
    assert_eq!(rejected(&spec).location, "all[1].any[1].condition");

    let spec = not(switch("target", "province.owner", cond("1")));
    assert_eq!(rejected(&spec).location, "not.switch.then.condition");

    let spec = scan(
        "province",
        Some("province.population"),
        Quantifier::Any,
        cond("true"),
    );
    let error = rejected(&spec);
    assert_eq!(error.location, "scan.filter");
    assert_eq!(error.error.kind, ErrorKind::NotCondition);

    let spec = scan("province", None, Quantifier::Any, cond("province.zzz > 1"));
    let error = rejected(&spec);
    assert_eq!(error.location, "scan.then.condition");
    assert_eq!(error.error.kind, ErrorKind::UnknownField);
    assert_eq!(
        error.to_string(),
        format!("scan.then.condition: {}", error.error)
    );
}

#[test]
fn static_dependencies_cover_every_branch() {
    let spec = TriggerSpec::All(vec![
        cond("actor.stability > 50"),
        switch("target", "province.owner", cond("target.treasury > 10")),
        scan(
            "province",
            Some("province.owner == actor"),
            Quantifier::Any,
            cond("province.level > 2 and had_event(\"revolt\", 30)"),
        ),
        cond("year() >= 1066 or had_event(\"plague\", 5)"),
    ]);
    let trigger = compiled(&spec);
    let reads: Vec<String> = trigger.read_set().iter().map(ToString::to_string).collect();
    assert_eq!(
        reads,
        [
            "country.stability",
            "country.treasury",
            "province.level",
            "province.owner",
        ]
    );
    assert_eq!(
        trigger.scanned_tables().iter().copied().collect::<Vec<_>>(),
        ["province"]
    );
    assert_eq!(trigger.event_ids(), ["plague", "revolt"]);
    assert!(trigger.uses_clock());
    // 1 `all` + 1 condition + (switch + condition) + (scan + condition) + 1 condition.
    assert_eq!(trigger.node_count(), 7);

    let plain = compiled(&cond("actor.stability > 1"));
    assert!(plain.scanned_tables().is_empty());
    assert!(plain.event_ids().is_empty());
    assert!(!plain.uses_clock());
}

#[test]
fn temporal_conditions_work_inside_triggers() {
    let mut data = world();
    data.set_moment(Moment {
        tick: 10,
        year: 1200,
        month: 3,
        day: 1,
    });
    data.set_event_age("plague", "country", 0, 12);
    let scopes = scopes();
    let spec = TriggerSpec::All(vec![
        cond("year() == 1200"),
        cond("had_event(\"plague\", 30)"),
        not(cond("had_event(\"plague\", 5)")),
    ]);
    assert!(compiled(&spec).eval(&ctx(&data, &scopes)));
}

#[test]
fn evaluation_is_repeatable_and_reports_exactness() {
    let data = large_world();
    let scopes = scopes();
    let spec = scan(
        "province",
        Some("province.owner == actor"),
        Quantifier::Any,
        cond("province.population > 1000"),
    );
    let trigger = compiled(&spec);
    let first = trigger.evaluate(&ctx(&data, &scopes));
    assert!(first.holds);
    assert!(!first.truncated);
    assert_eq!(first, trigger.evaluate(&ctx(&data, &scopes)));
}

fn nested_nots(depth: usize) -> TriggerSpec {
    let mut spec = cond("true");
    for _ in 0..depth {
        spec = not(spec);
    }
    spec
}

#[test]
fn nesting_ceiling() {
    let schema = schema();
    // The leaf is one level, so `MAX_TRIGGER_NESTING - 1` nots fit.
    assert!(compile_trigger(&nested_nots(MAX_TRIGGER_NESTING - 1), &schema).is_ok());
    let error = compile_trigger(&nested_nots(MAX_TRIGGER_NESTING), &schema).unwrap_err();
    assert_eq!(error.error.kind, ErrorKind::Limit);
    assert_eq!(error.error.kind.code(), "rules.limit");
    assert!(error.error.message.contains("nested deeper"), "{error}");
    // A hostile depth is rejected without walking all of it.
    let error = compile_trigger(&nested_nots(5_000), &schema).unwrap_err();
    assert_eq!(error.error.kind, ErrorKind::Limit);
}

#[test]
fn size_ceiling() {
    let schema = schema();
    // One `all` block plus its conditions: the block counts as a node.
    let fits = TriggerSpec::All(vec![cond("true"); MAX_TRIGGER_NODES - 1]);
    assert!(compile_trigger(&fits, &schema).is_ok());
    let over = TriggerSpec::All(vec![cond("true"); MAX_TRIGGER_NODES]);
    let error = compile_trigger(&over, &schema).unwrap_err();
    assert_eq!(error.error.kind, ErrorKind::Limit);
    assert!(error.error.message.contains("more than"), "{error}");
    // Huge lists stop at the ceiling.
    let huge = TriggerSpec::Any(vec![cond("true"); 1_000_000]);
    assert_eq!(
        compile_trigger(&huge, &schema).unwrap_err().error.kind,
        ErrorKind::Limit
    );
}

#[test]
fn scope_depth_ceiling() {
    let schema = schema();
    let mut at_limit = cond("true");
    for _ in 0..MAX_SCOPE_DEPTH {
        at_limit = switch("target", "actor", at_limit);
    }
    assert!(compile_trigger(&at_limit, &schema).is_ok());
    let over = switch("target", "actor", at_limit);
    let error = compile_trigger(&over, &schema).unwrap_err();
    assert_eq!(error.error.kind, ErrorKind::Limit);
    assert!(error.error.message.contains("scope"), "{error}");
    // Scans count toward the same depth.
    let mut mixed = cond("true");
    for _ in 0..MAX_SCOPE_DEPTH {
        mixed = scan("province", None, Quantifier::All, mixed);
    }
    assert!(compile_trigger(&mixed, &schema).is_ok());
    let over = switch("target", "actor", mixed);
    assert_eq!(
        compile_trigger(&over, &schema).unwrap_err().error.kind,
        ErrorKind::Limit
    );
}
