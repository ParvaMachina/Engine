//! The translation files of the content layers, checked for `validate`.
//!
//! The files are Fluent sources under `<layer>/l10n/<locale>/**/*.ftl` or
//! `<layer>/l10n/<locale>.ftl`, read layer by layer in name order, so a later
//! layer replaces a message of an earlier one (the layout and the ceilings the
//! client uses). Every file is input: it is read through the content crate's
//! file source, links are refused and sizes and counts are bounded.

use std::collections::BTreeSet;

use parva_content::vfs::{EntryKind, FsError};
use parva_content::{DiskSource, FileSource, VPath};
use parva_l10n::{DiagKind, L10nDiag, Locale, Localization, check};

use super::DiagnosticOut;
use crate::codes::{self, DiagnosticCode};
use crate::game::ContentLayer;

const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_FILES: usize = 1024;
const MAX_DEPTH: usize = 6;
const MAX_ENTRIES: usize = 4096;
/// The most findings about the files themselves that are listed.
const MAX_ISSUES: usize = 100;
/// The most message names a warning lists.
const LISTED_NAMES: usize = 10;

/// What the translations of the layers hold.
pub(crate) struct Translations {
    /// Findings, in the order found.
    pub(crate) diagnostics: Vec<DiagnosticOut>,
    /// The names (`key` and `key.attribute`) the base locale defines; `None`
    /// when the layers hold no translation at all.
    pub(crate) base_names: Option<BTreeSet<String>>,
}

struct Source {
    locale: Locale,
    layer: String,
    path: String,
    text: String,
}

#[derive(Default)]
struct Reader {
    sources: Vec<Source>,
    diagnostics: Vec<DiagnosticOut>,
    files: usize,
    bytes: u64,
    stop: bool,
}

fn finding(code: DiagnosticCode, file: Option<String>, message: String) -> DiagnosticOut {
    DiagnosticOut {
        code: code.code.to_owned(),
        severity: code.severity.to_owned(),
        message,
        file,
        line: None,
        column: None,
        help: None,
    }
}

impl Reader {
    fn unreadable(&mut self, layer: &str, path: &str, message: impl std::fmt::Display) {
        if self.diagnostics.len() < MAX_ISSUES {
            self.diagnostics.push(finding(
                codes::L10N_UNREADABLE,
                None,
                format!("{layer}/{path}: {message}"),
            ));
        }
    }

    fn list(
        &mut self,
        source: &DiskSource,
        layer: &str,
        dir: &VPath,
    ) -> Vec<(VPath, String, EntryKind)> {
        let mut entries = match source.list_dir(dir, MAX_ENTRIES) {
            Ok(entries) => entries,
            // A layer without translations.
            Err(FsError::NotFound(_)) => return Vec::new(),
            Err(error) => {
                self.unreadable(layer, dir.as_str(), error);
                return Vec::new();
            }
        };
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let mut listed = Vec::with_capacity(entries.len());
        for entry in entries {
            match dir.join(&entry.name) {
                Ok(path) => listed.push((path, entry.name, entry.kind)),
                Err(error) => self.unreadable(layer, dir.as_str(), error),
            }
        }
        listed
    }

    fn layer(&mut self, layer: &ContentLayer) {
        // A layer directory that does not open is the content build's finding.
        let Ok(source) = DiskSource::new(&layer.path) else {
            return;
        };
        let Ok(root) = VPath::parse("l10n") else {
            return;
        };
        self.files = 0;
        for (path, name, kind) in self.list(&source, &layer.name, &root) {
            if self.stop {
                return;
            }
            match kind {
                EntryKind::Dir => match Locale::parse(&name) {
                    Ok(locale) => self.directory(&source, &layer.name, &path, &locale, 1),
                    Err(error) => self.unreadable(&layer.name, path.as_str(), error),
                },
                EntryKind::File => {
                    let Some(tag) = name.strip_suffix(".ftl") else {
                        continue;
                    };
                    match Locale::parse(tag) {
                        Ok(locale) => self.file(&source, &layer.name, &path, &locale),
                        Err(error) => self.unreadable(&layer.name, path.as_str(), error),
                    }
                }
                EntryKind::Symlink => {
                    self.unreadable(&layer.name, path.as_str(), "symbolic links are not allowed");
                }
                EntryKind::Other => {
                    self.unreadable(
                        &layer.name,
                        path.as_str(),
                        "not a regular file or directory",
                    );
                }
            }
        }
    }

    fn directory(
        &mut self,
        source: &DiskSource,
        layer: &str,
        dir: &VPath,
        locale: &Locale,
        depth: usize,
    ) {
        if depth > MAX_DEPTH {
            self.unreadable(
                layer,
                dir.as_str(),
                format!("directories nest more than {MAX_DEPTH} deep"),
            );
            return;
        }
        for (path, name, kind) in self.list(source, layer, dir) {
            if self.stop {
                return;
            }
            match kind {
                EntryKind::Dir => self.directory(source, layer, &path, locale, depth + 1),
                EntryKind::File if name.ends_with(".ftl") => {
                    self.file(source, layer, &path, locale);
                }
                EntryKind::File => {}
                EntryKind::Symlink => {
                    self.unreadable(layer, path.as_str(), "symbolic links are not allowed");
                }
                EntryKind::Other => {
                    self.unreadable(layer, path.as_str(), "not a regular file or directory");
                }
            }
        }
    }

