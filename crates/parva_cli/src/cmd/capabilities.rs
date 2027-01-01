//! `capabilities`: what this binary can do, as data: the commands and their
//! flags, the schemas it publishes, the content kinds of the game, the exit
//! codes and the error codes. An agent reads this once instead of parsing help
//! texts.
//!
//! The names of the arguments, their kinds of value and what excludes what come
//! from the command line definition itself. What clap does not tell is written
//! here, in `RANGES`, `FILES` and `EXCLUDED_BY_NEED`; the tests hold all three
//! against the definitions, so a new path, bound or exclusion cannot be left
//! out.

use std::any::TypeId;
use std::path::PathBuf;

use clap::{Arg, ArgAction, Args, Command, CommandFactory};
use parva_host::EngineConfig;
use schemars::JsonSchema;
use serde::Serialize;

use super::bisect::MAX_BISECT_LIMIT;
use super::diff::MAX_DIFF_LIMIT;
use super::lab::MAX_JOBS;
use super::mcp::{MAX_SECONDS, MAX_SEEDS};
use super::run::{MAX_TICKS, MAX_YEARS};
use super::schema::OutputCommand;
use super::settings::MAX_PACE;
use super::{GameCli, GameInfo, ToolCli};
use crate::codes;
use crate::exit;
use crate::game::Game;
use crate::output::{CliError, Done, Render, SCHEMA_VERSION};
use parva_sim::{MAX_QUERY_LIMIT, MAX_THREADS};

/// The targets of `schema`, as written on the command line.
const SCHEMA_TARGETS: [&str; 5] = ["content", "docs", "errors", "output <command>", "rules"];

/// The integer arguments that are bounded, as `(command, argument, minimum,
/// maximum)`. Every other integer takes all of its type. A subcommand is named
/// as its output schema is (`lab-run`).
const RANGES: &[(&str, &str, u64, u64)] = &[
    ("run", "years", 0, MAX_YEARS as u64),
    ("run", "ticks", 0, MAX_TICKS),
    ("run", "ticks_per_second", 1, MAX_PACE),
    ("run", "threads", 1, MAX_THREADS as u64),
    ("bench", "years", 0, MAX_YEARS as u64),
    ("bench", "ticks", 0, MAX_TICKS),
    ("bench", "warmup_ticks", 0, MAX_TICKS),
    ("bench", "threads", 1, MAX_THREADS as u64),
    ("replay", "threads", 1, MAX_THREADS as u64),
    ("bisect", "limit", 1, MAX_BISECT_LIMIT as u64),
    ("query", "limit", 1, MAX_QUERY_LIMIT as u64),
    ("diff", "limit", 1, MAX_DIFF_LIMIT as u64),
    ("lab-run", "jobs", 1, MAX_JOBS as u64),
    ("mcp", "max_seconds", 1, MAX_SECONDS),
    ("mcp", "max_years", 1, MAX_YEARS as u64),
    ("mcp", "max_seeds", 1, MAX_SEEDS),
];

/// Pairs of arguments the command line refuses although neither is declared to
/// exclude the other: the first needs an argument that does.
const EXCLUDED_BY_NEED: &[(&str, &str, &str)] = &[
    // `--scope` needs `--expr` or `--event`.
    ("explain", "scopes", "actor"),
    ("explain", "scopes", "cell"),
    ("explain", "scopes", "decisions"),
    ("explain", "scopes", "why"),
    ("explain", "scopes", "postings"),
];

