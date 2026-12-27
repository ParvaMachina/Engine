//! The command inspector: what was asked of the simulation and what became of it.
//!
//! Live numbers (queue depth, commands applied and refused) come from the host's metrics. The
//! command log itself, and the reasons behind a refusal, live in the simulation and come from a
//! [capture](crate::capture): each entry says the tick boundary it ran at, who issued it, which lane
//! it came from (a player, a decide system, the engine) and whether it applied.
//!
//! A refusal in the causality log carries the whole "why not" tree the player sees as a tooltip;
//! the panel prints it with its parameters.

use parva_sim::{CommandOutcome, Decision, DecisionOutcome, Denial, DenialValue};

use crate::capture::{CommandRow, SimCapture, outcome_label, payload_hex, source_label};
use crate::names::{NameSource, issuer_label};
use crate::panel::{Panel, PanelCx, ROW_HEIGHT, capture_bar, column_widths, table_row};

/// A denial and its causes as indented lines: the key, then its parameters.
pub fn denial_lines(denial: &Denial) -> Vec<String> {
    let mut lines = Vec::new();
    push_denial(denial, 0, &mut lines);
    lines
}

fn push_denial(denial: &Denial, depth: usize, lines: &mut Vec<String>) {
    let indent = "  ".repeat(depth);
    let params: Vec<String> = denial
        .params
        .iter()
        .map(|(name, value)| format!("{name}={}", denial_value(value)))
        .collect();
    if params.is_empty() {
        lines.push(format!("{indent}{}", denial.key));
    } else {
        lines.push(format!("{indent}{} ({})", denial.key, params.join(", ")));
    }
    for cause in &denial.causes {
        push_denial(cause, depth + 1, lines);
    }
}

fn denial_value(value: &DenialValue) -> String {
    match value {
        DenialValue::Int(value) => value.to_string(),
        DenialValue::Fx(value) => value.to_string(),
        DenialValue::Id(raw) => crate::names::row_label(None, *raw),
        DenialValue::Text(text) => format!("\"{text}\""),
    }
}

/// How the command rows are filtered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandFilter {
    /// Case-insensitive substring of the kind, the issuer or the outcome.
    pub text: String,
    /// Only the commands that were refused.
    pub refused_only: bool,
}

/// The indexes of the rows of `capture` that pass `filter`, newest first.
pub fn filter_commands(
    capture: &SimCapture,
    names: &dyn NameSource,
    filter: &CommandFilter,
) -> Vec<usize> {
    let text = filter.text.trim().to_lowercase();
    capture
        .commands
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, row)| passes(row, names, &text, filter.refused_only))
        .map(|(index, _)| index)
        .collect()
}

fn passes(row: &CommandRow, names: &dyn NameSource, text: &str, refused_only: bool) -> bool {
    if refused_only && matches!(row.record.outcome, CommandOutcome::Applied) {
        return false;
    }
    text.is_empty()
        || row.record.kind.to_lowercase().contains(text)
        || issuer_label(names, row.record.issuer)
            .to_lowercase()
            .contains(text)
        || outcome_label(&row.record.outcome)
            .to_lowercase()
            .contains(text)
}

/// The refusals of the causality log: tick, command, and the denial tree.
pub fn refusal_blocks(capture: &SimCapture, names: &dyn NameSource) -> Vec<(String, Vec<String>)> {
    capture
        .decisions
        .iter()
        .filter_map(|record| match &record.decision {
            Decision::Command(command) => match &command.outcome {
                DecisionOutcome::Rejected(denial) => Some((
                    format!(
                        "tick {}: `{}` by {} #{} ({})",
                        record.tick,
                        command.kind,
                        issuer_label(names, command.issuer),
                        command.seq,
                        source_label(names, &capture.systems, command.source),
                    ),
                    denial_lines(denial),
                )),
                DecisionOutcome::Applied => None,
            },
            Decision::Event(_) => None,
        })
        .collect()
}

/// The command inspector tab.
#[derive(Default)]
pub struct CommandsPanel {
    filter: CommandFilter,
}

impl CommandsPanel {
    /// A panel with no filter.
    pub fn new() -> CommandsPanel {
        CommandsPanel::default()
    }
}

fn cells(ui: &mut egui::Ui, widths: &[f32], texts: &[&str], strong: bool) {
    table_row(ui, widths, texts, strong);
}

impl Panel for CommandsPanel {
    fn title(&self) -> &str {
        "Commands"
    }

    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        let metrics = cx.metrics;
        ui.label(format!(
            "applied {} | refused at the boundary {} | queue {} of {} (peak {}) | refused at submit {}",
            metrics.commands_applied,
            metrics.commands_rejected,
            metrics.queue_depth,
            metrics.queue_capacity,
            metrics.queue_peak_depth,
            metrics.submissions_refused,
        ));
        ui.separator();
        capture_bar(ui, cx);
        let Some(Ok(capture)) = cx.capture else {
            return;
        };
        ui.label(format!(
            "{} entries in the command log, {} waiting for their boundary{}",
            capture.commands_total,
            capture.pending_commands,
            if capture.halted {
                " | the simulation is HALTED"
            } else {
                ""
            },
        ));

