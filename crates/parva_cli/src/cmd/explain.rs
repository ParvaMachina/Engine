//! `explain`: why a value is what it is, and why an event did or did not happen.
//!
//! Seven questions, one per run:
//!
//! - `--expr <EXPR>`: the value of a rule-language expression, with the value
//!   of every sub-expression (the branch of an `if` that was not taken
//!   included). Names the rows the scopes are bound to with `--scope`. Works
//!   on a save or a replay.
//! - `--cell <TABLE:ROW:COLUMN>`: the value of one cell, and what wrote it last
//!   (a command, the effects of a system, an event subscriber) in which tick.
//!   Needs a replay: the replay is played with write attribution on.
//! - `--decisions`: what every command and event subscriber of the last tick
//!   played decided, with the reason a refused command was refused and the
//!   random coordinates of its draws; for a content event also its id, its
//!   trigger with every value and what started it. Needs a replay, played with
//!   the causality log on.
//! - `--why <TABLE:ROW:COLUMN>`: what the value of one cell is made of, as the
//!   game explains it ([`explain_why`]). Works on a save or a replay.
//! - `--postings <TABLE:ROW:COLUMN>`: what came into and left one balance in the
//!   month of the state, with the other side and the reason of every entry
//!   ([`explain_why`]). Needs a replay.
//! - `--event <ID> --scope <TABLE=SLOT>`: what the event's trigger says for that
//!   row, which conditions do not hold, when it was last drawn for and came due,
//!   and what can start it. Needs a replay.
//! - `--actor <[TABLE=]SLOT>`: what the row systems decided for one actor in the
//!   tick of `--tick`: what was chosen and what was not, the score trees, how old
//!   the knowledge they read was and what became of the orders
//!   ([`explain_actor`]). Needs a replay.
//!
//! Explanations are recomputed from the state and the log, never stored; the
//! observers a replay is played with never change its hashes. The conditions of
//! content events are evaluated on the state the engine evaluated them on, in
//! the middle of their tick ([`parva_rules::trace`]).

use clap::{ArgGroup, Args};
use parva_rules::event::EventRuntime;
use parva_rules::{Ctx, ExplainKind, ExplainNode, Firing, Ty, Value, Watch, compile};
use parva_sim::{
    CommandSource, Decision, DecisionOutcome, Denial, DenialValue, EventKind, Sim, Writer,
};
use schemars::JsonSchema;
use serde::Serialize;

use super::cells::{CellOut, WorldData, rule_schema};
use super::explain_actor::{self, ActorOut, ActorSpec};
use super::explain_events::{self, EventStandingOut, FiringExplanationOut};
use super::explain_why::{self, CellSpec, PostingsOut, WhyOut};
use super::query::expression_error;
use super::state::{Observers, State, StateArgs, StateInfo, needs_replay};
use crate::codes;
use crate::game::Game;
use crate::output::{CliError, Done, Render};