/// What the command does with the files an argument names, as
/// `(command, argument, access)`. Every argument that takes a path is here.
const FILES: &[(&str, &str, FileAccess)] = &[
    ("run", "from_save", FileAccess::Read),
    ("run", "content", FileAccess::Read),
    ("run", "replay_out", FileAccess::Write),
    ("run", "save_out", FileAccess::Write),
    ("run", "trace_out", FileAccess::Write),
    // Its `config.jsonc` is read; autosaves, crash bundles and logs are written.
    ("run", "data_dir", FileAccess::ReadWrite),
    ("validate", "content", FileAccess::Read),
    ("replay", "file", FileAccess::Read),
    ("replay", "content", FileAccess::Read),
    ("bisect", "file", FileAccess::Read),
    ("bisect", "trace", FileAccess::Read),
    ("bisect", "against", FileAccess::Read),
    ("bisect", "against_content", FileAccess::Read),
    ("bisect", "content", FileAccess::Read),
    ("inspect", "file", FileAccess::Read),
    ("inspect", "content", FileAccess::Read),
    ("query", "file", FileAccess::Read),
    ("query", "content", FileAccess::Read),
    ("diff", "file_a", FileAccess::Read),
    ("diff", "file_b", FileAccess::Read),
    ("diff", "content", FileAccess::Read),
    ("explain", "file", FileAccess::Read),
    ("explain", "content", FileAccess::Read),
    ("test-rules", "paths", FileAccess::Read),
    ("test-rules", "content", FileAccess::Read),
    ("bench", "content", FileAccess::Read),
    ("lab-run", "experiment", FileAccess::Read),
    ("lab-run", "out", FileAccess::ReadWrite),
    ("lab-run", "content", FileAccess::Read),
    ("lab-report", "dir", FileAccess::ReadWrite),
    ("lab-compare", "a", FileAccess::Read),
    ("lab-compare", "b", FileAccess::Read),
    ("mcp", "root", FileAccess::Read),
    ("mcp", "work_dir", FileAccess::ReadWrite),
];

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
    /// The kind of value it takes.
    pub value_type: ValueType,
    /// The smallest and largest number the command line accepts; only for an
    /// `integer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<IntegerRange>,
    /// The other arguments of the same command the command line refuses
    /// together with this one, each by its flag (by its name when it has
    /// none); absent when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts_with: Vec<String>,
    /// What the command does with the files or directories it names; absent
    /// when it names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_access: Option<FileAccess>,
}

/// The kind of value an argument takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValueType {
    /// None: the argument is a switch.
    Switch,
    /// A whole number, see `range`.
    Integer,
    /// The path of a file or a directory, see `file_access`.
    Path,
    /// One of `values`.
    Choice,
    /// Any other text; `value` and `help` say its shape.
    #[serde(rename = "string")]
    Text,
}

/// The numbers an integer argument accepts, both ends included.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct IntegerRange {
    /// The smallest.
    pub minimum: u64,
    /// The largest.
    pub maximum: u64,
}

/// What a command does with the files an argument names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileAccess {
    /// They are only read.
    Read,
    /// They are written; what is there is not read.
    Write,
    /// They are read and written.
    ReadWrite,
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

fn takes_value(arg: &Arg) -> bool {
    matches!(arg.get_action(), ArgAction::Set | ArgAction::Append)
}

fn is_listed(arg: &Arg) -> bool {
    !matches!(arg.get_id().as_str(), "help" | "version") && !arg.is_hide_set()
}

/// The largest number of the integer type an argument is read as.
fn integer_type_maximum(arg: &Arg) -> Option<u64> {
    let read_as = arg.get_value_parser().type_id();
    [
        (TypeId::of::<u8>(), u64::from(u8::MAX)),
        (TypeId::of::<u16>(), u64::from(u16::MAX)),
        (TypeId::of::<u32>(), u64::from(u32::MAX)),
        (TypeId::of::<u64>(), u64::MAX),
    ]
    .into_iter()
    .find_map(|(integer, maximum)| (read_as == integer).then_some(maximum))
}

fn value_type(arg: &Arg) -> ValueType {
    if !takes_value(arg) {
        ValueType::Switch
    } else if !arg.get_possible_values().is_empty() {
        ValueType::Choice
    } else if integer_type_maximum(arg).is_some() {
        ValueType::Integer
    } else if arg.get_value_parser().type_id() == TypeId::of::<PathBuf>() {
        ValueType::Path
    } else {
        ValueType::Text
    }
}

fn range(command: &str, arg: &Arg) -> Option<IntegerRange> {
    if value_type(arg) != ValueType::Integer {
        return None;
    }
    let bounded = RANGES
        .iter()
        .find(|(of, id, _, _)| *of == command && arg.get_id().as_str() == *id);
    match bounded {
        Some(&(_, _, minimum, maximum)) => Some(IntegerRange { minimum, maximum }),
        None => integer_type_maximum(arg).map(|maximum| IntegerRange {
            minimum: 0,
            maximum,
        }),
    }
}

/// How the command line writes an argument.
fn written(arg: &Arg) -> String {
    arg.get_long()
        .map_or_else(|| arg.get_id().to_string(), |long| format!("--{long}"))
}

