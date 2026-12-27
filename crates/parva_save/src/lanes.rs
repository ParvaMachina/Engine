//! The lanes of a replay as they are held in memory.
//!
//! A replay file may claim millions of commands in a few kilobytes. One struct
//! per record, each with its own name and payload allocation, costs sixteen
//! times the bytes the record takes in the file's section. So a lane keeps its
//! records **encoded**, back to back in one buffer (exactly the bytes of the
//! section, without the leading count), and hands them out one at a time, in
//! order, borrowed from the buffer ([`ReplayCommandRef`]). The tick hashes are
//! kept the same way, sixteen bytes each ([`TickHashes`]).
//!
//! Records are read front to back. A caller that walks a lane along with
//! something else (a replay being played, tick by tick) keeps a [`LaneCursor`].

use std::fmt;

use parva_sim::{CommandOutcome, CommandRecord, Issuer};
use serde::{Deserialize, Serialize};

use crate::container::{
    Count, Kind, Packed, SectionReader, VALUES_PER_COMMAND, VALUES_PER_LISTED_COMMAND,
};
use crate::error::SaveError;
use crate::replay::{DerivedCommand, ReplayCommand, ReplayOutcome};

/// What happened to a recorded command, borrowed from its lane. The variants
/// are those of [`ReplayOutcome`], in the same order: both encode alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplayOutcomeRef<'a> {
    /// It validated and applied.
    Applied,
    /// The authoritative check refused it with this localisation key.
    Rejected(&'a str),
}

impl<'a> ReplayOutcomeRef<'a> {
    fn of(outcome: &'a ReplayOutcome) -> ReplayOutcomeRef<'a> {
        match outcome {
            ReplayOutcome::Applied => ReplayOutcomeRef::Applied,
            ReplayOutcome::Rejected(key) => ReplayOutcomeRef::Rejected(key),
        }
    }

    /// The outcome on its own.
    pub fn to_outcome(self) -> ReplayOutcome {
        match self {
            ReplayOutcomeRef::Applied => ReplayOutcome::Applied,
            ReplayOutcomeRef::Rejected(key) => ReplayOutcome::Rejected(key.to_owned()),
        }
    }
}

/// One command of a lane, borrowed from it. The fields are those of
/// [`ReplayCommand`], in the same order: both encode alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayCommandRef<'a> {
    /// Tick boundary it ran at.
    pub tick: u64,
    /// Who issued it.
    pub issuer: u32,
    /// The issuer's sequence number.
    pub seq: u64,
    /// The command's `KIND`.
    pub kind: &'a str,
    /// Its canonical payload.
    pub payload: &'a [u8],
    /// Applied or refused.
    #[serde(borrow)]
    pub outcome: ReplayOutcomeRef<'a>,
}