        ui.horizontal(|ui| {
            ui.label("filter");
            ui.add(
                egui::TextEdit::singleline(&mut self.filter.text)
                    .desired_width(160.0)
                    .hint_text("kind, issuer or outcome"),
            );
            ui.checkbox(&mut self.filter.refused_only, "refused only");
        });
        let shown = filter_commands(capture, cx.names, &self.filter);
        if capture.commands.is_empty() {
            ui.weak("No command has reached a tick boundary yet.");
        } else if shown.is_empty() {
            ui.weak("No command matches the filter.");
        } else {
            let widths = column_widths(ui, &[1.0, 2.0, 1.0, 3.0, 2.0, 3.5, 3.0]);
            cells(
                ui,
                &widths,
                &[
                    "tick", "issuer", "seq", "kind", "lane", "outcome", "payload",
                ],
                true,
            );
            egui::ScrollArea::vertical()
                .id_salt("commands_log")
                .max_height(220.0)
                .show_rows(ui, ROW_HEIGHT, shown.len(), |ui, range| {
                    for index in &shown[range] {
                        let row = &capture.commands[*index];
                        cells(
                            ui,
                            &widths,
                            &[
                                &row.record.tick.to_string(),
                                &issuer_label(cx.names, row.record.issuer),
                                &row.record.seq.to_string(),
                                &row.record.kind,
                                &source_label(cx.names, &capture.systems, row.source),
                                &outcome_label(&row.record.outcome),
                                &payload_hex(&row.record.payload, 12),
                            ],
                            false,
                        );
                    }
                });
        }

        match capture.causality {
            None => {
                ui.weak(
                    "The causality log is off (`dev.causality` in the configuration): refusals \
                     are listed without their reasons.",
                );
            }
            Some(stats) => {
                let blocks = refusal_blocks(capture, cx.names);
                ui.collapsing(
                    format!(
                        "Refusals and their reasons ({}; log {} of {}, {} dropped)",
                        blocks.len(),
                        stats.len,
                        stats.capacity,
                        stats.dropped
                    ),
                    |ui| {
                        if blocks.is_empty() {
                            ui.weak("No refusal in the captured records.");
                        }
                        egui::ScrollArea::vertical()
                            .id_salt("commands_refusals")
                            .max_height(180.0)
                            .show(ui, |ui| {
                                for (title, lines) in blocks.iter().rev() {
                                    ui.collapsing(title.clone(), |ui| {
                                        for line in lines {
                                            ui.monospace(line.clone());
                                        }
                                    });
                                }
                            });
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{AttributionStats, SimCapture};
    use crate::names::NoNames;
    use parva_sim::{CommandRecord, CommandSource, Fx, Issuer};

    fn row(kind: &str, issuer: u32, outcome: CommandOutcome) -> CommandRow {
        CommandRow {
            record: CommandRecord {
                tick: 1,
                issuer: Issuer(issuer),
                seq: 1,
                kind: kind.to_owned(),
                payload: vec![1, 2],
                outcome,
            },
            source: CommandSource::External,
        }
    }

    fn capture(commands: Vec<CommandRow>) -> SimCapture {
        SimCapture {
            tick: 5,
            hash: 0,
            halted: false,
            pending_commands: 0,
            commands_total: commands.len(),
            commands,
            systems: Default::default(),
            causality: None,
            decisions: Vec::new(),
            attribution: AttributionStats {
                enabled: false,
                since: 0,
                recorded: 0,
                truncated: false,
            },
            writers_table: None,
            writers: Vec::new(),
            writers_scanned_all: true,
            shuffle: None,
            cache_verification_every: 0,
            writers_listed_all: true,
            cell_writer: None,
            cache_check: None,
        }
    }

    #[test]
    fn a_denial_prints_as_an_indented_tree() {
        let denial = Denial::new("deny.cannot_afford")
            .with_param("cost", DenialValue::Fx(Fx::from_int(5)))
            .with_cause(Denial::new("deny.treasury").with_param("have", DenialValue::Int(2)));
        assert_eq!(
            denial_lines(&denial),
            [
                "deny.cannot_afford (cost=5)".to_owned(),
                "  deny.treasury (have=2)".to_owned()
            ]
        );
        assert_eq!(denial_lines(&Denial::new("x")), ["x".to_owned()]);
    }

    #[test]
    fn rows_are_listed_newest_first_and_filtered() {
        let log = capture(vec![
            row("set_tax", 1, CommandOutcome::Applied),
            row(
                "declare_war",
                2,
                CommandOutcome::Rejected {
                    key: "deny.truce".to_owned(),
                },
            ),
            row("set_tax", 2, CommandOutcome::Applied),
        ]);
        let all = CommandFilter::default();
        assert_eq!(filter_commands(&log, &NoNames, &all), [2, 1, 0]);
        let refused = CommandFilter {
            text: String::new(),
            refused_only: true,
        };
        assert_eq!(filter_commands(&log, &NoNames, &refused), [1]);
        let by_kind = CommandFilter {
            text: "SET_TAX".to_owned(),
            refused_only: false,
        };
        assert_eq!(filter_commands(&log, &NoNames, &by_kind), [2, 0]);
        let by_outcome = CommandFilter {
            text: "truce".to_owned(),
            refused_only: false,
        };
        assert_eq!(filter_commands(&log, &NoNames, &by_outcome), [1]);
    }
}
