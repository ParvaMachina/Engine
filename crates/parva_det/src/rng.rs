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

const TICK_TAG: u64 = 0x5449_434B_5F50_4152; // "TICK_PAR"
const SYSTEM_TAG: u64 = 0x5359_535F_5F50_4152; // "SYS__PAR"
const ENTITY_TAG: u64 = 0x454E_545F_5F50_4152; // "ENT__PAR"
const PURPOSE_TAG: u64 = 0x5055_5250_5F50_4152; // "PURP_PAR"

/// Packs the simulation coordinates of a random draw into one `stream` value.
///
/// A draw is identified by *when* (`tick`), *who asks* (`system`), *about what*
/// (`entity`, a raw row id or any stable `u64`) and *why* (`purpose`, so one
/// system can take independent draws for the same entity). The fold is
/// order-sensitive: swapping two coordinates gives a different stream.
pub const fn stream_for(tick: u64, system: u32, entity: u64, purpose: u32) -> u64 {
    let mut key = mix64(tick ^ TICK_TAG);
    key = mix64(key ^ mix64(system as u64 ^ SYSTEM_TAG));
    key = mix64(key ^ mix64(entity ^ ENTITY_TAG));
    mix64(key ^ mix64(purpose as u64 ^ PURPOSE_TAG))
}

/// A sequence of draws for one `(tick, system, entity, purpose)` key.
///
/// The only state is a counter, so a stream can be rebuilt anywhere from its
/// key and replayed to the same values; nothing needs to be saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RngStream {
    seed: u64,
    stream: u64,
    counter: u64,
}

impl RngStream {
    /// Stream for the given world `seed` and draw coordinates, counter at zero.
    pub const fn new(seed: u64, tick: u64, system: u32, entity: u64, purpose: u32) -> Self {
        RngStream {
            seed,
            stream: stream_for(tick, system, entity, purpose),
            counter: 0,
        }
    }

    /// Number of draws taken so far.
    pub const fn counter(&self) -> u64 {
        self.counter
    }

    /// Next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        let value = rng_u64(self.seed, self.stream, self.counter);
        self.counter = self.counter.wrapping_add(1);
        value
    }

    /// Uniform value in `0..bound` without modulo bias (`0` when `bound` is `0`).
    ///
    /// Rejection sampling: the number of draws consumed depends only on the
    /// stream, so replays stay in step.
    pub fn next_below(&mut self, bound: u64) -> u64 {
        if bound == 0 {
            return 0;
        }
        let limit = (u64::MAX / bound) * bound;
        loop {
            let value = self.next_u64();
            if value < limit {
                return value % bound;
            }
        }
    }

    /// `true` with probability `numerator / denominator` (`false` when the
    /// denominator is `0`, `true` when `numerator >= denominator`).
    pub fn chance(&mut self, numerator: u64, denominator: u64) -> bool {
        if denominator == 0 {
            return false;
        }
        if numerator >= denominator {
            return true;
        }
        self.next_below(denominator) < numerator
    }

    /// Uniform value in `0..bound` for a bound wider than 64 bits (`0` when
    /// `bound` is `0`). Bounds that fit 64 bits take exactly the draws of
    /// [`next_below`](RngStream::next_below).
    ///
    /// Rejection sampling over two 64-bit draws per attempt, so the number of
    /// draws consumed depends only on the stream.
    pub fn next_below_wide(&mut self, bound: u128) -> u128 {
        if let Ok(narrow) = u64::try_from(bound) {
            return u128::from(self.next_below(narrow));
        }
        let limit = (u128::MAX / bound) * bound;
        loop {
            let high = u128::from(self.next_u64());
            let low = u128::from(self.next_u64());
            let value = (high << 64) | low;
            if value < limit {
                return value % bound;
            }
        }
    }

    /// Picks an index with probability proportional to its weight.
    ///
    /// Entries with weight `0` are never picked, and `None` is returned when
    /// the total weight is `0` (including an empty slice), without consuming a
    /// draw. The pick is the first index whose running total exceeds a uniform
    /// value below the grand total, so the order of `weights` is part of the
    /// result: keep it stable.
    pub fn next_weighted(&mut self, weights: &[u64]) -> Option<usize> {
        let total: u128 = weights.iter().map(|&weight| u128::from(weight)).sum();
        if total == 0 {
            return None;
        }
        let target = self.next_below_wide(total);
        let mut running: u128 = 0;
        for (index, &weight) in weights.iter().enumerate() {
            running += u128::from(weight);
            if target < running {
                return Some(index);
            }
        }
        // `target < total`, so the loop always returns; kept total for safety.
        None
    }

    /// Uniform fixed-point value in `[0, 1)`, in steps of `0.0001`.
    pub fn next_unit(&mut self) -> crate::fx::Fx {
        // The bound is the scale (10^4), so the cast is lossless.
        crate::fx::Fx::from_raw(self.next_below(crate::fx::SCALE as u64) as i64)
    }
}

/// Weighted pick for the draw `(seed, stream, counter)`: a pure function, so the
/// same coordinates and weights always give the same index on every platform.
/// See [`RngStream::next_weighted`] for the rules (zero weights, empty input).
pub fn weighted_index(seed: u64, stream: u64, counter: u64, weights: &[u64]) -> Option<usize> {
    RngStream {
        seed,
        stream,
        counter,
    }
    .next_weighted(weights)
}
