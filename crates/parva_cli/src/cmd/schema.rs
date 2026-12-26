//! `schema`: print the published schemas.
//!
//! - `schema content`: the JSON Schema of a content file, for editors and
//!   agents writing content (needs the game);
//! - `schema output <command>`: the JSON Schema of the document `<command>`
//!   prints with `--format json`;
//! - `schema errors`: the error code catalogue, the exit codes, and the content
//!   diagnostic codes;
//! - `schema docs`: the documentation of the game's content kinds and of the
//!   commands, machine readable (needs the game);
//! - `schema rules`: the rule dictionary: scopes, tables, columns, functions,
//!   operators and ceilings of the rule language for this game (needs the game).

use clap::{Args, Subcommand, ValueEnum};
use parva_rules::Vocabulary;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};

use super::bake_map::BakeMapResult;
use super::bench::BenchResult;
use super::bisect::BisectResult;
use super::capabilities::{self, CapabilitiesResult, CommandDoc};
use super::diff::DiffResult;
use super::explain::ExplainResult;
use super::gen_map::GenMapResult;
use super::inspect::InspectResult;
use super::lab::{LabCompareResult, LabReportResult, LabRunResult};
use super::mcp::McpResult;
use super::query::QueryOut;
use super::replay::ReplayResult;
use super::run::RunResult;
use super::save_dump::SaveDumpResult;
use super::test_rules::TestRulesResult;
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
    /// The documentation of the content kinds and the commands.
    Docs,
    /// The rule dictionary of the game.
    Rules,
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
    /// `test-rules`.
    TestRules,
    /// `capabilities`.
    Capabilities,
    /// `schema`.
    Schema,
    /// `bench`.
    Bench,
    /// `bake-map`.
    BakeMap,
    /// `save-dump`.
    SaveDump,
    /// `gen-map`.
    GenMap,
    /// `lab run`.
    LabRun,
    /// `lab report`.
    LabReport,
    /// `lab compare`.
    LabCompare,
    /// `mcp`, when it cannot start.
    Mcp,
}

impl OutputCommand {
    /// Every command with a schema.
    pub const ALL: [OutputCommand; 19] = [
        OutputCommand::Run,
        OutputCommand::Validate,
        OutputCommand::Replay,
        OutputCommand::Bisect,
        OutputCommand::Inspect,
        OutputCommand::Query,
        OutputCommand::Diff,
        OutputCommand::Explain,
        OutputCommand::TestRules,
        OutputCommand::Capabilities,
        OutputCommand::Schema,
        OutputCommand::Bench,
        OutputCommand::BakeMap,
        OutputCommand::SaveDump,
        OutputCommand::GenMap,
        OutputCommand::LabRun,
        OutputCommand::LabReport,
        OutputCommand::LabCompare,
        OutputCommand::Mcp,
    ];

    /// The command's name, as its documents carry it: a subcommand is joined to
    /// its command by `-` (`lab-run` is `lab run`).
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
            OutputCommand::TestRules => "test-rules",
            OutputCommand::Capabilities => "capabilities",
            OutputCommand::Schema => "schema",
            OutputCommand::Bench => "bench",
            OutputCommand::BakeMap => "bake-map",
            OutputCommand::SaveDump => "save-dump",
            OutputCommand::GenMap => "gen-map",
            OutputCommand::LabRun => "lab-run",
            OutputCommand::LabReport => "lab-report",
            OutputCommand::LabCompare => "lab-compare",
            OutputCommand::Mcp => "mcp",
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
        OutputCommand::TestRules => schemars::schema_for!(Envelope<TestRulesResult>),
        OutputCommand::Capabilities => schemars::schema_for!(Envelope<CapabilitiesResult>),
        OutputCommand::Schema => schemars::schema_for!(Envelope<SchemaResult>),
        OutputCommand::Bench => schemars::schema_for!(Envelope<BenchResult>),
        OutputCommand::BakeMap => schemars::schema_for!(Envelope<BakeMapResult>),
        OutputCommand::SaveDump => schemars::schema_for!(Envelope<SaveDumpResult>),
        OutputCommand::GenMap => schemars::schema_for!(Envelope<GenMapResult>),
        OutputCommand::LabRun => schemars::schema_for!(Envelope<LabRunResult>),
        OutputCommand::LabReport => schemars::schema_for!(Envelope<LabReportResult>),
        OutputCommand::LabCompare => schemars::schema_for!(Envelope<LabCompareResult>),
        OutputCommand::Mcp => schemars::schema_for!(Envelope<McpResult>),
    };
    serde_json::to_value(&schema).unwrap_or(Value::Null)
}

/// Result of `schema`.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct SchemaResult {
    /// `content`, `output:<command>`, `errors`, `docs` or `rules`.
    pub target: String,
    /// The schema, for `errors` the catalogues, for `docs` and `rules` the
    /// documentation.
    pub document: Value,
    /// The same documentation as Markdown, for text output.
    #[serde(skip)]
    markdown: Option<String>,
}