impl<'a> ReplayCommandRef<'a> {
    /// `command`, borrowed.
    pub fn of(command: &'a ReplayCommand) -> ReplayCommandRef<'a> {
        ReplayCommandRef {
            tick: command.tick,
            issuer: command.issuer,
            seq: command.seq,
            kind: &command.kind,
            payload: &command.payload,
            outcome: ReplayOutcomeRef::of(&command.outcome),
        }
    }

    /// A record of the simulation's command log, borrowed.
    pub(crate) fn of_record(record: &'a CommandRecord) -> ReplayCommandRef<'a> {
        ReplayCommandRef {
            tick: record.tick,
            issuer: record.issuer.0,
            seq: record.seq,
            kind: &record.kind,
            payload: &record.payload,
            outcome: match &record.outcome {
                CommandOutcome::Applied => ReplayOutcomeRef::Applied,
                CommandOutcome::Rejected { key } => ReplayOutcomeRef::Rejected(key),
            },
        }
    }

    /// The command on its own.
    pub fn to_command(self) -> ReplayCommand {
        ReplayCommand {
            tick: self.tick,
            issuer: self.issuer,
            seq: self.seq,
            kind: self.kind.to_owned(),
            payload: self.payload.to_vec(),
            outcome: self.outcome.to_outcome(),
        }
    }

    /// The command as a record of the simulation's command log, to submit it.
    pub fn to_record(self) -> CommandRecord {
        CommandRecord {
            tick: self.tick,
            issuer: Issuer(self.issuer),
            seq: self.seq,
            kind: self.kind.to_owned(),
            payload: self.payload.to_vec(),
            outcome: match self.outcome {
                ReplayOutcomeRef::Applied => CommandOutcome::Applied,
                ReplayOutcomeRef::Rejected(key) => CommandOutcome::Rejected {
                    key: key.to_owned(),
                },
            },
        }
    }

    /// Whether `record` is exactly this command, its outcome included.
    pub(crate) fn matches(self, record: &CommandRecord) -> bool {
        self == ReplayCommandRef::of_record(record)
    }
}

/// An internal command of a lane, borrowed from it. The fields are those of
/// [`DerivedCommand`], in the same order: both encode alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedCommandRef<'a> {
    /// The system that asked for the command, named as
    /// [`Replay::derived_naming`](crate::Replay::derived_naming) says.
    pub system: u32,
    /// The command as logged.
    #[serde(borrow)]
    pub command: ReplayCommandRef<'a>,
}

impl DerivedCommandRef<'_> {
    /// The command on its own.
    pub fn to_derived(self) -> DerivedCommand {
        DerivedCommand {
            system: self.system,
            command: self.command.to_command(),
        }
    }
}

/// A place in a lane: how many records are behind it. A cursor belongs to the
/// lane it came from, and to the records the lane had then.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LaneCursor {
    offset: usize,
    index: usize,
}

impl LaneCursor {
    /// The index of the record the cursor is at.
    pub fn index(self) -> usize {
        self.index
    }
}

/// The records of the external lane.
enum Commands {}

impl Kind for Commands {
    type Record<'a> = ReplayCommandRef<'a>;
}

/// The records of the internal lane.
enum Derived {}

impl Kind for Derived {
    type Record<'a> = DerivedCommandRef<'a>;
}

/// The external commands of a replay, in execution order. See the
/// [module docs](self).
#[derive(Clone, Default)]
pub struct CommandLane(Packed<Commands>);

impl CommandLane {
    /// An empty lane.
    pub fn new() -> CommandLane {
        CommandLane::default()
    }

    /// Number of commands.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the lane has no command.
    pub fn is_empty(&self) -> bool {
        self.0.len() == 0
    }

    /// Appends `command`.
    pub fn push(&mut self, command: ReplayCommandRef<'_>) {
        self.0.push(&command);
    }

    /// The command at `at` and the cursor past it; `None` at the end.
    pub fn read(&self, at: LaneCursor) -> Option<(ReplayCommandRef<'_>, LaneCursor)> {
        let (record, offset) = self.0.read(at.offset)?;
        let next = LaneCursor {
            offset,
            index: at.index + 1,
        };
        Some((record, next))
    }

    /// The commands in order.
    pub fn iter(&self) -> CommandIter<'_> {
        CommandIter {
            lane: self,
            at: LaneCursor::default(),
        }
    }

    /// Keeps the commands `keep` says yes to.
    pub fn retain(&mut self, mut keep: impl FnMut(ReplayCommandRef<'_>) -> bool) {
        let mut lane = CommandLane::new();
        for command in self.iter() {
            if keep(command) {
                lane.push(command);
            }
        }
        *self = lane;
    }

    /// The commands, each on its own: what a caller that edits them works on
    /// (`lane = edited.into()` puts them back).
    pub fn to_vec(&self) -> Vec<ReplayCommand> {
        self.iter().map(ReplayCommandRef::to_command).collect()
    }

    /// The lane in section `name`, of at most `max` commands.
    pub(crate) fn from_section(
        reader: &SectionReader<'_>,
        name: &str,
        max_len: u64,
        max: u64,
    ) -> Result<CommandLane, SaveError> {
        let count = Count {
            max,
            dump_values_each: VALUES_PER_LISTED_COMMAND,
        };
        reader.packed(name, max_len, count).map(CommandLane)
    }

    pub(crate) fn to_section(&self) -> Vec<u8> {
        self.0.to_section()
    }
}

