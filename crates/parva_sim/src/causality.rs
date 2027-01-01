//! The causality log: what the engine decided, and why (a development-mode tool).
//!
//! With the log on ([`Sim::set_causality`](crate::Sim::set_causality)) the tick keeps one
//! compact [`DecisionRecord`] for every decision it takes, in a ring of bounded
//! size (the oldest go first, [`CausalityLog::dropped`] counts them):
//!
//! - a **command** that reached a tick boundary, applied or refused, from the
//!   external lane or the internal one. A decide system's choice (an AI decision)
//!   reaches the engine as an internal command, so it is here too, with the system
//!   that asked ([`CommandSource::Internal`]). A refusal carries the whole
//!   [`Denial`], the "why not" tree the player sees;
//! - an **event subscriber** that ran: the event's kind and sequence number, the
//!   handler, the payload, and the rows it added to the `event_history` table
//!   (event definition, scope row, tick) when the handler declares that table.
//!
//! Each row of a [row system](crate::SystemSpec::decide_each) leaves one more
//! record, an [`AiDecision`], in a **ring of its own** of the same size
//! ([`CausalityLog::ai_decisions`]): an AI of many actors decides far more often
//! than commands and events happen, and must not push those out. It says who
//! decided, how much was looked at, what was chosen, which commands were asked
//! for, and whether the row acted, did nothing or failed. The candidates and
//! their score trees are not kept: the tick is played again with a tool that
//! captures them as they are worked out (ADR-021). What became of an order is in
//! the command records of the next tick, under the same system key and issuer.
//!
//! Each leg of a [ledger](crate::ledger) posting is a [`PostingRecord`] in a
//! **third ring** ([`CausalityLog::postings`]), with the command, system or event
//! that posted it. The legs of one posting share an id, so the other side of an
//! entry is at hand; a posting leaves the ring as a whole.
//!
//! The record is compact on purpose. What it does not keep is the derivation (the
//! rule tree, the modifier breakdown) behind a refusal or a firing: the language is
//! pure and the simulation deterministic, so that tree is **recomputed** when it is
//! asked for, from the record and the state of the record's tick (a timeline's
//! keyframe and replay give that state). The record holds exactly what that needs:
//! the tick, the command or the event with its payload, and where its random draws
//! came from.
//!
//! # Where the dice came from
//!
//! Every record carries the [`RngCoord`] its draws come from and `rng_calls`, how
//! many random streams it took ([`ApplyCtx::rng_calls`](crate::ApplyCtx::rng_calls)).
//! A stream is keyed by the world seed, the record's tick, that coordinate, and the
//! `(entity, purpose)` the code asked with, so [`RngCoord::rng`] reproduces any
//! draw of the decision exactly; an explain tree recomputed at the record's tick
//! can say which draw a random choice came from. The coordinate is derived from
//! what ran: `(issuer, seq)` and the lane for a command, `(event_seq, subscriber)`
//! for an event subscriber.
//!
//! None of this is state: the world, its hash and its saves do not know the log,
//! and a rewind drops the records of the ticks it takes back.

use std::collections::VecDeque;

use parva_det::Fx;

use crate::attribution::Writer;
use crate::command::{Denial, Issuer};
use crate::effect::RngCoord;
use crate::events::EventKind;
use crate::ledger::{Party, Posting, Reason, Unit};
use crate::log::CommandSource;
use crate::system::{RowFailure, SystemKey};
use crate::tag::TaggedRow;

/// The ring's default size, in records.
pub const DEFAULT_CAUSALITY_CAPACITY: usize = 65_536;
/// The most records a ring may be asked to keep.
pub const MAX_CAUSALITY_CAPACITY: usize = 1 << 22;

/// What came of a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecisionOutcome {
    /// It validated and applied.
    Applied,
    /// It was refused, and why.
    Rejected(Denial),
}

/// A command that reached a tick boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandDecision {
    /// Who issued it.
    pub issuer: Issuer,
    /// The issuer's sequence number (the position at the boundary for an
    /// internal command).
    pub seq: u64,
    /// The command's `KIND`.
    pub kind: String,
    /// The lane it came from; the system that asked, for an internal command.
    pub source: CommandSource,
    /// Its canonical payload.
    pub payload: Vec<u8>,
    /// Applied or refused.
    pub outcome: DecisionOutcome,
    /// Where its random draws come from. With the world seed
    /// ([`SimConfig::seed`](crate::SimConfig::seed)) and the record's tick,
    /// [`RngCoord::rng`] gives the stream of every draw it took.
    pub rng: RngCoord,
    /// Random streams it took while applying (`0` when it was refused before).
    pub rng_calls: u32,
}

/// A row an event subscriber added to the `event_history` table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventFiring {
    /// The row's insertion order in the ring.
    pub history_seq: u64,
    /// The event definition, as its content index.
    pub def: u32,
    /// The row it fired for (packed raw id).
    pub scope: u64,
    /// The option chosen, or [`EVENT_NONE_OPTION`](crate::EVENT_NONE_OPTION).
    pub option: u32,
}

