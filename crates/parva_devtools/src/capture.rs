//! A capture of what only the simulation itself knows: the command log, the causality log and who
//! wrote each cell last.
//!
//! The simulation lives on the host's thread; the client sees published snapshots, which carry the
//! world and nothing else. The logs of the development tools are not state, so they are not in a
//! snapshot. A [`SimCapture`] is a copy of them, taken on request and read by the panels afterwards.
//!
//! Taking one is a read-only look at the running host ([`HostHandle::inspect`](parva_app::HostHandle::inspect)):
//! [`capture_sim`] runs on the simulation's thread between two frames with `&Sim`, copies, and
//! returns. The session does not restart, no command is sent, and the world, its hash, the queue and
//! the logs are as they were. It does take the thread's time while it copies (no tick runs
//! meanwhile), so the window captures when asked, or on a slow interval, never on every frame, and
//! it does not wait for the copy: the capture arrives in a later frame. Verifying the caches
//! hashes the whole world from scratch, so it is done only when the request asks for it.

use std::collections::BTreeMap;

use parva_sim::{
    AiOrder, AiRecord, CacheMismatch, CausalityLog, CommandDecision, CommandOutcome, CommandRecord,
    CommandSource, Decision, DecisionOutcome, DecisionRecord, Denial, RawRef, RowId, Shuffle, Sim,
    SystemKey, Writer,
};

use crate::names::{NameSource, event_kind_label, issuer_label};
use crate::panel::CellRef;

/// What to copy out of the simulation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureRequest {
    /// How many of the newest command-log entries to copy.
    pub commands: usize,
    /// How many of the newest causality records to copy.
    pub decisions: usize,
    /// The table whose cells' last writers to list, if any.
    pub writers_of: Option<String>,
    /// The most writer rows to list (the newest writes first).
    pub writers: usize,
    /// A cell whose last writer to ask for by name, whether or not it makes the list.
    pub cell: Option<CellRef>,
    /// Whether to check every cache against its recomputation. That hashes the whole world from
    /// scratch, so its cost grows with the world: ask for it on demand, not on a refresh.
    pub verify_caches: bool,
}

impl Default for CaptureRequest {
    fn default() -> Self {
        CaptureRequest {
            commands: 200,
            decisions: 200,
            writers_of: None,
            writers: 500,
            cell: None,
            verify_caches: false,
        }
    }
}

/// The most cells a capture looks at when it lists the writers of a table. A table larger than this
/// is read in slot order and the rest is reported as not scanned ([`SimCapture::writers_scanned_all`]).
pub const MAX_SCANNED_CELLS: usize = 100_000;

/// One entry of the command log with the lane it ran in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRow {
    /// The record.
    pub record: CommandRecord,
    /// The lane.
    pub source: CommandSource,
}

/// The systems of a simulation by their keys, which is how the command log names
/// the one that asked for an internal command: registration index and name.
pub type SystemNames = BTreeMap<SystemKey, (u32, &'static str)>;

/// One cell and who wrote it last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriterRow {
    /// Row slot.
    pub row: u32,
    /// Column name.
    pub column: String,
    /// The tick of the write.
    pub tick: u64,
    /// The writer.
    pub writer: Writer,
}

/// The answer about the one cell a request named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellWriter {
    /// The cell that was asked about.
    pub cell: CellRef,
    /// The tick of the last write and the writer; `None` when the simulation has none recorded.
    pub last: Option<(u64, Writer)>,
}

/// What a verification of every cache found, and when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheCheck {
    /// The tick the simulation was at.
    pub tick: u64,
    /// `Ok` when every cache agreed with its recomputation.
    pub result: Result<(), CacheMismatch>,
}

/// How the causality log stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CausalityStats {
    /// The ring's size.
    pub capacity: usize,
    /// Records held.
    pub len: usize,
    /// Records pushed out of the ring.
    pub dropped: u64,
}

/// How write attribution stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttributionStats {
    /// Whether it is on.
    pub enabled: bool,
    /// The tick it started (or restarted after a rewind) at.
    pub since: u64,
    /// Cells with a recorded writer.
    pub recorded: usize,
    /// Whether the bound on recorded cells was reached.
    pub truncated: bool,
}

