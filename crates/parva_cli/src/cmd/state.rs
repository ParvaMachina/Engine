//! A state to look at: a save, or a replay played to a tick.
//!
//! `inspect`, `query`, `diff` and `explain` all begin the same way: they are
//! given a file and need a world. A **save** is one world; it is loaded with
//! the game's table registry and needs no content (looking at an old save with
//! other content is legitimate). A **replay** is a start and a log; it is built
//! from its content (so it is held to the same identity checks `replay` makes),
//! and played to the tick asked for with [`Player`], which is what makes the
//! questions that need history possible (who wrote a cell, why a command was
//! refused).
//!
//! Files are untrusted input: they are read under the container ceilings
//! ([`Limits`]) and the kind is told from the magic bytes, not from the name.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Args;
use parva_ai::DecisionTracer;
use parva_rules::{EventTracer, Moment, Watch};
use parva_save::{Expect, Limits, load_save};
use parva_sim::{Sim, World};
use schemars::JsonSchema;
use serde::Serialize;

use super::explain_actor::{ActorSpec, Watched};
use super::explain_why::{CellSpec, Journal};
use super::playback::Player;
use super::replay::prepare;
use super::run::MAX_TICKS;
use super::{ContentArgs, hash, path_text, read_file, save_error};
use crate::codes;
use crate::game::Game;
use crate::output::CliError;

/// The records each ring of the causality log keeps while an actor is explained:
/// enough for the decisions of two ticks of a game with many actors, so that the
/// ones asked about are not pushed out before the replay stops.
const ACTOR_LOG_CAPACITY: usize = 1 << 18;

/// Which file a state is read from, and how far to play it.
#[derive(Args, Clone, Debug)]
pub struct StateArgs {
    /// A save or a replay file (told apart by their magic bytes).
    #[arg(value_name = "FILE")]
    pub file: PathBuf,
    /// For a replay: the tick to play to (from its start tick to its end tick;
    /// default its end). A save is at the one tick it was written at.
    #[arg(long, value_name = "TICK")]
    pub tick: Option<u64>,
    /// Content layers a replay (or, for `explain --why`, a save) is built from.
    #[command(flatten)]
    pub content: ContentArgs,
    /// Play a replay (or, for `explain --why`, load a save) even when it was
    /// made with other content or another map.
    #[arg(long)]
    pub ignore_identity: bool,
}

/// What a state came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// A save file.
    Save,
    /// A replay file, played to a tick.
    Replay,
}

impl SourceKind {
    /// The name used in the output.
    pub fn name(self) -> &'static str {
        match self {
            SourceKind::Save => "save",
            SourceKind::Replay => "replay",
        }
    }
}

/// Which development observers a replay is played with. They never change the
/// world, its hash or its saves.
#[derive(Clone, Debug, Default)]
pub(crate) struct Observers {
    /// Record who wrote every cell last.
    pub(crate) attribution: bool,
    /// Record what every command and event subscriber decided.
    pub(crate) causality: bool,
    /// Trace the content events of the last tick played, and the watched one.
    pub(crate) events: Option<Option<Watch>>,
    /// Watch the decisions of this actor. The tick asked for is then the one of
    /// the decision, and the replay is played past it far enough to see what
    /// became of its orders.
    pub(crate) actor: Option<ActorSpec>,
    /// Gather the postings of this balance in the month of the last tick played.
    pub(super) journal: Option<CellSpec>,
}

/// What a state holds: the world of a save, or the simulation a replay was played in.
enum Held {
    World(Box<World>),
    Sim(Box<Sim>),
}

/// A world, and the simulation it was played in when it came from a replay.
pub(crate) struct State {
    /// What it was read from.
    pub(crate) kind: SourceKind,
    /// The file.
    pub(crate) file: PathBuf,
    held: Held,
    /// The first and last tick a replay spans; a save's tick twice.
    pub(crate) span: (u64, u64),
    /// The game and the content the state belongs to, as the file says.
    pub(crate) game_id: String,
    /// What followed the content events while a replay was played.
    tracer: Option<Arc<EventTracer>>,
    /// The actor watched while a replay was played.
    watched: Option<Watched>,
    /// The entries gathered while a replay was played.
    journal: Option<Journal>,
}

/// The magic of a save file.
const MAGIC_SAVE: &[u8; 4] = b"PRVA";
/// The magic of a replay file.
const MAGIC_REPLAY: &[u8; 4] = b"PRVR";

impl State {
    /// The world.
    pub(crate) fn world(&self) -> &World {
        match &self.held {
            Held::World(world) => world,
            Held::Sim(sim) => sim.world(),
        }
    }

    /// The simulation, when the state was played from a replay.
    pub(crate) fn sim(&self) -> Option<&Sim> {
        match &self.held {
            Held::World(_) => None,
            Held::Sim(sim) => Some(sim),
        }
    }