/// An event subscriber that ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventDecision {
    /// The event's kind.
    pub kind: EventKind,
    /// The event's sequence number.
    pub event_seq: u64,
    /// The tick the event was due at.
    pub due: u64,
    /// Position of the subscriber among those of the kind (from `0`).
    pub subscriber: u32,
    /// The subscriber's name.
    pub handler: &'static str,
    /// The event's payload.
    pub payload: Vec<u8>,
    /// Where the subscriber's random draws come from (see [`CommandDecision::rng`]).
    pub rng: RngCoord,
    /// Random streams the subscriber took.
    pub rng_calls: u32,
    /// The `event_history` rows the subscriber added, in insertion order.
    pub fired: Vec<EventFiring>,
}

/// What came of one row of a row system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiOutcome {
    /// It chose something or asked for a command.
    Acted,
    /// It chose nothing.
    Nothing,
    /// It failed, and what it had emitted was dropped.
    Failed(RowFailure),
}

/// Something a row chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChosenOption {
    /// What it is, in the words of whoever decided (an action, a goal).
    pub name: &'static str,
    /// The row it is about.
    pub target: Option<TaggedRow>,
    /// The score it was chosen with.
    pub score: Fx,
}

/// A command a row asked for. It runs at the next tick boundary; its record there
/// has the same system key, issuer, kind and payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiOrder {
    /// Who the command is issued for.
    pub issuer: Issuer,
    /// The command's `KIND`.
    pub kind: &'static str,
    /// Its canonical payload.
    pub payload: Vec<u8>,
}

/// What a row tells the causality log about how it decided
/// ([`EffectSink::decision_note`](crate::EffectSink::decision_note)): what the
/// engine cannot see in what the row emitted. A row that fills it in twice adds up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecisionNote {
    /// Candidates looked at.
    pub considered: u32,
    /// Candidates that got a score.
    pub scored: u32,
    /// Nodes walked to find candidates.
    pub nodes: u32,
    /// Route searches made.
    pub routes: u32,
    /// Whether a limit of the decider's own left something out.
    pub truncated: bool,
    /// What was chosen.
    pub chosen: Vec<ChosenOption>,
}

/// One row of a row system at one tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiDecision {
    /// The key of the system, as in the source of its commands.
    pub system: SystemKey,
    /// Its name.
    pub system_name: &'static str,
    /// The table of the row.
    pub table: &'static str,
    /// The row that decided, as a packed raw id.
    pub actor: u64,
    /// Candidates looked at; `0` for a row that left no [`DecisionNote`].
    pub considered: u32,
    /// Candidates that got a score.
    pub scored: u32,
    /// Nodes walked to find candidates.
    pub nodes: u32,
    /// Route searches made.
    pub routes: u32,
    /// Units the row took of its [`WorkBudget`](crate::WorkBudget).
    pub work: u32,
    /// Whether a limit left something out.
    pub truncated: bool,
    /// What was chosen; nothing for a row that failed.
    pub chosen: Vec<ChosenOption>,
    /// The commands asked for, in order; none for a row that failed.
    pub orders: Vec<AiOrder>,
    /// Whether it acted.
    pub outcome: AiOutcome,
}

/// One entry of the ring of the row systems.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiRecord {
    /// Order of the record since the log was switched on; the two rings share
    /// the numbers.
    pub id: u64,
    /// The tick it was decided in.
    pub tick: u64,
    /// What the row decided.
    pub decision: AiDecision,
}

/// One leg of a ledger posting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PostingRecord {
    /// The posting; its legs share it. The rings share the numbers.
    pub id: u64,
    /// The tick it was posted in.
    pub tick: u64,
    /// The command, system or event that posted it.
    pub source: Writer,
    /// The account.
    pub party: Party,
    /// What moved.
    pub unit: Unit,
    /// What the account gained; negative for what left it.
    pub delta: Fx,
    /// Why.
    pub reason: Reason,
}

/// One decision of the tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// A command at its boundary.
    Command(CommandDecision),
    /// An event subscriber.
    Event(EventDecision),
}

/// One entry of the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionRecord {
    /// Order of the record since the log was switched on (never reused).
    pub id: u64,
    /// The tick it was decided in.
    pub tick: u64,
    /// What was decided.
    pub decision: Decision,
}

/// The ring of decisions. See the [module docs](self).
#[derive(Clone, Debug)]
pub struct CausalityLog {
    capacity: usize,
    records: VecDeque<DecisionRecord>,
    next_id: u64,
    dropped: u64,
    ai: VecDeque<AiRecord>,
    ai_dropped: u64,
    postings: VecDeque<PostingRecord>,
    postings_dropped: u64,
    /// The postings of what is running now, until it is known to stand.
    pub(crate) pending: Vec<Vec<Posting>>,
}

