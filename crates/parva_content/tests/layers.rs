//! Layer merging: `add`, `replace`, `patch`, `remove` and the conflict report.

mod common;

use common::*;
use parva_content::{Code, ConflictReason};
use serde_json::json;

fn country(id: &str, data: &str) -> String {
    format!(r#"    {{ "kind": "country", "id": "{id}", "data": {data} }}"#)
}

fn country_op(op: &str, id: &str, key: &str, body: &str) -> String {
    format!(r#"    {{ "op": "{op}", "kind": "country", "id": "{id}", "{key}": {body} }}"#)
}

fn base_country() -> String {
    file(&[&country(
        "freedonia",
        r#"{ "name": "Freedonia", "start_treasury": 100, "tags": ["a", "b"], "armies": [{ "name": "x", "strength": 1 }, { "name": "y", "strength": 2 }] }"#,
    )])
}

fn with_patch(patch: &str) -> serde_json::Value {
    let base = base_country();
    let layer = file(&[&country_op("patch", "freedonia", "patch", patch)]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod", &[("c.jsonc", &layer)]),
    ]);
    let build = build(&vfs).unwrap();
    build
        .db
        .kind("country")
        .unwrap()
        .by_id("freedonia")
        .unwrap()
        .data()
        .clone()
}

#[test]
fn disk_layers_merge_end_to_end() {
    let vfs = disk_vfs(&[("base", "base"), ("test_mod", "mods/test_mod")]);
    let build = build(&vfs).unwrap();
    let db = &build.db;
    assert_eq!(db.layers(), ["base", "test_mod"]);

    let countries = db.kind("country").unwrap();
    assert_eq!(countries.len(), 2);
    let freedonia = countries.by_id("freedonia").unwrap();
    assert_eq!(freedonia.data()["start_treasury"], json!(250));
    assert_eq!(
        freedonia.data()["tags"],
        json!(["coastal", "industrial", "fortified"])
    );
    assert_eq!(
        freedonia.data()["armies"],
        json!([{ "name": "first", "strength": 10 }])
    );

    // `add` in the mod; `remove` dropped one, so indices stay dense.
    let techs = db.kind("technology").unwrap();
    assert_eq!(techs.len(), 4);
    assert!(techs.by_id("obsolete").is_none());
    let order: Vec<&str> = techs.iter().map(|tech| tech.id()).collect();
    assert_eq!(
        order,
        ["agriculture", "irrigation", "engineering", "printing"]
    );
    assert_eq!(techs.index_of("printing"), Some(3));
    assert!(build.warnings.is_empty());
}

#[test]
fn add_creates_definitions_in_file_order() {
    let text = file(&[
        &country("b_land", r#"{ "name": "B", "start_treasury": 1 }"#),
        &country("a_land", r#"{ "name": "A", "start_treasury": 2 }"#),
    ]);
    let vfs = mem_vfs(&[("base", &[("c.jsonc", &text)])]);
    let db = build(&vfs).unwrap().db;
    let countries = db.kind("country").unwrap();
    assert_eq!(countries.index_of("b_land"), Some(0));
    assert_eq!(countries.index_of("a_land"), Some(1));
    assert_eq!(countries.get(1).unwrap().id(), "a_land");
}

#[test]
fn replace_swaps_the_whole_definition() {
    let base = base_country();
    let layer = file(&[&country_op(
        "replace",
        "freedonia",
        "data",
        r#"{ "name": "New Freedonia", "start_treasury": 7 }"#,
    )]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod", &[("c.jsonc", &layer)]),
    ]);
    let build = build(&vfs).unwrap();
    let data = build
        .db
        .kind("country")
        .unwrap()
        .by_id("freedonia")
        .unwrap()
        .data()
        .clone();
    assert_eq!(
        data,
        json!({ "name": "New Freedonia", "start_treasury": 7 })
    );
    assert!(build.db.conflicts().is_empty());
}

#[test]
fn patch_merges_objects_and_applies_every_directive() {
    let data = with_patch(
        r#"{
            "name": "Patched",
            "tags": { "$append": ["c"] },
            "armies": { "$replace_at": { "index": 0, "value": { "name": "z", "strength": 9 } } }
        }"#,
    );
    assert_eq!(data["name"], json!("Patched"));
    assert_eq!(data["start_treasury"], json!(100));
    assert_eq!(data["tags"], json!(["a", "b", "c"]));
    assert_eq!(data["armies"][0], json!({ "name": "z", "strength": 9 }));

    let data = with_patch(r#"{ "armies": { "$remove_where": { "name": "y" } } }"#);
    assert_eq!(data["armies"], json!([{ "name": "x", "strength": 1 }]));

    let data = with_patch(r#"{ "tags": { "$remove_where": "a" } }"#);
    assert_eq!(data["tags"], json!(["b"]));

    let data = with_patch(r#"{ "tags": { "$set": ["only"] } }"#);
    assert_eq!(data["tags"], json!(["only"]));

    // `null` deletes a key; a plain array replaces.
    let data = with_patch(r#"{ "tags": null, "armies": [] }"#);
    assert!(data.get("tags").is_none());
    assert_eq!(data["armies"], json!([]));
}

#[test]
fn remove_deletes_and_allows_a_later_add() {
    let base = base_country();
    let removal = file(&[r#"    { "op": "remove", "kind": "country", "id": "freedonia" }"#]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod", &[("c.jsonc", &removal)]),
    ]);
    let db = build(&vfs).unwrap().db;
    assert!(db.kind("country").unwrap().is_empty());

    let readd = file(&[&country(
        "freedonia",
        r#"{ "name": "Again", "start_treasury": 1 }"#,
    )]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod", &[("a.jsonc", &removal), ("b.jsonc", &readd)]),
    ]);
    let db = build(&vfs).unwrap().db;
    assert_eq!(
        db.kind("country")
            .unwrap()
            .by_id("freedonia")
            .unwrap()
            .data()["name"],
        json!("Again")
    );
}

#[test]
fn two_layers_replacing_one_definition_is_reported_and_the_last_wins() {
    let base = base_country();
    let first = file(&[&country_op(
        "replace",
        "freedonia",
        "data",
        r#"{ "name": "One", "start_treasury": 1 }"#,
    )]);
    let second = file(&[&country_op(
        "replace",
        "freedonia",
        "data",
        r#"{ "name": "Two", "start_treasury": 2 }"#,
    )]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod_a", &[("c.jsonc", &first)]),
        ("mod_b", &[("c.jsonc", &second)]),
    ]);
    let build = build(&vfs).unwrap();

    let conflicts = build.db.conflicts();
    assert_eq!(conflicts.len(), 1);
    let conflict = &conflicts[0];
    assert_eq!(conflict.reason, ConflictReason::ReplacedTwice);
    assert_eq!(
        (conflict.kind.as_str(), conflict.id.as_str()),
        ("country", "freedonia")
    );
    assert_eq!(
        (
            conflict.winner_layer.as_str(),
            conflict.loser_layer.as_str()
        ),
        ("mod_b", "mod_a")
    );
    assert_eq!(conflict.winner.file, "mod_b/c.jsonc");
    assert_eq!(conflict.loser.file, "mod_a/c.jsonc");
    assert_eq!(
        (conflict.winner.line, conflict.winner.column),
        pos(&second, r#"{ "op": "replace""#)
    );

    // The conflict is also a warning, not an error.
    let warning = build.warnings.warnings().next().unwrap();
    assert_eq!(warning.code, Code::CONFLICT);
    assert_eq!(warning.related.len(), 1);
    assert_eq!(
        build
            .db
            .kind("country")
            .unwrap()
            .by_id("freedonia")
            .unwrap()
            .data()["name"],
        json!("Two")
    );
}

#[test]
fn replacing_inside_one_layer_or_patching_different_paths_is_not_a_conflict() {
    let base = base_country();
    let a = file(&[&country_op(
        "patch",
        "freedonia",
        "patch",
        r#"{ "name": "A" }"#,
    )]);
    let b = file(&[&country_op(
        "patch",
        "freedonia",
        "patch",
        r#"{ "start_treasury": 5 }"#,
    )]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod_a", &[("c.jsonc", &a)]),
        ("mod_b", &[("c.jsonc", &b)]),
    ]);
    assert!(build(&vfs).unwrap().db.conflicts().is_empty());
}

#[test]
fn patching_the_same_path_from_two_layers_conflicts() {
    let base = base_country();
    let a = file(&[&country_op(
        "patch",
        "freedonia",
        "patch",
        r#"{ "name": "A" }"#,
    )]);
    let b = file(&[&country_op(
        "patch",
        "freedonia",
        "patch",
        r#"{ "name": "B" }"#,
    )]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod_a", &[("c.jsonc", &a)]),
        ("mod_b", &[("c.jsonc", &b)]),
    ]);
    let build = build(&vfs).unwrap();
    let conflict = &build.db.conflicts()[0];
    assert_eq!(conflict.reason, ConflictReason::PatchedTwice);
    assert_eq!(conflict.pointer, "/name");
    assert_eq!(
        build
            .db
            .kind("country")
            .unwrap()
            .by_id("freedonia")
            .unwrap()
            .data()["name"],
        json!("B")
    );
}

#[test]
fn a_replace_that_discards_another_layers_patch_conflicts() {
    let base = base_country();
    let a = file(&[&country_op(
        "patch",
        "freedonia",
        "patch",
        r#"{ "name": "A" }"#,
    )]);
    let b = file(&[&country_op(
        "replace",
        "freedonia",
        "data",
        r#"{ "name": "B", "start_treasury": 1 }"#,
    )]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod_a", &[("c.jsonc", &a)]),
        ("mod_b", &[("c.jsonc", &b)]),
    ]);
    let build = build(&vfs).unwrap();
    assert_eq!(
        build.db.conflicts()[0].reason,
        ConflictReason::ReplaceDiscardsPatch
    );
    assert_eq!(build.db.conflicts()[0].loser_layer, "mod_a");
}

#[test]
fn operations_on_missing_definitions_and_duplicate_adds_are_errors() {
    let base = base_country();
    let layer = file(&[
        &country("freedonia", r#"{ "name": "Dup", "start_treasury": 1 }"#),
        &country_op(
            "replace",
            "freedomia",
            "data",
            r#"{ "name": "X", "start_treasury": 1 }"#,
        ),
        &country_op("patch", "ghost", "patch", r#"{ "name": "X" }"#),
    ]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod", &[("c.jsonc", &layer)]),
    ]);
    let errors = failure(build(&vfs));
    assert_eq!(
        codes(&errors),
        [
            "content.duplicate_id",
            "content.unknown_target",
            "content.unknown_target"
        ]
    );
    let (line, column) = pos(&layer, "\"freedonia\"");
    assert_eq!(at(&errors[0]), ("mod/c.jsonc".to_string(), line, column));
    assert_eq!(errors[0].related.len(), 1);
    assert_eq!(errors[0].related[0].location.file, "base/c.jsonc");
    assert_eq!(errors[1].help.as_deref(), Some("did you mean `freedonia`?"));
}

#[test]
fn bad_patches_are_reported_without_applying_anything() {
    for (patch, fragment) in [
        (r#"{ "name": { "$append": ["x"] } }"#, "needs a list"),
        (r#"{ "tags": { "$append": "x" } }"#, "takes an array"),
        (r#"{ "tags": { "$nope": 1 } }"#, "unknown directive"),
        (
            r#"{ "armies": { "$replace_at": { "index": 9, "value": {} } } }"#,
            "out of range",
        ),
        (r#"{ "tags": { "$set": [], "extra": 1 } }"#, "only key"),
    ] {
        let base = base_country();
        let layer = file(&[&country_op("patch", "freedonia", "patch", patch)]);
        let vfs = mem_vfs(&[
            ("base", &[("c.jsonc", &base)]),
            ("mod", &[("c.jsonc", &layer)]),
        ]);
        let errors = failure(build(&vfs));
        assert_eq!(codes(&errors), ["content.patch"], "{patch}");
        assert!(
            errors[0].message.contains(fragment),
            "{patch}: {}",
            errors[0].message
        );
        assert!(errors[0].location.is_some());
    }
}

#[test]
fn malformed_operations_are_envelope_errors() {
    let layer = file(&[
        r#"    { "op": "swap", "kind": "country", "id": "a" }"#,
        r#"    { "kind": "countri", "id": "a", "data": {} }"#,
        r#"    { "kind": "country", "id": "Bad Id", "data": {} }"#,
        r#"    { "kind": "country", "id": "a" }"#,
        r#"    { "kind": "country", "id": "a", "dta": {} }"#,
    ]);
    let vfs = mem_vfs(&[("base", &[("c.jsonc", &layer)])]);
    let errors = failure(build(&vfs));
    assert_eq!(
        codes(&errors),
        [
            "content.envelope",
            "content.unknown_kind",
            "content.bad_id",
            "content.envelope",
            "content.envelope",
            "content.envelope"
        ]
    );
    let unknown_kind = &errors[1];
    assert_eq!(
        unknown_kind.help.as_deref(),
        Some("did you mean `country`?")
    );
    let (line, column) = pos(&layer, "\"countri\"");
    assert_eq!(at(unknown_kind), ("base/c.jsonc".to_string(), line, column));
}

#[test]
fn a_remove_that_discards_another_layers_change_is_reported() {
    let base = base_country();
    let patch = file(&[&country_op(
        "patch",
        "freedonia",
        "patch",
        r#"{ "name": "A" }"#,
    )]);
    let removal = file(&[r#"    { "op": "remove", "kind": "country", "id": "freedonia" }"#]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod_a", &[("c.jsonc", &patch)]),
        ("mod_b", &[("c.jsonc", &removal)]),
    ]);
    let built = build(&vfs).unwrap();
    assert!(built.db.kind("country").unwrap().is_empty());
    let conflict = &built.db.conflicts()[0];
    assert_eq!(conflict.reason, ConflictReason::RemoveDiscardsChange);
    assert_eq!(conflict.pointer, "/name");
    assert_eq!(
        (
            conflict.winner_layer.as_str(),
            conflict.loser_layer.as_str()
        ),
        ("mod_b", "mod_a")
    );
    assert_eq!(built.warnings.warnings().count(), 1);

    // A replace by another layer is discarded just the same.
    let replace = file(&[&country_op(
        "replace",
        "freedonia",
        "data",
        r#"{ "name": "R", "start_treasury": 1 }"#,
    )]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod_a", &[("c.jsonc", &replace)]),
        ("mod_b", &[("c.jsonc", &removal)]),
    ]);
    let built = build(&vfs).unwrap();
    assert_eq!(
        built.db.conflicts()[0].reason,
        ConflictReason::RemoveDiscardsChange
    );
    assert_eq!(built.db.conflicts()[0].pointer, "");

    // Removing what only the base defined, or what the same layer changed, is routine.
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod", &[("c.jsonc", &removal)]),
    ]);
    assert!(build_ok_without_conflicts(&vfs));
    let same_layer = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod", &[("a.jsonc", &patch), ("b.jsonc", &removal)]),
    ]);
    assert!(build_ok_without_conflicts(&same_layer));
}

fn build_ok_without_conflicts(vfs: &parva_content::Vfs) -> bool {
    let built = build(vfs).unwrap();
    built.db.conflicts().is_empty() && built.warnings.is_empty()
}

#[test]
fn a_failed_patch_does_not_cascade_into_validation_errors() {
    let base = base_country();
    let layer = file(&[&country_op(
        "patch",
        "freedonia",
        "patch",
        r#"{ "name": null, "tags": { "$append": "x" } }"#,
    )]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod", &[("c.jsonc", &layer)]),
    ]);
    // `name` was deleted before the bad directive; only the patch error is reported.
    assert_eq!(codes(&failure(build(&vfs))), ["content.patch"]);
}
