//! Layer namespaces: `layer.jsonc`, qualified ids, resolution.

mod common;

use common::*;
use parva_content::{Code, ConflictReason};
use serde_json::json;

fn tech(id: &str, requires: &str) -> String {
    format!(
        r#"    {{ "kind": "technology", "id": "{id}", "data": {{ "label": "tech.{id}", "cost": 1, "requires": {requires} }} }}"#
    )
}

fn country(id: &str, name: &str) -> String {
    format!(
        r#"    {{ "kind": "country", "id": "{id}", "data": {{ "name": "{name}", "start_treasury": 1 }} }}"#
    )
}

fn manifest(namespace: &str) -> String {
    format!("{{ \"namespace\": \"{namespace}\" }}\n")
}

fn base() -> String {
    file(&[
        &tech("agriculture", "[]"),
        &country("freedonia", "Freedonia"),
    ])
}

#[test]
fn a_layer_with_a_namespace_adds_qualified_ids() {
    let content = file(&[&tech("printing", r#"["agriculture"]"#)]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "test_mod",
            &[
                ("layer.jsonc", &manifest("test_mod")),
                ("t.jsonc", &content),
            ],
        ),
    ]);
    let build = build(&vfs).unwrap();
    let techs = build.db.kind("technology").unwrap();

    let printing = techs.by_id("test_mod:printing").unwrap();
    assert_eq!(printing.namespace(), Some("test_mod"));
    assert_eq!(printing.local_id(), "printing");
    assert!(
        techs.by_id("printing").is_none(),
        "the bare id is not defined"
    );
    assert_eq!(techs.by_id("agriculture").unwrap().namespace(), None);
    assert_eq!(build.db.namespaces(), ["test_mod"]);

    // The bare reference of a mod definition falls back to the base.
    let target = printing.reference("/requires/0").unwrap();
    assert_eq!(build.db.definition(target).unwrap().id(), "agriculture");
}

#[test]
fn content_without_manifests_keeps_its_fingerprint() {
    let plain = mem_vfs(&[("base", &[("t.jsonc", &base())])]);
    // A manifest that declares nothing and a layer with no definitions change
    // nothing about the merged content.
    let with_empty_mod = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "empty",
            &[("layer.jsonc", &manifest("quiet")), ("t.jsonc", &file(&[]))],
        ),
    ]);
    assert_eq!(
        build(&plain).unwrap().db.fingerprint(),
        build(&with_empty_mod).unwrap().db.fingerprint()
    );
}

#[test]
fn two_mods_can_use_the_same_local_id() {
    let content = |name: &str| file(&[&country("realm", name)]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "mod_a",
            &[
                ("layer.jsonc", &manifest("alpha")),
                ("c.jsonc", &content("A")),
            ],
        ),
        (
            "mod_b",
            &[
                ("layer.jsonc", &manifest("beta")),
                ("c.jsonc", &content("B")),
            ],
        ),
    ]);
    let db = build(&vfs).unwrap().db;
    let countries = db.kind("country").unwrap();
    assert_eq!(
        countries.by_id("alpha:realm").unwrap().data()["name"],
        json!("A")
    );
    assert_eq!(
        countries.by_id("beta:realm").unwrap().data()["name"],
        json!("B")
    );
    assert_eq!(db.namespaces(), ["alpha", "beta"]);
}

#[test]
fn a_qualified_id_added_twice_is_a_duplicate_id() {
    let content = file(&[&country("realm", "A"), &country("realm", "B")]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "mod_a",
            &[("layer.jsonc", &manifest("alpha")), ("c.jsonc", &content)],
        ),
    ]);
    let errors = failure(build(&vfs));
    assert_eq!(codes(&errors), ["content.duplicate_id"]);
    assert!(
        errors[0].message.contains("country/alpha:realm"),
        "{}",
        errors[0]
    );
    let (file_name, line, column) = at(&errors[0]);
    assert_eq!(file_name, "mod_a/c.jsonc");
    assert_eq!(
        (line, column),
        pos(&content, "\"realm\", \"data\": { \"name\": \"B\"")
    );
    assert_eq!(errors[0].related.len(), 1, "the first definition is named");
}

#[test]
fn two_layers_claiming_one_namespace_are_an_error_with_a_position() {
    let first = manifest("shared");
    let second = format!("// the second claim\n{}", manifest("shared"));
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        ("mod_a", &[("layer.jsonc", &first)]),
        ("mod_b", &[("layer.jsonc", &second)]),
    ]);
    let errors = failure(build(&vfs));
    assert_eq!(codes(&errors), ["content.namespace_conflict"]);
    let (file_name, line, column) = at(&errors[0]);
    assert_eq!(file_name, "mod_b/layer.jsonc");
    assert_eq!((line, column), pos(&second, "\"shared\""));
    assert_eq!(errors[0].related[0].location.file, "mod_a/layer.jsonc");
    assert_eq!(
        (
            errors[0].related[0].location.line,
            errors[0].related[0].location.column
        ),
        pos(&first, "\"shared\"")
    );
}

