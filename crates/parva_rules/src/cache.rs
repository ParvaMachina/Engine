//! Reactive result cache and evaluation hoisting.
//!
//! Rules are pure functions of the tables they read, and every compiled rule
//! knows which columns that is (its *read set*). That is all a cache needs:
//!
//! - [`RuleCache`] remembers the value of a program (or the outcome of a
//!   trigger) for the rows its scopes are bound to, and forgets it when the host
//!   reports that a column it reads changed ([`RuleCache::invalidate_columns`]) or
//!   that rows of a table came or went ([`RuleCache::invalidate_table`]). It is
//!   *reactive*: nothing is recomputed until it is asked for again, and nothing
//!   unaffected is dropped.
//! - Rules that read the clock (`tick()`, `year()`, ...) or ask about events
//!   (`had_event`) are not pure functions of the tables; they bypass the cache.
//! - The cache never changes an answer, only how often it is computed:
//!   [`RuleCache::set_verify`] recomputes every hit and records a
//!   [`CacheMismatch`] when the remembered value is stale (a changed column that
//!   was never reported). That is the development-mode check; with it off or
//!   on, results are the same and the cache is not part of any hash or save.
//! - **Hoisting** is the same idea inside one evaluation: a sub-expression is
//!   computed once per distinct binding of the scopes it reads
//!   ([`Trigger::evaluate_hoisted`](crate::Trigger::evaluate_hoisted)). Inside a
//!   scan over provinces, `actor.treasury > 100` does not change from row to row
//!   and is evaluated once, while `province.level > 2` is evaluated per row.
//!
//! Cache owners are small integers the caller picks: one per program or
//! trigger it caches. Two different things must not share an owner.

use std::collections::{BTreeMap, BTreeSet};

use crate::eval::{Ctx, NodeMemo, Value};
use crate::ir::{NodeId, Program, WIDE_SCOPES};
use crate::schema::ColumnRef;
use crate::trigger::{Trigger, TriggerOutcome};

/// Most node values one hoisting pass remembers; beyond it nodes are simply
/// recomputed, so memory stays bounded and results unchanged.
const HOIST_CAPACITY: usize = 16_384;

type HoistKey = (u32, NodeId, [u64; 4]);

/// Node values remembered during one evaluation pass (see the module
/// documentation). Valid only while the data does not change.
#[derive(Debug, Default)]
pub(crate) struct HoistMemo {
    slot: u32,
    entries: BTreeMap<HoistKey, Value>,
}

impl HoistMemo {
    pub(crate) fn new() -> HoistMemo {
        HoistMemo::default()
    }

    fn key(&self, node: NodeId, mask: u64, ctx: &Ctx<'_>) -> HoistKey {
        let mut bound = [0u64; 4];
        let mut at = 0;
        for index in 0..63 {
            if mask & (1u64 << index) != 0 {
                // `row + 1`, so that "no row" (0) differs from row 0.
                bound[at] = ctx.scope(index).map_or(0, |row| u64::from(row) + 1);
                at += 1;
            }
        }
        (self.slot, node, bound)
    }
}

impl NodeMemo for HoistMemo {
    const ENABLED: bool = true;

    fn enter(&mut self, slot: u32) {
        self.slot = slot;
    }

    fn get(&mut self, _: &Program, node: NodeId, mask: u64, ctx: &Ctx<'_>) -> Option<Value> {
        self.entries.get(&self.key(node, mask, ctx)).copied()
    }

    fn put(&mut self, _: &Program, node: NodeId, mask: u64, ctx: &Ctx<'_>, value: Value) {
        if self.entries.len() < HOIST_CAPACITY {
            let key = self.key(node, mask, ctx);
            self.entries.insert(key, value);
        }
    }
}

/// What a cached entry is keyed by: who computed it and for which rows.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CacheKey {
    owner: u32,
    scopes: Vec<Option<u32>>,
}

impl CacheKey {
    /// A key for `owner` evaluated with `scopes` bound (the bindings the rule
    /// actually reads; a rule that reads only scope 0 needs only that one).
    pub fn new(owner: u32, scopes: Vec<Option<u32>>) -> CacheKey {
        CacheKey { owner, scopes }
    }

    /// The owner id.
    pub fn owner(&self) -> u32 {
        self.owner
    }
}

/// A remembered answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CachedValue {
    /// The value of a program.
    Value(Value),
    /// The outcome of a trigger.
    Outcome(TriggerOutcome),
}

