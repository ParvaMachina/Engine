//! The command log and the tick hash log.
//!
//! Both are what replay and desync bisection are built on:
//!
//! - the [`CommandLog`] records every command that reached a tick boundary,
//!   with its payload, whether it was applied or refused, and where it came from
//!   ([`CommandSource`]). Feeding the external ones back (in any order) to a fresh
//!   simulation with the same seed and start state reproduces the run, refusals
//!   included; the internal ones the simulation derives again by itself, which
//!   makes them a determinism check as well;
//! - the [`TickHashLog`] records the world hash after every tick, so two runs
//!   can be compared tick by tick to find the first divergence.

use parva_det::{CanonWriter, StableHasher};

use crate::command::Issuer;
use crate::system::SystemKey;

/// What happened to a command at its tick boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    /// It validated and applied.
    Applied,
    /// The authoritative check refused it; `key` is the denial's localisation key.
    Rejected {
        /// Localisation key of the reason.
        key: String,
    },
}

/// Where a command came from. The engine runs the lanes at a boundary in this
/// order: engine records first (they are written when applied, before the
/// boundary's commands), then external, then internal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum CommandSource {
    /// Submitted from outside the tick: a player, a network peer, a script, a
    /// replay. The only lane a replay has to feed.
    External,
    /// Asked for by a decide system ([`EffectSink::command`](crate::EffectSink::command))
    /// in the tick before the boundary it ran at. Derived by the simulation itself.
    Internal {
        /// The key of the system that asked.
        /// [`SystemRegistry::by_key`](crate::SystemRegistry::by_key) finds it; a
        /// build that no longer has the system finds none.
        system: SystemKey,
    },
    /// Done by the engine itself at a tick boundary, before the commands of that
    /// tick: a [content swap](crate::CONTENT_SWAP_KIND). A replay does not feed
    /// these as commands; it carries them in a lane of their own and re-applies
    /// them. A run without swaps has none, and its log is what it always was.
    Engine,
}

/// One command that reached a tick boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRecord {
    /// Tick boundary it ran at.
    pub tick: u64,
    /// Who issued it.
    pub issuer: Issuer,
    /// The issuer's sequence number.
    pub seq: u64,
    /// The command's `KIND`.
    pub kind: String,
    /// Its canonical payload.
    pub payload: Vec<u8>,
    /// Applied or refused.
    pub outcome: CommandOutcome,
}

/// Every command that reached a tick boundary, in the order it ran.
///
/// A log may be bounded ([`CommandLog::set_limit`], or
/// [`SimConfig::command_log_limit`](crate::SimConfig::command_log_limit) for
/// the log of a simulation): it then keeps the newest records only, and every
/// method reads just those. [`CommandLog::dropped`] says how many are gone; a
/// log for which it is not zero is not the whole history. An index into a
/// bounded log moves as records drop out.
#[derive(Clone, Debug, Default)]
pub struct CommandLog {
    /// The records, oldest first. Under a limit the storage runs up to twice
    /// the limit before the excess is freed, and the front is not shown.
    records: Vec<CommandRecord>,
    /// Where each record came from; always as long as `records`.
    sources: Vec<CommandSource>,
    limit: Option<u32>,
    /// Records freed from the front of the storage.
    freed: u64,
    /// [`CommandSource::Engine`] records ever pushed, dropped ones included.
    engine_total: u64,
}

/// Logs are equal when they show the same records and have dropped as many.
impl PartialEq for CommandLog {
    fn eq(&self, other: &CommandLog) -> bool {
        self.dropped() == other.dropped()
            && self.records() == other.records()
            && self.shown_sources() == other.shown_sources()
    }
}

impl Eq for CommandLog {}

impl CommandLog {
    /// Empty log.
    pub fn new() -> CommandLog {
        CommandLog::default()
    }

    /// Log of `records`, as loaded from a save; all of them external.
    pub fn from_records(records: Vec<CommandRecord>) -> CommandLog {
        let sources = vec![CommandSource::External; records.len()];
        CommandLog {
            records,
            sources,
            ..CommandLog::default()
        }
    }

    /// Log of `records` with the lane each came from.
    pub fn from_sourced(sourced: Vec<(CommandRecord, CommandSource)>) -> CommandLog {
        let (records, sources): (Vec<CommandRecord>, Vec<CommandSource>) =
            sourced.into_iter().unzip();
        let engine_total = sources
            .iter()
            .filter(|source| **source == CommandSource::Engine)
            .count() as u64;
        CommandLog {
            records,
            sources,
            engine_total,
            ..CommandLog::default()
        }
    }

