//! The timeline: seeking a simulation to an earlier or later tick (a
//! development-mode tool).
//!
//! A [`Timeline`] watches a simulation tick by tick ([`Timeline::observe`]) and
//! keeps two things beside it, neither of them state:
//!
//! - **keyframes**: a pointer copy of the world every
//!   [`TimelineConfig::interval`] ticks. A copy shares every column chunk with
//!   the live world until the world writes to it, so a keyframe costs only the
//!   chunks the simulation has since changed;
//! - **the external commands** that ran, in order. They are the only thing a
//!   replay has to feed (ADR-011): the internal ones the simulation derives again.
//!
//! [`Timeline::seek`] to tick `N` takes the nearest keyframe at or before `N`,
//! puts the simulation there ([`Sim::rewind_to`]) and replays the command suffix
//! up to `N`. The state it reaches is the state a direct run reaches: the same
//! world, the same hash, the same logs.
//!
//! # Keeping the cost down
//!
//! The bytes keyframes hold alone are counted by chunk allocation, each chunk
//! once however many keyframes share it ([`TimelineStats::held_bytes`]). When
//! they pass [`TimelineConfig::budget_bytes`] the keyframes older than
//! [`TimelineConfig::recent_window`] ticks are thinned logarithmically: the one
//! whose removal leaves the smallest gap relative to its age goes first, so the
//! spacing of old keyframes grows with their age and the recent ones stay dense.
//! The budget is a ceiling: when the old keyframes are not enough, the recent
//! ones are thinned the same way. The first and the newest keyframe are never
//! removed; if those two alone pass the budget, [`TimelineStats::over_budget`]
//! says so. Only canonical columns are counted; the event queue and the reverse
//! indexes a keyframe also keeps alive are small beside them. The log of external
//! commands is not bounded: a replay needs all of it, and it holds only what was
//! submitted from outside.
//!
//! # Rewound, forked
//!
//! After a seek back, the ticks ahead are still known ([`TimelineStats::head`]).
//! Running forward again **re-lives** them: [`Timeline::before_tick`] feeds the
//! commands that ran at each tick, so the world follows the recorded history. A
//! new command ([`Timeline::fork`]) is a different story: it ends that history,
//! and every keyframe and command from the current tick on is dropped. The
//! timeline continues from there.
//!
//! A seek drops what was waiting for a boundary: commands queued but not yet run
//! never reach the log, so a rewound timeline does not know them.
//!
//! # The whole history
//!
//! The timeline reads the commands out of the simulation's command log, so that
//! log must not be bounded
//! ([`SimConfig::command_log_limit`](parva_sim::SimConfig::command_log_limit)).
//! Once records drop out of it while a timeline records, the timeline cannot
//! tell what it missed: every later [`Timeline::seek`] is refused
//! ([`SeekError::LogDropped`]) rather than replaying to another world.

use std::collections::BTreeMap;
use std::time::Duration;

use parva_sim::{
    ChunkIdentities, CommandRecord, CommandSource, Issuer, RewindError, Sim, SubmitError,
    TickError, TickHash, World,
};

use crate::metrics::Stopwatch;

/// The default distance between keyframes, in ticks.
pub const DEFAULT_KEYFRAME_INTERVAL: u64 = 30;
/// The default budget for what keyframes hold alone, in bytes (256 MiB).
pub const DEFAULT_KEYFRAME_BUDGET: u64 = 256 * 1024 * 1024;
/// The default span of recent ticks that thinning leaves alone (a year of
/// daily ticks).
pub const DEFAULT_RECENT_WINDOW: u64 = 365;

/// Settings of a [`Timeline`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimelineConfig {
    /// Ticks between two keyframes. At least `1`.
    pub interval: u64,
    /// The bytes keyframes may hold alone before old ones are thinned.
    pub budget_bytes: u64,
    /// Keyframes this many ticks behind the head or newer are thinned only after
    /// every older one is.
    pub recent_window: u64,
}

impl Default for TimelineConfig {
    fn default() -> Self {
        TimelineConfig {
            interval: DEFAULT_KEYFRAME_INTERVAL,
            budget_bytes: DEFAULT_KEYFRAME_BUDGET,
            recent_window: DEFAULT_RECENT_WINDOW,
        }
    }
}

/// Why a timeline could not be set up.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TimelineError {
    /// A setting is out of range.
    #[error("invalid timeline configuration: {0}")]
    InvalidConfig(&'static str),
}

