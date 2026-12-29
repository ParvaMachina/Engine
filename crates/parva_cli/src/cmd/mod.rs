//! The commands, their command lines, and what they share.
//!
//! Two binaries use them:
//!
//! - a game's binary calls [`run_game`]: `run`, `validate`, `replay`, `bisect`,
//!   `inspect`, `query`, `diff`, `explain`, `test-rules`, `capabilities`,
//!   `schema`, `bench`, `lab`, `mcp`, all of which need the game;
//! - the `parva` binary calls [`run_tools`]: `bake-map`, `gen-map`, `save-dump`
//!   and the game-independent parts of `schema`.
//!
//! Every command takes `--format text|json` (default `text`), never prompts,
//! and ends with a documented [exit code](crate::exit).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand, ValueEnum};
use parva_content::{ContentDb, Diagnostic, Diagnostics, DiskSource, Vfs};
use parva_save::{SaveError, SaveIdentity};
use parva_sim::{MAX_THREADS, Sim};
use schemars::JsonSchema;
use serde::Serialize;

use crate::codes;
use crate::exit;
use crate::game::{ContentLayer, Game};
use crate::guard::{Guarded, contain};
use crate::output::{CliError, Format, Io, emit, emit_error, hash_text, hex};

pub mod bake_map;
pub mod bench;
pub mod bisect;
pub mod capabilities;
pub(crate) mod cells;
mod columns;
pub mod diff;
pub mod explain;
pub mod explain_actor;
mod explain_events;
pub mod explain_why;
pub mod gen_map;
mod hosted;
pub mod inspect;
pub mod lab;
pub mod mcp;
mod mcp_child;
mod mcp_paths;
pub mod memory;
mod outputs;
mod playback;
pub mod query;
pub mod replay;
pub mod run;
pub mod save_dump;
pub mod schema;
mod settings;
mod state;
pub mod test_rules;
mod translations;
pub mod validate;

/// Options every command takes.
#[derive(Args, Clone, Debug)]
pub struct Global {
    /// How to print: for people, or one JSON document.
    #[arg(long, global = true, value_enum, default_value_t = Format::Text)]
    pub format: Format,
    /// Log level for diagnostics on stderr (`tracing`).
    #[arg(long, global = true, value_enum, default_value_t = LogLevel::Off)]
    pub log_level: LogLevel,
}

/// Log levels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum LogLevel {
    /// No logging.
    #[default]
    Off,
    /// Errors only.
    Error,
    /// Errors and warnings.
    Warn,
    /// Plus progress messages.
    Info,
    /// Plus detail.
    Debug,
    /// Everything.
    Trace,
}

impl LogLevel {
    fn level(self) -> Option<tracing::Level> {
        match self {
            LogLevel::Off => None,
            LogLevel::Error => Some(tracing::Level::ERROR),
            LogLevel::Warn => Some(tracing::Level::WARN),
            LogLevel::Info => Some(tracing::Level::INFO),
            LogLevel::Debug => Some(tracing::Level::DEBUG),
            LogLevel::Trace => Some(tracing::Level::TRACE),
        }
    }
}

/// Content layers named on the command line.
#[derive(Args, Clone, Debug, Default)]
pub struct ContentArgs {
    /// A content layer directory; repeat for more, base first. Without any, the
    /// game's default layers are used.
    #[arg(long = "content", value_name = "DIR")]
    pub content: Vec<PathBuf>,
}

/// The thread count of the commands that run a simulation.
#[derive(Args, Clone, Copy, Debug)]
pub struct ThreadsArgs {
    /// Threads the decide systems run on (1 to 256); the hashes do not depend on
    /// it.
    #[arg(
        long,
        value_name = "N",
        default_value_t = 1,
        value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_THREADS))
    )]
    pub threads: u32,
}

