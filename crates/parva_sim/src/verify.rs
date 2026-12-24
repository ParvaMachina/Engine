//! Cache verification (a development-mode tool).
//!
//! The engine and its games keep caches whose only job is speed: the incremental
//! hash, reverse indexes, a rule cache, a path cache. Each is correct when it
//! gives what recomputing from scratch would. With verification on
//! ([`Sim::set_cache_verification`](crate::Sim::set_cache_verification)) the tick
//! recomputes every cache from scratch every N ticks and compares:
//!
//! - **the incremental hash.** Every chunk caches its hash and every column its
//!   Merkle root. A column whose cached root differs from the one recomputed from
//!   its cells is named, table and column;
//! - **the caches a game registers** ([`Verifiable`], [`SimBuilder::add_verifiable`](crate::SimBuilder::add_verifiable)):
//!   a function of the world that recomputes one cache and returns what differs.
//!   A cache that lives in a [resource](crate::resource) is reached through the
//!   world.
//!
//! A mismatch is a [`TickError::CacheMismatch`](crate::TickError::CacheMismatch):
//! it halts the simulation like any failed tick, because a cache that lies is a
//! determinism bug. Verification reads the world and changes nothing; the state
//! and its hash are the same with it on and off.

use crate::column::AnyColumn;
use crate::reflect::ColumnMeta;
use crate::visit::TableVisitor;
use crate::world::World;

/// Recomputes one cache from `world` and compares it with the cache. `Err`
/// carries what differs.
pub type VerifyFn = fn(&World) -> Result<(), String>;

/// A cache that can prove itself, registered with
/// [`SimBuilder::add_verifiable`](crate::SimBuilder::add_verifiable).
#[derive(Clone, Copy, Debug)]
pub struct Verifiable {
    name: &'static str,
    check: VerifyFn,
}

impl Verifiable {
    /// A cache called `name`, checked by `check`.
    pub fn new(name: &'static str, check: VerifyFn) -> Verifiable {
        Verifiable { name, check }
    }

    /// The cache's name.
    pub fn name(&self) -> &'static str {
        self.name
    }
}

/// A cache that disagrees with its recomputation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheMismatch {
    /// The cache: `engine.hash`, or the name a game registered.
    pub cache: String,
    /// What differs.
    pub detail: String,
}

/// The registered caches and the schedule of the check.
#[derive(Clone, Debug, Default)]
pub(crate) struct Verification {
    every: u64,
    caches: Vec<Verifiable>,
}

impl Verification {
    pub(crate) fn add(&mut self, cache: Verifiable) -> bool {
        if self.caches.iter().any(|known| known.name == cache.name) {
            return false;
        }
        self.caches.push(cache);
        true
    }

    pub(crate) fn set_every(&mut self, every: u64) {
        self.every = every;
    }

    pub(crate) fn every(&self) -> u64 {
        self.every
    }

    /// Whether a check is due once the world has completed `ticks` ticks.
    pub(crate) fn due(&self, ticks: u64) -> bool {
        self.every != 0 && ticks.is_multiple_of(self.every)
    }

    pub(crate) fn check(&self, world: &World) -> Result<(), CacheMismatch> {
        check_hash(world)?;
        for cache in &self.caches {
            (cache.check)(world).map_err(|detail| CacheMismatch {
                cache: cache.name.to_owned(),
                detail,
            })?;
        }
        Ok(())
    }
}

/// Compares every cached column root with the one recomputed from the cells.
pub(crate) fn check_hash(world: &World) -> Result<(), CacheMismatch> {
    if world.hash() == world.hash_from_scratch() {
        return Ok(());
    }
    // Name the culprit.
    for name in world.table_names() {
        let Some(table) = world.any_table(name) else {
            continue;
        };
        let mut roots = RootCheck { wrong: None };
        table.visit_dyn(&mut roots);
        if let Some(column) = roots.wrong {
            return Err(CacheMismatch {
                cache: "engine.hash".to_owned(),
                detail: format!("the cached hash of column `{name}.{column}` is stale"),
            });
        }
    }
    Err(CacheMismatch {
        cache: "engine.hash".to_owned(),
        detail: "the world hash differs from the one recomputed from the cells".to_owned(),
    })
}

struct RootCheck {
    wrong: Option<&'static str>,
}

impl TableVisitor for RootCheck {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        if self.wrong.is_none() && column.root_hash() != column.root_hash_from_scratch() {
            self.wrong = Some(meta.name);
        }
    }

    fn scalar(&mut self, _name: &'static str, _value: u64) {}
}
