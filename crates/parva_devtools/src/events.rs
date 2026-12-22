//! The event inspector: what fired, what waits for a choice, what is scheduled.
//!
//! All three are state, so they are read from the published snapshot and need no capture:
//!
//! - the `event_history` table: one row per firing (tick, event definition, the row it fired for,
//!   the option chosen), a ring the engine keeps;
//! - the `pending_choice` table: events whose owner has not chosen yet, with the options left and
//!   the deadline;
//! - the event queue: what is scheduled, soonest first.
//!
//! Content is stored as indexes; [`NameSource`] turns them back into the names the game's content
//! gave. When a capture of the causality log exists, the subscribers that ran are listed too.

use parva_sim::{
    Decision, EVENT_NONE_OPTION, EventHistoryTable, EventKind, Issuer, PendingChoiceTable, Snapshot,
};

use crate::capture::SimCapture;
use crate::names::{
    NameSource, event_kind_label, event_label, issuer_label, option_label, row_label,
};
use crate::panel::{Panel, PanelCx, ROW_HEIGHT, column_widths, table_row};

/// How much of each list a report keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventLimits {
    /// Newest history rows kept.
    pub history: usize,
    /// Soonest scheduled events kept.
    pub queued: usize,
}

impl Default for EventLimits {
    fn default() -> Self {
        EventLimits {
            history: 4096,
            queued: 512,
        }
    }
}

/// One firing of an event: a row of `event_history`, decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRow {
    /// Insertion order in the ring.
    pub seq: u64,
    /// The tick it fired at.
    pub tick: u64,
    /// The event definition (content index).
    pub def: u32,
    /// The definition as text.
    pub event: String,
    /// The row it fired for, as text.
    pub scope: String,
    /// The option chosen, `None` for an event without a choice (or one not chosen yet).
    pub option: Option<u32>,
    /// The option as text.
    pub option_text: String,
}

/// An event waiting for its owner to choose: a row of `pending_choice`, decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRow {
    /// Who may choose.
    pub owner: Issuer,
    /// The owner as text.
    pub owner_text: String,
    /// The event definition (content index).
    pub def: u32,
    /// The definition as text.
    pub event: String,
    /// The row it fired for, as text.
    pub scope: String,
    /// The options that can be chosen, ascending.
    pub options: Vec<u32>,
    /// The options as text.
    pub options_text: String,
    /// The tick the default option is taken at.
    pub deadline: u64,
    /// The option taken at the deadline, as text.
    pub default_text: String,
    /// The `seq` of the history row of this firing, when it is still in the ring.
    pub history_seq: Option<u64>,
}

/// A scheduled event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedRow {
    /// The tick it is due at.
    pub due: u64,
    /// Its tie-break among events due the same tick.
    pub order_key: u64,
    /// Its insertion counter.
    pub seq: u64,
    /// Its kind.
    pub kind: EventKind,
    /// The kind as text.
    pub kind_text: String,
    /// Bytes of payload.
    pub payload_len: usize,
}

/// What the event inspector shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventsReport {
    /// Whether the world has an `event_history` table at all.
    pub has_history_table: bool,
    /// The newest history rows, newest first.
    pub history: Vec<HistoryRow>,
    /// Rows the ring holds in all.
    pub history_total: usize,
    /// The pending choices, oldest first.
    pub pending: Vec<PendingRow>,
    /// The scheduled events, soonest first.
    pub queued: Vec<QueuedRow>,
    /// Events scheduled in all.
    pub queued_total: usize,
}

