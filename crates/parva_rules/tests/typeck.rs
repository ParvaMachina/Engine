//! Type checking against reflection metadata: names, types, conditions and the
//! positions errors point at.

mod common;

use common::schema;
use parva_rules::{
    ErrorKind, MAX_CALL_ARGS, MAX_NESTING, MAX_PATH_SEGMENTS, MAX_SOURCE_LEN, MAX_STRING_LEN,
    Schema, SchemaError, Ty, compile, compile_as, compile_condition, parser,
};
use parva_sim::Reflect;

fn rejected(source: &str) -> parva_rules::Error {
    match compile(source, &schema()) {
        Ok(_) => panic!("`{source}` should be rejected"),
        Err(error) => error,
    }
}

fn rejected_condition(source: &str) -> parva_rules::Error {
    match compile_condition(source, &schema()) {
        Ok(_) => panic!("`{source}` should be rejected as a condition"),
        Err(error) => error,
    }
}

#[test]
fn schema_is_built_from_reflection() {
    let schema = schema();
    let country = schema.table_index("country").unwrap();
    let province = schema.table_index("province").unwrap();
    // Integer cells are numbers, relations are rows of their target table.
    assert_eq!(schema.column(country, "rank").unwrap().1, Some(Ty::Fx));
    assert_eq!(
        schema.column(country, "is_player").unwrap().1,
        Some(Ty::Bool)
    );
    assert_eq!(
        schema.column(country, "capital").unwrap().1,
        Some(Ty::Row(province))
    );
    assert_eq!(
        schema.column(province, "owner").unwrap().1,
        Some(Ty::Row(country))
    );
    assert!(schema.column(province, "nope").is_none());
    assert_eq!(schema.scope_index("province"), Some(1));
    assert_eq!(schema.ty_name(Ty::Row(country)), "row of `country`");
}

#[test]
fn schema_construction_errors() {
    let province = common::ProvinceTable::table_meta();
    let country = common::CountryTable::table_meta();
    // `province.owner` points at a table the schema does not hold.
    assert_eq!(
        Schema::new(&[province]).unwrap_err(),
        SchemaError::UnknownRelationTarget {
            table: "province",
            column: "owner",
            target: "country"
        }
    );
    assert_eq!(
        Schema::new(&[country, country, province]).unwrap_err(),
        SchemaError::DuplicateTable("country")
    );
    let base = Schema::new(&[country, province]).unwrap();
    assert_eq!(
        base.clone().with_scope("a", "nope").unwrap_err(),
        SchemaError::UnknownTable("nope".into())
    );
    assert_eq!(
        base.clone().with_scope("and", "country").unwrap_err(),
        SchemaError::InvalidScopeName("and".into())
    );
    assert_eq!(
        base.clone().with_scope("a b", "country").unwrap_err(),
        SchemaError::InvalidScopeName("a b".into())
    );
    let one = base.with_scope("a", "country").unwrap();
    assert_eq!(
        one.with_scope("a", "province").unwrap_err(),
        SchemaError::DuplicateScope("a".into())
    );
}

#[test]
fn well_typed_expressions_get_their_type() {
    let schema = schema();
    let province = schema.table_index("province").unwrap();
    let country = schema.table_index("country").unwrap();
    let cases: &[(&str, Ty)] = &[
        ("1 + 2", Ty::Fx),
        ("true", Ty::Bool),
        ("province.population", Ty::Fx),
        ("province.level", Ty::Fx),
        ("province.coastal", Ty::Bool),
        ("province.owner", Ty::Row(country)),
        ("province.owner.capital", Ty::Row(province)),
        ("province.owner.capital.population * 2", Ty::Fx),
        ("province", Ty::Row(province)),
        ("province.owner == actor", Ty::Bool),
        ("province.owner != target", Ty::Bool),
        ("province.owner.capital == province", Ty::Bool),
        ("province.coastal == actor.is_player", Ty::Bool),
        // Derived columns can be read, only writes are refused.
        ("province.supply > 1", Ty::Bool),
    ];
    for (source, ty) in cases {
        let program = compile(source, &schema)
            .unwrap_or_else(|error| panic!("`{source}` should compile: {error}"));
        assert_eq!(program.ty(), *ty, "type of `{source}`");
    }
}

