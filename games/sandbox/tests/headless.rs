//! The headless command line (ADR-022): `sandbox run --headless` runs the game
//! without a window and without a clock, deterministically, and reports what it
//! did in one JSON document; `validate`, `schema` and `bench` serve the agents
//! that write content and measure the game.

mod common;

use std::fs;

use common::*;
use serde_json::Value;

fn run_args<'a>(years: &'a str, seed: &'a str) -> Vec<&'a str> {
    vec![
        "run",
        "--headless",
        "--years",
        years,
        "--seed",
        seed,
        "--format",
        "json",
    ]
}

fn hash_of(out: &Out) -> String {
    assert_eq!(out.code, 0, "{}", out.stdout);
    document(out)["result"]["final_hash"]
        .as_str()
        .expect("a hash")
        .to_owned()
}

#[test]
fn a_run_exits_zero_and_reports_what_it_simulated() {
    let out = sandbox(&run_args("10", "1"));
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["ok"], true);
    let result = &value["result"];
    assert_eq!(result["game"]["id"], "sandbox");
    assert_eq!(result["scenario"], "default");
    assert_eq!(result["start_tick"], 0);
    assert_eq!(result["end_tick"], ticks_for_years(10));
    assert_eq!(result["end_date"], "1410-01-01");
    assert_eq!(result["content"]["layers"], serde_json::json!(["base"]));
    // Things happened: events fired, effects were applied.
    assert!(result["metrics"]["events_run"].as_u64().unwrap_or(0) > 0);
    assert!(result["metrics"]["effects_applied"].as_u64().unwrap_or(0) > 0);
    // The AI acts through the commands' own rules inside the tick, so no command
    // from outside is logged.
    assert_eq!(result["commands"]["applied"], 0);
}

#[test]
fn the_same_seed_gives_the_same_hash_and_another_seed_another() {
    let first = hash_of(&sandbox(&run_args("10", "7")));
    let again = hash_of(&sandbox(&run_args("10", "7")));
    let other = hash_of(&sandbox(&run_args("10", "8")));
    assert_eq!(first, again);
    assert_ne!(first, other);
}

#[test]
fn running_ticks_is_the_same_as_running_the_years_they_make() {
    let ticks = ticks_for_years(3).to_string();
    let by_ticks = hash_of(&sandbox(&[
        "run",
        "--headless",
        "--ticks",
        &ticks,
        "--seed",
        "5",
        "--format",
        "json",
    ]));
    let by_years = hash_of(&sandbox(&run_args("3", "5")));
    assert_eq!(by_ticks, by_years);
}

#[test]
fn an_unknown_scenario_is_a_setup_failure_with_a_reason() {
    let out = sandbox(&[
        "run",
        "--headless",
        "--years",
        "1",
        "--scenario",
        "nope",
        "--format",
        "json",
    ]);
    assert_ne!(out.code, 0);
    let value = document(&out);
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "game.setup_failed");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("unknown scenario `nope`"),
        "{value}"
    );
}