/// Reads the event history, the pending choices and the event queue out of `snapshot`.
pub fn read_events(
    snapshot: &Snapshot,
    names: &dyn NameSource,
    limits: EventLimits,
) -> EventsReport {
    let mut report = EventsReport::default();
    let history = snapshot.table::<EventHistoryTable>();
    if let Some(table) = history {
        report.has_history_table = true;
        let mut rows: Vec<HistoryRow> = table
            .ids()
            .filter_map(|id| {
                let def = table.get_def(id)?;
                let option = table.get_option(id).filter(|&o| o != EVENT_NONE_OPTION);
                Some(HistoryRow {
                    seq: table.get_seq(id)?,
                    tick: table.get_tick(id)?,
                    def,
                    event: event_label(names, def),
                    scope: row_label(names.scope_table(def), table.get_scope(id)?),
                    option,
                    option_text: option_label(names, def, option),
                })
            })
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.seq));
        report.history_total = rows.len();
        rows.truncate(limits.history);
        report.history = rows;
    }

    if let Some(table) = snapshot.table::<PendingChoiceTable>() {
        let mut rows: Vec<(u64, PendingRow)> = table
            .ids()
            .filter_map(|id| {
                let def = table.get_def(id)?;
                let owner = Issuer(table.get_owner(id)?);
                let mask = table.get_options(id)?;
                let options: Vec<u32> = (0..64u32).filter(|bit| (mask >> bit) & 1 == 1).collect();
                let history_seq = table
                    .get_history(id)
                    .and_then(|h| history.and_then(|t| t.get_seq(h)));
                let default = table.get_default_option(id)?;
                Some((
                    history_seq.unwrap_or(u64::MAX),
                    PendingRow {
                        owner,
                        owner_text: issuer_label(names, owner),
                        def,
                        event: event_label(names, def),
                        scope: row_label(names.scope_table(def), table.get_scope(id)?),
                        options_text: options
                            .iter()
                            .map(|&o| option_label(names, def, Some(o)))
                            .collect::<Vec<_>>()
                            .join(", "),
                        options,
                        deadline: table.get_deadline(id)?,
                        default_text: option_label(names, def, Some(default)),
                        history_seq,
                    },
                ))
            })
            .collect();
        rows.sort_by_key(|(seq, row)| (*seq, row.deadline));
        report.pending = rows.into_iter().map(|(_, row)| row).collect();
    }

    let queue = snapshot.events();
    report.queued_total = queue.len();
    report.queued = queue
        .iter()
        .take(limits.queued)
        .map(|event| QueuedRow {
            due: event.handle.tick,
            order_key: event.handle.order_key,
            seq: event.handle.seq,
            kind: event.kind,
            kind_text: event_kind_label(names, event.kind),
            payload_len: event.payload.len(),
        })
        .collect();
    report
}

/// The history rows whose event reads as `filter` (case-insensitive substring); all of them for an
/// empty filter. Indexes into [`EventsReport::history`].
pub fn filter_history(report: &EventsReport, filter: &str) -> Vec<usize> {
    let filter = filter.trim().to_lowercase();
    report
        .history
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            filter.is_empty()
                || row.event.to_lowercase().contains(&filter)
                || row.scope.to_lowercase().contains(&filter)
        })
        .map(|(index, _)| index)
        .collect()
}

/// The subscribers of the captured causality log that ran for events, newest last.
pub fn subscriber_lines(capture: &SimCapture, names: &dyn NameSource) -> Vec<String> {
    capture
        .decisions
        .iter()
        .filter_map(|record| match &record.decision {
            Decision::Event(event) => Some(format!(
                "tick {}: {} #{} -> {} (subscriber {}, {} history row(s), {} random stream(s))",
                record.tick,
                event_kind_label(names, event.kind),
                event.event_seq,
                event.handler,
                event.subscriber,
                event.fired.len(),
                event.rng_calls,
            )),
            Decision::Command(_) => None,
        })
        .collect()
}

/// The event inspector tab.
#[derive(Default)]
pub struct EventsPanel {
    filter: String,
    limits: EventLimits,
    cache: Option<((u64, u64), EventsReport)>,
}

impl EventsPanel {
    /// A panel with the default limits.
    pub fn new() -> EventsPanel {
        EventsPanel::default()
    }
}

