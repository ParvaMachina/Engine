//! Replays the committed fuzz corpus on the stable toolchain, through the same harness the fuzz
//! target runs (`fuzz/src/content.rs`), so that an input which once failed stays fixed.
//!
//! `cargo test --test fuzz_corpus -- --ignored` writes the seed inputs into `fuzz/corpus`.

use parva_content::BundleError;

#[path = "../../../fuzz/src/corpus.rs"]
mod corpus;
#[allow(dead_code)]
#[path = "../../../fuzz/src/content.rs"]
mod harness;

#[test]
fn the_corpus_replays() {
    corpus::replay("content", |data| {
        harness::run(data);
    });
}

/// The seeds are made by the code under test: one that is refused means the harness no longer
/// reaches past the first checks.
#[test]
fn every_seed_builds() {
    corpus::check_seeds("content", "seed-", harness::seeds(), |name, data| {
        assert!(harness::run(data), "{name}");
    });
}

/// A mutated file no longer matches the fingerprint of its bundle. Mode `R` seals it again, so the
/// mutation gets built; without that the content target never leaves `decode`.
#[test]
fn a_mutated_bundle_gets_past_the_fingerprint_when_resealed() {
    let (_, mut data) = harness::seeds()
        .into_iter()
        .find(|(name, _)| *name == "seed-bundle-reseal")
        .unwrap();
    let at = data
        .windows(8)
        .position(|bytes| bytes == b"Sylvania")
        .unwrap();
    data[at + 7] = b'o';
    assert!(harness::open_bundle(&data).unwrap().is_ok());
    assert!(harness::run(&data));
    data[0] = b'B';
    assert_eq!(
        harness::open_bundle(&data).unwrap(),
        Err(BundleError::FingerprintMismatch)
    );
}

#[test]
#[ignore = "rewrites fuzz/corpus"]
fn write_seeds() {
    corpus::write("content", harness::seeds());
}
