//! `validate`: compile the content and report every problem.
//!
//! The content is built exactly as a run builds it, so what validates here
//! loads there: after it compiles, the game checks that it can start a game from
//! it ([`Game::check_setup`]). The translation files of the layers are checked
//! too: their syntax and markup, the locales against the base locale
//! ([`Game::base_locale`]) and the text keys of the content against the base
//! locale's messages (a missing one is an error). Errors fail the command (exit 4); warnings (layer
//! conflicts, an unusable build cache, a layer with no content file, missing
//! translations) are reported and do not, unless `--warnings-as-errors` says
//! otherwise.

use clap::Args;
use parva_content::vfs::EntryKind;
use parva_content::{DiskSource, FileSource, VPath, Vfs};
use schemars::JsonSchema;
use serde::Serialize;

use super::{ContentArgs, ContentInfo, DiagnosticOut, GameInfo, content_layers, translations};
use crate::codes;
use crate::game::{ContentLayer, Game};
use crate::output::{CliError, Done, Render};

/// Arguments of `validate`.
#[derive(Args, Clone, Debug)]
pub struct ValidateArgs {
    /// Content layers.
    #[command(flatten)]
    pub content: ContentArgs,
    /// Fail on warnings too.
    #[arg(long)]
    pub warnings_as_errors: bool,
}

/// Result of `validate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ValidateResult {
    /// The game.
    pub game: GameInfo,
    /// Whether the content is valid (and, with `--warnings-as-errors`, warning-free).
    pub valid: bool,
    /// Number of errors.
    pub errors: u32,
    /// Number of warnings.
    pub warnings: u32,
    /// Every finding, errors and warnings, in file order.
    pub diagnostics: Vec<DiagnosticOut>,
    /// What was loaded; absent when the content did not build.
    pub content: Option<ContentInfo>,
}

impl Render for ValidateResult {
    fn text(&self) -> String {
        let mut lines: Vec<String> = self
            .diagnostics
            .iter()
            .map(DiagnosticOut::line_text)
            .collect();
        lines.push(format!(
            "{}: {} error(s), {} warning(s)",
            if self.valid {
                "content is valid"
            } else {
                "content is not valid"
            },
            self.errors,
            self.warnings
        ));
        if let Some(content) = &self.content {
            let kinds: Vec<String> = content
                .kinds
                .iter()
                .map(|kind| format!("{} {}", kind.definitions, kind.kind))
                .collect();
            lines.push(format!(
                "layers [{}], {}; fingerprint {}",
                content.layers.join(", "),
                kinds.join(", "),
                content.fingerprint
            ));
        }
        lines.join("\n")
    }
}

/// Content that ships translations must define every text key in the base
/// locale: the compiler's warning about a missing one is an error here.
fn require_text_keys(diagnostics: &mut [DiagnosticOut]) {
    for diagnostic in diagnostics {
        if diagnostic.code == parva_content::diag::Code::MISSING_TEXT_KEY.as_str() {
            "error".clone_into(&mut diagnostic.severity);
        }
    }
}

/// The numbers of errors and warnings of `diagnostics`.
fn count(diagnostics: &[DiagnosticOut]) -> (u32, u32) {
    let errors = diagnostics.iter().filter(|d| d.severity == "error").count();
    let errors = u32::try_from(errors).unwrap_or(u32::MAX);
    let all = u32::try_from(diagnostics.len()).unwrap_or(u32::MAX);
    (errors, all.saturating_sub(errors))
}

/// Directory nesting and entries `holds_content_file` looks through before it
/// gives up (and assumes the layer has content): the content loader enforces its
/// own, larger ceilings and reports a layer that breaks them.
const SCAN_DEPTH: usize = 32;
const SCAN_ENTRIES: usize = 10_000;

/// Whether `dir` or a directory below it holds a file that changes something: a
/// `.json` or `.jsonc` file (the root `layer.jsonc` is only the manifest), or a
/// translation below `l10n`. The files below the root `ui/` count too, although
/// the content loader skips them: they are the interface of the layer, which a
/// client reads and `validate` does not check. A directory it cannot
/// read, or a layer too big to look through, counts as holding one: the build
/// reports such a layer itself.
fn holds_content_file(source: &DiskSource, dir: &VPath, depth: usize, budget: &mut usize) -> bool {
    let Ok(entries) = source.list_dir(dir, *budget) else {
        return true;
    };
    *budget = budget.saturating_sub(entries.len());
    let translations = dir.as_str() == "l10n" || dir.as_str().starts_with("l10n/");
    for entry in &entries {
        match entry.kind {
            EntryKind::File if dir.is_root() && entry.name == "layer.jsonc" => {}
            EntryKind::File if entry.name.ends_with(".jsonc") || entry.name.ends_with(".json") => {
                return true;
            }
            EntryKind::File if translations && entry.name.ends_with(".ftl") => return true,
            EntryKind::Dir if depth < SCAN_DEPTH => {
                let Ok(path) = dir.join(&entry.name) else {
                    return true;
                };
                if holds_content_file(source, &path, depth + 1, budget) {
                    return true;
                }
            }
            _ => {}
        }
        if *budget == 0 {
            return true;
        }
    }
    false
}

