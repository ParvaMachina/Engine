//! The strings tab: the messages the UI asked for and the localisation could not give, and the
//! messages that were found but could not be formatted cleanly.
//!
//! `parva_l10n`'s `Localization` records both while the game runs: `Localization::missing` lists the
//! `(locale, key)` pairs a lookup failed for, and `Localization::format_errors` the
//! `(locale, key, error)` triples where a message was found but a variable, a reference or a
//! function call in it was wrong, so the player saw the message with the broken part left as written.
//! This crate does not link `parva_l10n`; the application hands the two lists over as plain data
//! through [`StringsSource`], and the tab lists them.

use crate::panel::{Panel, PanelCx};

/// What the localisation recorded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StringsReport {
    /// The locale the player reads.
    pub locale: String,
    /// `(locale, key)` pairs a lookup failed for, each once.
    pub missing: Vec<(String, String)>,
    /// `(locale, key, error)` triples where a message could not be formatted cleanly, each once.
    pub format_errors: Vec<(String, String, String)>,
}

impl StringsReport {
    /// Whether nothing is wrong.
    pub fn is_clean(&self) -> bool {
        self.missing.is_empty() && self.format_errors.is_empty()
    }
}

/// The application's localisation, as the strings tab reads it.
pub trait StringsSource {
    /// What was recorded so far.
    fn report(&self) -> StringsReport;

    /// Forgets what was recorded (the tab's "Clear" button), so a later list shows only what
    /// happens from now on.
    fn clear(&self);
}

/// The indexes of `entries` whose locale, key or error contain `filter` (case-insensitive).
fn matching<T>(entries: &[T], filter: &str, text: impl Fn(&T) -> String) -> Vec<usize> {
    let filter = filter.trim().to_lowercase();
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| filter.is_empty() || text(entry).to_lowercase().contains(&filter))
        .map(|(index, _)| index)
        .collect()
}

/// Indexes of the missing messages that read as `filter`.
pub fn filter_missing(report: &StringsReport, filter: &str) -> Vec<usize> {
    matching(&report.missing, filter, |(locale, key)| {
        format!("{locale} {key}")
    })
}

/// Indexes of the format errors that read as `filter`.
pub fn filter_format_errors(report: &StringsReport, filter: &str) -> Vec<usize> {
    matching(&report.format_errors, filter, |(locale, key, error)| {
        format!("{locale} {key} {error}")
    })
}

/// The strings tab.
pub struct StringsPanel {
    source: Box<dyn StringsSource>,
    filter: String,
}

impl StringsPanel {
    /// A tab over `source`.
    pub fn new(source: Box<dyn StringsSource>) -> StringsPanel {
        StringsPanel {
            source,
            filter: String::new(),
        }
    }
}

impl Panel for StringsPanel {
    fn title(&self) -> &str {
        "Strings"
    }

    fn show(&mut self, ui: &mut egui::Ui, _cx: &mut PanelCx<'_>) {
        let report = self.source.report();
        ui.horizontal(|ui| {
            ui.label(format!(
                "locale {} | {} missing | {} with format errors",
                report.locale,
                report.missing.len(),
                report.format_errors.len()
            ));
            if ui.button("Clear").clicked() {
                self.source.clear();
            }
        });
        if report.is_clean() {
            ui.weak("Every message the UI asked for was found and formatted cleanly.");
            return;
        }
        ui.horizontal(|ui| {
            ui.label("filter");
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .desired_width(180.0)
                    .hint_text("locale, key or error"),
            );
        });
        egui::ScrollArea::vertical()
            .id_salt("strings_lists")
            .auto_shrink(false)
            .show(ui, |ui| {
                let missing = filter_missing(&report, &self.filter);
                if !report.missing.is_empty() {
                    ui.strong(format!("Missing ({} shown)", missing.len()));
                    for index in missing {
                        let (locale, key) = &report.missing[index];
                        ui.monospace(format!("{locale}  {key}"));
                    }
                }
                let errors = filter_format_errors(&report, &self.filter);
                if !report.format_errors.is_empty() {
                    ui.add_space(6.0);
                    ui.strong(format!("Format errors ({} shown)", errors.len()));
                    for index in errors {
                        let (locale, key, error) = &report.format_errors[index];
                        ui.monospace(format!("{locale}  {key}"));
                        ui.colored_label(ui.visuals().error_fg_color, format!("    {error}"));
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> StringsReport {
        StringsReport {
            locale: "tr".to_owned(),
            missing: vec![
                ("tr".to_owned(), "ui.war".to_owned()),
                ("tr".to_owned(), "ui.peace".to_owned()),
            ],
            format_errors: vec![(
                "tr".to_owned(),
                "event.plague.title".to_owned(),
                "unknown variable `$name`".to_owned(),
            )],
        }
    }

    #[test]
    fn lists_filter_by_locale_key_and_error() {
        let report = report();
        assert_eq!(filter_missing(&report, ""), [0, 1]);
        assert_eq!(filter_missing(&report, "PEACE"), [1]);
        assert_eq!(filter_format_errors(&report, "$name"), [0]);
        assert!(filter_format_errors(&report, "nothing").is_empty());
    }

    #[test]
    fn an_empty_report_is_clean() {
        assert!(StringsReport::default().is_clean());
        assert!(!report().is_clean());
    }
}