    /// The clock the rule language reads: the simulation's date, when there is one.
    pub(crate) fn moment(&self) -> Moment {
        let tick = self.world().tick();
        let date = self.sim().and_then(|sim| sim.date().ok());
        date.map_or_else(
            || Moment {
                tick,
                ..Moment::default()
            },
            |date| Moment {
                tick,
                year: date.year,
                month: date.month,
                day: date.day,
            },
        )
    }

    /// The event tracer the replay was played with, if it was asked for.
    pub(crate) fn tracer(&self) -> Option<&EventTracer> {
        self.tracer.as_deref()
    }

    /// The actor the replay was played to explain, if it was asked for.
    pub(crate) fn watched(&self) -> Option<&Watched> {
        self.watched.as_ref()
    }

    /// The entries of the balance the replay was played to list, if asked for.
    pub(crate) fn journal(&self) -> Option<&Journal> {
        self.journal.as_ref()
    }

    /// The tick of the state.
    pub(crate) fn tick(&self) -> u64 {
        self.world().tick()
    }

    /// The world hash.
    pub(crate) fn world_hash(&self) -> String {
        hash(self.world().hash())
    }

    /// The date of the state, as the game's calendar prints it.
    pub(crate) fn date(&self) -> Option<String> {
        self.sim()
            .and_then(|sim| sim.date().ok())
            .map(|date| date.to_string())
    }

    /// Reads the state `args` names.
    ///
    /// # Errors
    ///
    /// The file cannot be read (`io.read_failed`), is neither a save nor a
    /// replay or is damaged (`save.invalid` and its kin), belongs to another game
    /// (`save.identity_mismatch`), or the tick is outside what it spans
    /// (`state.tick_out_of_range`).
    pub(crate) fn load(
        game: &dyn Game,
        args: &StateArgs,
        observers: Observers,
    ) -> Result<State, CliError> {
        let limits = Limits::default();
        let head = peek_magic(&args.file)?;
        if &head == MAGIC_SAVE {
            let bytes = read_file(&args.file, limits.max_file_len)?;
            // With an actor the tick names a decision, which a save has none
            // of: that is what to say, not that the save is at another tick.
            let tick = args.tick.filter(|_| observers.actor.is_none());
            return State::from_save(game, &args.file, bytes, tick, &limits);
        }
        if &head != MAGIC_REPLAY {
            return Err(CliError::new(
                codes::SAVE_INVALID,
                format!(
                    "{}: not a ParvaMachina save or replay file (bad magic)",
                    args.file.display()
                ),
            ));
        }
        State::from_replay(game, args, observers)
    }

    fn from_save(
        game: &dyn Game,
        file: &Path,
        bytes: Vec<u8>,
        tick: Option<u64>,
        limits: &Limits,
    ) -> Result<State, CliError> {
        // Looking at a save reads it as it was written: no content is compiled,
        // and a save of other content is no obstacle.
        let registry = game
            .table_registry()
            .map_err(|error| CliError::new(codes::GAME_SETUP, format!("save registry: {error}")))?
            .for_inspection();
        let expect = Expect {
            game_id: Some(game.id().to_owned()),
            ..Expect::default()
        };
        let save = load_save(bytes, &registry, &expect, limits)
            .map_err(|error| save_error(file, error))?;
        let at = save.world.tick();
        if let Some(wanted) = tick
            && wanted != at
        {
            return Err(tick_out_of_range(
                file,
                wanted,
                at,
                at,
                "a save is at the one tick it was written at",
            ));
        }
        Ok(State {
            kind: SourceKind::Save,
            file: file.to_owned(),
            held: Held::World(Box::new(save.world)),
            span: (at, at),
            game_id: save.header.game_id,
            tracer: None,
            watched: None,
            journal: None,
        })
    }

