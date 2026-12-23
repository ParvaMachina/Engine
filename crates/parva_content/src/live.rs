//! Content that can be swapped: a build that never harms what is running.
//!
//! Hot reload (ADR-017) rebuilds content while a game runs and swaps the result
//! in at a tick boundary. The rebuild half belongs here: [`LiveContent`] holds
//! the [`ContentDb`] in use and prepares a candidate from the layers as they are
//! now. **A candidate that fails to build changes nothing**: the old database
//! stays current and the caller gets the diagnostics.
//!
//! Preparing and installing are two steps so the game can look at the
//! candidate in between ([`PreparedSwap::diff`]): a swap that adds or removes
//! definitions changes the number of rows a table needs and is for the game to
//! refuse, not for this crate. [`LiveContent::commit`] installs a candidate, but
//! only while the database it was compared with is still the current one (a
//! candidate prepared before another swap was installed was judged against the
//! wrong content, so it is refused with [`StaleSwap`] and must be prepared
//! again). [`LiveContent::rebuild`] does both steps under one lock for callers
//! with no check in between.
//!
//! Every database that was current stays reachable by its content fingerprint
//! ([`LiveContent::find`]) for as long as the history holds it ([`DbCache`]),
//! which is how a replay gets back to the content it was recorded against.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use crate::cache::{BuildStore, DbCache};
use crate::compile::{ContentCompiler, ContentError};
use crate::db::ContentDb;
use crate::diag::Diagnostics;
use crate::fingerprint::Fingerprint;
use crate::vfs::Vfs;

/// What changed between two databases, per kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KindDiff {
    /// The kind's name.
    pub kind: String,
    /// Ids only the new database has, in its order.
    pub added: Vec<String>,
    /// Ids only the old database has, in its order.
    pub removed: Vec<String>,
    /// Ids both have whose data or aliases differ.
    pub changed: Vec<String>,
    /// Dense indices moved: both have the same ids in another order, or an
    /// event both have lists its options differently (ids or order), and an
    /// option is stored by its position.
    pub reordered: bool,
}

impl KindDiff {
    fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.changed.is_empty()
            && !self.reordered
    }
}

/// What changed between two databases.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContentDiff {
    kinds: Vec<KindDiff>,
}

impl ContentDiff {
    /// The difference from `old` to `new`; kinds are compared by name and only
    /// kinds that differ are listed.
    pub fn between(old: &ContentDb, new: &ContentDb) -> ContentDiff {
        let mut names: Vec<&str> = Vec::new();
        for index in 0..old.kind_count().max(new.kind_count()) {
            for db in [old, new] {
                if let Some(table) = db.kind_at(index)
                    && !names.contains(&table.name())
                {
                    names.push(table.name());
                }
            }
        }
        let mut kinds = Vec::new();
        for name in names {
            let (before, after) = (old.kind(name), new.kind(name));
            let ids = |table: Option<&crate::db::KindTable>| -> Vec<String> {
                table
                    .map(|table| table.iter().map(|def| def.id().to_string()).collect())
                    .unwrap_or_default()
            };
            let (old_ids, new_ids) = (ids(before), ids(after));
            let old_set: BTreeSet<&str> = old_ids.iter().map(String::as_str).collect();
            let new_set: BTreeSet<&str> = new_ids.iter().map(String::as_str).collect();
            let mut diff = KindDiff {
                kind: name.to_string(),
                ..KindDiff::default()
            };
            diff.added = new_ids
                .iter()
                .filter(|id| !old_set.contains(id.as_str()))
                .cloned()
                .collect();
            diff.removed = old_ids
                .iter()
                .filter(|id| !new_set.contains(id.as_str()))
                .cloned()
                .collect();
            if let (Some(before), Some(after)) = (before, after) {
                for id in &new_ids {
                    if let (Some(a), Some(b)) = (before.by_id(id), after.by_id(id))
                        && old_set.contains(id.as_str())
                        && (a.data() != b.data() || a.aliases() != b.aliases())
                    {
                        diff.changed.push(id.clone());
                    }
                }
            }
            let common_old = old_ids.iter().filter(|id| new_set.contains(id.as_str()));
            let common_new = new_ids.iter().filter(|id| old_set.contains(id.as_str()));
            diff.reordered = !common_old.eq(common_new) || options_moved(old, new, name);
            if !diff.is_empty() {
                kinds.push(diff);
            }
        }
        ContentDiff { kinds }
    }