/// Why a seek did not complete.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SeekError {
    /// The host has no timeline ([`Host::enable_timeline`](crate::Host::enable_timeline)).
    #[error("no timeline is recording")]
    NoTimeline,
    /// No keyframe is at or before the tick (the timeline started later, or the
    /// keyframes of that span were thinned away).
    #[error("no keyframe at or before tick {requested}; the earliest is tick {earliest}")]
    NoKeyframe {
        /// The tick asked for.
        requested: u64,
        /// The tick of the earliest keyframe.
        earliest: u64,
    },
    /// The tick is past anything the timeline has seen.
    #[error("tick {requested} is ahead of the timeline, which reaches tick {head}")]
    AheadOfTimeline {
        /// The tick asked for.
        requested: u64,
        /// The newest tick the timeline knows.
        head: u64,
    },
    /// The simulation's command log dropped records since the timeline started
    /// (`SimConfig::command_log_limit`): commands may be missing from the
    /// timeline, so a replay would reach another world.
    #[error(
        "the command log dropped {dropped} record(s) since the timeline started; a timeline needs a simulation without `command_log_limit`"
    )]
    LogDropped {
        /// Records dropped since the timeline started.
        dropped: u64,
    },
    /// The keyframe was taken with other resources (another content).
    #[error("the keyframe was taken with other resources than the simulation runs with")]
    ContentMismatch,
    /// The keyframe has other tables than the simulation.
    #[error("the keyframe does not have the tables of this simulation")]
    TableMismatch,
    /// A recorded command could not be fed back.
    #[error("a recorded command could not be fed back: {0}")]
    Resubmit(SubmitError),
    /// The replay failed; the simulation is halted.
    #[error("the replay failed: {0}")]
    Replay(TickError),
    /// The replay panicked; the simulation is halted.
    #[error("the replay panicked: {0}")]
    Panicked(String),
}

impl SeekError {
    /// Whether the simulation is exactly as it was before the seek. After the
    /// other errors it is part way along a replay and cannot be trusted.
    pub fn leaves_state_intact(&self) -> bool {
        matches!(
            self,
            SeekError::NoTimeline
                | SeekError::NoKeyframe { .. }
                | SeekError::AheadOfTimeline { .. }
                | SeekError::LogDropped { .. }
                | SeekError::ContentMismatch
                | SeekError::TableMismatch
        )
    }
}

impl From<RewindError> for SeekError {
    fn from(error: RewindError) -> Self {
        match error {
            RewindError::ContentMismatch => SeekError::ContentMismatch,
            RewindError::TableMismatch => SeekError::TableMismatch,
        }
    }
}

/// What a seek did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeekReport {
    /// The tick the simulation was at.
    pub from_tick: u64,
    /// The tick it is at now.
    pub to_tick: u64,
    /// The tick the replay started from: a keyframe's, or `from_tick` when the
    /// seek went forward from where the simulation was.
    pub replay_from: u64,
    /// Whether the simulation was put back at a keyframe.
    pub rewound: bool,
    /// Ticks the replay ran.
    pub replayed_ticks: u64,
    /// Commands the replay fed back.
    pub replayed_commands: u64,
    /// Wall time the seek took.
    pub elapsed: Duration,
}

/// What a timeline holds, for reporting and for tuning the interval and budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimelineStats {
    /// Keyframes held.
    pub keyframes: usize,
    /// The tick of the earliest keyframe.
    pub first_keyframe: u64,
    /// The tick of the newest keyframe.
    pub last_keyframe: u64,
    /// Bytes of chunks the keyframes keep alive, each allocation counted once.
    /// Includes the chunks still shared with the live world, so it is an upper
    /// bound of what keyframes cost beyond the live state.
    pub held_bytes: u64,
    /// The budget.
    pub budget_bytes: u64,
    /// Whether the first and the newest keyframe alone pass the budget (every
    /// other one was thinned).
    pub over_budget: bool,
    /// Keyframes thinned so far.
    pub thinned: u64,
    /// The newest tick the timeline knows.
    pub head: u64,
    /// External commands kept for the replay.
    pub commands: usize,
}

/// A saved state.
#[derive(Debug)]
struct Keyframe {
    world: World,
    applied_seqs: Vec<(Issuer, u64)>,
    chunks: ChunkIdentities,
}

/// A chunk allocation some keyframes keep alive.
#[derive(Clone, Copy, Debug)]
struct Held {
    keyframes: u32,
    bytes: usize,
}

