//! Save and load (ADR-018): a game saved at fifty years and loaded again plays on
//! to the same hundredth year as one that never stopped.

mod common;

use common::*;
use parva_cli::{Game, SimStart};
use parva_save::{
    Expect, Limits, SaveIdentity, SaveOptions, SimResume, encode_sim, load_save, load_save_file,
    read_save_header,
};
use parva_sim::{EventKind, Sim};
use sandbox::SandboxGame;

fn identity(db: &parva_content::ContentDb) -> SaveIdentity {
    SaveIdentity {
        game_id: SandboxGame.id().to_owned(),
        game_version: SandboxGame.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: SandboxGame.map_fingerprint(),
    }
}

fn expect(db: &parva_content::ContentDb) -> Expect {
    Expect {
        game_id: Some(SandboxGame.id().to_owned()),
        content_fingerprint: Some(*db.fingerprint().as_bytes()),
        map_fingerprint: Some(SandboxGame.map_fingerprint()),
    }
}

/// Builds a simulation around a loaded save and restores what lives outside the world.
fn resume(db: &parva_content::ContentDb, loaded: parva_save::LoadedSave) -> Sim {
    let mut sim = SandboxGame
        .build_sim(
            db,
            loaded.resume.seed,
            SimStart::Loaded {
                world: loaded.world,
            },
        )
        .expect("the loaded world builds a simulation");
    loaded.resume.apply_to(&mut sim);
    sim
}

#[test]
fn a_game_saved_after_fifty_years_plays_on_to_the_same_hundredth_year() {
    let db = base_db();
    let mut original = new_sim(&db, SEED);
    original
        .run_until(ticks_for_years(50))
        .expect("fifty years run");
    // Save on the first day from the fiftieth year on that has events waiting in
    // the queue, so the save has to carry them over.
    while original.world().events().is_empty() {
        original.step().expect("the days run");
        assert!(
            original.tick() < ticks_for_years(51),
            "no event was scheduled in the fiftieth year"
        );
    }
    let saved_tick = original.tick();
    let saved_hash = original.world().hash();

    let registry = SandboxGame.table_registry().expect("the registry builds");
    let bytes = encode_sim(
        &original,
        &identity(&db),
        &registry,
        &SaveOptions::default(),
    )
    .expect("the save encodes");
    let loaded =
        load_save(bytes, &registry, &expect(&db), &Limits::default()).expect("the save loads");
    assert_eq!(loaded.header.tick, saved_tick);
    assert_eq!(loaded.header.world_hash, saved_hash);
    assert_eq!(loaded.header.seed, SEED);
    assert_eq!(
        loaded.world.hash(),
        saved_hash,
        "the restored world hashes as the saved one did"
    );
    assert_eq!(loaded.resume, SimResume::of(&original));

    let mut loaded_sim = resume(&db, loaded);
    assert_eq!(loaded_sim.tick(), saved_tick);

    // The original never stopped; the loaded one starts again from the save.
    original
        .run_until(ticks_for_years(100))
        .expect("the second half runs");
    loaded_sim
        .run_until(ticks_for_years(100))
        .expect("the second half runs after loading");
    assert_eq!(
        loaded_sim.world().hash(),
        original.world().hash(),
        "loaded {:#018x}, uninterrupted {:#018x}",
        loaded_sim.world().hash(),
        original.world().hash()
    );
    assert_eq!(
        loaded_sim.world().table_hashes(),
        original.world().table_hashes()
    );
    // Every tick after the save hashed alike, not just the last.
    let after_save = |sim: &Sim| -> Vec<(u64, u64)> {
        sim.hash_log()
            .entries()
            .iter()
            .filter(|entry| entry.tick >= saved_tick)
            .map(|entry| (entry.tick, entry.hash))
            .collect()
    };
    assert_eq!(after_save(&loaded_sim), after_save(&original));
}