/// Arguments of `explain`.
#[derive(Args, Clone, Debug)]
#[command(
    group(ArgGroup::new("target").required(true).multiple(false).args(["expr", "cell", "decisions", "event", "actor", "why", "postings"])),
    group(ArgGroup::new("scoped").multiple(false).args(["expr", "event"]))
)]
pub struct ExplainArgs {
    /// The state to explain.
    #[command(flatten)]
    pub state: StateArgs,
    /// Explain this rule-language expression.
    #[arg(long, value_name = "EXPR")]
    pub expr: Option<String>,
    /// With `--expr`: bind a scope to a row, `NAME=SLOT` (the scope is named
    /// like its table; repeat for more). With `--event`: the one row asked
    /// about, `TABLE=SLOT`.
    #[arg(long = "scope", value_name = "NAME=SLOT", requires = "scoped")]
    pub scopes: Vec<String>,
    /// Explain this cell, `TABLE:ROW:COLUMN`: its value and what wrote it last.
    #[arg(long, value_name = "TABLE:ROW:COLUMN")]
    pub cell: Option<String>,
    /// Explain what the commands and events of the last tick played decided.
    #[arg(long)]
    pub decisions: bool,
    /// Explain why this content event did or did not happen for the row of
    /// `--scope`.
    #[arg(long, value_name = "ID", requires = "scopes")]
    pub event: Option<String>,
    /// Explain what was decided for this actor, a row of the table of a row
    /// system (`SLOT`, or `TABLE=SLOT` when there are several). Here `--tick` is
    /// the tick of the decision, not the tick to play to; without it, the last
    /// tick in which the actor decided.
    #[arg(long, value_name = "[TABLE=]SLOT")]
    pub actor: Option<String>,
    /// Explain what the value of this cell is made of, `TABLE:ROW:COLUMN`, as
    /// the game works it out.
    #[arg(long, value_name = "TABLE:ROW:COLUMN")]
    pub why: Option<String>,
    /// List what came into and left this balance, `TABLE:ROW:COLUMN`, in the
    /// month of the state, with the other side and the reason of each entry.
    #[arg(long, value_name = "TABLE:ROW:COLUMN")]
    pub postings: Option<String>,
}

/// A node of an explanation tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ExplainOut {
    /// What the node stands for: `expr`, `total`, `base`, `contribution`,
    /// `inactive`, `stage`, `condition`, `block`, `not_taken` or `fact`.
    pub kind: String,
    /// Source text of the sub-expression, or a label.
    pub text: String,
    /// The value it evaluated to.
    pub value: String,
    /// Operands, in order.
    pub children: Vec<ExplainOut>,
}

pub(crate) fn kind_name(kind: ExplainKind) -> &'static str {
    match kind {
        ExplainKind::Expr => "expr",
        ExplainKind::Total => "total",
        ExplainKind::Base => "base",
        ExplainKind::Contribution(_) => "contribution",
        ExplainKind::Inactive(_) => "inactive",
        ExplainKind::Stage => "stage",
        ExplainKind::Condition => "condition",
        ExplainKind::Block(_) => "block",
        ExplainKind::NotTaken => "not_taken",
        ExplainKind::Fact => "fact",
    }
}

impl ExplainOut {
    pub(crate) fn of(node: &ExplainNode) -> ExplainOut {
        ExplainOut {
            kind: kind_name(node.kind).to_owned(),
            text: node.text.split_whitespace().collect::<Vec<_>>().join(" "),
            value: node.value.to_string(),
            children: node.children.iter().map(ExplainOut::of).collect(),
        }
    }

    pub(crate) fn render(&self, depth: usize, out: &mut String) {
        out.push_str(&"  ".repeat(depth));
        out.push_str(&format!("{} = {}\n", self.text, self.value));
        for child in &self.children {
            child.render(depth + 1, out);
        }
    }
}

/// What wrote a cell last.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct WriterOut {
    /// The tick it wrote in.
    pub tick: u64,
    /// `command`, `effects`, `exclusive`, `event` or `engine`.
    pub kind: String,
    /// For `command`: who issued it.
    pub issuer: Option<u32>,
    /// For `command`: the issuer's sequence number.
    pub seq: Option<u64>,
    /// For `command`: its kind.
    pub command: Option<String>,
    /// For `effects`, `exclusive` and a command an internal lane derived: the
    /// registration index of the system.
    pub system_id: Option<u32>,
    /// That system's name.
    pub system: Option<String>,
    /// For `event`: the event's kind.
    pub event_kind: Option<u32>,
    /// For `event`: the event's sequence number.
    pub event_seq: Option<u64>,
    /// For `event`: the position of the subscriber among those of the kind.
    pub subscriber: Option<u32>,
}

