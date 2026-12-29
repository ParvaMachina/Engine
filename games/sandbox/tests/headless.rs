//! The headless command line (ADR-022): `sandbox run --headless` runs the game
//! without a window and without a clock, deterministically, and reports what it
//! did in one JSON document; `validate`, `schema` and `bench` serve the agents
//! that write content and measure the game.

mod common;

use std::fs;
use std::path::PathBuf;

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
    // The AI's orders are commands of the engine's internal lane, run by the
    // commands' own rules and counted like any other.
    assert!(result["commands"]["applied"].as_u64().unwrap_or(0) > 0);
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
    assert_eq!(count("modifier"), Some(8));
    assert_eq!(count("event"), Some(11));
    assert_eq!(count("recurring_action"), Some(1));
}

#[test]
fn the_content_schema_is_published() {
    let out = sandbox(&["schema", "content", "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    for needle in [
        "CountryDef",
        "ModifierDef",
        "EventContent",
        "RecurringContent",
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

/// Gives `layer` messages under `ids` in both languages of the game: the base content is
/// translated, so `validate` asks the same of every definition added to it.
fn translate(layer: &std::path::Path, ids: &[&str]) {
    let messages: String = ids.iter().map(|id| format!("{id} = {id}\n")).collect();
    for locale in ["en", "tr"] {
        let dir = layer.join("l10n").join(locale);
        fs::create_dir_all(&dir).expect("the directory is created");
        fs::write(dir.join("extra.ftl"), &messages).expect("the file is written");
    }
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
          "data": { "title": "event.typo.title", "scope": "actor",
                    "trigger": "actor.stabilty > 3", "chance": "0.01" } },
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

/// An event that writes a column the rule schema does not open for writing.
const CHEAT: &str = r#"
    { "kind": "event", "id": "cheat",
      "data": { "title": "event.cheat.title", "scope": "actor", "trigger": "true",
                "chance": "0.01",
                "immediate": [ { "op": "set", "target": "actor.at_war", "value": "true" } ] } }
"#;

#[test]
fn an_event_that_writes_a_column_content_may_not_write_stops_the_run_before_it_starts() {
    let extra = layer_with("unwritable", CHEAT);
    let out = with_base(&extra, &["run", "--headless", "--years", "1"]);
    assert_eq!(out.code, parva_cli::exit::CONTENT, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["error"]["code"], "content.invalid");
}

#[test]
fn a_capital_that_is_not_on_the_map_stops_the_run_before_it_starts() {
    let extra = layer_with(
        "lost_capital",
        r#"
        { "kind": "country", "id": "xyz",
          "data": { "name": "country.xyz.name", "capital": "xyz_nowhere", "treasury": 1,
                    "tax_permille": 100, "armies": 1, "army_strength": 10, "ai": true, "profile": "balanced" } }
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
    for name in [
        "march",
        "combat",
        "siege",
        "economy",
        "construction",
        "diplomacy",
        "events.pulse",
        "events.ai_choice",
        "ai.strategy",
        "ai",
        "summaries",
    ] {
        assert!(names.contains(&name), "{name} is not timed: {names:?}");
    }
}

// --- what `validate` knows about the game ------------------------------------------

/// The `setup.invalid` diagnostics of a `validate` of the base layer plus `extra`.
fn setup_findings(extra: &std::path::Path) -> Vec<Value> {
    let out = with_base(extra, &["validate"]);
    assert_eq!(out.code, parva_cli::exit::CONTENT, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["error"]["code"], "content.invalid");
    assert_eq!(value["result"]["valid"], false);
    value["result"]["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .filter(|item| item["code"] == "setup.invalid")
        .cloned()
        .collect()
}

#[test]
fn validate_refuses_a_capital_that_is_not_on_the_map() {
    let extra = layer_with(
        "validate_lost_capital",
        r#"
        { "kind": "country", "id": "xyz",
          "data": { "name": "country.xyz.name", "capital": "xyz_nowhere", "treasury": 1,
                    "tax_permille": 100, "armies": 1, "army_strength": 10, "ai": true, "profile": "balanced" } }
        "#,
    );
    let findings = setup_findings(&extra);
    assert_eq!(findings.len(), 1, "{findings:#?}");
    let finding = &findings[0];
    assert_eq!(finding["severity"], "error");
    assert!(
        finding["message"].as_str().unwrap().contains("xyz_nowhere"),
        "{finding}"
    );
    // It points at the definition, like any other diagnostic.
    assert!(
        finding["file"].as_str().unwrap().ends_with("extra.jsonc"),
        "{finding}"
    );
    assert!(finding["line"].is_u64() && finding["column"].is_u64());
    assert!(finding["help"].is_string());

    // `run` stops on the same content, so what validates runs.
    let out = with_base(&extra, &["run", "--headless", "--years", "1"]);
    assert_eq!(document(&out)["error"]["code"], "game.setup_failed");
}

#[test]
fn validate_refuses_the_capital_of_another_country() {
    // `ita_roma` is a province of `ita`.
    let extra = layer_with(
        "validate_foreign_capital",
        r#"
        { "kind": "country", "id": "xyz",
          "data": { "name": "country.xyz.name", "capital": "ita_roma", "treasury": 1,
                    "tax_permille": 100, "armies": 1, "army_strength": 10, "ai": true, "profile": "balanced" } }
        "#,
    );
    let findings = setup_findings(&extra);
    assert_eq!(findings.len(), 1, "{findings:#?}");
    let message = findings[0]["message"].as_str().unwrap();
    assert!(
        message.contains("ita_roma") && message.contains("`ita`"),
        "{message}"
    );

    let out = with_base(&extra, &["run", "--headless", "--years", "1"]);
    let value = document(&out);
    assert_eq!(value["error"]["code"], "game.setup_failed");
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("province of country `ita`"),
        "{value}"
    );
}

#[test]
fn validate_refuses_an_id_that_is_not_a_tag_and_an_event_that_writes_what_it_may_not() {
    let bad_tag = layer_with(
        "validate_bad_tag",
        r#"
        { "kind": "country", "id": "toolong",
          "data": { "name": "country.toolong.name", "capital": "toolong_nowhere", "treasury": 1,
                    "tax_permille": 100, "armies": 1, "army_strength": 10, "ai": true, "profile": "balanced" } }
        "#,
    );
    translate(&bad_tag, &["country-toolong-name"]);
    let findings = setup_findings(&bad_tag);
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert!(
        findings[0]["message"].as_str().unwrap().contains("toolong"),
        "{findings:#?}"
    );
    assert!(findings[0]["help"].as_str().unwrap().contains("four"));

    let cheat = layer_with("validate_unwritable", CHEAT);
    translate(&cheat, &["event-cheat-title"]);
    let out = with_base(&cheat, &["validate"]);
    assert_eq!(out.code, parva_cli::exit::CONTENT, "{}", out.stdout);
    let value = document(&out);
    let diagnostics = value["result"]["diagnostics"]
        .as_array()
        .expect("diagnostics");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
    let message = diagnostics[0]["message"].as_str().unwrap();
    assert!(message.contains("at_war"), "{message}");
    assert!(
        diagnostics[0]["file"]
            .as_str()
            .unwrap()
            .ends_with("extra.jsonc")
    );
}

#[test]
fn every_mistake_is_reported_not_only_the_first() {
    let extra = layer_with(
        "validate_many",
        r#"
        { "kind": "country", "id": "aaa",
          "data": { "name": "country.aaa.name", "capital": "aaa_nowhere", "treasury": 1,
                    "tax_permille": 100, "armies": 1, "army_strength": 10, "ai": true, "profile": "balanced" } },
        { "kind": "country", "id": "bbb",
          "data": { "name": "country.bbb.name", "capital": "fra_paris", "treasury": 1,
                    "tax_permille": 100, "armies": 1, "army_strength": 10, "ai": true, "profile": "balanced" } }
        "#,
    );
    translate(&extra, &["country-aaa-name", "country-bbb-name"]);
    let findings = setup_findings(&extra);
    assert_eq!(findings.len(), 2, "{findings:#?}");
    assert_eq!(
        document(&with_base(&extra, &["validate"]))["result"]["errors"],
        2
    );
}

#[test]
fn the_shipped_content_passes_the_setup_check() {
    let out = sandbox(&["validate", "--format", "json"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["result"]["errors"], 0);
    assert_eq!(value["result"]["warnings"], 0);
    // The test mod only patches the base: no setup problem and no empty layer.
    let mod_out = sandbox(&[
        "validate",
        "--content",
        text(&base_layer()),
        "--content",
        text(&test_mod_layer()),
        "--format",
        "json",
    ]);
    assert_eq!(mod_out.code, 0, "{}", mod_out.stdout);
    assert_eq!(document(&mod_out)["result"]["warnings"], 0);
}

// --- resuming a save ----------------------------------------------------------------

fn fixture(name: &str) -> PathBuf {
    manifest_dir().join("tests/fixtures/m1").join(name)
}

#[test]
fn a_run_resumed_from_a_save_ends_where_the_uninterrupted_run_ends() {
    let dir = scratch("resume");
    let save = dir.join("ten.prvs");
    let first = sandbox(&[
        "run",
        "--years",
        "10",
        "--seed",
        "3",
        "--save-out",
        text(&save),
        "--format",
        "json",
    ]);
    hash_of(&first);
    let resumed = sandbox(&[
        "run",
        "--years",
        "10",
        "--from-save",
        text(&save),
        "--format",
        "json",
    ]);
    let whole = sandbox(&run_args("20", "3"));
    assert_eq!(hash_of(&resumed), hash_of(&whole));
    let value = document(&resumed);
    assert_eq!(value["result"]["start"], "save");
    assert_eq!(value["result"]["start_tick"], ticks_for_years(10));
    assert_eq!(value["result"]["end_tick"], ticks_for_years(20));
    assert_eq!(value["result"]["end_date"], "1420-01-01");
    assert_eq!(value["result"]["seed"], 3, "the seed is the save's");
}

#[test]
fn a_save_from_other_content_resumes_by_its_ids_and_says_so() {
    let dir = scratch("resume_mismatch");
    let save = dir.join("modded.prvs");
    let modded = sandbox(&[
        "run",
        "--years",
        "1",
        "--content",
        text(&base_layer()),
        "--content",
        text(&test_mod_layer()),
        "--save-out",
        text(&save),
        "--format",
        "json",
    ]);
    hash_of(&modded);
    let out = sandbox(&[
        "run",
        "--years",
        "1",
        "--from-save",
        text(&save),
        "--format",
        "json",
    ]);
    // The base content lacks what the mod added, and the save refers to none
    // of it.
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_eq!(document(&out)["result"]["content_changed"], true);
}

#[test]
fn the_m1_archive_is_still_read_and_its_state_resumes() {
    // Written by the M1 binary: `run --years 10 --seed 1 --save-out ... --replay-out ...`.
    let save = fixture("seed1-y10.prvs");
    let header = parva_save::state::read_save_header(&save, &parva_save::Limits::default())
        .expect("the archived save has a readable header");
    assert_eq!(header.game_id, "sandbox");
    assert_eq!(header.seed, 1);
    assert_eq!(header.tick, ticks_for_years(10));
    // M1's golden hash of seed 1 after ten years: what the header says it holds.
    assert_eq!(header.world_hash, 0x81b1_d755_8a76_294d);

    // M2 plays the AI's orders one boundary later, so a fresh run no longer arrives
    // at M1's state: the golden moved on purpose (`tests/golden.rs`).
    let fresh = hash_of(&sandbox(&run_args("10", "1")));
    assert_ne!(fresh, "0x81b1d7558a76294d");

    // The archived state is still valid state: this build loads it and plays on.
    let resumed = sandbox(&[
        "run",
        "--years",
        "10",
        "--from-save",
        text(&save),
        "--format",
        "json",
    ]);
    assert_eq!(resumed.code, 0, "{}", resumed.stdout);
    let value = document(&resumed);
    assert_eq!(value["result"]["start_tick"], ticks_for_years(10));
    assert_eq!(value["result"]["end_tick"], ticks_for_years(20));
}

#[test]
fn the_m1_replay_archive_is_still_read_but_belongs_to_other_content() {
    let replay =
        parva_save::read_replay_file(&fixture("seed1-y10.prvr"), &parva_save::Limits::default())
            .expect("the archived replay is readable");
    assert_eq!(replay.seed, 1);
    assert_eq!(replay.end_tick, ticks_for_years(10));
    assert!(replay.commands.is_empty());
    assert!(replay.derived.is_empty(), "M1 had no internal lane");
    assert_eq!(
        replay.tick_hashes.last().map(|(_, hash)| hash),
        Some(0x81b1_d755_8a76_294d)
    );

    // M2 has other content: a replay is played only on the content it recorded.
    let out = sandbox(&[
        "replay",
        text(&fixture("seed1-y10.prvr")),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, parva_cli::exit::CONTAINER, "{}", out.stdout);
    assert_eq!(document(&out)["error"]["code"], "save.identity_mismatch");
}

// --- the bounds of a run --------------------------------------------------------------

#[test]
fn a_run_length_above_the_bound_is_a_usage_error_before_anything_runs() {
    for (flag, value) in [("--years", "10001"), ("--ticks", "4000001")] {
        let out = sandbox(&["run", flag, value, "--format", "json"]);
        assert_eq!(out.code, parva_cli::exit::USAGE, "{flag} {value}");
        let value = document(&out);
        assert_eq!(value["error"]["code"], "usage.invalid_arguments");
    }
}

/// A namespaced mod names the messages of its definitions itself (their ids, with `:`, could not:
/// a message id has no colon), and `validate` accepts it with them and refuses it without.
#[test]
fn a_namespaced_mod_with_its_own_translations_passes_validate() {
    let dir = layer_with(
        "validate_translated_mod",
        r#"
        { "kind": "modifier", "id": "harbour",
          "data": { "name": "modifier.harbour.name", "amount": "0.05" } },
        { "kind": "event", "id": "regatta",
          "data": { "title": "event.regatta.title", "scope": "actor", "chance": "0.01",
                    "options": [ { "id": "watch", "label": "event.regatta.watch" } ] } }
        "#,
    );
    fs::write(dir.join("layer.jsonc"), r#"{ "namespace": "harbours" }"#).expect("written");

    let untranslated = with_base(&dir, &["validate"]);
    assert_eq!(
        untranslated.code,
        parva_cli::exit::CONTENT,
        "{}",
        untranslated.stdout
    );
    let codes = diagnostic_codes(&document(&untranslated));
    assert!(
        codes.iter().all(|code| code == "content.missing_text_key"),
        "{codes:?}"
    );
    assert_eq!(codes.len(), 3, "{codes:?}");

    translate(
        &dir,
        &[
            "modifier-harbour-name",
            "event-regatta-title",
            "event-regatta-watch",
        ],
    );
    let out = with_base(&dir, &["validate"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["result"]["errors"], 0);
    assert_eq!(value["result"]["warnings"], 0, "{value}");
}
