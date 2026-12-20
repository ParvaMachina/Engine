//! Fuzzing of the parsers and decoders that read untrusted bytes: the save container, the replay
//! container, the `.pmap` map format, content JSONC with layer merging, and the expression
//! parser with its type checker.
//!
//! This crate is the home of helpers shared by the targets. The targets themselves are
//! `fuzz_targets/*.rs` binaries run by `cargo fuzz`, which needs a pinned nightly toolchain and
//! therefore lives outside the root workspace (see `Cargo.toml`).
