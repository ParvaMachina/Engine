//! Invariant hook: cheap consistency checks the simulation runs on itself.
//!
//! An [`Invariant`] is a named check over the whole world ("no negative
//! population", "every army has a living owner"). The tick runs them every
//! `invariant_interval` ticks (see [`SimConfig`](crate::SimConfig)); a failure
//! halts the simulation with the invariant's name and message, before the
//! corrupted state is hashed into a log or saved.

use crate::world::World;

/// A check over the world. `Err` carries what is wrong.
pub type InvariantFn = fn(&World) -> Result<(), String>;

/// A named invariant.
#[derive(Clone, Copy, Debug)]
pub struct Invariant {
    name: &'static str,
    check: InvariantFn,
}

impl Invariant {
    /// Invariant `name` checked by `check`.
    pub const fn new(name: &'static str, check: InvariantFn) -> Invariant {
        Invariant { name, check }
    }

    /// Its name.
    pub const fn name(&self) -> &'static str {
        self.name
    }
}

/// An invariant failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invariant `{name}` violated: {message}")]
pub struct InvariantViolation {
    /// The invariant.
    pub name: &'static str,
    /// What is wrong.
    pub message: String,
}

/// The registered invariants, checked in registration order.
#[derive(Clone, Debug, Default)]
pub struct InvariantRegistry {
    items: Vec<Invariant>,
}

impl InvariantRegistry {
    /// No invariants.
    pub fn new() -> InvariantRegistry {
        InvariantRegistry::default()
    }

    /// Registers an invariant; `false` (and nothing registered) when the name is taken.
    pub fn add(&mut self, invariant: Invariant) -> bool {
        if self.items.iter().any(|item| item.name == invariant.name) {
            return false;
        }
        self.items.push(invariant);
        true
    }

    /// Number of invariants.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether none is registered.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Runs every invariant; stops at the first violation.
    pub fn check(&self, world: &World) -> Result<(), InvariantViolation> {
        for item in &self.items {
            (item.check)(world).map_err(|message| InvariantViolation {
                name: item.name,
                message,
            })?;
        }
        Ok(())
    }
}