#[test]
fn condition_position_requires_bool() {
    // The P4 gap: a number (or row) where a condition belongs is an error that
    // points at the whole expression.
    for source in [
        "province.population",
        "province.population + 1",
        "1",
        "province.owner",
        "actor",
        "(province.level)",
    ] {
        let error = rejected_condition(source);
        assert_eq!(error.kind, ErrorKind::NotCondition, "`{source}`");
        assert!(error.message.contains("must be Bool"), "{error}");
        assert_eq!(error.span.start, 0);
        assert_eq!(error.span.end, source.len());
    }
    let program = compile_condition("province.population > 100", &schema()).unwrap();
    assert_eq!(program.ty(), Ty::Bool);

    // The same position rule for any expected type.
    let error = compile_as("true", &schema(), Ty::Fx).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Type);
    assert!(error.message.contains("expected Fx, found Bool"), "{error}");
}

#[test]
fn ill_typed_expressions_are_rejected() {
    let cases = [
        "actor.stability and true",
        "true + 1",
        "1 + true",
        "not 3",
        "-true",
        "province.coastal < 2",
        "province.coastal > actor.is_player",
        "true == 1",
        "actor.stability == actor.is_player",
        "actor.stability and actor.is_player",
        "actor.rank or false",
        "(1 + 2) and true",
        // Rows only compare for equality, and only within one table.
        "province.owner < actor",
        "province.owner == province",
        "province == 1",
        "province.owner + 1",
        "not province.owner",
    ];
    for source in cases {
        // Each case is valid syntax: the type checker, not the parser, rejects it.
        parser::parse(source).unwrap_or_else(|error| panic!("`{source}` should parse: {error}"));
        let error = rejected(source);
        assert_eq!(error.kind, ErrorKind::Type, "`{source}`: {error}");
    }
}

#[test]
fn type_error_points_at_the_offending_operand() {
    let source = "actor.stability > 1 and actor.rank";
    let error = rejected(source);
    assert!(error.message.contains("expects Bool, found Fx"), "{error}");
    assert_eq!(&source[error.span.start..error.span.end], "actor.rank");
    assert_eq!(error.position(source), (1, 25));

    let source = "province.owner.stability + province.coastal";
    let error = rejected(source);
    assert_eq!(
        &source[error.span.start..error.span.end],
        "province.coastal"
    );

    // Several lines: the position is line and column.
    let source = "actor.stability > 1\nand actor.rank";
    let error = rejected(source);
    assert_eq!(error.position(source), (2, 5));
}

#[test]
fn unknown_names_are_rejected_with_position() {
    let source = "actor.stability > 1 and actor.nope";
    let error = rejected(source);
    assert_eq!(error.kind, ErrorKind::UnknownField);
    assert!(
        error.message.contains("unknown field `actor.nope`"),
        "{error}"
    );
    assert!(
        error.message.contains("stability"),
        "lists the columns: {error}"
    );
    assert_eq!(&source[error.span.start..error.span.end], "nope");
    assert_eq!(error.column(source), 31);

    let error = rejected("owner.stability > 1");
    assert_eq!(error.kind, ErrorKind::UnknownScope);
    assert!(
        error.message.contains("available: actor, province, target"),
        "{error}"
    );
    assert_eq!((error.span.start, error.span.end), (0, 5));

    // Unknown field behind a relation names the table it was looked up in.
    let error = rejected("province.owner.population");
    assert_eq!(error.kind, ErrorKind::UnknownField);
    assert!(error.message.contains("table `country`"), "{error}");

    // A bare unknown identifier is an unknown scope, too.
    assert_eq!(rejected("stability > 1").kind, ErrorKind::UnknownScope);
}

