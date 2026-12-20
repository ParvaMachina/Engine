//! Read-set inference, type rejection and parse-error positions.

use rule_compiler::{Error, Schema, Ty, compile};

fn read_names(source: &str) -> Vec<String> {
    let schema = Schema::sample();
    compile(source, &schema)
        .unwrap_or_else(|error| panic!("`{source}` should compile: {error}"))
        .read_names(&schema)
}

fn rejected(source: &str) -> Error {
    match compile(source, &Schema::sample()) {
        Ok(_) => panic!("`{source}` should be rejected"),
        Err(error) => error,
    }
}

#[test]
fn read_sets_match_expectations() {
    // (expression, expected read set as sorted `scope.field` names)
    let cases: &[(&str, &[&str])] = &[
        ("true", &[]),
        ("1 + 2 * 3 > 6", &[]),
        ("actor.stability > 50", &["actor.stability"]),
        ("actor.is_ruler", &["actor.is_ruler"]),
        ("not target.hostile", &["target.hostile"]),
        (
            "actor.stability > 50 and target.hostile == false",
            &["actor.stability", "target.hostile"],
        ),
        (
            "actor.wealth - target.wealth > 10.5",
            &["actor.wealth", "target.wealth"],
        ),
        // Both sides of a repeated field count once.
        ("actor.age > 18 and actor.age < 65", &["actor.age"]),
        // Same field name in the two scopes is two reads.
        (
            "actor.stability > target.stability",
            &["actor.stability", "target.stability"],
        ),
        // The right side of `and` is read even though it may be skipped at run time.
        ("false and actor.wealth > 1", &["actor.wealth"]),
        (
            "(actor.stability + target.stability) / 2 >= 40 and not actor.is_ruler",
            &["actor.is_ruler", "actor.stability", "target.stability"],
        ),
        (
            "actor.wealth * 0.1 + actor.age < 90 or target.hostile",
            &["actor.age", "actor.wealth", "target.hostile"],
        ),
        // Folding the literal part must not lose the field read next to it.
        ("-actor.age + (2 * 50) > 30 and 3 * 4 > 10", &["actor.age"]),
        (
            "actor.is_ruler == target.hostile",
            &["actor.is_ruler", "target.hostile"],
        ),
        (
            "not (actor.age < 18 or actor.age > 65) and target.wealth <= 100",
            &["actor.age", "target.wealth"],
        ),
    ];
    assert!(cases.len() >= 10);
    for (source, expected) in cases {
        assert_eq!(read_names(source), *expected, "read set of `{source}`");
    }
}

#[test]
fn program_type_is_inferred() {
    let schema = Schema::sample();
    let number = compile("actor.wealth * 2", &schema).unwrap();
    let boolean = compile("actor.wealth > 2", &schema).unwrap();
    assert_eq!(number.ty(), Ty::Fx);
    assert_eq!(boolean.ty(), Ty::Bool);
}

#[test]
fn constant_subtrees_are_folded() {
    let schema = Schema::sample();
    let folded = compile("1 + 2 * 3 > 6 and true", &schema).unwrap();
    assert_eq!(folded.node_count(), 1);
    // The field read keeps its node; `2 * 50` folds into one constant.
    let partial = compile("actor.age + 2 * 50 > 30", &schema).unwrap();
    assert_eq!(partial.node_count(), 5);
}

#[test]
fn ill_typed_expressions_are_rejected() {
    let cases = [
        "actor.stability and true",
        "true + 1",
        "1 + true",
        "not 3",
        "-true",
        "actor.is_ruler < 2",
        "actor.is_ruler > target.hostile",
        "true == 1",
        "actor.stability == target.hostile",
        "actor.stability and target.hostile",
        "actor.age or false",
        "(1 + 2) and true",
    ];
    for source in cases {
        // Each case must be syntactically valid: the type checker, not the
        // parser, is what rejects it.
        rule_compiler::parser::parse(source)
            .unwrap_or_else(|error| panic!("`{source}` should parse: {error}"));
        let error = rejected(source);
        assert!(
            error.message.contains("expects") || error.message.contains("cannot compare"),
            "`{source}` should be a type error, got: {error}"
        );
    }
}

#[test]
fn unknown_names_are_rejected_with_position() {
    let error = rejected("actor.stability > 1 and actor.nope");
    assert!(error.message.contains("unknown field `actor.nope`"));
    assert_eq!(error.column("actor.stability > 1 and actor.nope"), 25);

    let error = rejected("owner.stability > 1");
    assert!(error.message.contains("unknown scope `owner`"));
    assert_eq!(error.span.start, 0);
    assert_eq!(error.span.end, 5);

    let error = rejected("stability > 1");
    assert!(error.message.contains("bare identifier"));
}

#[test]
fn type_error_points_at_the_offending_operand() {
    let source = "actor.stability > 1 and actor.age";
    let error = rejected(source);
    assert!(error.message.contains("expects Bool, found Fx"), "{error}");
    assert_eq!(&source[error.span.start..error.span.end], "actor.age");
    assert_eq!(error.column(source), 25);
}

#[test]
fn syntax_errors_carry_columns() {
    let cases: &[(&str, usize)] = &[
        ("1 +", 4),
        ("(1 + 2", 7),
        ("1 2", 3),
        ("actor.", 7),
        ("actor.stability = 3", 17),
        ("1 $ 2", 3),
        ("actor.stability < 1 < 2", 21),
        ("", 1),
    ];
    for (source, column) in cases {
        let error = rejected(source);
        assert_eq!(
            error.column(source),
            *column,
            "column for `{source}`: {error}"
        );
    }
}

#[test]
fn rendered_error_has_caret_under_the_span() {
    let source = "1 + true";
    let error = rejected(source);
    let rendered = error.render(source);
    let lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(lines[1], " --> column 5");
    assert_eq!(lines[2], "  | 1 + true");
    assert_eq!(lines[3], "  |     ^^^^");
}

#[test]
fn untrusted_input_limits_hold() {
    let long = "1 + ".repeat(300) + "1";
    assert!(rejected(&long).message.contains("longer than"));
    let deep = format!("{}1{}", "(".repeat(5_000), ")".repeat(5_000));
    assert!(compile(&deep, &Schema::sample()).is_err());
    let nots = format!("{}true", "not ".repeat(200));
    assert!(compile(&nots, &Schema::sample()).is_err());
}

#[test]
fn rendered_error_survives_tabs_and_line_breaks() {
    let source = "\t1 +\n true + 1";
    let error = rejected(source);
    let rendered = error.render(source);
    let lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(lines[2], "  |  1 +  true + 1");
    assert_eq!(lines[3], "  |       ^^^^");
}
