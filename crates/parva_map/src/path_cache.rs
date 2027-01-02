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
//!
//! Beside the trees, and outside the budget, the cache keeps what makes searches cheaper:
//! the price of every edge for the few `(map, mover class, restriction, overrides)` searched
//! more than once (8 bytes per directed edge, at most [`COST_TABLES`] of them), the working
//! memory of its own searches and the origins [`lookup`](PathCache::lookup) was asked about.
//!
//! # One question, searched outside a lock
//!
//! [`tree`](PathCache::tree) and what reads it search while the cache is borrowed, so a game
//! that shares its cache behind a lock holds the lock for the whole search. A caller that
//! wants one cost, not a tree, splits the question in three: [`lookup`](PathCache::lookup)
//! answers from a kept tree or hands out a [`RouteJob`]; [`solve`] runs it and needs no
//! cache; [`absorb`](PathCache::absorb) takes the [`RouteAnswer`] back. Only the first and
//! the last need the lock. The first job of an origin stops as soon as the destination is
//! reached and keeps no tree; the next one for the same origin builds the whole tree, which
//! then answers from the cache. The answer is the same either way.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use parva_det::Fx;

use crate::graph::ProvinceId;
use crate::path::{EdgeCosts, NavQuery, PathScratch, PathTree, WeightedPath};

/// Budget of [`PathCache::default`], in bytes: 64 MiB, about a hundred trees on a map of
/// 30,000 provinces.
pub const DEFAULT_BUDGET: usize = 64 * 1024 * 1024;

/// Most edge price tables a cache keeps at once.
pub const COST_TABLES: usize = 4;

/// Most origins remembered as asked once; all are forgotten when one more would not fit.
const ASKED_LIMIT: usize = 4096;

/// The digests of everything that prices a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CostKey {
    map: u64,
    profile: u64,
    passability: u64,
    overrides: u64,
}

