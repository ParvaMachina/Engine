//! The write attribution view: who wrote each cell of a table last, and when.
//!
//! Attribution is a development-mode tool of the simulation (`dev.attribution`): with it on, every
//! stage of a tick that changes state is compared with the one before, and the cells that changed
//! are tagged with the stage that changed them. It is not state: the hash and the saves do not see
//! it. The view reads a [capture](crate::capture), taken for the table the table inspector shows.
//!
//! A cell with no writer was not written since attribution started: that is an answer, not a gap,
//! and the view says so with the tick attribution started at. It says so only when the capture can
//! know it: it asked about that very cell, or its list holds every written cell of the table, and
//! the bound on recorded cells was not reached. Otherwise it says what is missing.

use crate::capture::{AttributionStats, SimCapture, WriterRow, writer_label};
use crate::names::NameSource;
use crate::panel::{Panel, PanelCx, ROW_HEIGHT, capture_bar, column_widths, table_row};

/// The recorded writer of one cell in a capture, or `None` when the capture lists none for it.
pub fn find_writer<'a>(
    capture: &'a SimCapture,
    table: &str,
    row: u32,
    column: &str,
) -> Option<&'a WriterRow> {
    if capture.writers_table.as_deref() != Some(table) {
        return None;
    }
    capture
        .writers
        .iter()
        .find(|entry| entry.row == row && entry.column == column)
}

/// What can be said about one cell's writer, as a sentence.
pub fn cell_sentence(
    capture: &SimCapture,
    names: &dyn NameSource,
    table: &str,
    row: u32,
    column: &str,
) -> String {
    if !capture.attribution.enabled {
        return "Write attribution is off.".to_owned();
    }
    let asked = capture.cell_writer.as_ref().filter(|answer| {
        answer.cell.table == table && answer.cell.row == row && answer.cell.column == column
    });
    let listed = find_writer(capture, table, row, column).map(|entry| (entry.tick, &entry.writer));
    let last = match asked {
        Some(answer) => answer.last.as_ref().map(|(tick, writer)| (*tick, writer)),
        None => listed,
    };
    if let Some((tick, writer)) = last {
        return format!(
            "Last written at tick {tick} by {}.",
            writer_label(names, &capture.systems, writer)
        );
    }
    if asked.is_none() {
        if capture.writers_table.as_deref() != Some(table) {
            return format!("Capture again with `{table}` open to see who wrote its cells.");
        }
        if !(capture.writers_scanned_all && capture.writers_listed_all) {
            return "Not among the cells this capture lists. Capture again with this cell selected \
                    to ask about it."
                .to_owned();
        }
    }
    if capture.attribution.truncated {
        return format!(
            "No writer is recorded for this cell. The bound on recorded cells was reached, so it \
             may have been written since tick {}.",
            capture.attribution.since
        );
    }
    format!(
        "Not written since attribution started at tick {}.",
        capture.attribution.since
    )
}

/// A one-line summary of the attribution state.
pub fn attribution_line(stats: &AttributionStats) -> String {
    if !stats.enabled {
        return "Write attribution is off (`dev.attribution` in the configuration).".to_owned();
    }
    format!(
        "Write attribution on since tick {} | {} cell(s) with a writer{}",
        stats.since,
        stats.recorded,
        if stats.truncated {
            " | the bound was reached: later cells are not recorded"
        } else {
            ""
        }
    )
}

/// The writes tab.
#[derive(Default)]
pub struct WritesPanel {
    filter: String,
}

impl WritesPanel {
    /// A panel with no filter.
    pub fn new() -> WritesPanel {
        WritesPanel::default()
    }
}

fn cells(ui: &mut egui::Ui, widths: &[f32], texts: &[&str], strong: bool) {
    table_row(ui, widths, texts, strong);
}

