//! The knowledge inspector: what one observer knows, next to what is (ADR-031).
//!
//! Who knows what is the game's knowledge policy, and this crate links no game. The game owns a
//! [`KnowledgeSource`]: it lists the observers, reads the observed cells for one of them through
//! its own view and hands them over as plain data ([`KnowledgeRow`]). The panel puts the known
//! value, the true value, the age of the news and its source side by side.
//!
//! The same source can paint the map from the observer's knowledge ([`MapLayer`]); the panel only
//! asks for it, the game's client draws it.

use parva_sim::{Snapshot, Source};

use crate::panel::{Panel, PanelCx, ROW_HEIGHT, column_widths, table_row};

/// A row that can be picked: an observer of the knowledge panel, an actor of the AI panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActorEntry {
    /// The slot of its row.
    pub row: u32,
    /// What the game calls it.
    pub name: String,
}

/// One observed cell as an observer knows it, next to what it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeRow {
    /// The row the cell belongs to, by name.
    pub subject: String,
    /// `table.column`.
    pub column: String,
    /// What the observer knows; `None` when nothing is known.
    pub known: Option<String>,
    /// What it is.
    pub truth: String,
    /// Ticks since the report was taken (`0` for a cell read as it is); `None` when nothing is
    /// known.
    pub age: Option<u64>,
    /// Whether it was read as it is, from a report, or not known.
    pub source: Source,
    /// Whether something is known and it is not the truth.
    pub differs: bool,
}

/// What the map is painted with, from one observer's knowledge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapLayer {
    /// The places where what the observer knows is not what is.
    KnownDiffers,
    /// How old the observer's news of every place is.
    NewsAge,
}

/// A request to paint the map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapRequest {
    /// Whose knowledge: the slot of the observer's row.
    pub observer: u32,
    /// What to paint.
    pub layer: MapLayer,
}

/// The knowledge of a game's observers, as plain data.
pub trait KnowledgeSource {
    /// Who can be looked through.
    fn observers(&self, snapshot: &Snapshot) -> Vec<ActorEntry>;

    /// The observer the panel starts with; the first of the list when `None`.
    fn default_observer(&self, _snapshot: &Snapshot) -> Option<u32> {
        None
    }

    /// Every observed cell as `observer` knows it.
    ///
    /// # Errors
    ///
    /// Why it cannot be read (no such observer, a world without the tables).
    fn report(&self, snapshot: &Snapshot, observer: u32) -> Result<Vec<KnowledgeRow>, String>;

    /// Paints the map from an observer's knowledge, or gives the map back with `None`.
    fn paint(&mut self, request: Option<MapRequest>);

    /// What the map is painted with now; the game may have taken it back.
    fn painted(&self) -> Option<MapRequest>;
}

/// The rows of `rows` that contain `filter` (case-insensitive, in the subject or the column), and
/// only those that differ with `differs_only`. Indexes into `rows`.
pub fn filter_knowledge(rows: &[KnowledgeRow], filter: &str, differs_only: bool) -> Vec<usize> {
    let filter = filter.trim().to_lowercase();
    rows.iter()
        .enumerate()
        .filter(|(_, row)| !differs_only || row.differs)
        .filter(|(_, row)| {
            filter.is_empty()
                || row.subject.to_lowercase().contains(&filter)
                || row.column.to_lowercase().contains(&filter)
        })
        .map(|(index, _)| index)
        .collect()
}

/// The source of a cell as a word.
pub fn source_word(source: Source) -> &'static str {
    match source {
        Source::Live => "live",
        Source::Report => "report",
        Source::Unknown => "unknown",
    }
}

struct Read {
    /// The session, the publication and the observer it was read for.
    key: (u64, u64, u32),
    rows: Result<Vec<KnowledgeRow>, String>,
}

/// The knowledge inspector tab.
pub struct KnowledgePanel {
    source: Box<dyn KnowledgeSource>,
    observer: Option<u32>,
    filter: String,
    differs_only: bool,
    read: Option<Read>,
}

impl KnowledgePanel {
    /// A tab over `source`.
    pub fn new(source: Box<dyn KnowledgeSource>) -> KnowledgePanel {
        KnowledgePanel {
            source,
            observer: None,
            filter: String::new(),
            differs_only: false,
            read: None,
        }
    }

    /// Looks through the observer at slot `row`.
    pub fn select_observer(&mut self, row: u32) {
        self.observer = Some(row);
    }

    /// The rows read last, when they could be read.
    pub fn rows(&self) -> Option<&[KnowledgeRow]> {
        self.read
            .as_ref()
            .and_then(|read| read.rows.as_ref().ok())
            .map(Vec::as_slice)
    }