impl CostKey {
    fn of(query: &NavQuery<'_>) -> CostKey {
        CostKey {
            map: query.map().fingerprint(),
            profile: query.profile().fingerprint(),
            passability: query.passability().fingerprint(),
            overrides: query.overrides().fingerprint(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CacheKey {
    costs: CostKey,
    from: ProvinceId,
}

/// The edge prices of one [`CostKey`], made by the first search that reads them.
type SharedCosts = Arc<OnceLock<EdgeCosts>>;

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

/// What an entry holding a tree of `bytes` is charged against the budget.
fn charge(bytes: usize) -> usize {
    size_of::<CacheKey>() + size_of::<Entry>() + bytes
}

/// What [`PathCache::lookup`] found.
#[derive(Debug)]
pub enum Lookup<'a> {
    /// The cost, from a kept tree or because an end is not a province; `None` when there is
    /// no route.
    Cost(Option<u64>),
    /// A search is needed: [`solve`] it and give the answer to [`PathCache::absorb`].
    Search(RouteJob<'a>),
}

/// One search a cache asked for. It borrows what the search reads, not the cache.
#[derive(Debug)]
pub struct RouteJob<'a> {
    query: NavQuery<'a>,
    key: CacheKey,
    source: usize,
    target: usize,
    /// Build the whole tree of the origin instead of stopping at the destination.
    whole_tree: bool,
    /// `None` on the first search of this key, which prices its steps as it goes.
    costs: Option<SharedCosts>,
}

/// What a [`RouteJob`] found.
#[derive(Debug)]
pub struct RouteAnswer {
    key: CacheKey,
    cost: Option<u64>,
    tree: Option<PathTree>,
    settled: usize,
}

/// Runs the search of `job`. A pure function of the job: `scratch` only saves allocations,
/// and jobs may run in any order and at the same time.
pub fn solve(job: &RouteJob<'_>, scratch: &mut PathScratch) -> RouteAnswer {
    let costs = job
        .costs
        .as_deref()
        .map(|costs| costs.get_or_init(|| EdgeCosts::new(&job.query)));
    let stop_at = (!job.whole_tree).then_some(job.target);
    let settled = scratch.search(&job.query, job.source, stop_at, costs);
    RouteAnswer {
        key: job.key,
        cost: scratch.cost_of(job.target),
        tree: job
            .whole_tree
            .then(|| scratch.tree(job.query.map().graph(), job.key.from)),
        settled,
    }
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
    /// Provinces settled by every search so far.
    settled: u64,
    /// The price tables, the last used first.
    costs: Vec<(CostKey, SharedCosts)>,
    /// Origins searched once by [`lookup`](PathCache::lookup) and holding no tree.
    asked: BTreeSet<CacheKey>,
    scratch: PathScratch,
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
            settled: 0,
            costs: Vec::new(),
            asked: BTreeSet::new(),
            scratch: PathScratch::new(),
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

    /// Provinces settled by the searches of this cache so far: the work they did, which no
    /// clock enters into.
    pub fn settled(&self) -> u64 {
        self.settled
    }

    /// Drops every tree, price table and remembered origin; the statistics are kept.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.used = 0;
        self.costs.clear();
        self.asked.clear();
    }

    /// The tree of cheapest routes from `from`, built on first use; `None` when `from` is not
    /// a province of the map. The tree is borrowed from the cache, or owned by the caller
    /// when it does not fit in the budget.
    pub fn tree(&mut self, query: &NavQuery<'_>, from: ProvinceId) -> Option<Cow<'_, PathTree>> {
        let key = CacheKey {
            costs: CostKey::of(query),
            from,
        };
        self.clock += 1;
        let now = self.clock;
        if self.entries.contains_key(&key) {
            self.stats.hits += 1;
        } else {
            let graph = query.map().graph();
            let source = graph.index_of(from)?;
            let costs = self.edge_costs(key.costs);
            let costs = costs
                .as_deref()
                .map(|costs| costs.get_or_init(|| EdgeCosts::new(query)));
            let settled = self.scratch.search(query, source, None, costs);
            self.count_settled(settled);
            self.stats.misses += 1;
            self.asked.remove(&key);
            let tree = self.scratch.tree(graph, from);
            if charge(tree.memory_bytes()) > self.budget {
                return Some(Cow::Owned(tree));
            }
            self.keep(key, tree, now);
        }
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = now;
        Some(Cow::Borrowed(&entry.tree))
    }

    /// The cost of the cheapest route from `from` to `to` if a kept tree knows it, and
    /// otherwise the search that finds it; see the [module docs](self). It never searches
    /// itself.
    pub fn lookup<'a>(
        &mut self,
        query: &NavQuery<'a>,
        from: ProvinceId,
        to: ProvinceId,
    ) -> Lookup<'a> {
        let graph = query.map().graph();
        let (Some(source), Some(target)) = (graph.index_of(from), graph.index_of(to)) else {
            return Lookup::Cost(None);
        };
        let key = CacheKey {
            costs: CostKey::of(query),
            from,
        };
        self.clock += 1;
        if let Some(entry) = self.entries.get_mut(&key) {
            self.stats.hits += 1;
            entry.last_used = self.clock;
            return Lookup::Cost(entry.tree.cost_to(to));
        }
        self.stats.misses += 1;
        // A tree that could not be kept is not worth building.
        let fits = charge(PathTree::bytes_for(graph.province_count())) <= self.budget;
        let whole_tree = fits && self.asked.remove(&key);
        if fits && !whole_tree {
            if self.asked.len() >= ASKED_LIMIT {
                self.asked.clear();
            }
            self.asked.insert(key);
        }
        Lookup::Search(RouteJob {
            query: *query,
            key,
            source,
            target,
            whole_tree,
            costs: self.edge_costs(key.costs),
        })
    }

    /// Takes the answer to a job of [`lookup`](Self::lookup), keeps the tree it built, if
    /// any, and returns the cost.
    pub fn absorb(&mut self, answer: RouteAnswer) -> Option<u64> {
        self.count_settled(answer.settled);
        if let Some(tree) = answer.tree
            && charge(tree.memory_bytes()) <= self.budget
            && !self.entries.contains_key(&answer.key)
        {
            self.clock += 1;
            self.keep(answer.key, tree, self.clock);
        }
        answer.cost
    }

    /// The price table of `key`, which is not in the cache yet; `None` the first time, so
    /// that closures that change between two searches never pay for a table read once.
    fn edge_costs(&mut self, key: CostKey) -> Option<SharedCosts> {
        if let Some(position) = self.costs.iter().position(|(known, _)| *known == key) {
            self.costs[..=position].rotate_right(1);
            return Some(Arc::clone(&self.costs[0].1));
        }
        self.costs.truncate(COST_TABLES - 1);
        self.costs.insert(0, (key, SharedCosts::default()));
        None
    }

    fn count_settled(&mut self, settled: usize) {
        self.settled = self
            .settled
            .saturating_add(u64::try_from(settled).unwrap_or(u64::MAX));
    }

    /// Stores a tree that fits in the budget and is not held yet.
    fn keep(&mut self, key: CacheKey, tree: PathTree, now: u64) {
        let size = charge(tree.memory_bytes());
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

    fn evict_least_recently_used(&mut self) {
        // `last_used` values are unique (the clock moves on every query), so the victim is
        // unambiguous.
        let victim = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(key, _)| *key);
        if let Some(entry) = victim.and_then(|key| self.entries.remove(&key)) {
            self.used -= charge(entry.tree.memory_bytes());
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
