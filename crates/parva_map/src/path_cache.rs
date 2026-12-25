//! A cache of shortest-path trees with a budget in bytes.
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
//! the set of cached trees depends only on the sequence of calls.
//!
//! The bound is a budget in bytes, so one number holds for maps of any size. A tree is
//! charged its [`PathTree::memory_bytes`] (about 22 bytes per province) plus the fixed size
//! of its entry; the bookkeeping of the ordered map and of the allocator is not counted. A
//! tree larger than the whole budget is handed to the caller and not kept.

use std::borrow::Cow;
use std::collections::BTreeMap;

use parva_det::Fx;

use crate::graph::ProvinceId;
use crate::path::{NavQuery, PathTree, WeightedPath, shortest_path_tree};

/// Budget of [`PathCache::default`], in bytes: 64 MiB, about a hundred trees on a map of
/// 30,000 provinces.
pub const DEFAULT_BUDGET: usize = 64 * 1024 * 1024;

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

/// What an entry holding `tree` is charged against the budget.
fn charge(tree: &PathTree) -> usize {
    size_of::<CacheKey>() + size_of::<Entry>() + tree.memory_bytes()
}

/// A bounded, deterministic cache of [`PathTree`]s. See the [module docs](self).
#[derive(Clone, Debug)]
pub struct PathCache {
    budget: usize,
    /// The charges of the entries, never more than `budget`.
    used: usize,
    entries: BTreeMap<CacheKey, Entry>,
    clock: u64,
    stats: CacheStats,
}

impl Default for PathCache {
    fn default() -> Self {
        PathCache::with_budget(DEFAULT_BUDGET)
    }
}

impl PathCache {
    /// A cache holding at most `budget` bytes of trees. With a budget too small for one
    /// tree it keeps none and every query searches.
    pub fn with_budget(budget: usize) -> PathCache {
        PathCache {
            budget,
            used: 0,
            entries: BTreeMap::new(),
            clock: 0,
            stats: CacheStats::default(),
        }
    }

    /// The most bytes held at once.
    pub fn budget(&self) -> usize {
        self.budget
    }

    /// The bytes charged for the trees held now; never more than [`budget`](Self::budget).
    pub fn used_bytes(&self) -> usize {
        self.used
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
        self.used = 0;
    }

    /// The tree of cheapest routes from `from`, built on first use; `None` when `from` is not
    /// a province of the map. The tree is borrowed from the cache, or owned by the caller
    /// when it does not fit in the budget.
    pub fn tree(&mut self, query: &NavQuery<'_>, from: ProvinceId) -> Option<Cow<'_, PathTree>> {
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
            let size = charge(&tree);
            if size > self.budget {
                return Some(Cow::Owned(tree));
            }
            while size > self.budget - self.used {
                self.evict_least_recently_used();
            }
            self.used += size;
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
        Some(Cow::Borrowed(&entry.tree))
    }

    fn evict_least_recently_used(&mut self) {
        // `last_used` values are unique (the clock moves on every query), so the victim is
        // unambiguous.
        let victim = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(key, _)| *key);
        if let Some(entry) = victim.and_then(|key| self.entries.remove(&key)) {
            self.used -= charge(&entry.tree);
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
