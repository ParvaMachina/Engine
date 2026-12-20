//! Type checking against reflection metadata: names, types, conditions and the
//! positions errors point at.

mod common;

use common::schema;
use parva_rules::{
    ErrorKind, MAX_NESTING, MAX_PATH_SEGMENTS, MAX_SOURCE_LEN, Schema, SchemaError, Ty, compile,
    compile_as, compile_condition, parser,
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