/// A warning for every layer without a content file: it changes nothing, which
/// is nearly always a wrong path or a forgotten file.
fn empty_layer_warnings(layers: &[ContentLayer]) -> Vec<DiagnosticOut> {
    layers
        .iter()
        .filter_map(|layer| {
            let source = DiskSource::new(&layer.path).ok()?;
            let mut budget = SCAN_ENTRIES;
            if holds_content_file(&source, &VPath::root(), 0, &mut budget) {
                return None;
            }
            Some(DiagnosticOut {
                code: codes::LAYER_EMPTY.code.to_owned(),
                severity: codes::LAYER_EMPTY.severity.to_owned(),
                message: format!(
                    "layer `{}` ({}) holds no content file (`.json`, `.jsonc` or translations)",
                    layer.name,
                    layer.path.display()
                ),
                file: None,
                line: None,
                column: None,
                help: Some("check the directory the layer points at, or drop the layer".to_owned()),
            })
        })
        .collect()
}

/// The game's own setup findings as error diagnostics.
fn setup_errors(game: &dyn Game, db: &parva_content::ContentDb) -> Vec<DiagnosticOut> {
    game.check_setup(db)
        .into_iter()
        .map(|finding| DiagnosticOut {
            code: codes::SETUP_INVALID.code.to_owned(),
            severity: codes::SETUP_INVALID.severity.to_owned(),
            message: finding.message,
            file: finding.location.as_ref().map(|at| at.file.clone()),
            line: finding.location.as_ref().map(|at| at.line),
            column: finding.location.as_ref().map(|at| at.column),
            help: finding.help,
        })
        .collect()
}

/// Runs `validate`.
pub fn run(game: &dyn Game, args: &ValidateArgs) -> Done<ValidateResult> {
    let compiler = match game.content_compiler() {
        Ok(compiler) => compiler,
        Err(error) => {
            return Done::failed(CliError::new(
                codes::GAME_SETUP,
                format!("content compiler: {error}"),
            ));
        }
    };
    let layers = content_layers(game, &args.content);
    let mut vfs = Vfs::new();
    for layer in &layers {
        let attached = DiskSource::new(&layer.path)
            .map_err(|error| error.to_string())
            .and_then(|source| {
                vfs.add_layer(layer.name.clone(), source)
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = attached {
            return Done::failed(CliError::new(
                codes::CONTENT_LAYER,
                format!("layer `{}` ({}): {error}", layer.name, layer.path.display()),
            ));
        }
    }

    let translations = translations::read(&layers, game.base_locale());
    let translated = translations.base_names.is_some();
    let compiler = match translations.base_names {
        Some(names) => compiler
            .with_text_key_check(move |key| names.contains(parva_l10n::message_id(key).as_ref())),
        None => compiler,
    };

    let (mut diagnostics, content) = match compiler.build(&vfs) {
        Ok(build) => {
            let mut diagnostics = DiagnosticOut::all(&build.warnings);
            diagnostics.extend(translations.diagnostics);
            diagnostics.extend(empty_layer_warnings(&layers));
            diagnostics.extend(setup_errors(game, &build.db));
            (diagnostics, Some(ContentInfo::of(&build.db)))
        }
        Err(error) => {
            let mut diagnostics = DiagnosticOut::all(error.diagnostics());
            diagnostics.extend(translations.diagnostics);
            (diagnostics, None)
        }
    };
    if translated {
        require_text_keys(&mut diagnostics);
    }
    let (errors, warnings) = count(&diagnostics);
    let strict_failure = errors == 0 && args.warnings_as_errors && warnings > 0;
    let result = ValidateResult {
        game: GameInfo::of(game),
        valid: errors == 0 && !strict_failure,
        errors,
        warnings,
        diagnostics,
        content,
    };
    if errors > 0 {
        Done::failed_with(
            result,
            CliError::new(
                codes::CONTENT_INVALID,
                format!("content has {errors} error(s)"),
            ),
        )
    } else if strict_failure {
        Done::failed_with(
            result,
            CliError::new(
                codes::CONTENT_INVALID,
                format!("content has {warnings} warning(s) and --warnings-as-errors is set"),
            ),
        )
    } else {
        Done::ok(result)
    }
}