    /// Whether the two databases hold the same definitions.
    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    /// The kinds that differ.
    pub fn kinds(&self) -> &[KindDiff] {
        &self.kinds
    }

    /// The difference of kind `name`, if it differs.
    pub fn kind(&self, name: &str) -> Option<&KindDiff> {
        self.kinds.iter().find(|diff| diff.kind == name)
    }

    /// Whether definitions were added, removed or moved: the dense indices of
    /// the old database no longer describe the new one. A swap that does this
    /// needs a restart (the game's tables are sized by it).
    pub fn changes_shape(&self) -> bool {
        self.kinds
            .iter()
            .any(|diff| !diff.added.is_empty() || !diff.removed.is_empty() || diff.reordered)
    }
}

/// The option ids of every event of `db`, by event id; `None` when `kind` is not
/// the kind its events were compiled from.
fn event_options<'a>(db: &'a ContentDb, kind: &str) -> Option<BTreeMap<&'a str, Vec<&'a str>>> {
    let events = db.events()?.events();
    let table = db.kind(kind)?;
    // The set does not carry the name of its kind: the event kind is the one
    // whose definitions are the events, in their order.
    if !table
        .iter()
        .map(|def| def.id())
        .eq(events.iter().map(|event| event.id()))
    {
        return None;
    }
    Some(
        events
            .iter()
            .map(|event| {
                let options = event.options().iter().map(|option| option.id()).collect();
                (event.id(), options)
            })
            .collect(),
    )
}

/// Whether an event of `kind` that both databases have lists other options, or
/// the same ones in another order.
fn options_moved(old: &ContentDb, new: &ContentDb, kind: &str) -> bool {
    let (Some(before), Some(after)) = (event_options(old, kind), event_options(new, kind)) else {
        return false;
    };
    before
        .iter()
        .any(|(event, options)| after.get(event).is_some_and(|now| now != options))
}

/// A candidate was prepared against a database that is no longer current.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "the content changed since this swap was prepared (prepared against {prepared_against}, current is {current}); prepare it again"
)]
pub struct StaleSwap {
    /// The content fingerprint the candidate was compared with.
    pub prepared_against: Fingerprint,
    /// The content fingerprint that is current now.
    pub current: Fingerprint,
}

/// A database that built, not yet current.
#[derive(Debug)]
pub struct PreparedSwap {
    base: Fingerprint,
    db: ContentDb,
    warnings: Diagnostics,
    from_cache: bool,
    diff: ContentDiff,
    unchanged: bool,
}

impl PreparedSwap {
    /// The candidate.
    pub fn db(&self) -> &ContentDb {
        &self.db
    }

    /// The warnings of the build.
    pub fn warnings(&self) -> &Diagnostics {
        &self.warnings
    }

    /// Whether the build cache supplied the parsed and validated definitions.
    pub fn from_cache(&self) -> bool {
        self.from_cache
    }

    /// What differs from the database that was current when this was prepared.
    pub fn diff(&self) -> &ContentDiff {
        &self.diff
    }

    /// Whether the candidate has the content fingerprint of the current database.
    pub fn is_unchanged(&self) -> bool {
        self.unchanged
    }
}

/// The result of an installed swap.
#[derive(Debug)]
pub struct SwapOutcome {
    /// The database now current.
    pub db: Arc<ContentDb>,
    /// The warnings of the build.
    pub warnings: Diagnostics,
    /// Whether the build cache supplied the definitions.
    pub from_cache: bool,
    /// What differs from the previous database.
    pub diff: ContentDiff,
    /// Whether the content fingerprint changed.
    pub changed: bool,
}