#[test]
fn fields_of_values_are_rejected() {
    let source = "province.population.x > 1";
    let error = rejected(source);
    assert_eq!(error.kind, ErrorKind::Type);
    assert!(error.message.contains("has no fields"), "{error}");
    assert_eq!(&source[error.span.start..error.span.end], "x");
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
fn error_codes_are_stable() {
    assert_eq!(rejected("1 $ 2").kind.code(), "rules.lex");
    assert_eq!(rejected("1 +").kind.code(), "rules.syntax");
    assert_eq!(rejected("x.y").kind.code(), "rules.unknown_scope");
    assert_eq!(rejected("actor.zzz").kind.code(), "rules.unknown_field");
    assert_eq!(rejected("1 + true").kind.code(), "rules.type");
    assert_eq!(rejected_condition("1").kind.code(), "rules.not_condition");
    assert_eq!(
        rejected(&"1".repeat(MAX_SOURCE_LEN + 1)).kind.code(),
        "rules.limit"
    );
}

#[test]
fn rendered_error_has_caret_under_the_span() {
    let source = "1 + true";
    let rendered = rejected(source).render(source);
    let lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(
        lines[0],
        "error[rules.type]: operator `+` expects Fx, found Bool"
    );
    assert_eq!(lines[1], " --> line 1, column 5");
    assert_eq!(lines[2], "  | 1 + true");
    assert_eq!(lines[3], "  |     ^^^^");
}

#[test]
fn rendered_error_shows_the_offending_line_of_a_multiline_source() {
    let source = "\t1 +\n true + 1";
    let rendered = rejected(source).render(source);
    let lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(lines[1], " --> line 2, column 2");
    assert_eq!(lines[2], "  |  true + 1");
    assert_eq!(lines[3], "  |  ^^^^");
}

#[test]
fn untrusted_input_limits_hold() {
    let long = "1 + ".repeat(300) + "1";
    let error = rejected(&long);
    assert_eq!(error.kind, ErrorKind::Limit);
    assert!(error.message.contains("longer than"));

    let deep = format!("{}1{}", "(".repeat(5_000), ")".repeat(5_000));
    assert_eq!(rejected(&deep).kind, ErrorKind::Limit);
    let at_limit = format!("{}1{}", "(".repeat(MAX_NESTING), ")".repeat(MAX_NESTING));
    assert!(compile(&at_limit, &schema()).is_ok());
    let over = format!(
        "{}1{}",
        "(".repeat(MAX_NESTING + 1),
        ")".repeat(MAX_NESTING + 1)
    );
    assert_eq!(rejected(&over).kind, ErrorKind::Limit);
    let nots = format!("{}true", "not ".repeat(200));
    assert_eq!(rejected(&nots).kind, ErrorKind::Limit);

    // A long chain fits the byte ceiling but not the tree-height ceiling.
    let chain = vec!["1"; 400].join("+");
    assert!(chain.len() <= MAX_SOURCE_LEN);
    assert_eq!(rejected(&chain).kind, ErrorKind::Limit);

    // Paths are capped, too.
    let path = format!("actor{}", ".x".repeat(MAX_PATH_SEGMENTS));
    assert_eq!(rejected(&path).kind, ErrorKind::Limit);
}

#[test]
fn multibyte_source_does_not_panic() {
    for source in ["é", "actor.stabilité > 1", "1 + 😀", &"é".repeat(600)] {
        let error = rejected(source);
        // Positions and rendering must stay on character boundaries.
        let _ = error.position(source);
        let _ = error.render(source);
    }
}

#[test]
fn unknown_functions_and_arities_are_rejected_at_the_call() {
    let source = "frobnicate(1)";
    let error = rejected(source);
    assert_eq!(error.kind, ErrorKind::Syntax);
    assert!(
        error.message.contains("unknown function `frobnicate`"),
        "{error}"
    );
    assert!(
        error.message.contains("available: abs, ceil, clamp"),
        "{error}"
    );
    assert_eq!(&source[error.span.start..error.span.end], "frobnicate");

    // A function name without a call is an ordinary name: here, an unknown scope.
    assert_eq!(rejected("min > 1").kind, ErrorKind::UnknownScope);

    let cases: &[(&str, &str)] = &[
        ("min(1)", "`min` takes 2 arguments, found 1"),
        ("min(1, 2, 3)", "`min` takes 2 arguments, found 3"),
        ("clamp(1, 2)", "`clamp` takes 3 arguments, found 2"),
        ("abs()", "`abs` takes 1 argument, found 0"),
        ("if(true, 1)", "`if` takes 3 arguments, found 2"),
        ("tick(1)", "`tick` takes 0 arguments, found 1"),
    ];
    for (source, message) in cases {
        let error = rejected(source);
        assert_eq!(error.kind, ErrorKind::Syntax, "`{source}`");
        assert!(error.message.contains(message), "`{source}`: {error}");
        // The whole call is underlined.
        assert_eq!(
            (error.span.start, error.span.end),
            (0, source.len()),
            "`{source}`"
        );
    }
}

#[test]
fn call_arguments_are_type_checked_at_the_argument() {
    let source = "min(actor.stability, true)";
    let error = rejected(source);
    assert_eq!(error.kind, ErrorKind::Type);
    assert!(
        error
            .message
            .contains("argument 2 of `min` expects Fx, found Bool"),
        "{error}"
    );
    assert_eq!(&source[error.span.start..error.span.end], "true");

    let source = "sqrt(actor.is_player)";
    assert_eq!(rejected(source).kind, ErrorKind::Type);
    let source = "abs(province.owner)";
    assert_eq!(rejected(source).kind, ErrorKind::Type);

    // `if`: a Bool condition, and two branches of one type.
    let source = "if(actor.rank, 1, 2)";
    let error = rejected(source);
    assert_eq!(error.kind, ErrorKind::Type);
    assert!(
        error.message.contains("the condition of `if` expects Bool"),
        "{error}"
    );
    assert_eq!(&source[error.span.start..error.span.end], "actor.rank");

    let source = "if(true, 1, false)";
    let error = rejected(source);
    assert_eq!(error.kind, ErrorKind::Type);
    assert!(error.message.contains("same type"), "{error}");
    assert_eq!(&source[error.span.start..error.span.end], "false");

    // Errors inside an argument keep their own kind and position.
    let source = "max(1, actor.nope)";
    let error = rejected(source);
    assert_eq!(error.kind, ErrorKind::UnknownField);
    assert_eq!(&source[error.span.start..error.span.end], "nope");

    // A call result is not a row, so there is nothing to read from it.
    assert!(parser::parse("min(1, 2).x").is_err());
}

#[test]
fn a_call_in_condition_position_is_checked_like_any_expression() {
    assert_eq!(
        rejected_condition("min(1, 2)").kind,
        ErrorKind::NotCondition
    );
    assert!(compile_condition("min(1, 2) > 1 and if(true, true, false)", &schema()).is_ok());
    let error = compile_as("if(true, 1, 2)", &schema(), Ty::Bool).unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotCondition);
}

