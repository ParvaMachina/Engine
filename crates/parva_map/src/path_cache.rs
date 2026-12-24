//! A bounded cache of shortest-path trees.
//!
//! The cache keeps one [`PathTree`] per `(map, mover class, restriction, overrides, origin)`.
//! A tree answers every destination from its origin, so the AI evaluating many candidate
//! targets from one province pays for a single search. The key holds *digests of content*
//! ([`NavMap::fingerprint`](crate::nav::NavMap::fingerprint),
//! [`NavProfile::fingerprint`](crate::nav::NavProfile::fingerprint),
//! [`Passability::fingerprint`](crate::nav::Passability::fingerprint),
//! [`NavOverrides::fingerprint`](crate::nav::NavOverrides::fingerprint)), not identities or counters: when the game closes a
//! province or reprices a link, the digest changes and the old trees are simply never found
//! again; they age out. Two overrides with equal content share entries.
//!
//! A search is a pure function of its key, so what the cache returns is exactly what a
//! fresh search returns, whether an entry was just built, found, or evicted and rebuilt.
//! Eviction is least-recently-used on a logical counter owned by the cache (no clock), so
//! the set of cached trees depends only on the sequence of calls. The number of trees is
//! bounded; each tree takes about 22 bytes per province.

use std::collections::BTreeMap;

use parva_det::Fx;

use crate::graph::ProvinceId;
use crate::path::{NavQuery, PathTree, WeightedPath, shortest_path_tree};

/// Capacity of [`PathCache::default`].
pub const DEFAULT_CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CacheKey {
    map: u64,
    profile: u64,
    passability: u64,
    overrides: u64,
    from: ProvinceId,
}

#[derive(Clone, Debug)]
struct Entry {
    tree: PathTree,
    last_used: u64,
}

/// How a cache has been used so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Queries answered from a cached tree.
    pub hits: u64,
    /// Queries that ran a search.
    pub misses: u64,
    /// Trees dropped to make room.
    pub evictions: u64,
}

/// A bounded, deterministic cache of [`PathTree`]s. See the [module docs](self).
#[derive(Clone, Debug)]
pub struct PathCache {
    capacity: usize,
    entries: BTreeMap<CacheKey, Entry>,
    clock: u64,
    stats: CacheStats,
}

impl Default for PathCache {
    fn default() -> Self {
        PathCache::new(DEFAULT_CAPACITY)
    }
}

impl PathCache {
    /// A cache holding at most `capacity` trees (at least one).
    pub fn new(capacity: usize) -> PathCache {
        PathCache {
            capacity: capacity.max(1),
            entries: BTreeMap::new(),
            clock: 0,
            stats: CacheStats::default(),
        }
    }

    /// The most trees held at once.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// The trees held now.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` when no tree is held.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Hits, misses and evictions so far.
    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    /// Drops every tree; the statistics are kept.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// The tree of cheapest routes from `from`, built on first use; `None` when `from` is not
    /// a province of the map.
    pub fn tree(&mut self, query: &NavQuery<'_>, from: ProvinceId) -> Option<&PathTree> {
        let key = CacheKey {
            map: query.map().fingerprint(),
            profile: query.profile().fingerprint(),
            passability: query.passability().fingerprint(),
            overrides: query.overrides().fingerprint(),
            from,
        };
        self.clock += 1;
        let now = self.clock;
        if self.entries.contains_key(&key) {
            self.stats.hits += 1;
        } else {
            let tree = shortest_path_tree(query, from)?;
            self.stats.misses += 1;
            if self.entries.len() >= self.capacity {
                self.evict_least_recently_used();
            }
            self.entries.insert(
                key,
                Entry {
                    tree,
                    last_used: now,
                },
            );
        }
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = now;
        Some(&entry.tree)
    }

    fn evict_least_recently_used(&mut self) {
        // `last_used` values are unique (the clock moves on every query), so the victim is
        // unambiguous.
        let victim = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(key, _)| *key);
        if let Some(key) = victim {
            self.entries.remove(&key);
            self.stats.evictions += 1;
        }
    }

    /// The cheapest route from `from` to `to`; the same answer as
    /// [`find_path`](crate::path::find_path).
    pub fn find_path(
        &mut self,
        query: &NavQuery<'_>,
        from: ProvinceId,
        to: ProvinceId,
    ) -> Option<WeightedPath> {
        self.tree(query, from)?.path_to(to)
    }

    /// The cost of the cheapest route from `from` to `to`.
    pub fn cost(&mut self, query: &NavQuery<'_>, from: ProvinceId, to: ProvinceId) -> Option<u64> {
        self.tree(query, from)?.cost_to(to)
    }

    /// The geometric distance of the cheapest route from `from` to `to`.
    pub fn distance(
        &mut self,
        query: &NavQuery<'_>,
        from: ProvinceId,
        to: ProvinceId,
    ) -> Option<Fx> {
        self.find_path(query, from, to).map(|path| path.distance)
    }
}