/// What an entry depends on: the facts whose change makes it stale.
#[derive(Clone, Debug, Default)]
pub struct CacheDeps {
    /// Columns read.
    pub reads: BTreeSet<ColumnRef>,
    /// Tables whose set of rows is enumerated (scans).
    pub tables: BTreeSet<&'static str>,
    /// The column the entry's value is written to, if it is a derived value:
    /// invalidating the entry then also invalidates what reads that column.
    pub produces: Option<ColumnRef>,
    /// The value depends on something the cache cannot watch (the clock, event
    /// history): never store it.
    pub volatile: bool,
}

/// A hit whose remembered value differs from a fresh computation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheMismatch {
    /// The entry.
    pub key: CacheKey,
    /// What the cache held.
    pub cached: CachedValue,
    /// What recomputing gave (the entry is replaced by it).
    pub fresh: CachedValue,
}

/// Counters, for tests and tuning.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Answers served from the cache.
    pub hits: u64,
    /// Answers computed and stored.
    pub misses: u64,
    /// Answers computed and not stored (volatile rules).
    pub bypassed: u64,
    /// Entries dropped by invalidation.
    pub invalidated: u64,
}

#[derive(Clone, Debug)]
struct Entry {
    value: CachedValue,
    deps: CacheDeps,
}

/// A reactive result cache; see the module documentation.
#[derive(Clone, Debug, Default)]
pub struct RuleCache {
    entries: BTreeMap<CacheKey, Entry>,
    by_column: BTreeMap<ColumnRef, BTreeSet<CacheKey>>,
    by_table: BTreeMap<&'static str, BTreeSet<CacheKey>>,
    verify: bool,
    mismatches: Vec<CacheMismatch>,
    stats: CacheStats,
}

fn scope_key(mask: u64, ctx: &Ctx<'_>) -> Vec<Option<u32>> {
    if mask & WIDE_SCOPES != 0 {
        return ctx.bindings().to_vec();
    }
    (0..63)
        .filter(|index| mask & (1u64 << index) != 0)
        .map(|index| ctx.scope(index))
        .collect()
}

impl RuleCache {
    /// An empty cache.
    pub fn new() -> RuleCache {
        RuleCache::default()
    }

    /// Turns hit verification on or off: with it on every hit is recomputed and
    /// compared, and a stale one is recorded in [`mismatches`](RuleCache::mismatches)
    /// and replaced. Results are identical either way.
    pub fn set_verify(&mut self, on: bool) {
        self.verify = on;
    }

    /// The stale hits found while verification was on, in order.
    pub fn mismatches(&self) -> &[CacheMismatch] {
        &self.mismatches
    }

    /// Hit, miss and invalidation counters.
    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache holds nothing.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The value of `program` for the scope bindings of `ctx`, from the cache when
    /// the program's reads have not been reported changed since.
    pub fn eval(&mut self, owner: u32, program: &Program, ctx: &Ctx<'_>) -> Value {
        let key = CacheKey::new(owner, scope_key(program.root_scope_mask(), ctx));
        let deps = CacheDeps {
            reads: program.read_set().clone(),
            tables: BTreeSet::new(),
            produces: None,
            volatile: program.uses_clock() || !program.event_ids().is_empty(),
        };
        match self.fetch(key, deps, || CachedValue::Value(program.eval(ctx))) {
            CachedValue::Value(value) => value,
            CachedValue::Outcome(_) => Value::Bool(false),
        }
    }

    /// The outcome of `trigger` for the scope bindings of `ctx`, from the cache
    /// when nothing it reads (columns, the rows of scanned tables) was reported
    /// changed since. A miss evaluates with hoisting.
    pub fn evaluate_trigger(
        &mut self,
        owner: u32,
        trigger: &Trigger,
        ctx: &Ctx<'_>,
    ) -> TriggerOutcome {
        let key = CacheKey::new(owner, scope_key(trigger.scope_mask(), ctx));
        let deps = CacheDeps {
            reads: trigger.read_set().clone(),
            tables: trigger.scanned_tables().clone(),
            produces: None,
            volatile: trigger.uses_clock() || !trigger.event_ids().is_empty(),
        };
        match self.fetch(key, deps, || {
            CachedValue::Outcome(trigger.evaluate_hoisted(ctx))
        }) {
            CachedValue::Outcome(outcome) => outcome,
            CachedValue::Value(_) => TriggerOutcome {
                holds: false,
                truncated: false,
            },
        }
    }

