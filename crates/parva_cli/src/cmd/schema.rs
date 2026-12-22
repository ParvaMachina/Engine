//! `schema`: print the published schemas.
//!
//! - `schema content`: the JSON Schema of a content file, for editors and
//!   agents writing content (needs the game);
//! - `schema output <command>`: the JSON Schema of the document `<command>`
//!   prints with `--format json`;
//! - `schema errors`: the error code catalogue, the exit codes, and the content
//!   diagnostic codes.

use clap::{Args, Subcommand, ValueEnum};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};

use super::bake_map::BakeMapResult;
use super::bench::BenchResult;
use super::bisect::BisectResult;
use super::diff::DiffResult;
use super::explain::ExplainResult;
use super::inspect::InspectResult;
use super::query::QueryOut;
use super::replay::ReplayResult;
use super::run::RunResult;
use super::save_dump::SaveDumpResult;
use super::validate::ValidateResult;
use crate::codes;
use crate::exit;
use crate::game::Game;
use crate::output::{CliError, Done, Envelope, Render};

/// Arguments of `schema`.
#[derive(Args, Clone, Debug)]
pub struct SchemaArgs {
    /// What to print.
    #[command(subcommand)]
    pub target: SchemaTarget,
}

/// What to print.
#[derive(Subcommand, Clone, Debug)]
pub enum SchemaTarget {
    /// The JSON Schema of a content file.
    Content,
    /// The JSON Schema of a command's `--format json` output.
    Output {
        /// The command.
        #[arg(value_enum)]
        command: OutputCommand,
    },
    /// The error code catalogue and the exit codes.
    Errors,
}

/// The commands whose output has a published schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub enum OutputCommand {
    /// `run`.
    Run,
    /// `validate`.
    Validate,
    /// `replay`.
    Replay,
    /// `bisect`.
    Bisect,
    /// `inspect`.
    Inspect,
    /// `query`.
    Query,
    /// `diff`.
    Diff,
    /// `explain`.
    Explain,
    /// `schema`.
    Schema,
    /// `bench`.
    Bench,
    /// `bake-map`.
    BakeMap,
    /// `save-dump`.
    SaveDump,
}

impl OutputCommand {
    /// Every command with a schema.
    pub const ALL: [OutputCommand; 12] = [
        OutputCommand::Run,
        OutputCommand::Validate,
        OutputCommand::Replay,
        OutputCommand::Bisect,
        OutputCommand::Inspect,
        OutputCommand::Query,
        OutputCommand::Diff,
        OutputCommand::Explain,
        OutputCommand::Schema,
        OutputCommand::Bench,
        OutputCommand::BakeMap,
        OutputCommand::SaveDump,
    ];

    /// The command's name on the command line.
    pub fn name(self) -> &'static str {
        match self {
            OutputCommand::Run => "run",
            OutputCommand::Validate => "validate",
            OutputCommand::Replay => "replay",
            OutputCommand::Bisect => "bisect",
            OutputCommand::Inspect => "inspect",
            OutputCommand::Query => "query",
            OutputCommand::Diff => "diff",
            OutputCommand::Explain => "explain",
            OutputCommand::Schema => "schema",
            OutputCommand::Bench => "bench",
            OutputCommand::BakeMap => "bake-map",
            OutputCommand::SaveDump => "save-dump",
        }
    }
}

/// The JSON Schema of the document `command` prints with `--format json`.
pub fn output_schema(command: OutputCommand) -> Value {
    let schema = match command {
        OutputCommand::Run => schemars::schema_for!(Envelope<RunResult>),
        OutputCommand::Validate => schemars::schema_for!(Envelope<ValidateResult>),
        OutputCommand::Replay => schemars::schema_for!(Envelope<ReplayResult>),
        OutputCommand::Bisect => schemars::schema_for!(Envelope<BisectResult>),
        OutputCommand::Inspect => schemars::schema_for!(Envelope<InspectResult>),
        OutputCommand::Query => schemars::schema_for!(Envelope<QueryOut>),
        OutputCommand::Diff => schemars::schema_for!(Envelope<DiffResult>),
        OutputCommand::Explain => schemars::schema_for!(Envelope<ExplainResult>),
        OutputCommand::Schema => schemars::schema_for!(Envelope<SchemaResult>),
        OutputCommand::Bench => schemars::schema_for!(Envelope<BenchResult>),
        OutputCommand::BakeMap => schemars::schema_for!(Envelope<BakeMapResult>),
        OutputCommand::SaveDump => schemars::schema_for!(Envelope<SaveDumpResult>),
    };
    serde_json::to_value(&schema).unwrap_or(Value::Null)
}

/// Result of `schema`.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct SchemaResult {
    /// `content`, `output:<command>` or `errors`.
    pub target: String,
    /// The schema, or for `errors` the catalogues.
    pub document: Value,
}

impl Render for SchemaResult {
    fn text(&self) -> String {
        serde_json::to_string_pretty(&self.document).unwrap_or_default()
    }
}

fn errors_document() -> Value {
    json!({
        "unparsed_command": "a command line that does not parse is reported with the `command` it was aimed at, or `parse` when no command could be told",
        "errors": codes::CATALOGUE.iter().map(|entry| json!({
            "code": entry.code,
            "exit_code": entry.exit,
            "summary": entry.summary,
        })).collect::<Vec<_>>(),
        "exit_codes": exit::DOCUMENTED.iter().map(|(code, name, meaning)| json!({
            "exit_code": code,
            "name": name,
            "meaning": meaning,
        })).collect::<Vec<_>>(),
        "validate_diagnostics": codes::DIAGNOSTICS.iter().map(|entry| json!({
            "code": entry.code,
            "severity": entry.severity,
            "summary": entry.summary,
        })).collect::<Vec<_>>(),
        "content_diagnostics": parva_content::catalogue().iter().map(|(code, summary)| json!({
            "code": code,
            "summary": summary,
        })).collect::<Vec<_>>(),
    })
}

/// Runs `schema`; `game` is `None` in the game-independent `parva` binary.
pub fn run(game: Option<&dyn Game>, args: &SchemaArgs) -> Done<SchemaResult> {
    match &args.target {
        SchemaTarget::Content => {
            let Some(game) = game else {
                return Done::failed(CliError::new(
                    codes::USAGE_REQUIRES_GAME,
                    "`schema content` describes a game's content kinds; run it through the game's binary",
                ));
            };
            match game.content_compiler() {
                Ok(compiler) => Done::ok(SchemaResult {
                    target: "content".to_owned(),
                    document: compiler.kinds().export(),
                }),
                Err(error) => Done::failed(CliError::new(
                    codes::GAME_SETUP,
                    format!("content compiler: {error}"),
                )),
            }
        }
        SchemaTarget::Output { command } => Done::ok(SchemaResult {
            target: format!("output:{}", command.name()),
            document: output_schema(*command),
        }),
        SchemaTarget::Errors => Done::ok(SchemaResult {
            target: "errors".to_owned(),
            document: errors_document(),
        }),
    }
}
