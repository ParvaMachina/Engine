//! Sandbox Realm: the minimal reference game that drives the engine.
//!
//! The simulation ([`sim`]) is always built; the windowed client ([`client`]) sits behind the
//! `client` feature so that `--no-default-features` stays free of every presentation crate.
//! [`SandboxGame`] is what the command line of the `sandbox` binary and the tests run.

pub mod sim;

#[cfg(feature = "client")]
pub mod client;

pub use sim::SandboxGame;