/// The arguments of `command` that cannot be given with `arg`: declared by
/// either of the two, members of a group that takes only one, or in
/// `EXCLUDED_BY_NEED`, which names the command `path`.
fn conflicts(command: &Command, path: &str, arg: &Arg) -> Vec<String> {
    let declares = |from: &Arg, to: &Arg| {
        command
            .get_arg_conflicts_with(from)
            .iter()
            .any(|other| other.get_id() == to.get_id())
    };
    let share_a_choice = |other: &Arg| {
        command.get_groups().any(|group| {
            let holds = |one: &Arg| group.get_args().any(|id| id == one.get_id());
            holds(arg) && holds(other) && !group.clone().is_multiple()
        })
    };
    let needs_excluded = |other: &Arg| {
        let pair = [arg.get_id().as_str(), other.get_id().as_str()];
        EXCLUDED_BY_NEED
            .iter()
            .any(|&(of, one, two)| of == path && (pair == [one, two] || pair == [two, one]))
    };
    command
        .get_arguments()
        .filter(|other| is_listed(other) && other.get_id() != arg.get_id())
        .filter(|other| {
            declares(arg, other)
                || declares(other, arg)
                || share_a_choice(other)
                || needs_excluded(other)
        })
        .map(written)
        .collect()
}

/// The document of `arg`, an argument of `command`, which `RANGES` and
/// `FILES` name `path`.
fn argument(command: &Command, path: &str, arg: &Arg) -> ArgumentDoc {
    let takes_value = takes_value(arg);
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
        repeatable: matches!(arg.get_action(), ArgAction::Append),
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
        value_type: value_type(arg),
        range: range(path, arg),
        conflicts_with: conflicts(command, path, arg),
        file_access: FILES
            .iter()
            .find(|(of, id, _)| *of == path && arg.get_id().as_str() == *id)
            .map(|&(_, _, access)| access),
    }
}

fn arguments(command: &Command, path: &str) -> Vec<ArgumentDoc> {
    command
        .get_arguments()
        .filter(|arg| is_listed(arg))
        .map(|arg| argument(command, path, arg))
        .collect()
}

/// A subcommand's documents carry both names, `lab-run` for `lab run`.
fn full_name(command: &Command, parent: Option<&str>) -> String {
    let name = command.get_name();
    parent.map_or_else(|| name.to_owned(), |parent| format!("{parent}-{name}"))
}