impl ThreadsArgs {
    /// Gives `sim` its worker threads.
    pub(crate) fn apply_to(self, sim: &mut Sim) -> Result<(), CliError> {
        sim.set_threads(self.threads)
            .map_err(|error| CliError::new(codes::INTERNAL, error.to_string()))
    }
}

/// The commands of a game's binary.
#[derive(Parser, Debug)]
#[command(about = "Run, check and debug a game headlessly", version)]
struct GameCli {
    #[command(flatten)]
    global: Global,
    /// Ends the command when its stdin ends. `mcp` gives it to the commands it
    /// starts, so that none outlives the server.
    #[arg(long, global = true, hide = true)]
    exit_on_stdin_eof: bool,
    #[command(subcommand)]
    command: GameCommand,
}

#[derive(Subcommand, Debug)]
enum GameCommand {
    /// Run the simulation without a window.
    Run(run::RunArgs),
    /// Compile the content and report every problem.
    Validate(validate::ValidateArgs),
    /// Re-run a replay and verify every recorded hash.
    Replay(replay::ReplayArgs),
    /// Find the first tick (and table, column, chunk or cell) where a replay diverges.
    Bisect(bisect::BisectArgs),
    /// Describe the tables, columns and systems of a save or a replay.
    Inspect(inspect::InspectArgs),
    /// Read the rows of a table, filtered with a rule-language condition.
    Query(query::QueryArgs),
    /// List what differs between two saves or replays, cell by cell.
    Diff(diff::DiffArgs),
    /// Explain an expression, a cell, its derivation or postings, the decisions of a tick or of an actor.
    Explain(explain::ExplainArgs),
    /// Run rule unit tests: conditions, values and effects against a small world.
    TestRules(test_rules::TestRulesArgs),
    /// List the commands, flags, schemas and codes of this binary.
    Capabilities(capabilities::CapabilitiesArgs),
    /// Print a published schema: content files, command output, error codes.
    Schema(schema::SchemaArgs),
    /// Time the simulation tick by tick.
    Bench(bench::BenchArgs),
    /// Measure many seeds of the game: the balance laboratory.
    Lab(lab::LabArgs),
    /// Serve the game to an agent over stdio (Model Context Protocol).
    Mcp(mcp::McpArgs),
}

/// The commands of the `parva` binary.
#[derive(Parser, Debug)]
#[command(about = "ParvaMachina engine tools", version)]
struct ToolCli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: ToolCommand,
}

#[derive(Subcommand, Debug)]
enum ToolCommand {
    /// Bake a map source directory into a map artifact.
    BakeMap(bake_map::BakeMapArgs),
    /// Generate a synthetic map of any province count and bake it.
    GenMap(gen_map::GenMapArgs),
    /// Print a save or replay file as JSON.
    SaveDump(save_dump::SaveDumpArgs),
    /// Print a published schema: command output and error codes.
    Schema(schema::SchemaArgs),
}

