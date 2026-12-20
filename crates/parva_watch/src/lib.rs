//! Polling file watcher for development-mode reload.
//!
//! The watcher walks a set of roots on a fixed interval and reports a file as changed once its
//! length and modification time have stayed the same for one further interval, so an editor's
//! save-and-rename noise is reported once. It uses the standard library only, behaves the same
//! on every operating system and works on bind mounts where file system events are lost.
//!
//! This crate sits outside the simulation layers on purpose: it reads wall-clock file times,
//! which must never reach deterministic code, so `cargo xtask check-layers` rejects any layer
//! 0-3 crate that depends on it. The layer 4 crates wire it to shader, UI and content reload.
