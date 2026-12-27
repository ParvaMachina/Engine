//! The AI inspector: what one actor wants, remembers and decided, and why.
//!
//! This crate does not link the AI framework. Two kinds of data meet in the panel:
//!
//! - the **recorded decisions** and what became of their orders come from the causality log of the
//!   simulation ([`capture_ai`]), which is engine data;
//! - the **goals, the memory, the names and the score trees** are the game's: it owns an
//!   [`AiSource`] and hands them over as plain data.
//!
//! A score tree is not stored with a decision (ADR-021). [`AiSource::explain`] plays the tick of the
//! decision again, beside the running simulation, and reports whether the replayed decision is the
//! recorded one. The window never waits for it: the source answers through a [`PendingReplay`] the
//! panel looks at once a frame, and a replay nobody wants any more is dropped, which cancels it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use parva_app::HostHandle;
use parva_sim::{AiDecision, AiOutcome, AiRecord, RawRef, RowId, Snapshot, TaggedRow};

use crate::capture::{AiCapture, AiRequest, AiRow, OrderOutcome, capture_ai};
use crate::commands::denial_lines;
use crate::knowledge::{ActorEntry, pick_entry};
use crate::panel::{Panel, PanelCx, ROW_HEIGHT, column_widths, table_row};
use crate::rules::{ExplainTree, one_line};

/// How many of an actor's newest decisions the panel asks for.
pub const DECISIONS_SHOWN: usize = 200;
/// The seconds between two reads of the decision log while the simulation runs.
const REFRESH_SECONDS: f64 = 0.5;

/// One goal of an actor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalRow {
    /// The goal kind.
    pub kind: String,
    /// What it is aimed at, or `-`.
    pub target: String,
    /// How much it matters.
    pub priority: String,
    /// Where the work towards it stands.
    pub stage: String,
    /// The tick it was adopted at.
    pub adopted_at: u64,
    /// The first tick it no longer holds.
    pub expires_at: u64,
}

/// One thing an actor remembers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryRow {
    /// What it is about.
    pub key: String,
    /// The row it is about, or `-`.
    pub subject: String,
    /// What is remembered.
    pub value: String,
    /// The tick it was last written at.
    pub updated_at: u64,
    /// The first tick it is forgotten.
    pub expires_at: u64,
}

/// What an actor holds now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActorState {
    /// Its goals.
    pub goals: Vec<GoalRow>,
    /// What it remembers.
    pub memory: Vec<MemoryRow>,
}

/// One candidate of a replayed turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateView {
    /// The goal kind or the action.
    pub name: String,
    /// The row it is about, or `-`.
    pub target: String,
    /// The weighted score; `None` for an ineligible candidate.
    pub score: Option<String>,
    /// What became of it, in words.
    pub verdict: String,
    /// The weight of its rule in percent; `None` when the rule was not worked out.
    pub weight: Option<u32>,
    /// The numbers the game offered it with.
    pub features: Vec<(String, String)>,
    /// The cells its rules read, each with its age.
    pub reads: Vec<String>,
    /// The condition of its rule, part by part.
    pub condition: Option<ExplainTree>,
    /// The score expression, part by part.
    pub tree: Option<ExplainTree>,
    /// The commands asked for when it was chosen.
    pub orders: Vec<String>,
}

/// One replayed turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnView {
    /// `strategy` or `operation`.
    pub kind: String,
    /// What was used of the budget, in words.
    pub budget: String,
    /// Whether a limit left something out.
    pub truncated: bool,
    /// Every candidate looked at, best first.
    pub candidates: Vec<CandidateView>,
}

/// A decision worked out again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replayed {
    /// The tick of the decision.
    pub tick: u64,
    /// The tick of the kept state the replay started from.
    pub from: u64,
    /// Whether the replayed decision is the recorded one, scores included.
    pub matches_record: bool,
    /// The turns behind it.
    pub turns: Vec<TurnView>,
}