/// Runs a game binary's command line; returns the process exit code.
pub fn run_game<I, T>(game: &dyn Game, args: I, io: &mut Io<'_>) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let cli = match parse::<GameCli>(&args, &GAME_COMMANDS, io) {
        Ok(cli) => cli,
        Err(code) => return code,
    };
    if cli.exit_on_stdin_eof {
        mcp_child::exit_with_stdin();
    }
    let log_level = cli.global.log_level;
    init_logging(log_level);
    let format = cli.global.format;
    let name = match &cli.command {
        GameCommand::Run(_) => "run",
        GameCommand::Validate(_) => "validate",
        GameCommand::Replay(_) => "replay",
        GameCommand::Bisect(_) => "bisect",
        GameCommand::Inspect(_) => "inspect",
        GameCommand::Query(_) => "query",
        GameCommand::Diff(_) => "diff",
        GameCommand::Explain(_) => "explain",
        GameCommand::TestRules(_) => "test-rules",
        GameCommand::Capabilities(_) => "capabilities",
        GameCommand::Schema(_) => "schema",
        GameCommand::Bench(_) => "bench",
        GameCommand::Lab(args) => match args.command {
            lab::LabCommand::Run(_) => "lab-run",
            lab::LabCommand::Report(_) => "lab-report",
            lab::LabCommand::Compare(_) => "lab-compare",
        },
        GameCommand::Mcp(_) => "mcp",
    };
    contain(name, format, io, |io| {
        let game = &Guarded(game);
        match cli.command {
            GameCommand::Run(args) => emit("run", format, run::run(game, &args, log_level), io),
            GameCommand::Validate(args) => emit("validate", format, validate::run(game, &args), io),
            GameCommand::Replay(args) => emit("replay", format, replay::run(game, &args), io),
            GameCommand::Bisect(args) => emit("bisect", format, bisect::run(game, &args), io),
            GameCommand::Inspect(args) => emit("inspect", format, inspect::run(game, &args), io),
            GameCommand::Query(args) => emit("query", format, query::run(game, &args), io),
            GameCommand::Diff(args) => emit("diff", format, diff::run(game, &args), io),
            GameCommand::Explain(args) => emit("explain", format, explain::run(game, &args), io),
            GameCommand::TestRules(args) => {
                emit("test-rules", format, test_rules::run(game, &args), io)
            }
            GameCommand::Capabilities(args) => {
                emit("capabilities", format, capabilities::run(game, &args), io)
            }
            GameCommand::Schema(args) => emit("schema", format, schema::run(Some(game), &args), io),
            GameCommand::Bench(args) => emit("bench", format, bench::run(game, &args), io),
            GameCommand::Lab(args) => match args.command {
                lab::LabCommand::Run(args) => emit(name, format, lab::run(game, &args), io),
                lab::LabCommand::Report(args) => {
                    emit(name, format, lab::run_report(game, &args), io)
                }
                lab::LabCommand::Compare(args) => {
                    emit(name, format, lab::run_compare(game, &args), io)
                }
            },
            // Its commands are processes of their own; the server itself needs
            // nothing of the game.
            GameCommand::Mcp(args) => mcp::run(&args, format, io),
        }
    })
}

/// The commands of a game's binary, for naming the command of a usage error.
const GAME_COMMANDS: [&str; 14] = [
    "run",
    "validate",
    "replay",
    "bisect",
    "inspect",
    "query",
    "diff",
    "explain",
    "test-rules",
    "capabilities",
    "schema",
    "bench",
    "lab",
    "mcp",
];

/// The commands of the `parva` binary.
const TOOL_COMMANDS: [&str; 4] = ["bake-map", "gen-map", "save-dump", "schema"];

/// Runs the `parva` binary's command line; returns the process exit code.
pub fn run_tools<I, T>(args: I, io: &mut Io<'_>) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let cli = match parse::<ToolCli>(&args, &TOOL_COMMANDS, io) {
        Ok(cli) => cli,
        Err(code) => return code,
    };
    init_logging(cli.global.log_level);
    let format = cli.global.format;
    let name = match &cli.command {
        ToolCommand::BakeMap(_) => "bake-map",
        ToolCommand::GenMap(_) => "gen-map",
        ToolCommand::SaveDump(_) => "save-dump",
        ToolCommand::Schema(_) => "schema",
    };
    contain(name, format, io, |io| match cli.command {
        ToolCommand::BakeMap(args) => emit("bake-map", format, bake_map::run(&args), io),
        ToolCommand::GenMap(args) => emit("gen-map", format, gen_map::run(&args), io),
        ToolCommand::SaveDump(args) => emit("save-dump", format, save_dump::run(&args), io),
        ToolCommand::Schema(args) => emit("schema", format, schema::run(None, &args), io),
    })
}

