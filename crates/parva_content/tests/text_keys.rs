//! Collecting text keys and checking them against a table.

mod common;

use std::collections::BTreeSet;

use common::*;

fn content() -> String {
    file(&[
        r#"    { "kind": "technology", "id": "a", "data": { "label": "tech.a", "cost": 1 } }"#,
        r#"    { "kind": "technology", "id": "b", "data": { "label": "tech.b", "cost": 1 } }"#,
        r#"    { "kind": "event", "id": "e", "data": { "title": "event.e.title", "trigger": "actor.is_player", "weight": "1", "severity": "minor", "options": [{ "label": "tech.a" }] } }"#,
    ])
}

#[test]
fn the_keys_in_use_are_listed_once_and_sorted() {
    let vfs = mem_vfs(&[("base", &[("c.jsonc", &content())])]);
    let db = build(&vfs).unwrap().db;
    assert_eq!(db.text_key_names(), ["event.e.title", "tech.a", "tech.b"]);
    // `tech.a` is used twice, by two definitions.
    assert_eq!(db.text_keys().len(), 4);
}

#[test]
fn missing_keys_are_found_with_the_definition_that_uses_them() {
    let vfs = mem_vfs(&[("base", &[("c.jsonc", &content())])]);
    let db = build(&vfs).unwrap().db;
    let defined: BTreeSet<&str> = ["tech.a", "event.e.title"].into_iter().collect();
    let missing = db.missing_text_keys(|key| defined.contains(key));
    assert_eq!(missing.len(), 1);
    assert_eq!(
        (
            missing[0].kind.as_str(),
            missing[0].id.as_str(),
            missing[0].pointer.as_str(),
            missing[0].key.as_str()
        ),
        ("technology", "b", "/label", "tech.b")
    );
    assert!(db.missing_text_keys(|_| true).is_empty());
}

#[test]
fn the_build_hook_warns_at_the_field_without_failing() {
    let text = content();
    let vfs = mem_vfs(&[("base", &[("c.jsonc", &text)])]);
    let defined: BTreeSet<&'static str> = ["tech.a", "event.e.title"].into_iter().collect();
    let hooked = compiler().with_text_key_check(move |key| defined.contains(key));
    let build = hooked.build(&vfs).unwrap();

    let warnings: Vec<_> = build.warnings.warnings().collect();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].code.as_str(), "content.missing_text_key");
    assert!(warnings[0].message.contains("technology/b") && warnings[0].message.contains("tech.b"));
    let (file_name, line, column) = at(warnings[0]);
    assert_eq!(file_name, "base/c.jsonc");
    assert_eq!((line, column), pos(&text, "\"tech.b\""));

    // The check changes nothing about the content.
    let plain = compiler().build(&vfs).unwrap();
    assert_eq!(plain.db.fingerprint(), build.db.fingerprint());
    assert!(plain.warnings.is_empty());
}

#[test]
fn the_hook_also_runs_on_a_cached_build() {
    let vfs = mem_vfs(&[("base", &[("c.jsonc", &content())])]);
    let store = parva_content::MemoryStore::new();
    let hooked = compiler().with_text_key_check(|key| key != "tech.b");
    let first = hooked.build_cached(&vfs, &store).unwrap();
    let second = hooked.build_cached(&vfs, &store).unwrap();
    assert!(second.from_cache);
    assert_eq!(first.warnings.warnings().count(), 1);
    assert_eq!(second.warnings.warnings().count(), 1);
}