    pub(crate) fn push(&mut self, record: CommandRecord, source: CommandSource) {
        if source == CommandSource::Engine {
            self.engine_total += 1;
        }
        self.records.push(record);
        self.sources.push(source);
        if let Some(limit) = self.limit_len()
            && self.records.len() > limit.saturating_mul(2)
        {
            self.free_front(self.records.len() - limit);
        }
    }

    /// The most records the log keeps; `None` (the default) keeps them all.
    pub fn limit(&self) -> Option<u32> {
        self.limit
    }

    /// Keeps the newest `limit` records from now on, or all with `None`. What
    /// is past a new limit is dropped at once; a dropped record never returns.
    pub fn set_limit(&mut self, limit: Option<u32>) {
        self.free_front(self.hidden());
        self.limit = limit;
        let excess = self.hidden();
        if excess > 0 {
            self.free_front(excess);
            self.records.shrink_to_fit();
            self.sources.shrink_to_fit();
        }
    }

    /// Records of the history behind the log that it does not hold: those the
    /// limit dropped. Lifting the limit brings none back. After
    /// [`Sim::rewind_to`](crate::Sim::rewind_to) it counts against the history
    /// of the state rewound to, so it can be lower than before, and it includes
    /// the records of that history the caller did not give back.
    pub fn dropped(&self) -> u64 {
        self.freed + self.hidden() as u64
    }

    /// Records of the history, the missing ones included.
    pub(crate) fn total(&self) -> u64 {
        self.freed + self.records.len() as u64
    }

    /// Says that the history has `total` records: what the log does not hold
    /// of them is dropped. A `total` below what it holds changes nothing.
    pub(crate) fn raise_total(&mut self, total: u64) {
        self.freed += total.saturating_sub(self.total());
    }

    /// [`CommandSource::Engine`] records ever logged, dropped ones included.
    pub(crate) fn engine_total(&self) -> u64 {
        self.engine_total
    }

    fn limit_len(&self) -> Option<usize> {
        self.limit
            .map(|limit| usize::try_from(limit).unwrap_or(usize::MAX))
    }

    /// Records still stored but already past the limit.
    fn hidden(&self) -> usize {
        self.limit_len()
            .map_or(0, |limit| self.records.len().saturating_sub(limit))
    }

    fn free_front(&mut self, count: usize) {
        self.records.drain(..count);
        self.sources.drain(..count);
        self.freed += count as u64;
    }

    fn shown_sources(&self) -> &[CommandSource] {
        &self.sources[self.hidden()..]
    }

    /// The records in execution order.
    pub fn records(&self) -> &[CommandRecord] {
        &self.records[self.hidden()..]
    }

    /// The lane record `index` came from.
    pub fn source(&self, index: usize) -> Option<CommandSource> {
        self.shown_sources().get(index).copied()
    }

    /// The records in execution order, each with the lane it came from.
    pub fn sourced(&self) -> impl Iterator<Item = (&CommandRecord, CommandSource)> + '_ {
        self.records()
            .iter()
            .zip(self.shown_sources().iter().copied())
    }

    /// Number of records.
    pub fn len(&self) -> usize {
        self.records().len()
    }

    /// Whether the log is empty.
    pub fn is_empty(&self) -> bool {
        self.records().is_empty()
    }

    /// Bytes the log's records take: the records themselves and what they keep
    /// on the heap, counted from lengths, records past a limit that are not
    /// freed yet included.
    pub fn memory_bytes(&self) -> u64 {
        let storage = self.records.len() * std::mem::size_of::<CommandRecord>()
            + self.sources.len() * std::mem::size_of::<CommandSource>();
        let heap: usize = self
            .records
            .iter()
            .map(|record| {
                record.kind.len()
                    + record.payload.len()
                    + match &record.outcome {
                        CommandOutcome::Applied => 0,
                        CommandOutcome::Rejected { key } => key.len(),
                    }
            })
            .sum();
        (storage + heap) as u64
    }

    /// Hash of the whole log (canonical bytes); of a bounded log, the records
    /// it shows.
    pub fn hash(&self) -> u64 {
        let mut writer = CanonWriter::new(StableHasher::new());
        writer.write_len(self.len());
        for (record, source) in self.sourced() {
            match source {
                CommandSource::External => writer.write_u8(0),
                CommandSource::Internal { system } => writer.write_u8(1).write_u32(system.0),
                CommandSource::Engine => writer.write_u8(2),
            };
            writer
                .write_u64(record.tick)
                .write_u32(record.issuer.0)
                .write_u64(record.seq)
                .write_str(&record.kind)
                .write_bytes_prefixed(&record.payload);
            match &record.outcome {
                CommandOutcome::Applied => writer.write_u8(0),
                CommandOutcome::Rejected { key } => writer.write_u8(1).write_str(key),
            };
        }
        writer.into_inner().finish()
    }
}