/// Parses the command line. Help and version are printed and end the process
/// with `0`; a bad command line is reported as a usage error, in JSON when the
/// caller asked for JSON.
fn parse<P: Parser>(args: &[OsString], known: &[&str], io: &mut Io<'_>) -> Result<P, u8> {
    use clap::error::ErrorKind;
    match P::try_parse_from(args) {
        Ok(cli) => Ok(cli),
        Err(error) => match error.kind() {
            ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                let _ = write!(io.out, "{}", error.render());
                Err(exit::OK)
            }
            _ => {
                let format = format_from(args);
                let message = error.render().to_string();
                let message = message.trim_end().to_owned();
                Err(emit_error(
                    command_from(args, known),
                    format,
                    CliError::new(codes::USAGE_INVALID, message),
                    io,
                ))
            }
        },
    }
}

/// The command a command line that did not parse was aimed at: the first
/// argument that names one, else `parse`. `lab` only groups commands, which are
/// named after both words.
fn command_from<'a>(args: &[OsString], known: &[&'a str]) -> &'a str {
    let mut rest = args.iter().skip(1);
    let name = rest
        .find_map(|arg| known.iter().find(|name| arg.to_string_lossy() == **name))
        .copied();
    match name {
        Some("lab") => rest
            .find_map(|arg| match arg.to_str() {
                Some("run") => Some("lab-run"),
                Some("report") => Some("lab-report"),
                Some("compare") => Some("lab-compare"),
                _ => None,
            })
            .unwrap_or("parse"),
        None => "parse",
        Some(name) => name,
    }
}

/// The `--format` asked for on a command line that did not parse.
fn format_from(args: &[OsString]) -> Format {
    let mut previous_is_flag = false;
    for arg in args.iter().skip(1) {
        let text = arg.to_string_lossy();
        if text == "--format=json" || (previous_is_flag && text == "json") {
            return Format::Json;
        }
        previous_is_flag = text == "--format";
    }
    Format::Text
}

fn init_logging(level: LogLevel) {
    if let Some(level) = level.level() {
        // A second call in the same process (tests) finds the first subscriber
        // installed; that is fine.
        let _ = tracing_subscriber::fmt()
            .with_max_level(level)
            .with_writer(std::io::stderr)
            .try_init();
    }
}

// --- shared pieces of the results -------------------------------------------------

/// Which game produced a result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct GameInfo {
    /// The game's id.
    pub id: String,
    /// The game's version.
    pub version: String,
}

impl GameInfo {
    pub(crate) fn of(game: &dyn Game) -> GameInfo {
        GameInfo {
            id: game.id().to_owned(),
            version: game.version().to_owned(),
        }
    }
}

/// Definitions of one kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct KindCount {
    /// The kind.
    pub kind: String,
    /// How many definitions it has.
    pub definitions: u32,
}

/// What was loaded as content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ContentInfo {
    /// Semantic fingerprint (hex, 32 bytes): comments, whitespace and key order do not change it.
    pub fingerprint: String,
    /// Layer names, base first.
    pub layers: Vec<String>,
    /// Definitions per kind, in registration order.
    pub kinds: Vec<KindCount>,
    /// Layer conflicts found (reported by `validate`).
    pub conflicts: u32,
}

impl ContentInfo {
    pub(crate) fn of(db: &ContentDb) -> ContentInfo {
        ContentInfo {
            fingerprint: db.fingerprint().to_hex(),
            layers: db.layers().to_vec(),
            kinds: (0..db.kind_count())
                .filter_map(|index| db.kind_at(index))
                .map(|table| KindCount {
                    kind: table.name().to_owned(),
                    definitions: u32::try_from(table.len()).unwrap_or(u32::MAX),
                })
                .collect(),
            conflicts: u32::try_from(db.conflicts().len()).unwrap_or(u32::MAX),
        }
    }
}

