//! Invariant hook: cheap consistency checks the simulation runs on itself.
//!
//! An [`Invariant`] is a named check over the whole world ("no negative
//! population", "every army has a living owner"). The tick runs them every
//! `invariant_interval` ticks (see [`SimConfig`](crate::SimConfig)); a failure
//! halts the simulation with the invariant's name and message, before the
//! corrupted state is hashed into a log or saved.
//!
//! A simulation with a [ledger](crate::ledger) also has the two invariants of
//! its books, `ledger.conservation` and `ledger.lines`, checked before the
//! others.

use crate::ledger::Ledger;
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
    /// The balances whose books are checked.
    ledger: Option<Ledger>,
}

/// The name of the invariant that every unit adds up to zero.
pub const LEDGER_CONSERVATION: &str = "ledger.conservation";
/// The name of the invariant that opening balances and lines make the balance.
pub const LEDGER_LINES: &str = "ledger.lines";

impl InvariantRegistry {
    /// No invariants.
    pub fn new() -> InvariantRegistry {
        InvariantRegistry::default()
    }

    /// Registers an invariant; `false` (and nothing registered) when the name is taken.
    pub fn add(&mut self, invariant: Invariant) -> bool {
        if [LEDGER_CONSERVATION, LEDGER_LINES].contains(&invariant.name)
            || self.items.iter().any(|item| item.name == invariant.name)
        {
            return false;
        }
        self.items.push(invariant);
        true
    }

    /// Checks the books of `ledger` from now on; the tables of a second call
    /// join those of the first.
    pub fn add_ledger(&mut self, ledger: Ledger) {
        match self.ledger.as_mut() {
            Some(known) => known.merge(ledger),
            None => self.ledger = Some(ledger),
        }
    }

    /// The balances whose books are checked.
    pub fn ledger(&self) -> Option<&Ledger> {
        self.ledger.as_ref()
    }

    /// Number of invariants, the two of a ledger aside.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether there is nothing to check.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.ledger.is_none()
    }

    /// Runs every invariant; stops at the first violation.
    pub fn check(&self, world: &World) -> Result<(), InvariantViolation> {
        if let Some(ledger) = &self.ledger {
            let violation = |name| move |message| InvariantViolation { name, message };
            ledger
                .check_conservation(world)
                .map_err(violation(LEDGER_CONSERVATION))?;
            ledger.check_lines(world).map_err(violation(LEDGER_LINES))?;
        }
        for item in &self.items {
            (item.check)(world).map_err(|message| InvariantViolation {
                name: item.name,
                message,
            })?;
        }
        Ok(())
    }
}