/// The working end of a replay ([`replay_channel`]): where its result goes, and whether anyone
/// still wants it.
#[derive(Debug)]
pub struct ReplayReply {
    sender: Sender<Result<Replayed, String>>,
    cancelled: Arc<AtomicBool>,
}

impl ReplayReply {
    /// Whether the asker dropped its [`PendingReplay`]: the work can stop.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// Hands the result over; it goes nowhere when the replay was cancelled.
    pub fn send(self, result: Result<Replayed, String>) {
        // The asker may have dropped its end; nobody needs the answer then.
        let _ = self.sender.send(result);
    }
}

/// A replay on its way. Dropping it cancels the replay.
#[derive(Debug)]
pub struct PendingReplay {
    answer: Receiver<Result<Replayed, String>>,
    cancelled: Arc<AtomicBool>,
}

impl PendingReplay {
    /// The result once it has arrived, `None` while it is worked out. Never waits. A
    /// [`ReplayReply`] dropped without an answer (the worker died) is an error.
    pub fn poll(&mut self) -> Option<Result<Replayed, String>> {
        match self.answer.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("The replay stopped without a result.".to_owned()))
            }
        }
    }
}

impl Drop for PendingReplay {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// The two ends of one replay: the worker's and the asker's.
pub fn replay_channel() -> (ReplayReply, PendingReplay) {
    let (sender, answer) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    (
        ReplayReply {
            sender,
            cancelled: Arc::clone(&cancelled),
        },
        PendingReplay { answer, cancelled },
    )
}

/// The actors of a game and what they think, as plain data.
pub trait AiSource {
    /// The table the actors are rows of.
    fn table(&self) -> &str;

    /// The actors that can be picked.
    fn actors(&self, snapshot: &Snapshot) -> Vec<ActorEntry>;

    /// The goals and the memory of the actor at slot `row`.
    ///
    /// # Errors
    ///
    /// Why they cannot be read (no such actor, a world without the tables).
    fn state(&self, snapshot: &Snapshot, row: u32) -> Result<ActorState, String>;

    /// What the game calls a row a decision is about.
    fn row_name(&self, snapshot: &Snapshot, row: TaggedRow) -> String;

    /// Starts playing the tick of `record` again, without changing the running simulation, to
    /// explain the actor's turns in it.
    ///
    /// It is called while the window draws, so it returns at once: it neither waits for the
    /// simulation's thread ([`HostHandle::inspect_later`]) nor replays on the caller's (ADR-021).
    /// The explanation, or why there is none (no state kept from before the tick, content that
    /// changed), arrives through the returned [`PendingReplay`].
    fn explain(&mut self, host: &HostHandle, record: &AiRecord) -> PendingReplay;
}

/// What came of a row, as a word.
pub fn outcome_word(outcome: &AiOutcome) -> String {
    match outcome {
        AiOutcome::Acted => "acted".to_owned(),
        AiOutcome::Nothing => "nothing".to_owned(),
        AiOutcome::Failed(failure) => format!("failed: {failure}"),
    }
}

/// The budget a row used, as one line.
pub fn budget_line(decision: &AiDecision) -> String {
    let mut line = format!(
        "{} considered, {} scored, {} nodes, {} routes, {} work",
        decision.considered, decision.scored, decision.nodes, decision.routes, decision.work
    );
    if decision.truncated {
        line.push_str(" (cut off)");
    }
    line
}

/// What became of an order, as a word.
pub fn order_word(outcome: &OrderOutcome) -> String {
    match outcome {
        OrderOutcome::Applied => "applied".to_owned(),
        OrderOutcome::Refused(denial) => format!("refused: {}", denial.key),
        OrderOutcome::Pending => "waiting for its boundary".to_owned(),
        OrderOutcome::Unknown => "unknown (no longer in the log)".to_owned(),
    }
}

/// The records of one actor on their way from the simulation's thread.
struct Pending {
    actor: (u64, u32),
    answer: Receiver<AiCapture>,
}

struct Kept {
    actor: (u64, u32),
    capture: AiCapture,
}

/// The last replay asked for, on its way or back.
struct Explained {
    actor: (u64, u32),
    record: AiRecord,
    state: ReplayState,
}

enum ReplayState {
    Running(PendingReplay),
    Done(Result<Replayed, String>),
}

/// The AI inspector tab.
pub struct AiPanel {
    source: Box<dyn AiSource>,
    actor: Option<u32>,
    selected: Option<u64>,
    pending: Option<Pending>,
    kept: Option<Kept>,
    /// The publication the last read was asked at, and when.
    asked: Option<((u64, u32), u64, f64)>,
    error: Option<String>,
    explained: Option<Explained>,
    /// The published tick of the frame drawn last: a lower one means the game went back.
    drawn_tick: u64,
}

impl AiPanel {
    /// A tab over `source`.
    pub fn new(source: Box<dyn AiSource>) -> AiPanel {
        AiPanel {
            source,
            actor: None,
            selected: None,
            pending: None,
            kept: None,
            asked: None,
            error: None,
            explained: None,
            drawn_tick: 0,
        }
    }