impl CausalityLog {
    pub(crate) fn new(capacity: usize) -> CausalityLog {
        let capacity = capacity.clamp(1, MAX_CAUSALITY_CAPACITY);
        CausalityLog {
            capacity,
            records: VecDeque::new(),
            next_id: 0,
            dropped: 0,
            ai: VecDeque::new(),
            ai_dropped: 0,
            postings: VecDeque::new(),
            postings_dropped: 0,
            pending: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, tick: u64, decision: Decision) {
        if self.records.len() >= self.capacity {
            self.records.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        let id = self.take_id();
        self.records
            .push_back(DecisionRecord { id, tick, decision });
    }

    pub(crate) fn push_ai(&mut self, tick: u64, decision: AiDecision) {
        if self.ai.len() >= self.capacity {
            self.ai.pop_front();
            self.ai_dropped = self.ai_dropped.saturating_add(1);
        }
        let id = self.take_id();
        self.ai.push_back(AiRecord { id, tick, decision });
    }

    /// Keeps the pending postings as those of `source`.
    pub(crate) fn commit_postings(&mut self, tick: u64, source: Writer) {
        for legs in std::mem::take(&mut self.pending) {
            // A posting larger than the ring would leave half of itself.
            if legs.len() > self.capacity {
                self.postings_dropped = self.postings_dropped.saturating_add(legs.len() as u64);
                continue;
            }
            while self.postings.len() + legs.len() > self.capacity {
                let Some(oldest) = self.postings.front().map(|record| record.id) else {
                    break;
                };
                while self
                    .postings
                    .front()
                    .is_some_and(|record| record.id == oldest)
                {
                    self.postings.pop_front();
                    self.postings_dropped = self.postings_dropped.saturating_add(1);
                }
            }
            let id = self.take_id();
            self.postings
                .extend(legs.into_iter().map(|leg| PostingRecord {
                    id,
                    tick,
                    source,
                    party: leg.party,
                    unit: leg.unit,
                    delta: leg.delta,
                    reason: leg.reason,
                }));
        }
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// Forgets the records of `tick` and later: the ticks a rewind takes back.
    pub(crate) fn truncate_from(&mut self, tick: u64) {
        while self
            .records
            .back()
            .is_some_and(|record| record.tick >= tick)
        {
            self.records.pop_back();
        }
        while self.ai.back().is_some_and(|record| record.tick >= tick) {
            self.ai.pop_back();
        }
        while self
            .postings
            .back()
            .is_some_and(|record| record.tick >= tick)
        {
            self.postings.pop_back();
        }
        self.pending.clear();
    }

    /// The most records each ring keeps.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Records of commands and events kept now.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether nothing is kept.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Records the ring pushed out to stay within its capacity.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// The records of commands and events kept, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &DecisionRecord> + '_ {
        self.records.iter()
    }

    /// The records decided in `tick`, in the order they were decided.
    pub fn at_tick(&self, tick: u64) -> impl Iterator<Item = &DecisionRecord> + '_ {
        self.records
            .iter()
            .filter(move |record| record.tick == tick)
    }

    /// The legs of the ledger postings kept, oldest first.
    pub fn postings(&self) -> impl DoubleEndedIterator<Item = &PostingRecord> + '_ {
        self.postings.iter()
    }

    /// Legs the ring of the postings pushed out.
    pub fn postings_dropped(&self) -> u64 {
        self.postings_dropped
    }

    /// The records of the row systems kept, oldest first.
    pub fn ai_decisions(&self) -> impl DoubleEndedIterator<Item = &AiRecord> + '_ {
        self.ai.iter()
    }

    /// Records the ring of the row systems pushed out.
    pub fn ai_dropped(&self) -> u64 {
        self.ai_dropped
    }

    /// The command records, oldest first.
    pub fn commands(&self) -> impl Iterator<Item = (&DecisionRecord, &CommandDecision)> + '_ {
        self.records
            .iter()
            .filter_map(|record| match &record.decision {
                Decision::Command(command) => Some((record, command)),
                Decision::Event(_) => None,
            })
    }

    /// The commands that were refused, oldest first.
    pub fn rejections(
        &self,
    ) -> impl Iterator<Item = (&DecisionRecord, &CommandDecision, &Denial)> + '_ {
        self.commands()
            .filter_map(|(record, command)| match &command.outcome {
                DecisionOutcome::Rejected(denial) => Some((record, command, denial)),
                DecisionOutcome::Applied => None,
            })
    }

    /// The records of the command `(issuer, seq)`, whichever lane and tick.
    pub fn command(
        &self,
        issuer: Issuer,
        seq: u64,
    ) -> impl Iterator<Item = (&DecisionRecord, &CommandDecision)> + '_ {
        self.commands()
            .filter(move |(_, command)| command.issuer == issuer && command.seq == seq)
    }

    /// The subscriber records of the event with sequence number `event_seq`.
    pub fn event(
        &self,
        event_seq: u64,
    ) -> impl Iterator<Item = (&DecisionRecord, &EventDecision)> + '_ {
        self.events()
            .filter(move |(_, event)| event.event_seq == event_seq)
    }

    /// The event subscriber records, oldest first.
    pub fn events(&self) -> impl Iterator<Item = (&DecisionRecord, &EventDecision)> + '_ {
        self.records
            .iter()
            .filter_map(|record| match &record.decision {
                Decision::Event(event) => Some((record, event)),
                Decision::Command(_) => None,
            })
    }
}
