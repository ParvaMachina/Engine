//! The rules of the content (ADR-016, ADR-021): the rule tests shipped with it
//! pass, a failing one fails the command, and content writes only the columns the
//! rule schema opens.

mod common;

use std::fs;

use common::*;
use parva_cli::Game;
use parva_content::{DiskSource, Vfs};
use sandbox::SandboxGame;
use sandbox::sim::content::{CONSTRUCTION_SPEED, TAX_EFFICIENCY, rules_schema};

#[test]
fn the_rule_tests_of_the_content_pass() {
    let tests = manifest_dir().join("content/rule_tests");
    let base = base_layer();
    let out = sandbox(&[
        "test-rules",
        text(&tests),
        "--content",
        text(&base),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let result = document(&out)["result"].clone();
    assert_eq!(result["failed"], 0);
    assert!(result["total"].as_u64() >= Some(12), "{result}");
}

#[test]
fn a_failing_rule_test_fails_the_command() {
    let dir = scratch("rules_failing");
    let file = dir.join("wrong.jsonc");
    fs::write(
        &file,
        r#"{ "tests": [ {
            "name": "a calm realm is restless",
            "world": { "country": { "0": { "stability": 80 } } },
            "scopes": { "actor": 0 },
            "condition": { "from": { "kind": "modifier", "id": "restless_realm", "field": "/when" } },
            "expect": true
        } ] }"#,
    )
    .expect("the test file is written");
    let base = base_layer();
    let out = sandbox(&[
        "test-rules",
        text(&file),
        "--content",
        text(&base),
        "--format",
        "json",
    ]);
    assert_ne!(out.code, 0, "{}", out.stdout);
    assert_eq!(document(&out)["ok"], false);
}

#[test]
fn content_writes_only_the_columns_the_schema_opens() {
    let dir = scratch("rules_unwritable");
    let layer = dir.join("layer");
    fs::create_dir_all(&layer).expect("the layer directory");
    fs::write(
        layer.join("patch.jsonc"),
        r#"{ "definitions": [ {
            "op": "patch", "kind": "event", "id": "bumper_harvest",
            "patch": { "immediate": [ { "op": "set", "target": "actor.at_war", "value": "true" } ] }
        } ] }"#,
    )
    .expect("the patch is written");
    let compiler = SandboxGame.content_compiler().expect("the compiler builds");
    let mut vfs = Vfs::new();
    vfs.add_layer(
        "base",
        DiskSource::new(base_layer()).expect("the layer opens"),
    )
    .expect("the base layer");
    vfs.add_layer("patch", DiskSource::new(&layer).expect("the layer opens"))
        .expect("the patch layer");
    let error = compiler.build(&vfs).expect_err("the write is refused");
    assert!(error.to_string().contains("at_war"), "{error}");
}

#[test]
fn the_modifier_keys_are_declared_for_countries() {
    let schema = rules_schema().expect("the schema builds");
    assert_eq!(
        schema.modifier_key_id("tax_efficiency"),
        Some(TAX_EFFICIENCY)
    );
    assert_eq!(
        schema.modifier_key_id("construction_speed"),
        Some(CONSTRUCTION_SPEED)
    );
}
