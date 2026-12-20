//! Validation: every problem class has its own stable code and a precise
//! position, and invalid content never yields a `ContentDb`.

mod common;

use common::*;
use parva_content::{Code, Severity};
use serde_json::json;

fn one_file(text: &str) -> parva_content::Vfs {
    mem_vfs(&[("base", &[("pack.jsonc", text)])])
}

const PACK: &str = r#"{
  "definitions": [
    { "kind": "country", "id": "no_name", "data": { "start_treasury": 1 } },
    { "kind": "country", "id": "bad_type", "data": { "name": "B", "start_treasury": "ten" } },
    { "kind": "country", "id": "typo", "data": { "nmae": "T", "start_treasury": 1 } },
    { "kind": "technology", "id": "dangling", "data": { "label": "tech.dangling", "cost": 1, "requires": ["ghost"] } },
    { "kind": "technology", "id": "loop_a", "data": { "label": "tech.a", "cost": 1, "requires": ["loop_b"] } },
    { "kind": "technology", "id": "loop_b", "data": { "label": "tech.b", "cost": 1, "requires": ["loop_a"] } }
  ]
}"#;

#[test]
fn missing_field_wrong_type_missing_reference_and_cycle_are_separate_codes() {
    // Invalid content yields an error, never a database.
    let errors = failure(build(&one_file(PACK)));
    assert_eq!(
        codes(&errors),
        [
            "content.missing_field",
            "content.wrong_type",
            "content.missing_field",
            "content.unknown_field",
            "content.unresolved_ref",
            "content.ref_cycle"
        ]
    );
    let file = "base/pack.jsonc".to_string();
    let place = |needle: &str| {
        let (line, column) = pos(PACK, needle);
        (file.clone(), line, column)
    };

    // The missing field points at the object that lacks it.
    assert_eq!(at(&errors[0]), place(r#"{ "start_treasury": 1 } }"#));
    assert!(errors[0].message.contains("missing required field `name`"));
    // The wrong type points at the value.
    assert_eq!(at(&errors[1]), place("\"ten\""));
    assert!(
        errors[1].message.contains("expected integer, found string"),
        "{}",
        errors[1].message
    );
    // A near-miss key is offered as the likely cause, from both sides.
    assert_eq!(at(&errors[2]), place(r#"{ "nmae""#));
    assert_eq!(
        errors[2].help.as_deref(),
        Some("`nmae` looks like a misspelling of `name`")
    );
    assert_eq!(at(&errors[3]), place("\"nmae\""));
    assert_eq!(errors[3].help.as_deref(), Some("did you mean `name`?"));
    // A dangling reference points at the reference.
    assert_eq!(at(&errors[4]), place("\"ghost\""));
    assert!(errors[4].message.contains("no technology with id `ghost`"));
    // A cycle is reported once, at the reference that closes it.
    let (line, _) = pos(PACK, "\"loop_b\", \"data\"");
    assert_eq!(errors[5].location.as_ref().unwrap().line, line);
    assert!(
        errors[5]
            .message
            .contains("technology/loop_a -> technology/loop_b -> technology/loop_a")
    );
    assert_eq!(errors[5].related.len(), 1);
}

#[test]
fn diagnostics_render_and_serialise() {
    let error = build(&one_file(PACK)).unwrap_err();
    let text = error.to_string();
    assert!(text.starts_with("content has 6 error(s)"));
    assert!(text.contains("base/pack.jsonc:3:"));
    assert!(text.contains("error[content.missing_field]"));
    assert!(text.contains("= help:"));

    let json = error.diagnostics().to_json();
    let first = &json[0];
    assert_eq!(first["code"], json!("content.missing_field"));
    assert_eq!(first["severity"], json!("error"));
    assert_eq!(first["file"], json!("base/pack.jsonc"));
    assert_eq!(first["line"], json!(3));
}

#[test]
fn every_code_is_in_the_catalogue() {
    let catalogue = parva_content::catalogue();
    let known: Vec<&str> = catalogue.iter().map(|(code, _)| *code).collect();
    for code in [
        Code::IO,
        Code::LIMIT,
        Code::PATH,
        Code::SYMLINK,
        Code::ENCODING,
        Code::SYNTAX,
        Code::DUPLICATE_KEY,
        Code::ENVELOPE,
        Code::UNKNOWN_KIND,
        Code::BAD_ID,
        Code::DUPLICATE_ID,
        Code::UNKNOWN_TARGET,
        Code::PATCH,
        Code::CONFLICT,
        Code::MISSING_FIELD,
        Code::WRONG_TYPE,
        Code::UNKNOWN_FIELD,
        Code::INVALID_VALUE,
        Code::UNRESOLVED_REF,
        Code::REF_CYCLE,
        Code::ALIAS_CONFLICT,
        Code::TEXT_KEY,
        Code::EFFECTS,
        Code::CACHE,
        Code::INTERNAL,
    ] {
        assert!(
            known.contains(&code.as_str()),
            "{code} missing from the catalogue"
        );
    }
    assert!(known.contains(&"rules.type"));
}

#[test]
fn a_self_reference_is_a_cycle() {
    let text = file(&[
        r#"    { "kind": "technology", "id": "ouroboros", "data": { "label": "tech.o", "cost": 1, "requires": ["ouroboros"] } }"#,
    ]);
    let errors = failure(build(&one_file(&text)));
    assert_eq!(codes(&errors), ["content.ref_cycle"]);
    assert!(
        errors[0]
            .message
            .contains("technology/ouroboros -> technology/ouroboros")
    );
}

#[test]
fn enum_values_and_tagged_variants_suggest_the_closest_choice() {
    let event = |severity: &str, effect_op: &str| {
        file(&[&format!(
            r#"    {{ "kind": "event", "id": "e", "data": {{ "title": "event.e", "trigger": "true", "weight": "1", "severity": "{severity}", "owner": null, "options": [{{ "label": "event.e.o", "effects": [{{ "op": "{effect_op}", "target": "actor.treasury", "value": "1" }}] }}] }} }}"#
        )])
    };
    let text = event("majr", "add");
    let errors = failure(build(&one_file(&text)));
    assert_eq!(codes(&errors), ["content.invalid_value"]);
    assert_eq!(errors[0].help.as_deref(), Some("did you mean `major`?"));
    assert_eq!(
        at(&errors[0]),
        (
            "base/pack.jsonc".to_string(),
            pos(&text, "\"majr\"").0,
            pos(&text, "\"majr\"").1
        )
    );

    let text = event("minor", "ad");
    let errors = failure(build(&one_file(&text)));
    assert_eq!(codes(&errors), ["content.invalid_value"]);
    assert_eq!(errors[0].help.as_deref(), Some("did you mean `add`?"));
}

#[test]
fn expressions_report_rule_codes_at_the_offending_column() {
    let text = file(&[
        r#"    { "kind": "event", "id": "bad_field", "data": { "title": "event.a", "trigger": "actor.stabilty > 3", "weight": "1", "severity": "minor", "owner": null } }"#,
        r#"    { "kind": "event", "id": "bad_type", "data": { "title": "event.b", "trigger": "actor.treasury + 1", "weight": "1", "severity": "minor", "owner": null } }"#,
        r#"    { "kind": "event", "id": "bad_syntax", "data": { "title": "event.c", "trigger": "actor.stability >", "weight": "1", "severity": "minor", "owner": null } }"#,
    ]);
    let errors = failure(build(&one_file(&text)));
    assert_eq!(
        codes(&errors),
        ["rules.unknown_field", "rules.not_condition", "rules.syntax"]
    );
    for error in &errors {
        assert_eq!(error.severity, Severity::Error);
    }
    // The column lands inside the expression string, on the offending part.
    let (line, column) = pos(&text, "stabilty");
    let (error_line, error_column) = (
        errors[0].location.as_ref().unwrap().line,
        errors[0].location.as_ref().unwrap().column,
    );
    assert_eq!(error_line, line);
    assert!(
        error_column >= column - "actor.".len() as u32 && error_column <= column + 8,
        "{error_column} vs {column}"
    );
    assert!(
        errors[0]
            .help
            .as_deref()
            .unwrap()
            .contains("actor.stabilty > 3")
    );
}

#[test]
fn effect_errors_point_into_the_list() {
    let text = file(&[
        r#"    { "kind": "technology", "id": "t", "data": { "label": "tech.t", "cost": 1, "effects": [
      { "op": "add", "target": "actor.treasury", "value": "1" },
      { "op": "set", "target": "actor.nowhere", "value": "1" }
    ] } }"#,
    ]);
    let errors = failure(build(&one_file(&text)));
    assert_eq!(codes(&errors), ["rules.unknown_field"]);
    let location = errors[0].location.as_ref().unwrap();
    assert_eq!(location.line, pos(&text, "actor.nowhere").0);
    assert!(location.column >= pos(&text, "\"actor.nowhere\"").1);
}

#[test]
fn text_keys_and_aliases_are_checked() {
    let text = file(&[
        r#"    { "kind": "technology", "id": "a", "aliases": ["b"], "data": { "label": "Not A Key", "cost": 1 } }"#,
        r#"    { "kind": "technology", "id": "b", "data": { "label": "tech.b", "cost": 1 } }"#,
    ]);
    let errors = failure(build(&one_file(&text)));
    assert_eq!(
        codes(&errors),
        ["content.alias_conflict", "content.text_key"]
    );
    assert_eq!(at(&errors[0]).1, 3);
}

#[test]
fn syntax_duplicate_keys_and_encoding_errors_have_positions() {
    let broken = "{\n  \"definitions\": [\n    { \"kind\": \"country\" \"id\": \"x\" }\n  ]\n}";
    let errors = failure(build(&one_file(broken)));
    assert_eq!(codes(&errors), ["content.syntax"]);
    assert_eq!(at(&errors[0]).1, 3);

    let duplicate = "{\n  \"definitions\": [],\n  \"definitions\": []\n}";
    let errors = failure(build(&one_file(duplicate)));
    assert_eq!(codes(&errors), ["content.duplicate_key"]);
    assert_eq!(at(&errors[0]), ("base/pack.jsonc".to_string(), 3, 3));

    let empty = "// nothing here\n";
    assert_eq!(codes(&failure(build(&one_file(empty)))), ["content.syntax"]);

    let mut source = parva_content::MemorySource::new();
    source
        .insert_file("bad.jsonc", vec![0xff, 0xfe, 0x00])
        .unwrap();
    let mut vfs = parva_content::Vfs::new();
    vfs.add_layer("base", source).unwrap();
    assert_eq!(codes(&failure(build(&vfs))), ["content.encoding"]);
}

#[test]
fn top_level_shape_errors() {
    let errors = failure(build(&one_file("[]")));
    assert_eq!(codes(&errors), ["content.envelope"]);
    let errors = failure(build(&one_file(r#"{ "definitons": [] }"#)));
    assert_eq!(codes(&errors), ["content.envelope", "content.envelope"]);
}

#[test]
fn valid_content_builds_resolves_and_compiles() {
    let vfs = disk_vfs(&[("base", "base")]);
    let build = build(&vfs).unwrap();
    let db = build.db;

    // Typed access.
    let famine = db.kind("event").unwrap().by_id("famine").unwrap();
    let event: EventDef = famine.parse().unwrap();
    assert_eq!(event.title.as_str(), "event.famine.title");
    assert_eq!(event.options.len(), 2);

    // Alias `sylvania_old` resolved to the country's dense index.
    let owner = famine.reference("/owner").unwrap();
    assert_eq!(db.definition(owner).unwrap().id(), "sylvania");
    assert_eq!(db.resolve("country", "sylvania_old"), Some(owner));
    assert_eq!(db.resolve("country", "sylvania"), Some(owner));

    // Expressions and effects compiled, with their read and write sets.
    let trigger = famine.expr("/trigger").unwrap();
    let reads: Vec<String> = trigger.read_names();
    assert!(
        reads.contains(&"country.stability".to_string()),
        "{reads:?}"
    );
    let effects = famine.effects("/options/0/effects").unwrap();
    assert_eq!(effects.write_set().len(), 2);
    assert!(famine.expr("/weight").is_some());
    assert!(famine.expr("/nothing").is_none());

    // Technology effects and prerequisite references.
    let irrigation = db.kind("technology").unwrap().by_id("irrigation").unwrap();
    assert_eq!(irrigation.reference("/requires/0").unwrap().index, 0);
    assert!(irrigation.effects("/effects").is_some());

    // Text keys are collected, sorted.
    assert!(db.text_keys().windows(2).all(|pair| pair[0] < pair[1]));
    let keys: Vec<&str> = db.text_keys().iter().map(|key| key.key.as_str()).collect();
    assert!(keys.contains(&"event.famine.import"));
    assert!(keys.contains(&"tech.agriculture"));
}

#[test]
fn content_database_is_shareable_across_threads() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<parva_content::ContentDb>();
    assert_send_sync::<parva_content::ContentCompiler>();
}

#[test]
fn exported_schema_checks_whole_content_files() {
    let compiler = compiler();
    let schema = compiler.kinds().export();
    let validator = jsonschema::validator_for(&schema).unwrap();

    let good: serde_json::Value = serde_json::from_str(&file(&[
        r#"    { "kind": "country", "id": "a", "data": { "name": "A", "start_treasury": 1 } }"#,
        r#"    { "op": "patch", "kind": "country", "id": "a", "patch": { "name": "B" } }"#,
        r#"    { "op": "remove", "kind": "technology", "id": "x" }"#,
    ]))
    .unwrap();
    assert!(
        validator.is_valid(&good),
        "{:?}",
        validator
            .iter_errors(&good)
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
    );

    let bad: serde_json::Value = serde_json::from_str(&file(&[
        r#"    { "kind": "country", "id": "a", "data": { "name": "A" } }"#,
    ]))
    .unwrap();
    assert!(!validator.is_valid(&bad));
    let bad_kind: serde_json::Value = serde_json::from_str(&file(&[
        r#"    { "kind": "castle", "id": "a", "data": {} }"#,
    ]))
    .unwrap();
    assert!(!validator.is_valid(&bad_kind));

    // Each kind schema is also available on its own, with the annotations.
    let event = compiler.kinds().schema_of("event").unwrap();
    let text = event.to_string();
    for keyword in [
        "x-parva-ref",
        "x-parva-expr",
        "x-parva-effects",
        "x-parva-text-key",
    ] {
        assert!(text.contains(keyword), "{keyword}");
    }
    let tech = compiler
        .kinds()
        .schema_of("technology")
        .unwrap()
        .to_string();
    assert!(tech.contains("x-parva-acyclic"));
}

#[test]
fn registering_kinds_is_checked() {
    use parva_content::{KindRegistry, SchemaError};
    assert!(matches!(
        KindRegistry::new().register::<CountryDef>("Country"),
        Err(SchemaError::InvalidName(_))
    ));
    assert!(matches!(
        KindRegistry::new()
            .register::<CountryDef>("a")
            .unwrap()
            .register::<CountryDef>("a"),
        Err(SchemaError::DuplicateKind(_))
    ));
    // `event` refers to `country`; a registry without it cannot compile.
    let partial = KindRegistry::new().register::<EventDef>("event").unwrap();
    assert!(matches!(
        parva_content::ContentCompiler::new(partial, rules_schema()),
        Err(SchemaError::UnknownRefKind { .. })
    ));
}

#[test]
fn too_many_diagnostics_are_capped_but_still_fail_the_build() {
    let definitions: Vec<String> = (0..30)
        .map(|index| format!(r#"    {{ "kind": "country", "id": "c{index}", "data": {{}} }}"#))
        .collect();
    let refs: Vec<&str> = definitions.iter().map(String::as_str).collect();
    let text = file(&refs);
    let limits = parva_content::Limits {
        max_diagnostics: 10,
        ..Default::default()
    };
    let mut vfs = parva_content::Vfs::with_limits(limits);
    let mut source = parva_content::MemorySource::new();
    source.insert_file("p.jsonc", text.into_bytes()).unwrap();
    vfs.add_layer("base", source).unwrap();
    let error = build(&vfs).unwrap_err();
    assert_eq!(error.diagnostics().len(), 10);
    assert_eq!(error.diagnostics().error_count(), 60);
    assert_eq!(error.diagnostics().dropped(), 50);
}

#[test]
fn longer_cycles_are_reported_once_and_diamonds_are_fine() {
    let tech = |id: &str, requires: &[&str]| {
        let list: Vec<String> = requires.iter().map(|r| format!("\"{r}\"")).collect();
        format!(
            r#"    {{ "kind": "technology", "id": "{id}", "data": {{ "label": "tech.{id}", "cost": 1, "requires": [{}] }} }}"#,
            list.join(", ")
        )
    };
    // a -> b -> c -> a is a cycle.
    let text = file(&[&tech("a", &["b"]), &tech("b", &["c"]), &tech("c", &["a"])]);
    let errors = failure(build(&one_file(&text)));
    assert_eq!(codes(&errors), ["content.ref_cycle"]);
    assert!(
        errors[0]
            .message
            .contains("technology/a -> technology/b -> technology/c -> technology/a")
    );
    assert_eq!(errors[0].related.len(), 2);

    // A diamond shares a prerequisite without looping.
    let text = file(&[
        &tech("root", &[]),
        &tech("left", &["root"]),
        &tech("right", &["root"]),
        &tech("top", &["left", "right"]),
    ]);
    assert!(build(&one_file(&text)).is_ok());
}
