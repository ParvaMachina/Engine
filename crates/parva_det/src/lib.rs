//! Deterministic foundation of the engine (layer 0).
//!
//! Everything the simulation needs to be bit-identical across operating
//! systems, CPU architectures and thread counts lives here:
//!
//! - [`Fx`]: decimal fixed-point number (`i64`, scale 10^4), saturating,
//!   truncating toward zero.
//! - [`rng`]: stateless counter-based random numbers, `(seed, stream, counter) -> u64`,
//!   plus streams keyed by `(tick, system, entity, purpose)` and weighted picks.
//! - [`collections`]: sorted collections with a reproducible iteration order.
//! - [`StableHasher`]: platform-independent 64-bit hash (XXH64, little-endian).
//! - [`CanonWriter`]: canonical little-endian byte writer, the only sanctioned
//!   way to turn state into bytes for hashing or saving.
//!
//! The crate depends only on `core` and `alloc`, contains no `unsafe` and no
//! floating point.

#![no_std]
#![deny(clippy::float_arithmetic)]

extern crate alloc;

pub mod bytes;
pub mod collections;
pub mod fx;
pub mod hash;
pub mod rng;

pub use bytes::{ByteSink, CanonWriter};
pub use collections::{SortedMap, SortedVec};
pub use fx::{Fx, isqrt_u64, isqrt_u128};
pub use hash::{StableHasher, hash_bytes};
pub use rng::{RngStream, rng_u64, splitmix64_at, stream_for, weighted_index};