/// A copy of what the development tools of the simulation recorded.
#[derive(Clone, Debug)]
pub struct SimCapture {
    /// The tick the simulation was at.
    pub tick: u64,
    /// The world hash then.
    pub hash: u64,
    /// Whether the simulation was halted.
    pub halted: bool,
    /// Commands waiting for their tick boundary.
    pub pending_commands: usize,
    /// Entries in the whole command log.
    pub commands_total: usize,
    /// The newest entries of the command log, oldest first.
    pub commands: Vec<CommandRow>,
    /// The simulation's systems, to name those the log refers to.
    pub systems: SystemNames,
    /// The causality log's state, `None` when it is off.
    pub causality: Option<CausalityStats>,
    /// The newest causality records, oldest first (empty when the log is off).
    pub decisions: Vec<DecisionRecord>,
    /// Write attribution.
    pub attribution: AttributionStats,
    /// The table [`SimCapture::writers`] lists, if one was asked for.
    pub writers_table: Option<String>,
    /// Cells of that table with a recorded writer, newest write first.
    pub writers: Vec<WriterRow>,
    /// Whether every cell of the table was looked at ([`MAX_SCANNED_CELLS`]).
    pub writers_scanned_all: bool,
    /// Whether every writer found is in [`SimCapture::writers`]; `false` when the list was cut at
    /// [`CaptureRequest::writers`], so that a written cell can be missing from it.
    pub writers_listed_all: bool,
    /// The writer of the cell [`CaptureRequest::cell`] named.
    pub cell_writer: Option<CellWriter>,
    /// The order shuffling in force.
    pub shuffle: Option<Shuffle>,
    /// The interval of cache verification, `0` when off.
    pub cache_verification_every: u64,
    /// What a verification of every cache found; `None` when the request did not ask for one.
    /// The window keeps the last one on show through the refreshes that do not ask, so its
    /// [`CacheCheck::tick`] can be older than [`SimCapture::tick`].
    pub cache_check: Option<CacheCheck>,
}

/// Copies what `request` asks for out of `sim`. Reads only.
pub fn capture_sim(sim: &Sim, request: &CaptureRequest) -> SimCapture {
    let log = sim.command_log();
    let skip = log.len().saturating_sub(request.commands);
    let commands: Vec<CommandRow> = log
        .sourced()
        .skip(skip)
        .map(|(record, source)| CommandRow {
            record: record.clone(),
            source,
        })
        .collect();

    let (causality, decisions) = match sim.causality() {
        Some(log) => {
            let skip = log.len().saturating_sub(request.decisions);
            (
                Some(CausalityStats {
                    capacity: log.capacity(),
                    len: log.len(),
                    dropped: log.dropped(),
                }),
                log.iter().skip(skip).cloned().collect(),
            )
        }
        None => (None, Vec::new()),
    };

    let listed = match &request.writers_of {
        Some(table) => writers_of(sim, table, request.writers),
        None => Listed {
            rows: Vec::new(),
            scanned_all: true,
            listed_all: true,
        },
    };
    let cell_writer = request.cell.as_ref().map(|cell| CellWriter {
        cell: cell.clone(),
        last: sim.last_writer(&cell.table, cell.row, &cell.column),
    });

    SimCapture {
        tick: sim.tick(),
        hash: sim.world().hash(),
        halted: sim.is_halted(),
        pending_commands: sim.pending_commands(),
        commands_total: log.len(),
        commands,
        systems: sim
            .systems()
            .iter()
            .map(|system| (system.key(), (system.id(), system.name())))
            .collect(),
        causality,
        decisions,
        attribution: AttributionStats {
            enabled: sim.attribution_enabled(),
            since: sim.attribution_since(),
            recorded: sim.attributed_cells(),
            truncated: sim.attribution_truncated(),
        },
        writers_table: request.writers_of.clone(),
        writers: listed.rows,
        writers_scanned_all: listed.scanned_all,
        writers_listed_all: listed.listed_all,
        cell_writer,
        shuffle: sim.shuffle(),
        cache_verification_every: sim.cache_verification(),
        cache_check: request.verify_caches.then(|| CacheCheck {
            tick: sim.tick(),
            result: sim.verify_caches(),
        }),
    }
}

/// Which actor's decisions to copy out ([`capture_ai`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiRequest {
    /// The table of the actor.
    pub table: String,
    /// The slot of its row.
    pub row: u32,
    /// The most records to copy, the newest ones.
    pub records: usize,
}

/// What became of one order of a decision, at the boundary after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OrderOutcome {
    /// It validated and applied.
    Applied,
    /// It was refused, and why.
    Refused(Denial),
    /// The simulation has not reached that boundary yet.
    Pending,
    /// The log no longer holds its command.
    Unknown,
}

/// One recorded decision of an actor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiRow {
    /// The record.
    pub record: AiRecord,
    /// What became of each of its orders, in the order they were asked for.
    pub orders: Vec<OrderOutcome>,
}

/// A copy of the recorded decisions of one actor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiCapture {
    /// The tick the simulation was at.
    pub tick: u64,
    /// Whether the causality log is on; without it there are no records.
    pub causality: bool,
    /// The actor's decisions, newest first.
    pub rows: Vec<AiRow>,
    /// Records the ring of the row systems pushed out.
    pub dropped: u64,
}