/// One content diagnostic.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct DiagnosticOut {
    /// Stable code (`schema errors` lists them).
    pub code: String,
    /// `error` or `warning`.
    pub severity: String,
    /// What is wrong.
    pub message: String,
    /// `<layer>/<path>` of the file, when the problem has a position.
    pub file: Option<String>,
    /// 1-based line.
    pub line: Option<u32>,
    /// 1-based column, in characters.
    pub column: Option<u32>,
    /// A suggested fix.
    pub help: Option<String>,
}

impl DiagnosticOut {
    pub(crate) fn of(diagnostic: &Diagnostic) -> DiagnosticOut {
        DiagnosticOut {
            code: diagnostic.code.as_str().to_owned(),
            severity: diagnostic.severity.as_str().to_owned(),
            message: diagnostic.message.clone(),
            file: diagnostic.location.as_ref().map(|at| at.file.clone()),
            line: diagnostic.location.as_ref().map(|at| at.line),
            column: diagnostic.location.as_ref().map(|at| at.column),
            help: diagnostic.help.clone(),
        }
    }

    pub(crate) fn all(diagnostics: &Diagnostics) -> Vec<DiagnosticOut> {
        diagnostics.items().iter().map(DiagnosticOut::of).collect()
    }

    pub(crate) fn line_text(&self) -> String {
        let place = match (&self.file, self.line, self.column) {
            (Some(file), Some(line), Some(column)) => format!("{file}:{line}:{column}: "),
            _ => String::new(),
        };
        let mut text = format!("{place}{}[{}]: {}", self.severity, self.code, self.message);
        if let Some(help) = &self.help {
            text.push_str("\n  = help: ");
            text.push_str(help);
        }
        text
    }
}

// --- shared steps -----------------------------------------------------------------

/// Content compiled for a command, with what to say about it.
pub(crate) struct LoadedContent {
    pub(crate) db: ContentDb,
}

/// The layers a command line selects: the named directories, or the game's defaults.
pub(crate) fn content_layers(game: &dyn Game, args: &ContentArgs) -> Vec<ContentLayer> {
    if args.content.is_empty() {
        return game.default_content_layers();
    }
    let mut used: Vec<String> = Vec::new();
    args.content
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let mut name = layer_name(path, index);
            if used.contains(&name) {
                name = format!("{name}-{index}");
            }
            used.push(name.clone());
            ContentLayer {
                name,
                path: path.clone(),
            }
        })
        .collect()
}

/// A valid layer name derived from a directory name.
fn layer_name(path: &Path, index: usize) -> String {
    let base: String = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    if base.is_empty() || base.starts_with('.') {
        format!("layer-{index}")
    } else {
        base
    }
}

/// Compiles the content a command line selects.
pub(crate) fn load_content(game: &dyn Game, args: &ContentArgs) -> Result<LoadedContent, CliError> {
    let compiler = game
        .content_compiler()
        .map_err(|error| CliError::new(codes::GAME_SETUP, format!("content compiler: {error}")))?;
    let mut vfs = Vfs::new();
    for layer in content_layers(game, args) {
        let source = DiskSource::new(&layer.path).map_err(|error| {
            CliError::new(
                codes::CONTENT_LAYER,
                format!("layer `{}` ({}): {error}", layer.name, layer.path.display()),
            )
        })?;
        vfs.add_layer(layer.name.clone(), source).map_err(|error| {
            CliError::new(
                codes::CONTENT_LAYER,
                format!("layer `{}`: {error}", layer.name),
            )
        })?;
    }
    match compiler.build(&vfs) {
        Ok(build) => Ok(LoadedContent { db: build.db }),
        Err(error) => Err(content_error(error.diagnostics())),
    }
}

/// The error for content that did not compile.
pub(crate) fn content_error(diagnostics: &Diagnostics) -> CliError {
    CliError::new(
        codes::CONTENT_INVALID,
        format!("content has {} error(s)", diagnostics.error_count()),
    )
    .with_details(serde_json::json!({ "diagnostics": diagnostics.to_json() }))
}

