//! Fuzzing of the parsers and decoders that read untrusted bytes: the save container, the replay
//! container, the `.pmap` map format, content JSONC with layer merging, and the expression
//! parser with its type checker.
//!
//! Each module is the harness of one format: what a target does with the bytes it is given, the
//! invariants it asserts when they are accepted, and the valid inputs the corpus is seeded with.
//! The targets (`fuzz_targets/*.rs`) are one line each. The same module files are also compiled,
//! through `#[path]`, into the `fuzz_corpus` test of the crate they exercise, so that the corpus
//! is replayed on the stable toolchain by the ordinary `cargo test`. A module therefore uses only
//! dependencies that its crate has too.
//!
//! This crate lives outside the root workspace (see `Cargo.toml`): `cargo fuzz` needs a pinned
//! nightly toolchain.

#![forbid(unsafe_code)]

pub mod content;
pub mod expression;
pub mod map;
pub mod save;
