//! Simulation core.
//!
//! Skeleton only: tables, the tick scheduler and the command pipeline arrive in
//! M1. The crate root already enforces the determinism rules of ADR-010: no
//! floating-point arithmetic here, and `clippy.toml` bans `f32`, `f64`,
//! `HashMap`, `HashSet`, `Instant` and `SystemTime`.

#![deny(clippy::float_arithmetic)]

// Declares the layer 1 -> layer 0 edge that `cargo xtask check-layers` verifies.
use parva_det as _;