/// World hash after a completed tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickHash {
    /// The tick that just completed.
    pub tick: u64,
    /// The world hash once it completed.
    pub hash: u64,
}

/// World hash after every tick, in tick order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TickHashLog {
    entries: Vec<TickHash>,
}

impl TickHashLog {
    /// Empty log.
    pub fn new() -> TickHashLog {
        TickHashLog::default()
    }

    pub(crate) fn push(&mut self, entry: TickHash) {
        self.entries.push(entry);
    }

    /// All entries, oldest first.
    pub fn entries(&self) -> &[TickHash] {
        &self.entries
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Bytes the log's entries take.
    pub fn memory_bytes(&self) -> u64 {
        (self.entries.len() * std::mem::size_of::<TickHash>()) as u64
    }

    /// Whether nothing was recorded.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The hash recorded for `tick` (binary search: entries are in tick order).
    pub fn hash_at(&self, tick: u64) -> Option<u64> {
        self.entries
            .binary_search_by_key(&tick, |entry| entry.tick)
            .ok()
            .map(|index| self.entries[index].hash)
    }

    /// The first tick whose recorded hash differs from `other`'s (comparing
    /// ticks both logs hold), the starting point of desync bisection. Walks
    /// both logs once: linear in their lengths.
    pub fn first_divergence(&self, other: &TickHashLog) -> Option<u64> {
        let mut left = self.entries.iter().peekable();
        let mut right = other.entries.iter().peekable();
        while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
            match a.tick.cmp(&b.tick) {
                std::cmp::Ordering::Less => {
                    left.next();
                }
                std::cmp::Ordering::Greater => {
                    right.next();
                }
                std::cmp::Ordering::Equal => {
                    if a.hash != b.hash {
                        return Some(a.tick);
                    }
                    left.next();
                    right.next();
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(range: std::ops::Range<u64>, hash: impl Fn(u64) -> u64) -> TickHashLog {
        let mut log = TickHashLog::new();
        for tick in range {
            log.push(TickHash {
                tick,
                hash: hash(tick),
            });
        }
        log
    }

    fn record(seq: u64) -> CommandRecord {
        CommandRecord {
            tick: seq,
            issuer: Issuer(1),
            seq,
            kind: "k".to_owned(),
            payload: Vec::new(),
            outcome: CommandOutcome::Applied,
        }
    }

    #[test]
    fn a_limit_shows_the_newest_records_and_counts_engine_records_on() {
        let mut log = CommandLog::new();
        log.set_limit(Some(3));
        for seq in 0..10 {
            let source = if seq % 2 == 0 {
                CommandSource::Engine
            } else {
                CommandSource::External
            };
            log.push(record(seq), source);
            assert!(log.records.len() <= 6);
            assert_eq!(log.len(), (seq as usize + 1).min(3));
            assert_eq!(log.dropped(), (seq + 1).saturating_sub(3));
        }
        let shown: Vec<u64> = log.records().iter().map(|record| record.seq).collect();
        assert_eq!(shown, [7, 8, 9]);
        assert_eq!(log.source(0), Some(CommandSource::External));
        assert_eq!(log.source(1), Some(CommandSource::Engine));
        assert_eq!(log.source(3), None);
        assert_eq!(log.engine_total(), 5);
        // The hash is of what the log shows.
        let same = CommandLog::from_sourced(
            log.sourced()
                .map(|(record, source)| (record.clone(), source))
                .collect(),
        );
        assert_eq!(log.hash(), same.hash());
        assert_ne!(log, same, "one of them has dropped records");
    }

    #[test]
    fn divergence_walks_both_logs_once() {
        // Four hundred game years of ticks; a quadratic scan would not finish.
        let n = 146_000;
        let a = log(0..n, |t| t);
        let b = log(0..n, |t| if t >= n - 1 { 0 } else { t });
        assert_eq!(a.first_divergence(&b), Some(n - 1));
        assert_eq!(a.first_divergence(&a), None);
        assert_eq!(a.hash_at(77_777), Some(77_777));
        assert_eq!(a.hash_at(n), None);
    }

    #[test]
    fn divergence_compares_only_shared_ticks() {
        let a = log(0..10, |t| t);
        let b = log(5..20, |t| if t == 8 { 99 } else { t });
        assert_eq!(a.first_divergence(&b), Some(8));
        assert_eq!(b.first_divergence(&a), Some(8));
        let disjoint = log(30..40, |t| t);
        assert_eq!(a.first_divergence(&disjoint), None);
    }
}