/// Copies the recorded decisions of the actor `request` names out of `sim`, with what became of
/// their orders. Reads only.
pub fn capture_ai(sim: &Sim, request: &AiRequest) -> AiCapture {
    let Some(log) = sim.causality() else {
        return AiCapture {
            tick: sim.tick(),
            causality: false,
            rows: Vec::new(),
            dropped: 0,
        };
    };
    AiCapture {
        tick: sim.tick(),
        causality: true,
        rows: ai_rows(sim.tick(), log, request),
        dropped: log.ai_dropped(),
    }
}

/// The records of the actor with their order outcomes, newest first. An order of the tick `t`
/// runs at the boundary of `t + 1`, in the lane of the system that asked for it.
fn ai_rows(now: u64, log: &CausalityLog, request: &AiRequest) -> Vec<AiRow> {
    let of_actor = |record: &AiRecord| {
        record.decision.table == request.table
            && RawRef::from_raw(record.decision.actor).index() == request.row
    };
    let total = log.ai_decisions().filter(|record| of_actor(record)).count();
    let skip = total.saturating_sub(request.records);
    let wanted: BTreeMap<u64, &AiRecord> = log
        .ai_decisions()
        .filter(|record| of_actor(record))
        .skip(skip)
        .map(|record| (record.id, record))
        .collect();

    // The commands of the boundaries the orders ran at, by system.
    let mut commands: BTreeMap<(u64, SystemKey), Vec<&CommandDecision>> = BTreeMap::new();
    for record in wanted.values() {
        commands.insert(
            (record.tick.saturating_add(1), record.decision.system),
            Vec::new(),
        );
    }
    for logged in log.iter() {
        if let Decision::Command(command) = &logged.decision
            && let CommandSource::Internal { system } = command.source
            && let Some(listed) = commands.get_mut(&(logged.tick, system))
        {
            listed.push(command);
        }
    }

    // The commands of one system run in row order, so identical ones asked for by earlier rows
    // come first: count them while the records go by.
    let mut rows = Vec::with_capacity(wanted.len());
    let mut asked: BTreeMap<SystemKey, Vec<&AiOrder>> = BTreeMap::new();
    let mut tick = None;
    for record in log.ai_decisions() {
        if tick != Some(record.tick) {
            tick = Some(record.tick);
            asked.clear();
        }
        let earlier = asked.entry(record.decision.system).or_default();
        if !wanted.contains_key(&record.id) {
            earlier.extend(record.decision.orders.iter());
            continue;
        }
        let boundary = record.tick.saturating_add(1);
        let listed = commands.get(&(boundary, record.decision.system));
        let orders = record
            .decision
            .orders
            .iter()
            .map(|order| {
                let skip = earlier.iter().filter(|other| **other == order).count();
                earlier.push(order);
                let found = listed.and_then(|listed| {
                    listed
                        .iter()
                        .filter(|command| {
                            command.issuer == order.issuer
                                && command.kind == order.kind
                                && command.payload == order.payload
                        })
                        .nth(skip)
                });
                match found.map(|command| &command.outcome) {
                    Some(DecisionOutcome::Applied) => OrderOutcome::Applied,
                    Some(DecisionOutcome::Rejected(denial)) => {
                        OrderOutcome::Refused(denial.clone())
                    }
                    None if now <= boundary => OrderOutcome::Pending,
                    None => OrderOutcome::Unknown,
                }
            })
            .collect();
        rows.push(AiRow {
            record: record.clone(),
            orders,
        });
    }
    rows.reverse();
    rows
}

/// What a scan of a table's writers found.
struct Listed {
    rows: Vec<WriterRow>,
    scanned_all: bool,
    listed_all: bool,
}

/// The cells of `table` that have a recorded writer, newest write first, at most `limit`.
fn writers_of(sim: &Sim, table: &str, limit: usize) -> Listed {
    let Some(any) = sim.world().any_table(table) else {
        return Listed {
            rows: Vec::new(),
            scanned_all: true,
            listed_all: true,
        };
    };
    let meta = any.meta();
    let columns: Vec<&'static str> = std::iter::once("$generations")
        .chain(std::iter::once("$links"))
        .chain(meta.canonical_columns().map(|column| column.name))
        .collect();
    let slots = any.live_slot_list();
    let mut rows = Vec::new();
    let mut scanned = 0usize;
    let mut all = true;
    'scan: for (slot, _) in slots {
        for column in &columns {
            if scanned >= MAX_SCANNED_CELLS {
                all = false;
                break 'scan;
            }
            scanned += 1;
            if let Some((tick, writer)) = sim.last_writer(table, slot, column) {
                rows.push(WriterRow {
                    row: slot,
                    column: (*column).to_owned(),
                    tick,
                    writer,
                });
            }
        }
    }
    rows.sort_by(|a, b| {
        b.tick
            .cmp(&a.tick)
            .then(a.row.cmp(&b.row))
            .then_with(|| a.column.cmp(&b.column))
    });
    let listed_all = rows.len() <= limit;
    rows.truncate(limit);
    Listed {
        rows,
        scanned_all: all,
        listed_all,
    }
}

