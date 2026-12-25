//! Model Context Protocol server over stdio: the protocol and the interface a tool
//! implements (ADR-028).
//!
//! The crate depends on no other crate of the workspace. `parva_cli` depends on it, so that a
//! game binary can offer the server as one of its commands. Nothing of the engine or of a game
//! depends on an MCP client or on a language model service.
//!
//! The crate has no public items yet.

// Keeps the unused dependency lint quiet until the protocol uses these crates.
use schemars as _;
use thiserror as _;
use tracing as _;
