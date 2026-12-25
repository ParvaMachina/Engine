//! `capabilities`: what this binary can do, as data: the commands and their
//! flags, the schemas it publishes, the content kinds of the game, the exit
//! codes and the error codes. An agent reads this once instead of parsing help
//! texts.

use clap::{Arg, ArgAction, Args, Command, CommandFactory};
use parva_host::EngineConfig;
use schemars::JsonSchema;
use serde::Serialize;

use super::schema::OutputCommand;
use super::{GameCli, GameInfo, ToolCli};
use crate::codes;
use crate::exit;
use crate::game::Game;
use crate::output::{CliError, Done, Render, SCHEMA_VERSION};

/// The targets of `schema`, as written on the command line.
const SCHEMA_TARGETS: [&str; 5] = ["content", "docs", "errors", "output <command>", "rules"];

/// Arguments of `capabilities`.
#[derive(Args, Clone, Debug)]
pub struct CapabilitiesArgs {}

/// Result of `capabilities`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CapabilitiesResult {
    /// The game.
    pub game: GameInfo,
    /// Version of the engine's command line.
    pub engine_version: String,
    /// Version of the JSON envelope.
    pub schema_version: u32,
    /// The run mode of this build when nothing sets another: `dev` or `release`.
    pub mode: String,
    /// The commands of this binary.
    pub commands: Vec<CommandDoc>,
    /// The flags every command takes.
    pub global_arguments: Vec<ArgumentDoc>,
    /// The commands of the `parva` binary, which need no game.
    pub tool_commands: Vec<String>,
    /// The commands `schema output` has a schema for.
    pub output_schemas: Vec<String>,
    /// The targets of `schema`.
    pub schema_targets: Vec<String>,
    /// The content kinds of the game.
    pub content_kinds: Vec<String>,
    /// The documented exit codes.
    pub exit_codes: Vec<ExitCodeDoc>,
    /// The catalogue of error codes.
    pub error_codes: Vec<ErrorCodeDoc>,
}

/// A command or a subcommand.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CommandDoc {
    /// Its name.
    pub name: String,
    /// What it does.
    pub about: String,
    /// The name `schema output` knows its output by.
    pub output_schema: Option<String>,
    /// Its own flags and arguments.
    pub arguments: Vec<ArgumentDoc>,
    /// Its subcommands.
    pub subcommands: Vec<CommandDoc>,
}

/// A flag or a positional argument.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ArgumentDoc {
    /// Its name.
    pub name: String,
    /// The long flag (`--ticks`); absent for a positional argument.
    pub flag: Option<String>,
    /// The short flag (`-o`).
    pub short: Option<String>,
    /// The name of the value it takes; absent for a switch.
    pub value: Option<String>,
    /// Whether it is given by position.
    pub positional: bool,
    /// Whether it must be given.
    pub required: bool,
    /// Whether it may be repeated.
    pub repeatable: bool,
    /// Its default.
    pub default: Vec<String>,
    /// The values it allows, when they are a fixed set.
    pub values: Vec<String>,
    /// What it does.
    pub help: Option<String>,
}

/// An exit code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ExitCodeDoc {
    /// The process exit code.
    pub exit_code: u8,
    /// Its name.
    pub name: String,
    /// What it means.
    pub meaning: String,
}

/// An error code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ErrorCodeDoc {
    /// The code.
    pub code: String,
    /// The exit code of a command that fails with it.
    pub exit_code: u8,
    /// What it means.
    pub summary: String,
}

fn argument(arg: &Arg) -> ArgumentDoc {
    let action = arg.get_action();
    let takes_value = matches!(action, ArgAction::Set | ArgAction::Append);
    ArgumentDoc {
        name: arg.get_id().to_string(),
        flag: arg.get_long().map(|long| format!("--{long}")),
        short: arg.get_short().map(|short| format!("-{short}")),
        value: takes_value.then(|| {
            arg.get_value_names()
                .and_then(|names| names.first())
                .map_or_else(|| arg.get_id().as_str().to_uppercase(), ToString::to_string)
        }),
        positional: arg.is_positional(),
        required: arg.is_required_set(),
        repeatable: matches!(action, ArgAction::Append),
        default: arg
            .get_default_values()
            .iter()
            .filter(|_| takes_value)
            .map(|value| value.to_string_lossy().into_owned())
            .collect(),
        values: if takes_value {
            arg.get_possible_values()
                .iter()
                .map(|value| value.get_name().to_owned())
                .collect()
        } else {
            Vec::new()
        },
        help: arg.get_help().map(ToString::to_string),
    }
}