fn command_doc(command: &Command, parent: Option<&str>) -> CommandDoc {
    let name = command.get_name().to_owned();
    let full = full_name(command, parent);
    CommandDoc {
        output_schema: OutputCommand::ALL
            .iter()
            .any(|known| known.name() == full)
            .then(|| full.clone()),
        about: command
            .get_about()
            .map(ToString::to_string)
            .unwrap_or_default(),
        arguments: arguments(command, &full),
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
        global_arguments: arguments(&root, ""),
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use clap::Parser;

    use super::*;
    use crate::cmd::settings::ShuffleArg;

    /// Every command that takes arguments, with its words (`lab run`) and the
    /// name the tables use (`lab-run`).
    fn leaves(
        command: &Command,
        words: &[String],
        path: &str,
    ) -> Vec<(Vec<String>, String, Command)> {
        let mut found = Vec::new();
        for sub in command.get_subcommands() {
            let mut words = words.to_vec();
            words.push(sub.get_name().to_owned());
            let path = full_name(sub, (!path.is_empty()).then_some(path));
            found.extend(leaves(sub, &words, &path));
            found.push((words, path, sub.clone()));
        }
        found
    }

    fn all() -> Vec<(Vec<String>, String, Command)> {
        leaves(&GameCli::command(), &[], "")
    }

    fn listed(command: &Command) -> impl Iterator<Item = &Arg> {
        command.get_arguments().filter(|arg| is_listed(arg))
    }

    #[test]
    fn every_path_says_what_is_done_with_it() {
        let mut paths = BTreeSet::new();
        for (_, path, command) in all() {
            for arg in listed(&command).filter(|arg| value_type(arg) == ValueType::Path) {
                paths.insert((path.clone(), arg.get_id().to_string()));
            }
        }
        let marked: BTreeSet<(String, String)> = FILES
            .iter()
            .map(|(command, id, _)| ((*command).to_owned(), (*id).to_owned()))
            .collect();
        assert_eq!(marked.len(), FILES.len(), "an argument is in FILES twice");
        assert_eq!(marked, paths, "FILES and the path arguments differ");
    }

    /// Whether the parser of `arg`, alone, takes `text`.
    fn takes(arg: &Arg, text: &str) -> bool {
        Command::new("probe")
            .no_binary_name(true)
            .arg(
                Arg::new("value")
                    .long("value")
                    .allow_hyphen_values(true)
                    .value_parser(arg.get_value_parser().clone()),
            )
            .try_get_matches_from([format!("--value={text}")])
            .is_ok()
    }

    #[test]
    fn the_ranges_are_the_ones_the_parsers_take() {
        let mut integers = BTreeSet::new();
        for (_, path, command) in all() {
            for arg in listed(&command) {
                let Some(IntegerRange { minimum, maximum }) = range(&path, arg) else {
                    continue;
                };
                let id = arg.get_id().to_string();
                let name = format!("{path} {id}");
                assert!(takes(arg, &minimum.to_string()), "{name}: {minimum}");
                assert!(takes(arg, &maximum.to_string()), "{name}: {maximum}");
                let below = i128::from(minimum) - 1;
                assert!(!takes(arg, &below.to_string()), "{name}: {below}");
                let above = u128::from(maximum) + 1;
                assert!(!takes(arg, &above.to_string()), "{name}: {above}");
                integers.insert((path.clone(), id));
            }
        }
        for (command, id, _, _) in RANGES {
            assert!(
                integers.contains(&((*command).to_owned(), (*id).to_owned())),
                "RANGES names `{command} {id}`, which is no integer argument"
            );
        }
    }

    #[test]
    fn text_is_not_an_integer_or_a_path_read_as_something_else() {
        // A new type of value has to be given its kind here or in `value_type`.
        let known = [
            TypeId::of::<String>(),
            TypeId::of::<(String, String)>(),
            TypeId::of::<ShuffleArg>(),
            TypeId::of::<parva_host::FaultPlan>(),
        ];
        for (_, path, command) in all() {
            for arg in listed(&command).filter(|arg| value_type(arg) == ValueType::Text) {
                let read_as = arg.get_value_parser().type_id();
                assert!(
                    known.iter().any(|&text| read_as == text),
                    "{path} {}: {read_as:?}",
                    arg.get_id()
                );
            }
        }
    }

    /// The argument as a command line gives it, with a value its parser takes.
    fn given(arg: &Arg) -> Vec<String> {
        let value = match value_type(arg) {
            ValueType::Switch => None,
            ValueType::Integer => Some("1".to_owned()),
            ValueType::Path => Some("path".to_owned()),
            ValueType::Choice => arg
                .get_possible_values()
                .first()
                .map(|value| value.get_name().to_owned()),
            ValueType::Text => Some(
                match arg.get_id().as_str() {
                    "settings" => "key=value",
                    "shuffle_order" => "1",
                    "inject_fault" => "panic@1",
                    _ => "text",
                }
                .to_owned(),
            ),
        };
        let flag = arg.get_long().map(|long| format!("--{long}"));
        flag.into_iter().chain(value).collect()
    }

    /// Whether the command line takes `first` and `second` together, with
    /// whatever else it asks for: every positional, and up to two more of
    /// `others`.
    fn takes_both(words: &[String], others: &[&Arg], first: &Arg, second: &Arg) -> bool {
        let mut base = vec!["game".to_owned()];
        base.extend(words.iter().cloned());
        for arg in others.iter().filter(|arg| arg.is_positional()) {
            base.extend(given(arg));
        }
        for arg in [first, second] {
            if !arg.is_positional() {
                base.extend(given(arg));
            }
        }
        let more: Vec<Vec<String>> = std::iter::once(Vec::new())
            .chain(
                others
                    .iter()
                    .filter(|arg| !arg.is_positional())
                    .filter(|arg| arg.get_id() != first.get_id() && arg.get_id() != second.get_id())
                    .map(|arg| given(arg)),
            )
            .collect();
        more.iter().enumerate().any(|(index, one)| {
            more[index..].iter().any(|two| {
                let line = base.iter().chain(one).chain(two);
                GameCli::try_parse_from(line).is_ok()
            })
        })
    }

    #[test]
    fn the_conflicts_are_the_ones_the_command_line_refuses() {
        for (words, path, command) in all() {
            let arguments: Vec<&Arg> = listed(&command).collect();
            for (index, first) in arguments.iter().enumerate() {
                for second in &arguments[index + 1..] {
                    let excluded = conflicts(&command, &path, first).contains(&written(second));
                    assert_eq!(
                        !takes_both(&words, &arguments, first, second),
                        excluded,
                        "{path}: {} and {}",
                        written(first),
                        written(second)
                    );
                    assert_eq!(
                        conflicts(&command, &path, second).contains(&written(first)),
                        excluded
                    );
                }
            }
        }
    }
}
