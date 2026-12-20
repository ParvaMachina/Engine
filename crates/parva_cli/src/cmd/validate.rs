//! `validate`: compile the content and report every problem.
//!
//! The content is built exactly as a run builds it, so what validates here
//! loads there: after it compiles, the game checks that it can start a game from
//! it ([`Game::check_setup`]). Errors fail the command (exit 4); warnings (layer
//! conflicts, an unusable build cache, a layer with no content file) are
//! reported and do not, unless `--warnings-as-errors` says otherwise.

use clap::Args;
use parva_content::vfs::EntryKind;
use parva_content::{Diagnostics, DiskSource, FileSource, VPath, Vfs};
use schemars::JsonSchema;
use serde::Serialize;

use super::{ContentArgs, ContentInfo, DiagnosticOut, GameInfo, content_layers};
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

fn count(diagnostics: &Diagnostics) -> (u32, u32) {
    let errors = u32::try_from(diagnostics.error_count()).unwrap_or(u32::MAX);
    let warnings = u32::try_from(diagnostics.warnings().count()).unwrap_or(u32::MAX);
    (errors, warnings)
}

/// Directory nesting and entries `holds_content_file` looks through before it
/// gives up (and assumes the layer has content): the content loader enforces its
/// own, larger ceilings and reports a layer that breaks them.
const SCAN_DEPTH: usize = 32;
const SCAN_ENTRIES: usize = 10_000;

/// Whether `dir` or a directory below it holds a `.json` or `.jsonc` file, the
/// files the content loader reads. A directory it cannot read, or a layer too big
/// to look through, counts as holding one: the build reports such a layer itself.
fn holds_content_file(source: &DiskSource, dir: &VPath, depth: usize, budget: &mut usize) -> bool {
    let Ok(entries) = source.list_dir(dir, *budget) else {
        return true;
    };
    *budget = budget.saturating_sub(entries.len());
    for entry in &entries {
        match entry.kind {
            EntryKind::File if entry.name.ends_with(".jsonc") || entry.name.ends_with(".json") => {
                return true;
            }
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
                    "layer `{}` ({}) holds no `.json` or `.jsonc` file",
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

    match compiler.build(&vfs) {
        Ok(build) => {
            let (_, compiler_warnings) = count(&build.warnings);
            let mut diagnostics = DiagnosticOut::all(&build.warnings);
            let empty = empty_layer_warnings(&layers);
            let warnings =
                compiler_warnings.saturating_add(u32::try_from(empty.len()).unwrap_or(u32::MAX));
            diagnostics.extend(empty);
            let setup = setup_errors(game, &build.db);
            let errors = u32::try_from(setup.len()).unwrap_or(u32::MAX);
            diagnostics.extend(setup);
            let strict_failure = errors == 0 && args.warnings_as_errors && warnings > 0;
            let result = ValidateResult {
                game: GameInfo::of(game),
                valid: errors == 0 && !strict_failure,
                errors,
                warnings,
                diagnostics,
                content: Some(ContentInfo::of(&build.db)),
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
                        format!(
                            "content has {warnings} warning(s) and --warnings-as-errors is set"
                        ),
                    ),
                )
            } else {
                Done::ok(result)
            }
        }
        Err(error) => {
            let diagnostics = error.diagnostics();
            let (errors, warnings) = count(diagnostics);
            let result = ValidateResult {
                game: GameInfo::of(game),
                valid: false,
                errors,
                warnings,
                diagnostics: DiagnosticOut::all(diagnostics),
                content: None,
            };
            Done::failed_with(
                result,
                CliError::new(
                    codes::CONTENT_INVALID,
                    format!("content has {errors} error(s)"),
                ),
            )
        }
    }
}
