//! Stress world: a synthetic game that measures the engine at scale.
//!
//! It is not a game to play. Its purpose is to load the engine with far more rows than the
//! reference game has, so that the cost of a tick can be measured. It is headless: it depends
//! on no presentation crate. The code here is simulation code and keeps the determinism rules
//! of ADR-010.
//!
//! The crate has no public items yet.

#![deny(clippy::float_arithmetic)]

// Keeps the unused dependency lint quiet until the world is bound to the command line.
use parva_cli as _;