pub(super) fn writer_out(sim: &Sim, tick: u64, writer: &Writer) -> WriterOut {
    let mut out = WriterOut {
        tick,
        kind: String::new(),
        issuer: None,
        seq: None,
        command: None,
        system_id: None,
        system: None,
        event_kind: None,
        event_seq: None,
        subscriber: None,
    };
    let name_of = |id: u32| sim.systems().get(id).map(|system| system.name().to_owned());
    match writer {
        Writer::Command {
            issuer,
            seq,
            kind,
            source,
        } => {
            out.kind = "command".to_owned();
            out.issuer = Some(issuer.0);
            out.seq = Some(*seq);
            out.command = Some((*kind).to_owned());
            if let CommandSource::Internal { system } = source
                && let Some(system) = sim.systems().by_key(*system)
            {
                out.system_id = Some(system.id());
                out.system = Some(system.name().to_owned());
            }
        }
        Writer::Effects { system } => {
            out.kind = "effects".to_owned();
            out.system_id = Some(*system);
            out.system = name_of(*system);
        }
        Writer::Exclusive { system } => {
            out.kind = "exclusive".to_owned();
            out.system_id = Some(*system);
            out.system = name_of(*system);
        }
        Writer::Event {
            kind,
            seq,
            subscriber,
        } => {
            out.kind = "event".to_owned();
            out.event_kind = Some(kind.0);
            out.event_seq = Some(*seq);
            out.subscriber = Some(*subscriber);
        }
        Writer::Engine => out.kind = "engine".to_owned(),
    }
    out
}

/// A parameter of a denial.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct DenialParam {
    /// The parameter.
    pub name: String,
    /// Its value, as text.
    pub value: String,
}

/// Why a command was refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct DenialOut {
    /// Localisation key of the reason.
    pub key: String,
    /// The parameters of its message.
    pub params: Vec<DenialParam>,
    /// Sub-reasons.
    pub causes: Vec<DenialOut>,
}

impl DenialOut {
    pub(super) fn of(denial: &Denial) -> DenialOut {
        DenialOut {
            key: denial.key.clone(),
            params: denial
                .params
                .iter()
                .map(|(name, value)| DenialParam {
                    name: name.clone(),
                    value: match value {
                        DenialValue::Int(value) => value.to_string(),
                        DenialValue::Fx(value) => value.to_string(),
                        DenialValue::Id(raw) => super::cells::id_text(*raw),
                        DenialValue::Text(text) => text.clone(),
                    },
                })
                .collect(),
            causes: denial.causes.iter().map(DenialOut::of).collect(),
        }
    }
}

/// The random coordinates of a decision's draws: with the world seed and the
/// tick, `RngCoord::rng(seed, tick, entity, purpose)` is the stream of each.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RngOut {
    /// The stream coordinate.
    pub stream: u32,
    /// What keeps two commands or subscribers of one tick apart (`0x` and 16
    /// hex digits: it fills 64 bits, which a JSON number cannot hold exactly everywhere).
    pub salt: String,
    /// Streams the decision took.
    pub calls: u32,
}

/// An event row a subscriber added to the history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct FiringOut {
    /// The event definition, as its content index.
    pub def: u32,
    /// Its content id; absent when the content has no such event.
    pub event: Option<String>,
    /// The row it fired for (`index:generation`).
    pub scope: String,
    /// The option chosen; `4294967295` for none.
    pub option: u32,
}

/// One decision of the tick.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionOut {
    /// A command at its boundary.
    Command {
        /// Order of the record since the log was switched on.
        id: u64,
        /// The tick it was decided in.
        tick: u64,
        /// Who issued it.
        issuer: u32,
        /// The issuer's sequence number.
        seq: u64,
        /// The command's kind.
        command: String,
        /// `external`, `internal` or `engine`.
        lane: String,
        /// `applied` or `rejected`.
        outcome: String,
        /// Why it was refused.
        denial: Option<DenialOut>,
        /// Where its draws come from.
        rng: RngOut,
    },
    /// An event subscriber.
    Event {
        /// Order of the record since the log was switched on.
        id: u64,
        /// The tick it was decided in.
        tick: u64,
        /// The event's kind.
        event_kind: u32,
        /// The event's sequence number.
        event_seq: u64,
        /// The tick the event was due at.
        due: u64,
        /// Position of the subscriber among those of the kind.
        subscriber: u32,
        /// The subscriber's name.
        handler: String,
        /// The rows it added to the event history.
        fired: Vec<FiringOut>,
        /// Where its draws come from.
        rng: RngOut,
        /// For the subscriber that fires content events: why this one fired or
        /// did not.
        content_event: Option<Box<FiringExplanationOut>>,
    },
}