/// Keyframes and the command log of a simulation. See the [module docs](self).
#[derive(Debug)]
pub struct Timeline {
    config: TimelineConfig,
    keyframes: BTreeMap<u64, Keyframe>,
    held: BTreeMap<usize, Held>,
    held_bytes: u64,
    /// Every command that reached a boundary, with its lane, in execution order
    /// (so by tick). A seek hands the part before a keyframe back to the
    /// simulation as its own log; the external ones are what a replay feeds.
    log: Vec<(CommandRecord, CommandSource)>,
    /// The world hash after every tick the timeline saw, for the same reason.
    hashes: Vec<TickHash>,
    /// Ticks before this one are fully recorded: it is the newest tick the
    /// timeline knows, and the line a seek back leaves behind.
    head: u64,
    /// How many entries of the simulation's command log were looked at.
    seen: usize,
    /// How many entries of the simulation's hash log were looked at.
    seen_hashes: usize,
    /// What the command log had dropped when the timeline started.
    dropped_at_start: u64,
    /// Records dropped since then, as soon as any were seen; it never goes back.
    lost: u64,
    thinned: u64,
    over_budget: bool,
}

impl Timeline {
    /// A timeline that starts at `sim`'s current state, with a keyframe there.
    ///
    /// # Errors
    ///
    /// The interval must be at least `1`.
    pub fn new(sim: &Sim, config: TimelineConfig) -> Result<Timeline, TimelineError> {
        if config.interval == 0 {
            return Err(TimelineError::InvalidConfig(
                "interval must be at least 1 tick",
            ));
        }
        let mut timeline = Timeline {
            config,
            keyframes: BTreeMap::new(),
            held: BTreeMap::new(),
            held_bytes: 0,
            log: sim
                .command_log()
                .sourced()
                .map(|(record, source)| (record.clone(), source))
                .collect(),
            hashes: sim.hash_log().entries().to_vec(),
            head: sim.tick(),
            seen: sim.command_log().len(),
            seen_hashes: sim.hash_log().len(),
            dropped_at_start: sim.command_log().dropped(),
            lost: 0,
            thinned: 0,
            over_budget: false,
        };
        timeline.keep(sim);
        Ok(timeline)
    }

    /// The settings.
    pub fn config(&self) -> &TimelineConfig {
        &self.config
    }

    /// The newest tick the timeline knows.
    pub fn head(&self) -> u64 {
        self.head
    }

    /// Whether `tick` is behind the newest tick the timeline knows: running on
    /// from there replays recorded history until a new command forks it.
    pub fn is_rewound(&self, tick: u64) -> bool {
        tick < self.head
    }

