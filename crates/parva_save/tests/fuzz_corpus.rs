//! Replays the committed fuzz corpus on the stable toolchain, through the same harness the fuzz
//! target runs (`fuzz/src/save.rs`), so that an input which once failed stays fixed.
//!
//! `cargo test --test fuzz_corpus -- --ignored` writes the seed inputs into `fuzz/corpus`.

#[path = "../../../fuzz/src/corpus.rs"]
mod corpus;
#[allow(dead_code)]
#[path = "../../../fuzz/src/save.rs"]
mod harness;

#[test]
fn the_save_corpus_replays() {
    corpus::replay("save_container", |data| {
        harness::run_save(data);
    });
}

#[test]
fn the_replay_corpus_replays() {
    corpus::replay("replay", |data| {
        harness::run_replay(data);
    });
}

/// The seeds are made by the code under test: one that is refused means the harness no longer
/// reaches past the first checks.
#[test]
fn every_save_seed_loads_in_each_game() {
    let all = harness::SaveOutcome {
        current: true,
        reordered: true,
        migrated: true,
    };
    corpus::check_seeds(
        "save_container",
        "seed-",
        harness::save_seeds(),
        |name, data| assert_eq!(harness::run_save(data), all, "{name}"),
    );
}

#[test]
fn a_save_without_option_ids_is_refused_by_changed_content() {
    let own_game_only = harness::SaveOutcome {
        current: true,
        reordered: false,
        migrated: false,
    };
    corpus::check_seeds(
        "save_container",
        "reject-",
        harness::save_rejects(),
        |name, data| assert_eq!(harness::run_save(data), own_game_only, "{name}"),
    );
}

#[test]
fn every_replay_seed_reproduces() {
    let all = harness::ReplayOutcome {
        decoded: true,
        verified: true,
    };
    corpus::check_seeds("replay", "seed-", harness::replay_seeds(), |name, data| {
        assert_eq!(harness::run_replay(data), all, "{name}");
        let replay = harness::open_replay(data).unwrap();
        assert!(!replay.derived.is_empty(), "{name}: no derived command");
        if name.contains("seed-swaps") {
            assert!(!replay.swaps.is_empty(), "{name}: no content swap");
            assert!(!replay.contents.is_empty(), "{name}: no embedded content");
        }
    });
}

#[test]
#[ignore = "rewrites fuzz/corpus"]
fn write_seeds() {
    corpus::write("save_container", harness::save_seeds());
    corpus::write("save_container", harness::save_rejects());
    corpus::write("replay", harness::replay_seeds());
}