/// The answer of one `explain` run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum Explanation {
    /// The value of an expression.
    Expr {
        /// The expression, as given.
        source: String,
        /// Its type: `number`, `bool` or `row of <table>`.
        value_type: String,
        /// Its value.
        value: String,
        /// The columns it reads, `table.column`.
        reads: Vec<String>,
        /// The value of every sub-expression.
        tree: ExplainOut,
    },
    /// The value of a cell and its last writer.
    Cell {
        /// The table.
        table: String,
        /// Slot of the row.
        row: u32,
        /// Generation of the slot.
        generation: u32,
        /// The column.
        column: String,
        /// The cell's value.
        value: CellOut,
        /// What wrote it last; absent when nothing did since `attribution_since`.
        writer: Option<WriterOut>,
        /// The tick attribution started at: a cell without a writer was not written since.
        attribution_since: u64,
        /// Whether attribution reached its bound, so a cell written since may lack a writer.
        attribution_truncated: bool,
    },
    /// The decisions of one tick.
    Decisions {
        /// The tick whose decisions these are.
        decided_tick: u64,
        /// Records the ring pushed out before them.
        dropped: u64,
        /// The decisions, in the order they were made.
        decisions: Vec<DecisionOut>,
    },
    /// Why a content event did or did not happen for one row.
    Event(Box<EventStandingOut>),
    /// What was decided for one actor in one tick.
    Actor(Box<ActorOut>),
    /// What the value of a cell is made of.
    Why(Box<WhyOut>),
    /// The entries of a balance in one month.
    Postings(Box<PostingsOut>),
}

/// Result of `explain`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ExplainResult {
    /// What was explained.
    pub state: StateInfo,
    /// The explanation.
    pub explanation: Explanation,
}

impl Render for ExplainResult {
    fn text(&self) -> String {
        match &self.explanation {
            Explanation::Expr {
                source,
                value_type,
                value,
                tree,
                ..
            } => {
                let mut text = format!(
                    "{source} = {value} ({value_type}) at tick {}\n",
                    self.state.tick
                );
                tree.render(0, &mut text);
                text.trim_end().to_owned()
            }
            Explanation::Cell {
                table,
                row,
                column,
                value,
                writer,
                attribution_since,
                ..
            } => {
                let mut text = format!(
                    "{table}[{row}].{column} = {} at tick {}",
                    value.text(),
                    self.state.tick
                );
                match writer {
                    Some(writer) => text.push_str(&format!(
                        "\nwritten in tick {} by {}{}",
                        writer.tick,
                        writer.kind,
                        writer
                            .system
                            .as_ref()
                            .or(writer.command.as_ref())
                            .map_or(String::new(), |name| format!(" `{name}`"))
                    )),
                    None => text.push_str(&format!(
                        "\nnot written since tick {attribution_since}, where the replay begins"
                    )),
                }
                text
            }
            Explanation::Decisions {
                decided_tick,
                decisions,
                ..
            } => {
                let mut text = format!("{} decision(s) in tick {decided_tick}", decisions.len());
                for decision in decisions {
                    match decision {
                        DecisionOut::Command {
                            command,
                            issuer,
                            seq,
                            outcome,
                            denial,
                            ..
                        } => {
                            text.push_str(&format!(
                                "\ncommand {command} (issuer {issuer}, seq {seq}): {outcome}"
                            ));
                            if let Some(denial) = denial {
                                text.push_str(&format!(" ({})", denial.key));
                            }
                        }
                        DecisionOut::Event {
                            event_kind,
                            event_seq,
                            handler,
                            fired,
                            content_event,
                            ..
                        } => {
                            text.push_str(&format!(
                                "\nevent {event_kind} #{event_seq} handled by {handler}, {} row(s) fired",
                                fired.len()
                            ));
                            if let Some(explanation) = content_event {
                                text.push('\n');
                                explanation.render(1, &mut text);
                                text.truncate(text.trim_end().len());
                            }
                        }
                    }
                }
                text
            }
            Explanation::Actor(actor) => actor.text(),
            Explanation::Why(why) => why.text(self.state.tick),
            Explanation::Postings(postings) => postings.text(self.state.tick),
            Explanation::Event(standing) => {
                let mut text = String::new();
                standing.render(&mut text);
                text.trim_end().to_owned()
            }
        }
    }
}