/// Who a save or replay made by this run is from.
pub(crate) fn identity(game: &dyn Game, db: &ContentDb) -> SaveIdentity {
    SaveIdentity {
        game_id: game.id().to_owned(),
        game_version: game.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: game.map_fingerprint(),
    }
}

/// Maps a container error to a command error.
pub(crate) fn save_error(path: &Path, error: SaveError) -> CliError {
    let code = match &error {
        SaveError::Io(_) => codes::IO_READ,
        SaveError::GameMismatch { .. } | SaveError::ContentMismatch | SaveError::MapMismatch => {
            codes::IDENTITY_MISMATCH
        }
        SaveError::NoMigrationPath { .. } => codes::SAVE_NO_MIGRATION,
        SaveError::MissingContentId { .. } => codes::SAVE_MISSING_CONTENT,
        SaveError::UnmappableCommand { .. } => codes::SAVE_UNMAPPABLE_COMMAND,
        SaveError::MigrationFailed { .. } | SaveError::ScopeTableChanged { .. } => {
            codes::SAVE_MIGRATION_FAILED
        }
        _ => codes::SAVE_INVALID,
    };
    CliError::new(code, format!("{}: {error}", path.display()))
}

/// Writes `bytes` to `path` atomically.
pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    parva_save::write_atomic(path, bytes)
        .map_err(|error| CliError::new(codes::IO_WRITE, format!("{}: {error}", path.display())))
}

/// Reads at most `limit` bytes of `path`; a bigger file is an error.
pub(crate) fn read_file(path: &Path, limit: u64) -> Result<Vec<u8>, CliError> {
    use std::io::Read as _;
    let read_error = |error: std::io::Error| {
        CliError::new(codes::IO_READ, format!("{}: {error}", path.display()))
    };
    let file = std::fs::File::open(path).map_err(read_error)?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() as u64 > limit {
        return Err(CliError::new(
            codes::SAVE_INVALID,
            format!("{}: the file is larger than {limit} bytes", path.display()),
        ));
    }
    Ok(bytes)
}

/// A path as the JSON output shows it.
pub(crate) fn path_text(path: &Path) -> String {
    path.display().to_string()
}

/// `0x` hash text, re-exported for the command modules.
pub(crate) fn hash(hash: u64) -> String {
    hash_text(hash)
}

/// Hex text of a 32-byte value.
pub(crate) fn hex32(bytes: &[u8; 32]) -> String {
    hex(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code_of(error: SaveError) -> &'static str {
        save_error(Path::new("x.prva"), error).code.code
    }

    #[test]
    fn a_save_error_maps_to_the_code_that_says_what_to_do() {
        assert_eq!(
            code_of(SaveError::NoMigrationPath { from: 1, to: 3 }),
            "save.no_migration_path"
        );
        assert_eq!(
            code_of(SaveError::MissingContentId {
                kind: "country".to_owned(),
                id: "gone".to_owned()
            }),
            "save.missing_content_id"
        );
        assert_eq!(
            code_of(SaveError::MigrationFailed {
                step: "rename".to_owned(),
                reason: "no such column".to_owned()
            }),
            "save.migration_failed"
        );
        assert_eq!(
            code_of(SaveError::ScopeTableChanged {
                kind: "event".to_owned(),
                id: "a".to_owned(),
                label: "scope".to_owned(),
                saved: "country".to_owned(),
                current: "province".to_owned()
            }),
            "save.migration_failed"
        );
        assert_eq!(
            code_of(SaveError::UnmappableCommand {
                tick: 1,
                command: "gift".to_owned(),
                reason: "no layout".to_owned()
            }),
            "save.unmappable_command"
        );
        assert_eq!(
            code_of(SaveError::ContentMismatch),
            "save.identity_mismatch"
        );
        assert_eq!(code_of(SaveError::HeaderCrcMismatch), "save.invalid");
        assert_eq!(
            code_of(SaveError::Io(std::io::Error::other("gone"))),
            "io.read_failed"
        );
    }
}
