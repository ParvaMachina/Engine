//! The mod layer (ADR-017): a test mod patches definitions of the base content;
//! the patched values reach the compiled content, change its fingerprint, drive
//! the simulation, and are named in the header of a save.

mod common;

use common::*;
use parva_cli::Game;
use parva_save::{Expect, Limits, load_save_file, read_save_header};
use sandbox::SandboxGame;
use serde_json::json;

fn data(db: &parva_content::ContentDb, kind: &str, id: &str) -> serde_json::Value {
    db.kind(kind)
        .unwrap_or_else(|| panic!("no kind `{kind}`"))
        .by_id(id)
        .unwrap_or_else(|| panic!("no {kind} `{id}`"))
        .data()
        .clone()
}

#[test]
fn the_test_mod_patches_definitions_of_the_base_layer() {
    let base = base_db();
    let modded = mod_db();

    assert_eq!(base.layers(), ["base"]);
    assert_eq!(modded.layers(), ["base", "test_mod"]);

    // The patched values changed...
    assert_eq!(data(&base, "country", "ita")["treasury"], json!(150));
    assert_eq!(data(&modded, "country", "ita")["treasury"], json!(500));
    assert_eq!(
        data(&base, "event", "harvest_failure")["chance"],
        json!("0.03")
    );
    assert_eq!(
        data(&modded, "event", "harvest_failure")["chance"],
        json!("0.12")
    );
    // ...and the rest of those definitions did not.
    let mut patched = data(&modded, "country", "ita");
    patched["treasury"] = json!(150);
    assert_eq!(patched, data(&base, "country", "ita"));
    assert_eq!(
        data(&base, "country", "fra"),
        data(&modded, "country", "fra")
    );

    // The mod adds one modifier, named in its namespace; nothing else.
    assert!(
        modded
            .kind("modifier")
            .is_some_and(|table| table.by_id("test_mod:golden_age").is_some())
    );
    assert_eq!(
        base.kind("modifier").map(|table| table.len() + 1),
        modded.kind("modifier").map(|table| table.len())
    );
    for kind in ["country", "event", "recurring_action"] {
        assert_eq!(
            base.kind(kind).map(|table| table.len()),
            modded.kind(kind).map(|table| table.len()),
            "{kind}"
        );
    }

    // A patched value is a different content.
    assert_ne!(base.fingerprint(), modded.fingerprint());
}

#[test]
fn the_simulation_runs_on_the_patched_values() {
    let base = base_db();
    let modded = mod_db();
    let base_sim = new_sim(&base, SEED);
    let modded_sim = new_sim(&modded, SEED);

    let treasury = |sim: &parva_sim::Sim| {
        let snapshot = sim.snapshot();
        let ita = country(&snapshot, "ita");
        snapshot
            .table::<sandbox::sim::tables::CountryTable>()
            .and_then(|countries| countries.get_treasury(ita))
            .expect("the treasury of Italy")
    };
    assert_eq!(treasury(&base_sim), parva_det::Fx::from_int(150));
    assert_eq!(treasury(&modded_sim), parva_det::Fx::from_int(500));

    let (mut base_sim, mut modded_sim) = (base_sim, modded_sim);
    base_sim
        .run_until(ticks_for_years(5))
        .expect("five years run");
    modded_sim
        .run_until(ticks_for_years(5))
        .expect("five years run");
    assert_ne!(base_sim.world().hash(), modded_sim.world().hash());
}

#[test]
fn the_save_header_names_the_modded_content() {
    let dir = scratch("mod_save");
    let base = text(&base_layer()).to_owned();
    let layer = text(&test_mod_layer()).to_owned();
    let file = dir.join("modded.prvs");

    let out = sandbox(&[
        "run",
        "--headless",
        "--years",
        "2",
        "--seed",
        "1",
        "--content",
        &base,
        "--content",
        &layer,
        "--save-out",
        text(&file),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    let modded = mod_db();
    assert_eq!(
        value["result"]["content"]["layers"],
        json!(["base", "test_mod"])
    );
    assert_eq!(
        value["result"]["content"]["fingerprint"],
        modded.fingerprint().to_hex()
    );

    let header = read_save_header(&file, &Limits::default()).expect("the header reads");
    assert_eq!(header.content_fingerprint, *modded.fingerprint().as_bytes());
    assert_ne!(
        header.content_fingerprint,
        *base_db().fingerprint().as_bytes(),
        "the header tells the modded content from the base"
    );

    // A game on the base content sees that the save is of other content and
    // follows its ids; one on the mod's content loads it as it is.
    for (db, other) in [(base_db(), true), (modded, false)] {
        let registry = SandboxGame
            .content_registry(&db)
            .expect("the registry builds");
        let expect = Expect {
            content_fingerprint: Some(*db.fingerprint().as_bytes()),
            ..Expect::default()
        };
        let loaded =
            load_save_file(&file, &registry, &expect, &Limits::default()).expect("the save loads");
        assert_eq!(loaded.migration.is_some(), other);
    }
}

#[test]
fn validate_accepts_the_layered_content() {
    let base = text(&base_layer()).to_owned();
    let layer = text(&test_mod_layer()).to_owned();
    let out = sandbox(&[
        "validate",
        "--content",
        &base,
        "--content",
        &layer,
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["result"]["valid"], true);
    assert_eq!(value["result"]["errors"], 0);
}