/// Runs `explain`.
pub fn run(game: &dyn Game, args: &ExplainArgs) -> Done<ExplainResult> {
    match execute(game, args) {
        Ok(result) => Done::ok(result),
        Err(error) => Done::failed(error),
    }
}

fn execute(game: &dyn Game, args: &ExplainArgs) -> Result<ExplainResult, CliError> {
    let watched = args
        .event
        .as_ref()
        .map(|event| watched_row(event, &args.scopes))
        .transpose()?;
    let actor = args.actor.as_deref().map(ActorSpec::parse).transpose()?;
    let asks_actor = actor.is_some();
    let why = args
        .why
        .as_deref()
        .map(|cell| CellSpec::parse("--why", cell))
        .transpose()?;
    let journal = args
        .postings
        .as_deref()
        .map(|cell| CellSpec::parse("--postings", cell))
        .transpose()?;
    let observers = Observers {
        actor,
        journal,
        attribution: args.cell.is_some(),
        causality: args.decisions,
        events: (args.decisions || watched.is_some())
            .then(|| watched.as_ref().map(|(watch, _)| watch.clone())),
    };
    let state = State::load(game, &args.state, observers)?;
    let explanation = if let Some(cell) = &why {
        explain_why::why(game, &args.state, &state, cell)?
    } else if args.postings.is_some() {
        explain_why::postings(&state)?
    } else {
        match (&args.expr, &args.cell, &watched) {
            _ if asks_actor => Explanation::Actor(Box::new(explain_actor::explain(&state)?)),
            (Some(source), _, _) => explain_expression(&state, source, &args.scopes)?,
            (None, Some(cell), _) => explain_cell(&state, cell)?,
            (None, None, Some((watch, table))) => explain_event(&state, watch, table)?,
            (None, None, None) => explain_decisions(&state)?,
        }
    };
    Ok(ExplainResult {
        state: state.info(),
        explanation,
    })
}

/// The event and row `--event` and `--scope` name, with the table of `--scope`.
fn watched_row(event: &str, scopes: &[String]) -> Result<(Watch, String), CliError> {
    let usage = |message: String| CliError::new(codes::USAGE_INVALID, message);
    let [scope] = scopes else {
        return Err(usage("--event takes exactly one --scope".to_owned()));
    };
    let malformed = || usage(format!("--scope `{scope}` is not NAME=SLOT"));
    let (table, slot) = scope.split_once('=').ok_or_else(malformed)?;
    let slot: u32 = slot.trim().parse().map_err(|_| malformed())?;
    let watch = Watch {
        event: event.to_owned(),
        slot,
    };
    Ok((watch, table.trim().to_owned()))
}

/// The tick whose decisions a replayed state explains: the last one played.
pub(super) fn decided_tick(state: &State, sim: &Sim) -> Result<u64, CliError> {
    let Some(decided_tick) = sim.tick().checked_sub(1) else {
        return Err(CliError::new(
            codes::STATE_TICK_RANGE,
            format!(
                "{}: no tick has been played yet, so nothing was decided",
                state.file.display()
            ),
        ));
    };
    if state.span.0 > decided_tick {
        return Err(CliError::new(
            codes::STATE_TICK_RANGE,
            format!(
                "{}: the state is at the start of the replay (tick {}); play it at least one tick with --tick",
                state.file.display(),
                state.span.0
            ),
        ));
    }
    Ok(decided_tick)
}