#[test]
fn string_literals_are_event_ids_only() {
    for source in [
        "\"plague\"",
        "min(\"a\", 1)",
        "\"a\" == \"a\"",
        "if(true, \"a\", \"b\")",
    ] {
        let error = rejected(source);
        assert_eq!(error.kind, ErrorKind::Type, "`{source}`");
        assert!(error.message.contains("event id of `had_event`"), "{error}");
    }
    assert_eq!(rejected("\"unterminated").kind, ErrorKind::Lex);
    assert_eq!(rejected("\"line\nbreak\"").kind, ErrorKind::Lex);
    assert_eq!(rejected("\"tab\there\"").kind, ErrorKind::Lex);
    // Quotes may hold any other text, namespaces and punctuation included.
    assert!(compile("had_event(\"base:black death-1\", 3)", &schema()).is_ok());
}

#[test]
fn call_ceilings() {
    // Argument count.
    let wide = format!("max({})", ["1"; MAX_CALL_ARGS + 1].join(", "));
    let error = rejected(&wide);
    assert_eq!(error.kind, ErrorKind::Limit);
    assert!(error.message.contains("at most"), "{error}");
    let at_limit = format!("max({})", ["1"; MAX_CALL_ARGS].join(", "));
    // Valid syntax; the arity of `max` is what rejects it now.
    assert_eq!(rejected(&at_limit).kind, ErrorKind::Syntax);

    // String length.
    let long = format!("had_event(\"{}\", 1)", "x".repeat(MAX_STRING_LEN + 1));
    assert_eq!(rejected(&long).kind, ErrorKind::Limit);
    let exact = format!("had_event(\"{}\", 1)", "x".repeat(MAX_STRING_LEN));
    assert!(compile(&exact, &schema()).is_ok());

    // Nested calls count toward the nesting ceiling.
    let deep = format!(
        "{}1{}",
        "abs(".repeat(MAX_NESTING + 1),
        ")".repeat(MAX_NESTING + 1)
    );
    assert_eq!(rejected(&deep).kind, ErrorKind::Limit);
    let hostile = format!("{}1{}", "abs(".repeat(5_000), ")".repeat(5_000));
    assert_eq!(rejected(&hostile).kind, ErrorKind::Limit);
    let at_nesting = format!("{}1{}", "abs(".repeat(MAX_NESTING), ")".repeat(MAX_NESTING));
    assert!(compile(&at_nesting, &schema()).is_ok());

    // Source length still applies.
    let long_call = format!("min(1, {})", "1 + ".repeat(300) + "1");
    assert_eq!(rejected(&long_call).kind, ErrorKind::Limit);
}

#[test]
fn call_error_codes_are_stable() {
    assert_eq!(rejected("nope(1)").kind.code(), "rules.syntax");
    assert_eq!(rejected("min(true, 1)").kind.code(), "rules.type");
    assert_eq!(
        rejected(&format!("max({})", ["1"; MAX_CALL_ARGS + 1].join(",")))
            .kind
            .code(),
        "rules.limit"
    );
    assert_eq!(rejected("\"x").kind.code(), "rules.lex");
}