    /// Shows the actor at slot `row`.
    pub fn select_actor(&mut self, row: u32) {
        self.actor = Some(row);
    }

    /// The decisions read last.
    pub fn capture(&self) -> Option<&AiCapture> {
        self.kept.as_ref().map(|kept| &kept.capture)
    }

    /// Picks the decision with record id `id`.
    pub fn select_decision(&mut self, id: u64) {
        self.selected = Some(id);
    }

    /// The replay of the selected decision, once it is back.
    pub fn explained(&self) -> Option<&Result<Replayed, String>> {
        match &self.selected_replay()?.state {
            ReplayState::Done(result) => Some(result),
            ReplayState::Running(_) => None,
        }
    }

    /// Whether the replay of the selected decision is being worked out.
    pub fn replaying(&self) -> bool {
        self.selected_replay()
            .is_some_and(|replay| matches!(replay.state, ReplayState::Running(_)))
    }

    fn selected_replay(&self) -> Option<&Explained> {
        self.explained
            .as_ref()
            .filter(|replay| Some(replay.record.id) == self.selected)
    }

    /// Starts the replay of the selected decision; a replay of another one is cancelled. Nothing
    /// happens while the selected one is already on its way.
    pub fn explain_selected(&mut self, host: &HostHandle) {
        if self.replaying() {
            return;
        }
        let Some(kept) = &self.kept else {
            return;
        };
        let Some(row) = kept
            .capture
            .rows
            .iter()
            .find(|row| Some(row.record.id) == self.selected)
        else {
            return;
        };
        // The one before is dropped, and so cancelled, before the next one starts.
        self.explained = None;
        self.explained = Some(Explained {
            actor: kept.actor,
            record: row.record.clone(),
            state: ReplayState::Running(self.source.explain(host, &row.record)),
        });
    }

    /// Drops the replay when what it explains is not what the panel shows any more, and takes its
    /// result in when it has arrived. Never waits.
    fn follow_replay(&mut self, generation: u64, tick: u64) {
        let went_back = tick < self.drawn_tick;
        self.drawn_tick = tick;
        let Some(replay) = &mut self.explained else {
            return;
        };
        let shown = self.actor.map(|row| (generation, row));
        // The record left the list, or the one with its id is another now.
        let listed = self.kept.as_ref().is_none_or(|kept| {
            kept.capture
                .rows
                .iter()
                .any(|row| row.record == replay.record)
        });
        if went_back
            || !listed
            || shown != Some(replay.actor)
            || self.selected != Some(replay.record.id)
        {
            self.explained = None;
            return;
        }
        if let ReplayState::Running(pending) = &mut replay.state
            && let Some(result) = pending.poll()
        {
            replay.state = ReplayState::Done(result);
        }
    }