fn explain_event(state: &State, watch: &Watch, table: &str) -> Result<Explanation, CliError> {
    let Some(sim) = state.sim() else {
        return Err(needs_replay(state, "--event"));
    };
    let decided_tick = decided_tick(state, sim)?;
    let runtime = sim.world().resource::<EventRuntime>();
    let def = explain_events::definition(runtime, &watch.event)?;
    if def.table() != table {
        return Err(CliError::new(
            codes::QUERY_REJECTED,
            format!(
                "--scope `{table}={}`: event `{}` is scoped to the rows of `{}`",
                watch.slot,
                watch.event,
                def.table()
            ),
        ));
    }
    let (Some(runtime), Some(tracer)) = (runtime, state.tracer()) else {
        return Err(CliError::new(
            codes::INTERNAL,
            "the event tracer was not installed".to_owned(),
        ));
    };
    let standing = explain_events::standing(
        runtime.set(),
        def,
        watch.slot,
        decided_tick,
        &tracer.traced(),
    )?;
    Ok(Explanation::Event(Box::new(standing)))
}

fn explain_expression(
    state: &State,
    source: &str,
    scopes: &[String],
) -> Result<Explanation, CliError> {
    let world = state.world();
    let schema = rule_schema(world, None)?;
    let program =
        compile(source, &schema).map_err(|error| expression_error("--expr", source, &error))?;

    let mut bound: Vec<Option<u32>> = vec![None; schema.scope_count()];
    for scope in scopes {
        let usage = || {
            CliError::new(
                codes::USAGE_INVALID,
                format!("--scope `{scope}` is not NAME=SLOT"),
            )
        };
        let (name, slot) = scope.split_once('=').ok_or_else(usage)?;
        let slot: u32 = slot.trim().parse().map_err(|_| usage())?;
        let index = schema.scope_index(name.trim()).ok_or_else(|| {
            CliError::new(
                codes::QUERY_EXPRESSION,
                format!(
                    "--scope `{name}`: no such scope; the scopes are {}",
                    schema.scope_names().collect::<Vec<_>>().join(", ")
                ),
            )
        })?;
        let table = schema
            .scope_table(index)
            .and_then(|table| schema.table(table))
            .map(|meta| meta.name)
            .unwrap_or_default();
        let live = world
            .any_table(table)
            .and_then(|table| table.slot_info(slot))
            .is_some_and(|(_, live)| live);
        if !live {
            return Err(CliError::new(
                codes::QUERY_REJECTED,
                format!("--scope `{scope}`: row {slot} of `{table}` is not a live row"),
            ));
        }
        bound[index] = Some(slot);
    }

    let data = WorldData::new(world, state.moment());
    let ctx = Ctx::new(&data, &bound);
    let value: Value = program.eval(&ctx);
    let tree = ExplainOut::of(&program.explain(&ctx));
    Ok(Explanation::Expr {
        source: source.to_owned(),
        value_type: type_name(&schema, program.ty()),
        value: value.to_string(),
        reads: program.read_names(),
        tree,
    })
}

fn type_name(schema: &parva_rules::Schema, ty: Ty) -> String {
    match ty {
        Ty::Fx => "number".to_owned(),
        Ty::Bool => "bool".to_owned(),
        Ty::Row(table) => format!(
            "row of {}",
            schema.table(table).map_or("?", |meta| meta.name)
        ),
    }
}

fn explain_cell(state: &State, cell: &str) -> Result<Explanation, CliError> {
    let Some(sim) = state.sim() else {
        return Err(needs_replay(state, "--cell"));
    };
    let spec = CellSpec::parse("--cell", cell)?;
    let found = explain_why::find_cell(state.world(), &spec)?;
    let writer = sim
        .last_writer(&spec.table, spec.row, found.column)
        .map(|(tick, writer)| writer_out(sim, tick, &writer));
    Ok(Explanation::Cell {
        table: spec.table,
        row: spec.row,
        generation: found.generation,
        column: spec.column,
        value: found.value,
        writer,
        attribution_since: sim.attribution_since(),
        attribution_truncated: sim.attribution_truncated(),
    })
}