    fn file(&mut self, source: &DiskSource, layer: &str, path: &VPath, locale: &Locale) {
        if self.files >= MAX_FILES {
            self.unreadable(
                layer,
                path.as_str(),
                format!("more than {MAX_FILES} translation files in the layer"),
            );
            self.stop = true;
            return;
        }
        let remaining = MAX_TOTAL_BYTES.saturating_sub(self.bytes);
        let bytes = match source.read_file(path, MAX_FILE_BYTES.min(remaining)) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.stop = matches!(error, FsError::TooLarge { .. }) && remaining < MAX_FILE_BYTES;
                self.unreadable(layer, path.as_str(), error);
                return;
            }
        };
        self.files += 1;
        self.bytes += bytes.len() as u64;
        let Ok(text) = String::from_utf8(bytes) else {
            self.unreadable(layer, path.as_str(), "the file is not valid UTF-8");
            return;
        };
        self.sources.push(Source {
            locale: locale.clone(),
            layer: layer.to_owned(),
            path: path.as_str().to_owned(),
            text: text.trim_start_matches('\u{feff}').to_owned(),
        });
    }
}

fn source_finding(diagnostic: &L10nDiag) -> DiagnosticOut {
    let code = match diagnostic.kind {
        DiagKind::Syntax => codes::L10N_SYNTAX,
        DiagKind::Markup => codes::L10N_MARKUP,
    };
    let mut out = finding(
        code,
        Some(format!("{}/{}", diagnostic.layer, diagnostic.path)),
        diagnostic.message.clone(),
    );
    out.line = Some(diagnostic.line);
    out.column = Some(diagnostic.col);
    out
}

fn listed(names: &[String]) -> String {
    let shown = names
        .iter()
        .take(LISTED_NAMES)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    match names.len().saturating_sub(LISTED_NAMES) {
        0 => shown,
        more => format!("{shown} (and {more} more)"),
    }
}

/// Whether `locale` is `base` or a regional variant of it, which is partial on
/// purpose.
fn varies(locale: &Locale, base: &Locale) -> bool {
    std::iter::successors(Some(locale.clone()), Locale::parent).any(|at| at == *base)
}

/// Reads and checks the translations of `layers` against the base locale
/// `base_tag`.
pub(crate) fn read(layers: &[ContentLayer], base_tag: &str) -> Translations {
    let mut reader = Reader::default();
    for layer in layers {
        reader.layer(layer);
    }
    let Reader {
        sources,
        mut diagnostics,
        ..
    } = reader;
    if sources.is_empty() {
        return Translations {
            diagnostics,
            base_names: None,
        };
    }
    let base = match Locale::parse(base_tag) {
        Ok(base) => base,
        Err(error) => {
            diagnostics.push(finding(
                codes::L10N_UNREADABLE,
                None,
                format!("the game's base locale: {error}"),
            ));
            return Translations {
                diagnostics,
                base_names: None,
            };
        }
    };

    // Every source once, for the findings and for the names of the base locale.
    let mut all = Localization::new(base.clone(), &[]);
    let mut locales = BTreeSet::new();
    for source in &sources {
        let found = all.add_source(&source.locale, &source.layer, &source.path, &source.text);
        diagnostics.extend(found.iter().map(source_finding));
        locales.insert(source.locale.clone());
    }
    diagnostics.extend(all.over_limit().iter().map(source_finding));
    let base_names = check(&all, &Localization::new(base.clone(), &[]), &[]).missing_in_other;

    for locale in locales.iter().filter(|locale| **locale != base) {
        let mut other = Localization::new(base.clone(), std::slice::from_ref(locale));
        let chain: Vec<Locale> =
            std::iter::successors(Some(locale.clone()), Locale::parent).collect();
        for source in &sources {
            if source.locale != base && chain.contains(&source.locale) {
                other.add_source(&source.locale, &source.layer, &source.path, &source.text);
            }
        }
        let report = check(&all, &other, &[]);
        if !report.missing_in_other.is_empty() && !varies(locale, &base) {
            diagnostics.push(finding(
                codes::L10N_UNTRANSLATED,
                None,
                format!(
                    "locale `{}` lacks {} message(s) of `{}`: {}",
                    locale.as_str(),
                    report.missing_in_other.len(),
                    base.as_str(),
                    listed(&report.missing_in_other)
                ),
            ));
        }
        if !report.extra_in_other.is_empty() {
            diagnostics.push(finding(
                codes::L10N_UNKNOWN_MESSAGE,
                None,
                format!(
                    "locale `{}` has {} message(s) `{}` lacks: {}",
                    locale.as_str(),
                    report.extra_in_other.len(),
                    base.as_str(),
                    listed(&report.extra_in_other)
                ),
            ));
        }
    }
    Translations {
        diagnostics,
        base_names: Some(base_names.into_iter().collect()),
    }
}