fn cells(ui: &mut egui::Ui, widths: &[f32], texts: &[&str], strong: bool) {
    table_row(ui, widths, texts, strong);
}

impl Panel for EventsPanel {
    fn title(&self) -> &str {
        "Events"
    }

    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        let key = (cx.generation, cx.published.sequence);
        if self.cache.as_ref().is_none_or(|(at, _)| *at != key) {
            self.cache = Some((
                key,
                read_events(&cx.published.snapshot, cx.names, self.limits),
            ));
        }
        let Some((_, report)) = self.cache.as_ref() else {
            return;
        };
        if !report.has_history_table && report.queued_total == 0 && report.pending.is_empty() {
            ui.label("The world has no event tables and nothing is scheduled.");
            return;
        }

        ui.collapsing(
            format!("Pending choices ({})", report.pending.len()),
            |ui| {
                if report.pending.is_empty() {
                    ui.weak("No event waits for a choice.");
                }
                let widths = column_widths(ui, &[3.0, 3.0, 2.0, 1.5, 4.0, 3.0]);
                if !report.pending.is_empty() {
                    cells(
                        ui,
                        &widths,
                        &["event", "scope", "owner", "deadline", "options", "default"],
                        true,
                    );
                }
                for row in &report.pending {
                    cells(
                        ui,
                        &widths,
                        &[
                            &row.event,
                            &row.scope,
                            &row.owner_text,
                            &row.deadline.to_string(),
                            &row.options_text,
                            &row.default_text,
                        ],
                        false,
                    );
                }
            },
        );

        ui.collapsing(
            format!(
                "Scheduled ({} of {})",
                report.queued.len(),
                report.queued_total
            ),
            |ui| {
                if report.queued.is_empty() {
                    ui.weak("Nothing is scheduled.");
                    return;
                }
                let widths = column_widths(ui, &[1.0, 1.0, 1.0, 4.0, 1.0]);
                cells(
                    ui,
                    &widths,
                    &["due", "order", "seq", "kind", "payload"],
                    true,
                );
                egui::ScrollArea::vertical()
                    .id_salt("events_queue")
                    .max_height(140.0)
                    .show_rows(ui, ROW_HEIGHT, report.queued.len(), |ui, range| {
                        for row in &report.queued[range] {
                            cells(
                                ui,
                                &widths,
                                &[
                                    &row.due.to_string(),
                                    &row.order_key.to_string(),
                                    &row.seq.to_string(),
                                    &row.kind_text,
                                    &format!("{} B", row.payload_len),
                                ],
                                false,
                            );
                        }
                    });
            },
        );