/// The internal commands of a replay, in execution order. See the
/// [module docs](self).
#[derive(Clone, Default)]
pub struct DerivedLane(Packed<Derived>);

impl DerivedLane {
    /// An empty lane.
    pub fn new() -> DerivedLane {
        DerivedLane::default()
    }

    /// Number of commands.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the lane has no command.
    pub fn is_empty(&self) -> bool {
        self.0.len() == 0
    }

    /// Appends `command`.
    pub fn push(&mut self, command: DerivedCommandRef<'_>) {
        self.0.push(&command);
    }

    /// The command at `at` and the cursor past it; `None` at the end.
    pub fn read(&self, at: LaneCursor) -> Option<(DerivedCommandRef<'_>, LaneCursor)> {
        let (record, offset) = self.0.read(at.offset)?;
        let next = LaneCursor {
            offset,
            index: at.index + 1,
        };
        Some((record, next))
    }

    /// The commands in order.
    pub fn iter(&self) -> DerivedIter<'_> {
        DerivedIter {
            lane: self,
            at: LaneCursor::default(),
        }
    }

    /// Keeps the commands `keep` says yes to.
    pub fn retain(&mut self, mut keep: impl FnMut(DerivedCommandRef<'_>) -> bool) {
        let mut lane = DerivedLane::new();
        for command in self.iter() {
            if keep(command) {
                lane.push(command);
            }
        }
        *self = lane;
    }

    /// The commands, each on its own.
    pub fn to_vec(&self) -> Vec<DerivedCommand> {
        self.iter().map(DerivedCommandRef::to_derived).collect()
    }

    /// The lane in section `name`, of at most `max` commands.
    pub(crate) fn from_section(
        reader: &SectionReader<'_>,
        name: &str,
        max_len: u64,
        max: u64,
    ) -> Result<DerivedLane, SaveError> {
        let count = Count {
            max,
            dump_values_each: VALUES_PER_COMMAND,
        };
        reader.packed(name, max_len, count).map(DerivedLane)
    }

    pub(crate) fn to_section(&self) -> Vec<u8> {
        self.0.to_section()
    }
}

macro_rules! lane {
    ($lane:ident, $iter:ident, $item:ident, $owned:ident, $borrow:expr) => {
        /// The records of a lane, in order.
        #[derive(Clone)]
        pub struct $iter<'a> {
            lane: &'a $lane,
            at: LaneCursor,
        }

        impl<'a> Iterator for $iter<'a> {
            type Item = $item<'a>;

            fn next(&mut self) -> Option<Self::Item> {
                let (record, next) = self.lane.read(self.at)?;
                self.at = next;
                Some(record)
            }

            fn size_hint(&self) -> (usize, Option<usize>) {
                let left = self.lane.len() - self.at.index;
                (left, Some(left))
            }
        }

        impl ExactSizeIterator for $iter<'_> {}

        impl<'a> IntoIterator for &'a $lane {
            type Item = $item<'a>;
            type IntoIter = $iter<'a>;

            fn into_iter(self) -> $iter<'a> {
                self.iter()
            }
        }

        impl FromIterator<$owned> for $lane {
            fn from_iter<I: IntoIterator<Item = $owned>>(records: I) -> $lane {
                let mut lane = $lane::new();
                for record in records {
                    lane.push($borrow(&record));
                }
                lane
            }
        }

        impl From<Vec<$owned>> for $lane {
            fn from(records: Vec<$owned>) -> $lane {
                records.into_iter().collect()
            }
        }

        impl PartialEq for $lane {
            fn eq(&self, other: &$lane) -> bool {
                self.len() == other.len() && self.iter().eq(other.iter())
            }
        }

        impl Eq for $lane {}

        impl fmt::Debug for $lane {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_list().entries(self.iter()).finish()
            }
        }
    };
}