    /// Takes in the records that arrived and asks for new ones when there may be some.
    fn read(&mut self, ui: &egui::Ui, cx: &PanelCx<'_>, row: u32) {
        let actor = (cx.generation, row);
        // Another actor's records are of no use, also while the new ones are on their way.
        if self.kept.as_ref().is_some_and(|kept| kept.actor != actor) {
            self.kept = None;
        }
        if let Some(pending) = &self.pending {
            match pending.answer.try_recv() {
                Ok(capture) => {
                    if pending.actor == actor {
                        self.kept = Some(Kept { actor, capture });
                    }
                    self.error = None;
                    self.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.error = Some("The decision log could not be read.".to_owned());
                    self.pending = None;
                }
            }
        }
        let now = ui.input(|input| input.time);
        let sequence = cx.published.sequence;
        let due = match self.asked {
            Some((asked, at, time)) => {
                asked != actor || (at != sequence && now - time >= REFRESH_SECONDS)
            }
            None => true,
        };
        if !due {
            return;
        }
        let request = AiRequest {
            table: self.source.table().to_owned(),
            row,
            records: DECISIONS_SHOWN,
        };
        match cx
            .host
            .inspect_later(move |host| capture_ai(host.sim(), &request))
        {
            Ok(answer) => {
                self.pending = Some(Pending { actor, answer });
                self.asked = Some((actor, sequence, now));
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    fn decisions(&mut self, ui: &mut egui::Ui, cx: &PanelCx<'_>) {
        let Some(kept) = &self.kept else {
            ui.weak("Reading the decision log...");
            return;
        };
        let capture = &kept.capture;
        if !capture.causality {
            ui.weak(
                "The causality log is off (`dev.causality` in the configuration): there are no \
                 recorded decisions.",
            );
            return;
        }
        if capture.rows.is_empty() {
            ui.weak("This actor has no recorded decision yet.");
            return;
        }
        ui.strong(format!(
            "Decisions ({} newest, {} dropped from the log)",
            capture.rows.len(),
            capture.dropped
        ));
        let snapshot = &cx.published.snapshot;
        let widths = column_widths(ui, &[1.0, 1.6, 1.4, 4.0, 4.0]);
        table_row(
            ui,
            &widths,
            &["tick", "system", "outcome", "chosen", "budget"],
            true,
        );
        let mut picked = None;
        egui::ScrollArea::vertical()
            .id_salt("ai_decisions")
            .max_height(140.0)
            .auto_shrink([false, true])
            .show_rows(ui, ROW_HEIGHT, capture.rows.len(), |ui, range| {
                for row in &capture.rows[range] {
                    let decision = &row.record.decision;
                    ui.horizontal(|ui| {
                        let chosen = self.selected == Some(row.record.id);
                        let tick = egui::Button::selectable(chosen, row.record.tick.to_string());
                        if ui.add_sized([widths[0], ROW_HEIGHT], tick).clicked() {
                            picked = Some(row.record.id);
                        }
                        table_row(
                            ui,
                            &widths[1..],
                            &[
                                decision.system_name,
                                &outcome_word(&decision.outcome),
                                &chosen_line(&*self.source, snapshot, decision),
                                &budget_line(decision),
                            ],
                            false,
                        );
                    });
                }
            });
        if let Some(id) = picked {
            self.selected = Some(id);
        }
        refusals(ui, &capture.rows);
    }

    fn selection(&mut self, ui: &mut egui::Ui, cx: &PanelCx<'_>) {
        let Some(kept) = &self.kept else {
            return;
        };
        let Some(row) = kept
            .capture
            .rows
            .iter()
            .find(|row| Some(row.record.id) == self.selected)
        else {
            ui.weak("Pick a decision by its tick to see its orders and replay it.");
            return;
        };
        let decision = &row.record.decision;
        ui.separator();
        ui.strong(format!(
            "tick {}: {} ({})",
            row.record.tick,
            decision.system_name,
            outcome_word(&decision.outcome)
        ));
        ui.label(budget_line(decision));
        for (order, outcome) in decision.orders.iter().zip(&row.orders) {
            ui.label(format!("order `{}`: {}", order.kind, order_word(outcome)));
            if let OrderOutcome::Refused(denial) = outcome {
                for line in denial_lines(denial) {
                    ui.monospace(format!("    {line}"));
                }
            }
        }
        let button = egui::Button::new("Explain (replay the tick)");
        if ui
            .add_enabled(!self.replaying(), button)
            .on_hover_text(
                "Plays the tick again beside the game, from a kept state, and shows every \
                 candidate with its score tree. The running simulation is not touched.",
            )
            .clicked()
        {
            self.explain_selected(cx.host);
        }
        if self.replaying() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Replaying the tick...");
            });
        }
        match self.explained() {
            Some(Ok(replayed)) => show_replay(ui, replayed),
            Some(Err(why)) => {
                ui.colored_label(ui.visuals().error_fg_color, why.clone());
            }
            None => {}
        }
    }
}

fn chosen_line(source: &dyn AiSource, snapshot: &Snapshot, decision: &AiDecision) -> String {
    if decision.chosen.is_empty() {
        return "-".to_owned();
    }
    decision
        .chosen
        .iter()
        .map(|choice| match choice.target {
            Some(target) => format!(
                "{} -> {} ({})",
                choice.name,
                source.row_name(snapshot, target),
                choice.score
            ),
            None => format!("{} ({})", choice.name, choice.score),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The refused orders of the records shown, newest first.
fn refusals(ui: &mut egui::Ui, rows: &[AiRow]) {
    let refused: Vec<(&AiRow, &str, &parva_sim::Denial)> = rows
        .iter()
        .flat_map(|row| {
            row.record
                .decision
                .orders
                .iter()
                .zip(&row.orders)
                .filter_map(move |(order, outcome)| match outcome {
                    OrderOutcome::Refused(denial) => Some((row, order.kind, denial)),
                    _ => None,
                })
        })
        .collect();
    ui.collapsing(format!("Refused orders ({})", refused.len()), |ui| {
        if refused.is_empty() {
            ui.weak("No order of these decisions was refused.");
        }
        egui::ScrollArea::vertical()
            .id_salt("ai_refusals")
            .max_height(120.0)
            .show(ui, |ui| {
                for (row, kind, denial) in &refused {
                    ui.label(format!("tick {}: `{kind}`", row.record.tick));
                    for line in denial_lines(denial) {
                        ui.monospace(format!("    {line}"));
                    }
                }
            });
    });
}

fn show_tree(ui: &mut egui::Ui, tree: &ExplainTree, path: &mut Vec<usize>) {
    let title = format!("{} = {}", one_line(&tree.text), tree.value);
    if tree.children.is_empty() {
        ui.label(title);
        return;
    }
    egui::CollapsingHeader::new(title)
        .id_salt(path.clone())
        .default_open(path.len() < 3)
        .show(ui, |ui| {
            for (index, child) in tree.children.iter().enumerate() {
                path.push(index);
                show_tree(ui, child, path);
                path.pop();
            }
        });
}

fn show_replay(ui: &mut egui::Ui, replayed: &Replayed) {
    ui.label(format!(
        "Replayed tick {} from the state of tick {}.",
        replayed.tick, replayed.from
    ));
    if replayed.matches_record {
        ui.label("The replayed decision is the recorded one, scores included.");
    } else {
        ui.colored_label(
            ui.visuals().error_fg_color,
            "The replayed decision differs from the recorded one: do not trust the trees below.",
        );
    }
    if replayed.turns.is_empty() {
        ui.weak("No turn of the AI framework was taken in this decision.");
    }
    for (turn_index, turn) in replayed.turns.iter().enumerate() {
        ui.strong(format!(
            "{} turn: {}{}",
            turn.kind,
            turn.budget,
            if turn.truncated { " (cut off)" } else { "" }
        ));
        for (rank, candidate) in turn.candidates.iter().enumerate() {
            let title = format!(
                "{}. {} -> {}: {} ({})",
                rank + 1,
                candidate.name,
                candidate.target,
                candidate.score.as_deref().unwrap_or("-"),
                candidate.verdict
            );
            egui::CollapsingHeader::new(title)
                .id_salt(("ai_candidate", turn_index, rank))
                .show(ui, |ui| show_candidate(ui, candidate, &[turn_index, rank]));
        }
    }
}

fn show_candidate(ui: &mut egui::Ui, candidate: &CandidateView, at: &[usize]) {
    if let Some(weight) = candidate.weight {
        ui.label(format!("weight {weight}%"));
    }
    for (name, value) in &candidate.features {
        ui.label(format!("sense.{name} = {value}"));
    }
    for (label, tree) in [
        ("condition", &candidate.condition),
        ("score", &candidate.tree),
    ] {
        if let Some(tree) = tree {
            ui.label(label);
            let mut path = at.to_vec();
            path.push(usize::from(label == "score"));
            show_tree(ui, tree, &mut path);
        }
    }
    for read in &candidate.reads {
        ui.label(format!("read {read}"));
    }
    for order in &candidate.orders {
        ui.label(format!("ordered {order}"));
    }
}

fn show_state(ui: &mut egui::Ui, state: &ActorState) {
    ui.strong(format!("Goals ({})", state.goals.len()));
    if state.goals.is_empty() {
        ui.weak("No goal.");
    } else {
        let widths = column_widths(ui, &[2.0, 3.0, 1.5, 1.5, 1.0, 1.0]);
        table_row(
            ui,
            &widths,
            &["goal", "target", "priority", "stage", "since", "until"],
            true,
        );
        for goal in &state.goals {
            table_row(
                ui,
                &widths,
                &[
                    &goal.kind,
                    &goal.target,
                    &goal.priority,
                    &goal.stage,
                    &goal.adopted_at.to_string(),
                    &goal.expires_at.to_string(),
                ],
                false,
            );
        }
    }
    ui.strong(format!("Memory ({})", state.memory.len()));
    if state.memory.is_empty() {
        ui.weak("Nothing remembered.");
        return;
    }
    let widths = column_widths(ui, &[2.0, 3.0, 1.0, 1.0, 1.0]);
    table_row(
        ui,
        &widths,
        &["about", "subject", "value", "written", "until"],
        true,
    );
    egui::ScrollArea::vertical()
        .id_salt("ai_memory")
        .max_height(100.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for entry in &state.memory {
                table_row(
                    ui,
                    &widths,
                    &[
                        &entry.key,
                        &entry.subject,
                        &entry.value,
                        &entry.updated_at.to_string(),
                        &entry.expires_at.to_string(),
                    ],
                    false,
                );
            }
        });
}

impl Panel for AiPanel {
    fn title(&self) -> &str {
        "AI"
    }

    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        let snapshot = &cx.published.snapshot;
        let actors = self.source.actors(snapshot);
        let Some(first) = actors.first() else {
            ui.label("The world has no actors.");
            return;
        };
        let row = self
            .actor
            .filter(|row| actors.iter().any(|entry| entry.row == *row))
            .unwrap_or(first.row);
        self.actor = Some(row);
        ui.horizontal_wrapped(|ui| pick_entry(ui, "actor", &actors, &mut self.actor));
        let row = self.actor.unwrap_or(row);
        self.read(ui, cx, row);
        self.follow_replay(cx.generation, cx.published.tick);
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error.clone());
        }
        egui::ScrollArea::vertical()
            .id_salt("ai_panel")
            .max_height(420.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                match self.source.state(snapshot, row) {
                    Ok(state) => show_state(ui, &state),
                    Err(why) => {
                        ui.colored_label(ui.visuals().error_fg_color, why);
                    }
                }
                ui.separator();
                self.decisions(ui, cx);
                self.selection(ui, cx);
            });
    }
}

/// The slot of a packed raw row id.
pub fn slot_of(raw: u64) -> u32 {
    RawRef::from_raw(raw).index()
}

#[cfg(test)]
mod tests {
    use super::*;
    use parva_sim::Denial;

    #[test]
    fn outcomes_read_as_words() {
        assert_eq!(outcome_word(&AiOutcome::Acted), "acted");
        assert_eq!(order_word(&OrderOutcome::Applied), "applied");
        assert_eq!(
            order_word(&OrderOutcome::Refused(Denial::new("deny.truce"))),
            "refused: deny.truce"
        );
        assert_eq!(slot_of(5 | (3 << 32)), 5);
    }
}