        ui.separator();
        ui.horizontal(|ui| {
            ui.strong(format!(
                "History ({} of {})",
                report.history.len(),
                report.history_total
            ));
            ui.label("filter");
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .desired_width(160.0)
                    .hint_text("event or row"),
            );
        });
        if !report.has_history_table {
            ui.weak("The world has no `event_history` table.");
        } else if report.history.is_empty() {
            ui.weak("No event has fired yet.");
        } else {
            let shown = filter_history(report, &self.filter);
            let widths = column_widths(ui, &[1.0, 1.0, 4.0, 3.0, 3.0]);
            cells(
                ui,
                &widths,
                &["seq", "tick", "event", "scope", "option"],
                true,
            );
            // What is left of the body, less a line for the subscribers below the list.
            let room = (ui.available_height() - 36.0).max(60.0);
            egui::ScrollArea::vertical()
                .id_salt("events_history")
                .max_height(room)
                .auto_shrink(false)
                .show_rows(ui, ROW_HEIGHT, shown.len(), |ui, range| {
                    for index in &shown[range] {
                        let row = &report.history[*index];
                        cells(
                            ui,
                            &widths,
                            &[
                                &row.seq.to_string(),
                                &row.tick.to_string(),
                                &row.event,
                                &row.scope,
                                &row.option_text,
                            ],
                            false,
                        );
                    }
                });
        }

        if let Some(Ok(capture)) = cx.capture {
            let lines = subscriber_lines(capture, cx.names);
            if !lines.is_empty() {
                ui.separator();
                ui.collapsing(
                    format!("Subscribers that ran ({}, from the capture)", lines.len()),
                    |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("events_subscribers")
                            .max_height(140.0)
                            .show(ui, |ui| {
                                for line in lines.iter().rev() {
                                    ui.label(line.clone());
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
    use parva_sim::{EventHistory, World};

    struct Names;

    impl NameSource for Names {
        fn event_name(&self, def: u32) -> Option<String> {
            Some(format!("event_{def}"))
        }
        fn scope_table(&self, _def: u32) -> Option<&'static str> {
            Some("country")
        }
        fn option_name(&self, _def: u32, option: u32) -> Option<String> {
            Some(format!("opt_{option}"))
        }
    }

    fn world_with_history(rows: &[(u64, u64, u32, u64, u32)]) -> Snapshot {
        let mut table = EventHistoryTable::new();
        for &(seq, tick, def, scope, option) in rows {
            table
                .insert(EventHistory {
                    seq,
                    tick,
                    def,
                    scope,
                    option,
                })
                .expect("a row");
        }
        let mut world = World::new();
        world.insert(table).expect("the table");
        world.snapshot()
    }

    #[test]
    fn history_rows_are_decoded_newest_first() {
        let snapshot = world_with_history(&[
            (0, 10, 5, 3, EVENT_NONE_OPTION),
            (1, 12, 6, (1u64 << 32) | 4, 2),
        ]);
        let report = read_events(&snapshot, &Names, EventLimits::default());
        assert!(report.has_history_table);
        assert_eq!(report.history_total, 2);
        let newest = &report.history[0];
        assert_eq!(
            (newest.seq, newest.tick, newest.def, newest.option),
            (1, 12, 6, Some(2))
        );
        assert_eq!(newest.event, "event_6 (#6)");
        assert_eq!(newest.scope, "country#4g1");
        assert_eq!(newest.option_text, "opt_2 (2)");
        let oldest = &report.history[1];
        assert_eq!(oldest.option, None);
        assert_eq!(oldest.option_text, "-");
        assert_eq!(oldest.scope, "country#3");
    }

    #[test]
    fn a_report_keeps_only_the_newest_rows_it_was_limited_to() {
        let rows: Vec<_> = (0..10).map(|n| (n, n, 1, 0, EVENT_NONE_OPTION)).collect();
        let snapshot = world_with_history(&rows);
        let limits = EventLimits {
            history: 3,
            queued: 0,
        };
        let report = read_events(&snapshot, &NoNamesForTest, limits);
        assert_eq!(report.history_total, 10);
        let seqs: Vec<u64> = report.history.iter().map(|row| row.seq).collect();
        assert_eq!(seqs, [9, 8, 7]);
    }

    struct NoNamesForTest;
    impl NameSource for NoNamesForTest {}

    #[test]
    fn a_world_without_event_tables_reports_none() {
        let snapshot = World::new().snapshot();
        let report = read_events(&snapshot, &NoNamesForTest, EventLimits::default());
        assert_eq!(report, EventsReport::default());
    }

    #[test]
    fn the_filter_matches_event_and_scope_text() {
        let snapshot = world_with_history(&[
            (0, 1, 5, 3, EVENT_NONE_OPTION),
            (1, 2, 6, 4, EVENT_NONE_OPTION),
        ]);
        let report = read_events(&snapshot, &Names, EventLimits::default());
        assert_eq!(filter_history(&report, ""), [0, 1]);
        assert_eq!(filter_history(&report, "EVENT_5"), [1]);
        assert_eq!(filter_history(&report, "country#4"), [0]);
        assert!(filter_history(&report, "nothing").is_empty());
    }
}