    /// The ticks that have a keyframe, ascending.
    pub fn keyframe_ticks(&self) -> impl Iterator<Item = u64> + '_ {
        self.keyframes.keys().copied()
    }

    /// What the timeline holds.
    pub fn stats(&self) -> TimelineStats {
        TimelineStats {
            keyframes: self.keyframes.len(),
            first_keyframe: self.keyframes.keys().next().copied().unwrap_or(0),
            last_keyframe: self.keyframes.keys().next_back().copied().unwrap_or(0),
            held_bytes: self.held_bytes,
            budget_bytes: self.config.budget_bytes,
            over_budget: self.over_budget,
            thinned: self.thinned,
            head: self.head,
            commands: self
                .log
                .iter()
                .filter(|(_, source)| *source == CommandSource::External)
                .count(),
        }
    }

    /// Takes in what the simulation did since the last call: the external
    /// commands that ran, and a keyframe when the newest one is `interval` ticks
    /// behind. Call it after every tick (a missed tick only makes a keyframe
    /// late). While the simulation re-lives recorded history it records nothing
    /// new.
    pub fn observe(&mut self, sim: &Sim) {
        // Noted when it happens: a later rewind may hide it from the log.
        self.note_dropped(sim);
        let tick = sim.tick();
        let log = sim.command_log();
        if log.len() < self.seen {
            // Something outside the timeline rewound the simulation.
            self.seen = log.len();
        }
        for (record, source) in log.sourced().skip(self.seen) {
            if record.tick >= self.head {
                self.log.push((record.clone(), source));
            }
        }
        self.seen = log.len();
        let hashes = sim.hash_log().entries();
        if hashes.len() < self.seen_hashes {
            self.seen_hashes = hashes.len();
        }
        for entry in &hashes[self.seen_hashes..] {
            if entry.tick >= self.head {
                self.hashes.push(*entry);
            }
        }
        self.seen_hashes = hashes.len();
        self.head = self.head.max(tick);

        let newest = self.keyframes.range(..=tick).next_back().map(|(at, _)| *at);
        let due = match newest {
            Some(at) => at != tick && tick - at >= self.config.interval,
            None => true,
        };
        if due {
            self.keep(sim);
            self.thin();
        }
    }

    /// Before a tick runs: when the simulation is behind the head, feeds back
    /// the commands that ran at this tick, so the world follows the recorded
    /// history. Nothing to do at the head. Returns how many were fed.
    ///
    /// # Errors
    ///
    /// A recorded command the simulation does not take.
    pub fn before_tick(&mut self, sim: &mut Sim) -> Result<usize, SubmitError> {
        let tick = sim.tick();
        if tick >= self.head {
            return Ok(0);
        }
        let start = self.log.partition_point(|(record, _)| record.tick < tick);
        let due = self.external_at(start, tick);
        sim.submit_replay(&due)?;
        Ok(due.len())
    }

    /// A new command arrives at `tick`: the recorded history from there on is
    /// over. Drops the commands and the keyframes after it and makes `tick` the
    /// head. Nothing happens at the head.
    pub fn fork(&mut self, tick: u64) {
        if tick >= self.head {
            return;
        }
        let keep = self.boundary_end(tick);
        self.log.truncate(keep);
        self.hashes
            .truncate(self.hashes.partition_point(|entry| entry.tick < tick));
        let later: Vec<u64> = self
            .keyframes
            .range(tick.saturating_add(1)..)
            .map(|(at, _)| *at)
            .collect();
        for at in later {
            self.drop_keyframe(at);
        }
        self.head = tick;
    }

    /// Puts `sim` at the state it had at `tick`, and leaves it there.
    ///
    /// Going forward from where the simulation is needs no keyframe: the
    /// recorded commands are fed and the ticks run. Going back (or recovering
    /// from a halt) takes the nearest keyframe at or before `tick` and replays
    /// from it. Commands waiting for a boundary are dropped by a rewind.
    ///
    /// # Errors
    ///
    /// [`SeekError`]. After `Resubmit`, `Replay` and `Panicked` the simulation
    /// is part way along the replay ([`SeekError::leaves_state_intact`]).
    pub fn seek(&mut self, sim: &mut Sim, tick: u64) -> Result<SeekReport, SeekError> {
        let timer = Stopwatch::start();
        let from = sim.tick();
        // Before anything is rewound: the log still says what it dropped.
        self.note_dropped(sim);
        if self.lost > 0 {
            return Err(SeekError::LogDropped { dropped: self.lost });
        }
        if tick > self.head {
            return Err(SeekError::AheadOfTimeline {
                requested: tick,
                head: self.head,
            });
        }
        let mut report = SeekReport {
            from_tick: from,
            to_tick: tick,
            replay_from: from,
            rewound: false,
            replayed_ticks: 0,
            replayed_commands: 0,
            elapsed: Duration::ZERO,
        };
        if tick == from && !sim.is_halted() {
            return Ok(report);
        }

        // Forward from where the simulation is, unless a keyframe closer to the
        // target than the simulation is exists: then it is cheaper to start there.
        let forward = from <= tick && !sim.is_halted() && sim.pending_commands() == 0;
        let nearest = self.keyframes.range(..=tick).next_back();
        let start = match nearest {
            Some((at, _)) if forward && *at <= from => from,
            _ => {
                let earliest = self.keyframes.keys().next().copied().unwrap_or(0);
                let (at, frame) = nearest.ok_or(SeekError::NoKeyframe {
                    requested: tick,
                    earliest,
                })?;
                let commands = self.boundary_end(*at);
                let hashes = self.hashes.partition_point(|entry| entry.tick < *at);
                sim.rewind_to(
                    &frame.world,
                    &frame.applied_seqs,
                    &self.log[..commands],
                    &self.hashes[..hashes],
                )?;
                report.rewound = true;
                *at
            }
        };
        report.replay_from = start;

        let mut next = self.log.partition_point(|(record, _)| record.tick < start);
        while sim.tick() < tick {
            let now = sim.tick();
            let due = self.external_at(next, now);
            sim.submit_replay(&due).map_err(SeekError::Resubmit)?;
            report.replayed_commands += due.len() as u64;
            next += self.log[next..]
                .iter()
                .take_while(|(record, _)| record.tick == now)
                .count();
            sim.step().map_err(SeekError::Replay)?;
            report.replayed_ticks += 1;
        }
        self.seen = sim.command_log().len();
        self.seen_hashes = sim.hash_log().len();
        report.elapsed = timer.elapsed();
        Ok(report)
    }

    /// Remembers that the simulation's command log dropped records.
    fn note_dropped(&mut self, sim: &Sim) {
        let dropped = sim.command_log().dropped();
        self.lost = self.lost.max(dropped.saturating_sub(self.dropped_at_start));
    }

    /// The end of the log up to the boundary of `tick`: every record before it,
    /// and the content swaps made at it. A swap comes before the commands of its
    /// tick, and a state taken at `tick` after the swap carries its resources, so
    /// the swap is part of the history behind that state.
    fn boundary_end(&self, tick: u64) -> usize {
        let before = self.log.partition_point(|(record, _)| record.tick < tick);
        before
            + self.log[before..]
                .iter()
                .take_while(|(record, source)| {
                    record.tick == tick && *source == CommandSource::Engine
                })
                .count()
    }

    /// The external commands of the log from entry `from` that ran at `tick`.
    fn external_at(&self, from: usize, tick: u64) -> Vec<&CommandRecord> {
        self.log[from..]
            .iter()
            .take_while(|(record, _)| record.tick == tick)
            .filter(|(_, source)| *source == CommandSource::External)
            .map(|(record, _)| record)
            .collect()
    }

    /// Takes a keyframe of `sim`'s current state.
    fn keep(&mut self, sim: &Sim) {
        let tick = sim.tick();
        if self.keyframes.contains_key(&tick) {
            return;
        }
        let world = sim.world().clone();
        let chunks = ChunkIdentities::of(&world);
        for (addr, bytes) in chunks.iter() {
            let held = self.held.entry(addr).or_insert(Held {
                keyframes: 0,
                bytes,
            });
            if held.keyframes == 0 {
                self.held_bytes = self.held_bytes.saturating_add(bytes as u64);
            }
            held.keyframes += 1;
        }
        self.keyframes.insert(
            tick,
            Keyframe {
                world,
                applied_seqs: sim.applied_seqs(),
                chunks,
            },
        );
    }

    fn drop_keyframe(&mut self, tick: u64) {
        let Some(frame) = self.keyframes.remove(&tick) else {
            return;
        };
        for (addr, _) in frame.chunks.iter() {
            if let Some(held) = self.held.get_mut(&addr) {
                held.keyframes -= 1;
                if held.keyframes == 0 {
                    self.held_bytes = self.held_bytes.saturating_sub(held.bytes as u64);
                    self.held.remove(&addr);
                }
            }
        }
    }

    /// Thins keyframes until the budget holds: the old ones first, then, when
    /// that is not enough, the recent ones too (the budget is a ceiling). Only the
    /// first and the newest keyframe are never dropped, so `over_budget` means
    /// even those two are more than the budget.
    fn thin(&mut self) {
        self.over_budget = false;
        while self.held_bytes > self.config.budget_bytes {
            let Some(victim) = self
                .thinnest(self.config.recent_window)
                .or_else(|| self.thinnest(0))
            else {
                self.over_budget = true;
                return;
            };
            self.drop_keyframe(victim);
            self.thinned += 1;
        }
    }

    /// The keyframe more than `protected` ticks behind the head whose removal
    /// leaves the smallest gap relative to its age. Never the first keyframe and
    /// never the newest.
    fn thinnest(&self, protected: u64) -> Option<u64> {
        let ticks: Vec<u64> = self.keyframes.keys().copied().collect();
        let mut best: Option<(u64, u128, u128)> = None;
        for window in ticks.windows(3) {
            let (before, tick, after) = (window[0], window[1], window[2]);
            let age = self.head.saturating_sub(tick);
            if age <= protected || age == 0 {
                continue;
            }
            // Compare `gap / age` of two candidates without dividing.
            let gap = u128::from(after - before);
            let age = u128::from(age);
            let better = match best {
                None => true,
                Some((_, best_gap, best_age)) => gap * best_age < best_gap * age,
            };
            if better {
                best = Some((tick, gap, age));
            }
        }
        best.map(|(tick, _, _)| tick)
    }
}