#[test]
fn a_layer_cannot_define_ids_outside_its_namespace() {
    let content = file(&[&country("other:realm", "A")]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "mod_a",
            &[("layer.jsonc", &manifest("alpha")), ("c.jsonc", &content)],
        ),
    ]);
    let errors = failure(build(&vfs));
    assert_eq!(codes(&errors), ["content.namespace_conflict"]);
    let (file_name, line, column) = at(&errors[0]);
    assert_eq!(file_name, "mod_a/c.jsonc");
    assert_eq!((line, column), pos(&content, "\"other:realm\""));

    // Naming its own namespace explicitly is fine.
    let explicit = file(&[&country("alpha:realm", "A")]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "mod_a",
            &[("layer.jsonc", &manifest("alpha")), ("c.jsonc", &explicit)],
        ),
    ]);
    assert!(
        build(&vfs)
            .unwrap()
            .db
            .kind("country")
            .unwrap()
            .by_id("alpha:realm")
            .is_some()
    );

    // A layer without a namespace defines bare ids only.
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        ("plain", &[("c.jsonc", &content)]),
    ]);
    let errors = failure(build(&vfs));
    assert_eq!(codes(&errors), ["content.namespace_conflict"]);
    assert!(
        errors[0].message.contains("has no namespace"),
        "{}",
        errors[0]
    );
}

#[test]
fn bare_targets_look_in_the_layers_namespace_first() {
    // `alpha:freedonia` exists next to the base `freedonia`.
    let adds = file(&[&country("freedonia", "Alpha Freedonia")]);
    let patches = file(&[
        r#"    { "op": "patch", "kind": "country", "id": "freedonia", "patch": { "name": "Patched" } }"#,
        r#"    { "op": "patch", "kind": "technology", "id": "agriculture", "patch": { "cost": 77 } }"#,
    ]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "mod_a",
            &[
                ("layer.jsonc", &manifest("alpha")),
                ("a.jsonc", &adds),
                ("b.jsonc", &patches),
            ],
        ),
    ]);
    let db = build(&vfs).unwrap().db;
    let countries = db.kind("country").unwrap();
    assert_eq!(
        countries.by_id("alpha:freedonia").unwrap().data()["name"],
        json!("Patched")
    );
    assert_eq!(
        countries.by_id("freedonia").unwrap().data()["name"],
        json!("Freedonia")
    );
    // No `alpha:agriculture`, so the base technology is the target.
    assert_eq!(
        db.kind("technology")
            .unwrap()
            .by_id("agriculture")
            .unwrap()
            .data()["cost"],
        json!(77)
    );
}

#[test]
fn a_qualified_target_reaches_another_namespace() {
    let adds = file(&[&country("realm", "A")]);
    let patch = file(&[
        r#"    { "op": "patch", "kind": "country", "id": "alpha:realm", "patch": { "start_treasury": 9 } }"#,
    ]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "mod_a",
            &[("layer.jsonc", &manifest("alpha")), ("c.jsonc", &adds)],
        ),
        ("fixes", &[("c.jsonc", &patch)]),
    ]);
    let build = build(&vfs).unwrap();
    assert_eq!(
        build
            .db
            .kind("country")
            .unwrap()
            .by_id("alpha:realm")
            .unwrap()
            .data()["start_treasury"],
        json!(9)
    );
    assert!(build.db.conflicts().is_empty());
}

#[test]
fn a_missing_namespaced_target_says_where_it_looked() {
    let patch = file(&[
        r#"    { "op": "patch", "kind": "country", "id": "nowhere", "patch": { "start_treasury": 9 } }"#,
    ]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "mod_a",
            &[("layer.jsonc", &manifest("alpha")), ("c.jsonc", &patch)],
        ),
    ]);
    let errors = failure(build(&vfs));
    assert_eq!(codes(&errors), ["content.unknown_target"]);
    let help = errors[0].help.as_deref().unwrap();
    assert!(help.contains("alpha:nowhere"), "{help}");
}