fn arguments(command: &Command) -> Vec<ArgumentDoc> {
    command
        .get_arguments()
        .filter(|arg| !matches!(arg.get_id().as_str(), "help" | "version") && !arg.is_hide_set())
        .map(argument)
        .collect()
}

fn command_doc(command: &Command, parent: Option<&str>) -> CommandDoc {
    let name = command.get_name().to_owned();
    // A subcommand's documents carry both names, `lab-run` for `lab run`.
    let full = parent.map_or_else(|| name.clone(), |parent| format!("{parent}-{name}"));
    CommandDoc {
        output_schema: OutputCommand::ALL
            .iter()
            .any(|known| known.name() == full)
            .then(|| full.clone()),
        about: command
            .get_about()
            .map(ToString::to_string)
            .unwrap_or_default(),
        arguments: arguments(command),
        subcommands: command
            .get_subcommands()
            .filter(|sub| sub.get_name() != "help")
            .map(|sub| command_doc(sub, Some(&full)))
            .collect(),
        name,
    }
}

/// The commands of a game's binary.
pub(crate) fn commands() -> Vec<CommandDoc> {
    GameCli::command()
        .get_subcommands()
        .filter(|sub| sub.get_name() != "help")
        .map(|sub| command_doc(sub, None))
        .collect()
}

fn names(command: &Command) -> Vec<String> {
    command
        .get_subcommands()
        .map(|sub| sub.get_name().to_owned())
        .filter(|name| name != "help")
        .collect()
}

impl Render for CapabilitiesResult {
    fn text(&self) -> String {
        let mut lines = vec![format!(
            "{} {} (engine {}, {} mode by default)",
            self.game.id, self.game.version, self.engine_version, self.mode
        )];
        lines.push("commands:".to_owned());
        for command in &self.commands {
            let flags: Vec<&str> = command
                .arguments
                .iter()
                .filter_map(|arg| arg.flag.as_deref())
                .collect();
            lines.push(format!(
                "  {}: {} [{}]",
                command.name,
                command.about,
                flags.join(" ")
            ));
        }
        lines.push(format!("content kinds: {}", self.content_kinds.join(", ")));
        lines.push(format!(
            "schema targets: {}",
            self.schema_targets.join(", ")
        ));
        lines.push(format!(
            "{} error codes (`schema errors` lists them)",
            self.error_codes.len()
        ));
        lines.join("\n")
    }
}

/// Runs `capabilities`.
pub fn run(game: &dyn Game, _args: &CapabilitiesArgs) -> Done<CapabilitiesResult> {
    let compiler = match game.content_compiler() {
        Ok(compiler) => compiler,
        Err(error) => {
            return Done::failed(CliError::new(
                codes::GAME_SETUP,
                format!("content compiler: {error}"),
            ));
        }
    };
    let root = GameCli::command();
    Done::ok(CapabilitiesResult {
        game: GameInfo::of(game),
        engine_version: env!("CARGO_PKG_VERSION").to_owned(),
        schema_version: SCHEMA_VERSION,
        mode: EngineConfig::default().mode.as_str().to_owned(),
        commands: commands(),
        global_arguments: arguments(&root),
        tool_commands: names(&ToolCli::command()),
        output_schemas: OutputCommand::ALL
            .iter()
            .map(|command| command.name().to_owned())
            .collect(),
        schema_targets: SCHEMA_TARGETS.iter().map(|&name| name.to_owned()).collect(),
        content_kinds: compiler.kinds().names().map(str::to_owned).collect(),
        exit_codes: exit::DOCUMENTED
            .iter()
            .map(|(code, name, meaning)| ExitCodeDoc {
                exit_code: *code,
                name: (*name).to_owned(),
                meaning: (*meaning).to_owned(),
            })
            .collect(),
        error_codes: codes::CATALOGUE
            .iter()
            .map(|entry| ErrorCodeDoc {
                code: entry.code.to_owned(),
                exit_code: entry.exit,
                summary: entry.summary.to_owned(),
            })
            .collect(),
    })
}