/// A command-log lane as text. `systems` finds the system that asked for an
/// internal command ([`SimCapture::systems`]); a name the game gives it wins over
/// the registered one.
pub fn source_label(
    names: &dyn NameSource,
    systems: &SystemNames,
    source: CommandSource,
) -> String {
    match source {
        CommandSource::External => "external".to_owned(),
        CommandSource::Internal { system } => match systems.get(&system) {
            Some((index, registered)) => format!(
                "internal ({})",
                names
                    .system_name(*index)
                    .unwrap_or_else(|| (*registered).to_owned())
            ),
            None => format!("internal (system key {:#010x})", system.0),
        },
        CommandSource::Engine => "engine".to_owned(),
        // `CommandSource` is non-exhaustive: a lane added later shows by its debug name.
        other => format!("{other:?}"),
    }
}

/// The outcome of a command-log entry as text.
pub fn outcome_label(outcome: &CommandOutcome) -> String {
    match outcome {
        CommandOutcome::Applied => "applied".to_owned(),
        CommandOutcome::Rejected { key } => format!("refused: {key}"),
    }
}

/// What wrote a cell, as text. `systems` as in [`source_label`].
pub fn writer_label(names: &dyn NameSource, systems: &SystemNames, writer: &Writer) -> String {
    match writer {
        Writer::Command {
            issuer,
            seq,
            kind,
            source,
        } => format!(
            "command `{kind}` by {} #{seq} ({})",
            issuer_label(names, *issuer),
            source_label(names, systems, *source)
        ),
        Writer::Effects { system } => format!("effects of {}", system_label(names, *system)),
        Writer::Exclusive { system } => format!("exclusive {}", system_label(names, *system)),
        Writer::Event {
            kind,
            seq,
            subscriber,
        } => format!(
            "event {} #{seq}, subscriber {subscriber}",
            event_kind_label(names, *kind)
        ),
        Writer::Engine => "engine".to_owned(),
    }
}

fn system_label(names: &dyn NameSource, system: u32) -> String {
    match names.system_name(system) {
        Some(name) => format!("system {name} ({system})"),
        None => format!("system {system}"),
    }
}

/// The first bytes of a payload as hex, with `..` when more follow.
pub fn payload_hex(payload: &[u8], max: usize) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for byte in payload.iter().take(max) {
        let _ = write!(out, "{byte:02x}");
    }
    if payload.len() > max {
        out.push_str("..");
    }
    if out.is_empty() {
        out.push('-');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::NoNames;

    #[test]
    fn payloads_show_a_prefix() {
        assert_eq!(payload_hex(&[], 4), "-");
        assert_eq!(payload_hex(&[1, 0xab], 4), "01ab");
        assert_eq!(payload_hex(&[1, 2, 3, 4, 5], 2), "0102..");
    }

    #[test]
    fn engine_writes_have_no_issuer() {
        let systems = SystemNames::new();
        assert_eq!(writer_label(&NoNames, &systems, &Writer::Engine), "engine");
        assert_eq!(
            writer_label(&NoNames, &systems, &Writer::Exclusive { system: 2 }),
            "exclusive system 2"
        );
    }

    #[test]
    fn lanes_and_outcomes_read_as_words() {
        let system = SystemKey::of("ai");
        let systems = SystemNames::from([(system, (3, "ai"))]);
        assert_eq!(
            source_label(&NoNames, &systems, CommandSource::External),
            "external"
        );
        assert_eq!(
            source_label(&NoNames, &systems, CommandSource::Internal { system }),
            "internal (ai)"
        );
        // A system the simulation does not have shows its key.
        let gone = CommandSource::Internal {
            system: SystemKey(0x2a),
        };
        assert_eq!(
            source_label(&NoNames, &systems, gone),
            "internal (system key 0x0000002a)"
        );
        assert_eq!(outcome_label(&CommandOutcome::Applied), "applied");
        assert_eq!(
            outcome_label(&CommandOutcome::Rejected {
                key: "deny.poor".to_owned()
            }),
            "refused: deny.poor"
        );
    }
}
