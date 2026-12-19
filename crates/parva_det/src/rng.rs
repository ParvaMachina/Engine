//! Stateless counter-based random numbers.
//!
//! There is no generator state to store, save or share between threads: a draw
//! is a pure function of `(seed, stream, counter)`. Callers pack their own
//! coordinates (tick, system, entity, draw index) into `stream` and `counter`,
//! so the result never depends on call order or thread scheduling.
//!
//! The construction is SplitMix64 (Steele, Lea, Flood; the output function of
//! Vigna's reference implementation): [`splitmix64_at`] returns the `index`-th
//! output of the reference generator seeded with `key`, which is what the
//! published test vectors in `tests/vectors.rs` pin down. [`rng_u64`] derives
//! `key` from `(seed, stream)`.

/// SplitMix64 increment (the golden-ratio gamma).
pub const GOLDEN_GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;

const SEED_TAG: u64 = 0x5345_4544_5F50_4152; // "SEED_PAR"
const STREAM_TAG: u64 = 0x5354_5245_414D_5F50; // "STREAM_P"

/// SplitMix64 output function: a 64-bit bijective avalanche mix.
pub const fn mix64(value: u64) -> u64 {
    let mut z = value;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The `index`-th (zero-based) output of the reference SplitMix64 generator
/// whose seed is `key`.
pub const fn splitmix64_at(key: u64, index: u64) -> u64 {
    mix64(key.wrapping_add(index.wrapping_add(1).wrapping_mul(GOLDEN_GAMMA)))
}

/// Derives the per-stream key. Not symmetric in `seed` and `stream`.
const fn stream_key(seed: u64, stream: u64) -> u64 {
    mix64(mix64(seed ^ SEED_TAG) ^ mix64(stream ^ STREAM_TAG))
}

/// Random 64-bit value for `(seed, stream, counter)`.
///
/// Pure and total: the same arguments give the same value on every platform.
pub const fn rng_u64(seed: u64, stream: u64, counter: u64) -> u64 {
    splitmix64_at(stream_key(seed, stream), counter)
}