impl Render for SchemaResult {
    fn text(&self) -> String {
        match &self.markdown {
            Some(markdown) => markdown.clone(),
            None => serde_json::to_string_pretty(&self.document).unwrap_or_default(),
        }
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

fn command_markdown(commands: &[CommandDoc], level: usize, out: &mut String) {
    for command in commands {
        out.push_str(&format!(
            "\n{} `{}`\n\n{}\n",
            "#".repeat(level),
            command.name,
            command.about
        ));
        if !command.arguments.is_empty() {
            out.push('\n');
        }
        for argument in &command.arguments {
            let mut shown = argument
                .flag
                .clone()
                .unwrap_or_else(|| format!("<{}>", argument.name));
            if let (Some(value), Some(_)) = (&argument.value, &argument.flag) {
                shown.push_str(&format!(" <{value}>"));
            }
            out.push_str(&format!(
                "- `{shown}`: {}\n",
                argument.help.as_deref().unwrap_or("")
            ));
        }
        command_markdown(&command.subcommands, level + 1, out);
    }
}

fn docs_result(game: &dyn Game) -> Result<SchemaResult, CliError> {
    let compiler = game
        .content_compiler()
        .map_err(|error| CliError::new(codes::GAME_SETUP, format!("content compiler: {error}")))?;
    let kinds = compiler.kinds().describe_all();
    let commands = capabilities::commands();
    let mut markdown = String::from("# Content kinds\n");
    for kind in &kinds {
        markdown.push('\n');
        markdown.push_str(&kind.to_markdown());
    }
    markdown.push_str("\n# Commands\n");
    command_markdown(&commands, 2, &mut markdown);
    let document = json!({
        "content_kinds": kinds.iter().map(parva_content::KindDoc::to_json).collect::<Vec<_>>(),
        "commands": serde_json::to_value(&commands).unwrap_or(Value::Null),
    });
    Ok(SchemaResult {
        target: "docs".to_owned(),
        document,
        markdown: Some(markdown),
    })
}

fn rules_document(vocabulary: &Vocabulary) -> Value {
    json!({
        "scopes": vocabulary.scopes.iter().map(|scope| json!({
            "name": scope.name,
            "table": scope.table,
        })).collect::<Vec<_>>(),
        "tables": vocabulary.tables.iter().map(|table| json!({
            "name": table.name,
            "columns": table.columns.iter().map(|column| json!({
                "name": column.name,
                "type": column.ty,
                "readable": column.readable,
                "writable": column.writable,
                "derived": column.derived,
                "relation": column.relation,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "writes_declared": vocabulary.writes_declared,
        "modifier_keys": vocabulary.modifier_keys.iter().map(|key| json!({
            "name": key.name,
            "target": key.target,
            "min": key.min,
            "max": key.max,
        })).collect::<Vec<_>>(),
        "functions": vocabulary.functions.iter().map(|function| json!({
            "name": function.name,
            "signature": function.signature,
            "returns": function.returns,
            "description": function.description,
            "example": function.example,
        })).collect::<Vec<_>>(),
        "operators": vocabulary.operators.iter().map(|operator| json!({
            "symbol": operator.symbol,
            "meaning": operator.meaning,
        })).collect::<Vec<_>>(),
        "limits": vocabulary.limits.iter().map(|limit| json!({
            "name": limit.name,
            "value": limit.value,
            "meaning": limit.meaning,
        })).collect::<Vec<_>>(),
    })
}

fn rules_result(game: &dyn Game) -> Result<SchemaResult, CliError> {
    let compiler = game
        .content_compiler()
        .map_err(|error| CliError::new(codes::GAME_SETUP, format!("content compiler: {error}")))?;
    let vocabulary = parva_rules::vocabulary(compiler.rules());
    Ok(SchemaResult {
        target: "rules".to_owned(),
        document: rules_document(&vocabulary),
        markdown: Some(vocabulary.to_markdown()),
    })
}

fn requires_game(target: &str) -> CliError {
    CliError::new(
        codes::USAGE_REQUIRES_GAME,
        format!("`schema {target}` describes a game; run it through the game's binary"),
    )
}

fn data(target: String, document: Value) -> Done<SchemaResult> {
    Done::ok(SchemaResult {
        target,
        document,
        markdown: None,
    })
}

fn documented(
    game: Option<&dyn Game>,
    target: &str,
    build: fn(&dyn Game) -> Result<SchemaResult, CliError>,
) -> Done<SchemaResult> {
    match game.ok_or_else(|| requires_game(target)).and_then(build) {
        Ok(result) => Done::ok(result),
        Err(error) => Done::failed(error),
    }
}

/// Runs `schema`; `game` is `None` in the game-independent `parva` binary.
pub fn run(game: Option<&dyn Game>, args: &SchemaArgs) -> Done<SchemaResult> {
    match &args.target {
        SchemaTarget::Content => {
            let Some(game) = game else {
                return Done::failed(requires_game("content"));
            };
            match game.content_compiler() {
                Ok(compiler) => data("content".to_owned(), compiler.kinds().export()),
                Err(error) => Done::failed(CliError::new(
                    codes::GAME_SETUP,
                    format!("content compiler: {error}"),
                )),
            }
        }
        SchemaTarget::Output { command } => data(
            format!("output:{}", command.name()),
            output_schema(*command),
        ),
        SchemaTarget::Errors => data("errors".to_owned(), errors_document()),
        SchemaTarget::Docs => documented(game, "docs", docs_result),
        SchemaTarget::Rules => documented(game, "rules", rules_result),
    }
}
