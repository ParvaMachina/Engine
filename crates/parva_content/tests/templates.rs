//! Content templates: `op: "template"` and `"extends"`.

mod common;

use common::*;
use parva_content::DefRef;
use serde_json::{Value, json};

fn template(id: &str, extends: Option<&str>, data: &str) -> String {
    let extends = extends
        .map(|name| format!(r#", "extends": "{name}""#))
        .unwrap_or_default();
    format!(
        r#"    {{ "op": "template", "kind": "country", "id": "{id}"{extends}, "data": {data} }}"#
    )
}

fn country(id: &str, extends: Option<&str>, data: Option<&str>) -> String {
    let extends = extends
        .map(|name| format!(r#", "extends": "{name}""#))
        .unwrap_or_default();
    let data = data
        .map(|data| format!(r#", "data": {data}"#))
        .unwrap_or_default();
    format!(r#"    {{ "kind": "country", "id": "{id}"{extends}{data} }}"#)
}

fn data_of(db: &parva_content::ContentDb, id: &str) -> Value {
    db.kind("country")
        .unwrap()
        .by_id(id)
        .unwrap()
        .data()
        .clone()
}

fn single(text: &str) -> parva_content::Vfs {
    mem_vfs(&[("base", &[("c.jsonc", text)])])
}

#[test]
fn a_definition_takes_its_data_from_a_template_and_overrides_it() {
    let text = file(&[
        &template(
            "coastal",
            None,
            r#"{ "name": "Coastal", "start_treasury": 100, "tags": ["coastal"] }"#,
        ),
        &country(
            "freedonia",
            Some("coastal"),
            Some(r#"{ "name": "Freedonia", "tags": { "$append": ["fortified"] } }"#),
        ),
    ]);
    let build = build(&single(&text)).unwrap();
    assert_eq!(
        data_of(&build.db, "freedonia"),
        json!({ "name": "Freedonia", "start_treasury": 100, "tags": ["coastal", "fortified"] })
    );
    // The template is not a definition.
    let countries = build.db.kind("country").unwrap();
    assert_eq!(countries.len(), 1);
    assert!(countries.by_id("coastal").is_none());
}

#[test]
fn a_derived_definition_equals_the_same_one_written_out() {
    let derived = file(&[
        &template(
            "t",
            None,
            r#"{ "name": "T", "start_treasury": 3, "tags": ["x"] }"#,
        ),
        &country("a", Some("t"), Some(r#"{ "start_treasury": 8 }"#)),
    ]);
    let written = file(&[&country(
        "a",
        None,
        Some(r#"{ "name": "T", "start_treasury": 8, "tags": ["x"] }"#),
    )]);
    assert_eq!(
        build(&single(&derived)).unwrap().db.fingerprint(),
        build(&single(&written)).unwrap().db.fingerprint()
    );
}

#[test]
fn data_may_be_left_out_when_the_template_is_complete() {
    let text = file(&[
        &template("t", None, r#"{ "name": "T", "start_treasury": 3 }"#),
        &country("a", Some("t"), None),
        &country("b", Some("t"), Some("{}")),
    ]);
    let db = build(&single(&text)).unwrap().db;
    assert_eq!(
        data_of(&db, "a"),
        json!({ "name": "T", "start_treasury": 3 })
    );
    assert_eq!(data_of(&db, "a"), data_of(&db, "b"));
}

#[test]
fn templates_chain_and_the_nearest_wins() {
    let text = file(&[
        &template(
            "root",
            None,
            r#"{ "name": "Root", "start_treasury": 1, "tags": ["r"] }"#,
        ),
        &template(
            "middle",
            Some("root"),
            r#"{ "start_treasury": 2, "tags": { "$append": ["m"] } }"#,
        ),
        &template("leaf", Some("middle"), r#"{ "name": "Leaf" }"#),
        &country(
            "a",
            Some("leaf"),
            Some(r#"{ "tags": { "$append": ["a"] } }"#),
        ),
    ]);
    let db = build(&single(&text)).unwrap().db;
    assert_eq!(
        data_of(&db, "a"),
        json!({ "name": "Leaf", "start_treasury": 2, "tags": ["r", "m", "a"] })
    );
}

#[test]
fn null_removes_a_key_the_template_set() {
    let text = file(&[
        &template(
            "t",
            None,
            r#"{ "name": "T", "start_treasury": 3, "tags": ["x"] }"#,
        ),
        &country("a", Some("t"), Some(r#"{ "tags": null }"#)),
    ]);
    let db = build(&single(&text)).unwrap().db;
    assert_eq!(
        data_of(&db, "a"),
        json!({ "name": "T", "start_treasury": 3 })
    );
}

#[test]
fn a_template_may_come_after_its_users_and_from_another_layer() {
    let base_text = file(&[&template(
        "t",
        None,
        r#"{ "name": "T", "start_treasury": 3 }"#,
    )]);
    let mod_text = file(&[&country("late", Some("t"), None)]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base_text)]),
        ("mod_a", &[("c.jsonc", &mod_text)]),
    ]);
    assert_eq!(
        data_of(&build(&vfs).unwrap().db, "late"),
        json!({ "name": "T", "start_treasury": 3 })
    );
    // Defined after the definition that extends it, in the same file.
    let reversed = file(&[
        &country("early", Some("t"), None),
        &template("t", None, r#"{ "name": "T", "start_treasury": 3 }"#),
    ]);
    assert!(build(&single(&reversed)).is_ok());
}

#[test]
fn replace_can_extend_a_template() {
    let text = file(&[
        &template("t", None, r#"{ "name": "T", "start_treasury": 3 }"#),
        &country("a", None, Some(r#"{ "name": "A", "start_treasury": 1 }"#)),
    ]);
    let swap = file(&[
        r#"    { "op": "replace", "kind": "country", "id": "a", "extends": "t", "data": { "start_treasury": 50 } }"#,
    ]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &text)]),
        ("mod_a", &[("c.jsonc", &swap)]),
    ]);
    assert_eq!(
        data_of(&build(&vfs).unwrap().db, "a"),
        json!({ "name": "T", "start_treasury": 50 })
    );
}

#[test]
fn a_patch_applies_to_the_derived_data() {
    let text = file(&[
        &template("t", None, r#"{ "name": "T", "start_treasury": 3 }"#),
        &country("a", Some("t"), None),
    ]);
    let patch = file(&[
        r#"    { "op": "patch", "kind": "country", "id": "a", "patch": { "start_treasury": 4 } }"#,
    ]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &text)]),
        ("mod_a", &[("c.jsonc", &patch)]),
    ]);
    assert_eq!(
        data_of(&build(&vfs).unwrap().db, "a"),
        json!({ "name": "T", "start_treasury": 4 })
    );
}

#[test]
fn a_template_cycle_is_an_error_with_every_extends_located() {
    let text = file(&[
        &template("a", Some("b"), "{}"),
        &template("b", Some("c"), "{}"),
        &template("c", Some("a"), "{}"),
        &country(
            "user",
            Some("a"),
            Some(r#"{ "name": "U", "start_treasury": 1 }"#),
        ),
    ]);
    let errors = failure(build(&single(&text)));
    // One cycle, reported once; the definition that extends it adds no noise.
    assert_eq!(codes(&errors), ["content.template_cycle"]);
    assert!(
        errors[0].message.contains("a -> b -> c -> a"),
        "{}",
        errors[0]
    );
    let (file_name, line, column) = at(&errors[0]);
    assert_eq!(file_name, "base/c.jsonc");
    // The closing `extends` is the one of `c`.
    assert_eq!((line, column), pos(&text, "\"a\", \"data\": {} }"));
    assert_eq!(errors[0].related.len(), 3);
}

#[test]
fn a_template_extending_itself_is_a_cycle() {
    let text = file(&[&template("a", Some("a"), "{}")]);
    let errors = failure(build(&single(&text)));
    assert_eq!(codes(&errors), ["content.template_cycle"]);
}

#[test]
fn chains_are_limited_in_depth() {
    let chain = |depth: usize| {
        let mut parts = vec![template(
            "t1",
            None,
            r#"{ "name": "T", "start_treasury": 1 }"#,
        )];
        for level in 2..=depth {
            parts.push(template(
                &format!("t{level}"),
                Some(&format!("t{}", level - 1)),
                "{}",
            ));
        }
        parts.push(country("a", Some(&format!("t{depth}")), None));
        file(&parts.iter().map(String::as_str).collect::<Vec<_>>())
    };
    // Eight templates are the ceiling.
    assert!(build(&single(&chain(8))).is_ok());
    let text = chain(10);
    let errors = failure(build(&single(&text)));
    // Reported where the chain first gets too deep; what extends it is not repeated.
    assert_eq!(codes(&errors), ["content.template"]);
    assert!(errors[0].message.contains("t9"), "{}", errors[0]);
    assert_eq!(
        at(&errors[0]).1,
        pos(&text, "\"t8\", \"data\": {} }").0,
        "the line of t9"
    );
}

#[test]
fn an_unknown_template_is_reported_with_a_suggestion() {
    let text = file(&[
        &template("coastal", None, r#"{ "name": "T", "start_treasury": 1 }"#),
        &country("a", Some("coastl"), None),
        &template("child", Some("nothing_like_it"), "{}"),
    ]);
    let errors = failure(build(&single(&text)));
    assert_eq!(codes(&errors), ["content.template", "content.template"]);
    let user = errors
        .iter()
        .find(|error| error.message.contains("`country/a`"))
        .unwrap();
    assert_eq!(user.help.as_deref(), Some("did you mean `coastal`?"));
    assert_eq!(
        at(user),
        (
            "base/c.jsonc".to_string(),
            pos(&text, "\"coastl\"").0,
            pos(&text, "\"coastl\"").1
        )
    );
}

#[test]
fn a_template_is_of_one_kind() {
    let text = file(&[
        r#"    { "op": "template", "kind": "technology", "id": "t", "data": { "label": "tech.t", "cost": 1 } }"#,
        &country(
            "a",
            Some("t"),
            Some(r#"{ "name": "A", "start_treasury": 1 }"#),
        ),
    ]);
    let errors = failure(build(&single(&text)));
    assert_eq!(codes(&errors), ["content.template"]);
}

#[test]
fn a_duplicate_template_is_a_duplicate_id() {
    let text = file(&[&template("t", None, "{}"), &template("t", None, "{}")]);
    let errors = failure(build(&single(&text)));
    assert_eq!(codes(&errors), ["content.duplicate_id"]);
    assert_eq!(errors[0].related.len(), 1);
}

#[test]
fn errors_in_derived_data_point_into_the_template() {
    let text = file(&[
        &template("t", None, r#"{ "name": 5, "start_treasury": 1 }"#),
        &country("a", Some("t"), None),
    ]);
    let errors = failure(build(&single(&text)));
    assert_eq!(codes(&errors), ["content.wrong_type"]);
    // The wrong value is in the template's data, and that is where it is shown.
    assert_eq!(
        at(&errors[0]),
        (
            "base/c.jsonc".to_string(),
            pos(&text, "5").0,
            pos(&text, "5").1
        )
    );
    // The message says which template the definition came from, and where.
    assert!(
        errors[0].message.contains("extends template `t`"),
        "{}",
        errors[0]
    );
    let template_at = pos(&text, "\"t\", \"data\": { \"name\": 5");
    assert!(
        errors[0]
            .message
            .contains(&format!("base/c.jsonc:{}:{}", template_at.0, template_at.1)),
        "{}",
        errors[0]
    );
}

#[test]
fn a_directive_cannot_stand_at_the_top_of_data_over_a_template() {
    let text = file(&[
        &template("t", None, r#"{ "name": "T", "start_treasury": 1 }"#),
        &country("a", Some("t"), Some(r#"{ "$set": { "name": "A" } }"#)),
    ]);
    let errors = failure(build(&single(&text)));
    assert_eq!(codes(&errors), ["content.patch"]);
}

#[test]
fn a_directive_on_a_missing_field_is_an_error() {
    let text = file(&[
        &template("t", None, r#"{ "name": "T", "start_treasury": 1 }"#),
        &country("a", Some("t"), Some(r#"{ "tags": { "$append": ["x"] } }"#)),
    ]);
    let errors = failure(build(&single(&text)));
    assert_eq!(codes(&errors), ["content.patch"]);
}

#[test]
fn extends_is_not_a_key_of_patch_or_remove() {
    let text = file(&[
        &template("t", None, "{}"),
        r#"    { "op": "patch", "kind": "country", "id": "a", "extends": "t", "patch": {} }"#,
    ]);
    let errors = failure(build(&single(&text)));
    assert!(codes(&errors).contains(&"content.envelope"));
}

#[test]
fn namespaced_templates_resolve_like_other_ids() {
    let manifest = "{ \"namespace\": \"alpha\" }";
    let mod_text = file(&[
        &template("t", None, r#"{ "name": "T", "start_treasury": 1 }"#),
        &country("a", Some("t"), None),
    ]);
    let other = file(&[&country("b", Some("alpha:t"), None)]);
    let vfs = mem_vfs(&[
        (
            "mod_a",
            &[("layer.jsonc", manifest), ("c.jsonc", &mod_text)],
        ),
        ("fixes", &[("c.jsonc", &other)]),
    ]);
    let db = build(&vfs).unwrap().db;
    assert_eq!(
        data_of(&db, "alpha:a"),
        json!({ "name": "T", "start_treasury": 1 })
    );
    assert_eq!(data_of(&db, "b"), data_of(&db, "alpha:a"));
    // A bare name from outside the namespace does not find it.
    let bare = file(&[&country("c", Some("t"), None)]);
    let vfs = mem_vfs(&[
        (
            "mod_a",
            &[("layer.jsonc", manifest), ("c.jsonc", &mod_text)],
        ),
        ("fixes", &[("c.jsonc", &bare)]),
    ]);
    assert_eq!(codes(&failure(build(&vfs))), ["content.template"]);
}

#[test]
fn derived_definitions_resolve_references_and_compile_programs() {
    let text = file(&[
        r#"    { "kind": "technology", "id": "base_tech", "data": { "label": "tech.base", "cost": 1 } }"#,
        r#"    { "op": "template", "kind": "technology", "id": "t", "data": { "label": "tech.t", "cost": 2, "requires": ["base_tech"], "effects": [{ "op": "add", "target": "actor.treasury", "value": "5" }] } }"#,
        r#"    { "kind": "technology", "id": "child", "extends": "t", "data": { "cost": 9 } }"#,
    ]);
    let db = build(&single(&text)).unwrap().db;
    let child = db.kind("technology").unwrap().by_id("child").unwrap();
    assert_eq!(child.data()["cost"], json!(9));
    let target: DefRef = child.reference("/requires/0").unwrap();
    assert_eq!(db.definition(target).unwrap().id(), "base_tech");
    assert!(child.effects("/effects").is_some());
}

#[test]
fn templates_work_through_the_build_cache() {
    let text = file(&[
        &template("t", None, r#"{ "name": "T", "start_treasury": 3 }"#),
        &country("a", Some("t"), None),
    ]);
    let vfs = single(&text);
    let store = parva_content::MemoryStore::new();
    let compiler = compiler();
    let first = compiler.build_cached(&vfs, &store).unwrap();
    let second = compiler.build_cached(&vfs, &store).unwrap();
    assert!(second.from_cache);
    assert_eq!(first.db.fingerprint(), second.db.fingerprint());
    assert_eq!(
        data_of(&second.db, "a"),
        json!({ "name": "T", "start_treasury": 3 })
    );
}

#[test]
fn copying_a_template_into_many_definitions_is_bounded() {
    let mut parts = vec![template(
        "big",
        None,
        r#"{ "name": "T", "start_treasury": 1, "tags": ["a", "b", "c", "d", "e", "f", "g", "h"] }"#,
    )];
    let users: Vec<String> = (0..50)
        .map(|index| country(&format!("c{index}"), Some("big"), None))
        .collect();
    parts.extend(users);
    let text = file(&parts.iter().map(String::as_str).collect::<Vec<_>>());
    let mut vfs = parva_content::Vfs::with_limits(parva_content::Limits {
        max_patch_work: 2_000,
        ..parva_content::Limits::default()
    });
    let mut source = parva_content::MemorySource::new();
    source.insert_file("c.jsonc", text.into_bytes()).unwrap();
    vfs.add_layer("base", source).unwrap();
    let errors = failure(build(&vfs));
    assert_eq!(errors[0].code.as_str(), "content.limit");
    assert!(
        errors[0].message.contains("over its template"),
        "{}",
        errors[0]
    );
}

/// Small templates with long strings, long chains and many definitions: the
/// attack is memory, not node count.
fn hostile_vfs(templates: &str, users: usize, extends: &str) -> (parva_content::Vfs, Vec<String>) {
    let definitions: Vec<String> = (0..users)
        .map(|index| country(&format!("c{index}"), Some(extends), None))
        .collect();
    let refs: Vec<&str> = definitions.iter().map(String::as_str).collect();
    let users_file = file(&refs);
    let vfs = mem_vfs(&[(
        "base",
        &[
            ("a_templates.jsonc", templates),
            ("b_users.jsonc", &users_file),
        ],
    )]);
    (vfs, definitions)
}

fn assert_refused_for_memory(errors: &[parva_content::Diagnostic]) {
    assert!(!errors.is_empty());
    assert!(
        errors
            .iter()
            .all(|error| error.code.as_str() == "content.limit"),
        "{errors:?}"
    );
    assert!(
        errors[0]
            .message
            .contains("more memory than the limit allows"),
        "{}",
        errors[0]
    );
    assert!(
        errors[0]
            .help
            .as_deref()
            .unwrap()
            .contains("max_derived_bytes")
    );
}

#[test]
fn one_long_string_copied_into_many_definitions_is_refused() {
    // A 3 MiB string in one template; a few dozen definitions would already
    // take far more than the default ceiling (64 MiB) if copied.
    let long = "x".repeat(3 * 1024 * 1024);
    let templates = file(&[&template(
        "big",
        None,
        &format!(r#"{{ "name": "{long}", "start_treasury": 1 }}"#),
    )]);
    let (vfs, _) = hostile_vfs(&templates, 40, "big");
    let errors = failure(build(&vfs));
    assert_refused_for_memory(&errors);
    // Definitions up to the ceiling are derived; the rest are refused.
    assert!(errors.len() < 40);
}

#[test]
fn a_deep_chain_of_long_strings_is_charged_for_the_whole_chain() {
    // Eight templates, each overriding `name` with a 400 KB string: every
    // definition's data is small, but merging copies the whole chain.
    let templates: Vec<String> = (1..=8)
        .map(|level| {
            let parent = (level > 1).then(|| format!("t{}", level - 1));
            template(
                &format!("t{level}"),
                parent.as_deref(),
                &format!(
                    r#"{{ "name": "{}", "start_treasury": {level} }}"#,
                    "y".repeat(400 * 1024)
                ),
            )
        })
        .collect();
    let refs: Vec<&str> = templates.iter().map(String::as_str).collect();
    let (vfs, _) = hostile_vfs(&file(&refs), 300, "t8");
    let errors = failure(build(&vfs));
    assert_refused_for_memory(&errors);
}

#[test]
fn the_ceiling_can_be_set_and_content_under_it_builds() {
    let templates = file(&[&template(
        "t",
        None,
        &format!(
            r#"{{ "name": "{}", "start_treasury": 1 }}"#,
            "z".repeat(1000)
        ),
    )]);
    let build_with = |max_derived_bytes: u64| {
        let limits = parva_content::Limits {
            max_derived_bytes,
            ..parva_content::Limits::default()
        };
        let mut limited = parva_content::Vfs::with_limits(limits);
        let mut source = parva_content::MemorySource::new();
        let users: Vec<String> = (0..10)
            .map(|index| country(&format!("c{index}"), Some("t"), None))
            .collect();
        let refs: Vec<&str> = users.iter().map(String::as_str).collect();
        source
            .insert_file("a.jsonc", templates.clone().into_bytes())
            .unwrap();
        source
            .insert_file("b.jsonc", file(&refs).into_bytes())
            .unwrap();
        limited.add_layer("base", source).unwrap();
        build(&limited)
    };
    // Ten definitions of about 1 KB each fit in 64 KB, not in 4 KB.
    assert!(build_with(64 * 1024).is_ok());
    assert_refused_for_memory(&failure(build_with(4 * 1024)));
}

#[test]
fn a_bundle_carrying_the_attack_is_refused_when_it_is_built() {
    let long = "x".repeat(3 * 1024 * 1024);
    let templates = file(&[&template(
        "big",
        None,
        &format!(r#"{{ "name": "{long}", "start_treasury": 1 }}"#),
    )]);
    let (vfs, _) = hostile_vfs(&templates, 40, "big");
    // It passes the bundle's own limits (that is what makes it dangerous)...
    let bytes = parva_content::ContentBundle::from_vfs(&vfs)
        .unwrap()
        .encode();
    let limits = parva_content::Limits::default();
    let bundle = parva_content::ContentBundle::decode(&bytes, &limits).unwrap();
    // ...and is stopped by the build.
    let error = compiler().build_bundle(&bundle, &limits).unwrap_err();
    let errors: Vec<_> = error.diagnostics().errors().cloned().collect();
    assert_refused_for_memory(&errors);
}