    fn from_replay(
        game: &dyn Game,
        args: &StateArgs,
        observers: Observers,
    ) -> Result<State, CliError> {
        let prepared = prepare(game, &args.file, &args.content, args.ignore_identity)?;
        let (start, end) = (prepared.replay.start_tick, prepared.replay.end_tick);
        let target = match &observers.actor {
            // A decision of tick `t` is taken while playing it, and its orders
            // run at the boundary of the next one.
            Some(_) => {
                if let Some(tick) = args.tick
                    && (tick < start || tick >= end)
                {
                    return Err(tick_out_of_range(
                        &args.file,
                        tick,
                        start,
                        end.saturating_sub(1),
                        "a decision can be explained for a tick the replay plays",
                    ));
                }
                args.tick
                    .map_or(end, |tick| tick.saturating_add(2).min(end))
            }
            None => args.tick.unwrap_or(end),
        };
        if target < start || target > end {
            return Err(tick_out_of_range(
                &args.file,
                target,
                start,
                end,
                "a replay can be played to a tick between its start and its end",
            ));
        }
        check_playable(&args.file, start, target, "name a nearer --tick")?;
        let mut player = Player::new(game, prepared);
        if observers.attribution {
            player.sim.set_attribution(true);
        }
        if observers.causality {
            player
                .sim
                .set_causality(Some(parva_sim::DEFAULT_CAUSALITY_CAPACITY));
        }
        let tracer = observers
            .events
            .map(|watch| Arc::new(EventTracer::new(target.saturating_sub(1), watch)));
        if let Some(tracer) = &tracer {
            player.sim.set_probe(Some(tracer.clone()));
        }
        let mut watched = match &observers.actor {
            Some(spec) => {
                let table = spec.table_in(&player.sim)?;
                let tracer = Arc::new(DecisionTracer::new(table, spec.row, args.tick));
                player.sim.set_causality(Some(ACTOR_LOG_CAPACITY));
                player.sim.set_probe(Some(tracer.clone()));
                // A row that fails is something to explain, not to stop at.
                player.sim.set_strict(false);
                Some(Watched {
                    table,
                    row: spec.row,
                    tick: args.tick,
                    decided: Vec::new(),
                    tracer,
                })
            }
            None => None,
        };
        if let Some(watched) = &mut watched {
            while player.sim.tick() < target {
                player.step()?;
                watched.note(&player.sim);
            }
        }
        let journal = observers
            .journal
            .map(|cell| Journal::play(&mut player, cell, target))
            .transpose()?;
        player.play_to(target)?;
        // The last decision of the actor was asked for and the ring let go of it:
        // play again, to that tick. With a tick given this does not happen again.
        if let Some(tick) = watched
            .as_ref()
            .and_then(|watched| watched.pushed_out(&player.sim))
        {
            let nearer = StateArgs {
                tick: Some(tick),
                ..args.clone()
            };
            let observers = Observers {
                actor: observers.actor.clone(),
                ..Observers::default()
            };
            return State::from_replay(game, &nearer, observers);
        }
        Ok(State {
            kind: SourceKind::Replay,
            file: args.file.clone(),
            held: Held::Sim(Box::new(player.sim)),
            span: (start, end),
            game_id: game.id().to_owned(),
            tracer,
            watched,
            journal,
        })
    }

    /// A description for the output.
    pub(crate) fn info(&self) -> StateInfo {
        StateInfo {
            file: path_text(&self.file),
            kind: self.kind.name().to_owned(),
            game_id: self.game_id.clone(),
            tick: self.tick(),
            start_tick: self.span.0,
            end_tick: self.span.1,
            date: self.date(),
            hash: self.world_hash(),
        }
    }
}

/// The error for a tick outside what the file spans.
fn tick_out_of_range(file: &Path, wanted: u64, first: u64, last: u64, why: &str) -> CliError {
    CliError::new(
        codes::STATE_TICK_RANGE,
        format!(
            "{}: tick {wanted} is outside {first}..={last}; {why}",
            file.display()
        ),
    )
    .with_details(serde_json::json!({ "tick": wanted, "first": first, "last": last }))
}

/// Refuses to play more than [`MAX_TICKS`] ticks of a replay: its tick range is
/// read from the file, which may claim any number.
///
/// # Errors
///
/// `state.tick_out_of_range` when `start..target` is longer than that.
pub(crate) fn check_playable(
    file: &Path,
    start: u64,
    target: u64,
    way_out: &str,
) -> Result<(), CliError> {
    let span = target.saturating_sub(start);
    if span <= MAX_TICKS {
        return Ok(());
    }
    Err(tick_out_of_range(
        file,
        target,
        start,
        start.saturating_add(MAX_TICKS),
        &format!("playing {span} ticks is more than the {MAX_TICKS} a command plays; {way_out}"),
    ))
}

/// The error for an option that needs a replay, given a save.
pub(crate) fn needs_replay(state: &State, option: &str) -> CliError {
    CliError::new(
        codes::STATE_NEEDS_REPLAY,
        format!(
            "{}: `{option}` needs a replay to play, and this file is a save",
            state.file.display()
        ),
    )
}

/// The first four bytes of a file, to tell a save from a replay.
fn peek_magic(path: &Path) -> Result<[u8; 4], CliError> {
    use std::io::Read as _;
    let read_error = |error: std::io::Error| {
        CliError::new(codes::IO_READ, format!("{}: {error}", path.display()))
    };
    let mut file = std::fs::File::open(path).map_err(read_error)?;
    let mut head = [0u8; 4];
    let mut filled = 0;
    while filled < head.len() {
        let read = file.read(&mut head[filled..]).map_err(read_error)?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(head)
}

/// Where a state came from and what it is, as the commands print it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct StateInfo {
    /// The file.
    pub file: String,
    /// `save` or `replay`.
    pub kind: String,
    /// The game that wrote the file.
    pub game_id: String,
    /// The tick of the state: the save's tick, or the tick a replay was played to.
    pub tick: u64,
    /// The first tick the file spans (a save's tick).
    pub start_tick: u64,
    /// The last tick the file spans (a save's tick).
    pub end_tick: u64,
    /// The game's date at `tick`; absent for a save, which has no calendar to read it with.
    pub date: Option<String>,
    /// World hash at `tick`.
    pub hash: String,
}