fn explain_decisions(state: &State) -> Result<Explanation, CliError> {
    let Some(sim) = state.sim() else {
        return Err(needs_replay(state, "--decisions"));
    };
    let Some(log) = sim.causality() else {
        return Err(CliError::new(
            codes::INTERNAL,
            "the causality log was not switched on".to_owned(),
        ));
    };
    let decided_tick = decided_tick(state, sim)?;
    let set = sim
        .world()
        .resource::<EventRuntime>()
        .map(EventRuntime::set);
    let firings: Vec<Firing> = state
        .tracer()
        .map(|tracer| tracer.traced().firings)
        .unwrap_or_default();
    let decisions = log
        .at_tick(decided_tick)
        .map(|record| match &record.decision {
            Decision::Command(command) => {
                let (outcome, denial) = match &command.outcome {
                    DecisionOutcome::Applied => ("applied", None),
                    DecisionOutcome::Rejected(denial) => ("rejected", Some(DenialOut::of(denial))),
                };
                DecisionOut::Command {
                    id: record.id,
                    tick: record.tick,
                    issuer: command.issuer.0,
                    seq: command.seq,
                    command: command.kind.clone(),
                    lane: match command.source {
                        CommandSource::External => "external",
                        CommandSource::Internal { .. } => "internal",
                        _ => "engine",
                    }
                    .to_owned(),
                    outcome: outcome.to_owned(),
                    denial,
                    rng: RngOut {
                        stream: command.rng.stream,
                        salt: super::hash(command.rng.salt),
                        calls: command.rng_calls,
                    },
                }
            }
            Decision::Event(event) => DecisionOut::Event {
                id: record.id,
                tick: record.tick,
                event_kind: event.kind.0,
                event_seq: event.event_seq,
                due: event.due,
                subscriber: event.subscriber,
                handler: event.handler.to_owned(),
                fired: event
                    .fired
                    .iter()
                    .map(|firing| FiringOut {
                        def: firing.def,
                        event: set
                            .and_then(|set| set.get(firing.def))
                            .map(|def| def.id().to_owned()),
                        scope: super::cells::id_text(firing.scope),
                        option: firing.option,
                    })
                    .collect(),
                rng: RngOut {
                    stream: event.rng.stream,
                    salt: super::hash(event.rng.salt),
                    calls: event.rng_calls,
                },
                content_event: firings
                    .iter()
                    .find(|firing| {
                        event.kind == EventKind::FIRE && firing.event_seq == event.event_seq
                    })
                    .map(|firing| Box::new(FiringExplanationOut::of(firing))),
            },
        })
        .collect();
    Ok(Explanation::Decisions {
        decided_tick,
        dropped: log.dropped(),
        decisions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_denial_keeps_its_parameters_and_its_causes() {
        let denial = Denial::new("war.refused")
            .with_param("target", DenialValue::Id((7u64 << 32) | 3))
            .with_param("cost", DenialValue::Fx(parva_sim::Fx::from_ratio(5, 2)))
            .with_param("turns", DenialValue::Int(-4))
            .with_param("who", DenialValue::Text("north".to_owned()))
            .with_cause(Denial::new("war.truce"));
        let out = DenialOut::of(&denial);
        assert_eq!(out.key, "war.refused");
        let values: Vec<(&str, &str)> = out
            .params
            .iter()
            .map(|param| (param.name.as_str(), param.value.as_str()))
            .collect();
        assert_eq!(
            values,
            [
                ("target", "3:7"),
                ("cost", "2.5"),
                ("turns", "-4"),
                ("who", "north")
            ]
        );
        assert_eq!(out.causes.len(), 1);
        assert_eq!(out.causes[0].key, "war.truce");
    }
}