#[test]
fn references_resolve_relative_to_the_namespace_of_the_definition() {
    let adds = file(&[
        &tech("printing", r#"["agriculture"]"#),
        &tech("press", r#"["printing"]"#),
        &tech("export", r#"["gamma:trade"]"#),
    ]);
    let other = file(&[&tech("trade", "[]")]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "mod_a",
            &[("layer.jsonc", &manifest("alpha")), ("t.jsonc", &adds)],
        ),
        (
            "mod_g",
            &[("layer.jsonc", &manifest("gamma")), ("t.jsonc", &other)],
        ),
    ]);
    let db = build(&vfs).unwrap().db;
    let techs = db.kind("technology").unwrap();
    let id_of =
        |reference: parva_content::DefRef| db.definition(reference).unwrap().id().to_string();
    let press = techs.by_id("alpha:press").unwrap();
    assert_eq!(
        id_of(press.reference("/requires/0").unwrap()),
        "alpha:printing"
    );
    let export = techs.by_id("alpha:export").unwrap();
    assert_eq!(
        id_of(export.reference("/requires/0").unwrap()),
        "gamma:trade"
    );
    assert_eq!(
        db.resolve_from("technology", "printing", Some("alpha")),
        db.resolve("technology", "alpha:printing")
    );
    assert_eq!(
        db.resolve_from("technology", "agriculture", Some("alpha")),
        db.resolve("technology", "agriculture")
    );
    assert_eq!(db.resolve_from("technology", "printing", None), None);
}

#[test]
fn the_base_cannot_name_a_mod_definition_by_its_bare_id() {
    let adds = file(&[&tech("printing", "[]")]);
    let base_text = file(&[&tech("agriculture", r#"["printing"]"#)]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base_text)]),
        (
            "mod_a",
            &[("layer.jsonc", &manifest("alpha")), ("t.jsonc", &adds)],
        ),
    ]);
    let errors = failure(build(&vfs));
    assert_eq!(codes(&errors), ["content.unresolved_ref"]);
}

#[test]
fn aliases_follow_the_namespace_of_their_definition() {
    let adds = file(&[
        r#"    { "kind": "country", "id": "realm", "aliases": ["old_realm"], "data": { "name": "A", "start_treasury": 1 } }"#,
    ]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "mod_a",
            &[("layer.jsonc", &manifest("alpha")), ("c.jsonc", &adds)],
        ),
    ]);
    let db = build(&vfs).unwrap().db;
    let countries = db.kind("country").unwrap();
    assert_eq!(
        countries.by_id("alpha:old_realm").unwrap().id(),
        "alpha:realm"
    );
    assert!(countries.by_id("old_realm").is_none());
}

#[test]
fn patching_the_same_field_through_namespaced_layers_is_a_conflict() {
    let patch = |value: u32| {
        file(&[&format!(
            r#"    {{ "op": "patch", "kind": "country", "id": "freedonia", "patch": {{ "start_treasury": {value} }} }}"#
        )])
    };
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "mod_a",
            &[("layer.jsonc", &manifest("alpha")), ("p.jsonc", &patch(5))],
        ),
        (
            "mod_b",
            &[("layer.jsonc", &manifest("beta")), ("p.jsonc", &patch(6))],
        ),
    ]);
    let build = build(&vfs).unwrap();
    let conflict = &build.db.conflicts()[0];
    assert_eq!(conflict.reason, ConflictReason::PatchedTwice);
    assert_eq!(
        (conflict.id.as_str(), conflict.pointer.as_str()),
        ("freedonia", "/start_treasury")
    );
    assert_eq!(
        (
            conflict.winner_layer.as_str(),
            conflict.loser_layer.as_str()
        ),
        ("mod_b", "mod_a")
    );
}

#[test]
fn bad_manifests_are_reported_with_positions() {
    let cases: [(&str, &str); 5] = [
        (r#"{ "namspace": "x" }"#, "\"namspace\""),
        (r#"{ "namespace": "base" }"#, "\"base\""),
        (r#"{ "namespace": "Not Valid" }"#, "\"Not Valid\""),
        (r#"{ "namespace": 5 }"#, "5"),
        ("[]", "[]"),
    ];
    for (text, needle) in cases {
        let vfs = mem_vfs(&[
            ("base", &[("t.jsonc", &base())]),
            ("mod_a", &[("layer.jsonc", text)]),
        ]);
        let errors = failure(build(&vfs));
        assert_eq!(codes(&errors), ["content.manifest"], "{text}");
        let (file_name, line, column) = at(&errors[0]);
        assert_eq!(file_name, "mod_a/layer.jsonc");
        assert_eq!((line, column), pos(text, needle), "{text}");
    }
    // A misspelt key gets a suggestion.
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        ("mod_a", &[("layer.jsonc", r#"{ "namspace": "x" }"#)]),
    ]);
    let errors = failure(build(&vfs));
    assert_eq!(errors[0].help.as_deref(), Some("did you mean `namespace`?"));
}

#[test]
fn a_qualified_id_must_fit_the_id_length() {
    let long = "a".repeat(60);
    let adds = file(&[&country(&long, "A")]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "mod_a",
            &[("layer.jsonc", &manifest("alpha")), ("c.jsonc", &adds)],
        ),
    ]);
    let errors = failure(build(&vfs));
    assert_eq!(codes(&errors), ["content.bad_id"]);
    assert_eq!(Code::BAD_ID.as_str(), "content.bad_id");
}

#[test]
fn namespaced_content_survives_the_build_cache() {
    let adds = file(&[&tech("printing", r#"["agriculture"]"#)]);
    let vfs = mem_vfs(&[
        ("base", &[("t.jsonc", &base())]),
        (
            "mod_a",
            &[("layer.jsonc", &manifest("alpha")), ("t.jsonc", &adds)],
        ),
    ]);
    let store = parva_content::MemoryStore::new();
    let compiler = compiler();
    let first = compiler.build_cached(&vfs, &store).unwrap();
    let second = compiler.build_cached(&vfs, &store).unwrap();
    assert!(!first.from_cache && second.from_cache);
    assert_eq!(first.db.fingerprint(), second.db.fingerprint());
    let printing = second
        .db
        .kind("technology")
        .unwrap()
        .by_id("alpha:printing")
        .unwrap();
    assert!(printing.reference("/requires/0").is_some());
}
