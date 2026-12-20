//! `validate`: compile the content and report every problem.
//!
//! The content is built exactly as a run builds it, so what validates here
//! loads there. Errors fail the command (exit 4); warnings (layer conflicts,
//! an unusable build cache) are reported and do not, unless
//! `--warnings-as-errors` says otherwise.

use clap::Args;
use parva_content::{Diagnostics, DiskSource, Vfs};
use schemars::JsonSchema;
use serde::Serialize;

use super::{ContentArgs, ContentInfo, DiagnosticOut, GameInfo, content_layers};
use crate::codes;
use crate::game::Game;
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
    let mut vfs = Vfs::new();
    for layer in content_layers(game, &args.content) {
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
            let (errors, warnings) = count(&build.warnings);
            let strict_failure = args.warnings_as_errors && warnings > 0;
            let result = ValidateResult {
                game: GameInfo::of(game),
                valid: !strict_failure,
                errors,
                warnings,
                diagnostics: DiagnosticOut::all(&build.warnings),
                content: Some(ContentInfo::of(&build.db)),
            };
            if strict_failure {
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