impl Panel for WritesPanel {
    fn title(&self) -> &str {
        "Writes"
    }

    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        capture_bar(ui, cx);
        let Some(Ok(capture)) = cx.capture else {
            return;
        };
        ui.label(attribution_line(&capture.attribution));
        ui.label(format!(
            "order shuffling: {} | cache verification: {} | caches: {}",
            match capture.shuffle {
                Some(shuffle) if shuffle.entities => {
                    format!("systems and entities, seed {}", shuffle.seed)
                }
                Some(shuffle) => format!("systems, seed {}", shuffle.seed),
                None => "off".to_owned(),
            },
            match capture.cache_verification_every {
                0 => "off".to_owned(),
                every => format!("every {every} tick(s)"),
            },
            match &capture.cache_check {
                None => "not checked (Capture logs checks them)".to_owned(),
                Some(check) => match &check.result {
                    Ok(()) => format!("agree with their recomputation at tick {}", check.tick),
                    Err(mismatch) => format!(
                        "MISMATCH at tick {} in {}: {}",
                        check.tick, mismatch.cache, mismatch.detail
                    ),
                },
            },
        ));
        ui.separator();

        if let Some(cell) = cx.shared.selected.clone() {
            ui.label(format!(
                "{}.{}[{}]: {}",
                cell.table,
                cell.column,
                cell.row,
                cell_sentence(capture, cx.names, &cell.table, cell.row, &cell.column)
            ));
        } else {
            ui.weak("Click a cell in the Tables tab to see who wrote it.");
        }
        if !capture.attribution.enabled {
            return;
        }
        let Some(table) = capture.writers_table.as_deref() else {
            ui.weak("The capture lists no table: open one in the Tables tab and capture again.");
            return;
        };
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong(format!(
                "Writes to `{table}` ({} newest{}{})",
                capture.writers.len(),
                if capture.writers_listed_all {
                    ""
                } else {
                    ", older writes are not listed"
                },
                if capture.writers_scanned_all {
                    ""
                } else {
                    ", the table is larger than a capture scans"
                }
            ));
            ui.label("filter");
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .desired_width(140.0)
                    .hint_text("column or writer"),
            );
        });
        let filter = self.filter.trim().to_lowercase();
        let shown: Vec<&WriterRow> = capture
            .writers
            .iter()
            .filter(|entry| {
                filter.is_empty()
                    || entry.column.to_lowercase().contains(&filter)
                    || writer_label(cx.names, &capture.systems, &entry.writer)
                        .to_lowercase()
                        .contains(&filter)
            })
            .collect();
        if capture.writers.is_empty() {
            ui.weak(
                if capture.writers_scanned_all && !capture.attribution.truncated {
                    "No cell of this table was written since attribution started."
                } else {
                    "The capture found no writer for this table, but it could not see every write."
                },
            );
            return;
        }
        let widths = column_widths(ui, &[1.0, 1.0, 3.0, 9.0]);
        cells(ui, &widths, &["tick", "row", "column", "written by"], true);
        egui::ScrollArea::vertical()
            .id_salt("writes_list")
            .auto_shrink(false)
            .show_rows(ui, ROW_HEIGHT, shown.len(), |ui, range| {
                for entry in &shown[range] {
                    cells(
                        ui,
                        &widths,
                        &[
                            &entry.tick.to_string(),
                            &entry.row.to_string(),
                            &entry.column,
                            &writer_label(cx.names, &capture.systems, &entry.writer),
                        ],
                        false,
                    );
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::CellWriter;
    use crate::names::NoNames;
    use crate::panel::CellRef;
    use parva_sim::Writer;

    fn capture(enabled: bool, table: Option<&str>, all: bool, rows: Vec<WriterRow>) -> SimCapture {
        SimCapture {
            tick: 9,
            hash: 0,
            halted: false,
            pending_commands: 0,
            commands_total: 0,
            commands: Vec::new(),
            systems: Default::default(),
            causality: None,
            decisions: Vec::new(),
            attribution: AttributionStats {
                enabled,
                since: 4,
                recorded: rows.len(),
                truncated: false,
            },
            writers_table: table.map(str::to_owned),
            writers: rows,
            writers_scanned_all: all,
            writers_listed_all: true,
            cell_writer: None,
            shuffle: None,
            cache_verification_every: 0,
            cache_check: None,
        }
    }

    fn entry(row: u32, column: &str, tick: u64) -> WriterRow {
        WriterRow {
            row,
            column: column.to_owned(),
            tick,
            writer: Writer::Engine,
        }
    }

    #[test]
    fn a_listed_cell_names_its_writer() {
        let capture = capture(true, Some("country"), true, vec![entry(1, "gold", 7)]);
        assert_eq!(
            cell_sentence(&capture, &NoNames, "country", 1, "gold"),
            "Last written at tick 7 by engine."
        );
    }

    #[test]
    fn an_unlisted_cell_was_not_written_since_attribution_started() {
        let capture = capture(true, Some("country"), true, vec![entry(1, "gold", 7)]);
        assert_eq!(
            cell_sentence(&capture, &NoNames, "country", 2, "gold"),
            "Not written since attribution started at tick 4."
        );
    }

    #[test]
    fn the_sentence_says_what_is_missing() {
        let off = capture(false, None, true, Vec::new());
        assert_eq!(
            cell_sentence(&off, &NoNames, "country", 0, "gold"),
            "Write attribution is off."
        );
        let other = capture(true, Some("province"), true, Vec::new());
        assert!(cell_sentence(&other, &NoNames, "country", 0, "gold").contains("Capture again"));
        let partial = capture(true, Some("country"), false, Vec::new());
        assert!(
            cell_sentence(&partial, &NoNames, "country", 0, "gold")
                .contains("Not among the cells this capture lists")
        );
    }

    fn asked(row: u32, column: &str, last: Option<(u64, Writer)>) -> CellWriter {
        CellWriter {
            cell: CellRef {
                table: "country".to_owned(),
                row,
                column: column.to_owned(),
            },
            last,
        }
    }

    #[test]
    fn a_cut_list_does_not_say_a_cell_was_not_written() {
        let mut cut = capture(true, Some("country"), true, vec![entry(1, "gold", 7)]);
        cut.writers_listed_all = false;
        let sentence = cell_sentence(&cut, &NoNames, "country", 2, "gold");
        assert!(!sentence.contains("Not written"), "{sentence}");

        // Asked about by name, the cell has its answer whatever the list holds.
        cut.cell_writer = Some(asked(2, "gold", Some((5, Writer::Engine))));
        assert_eq!(
            cell_sentence(&cut, &NoNames, "country", 2, "gold"),
            "Last written at tick 5 by engine."
        );
        cut.cell_writer = Some(asked(2, "gold", None));
        assert_eq!(
            cell_sentence(&cut, &NoNames, "country", 2, "gold"),
            "Not written since attribution started at tick 4."
        );
    }

    #[test]
    fn a_reached_bound_does_not_say_a_cell_was_not_written() {
        let mut bounded = capture(true, Some("country"), true, vec![entry(1, "gold", 7)]);
        bounded.attribution.truncated = true;
        for answer in [None, Some(asked(2, "gold", None))] {
            bounded.cell_writer = answer;
            let sentence = cell_sentence(&bounded, &NoNames, "country", 2, "gold");
            assert!(!sentence.contains("Not written"), "{sentence}");
            assert!(sentence.contains("may have been written"), "{sentence}");
        }
        // A recorded cell keeps its writer: cells already recorded are kept up to date.
        assert_eq!(
            cell_sentence(&bounded, &NoNames, "country", 1, "gold"),
            "Last written at tick 7 by engine."
        );
    }

    #[test]
    fn the_state_line_says_when_the_bound_was_hit() {
        let line = attribution_line(&AttributionStats {
            enabled: true,
            since: 3,
            recorded: 10,
            truncated: true,
        });
        assert!(
            line.contains("since tick 3") && line.contains("bound"),
            "{line}"
        );
        assert!(
            attribution_line(&AttributionStats {
                enabled: false,
                since: 0,
                recorded: 0,
                truncated: false
            })
            .contains("off")
        );
    }
}