fn borrow_derived(command: &DerivedCommand) -> DerivedCommandRef<'_> {
    DerivedCommandRef {
        system: command.system,
        command: ReplayCommandRef::of(&command.command),
    }
}

lane!(
    CommandLane,
    CommandIter,
    ReplayCommandRef,
    ReplayCommand,
    ReplayCommandRef::of
);
lane!(
    DerivedLane,
    DerivedIter,
    DerivedCommandRef,
    DerivedCommand,
    borrow_derived
);

/// Bytes of one tick and its hash.
const HASH_LEN: usize = 16;

/// The `(tick, world hash after the tick)` records of a replay, in tick order,
/// sixteen bytes each.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TickHashes {
    /// The records, little endian: the tick, then the hash.
    bytes: Vec<u8>,
}

impl TickHashes {
    /// No record.
    pub fn new() -> TickHashes {
        TickHashes::default()
    }

    /// Number of records.
    pub fn len(&self) -> usize {
        self.bytes.len() / HASH_LEN
    }

    /// Whether there is no record.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Appends a record.
    pub fn push(&mut self, (tick, hash): (u64, u64)) {
        self.bytes.extend_from_slice(&tick.to_le_bytes());
        self.bytes.extend_from_slice(&hash.to_le_bytes());
    }

    /// Record number `index`.
    pub fn get(&self, index: usize) -> Option<(u64, u64)> {
        let start = index.checked_mul(HASH_LEN)?;
        self.bytes
            .get(start..start.checked_add(HASH_LEN)?)
            .map(decode_hash)
    }

    /// The newest record.
    pub fn last(&self) -> Option<(u64, u64)> {
        self.len().checked_sub(1).and_then(|index| self.get(index))
    }

    /// The records in order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (u64, u64)> + DoubleEndedIterator + '_ {
        self.bytes
            .as_chunks::<HASH_LEN>()
            .0
            .iter()
            .map(|record| decode_hash(record))
    }

    /// Keeps the records `keep` says yes to.
    pub fn retain(&mut self, mut keep: impl FnMut((u64, u64)) -> bool) {
        let mut write = 0;
        for read in (0..self.bytes.len()).step_by(HASH_LEN) {
            if keep(decode_hash(&self.bytes[read..read + HASH_LEN])) {
                self.bytes.copy_within(read..read + HASH_LEN, write);
                write += HASH_LEN;
            }
        }
        self.bytes.truncate(write);
    }

    /// The records, each on its own.
    pub fn to_vec(&self) -> Vec<(u64, u64)> {
        self.iter().collect()
    }

    /// Takes the bytes of a hashes section (a `u64` count, then the records) as
    /// the buffer. The caller has checked that the length fits the count.
    pub(crate) fn from_section(mut bytes: Vec<u8>) -> TickHashes {
        bytes.drain(..8.min(bytes.len()));
        TickHashes { bytes }
    }

    /// The hashes section these records make.
    pub(crate) fn to_section(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + self.bytes.len());
        out.extend_from_slice(&(self.len() as u64).to_le_bytes());
        out.extend_from_slice(&self.bytes);
        out
    }
}

/// The record in the sixteen bytes `record`.
fn decode_hash(record: &[u8]) -> (u64, u64) {
    let word = |at: usize| {
        record
            .get(at..at + 8)
            .and_then(|bytes| bytes.try_into().ok())
            .map_or(0, u64::from_le_bytes)
    };
    (word(0), word(8))
}

impl FromIterator<(u64, u64)> for TickHashes {
    fn from_iter<I: IntoIterator<Item = (u64, u64)>>(records: I) -> TickHashes {
        let mut hashes = TickHashes::new();
        for record in records {
            hashes.push(record);
        }
        hashes
    }
}

impl From<Vec<(u64, u64)>> for TickHashes {
    fn from(records: Vec<(u64, u64)>) -> TickHashes {
        records.into_iter().collect()
    }
}

impl fmt::Debug for TickHashes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}
