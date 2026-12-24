//! Replays the committed fuzz corpus on the stable toolchain, through the same harness the fuzz
//! target runs (`fuzz/src/expression.rs`), so that an input which once failed stays fixed.
//!
//! `cargo test --test fuzz_corpus -- --ignored` writes the seed inputs into `fuzz/corpus`.

#[path = "../../../fuzz/src/corpus.rs"]
mod corpus;
#[allow(dead_code)]
#[path = "../../../fuzz/src/expression.rs"]
mod harness;

#[test]
fn the_corpus_replays() {
    corpus::replay("expression", |data| {
        harness::run(data);
    });
}

/// The seeds are made by the code under test: one that is refused means the harness no longer
/// reaches past the first checks.
#[test]
fn every_seed_compiles() {
    corpus::check_seeds("expression", "seed-", harness::seeds(), |name, data| {
        assert!(harness::run(data), "{name}");
    });
}

#[test]
#[ignore = "rewrites fuzz/corpus"]
fn write_seeds() {
    corpus::write("expression", harness::seeds());
}
