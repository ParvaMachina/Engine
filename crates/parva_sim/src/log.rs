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
        /// Registration index of the system that asked.
        system: u32,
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandLog {
    records: Vec<CommandRecord>,
    /// Where each record came from; always as long as `records`.
    sources: Vec<CommandSource>,
}

impl CommandLog {
    /// Empty log.
    pub fn new() -> CommandLog {
        CommandLog::default()
    }

    /// Log of `records`, as loaded from a save; all of them external.
    pub fn from_records(records: Vec<CommandRecord>) -> CommandLog {
        let sources = vec![CommandSource::External; records.len()];
        CommandLog { records, sources }
    }

    /// Log of `records` with the lane each came from.
    pub fn from_sourced(sourced: Vec<(CommandRecord, CommandSource)>) -> CommandLog {
        let (records, sources) = sourced.into_iter().unzip();
        CommandLog { records, sources }
    }

    pub(crate) fn push(&mut self, record: CommandRecord, source: CommandSource) {
        self.records.push(record);
        self.sources.push(source);
    }

    /// The records in execution order.
    pub fn records(&self) -> &[CommandRecord] {
        &self.records
    }

    /// The lane record `index` came from.
    pub fn source(&self, index: usize) -> Option<CommandSource> {
        self.sources.get(index).copied()
    }

    /// The records in execution order, each with the lane it came from.
    pub fn sourced(&self) -> impl Iterator<Item = (&CommandRecord, CommandSource)> + '_ {
        self.records.iter().zip(self.sources.iter().copied())
    }

    /// Number of records.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether the log is empty.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Hash of the whole log (canonical bytes).
    pub fn hash(&self) -> u64 {
        let mut writer = CanonWriter::new(StableHasher::new());
        writer.write_len(self.records.len());
        for (record, source) in self.sourced() {
            match source {
                CommandSource::External => writer.write_u8(0),
                CommandSource::Internal { system } => writer.write_u8(1).write_u32(system),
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