/// The database in use, and the ones that were.
#[derive(Debug)]
pub struct LiveContent {
    current: Mutex<Arc<ContentDb>>,
    /// Held by `rebuild` from preparing to installing, so rebuilds do not
    /// race each other.
    rebuilding: Mutex<()>,
    history: DbCache,
}

impl LiveContent {
    /// Starts with `db`; the history keeps up to `history` databases (at least
    /// one, the current).
    pub fn new(db: ContentDb, history: usize) -> LiveContent {
        let cache = DbCache::new(history);
        let current = cache.insert(db);
        LiveContent {
            current: Mutex::new(current),
            rebuilding: Mutex::new(()),
            history: cache,
        }
    }

    /// The database in use.
    pub fn current(&self) -> Arc<ContentDb> {
        Arc::clone(&self.current.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The history: every database that was current and is still held.
    pub fn history(&self) -> &DbCache {
        &self.history
    }

    /// The database with content fingerprint `fingerprint`: the current one or
    /// an earlier one the history still holds.
    pub fn find(&self, fingerprint: &Fingerprint) -> Option<Arc<ContentDb>> {
        let current = self.current();
        if current.fingerprint() == *fingerprint {
            return Some(current);
        }
        self.history.get(fingerprint)
    }

    /// Builds the layers of `vfs` into a candidate. Nothing changes: the
    /// current database stays current whatever the result.
    ///
    /// # Errors
    ///
    /// Returns the diagnostics when the content does not build.
    pub fn prepare(
        &self,
        compiler: &ContentCompiler,
        vfs: &Vfs,
        store: Option<&dyn BuildStore>,
    ) -> Result<PreparedSwap, ContentError> {
        let build = match store {
            Some(store) => compiler.build_cached(vfs, store)?,
            None => compiler.build(vfs)?,
        };
        let current = self.current();
        let diff = ContentDiff::between(&current, &build.db);
        Ok(PreparedSwap {
            base: current.fingerprint(),
            unchanged: current.fingerprint() == build.db.fingerprint(),
            db: build.db,
            warnings: build.warnings,
            from_cache: build.from_cache,
            diff,
        })
    }

    /// Makes a prepared candidate current. The database it replaces stays in the
    /// history.
    ///
    /// # Errors
    ///
    /// [`StaleSwap`] if another swap was installed after the candidate was
    /// prepared: its [`diff`](PreparedSwap::diff) compares it with a database
    /// that is no longer in use. Nothing changes; prepare it again.
    pub fn commit(&self, prepared: PreparedSwap) -> Result<SwapOutcome, StaleSwap> {
        let PreparedSwap {
            base,
            db,
            warnings,
            from_cache,
            diff,
            unchanged,
        } = prepared;
        // The check and the install happen under one lock.
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if current.fingerprint() != base {
            return Err(StaleSwap {
                prepared_against: base,
                current: current.fingerprint(),
            });
        }
        let installed = self.history.insert(db);
        *current = Arc::clone(&installed);
        Ok(SwapOutcome {
            db: installed,
            warnings,
            from_cache,
            diff,
            changed: !unchanged,
        })
    }

    /// [`prepare`](LiveContent::prepare) and [`commit`](LiveContent::commit),
    /// one rebuild at a time.
    ///
    /// # Errors
    ///
    /// As [`prepare`](LiveContent::prepare); the current database is untouched.
    /// A swap installed with [`commit`](LiveContent::commit) in between makes
    /// the rebuild start over, so the result is always compared with the
    /// database it replaces.
    pub fn rebuild(
        &self,
        compiler: &ContentCompiler,
        vfs: &Vfs,
        store: Option<&dyn BuildStore>,
    ) -> Result<SwapOutcome, ContentError> {
        let _one_at_a_time = self
            .rebuilding
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            let prepared = self.prepare(compiler, vfs, store)?;
            if let Ok(outcome) = self.commit(prepared) {
                return Ok(outcome);
            }
        }
    }
}
