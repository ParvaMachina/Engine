//! The mod conflict report.

mod common;

use common::*;
use parva_content::ConflictReason;
use serde_json::{Value, json};

fn country(id: &str) -> String {
    format!(
        r#"    {{ "kind": "country", "id": "{id}", "data": {{ "name": "{id}", "start_treasury": 1, "tags": ["a"] }} }}"#
    )
}

fn patch(id: &str, body: &str) -> String {
    format!(r#"    {{ "op": "patch", "kind": "country", "id": "{id}", "patch": {body} }}"#)
}

fn contested() -> (parva_content::Vfs, String, String) {
    let base = file(&[&country("freedonia"), &country("sylvania")]);
    let first = file(&[
        &patch("freedonia", r#"{ "start_treasury": 5 }"#),
        &patch("sylvania", r#"{ "name": "Alpha Sylvania" }"#),
    ]);
    let second = file(&[
        &patch("freedonia", r#"{ "start_treasury": 6 }"#),
        &patch("sylvania", r#"{ "tags": { "$append": ["b"] } }"#),
    ]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod_a", &[("c.jsonc", &first)]),
        ("mod_b", &[("c.jsonc", &second)]),
    ]);
    (vfs, first, second)
}

#[test]
fn two_layers_patching_one_field_are_in_the_report_with_both_positions() {
    let (vfs, first, second) = contested();
    let build = build(&vfs).unwrap();
    let report = build.db.conflict_report();

    // Only the field both layers changed collides; the other patches touch
    // different paths of `sylvania`.
    assert_eq!(report.len(), 1);
    assert!(!report.is_empty() && !report.is_truncated());
    let conflict = &report.conflicts()[0];
    assert_eq!(conflict.reason, ConflictReason::PatchedTwice);
    assert_eq!(conflict.kind, "country");
    assert_eq!(conflict.id, "freedonia");
    assert_eq!(conflict.pointer, "/start_treasury");
    assert_eq!(conflict.winner_layer, "mod_b");
    assert_eq!(conflict.loser_layer, "mod_a");
    assert_eq!(conflict.winner.file, "mod_b/c.jsonc");
    // The winner is the operation that overrode, the loser the value it discarded.
    assert_eq!(
        (conflict.winner.line, conflict.winner.column),
        pos(
            &second,
            "{ \"op\": \"patch\", \"kind\": \"country\", \"id\": \"freedonia\""
        )
    );
    assert_eq!(conflict.loser.file, "mod_a/c.jsonc");
    assert_eq!(
        (conflict.loser.line, conflict.loser.column),
        pos(&first, "5")
    );
    // The warning names the same thing.
    let warning = build.warnings.warnings().next().unwrap();
    assert_eq!(warning.code.as_str(), "content.conflict");
}

#[test]
fn the_report_groups_by_definition_layer_pair_and_reason() {
    let base = file(&[&country("freedonia"), &country("sylvania")]);
    let make = |value: u32| {
        file(&[
            &patch("freedonia", &format!(r#"{{ "start_treasury": {value} }}"#)),
            &patch("sylvania", &format!(r#"{{ "name": "N{value}" }}"#)),
        ])
    };
    let replace = file(&[
        r#"    { "op": "replace", "kind": "country", "id": "freedonia", "data": { "name": "R", "start_treasury": 9 } }"#,
    ]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod_a", &[("c.jsonc", &make(1))]),
        ("mod_b", &[("c.jsonc", &make(2))]),
        ("mod_c", &[("c.jsonc", &replace)]),
    ]);
    let report = build(&vfs).unwrap().db.conflict_report();

    let definitions = report.definitions();
    assert_eq!(definitions.len(), 2);
    assert_eq!(
        (definitions[0].kind.as_str(), definitions[0].id.as_str()),
        ("country", "freedonia")
    );
    assert_eq!(definitions[0].layers, ["mod_a", "mod_b", "mod_c"]);
    assert_eq!(definitions[1].id, "sylvania");
    assert_eq!(definitions[1].layers, ["mod_a", "mod_b"]);

    let by_reason = report.by_reason();
    assert_eq!(by_reason["patched_twice"], 2);
    // The replace discards what the last patch of the path left; earlier
    // patches of the same path were already overridden.
    assert_eq!(by_reason["replace_discards_patch"], 1);
    assert_eq!(report.count_of(ConflictReason::ReplaceDiscardsPatch), 1);
    assert_eq!(report.count_of(ConflictReason::ReplacedTwice), 0);

    let pairs = report.layer_pairs();
    assert_eq!(
        pairs
            .iter()
            .map(|pair| (pair.winner.as_str(), pair.loser.as_str(), pair.count))
            .collect::<Vec<_>>(),
        [("mod_b", "mod_a", 2), ("mod_c", "mod_b", 1)]
    );
    assert_eq!(report.involving("mod_c").count(), 1);
    assert_eq!(report.involving("base").count(), 0);
}

#[test]
fn the_report_is_available_as_json_and_text() {
    let (vfs, ..) = contested();
    let report = build(&vfs).unwrap().db.conflict_report();
    let value: Value = report.to_json();
    assert_eq!(value["count"], json!(1));
    assert_eq!(value["truncated"], json!(false));
    assert_eq!(value["by_reason"], json!({ "patched_twice": 1 }));
    assert_eq!(
        value["layer_pairs"],
        json!([{ "winner": "mod_b", "loser": "mod_a", "count": 1 }])
    );
    let definition = &value["definitions"][0];
    assert_eq!(definition["id"], json!("freedonia"));
    assert_eq!(definition["layers"], json!(["mod_a", "mod_b"]));
    let conflict = &definition["conflicts"][0];
    assert_eq!(conflict["reason"], json!("patched_twice"));
    assert_eq!(conflict["winner"]["file"], json!("mod_b/c.jsonc"));
    assert!(conflict["loser"]["line"].is_u64());

    let text = report.to_string();
    assert!(text.starts_with("1 layer conflict(s)"), "{text}");
    assert!(
        text.contains("country/freedonia (layers: mod_a, mod_b)"),
        "{text}"
    );
    assert!(text.contains("mod_b/c.jsonc:"), "{text}");
}

#[test]
fn content_without_conflicts_has_an_empty_report() {
    let base = file(&[&country("freedonia")]);
    let vfs = mem_vfs(&[("base", &[("c.jsonc", &base)])]);
    let report = build(&vfs).unwrap().db.conflict_report();
    assert!(report.is_empty());
    assert_eq!(report.to_string(), "no layer conflicts");
    assert_eq!(report.to_json()["count"], json!(0));
    assert!(report.layer_pairs().is_empty() && report.definitions().is_empty());
}

#[test]
fn a_cached_build_reports_the_same_conflicts() {
    let (vfs, ..) = contested();
    let store = parva_content::MemoryStore::new();
    let compiler = compiler();
    let fresh = compiler.build_cached(&vfs, &store).unwrap();
    let cached = compiler.build_cached(&vfs, &store).unwrap();
    assert!(cached.from_cache);
    assert_eq!(
        fresh.db.conflict_report().to_json(),
        cached.db.conflict_report().to_json()
    );
}