#[test]
fn a_save_written_by_the_command_line_loads_and_plays_on() {
    let dir = scratch("save_cli");
    let file = dir.join("fifty.prvs");
    let out = sandbox(&[
        "run",
        "--headless",
        "--years",
        "50",
        "--seed",
        "1",
        "--save-out",
        text(&file),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["result"]["files"][0]["kind"], "save");

    let db = base_db();
    let registry = SandboxGame.table_registry().expect("the registry builds");
    let header = read_save_header(&file, &Limits::default()).expect("the header reads");
    assert_eq!(header.game_id, "sandbox");
    assert_eq!(header.tick, ticks_for_years(50));
    assert_eq!(
        header.content_fingerprint,
        *db.fingerprint().as_bytes(),
        "the save names the content it was made with"
    );
    assert_eq!(header.map_fingerprint, SandboxGame.map_fingerprint());

    let loaded =
        load_save_file(&file, &registry, &expect(&db), &Limits::default()).expect("the file loads");
    let mut sim = resume(&db, loaded);
    sim.run_until(ticks_for_years(100))
        .expect("the second half runs");

    let mut uninterrupted = new_sim(&db, SEED);
    uninterrupted
        .run_until(ticks_for_years(100))
        .expect("a century runs");
    assert_eq!(sim.world().hash(), uninterrupted.world().hash());
}

#[test]
fn a_save_does_not_load_into_other_content() {
    let db = base_db();
    let other = mod_db();
    let mut sim = new_sim(&db, SEED);
    sim.run_until(ticks_for_years(2)).expect("two years run");
    let registry = SandboxGame.table_registry().expect("the registry builds");
    let bytes = encode_sim(&sim, &identity(&db), &registry, &SaveOptions::default())
        .expect("the save encodes");

    // The loader refuses it when it is told which content to expect...
    let refused = load_save(
        bytes.clone(),
        &registry,
        &expect(&other),
        &Limits::default(),
    );
    assert!(refused.is_err(), "a save of other content must not load");

    // The loader is the one that checks: the save's header names the content and
    // the map it was made on. A world that got past it runs on the content the
    // simulation is built with, as resources are bound at build time and are no
    // part of the world.
    let loaded = load_save(bytes, &registry, &Expect::default(), &Limits::default())
        .expect("the save loads when nothing is expected");
    let mut sim = SandboxGame
        .build_sim(
            &other,
            SEED,
            SimStart::Loaded {
                world: loaded.world,
            },
        )
        .expect("the game does not second-guess the loader");
    let snapshot = sim.snapshot();
    let fingerprints = snapshot.resource_fingerprints();
    let content = fingerprints
        .iter()
        .find(|(name, _)| *name == "sandbox.content")
        .expect("the content is a resource");
    assert_eq!(content.1, *other.fingerprint().as_bytes());
    sim.step().expect("a day runs on the new content");
}

#[test]
fn a_damaged_save_is_refused_without_a_panic() {
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    sim.run_until(ticks_for_years(1)).expect("a year runs");
    let registry = SandboxGame.table_registry().expect("the registry builds");
    let bytes = encode_sim(&sim, &identity(&db), &registry, &SaveOptions::default())
        .expect("the save encodes");

    let mut flipped = bytes.clone();
    let middle = flipped.len() / 2;
    flipped[middle] ^= 0x5a;
    assert!(load_save(flipped, &registry, &Expect::default(), &Limits::default()).is_err());

    let truncated = bytes[..bytes.len() / 3].to_vec();
    assert!(load_save(truncated, &registry, &Expect::default(), &Limits::default()).is_err());
}

/// The AI's orders wait one tick boundary in the world's event queue, so a save
/// taken in between carries them: the game it resumes is the one that never stopped.
#[test]
fn a_save_taken_while_ai_orders_wait_for_their_boundary_plays_on_the_same() {
    let db = base_db();
    let mut original = new_sim(&db, SEED);
    original.run_until(ticks_for_years(1)).expect("a year runs");
    let waiting = |sim: &Sim| {
        sim.world()
            .events()
            .iter()
            .any(|event| event.kind == EventKind::INTERNAL_COMMAND)
    };
    while !waiting(&original) {
        original.step().expect("the days run");
        assert!(original.tick() < ticks_for_years(2), "the AI never asked");
    }
    let logged = original.command_log().len();
    let registry = SandboxGame.table_registry().expect("the registry builds");
    let bytes = encode_sim(
        &original,
        &identity(&db),
        &registry,
        &SaveOptions::default(),
    )
    .expect("the save encodes");
    let loaded =
        load_save(bytes, &registry, &expect(&db), &Limits::default()).expect("the save loads");
    assert!(
        loaded
            .world
            .events()
            .iter()
            .any(|event| event.kind == EventKind::INTERNAL_COMMAND),
        "the waiting orders came back with the world"
    );
    let mut resumed = resume(&db, loaded);

    original
        .run_until(ticks_for_years(3))
        .expect("the original plays on");
    resumed
        .run_until(ticks_for_years(3))
        .expect("the resumed game plays on");
    assert_eq!(original.world().hash(), resumed.world().hash());
    assert_eq!(
        &original.command_log().records()[logged..],
        resumed.command_log().records(),
        "the orders that were waiting in the save ran after the load"
    );
}