#[test]
fn validate_reports_the_content_of_the_game() {
    let out = sandbox(&["validate", "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["result"]["valid"], true);
    let kinds = value["result"]["content"]["kinds"]
        .as_array()
        .expect("kinds");
    let count = |kind: &str| {
        kinds
            .iter()
            .find(|entry| entry["kind"] == kind)
            .map(|entry| entry["definitions"].as_u64().unwrap_or(0))
    };
    assert_eq!(count("country"), Some(19));
    assert_eq!(count("modifier"), Some(4));
    // The brief asks for five to ten conditional events.
    let events = count("event").expect("the event kind");
    assert!((5..=10).contains(&events), "{events} events");
}

#[test]
fn the_content_schema_is_published() {
    let out = sandbox(&["schema", "content", "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    for needle in [
        "CountryDef",
        "ModifierDef",
        "EventDef",
        "x-parva-effects",
        "x-parva-expr",
    ] {
        assert!(out.stdout.contains(needle), "the schema lacks {needle}");
    }
}

/// A layer directory holding one file of definitions, for content that must fail.
fn layer_with(name: &str, definitions: &str) -> std::path::PathBuf {
    let dir = scratch(name);
    fs::write(
        dir.join("extra.jsonc"),
        format!("{{ \"definitions\": [ {definitions} ] }}"),
    )
    .expect("the file is written");
    dir
}

fn with_base(extra: &std::path::Path, command: &[&str]) -> Out {
    let base = text(&base_layer()).to_owned();
    let mut args: Vec<&str> = command.to_vec();
    args.extend_from_slice(&[
        "--content",
        &base,
        "--content",
        text(extra),
        "--format",
        "json",
    ]);
    sandbox(&args)
}

fn diagnostic_codes(value: &Value) -> Vec<String> {
    value["result"]["diagnostics"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["code"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn content_with_a_mistake_is_refused_with_a_diagnostic_that_says_where() {
    let extra = layer_with(
        "bad_content",
        r#"
        { "kind": "event", "id": "typo",
          "data": { "title": "event.typo.title", "trigger": "actor.stabilty > 3",
                    "chance_permille": 10, "delay_days": 0, "effects": [] } },
        { "kind": "country", "id": "xyz",
          "data": { "name": "country.xyz.name", "capital": "ita_roma", "treasury": 1,
                    "tax_permille": 100, "armies": 1, "army_strength": 10, "ai": true,
                    "colour": "red" } }
        "#,
    );
    let out = with_base(&extra, &["validate"]);
    assert_eq!(out.code, parva_cli::exit::CONTENT, "{}", out.stdout);
    let value = document(&out);
    let codes = diagnostic_codes(&value);
    assert!(
        codes.iter().any(|code| code == "content.unknown_field"),
        "{codes:?} in {value}"
    );
    assert!(
        codes.iter().any(|code| code.starts_with("rules.")),
        "{codes:?} in {value}"
    );
    // Every diagnostic says where: file, line and column.
    for diagnostic in value["result"]["diagnostics"]
        .as_array()
        .expect("diagnostics")
    {
        assert!(diagnostic["file"].is_string(), "{diagnostic}");
        assert!(diagnostic["line"].is_u64(), "{diagnostic}");
        assert!(diagnostic["column"].is_u64(), "{diagnostic}");
    }
}

#[test]
fn an_event_that_writes_a_column_content_may_not_write_stops_the_run_before_it_starts() {
    let extra = layer_with(
        "unwritable",
        r#"
        { "kind": "event", "id": "cheat",
          "data": { "title": "event.cheat.title", "trigger": "true",
                    "chance_permille": 10, "delay_days": 0,
                    "effects": [ { "op": "set", "target": "actor.at_war", "value": "true" } ] } }
        "#,
    );
    let out = with_base(&extra, &["run", "--headless", "--years", "1"]);
    assert_ne!(out.code, 0);
    let value = document(&out);
    assert_eq!(value["error"]["code"], "game.setup_failed");
    let message = value["error"]["message"].as_str().unwrap_or("");
    assert!(message.contains("cannot write"), "{message}");
    assert!(message.contains("country.at_war"), "{message}");
}

#[test]
fn a_capital_that_is_not_on_the_map_stops_the_run_before_it_starts() {
    let extra = layer_with(
        "lost_capital",
        r#"
        { "kind": "country", "id": "xyz",
          "data": { "name": "country.xyz.name", "capital": "xyz_nowhere", "treasury": 1,
                    "tax_permille": 100, "armies": 1, "army_strength": 10, "ai": true } }
        "#,
    );
    let out = with_base(&extra, &["run", "--headless", "--years", "1"]);
    assert_ne!(out.code, 0);
    let message = document(&out)["error"]["message"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    assert!(message.contains("xyz_nowhere"), "{message}");
}

#[test]
fn bench_times_every_system_of_the_game() {
    let out = sandbox(&["bench", "--years", "1", "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    let systems = value["result"]["systems"].as_array().expect("systems");
    let names: Vec<&str> = systems
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .collect();
    for name in ["march", "combat", "siege", "economy", "draw_events", "ai"] {
        assert!(names.contains(&name), "{name} is not timed: {names:?}");
    }
}