    fn map_controls(&mut self, ui: &mut egui::Ui, observer: u32) {
        let painted = self.source.painted();
        let mut layer = painted.map(|request| request.layer);
        ui.horizontal_wrapped(|ui| {
            ui.label("paint the map");
            ui.radio_value(&mut layer, None, "off");
            ui.radio_value(&mut layer, Some(MapLayer::KnownDiffers), "known differs");
            ui.radio_value(&mut layer, Some(MapLayer::NewsAge), "news age");
        });
        let wanted = layer.map(|layer| MapRequest { observer, layer });
        if wanted != painted {
            self.source.paint(wanted);
        }
        match layer {
            Some(MapLayer::KnownDiffers) => {
                ui.weak("Coloured: the observer knows something that is no longer so.");
            }
            Some(MapLayer::NewsAge) => {
                ui.weak(
                    "From the low end of the ramp (as it is) to the high end (old or no news).",
                );
            }
            None => {}
        }
    }
}

impl Panel for KnowledgePanel {
    fn title(&self) -> &str {
        "Knowledge"
    }

    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        let snapshot = &cx.published.snapshot;
        let observers = self.source.observers(snapshot);
        let Some(first) = observers.first() else {
            ui.label("The world has no observers.");
            return;
        };
        let known = |row: u32| observers.iter().any(|entry| entry.row == row);
        let observer = self
            .observer
            .filter(|row| known(*row))
            .or_else(|| self.source.default_observer(snapshot).filter(|r| known(*r)))
            .unwrap_or(first.row);
        self.observer = Some(observer);

        ui.horizontal_wrapped(|ui| {
            pick_entry(ui, "observer", &observers, &mut self.observer);
            ui.checkbox(&mut self.differs_only, "differences only");
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .desired_width(160.0)
                    .hint_text("subject or column"),
            );
        });
        let observer = self.observer.unwrap_or(observer);
        self.map_controls(ui, observer);
        ui.separator();

        let key = (cx.generation, cx.published.sequence, observer);
        if self.read.as_ref().is_none_or(|read| read.key != key) {
            self.read = Some(Read {
                key,
                rows: self.source.report(snapshot, observer),
            });
        }
        let Some(read) = &self.read else {
            return;
        };
        let rows = match &read.rows {
            Ok(rows) => rows,
            Err(why) => {
                ui.colored_label(ui.visuals().error_fg_color, why.clone());
                return;
            }
        };
        let shown = filter_knowledge(rows, &self.filter, self.differs_only);
        ui.label(format!(
            "tick {}: {} observed cells, {} differ from the truth, {} shown",
            cx.published.tick,
            rows.len(),
            rows.iter().filter(|row| row.differs).count(),
            shown.len()
        ));
        if shown.is_empty() {
            ui.weak("Nothing to show.");
            return;
        }
        let widths = column_widths(ui, &[3.0, 3.0, 2.0, 2.0, 1.0, 1.2, 1.0]);
        table_row(
            ui,
            &widths,
            &[
                "subject", "column", "known", "truth", "age", "source", "differs",
            ],
            true,
        );
        egui::ScrollArea::vertical()
            .id_salt("knowledge_rows")
            .max_height(260.0)
            .auto_shrink([false, true])
            .show_rows(ui, ROW_HEIGHT, shown.len(), |ui, range| {
                for index in &shown[range] {
                    let row = &rows[*index];
                    let age = row
                        .age
                        .map_or_else(|| "-".to_owned(), |age| age.to_string());
                    table_row(
                        ui,
                        &widths,
                        &[
                            &row.subject,
                            &row.column,
                            row.known.as_deref().unwrap_or("?"),
                            &row.truth,
                            &age,
                            source_word(row.source),
                            if row.differs { "yes" } else { "" },
                        ],
                        false,
                    );
                }
            });
    }
}

/// A drop-down over `entries`; `chosen` is the slot of the picked row.
pub(crate) fn pick_entry(
    ui: &mut egui::Ui,
    label: &str,
    entries: &[ActorEntry],
    chosen: &mut Option<u32>,
) {
    let current = entries
        .iter()
        .find(|entry| Some(entry.row) == *chosen)
        .map_or("-", |entry| entry.name.as_str());
    ui.label(label);
    egui::ComboBox::from_id_salt(label)
        .selected_text(current)
        .show_ui(ui, |ui| {
            for entry in entries {
                ui.selectable_value(chosen, Some(entry.row), entry.name.as_str());
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(subject: &str, column: &str, differs: bool) -> KnowledgeRow {
        KnowledgeRow {
            subject: subject.to_owned(),
            column: column.to_owned(),
            known: Some("1".to_owned()),
            truth: if differs { "2" } else { "1" }.to_owned(),
            age: Some(4),
            source: Source::Report,
            differs,
        }
    }

    #[test]
    fn rows_filter_by_subject_column_and_difference() {
        let rows = [
            row("Paris", "province.owner", false),
            row("France", "country.at_war", true),
        ];
        assert_eq!(filter_knowledge(&rows, "", false), [0, 1]);
        assert_eq!(filter_knowledge(&rows, "PARIS", false), [0]);
        assert_eq!(filter_knowledge(&rows, "at_war", false), [1]);
        assert_eq!(filter_knowledge(&rows, "", true), [1]);
        assert!(filter_knowledge(&rows, "paris", true).is_empty());
    }
}