    /// The general entry point: the answer for `key`, computed by `compute` on a
    /// miss, with `deps` saying what makes it stale.
    pub fn fetch(
        &mut self,
        key: CacheKey,
        deps: CacheDeps,
        compute: impl FnOnce() -> CachedValue,
    ) -> CachedValue {
        if deps.volatile {
            self.stats.bypassed += 1;
            return compute();
        }
        if let Some(entry) = self.entries.get(&key) {
            let cached = entry.value;
            if !self.verify {
                self.stats.hits += 1;
                return cached;
            }
            let fresh = compute();
            if fresh == cached {
                self.stats.hits += 1;
                return cached;
            }
            self.mismatches.push(CacheMismatch {
                key: key.clone(),
                cached,
                fresh,
            });
            self.remove(&key);
            self.insert(key, fresh, deps);
            return fresh;
        }
        self.stats.misses += 1;
        let value = compute();
        self.insert(key, value, deps);
        value
    }

    fn insert(&mut self, key: CacheKey, value: CachedValue, deps: CacheDeps) {
        for column in &deps.reads {
            self.by_column
                .entry(*column)
                .or_default()
                .insert(key.clone());
        }
        for table in &deps.tables {
            self.by_table.entry(table).or_default().insert(key.clone());
        }
        self.entries.insert(key, Entry { value, deps });
    }

    fn remove(&mut self, key: &CacheKey) -> Option<Entry> {
        let entry = self.entries.remove(key)?;
        for column in &entry.deps.reads {
            if let Some(keys) = self.by_column.get_mut(column) {
                keys.remove(key);
                if keys.is_empty() {
                    self.by_column.remove(column);
                }
            }
        }
        for table in &entry.deps.tables {
            if let Some(keys) = self.by_table.get_mut(table) {
                keys.remove(key);
                if keys.is_empty() {
                    self.by_table.remove(table);
                }
            }
        }
        Some(entry)
    }

    /// Drops what depends on `columns` (the host reports them after writes) and,
    /// transitively, whatever depends on a derived column an invalidated entry
    /// produced. Returns how many entries were dropped.
    pub fn invalidate_columns(&mut self, columns: impl IntoIterator<Item = ColumnRef>) -> usize {
        let mut pending: Vec<ColumnRef> = columns.into_iter().collect();
        let mut seen: BTreeSet<ColumnRef> = BTreeSet::new();
        let mut dropped = 0;
        while let Some(column) = pending.pop() {
            if !seen.insert(column) {
                continue;
            }
            let keys: Vec<CacheKey> = self
                .by_column
                .get(&column)
                .map(|keys| keys.iter().cloned().collect())
                .unwrap_or_default();
            for key in keys {
                if let Some(entry) = self.remove(&key) {
                    dropped += 1;
                    pending.extend(entry.deps.produces);
                }
            }
        }
        self.stats.invalidated += dropped as u64;
        dropped
    }

    /// Drops what depends on rows of `table` coming or going: everything that
    /// reads any column of it, and everything that scans it.
    pub fn invalidate_table(&mut self, table: &str) -> usize {
        let columns: Vec<ColumnRef> = self
            .by_column
            .keys()
            .filter(|column| column.table == table)
            .copied()
            .collect();
        let mut dropped = self.invalidate_columns(columns);
        let scanned: Vec<CacheKey> = self
            .by_table
            .get(table)
            .map(|keys| keys.iter().cloned().collect())
            .unwrap_or_default();
        let mut produced = Vec::new();
        for key in scanned {
            if let Some(entry) = self.remove(&key) {
                dropped += 1;
                self.stats.invalidated += 1;
                produced.extend(entry.deps.produces);
            }
        }
        dropped + self.invalidate_columns(produced)
    }

    /// Drops every entry of `owner` (its program changed, or something it reads
    /// that the cache cannot see, such as a modifier set).
    pub fn invalidate_owner(&mut self, owner: u32) -> usize {
        let keys: Vec<CacheKey> = self
            .entries
            .keys()
            .filter(|key| key.owner == owner)
            .cloned()
            .collect();
        let mut produced = Vec::new();
        let mut dropped = 0;
        for key in keys {
            if let Some(entry) = self.remove(&key) {
                dropped += 1;
                produced.extend(entry.deps.produces);
            }
        }
        self.stats.invalidated += dropped as u64;
        dropped + self.invalidate_columns(produced)
    }

    /// Drops everything.
    pub fn clear(&mut self) {
        self.stats.invalidated += self.entries.len() as u64;
        self.entries.clear();
        self.by_column.clear();
        self.by_table.clear();
    }
}
