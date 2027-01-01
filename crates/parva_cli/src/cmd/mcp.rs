//! `mcp`: the Model Context Protocol server of a game, over stdio (ADR-028).
//!
//! Every tool call is one command of the game's own binary, started as a process
//! with `--format json`; its envelope is the result of the call, so a tool says
//! what the command line says. The list of tools and of the flags they pass is
//! written here by hand: nothing that writes content, replaces a file or is a
//! development tool is offered.
//!
//! The server bounds what a client can ask for:
//!
//! - **Paths** are relative to a read root or to the work directory, the only
//!   one written; absolute paths, `..` and symbolic links are refused. A path in
//!   a result is written the same way. `docs/cli.md` has the rules.
//! - **One call at a time**, at most `--max-seconds` of it, and a run or an
//!   experiment of at most `--max-years` years and `--max-seeds` seeds.
//! - **Its processes end with it:** a cancelled call kills the command, and so
//!   does the end of the server, however it ends.
//! - **A result** of more than 48000 bytes is written to the work directory and
//!   summed up. A server leaves at most 64 MiB of such files; the oldest of its
//!   own go first, and the summary of the call that removed them says so.
//! - **No advice it cannot follow:** where a command line hints at a flag that
//!   no tool passes, the result carries the server's own hint, and no list of
//!   commands names the flag that replaces files.
//!
//! Text of the content, of saves and of error messages reaches the client as
//! data of a result. The names and descriptions of the tools are fixed.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::fs;
use std::io::{self, Write as _};
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use clap::Args;
use parva_mcp::{
    CallContext, Server, ServerInfo, Tool, ToolDefinition, ToolOutput, parse_arguments,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use super::mcp_child::{self, EXIT_FLAG, Finished};
use super::mcp_paths::{Area, Checked, Kind, RESULTS_DIR};
use super::run::MAX_YEARS;
use super::schema::OutputCommand;
use crate::codes;
use crate::exit;
use crate::lab::experiment::Document;
use crate::output::{CliError, Format, Io, Nothing, emit_error};

/// The default of `--max-seconds`.
const DEFAULT_MAX_SECONDS: u64 = 600;
/// The longest ceiling `--max-seconds` takes: a day.
pub(super) const MAX_SECONDS: u64 = 86_400;
/// The default of `--max-years`: what the longest soak of the reference game
/// plays.
const DEFAULT_MAX_YEARS: u32 = 1_000;
/// The default of `--max-seeds`.
const DEFAULT_MAX_SEEDS: u64 = 1_000;
/// The highest ceiling `--max-seeds` takes.
pub(super) const MAX_SEEDS: u64 = 100_000;
/// The most ticks of a year, for the ceiling on `ticks`: a tick is a day.
const TICKS_PER_YEAR: u64 = 366;
/// A result longer than this goes to a file.
const MAX_RESULT_BYTES: usize = 48_000;
/// The most bytes of a field of a result that a summary keeps.
const MAX_SUMMARY_FIELD_BYTES: usize = 2_000;
/// The server's own directory of the data of `run` calls: crash bundles.
const DATA_DIR: &str = ".mcp-data";
/// The most bytes of long results a server leaves there. Read-only tools write
/// them too, so a client must not be able to fill the disk with them.
const MAX_KEPT_BYTES: u64 = 64 << 20;
/// The most removed files a summary names; the rest are only counted.
const MAX_REMOVED_NAMED: usize = 20;

/// The flag that replaces what is there, which no tool passes.
const REPLACE_FLAG: &str = "--force";
/// What the server says instead of the hint of `io.would_overwrite`.
const OVERWRITE_HINT: &str = "no tool replaces a file: give a path that does not exist yet";
/// What the server says instead of the hint of `lab.output_mismatch` of
/// `lab_run`, which writes its directory.
const RUN_MISMATCH_HINT: &str = "no tool starts a directory over: give `lab_run` another `out` \
    directory, or delete the line of `runs.jsonl` the message names, if it names one, to keep the \
    other runs";
/// The same for the tools that only read the directory of a `lab_run`.
const READ_MISMATCH_HINT: &str = "give a directory that `lab_run` made, or delete the line of \
    `runs.jsonl` the message names, if it names one";
/// What the server says instead of the hint about missing memory samples.
const SAMPLE_HINT: &str =
    "`lab_run` with `sample_memory` and a new `out` directory samples every seed";

/// What the server tells the model about the tools.
const INSTRUCTIONS: &str = "Tools of a game built on ParvaMachina Engine. Every path is relative, \
    with `/`: a file of a read root (the first root that has it; `root2:path` names a root by \
    number) or `work:path` for the work directory, the only one written. Files to write are always \
    in the work directory. A result is the JSON envelope of the matching command of the game: `ok` \
    is false when it failed, and `error.code` says why. A result that is too long is summed up and \
    written to a file of the work directory. The server keeps at most 64 MiB of those files and \
    removes the oldest to make room (`truncated.removed` then says which), so read one before you \
    make many more long calls. No tool writes content: change content files with your \
    own editor, then check them with validate_content.";

/// Arguments of `mcp`.
#[derive(Args, Clone, Debug)]
pub struct McpArgs {
    /// A directory the tools may read; repeat for more.
    #[arg(long = "root", value_name = "DIR", required = true)]
    pub root: Vec<PathBuf>,
    /// The only directory the tools may write to. It may lie in a root, but it
    /// may not be one or hold one.
    #[arg(long, value_name = "DIR")]
    pub work_dir: PathBuf,
    /// The longest a tool call may take, in seconds; the command of a longer
    /// one is killed. `lab_run` starts no further seed after half of it.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = DEFAULT_MAX_SECONDS,
        value_parser = clap::value_parser!(u64).range(1..=MAX_SECONDS)
    )]
    pub max_seconds: u64,
    /// The most years a `run_simulation` or a `lab_run` call may simulate.
    #[arg(
        long,
        value_name = "YEARS",
        default_value_t = DEFAULT_MAX_YEARS,
        value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_YEARS))
    )]
    pub max_years: u32,
    /// The most seeds of the experiment of a `lab_run` call.
    #[arg(
        long,
        value_name = "SEEDS",
        default_value_t = DEFAULT_MAX_SEEDS,
        value_parser = clap::value_parser!(u64).range(1..=MAX_SEEDS)
    )]
    pub max_seeds: u64,
}

/// What starts the command line that does the work of a tool call.
#[derive(Clone, Debug)]
pub struct Launcher {
    /// The program.
    pub program: PathBuf,
    /// The arguments before the command.
    pub arguments: Vec<OsString>,
}

impl Launcher {
    /// The running program itself: the binary of the game.
    ///
    /// # Errors
    ///
    /// The system cannot tell which program runs.
    pub fn this_binary() -> io::Result<Launcher> {
        Ok(Launcher {
            program: std::env::current_exe()?,
            arguments: Vec::new(),
        })
    }
}

/// What the tools of a server share.
struct Shared {
    area: Area,
    launcher: Launcher,
    max_seconds: u64,
    max_years: u32,
    max_seeds: u64,
    /// Numbers the files and directories the server makes.
    made: AtomicU64,
    /// The long results the server has written.
    kept: Mutex<Kept>,
}

/// The files of the long results of one server, oldest first.
struct Kept {
    limit: u64,
    bytes: u64,
    files: VecDeque<(String, u64)>,
}

impl Kept {
    fn new(limit: u64) -> Self {
        Self {
            limit,
            bytes: 0,
            files: VecDeque::new(),
        }
    }

    /// Counts a new file in and gives up the oldest ones that no longer fit;
    /// the new one stays however long it is.
    fn add(&mut self, name: String, bytes: u64) -> Vec<String> {
        self.files.push_back((name, bytes));
        self.bytes += bytes;
        let mut given_up = Vec::new();
        while self.bytes > self.limit && self.files.len() > 1 {
            let Some((name, bytes)) = self.files.pop_front() else {
                break;
            };
            self.bytes -= bytes;
            given_up.push(name);
        }
        given_up
    }
}

/// Why a call ends before a command is started.
enum Stop {
    /// The server refuses the arguments.
    Refused(String),
    /// The server found what the command would have found.
    Failed(CliError),
}

impl From<String> for Stop {
    fn from(message: String) -> Stop {
        Stop::Refused(message)
    }
}

/// The command a call starts.
#[derive(Default)]
struct Invocation {
    /// The name its envelope carries.
    command: &'static str,
    /// The words of the command.
    words: &'static [&'static str],
    /// Its flags and arguments.
    arguments: Vec<OsString>,
    /// The paths it was given.
    checked: Vec<Checked>,
    /// A directory made for this call, removed when nothing is left in it.
    data: Option<PathBuf>,
}

impl Invocation {
    fn command(&mut self, command: &'static str, words: &'static [&'static str]) {
        self.command = command;
        self.words = words;
    }

    /// `--flag=value`, so that no value is ever read as a flag.
    fn value(&mut self, flag: &str, value: impl AsRef<OsStr>) {
        let mut argument = OsString::from(flag);
        argument.push("=");
        argument.push(value);
        self.arguments.push(argument);
    }

    fn text(&mut self, flag: &str, value: Option<String>) {
        if let Some(value) = value {
            self.value(flag, value);
        }
    }

    fn number(&mut self, flag: &str, value: Option<impl Display>) {
        if let Some(value) = value {
            self.value(flag, value.to_string());
        }
    }

    fn switch(&mut self, flag: &str, on: Option<bool>) {
        if on == Some(true) {
            self.arguments.push(flag.into());
        }
    }

    fn input(&mut self, area: &Area, text: &str, kind: Kind) -> Result<PathBuf, Stop> {
        let checked = area.input(text, kind)?;
        Ok(self.keep(checked))
    }

    fn keep(&mut self, checked: Checked) -> PathBuf {
        let path = checked.path.clone();
        self.checked.push(checked);
        path
    }

    /// An absolute path, which cannot be read as a flag.
    fn positional(&mut self, path: PathBuf) {
        self.arguments.push(path.into_os_string());
    }

    fn layers(&mut self, area: &Area, flag: &str, layers: Option<Vec<String>>) -> Result<(), Stop> {
        for layer in layers.into_iter().flatten() {
            let path = self.input(area, &layer, Kind::Dir)?;
            self.value(flag, path);
        }
        Ok(())
    }

    fn optional_input(
        &mut self,
        area: &Area,
        flag: &str,
        text: Option<String>,
    ) -> Result<(), Stop> {
        if let Some(text) = text {
            let path = self.input(area, &text, Kind::File)?;
            self.value(flag, path);
        }
        Ok(())
    }
}

/// Replaces what an envelope of the command line says about flags no tool
/// passes: every hint by the server's own (or by nothing, for one it does not
/// know), and in the lists of commands (of `capabilities` and `schema docs`)
/// the flag that replaces files.
fn reword(envelope: &mut Value) {
    let command = envelope.get("command").and_then(Value::as_str);
    let error_hint = match envelope.pointer("/error/code").and_then(Value::as_str) {
        Some(code) if code == codes::IO_OVERWRITE.code => Some(OVERWRITE_HINT),
        Some(code) if code == codes::LAB_OUTPUT_MISMATCH.code => Some(match command {
            Some("lab-run") => RUN_MISMATCH_HINT,
            _ => READ_MISMATCH_HINT,
        }),
        Some(code) if code == codes::LAB_MEMORY_GATE_FAILED.code => Some(SAMPLE_HINT),
        _ => None,
    };
    for (holder, hint) in [
        ("/error/details", error_hint),
        ("/error/details/memory", Some(SAMPLE_HINT)),
        ("/result/memory", Some(SAMPLE_HINT)),
    ] {
        let Some(holder) = envelope.pointer_mut(holder).and_then(Value::as_object_mut) else {
            continue;
        };
        if holder.remove("hint").is_some()
            && let Some(hint) = hint
        {
            holder.insert("hint".to_owned(), hint.into());
        }
    }
    let commands = match envelope.get("command").and_then(Value::as_str) {
        Some("capabilities") => "/result/commands",
        Some("schema") => "/result/document/commands",
        _ => return,
    };
    if let Some(commands) = envelope.pointer_mut(commands) {
        leave_out_replacing(commands);
    }
}

/// Takes [`REPLACE_FLAG`] out of the arguments of `commands` and of their
/// subcommands.
fn leave_out_replacing(commands: &mut Value) {
    for command in commands.as_array_mut().into_iter().flatten() {
        if let Some(arguments) = command.get_mut("arguments").and_then(Value::as_array_mut) {
            arguments.retain(|argument| argument["flag"] != REPLACE_FLAG);
        }
        if let Some(subcommands) = command.get_mut("subcommands") {
            leave_out_replacing(subcommands);
        }
    }
}

/// A tool: its arguments and the command they make.
struct CommandTool<A> {
    shared: Arc<Shared>,
    name: &'static str,
    description: &'static str,
    writes: bool,
    plan: fn(&Shared, A, &mut Invocation) -> Result<(), Stop>,
    arguments: PhantomData<fn() -> A>,
}

impl<A: DeserializeOwned + JsonSchema> Tool for CommandTool<A> {
    fn definition(&self) -> ToolDefinition {
        let definition = ToolDefinition::new::<A>(self.name, self.description);
        if self.writes {
            definition
        } else {
            definition.read_only()
        }
    }

    fn call(&self, arguments: Map<String, Value>, context: &CallContext<'_>) -> ToolOutput {
        let arguments = match parse_arguments::<A>(arguments) {
            Ok(arguments) => arguments,
            Err(output) => return output,
        };
        let mut invocation = Invocation::default();
        let output = match (self.plan)(&self.shared, arguments, &mut invocation) {
            Ok(()) => self.shared.execute(&invocation, context),
            Err(Stop::Refused(message)) => self.shared.refused(&message),
            Err(Stop::Failed(error)) => self.shared.failed(invocation.command, error),
        };
        if let Some(data) = &invocation.data {
            remove_empty(data);
        }
        output
    }
}

/// Removes `directory` and the directories below it that hold no file.
fn remove_empty(directory: &std::path::Path) {
    // Never through a link.
    if !fs::symlink_metadata(directory).is_ok_and(|metadata| metadata.is_dir()) {
        return;
    }
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_empty(&entry.path());
        }
    }
    // Fails, and keeps the directory, when something is left in it.
    let _ = fs::remove_dir(directory);
}

/// `text`, cut at a character boundary to at most `limit` bytes.
fn cut(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn length(value: &Value) -> usize {
    value.to_string().len()
}

/// A long result that was written, and the older ones removed to make room.
struct Saved {
    file: String,
    removed: Vec<String>,
}

/// Puts `null` in place of a field; whether there was something to leave out.
fn leave_out(object: &mut Map<String, Value>, key: &str) -> bool {
    match object.get_mut(key) {
        Some(value) if !value.is_null() => {
            *value = Value::Null;
            true
        }
        _ => false,
    }
}

/// The names `truncated.omitted` gives for what a summary leaves out.
fn omitted(fields: &[String], details: bool) -> Value {
    fields
        .iter()
        .map(String::as_str)
        .chain(details.then_some("error.details"))
        .map(Value::from)
        .collect()
}

/// What is told of an envelope that is too long: what says how the command
/// ended, the short fields of the result, where the rest is or why it could not
/// be kept, and which older results are gone for it.
fn summary(
    envelope: &Map<String, Value>,
    bytes: usize,
    kept: Result<Saved, String>,
) -> Map<String, Value> {
    let mut summary = envelope.clone();
    // The fields of the result that are left out, and whether the details are.
    let mut fields = Vec::new();
    let mut details = false;
    if let Some(Value::Object(error)) = summary.get_mut("error") {
        if let Some(Value::String(message)) = error.get_mut("message") {
            *message = cut(message, MAX_SUMMARY_FIELD_BYTES).to_owned();
        }
        if error
            .get("details")
            .is_some_and(|value| length(value) > MAX_SUMMARY_FIELD_BYTES)
        {
            details = leave_out(error, "details");
        }
    }
    if let Some(Value::Object(result)) = summary.get_mut("result") {
        result.retain(|key, value| {
            let keep = length(value) <= MAX_SUMMARY_FIELD_BYTES;
            if !keep {
                fields.push(key.clone());
            }
            keep
        });
    }
    let mut truncated =
        json!({ "bytes": bytes, "file": null, "omitted": omitted(&fields, details) });
    match kept {
        Ok(Saved { file, removed }) => {
            truncated["file"] = file.into();
            if !removed.is_empty() {
                let named = &removed[..removed.len().min(MAX_REMOVED_NAMED)];
                truncated["removed"] = json!({ "count": removed.len(), "files": named });
            }
        }
        Err(reason) => truncated["file_error"] = cut(&reason, MAX_SUMMARY_FIELD_BYTES).into(),
    }
    summary.insert("truncated".to_owned(), truncated);
    if length(&Value::Object(summary.clone())) > MAX_RESULT_BYTES {
        if leave_out(&mut summary, "result") {
            fields = vec!["result".to_owned()];
        }
        if let Some(Value::Object(error)) = summary.get_mut("error") {
            details |= leave_out(error, "details");
        }
        if let Some(truncated) = summary.get_mut("truncated") {
            truncated["omitted"] = omitted(&fields, details);
        }
    }
    summary
}

impl Shared {
    fn refused(&self, message: &str) -> ToolOutput {
        ToolOutput::error(self.area.shown(message).as_deref().unwrap_or(message))
    }

    /// Writes a result that is too long to a new file of the work directory.
    fn keep_result(&self, command: &str, text: &str) -> Result<Saved, String> {
        let directory = self.area.own_dir(RESULTS_DIR)?;
        loop {
            let name = format!(
                "{command}-{}-{}.json",
                std::process::id(),
                self.made.fetch_add(1, Ordering::Relaxed)
            );
            let path = directory.join(&name);
            match fs::File::create_new(&path) {
                Ok(mut file) => {
                    if let Err(error) = file.write_all(text.as_bytes()) {
                        // Half a result would be left and never counted.
                        drop(file);
                        let _ = fs::remove_file(&path);
                        return Err(format!("work:{RESULTS_DIR}/{name}: {error}"));
                    }
                    let file = format!("work:{RESULTS_DIR}/{name}");
                    let removed = self.forget_oldest(&directory, name, text.len() as u64);
                    return Ok(Saved { file, removed });
                }
                // A file of an earlier server is not this one's to replace.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(format!("work:{RESULTS_DIR}/{name}: {error}")),
            }
        }
    }

    /// Counts a long result in and removes the oldest ones of this server that
    /// no longer fit; returns the paths of those that are gone. Files of other
    /// servers are not touched.
    fn forget_oldest(&self, directory: &std::path::Path, name: String, bytes: u64) -> Vec<String> {
        let given_up = self
            .kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .add(name, bytes);
        let mut removed = Vec::new();
        for name in given_up {
            match fs::remove_file(directory.join(&name)) {
                Ok(()) => {}
                // The user was quicker.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::warn!(%error, name, "an old result cannot be removed");
                    continue;
                }
            }
            removed.push(format!("work:{RESULTS_DIR}/{name}"));
        }
        removed
    }

    /// A new directory for one call, so that nothing put there before is read.
    fn data_dir(&self) -> Result<PathBuf, String> {
        let directory = self.area.own_dir(DATA_DIR)?;
        loop {
            let path = directory.join(format!(
                "{}-{}",
                std::process::id(),
                self.made.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(format!("work:{DATA_DIR}: {error}")),
            }
        }
    }

    /// The envelope of a command as the result of a call.
    fn answer(&self, command: &str, mut envelope: Value) -> ToolOutput {
        reword(&mut envelope);
        self.area.show(&mut envelope);
        let Value::Object(envelope) = envelope else {
            return ToolOutput::error(format!("`{command}` printed no JSON object"));
        };
        let failed = envelope.get("ok") != Some(&Value::Bool(true));
        ToolOutput::structured(self.bounded(command, envelope)).with_error(failed)
    }

    /// `envelope` as the client gets it: a long one is kept in a file and summed
    /// up.
    fn bounded(&self, command: &str, envelope: Map<String, Value>) -> Map<String, Value> {
        let text = Value::Object(envelope.clone()).to_string();
        if text.len() <= MAX_RESULT_BYTES {
            return envelope;
        }
        let kept = self.keep_result(command, &text);
        if let Err(error) = &kept {
            tracing::warn!(%error, "a long result cannot be kept");
        }
        summary(&envelope, text.len(), kept)
    }

    /// The result of a failure the server found before starting the command.
    fn failed(&self, command: &str, error: CliError) -> ToolOutput {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        emit_error(
            command,
            Format::Json,
            error,
            &mut Io {
                out: &mut out,
                err: &mut err,
            },
        );
        match serde_json::from_slice(&out) {
            Ok(envelope) => self.answer(command, envelope),
            Err(error) => ToolOutput::error(format!("`{command}` failed: {error}")),
        }
    }

    fn execute(&self, invocation: &Invocation, context: &CallContext<'_>) -> ToolOutput {
        let command = invocation.command;
        let mut arguments = self.launcher.arguments.clone();
        arguments.extend(invocation.words.iter().map(OsString::from));
        arguments.extend([EXIT_FLAG, "--format=json"].map(OsString::from));
        arguments.extend(invocation.arguments.iter().cloned());
        let finished = mcp_child::run(
            &self.launcher.program,
            &arguments,
            self.area.work(),
            Duration::from_secs(self.max_seconds),
            context,
        );
        // Looked at again however the command ended: a failure can quote a file
        // as well as a result can.
        if !invocation.checked.iter().all(Checked::unchanged) {
            return ToolOutput::error(format!(
                "a path of this call changed while `{command}` ran, so its result is withheld; \
                 call again when nothing else changes the files"
            ));
        }
        let exited = match finished {
            Ok(Finished::Exited(exited)) => exited,
            Ok(Finished::Cancelled) => return ToolOutput::error("the call was cancelled"),
            Ok(Finished::TimedOut) => {
                return ToolOutput::error(format!(
                    "`{command}` was killed after {} seconds, the ceiling of this server \
                     (`--max-seconds`)",
                    self.max_seconds
                ));
            }
            Err(error) => {
                return self.refused(&format!("`{command}` cannot be run: {error}"));
            }
        };
        if exited.truncated {
            return ToolOutput::error(format!(
                "`{command}` printed more than a result can hold; ask for less"
            ));
        }
        match serde_json::from_slice(&exited.stdout) {
            Ok(envelope) => self.answer(command, envelope),
            Err(_) => self.refused(&format!(
                "`{command}` ended with {} and no result: {}",
                exited.status,
                exited.stderr.trim()
            )),
        }
    }

    fn check_years(&self, years: u64, ceiling: u64, unit: &str) -> Result<(), Stop> {
        if years > ceiling {
            return Err(Stop::Refused(format!(
                "{years} {unit} are above the ceiling of {ceiling} of this server (`--max-years`)"
            )));
        }
        Ok(())
    }
}

// --- the arguments of the tools ---------------------------------------------------------

/// A schema `describe` prints.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum SchemaChoice {
    Content,
    Output,
    Errors,
    Docs,
    Rules,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DescribeArguments {
    /// A published schema to print instead of the capabilities.
    schema: Option<SchemaChoice>,
    /// With `schema` `output`: the command whose output schema to print, as
    /// `capabilities` names it (`lab-run`).
    command: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ValidateArguments {
    /// Content layer directories, base first (default: the game's own content).
    content: Option<Vec<String>>,
    /// Fail on warnings too.
    warnings_as_errors: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TestRulesArguments {
    /// Rule test files, or directories searched for them.
    paths: Vec<String>,
    /// Content layer directories, base first.
    content: Option<Vec<String>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunArguments {
    /// Years to simulate; give this or `ticks`.
    years: Option<u32>,
    /// Ticks to run; give this or `years`.
    ticks: Option<u64>,
    /// World seed (default 1); a save carries its own.
    seed: Option<u64>,
    /// Scenario of a new game.
    scenario: Option<String>,
    /// A save file to resume.
    from_save: Option<String>,
    /// Content layer directories, base first.
    content: Option<Vec<String>>,
    /// Write the final state to this new file of the work directory
    /// (`.prvs`).
    save_out: Option<String>,
    /// Write the run to this new file of the work directory (`.prvr`).
    replay_out: Option<String>,
    /// Keep every N-th tick hash in the replay.
    hash_interval: Option<u64>,
    /// Threads the decide systems run on (default 1); the hashes do not depend
    /// on it.
    threads: Option<u32>,
}

/// The state a tool reads: a save, or a replay played to a tick.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InspectArguments {
    /// A save or replay file.
    file: String,
    /// For a replay: the tick to play to (default its end).
    tick: Option<u64>,
    /// Content layer directories a replay is built from.
    content: Option<Vec<String>>,
    /// Play a replay recorded with other content or another map.
    ignore_identity: Option<bool>,
    /// Only this table.
    table: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QueryArguments {
    /// A save or replay file.
    file: String,
    /// The table to read.
    table: String,
    /// A rule-language condition the rows satisfy.
    r#where: Option<String>,
    /// The columns to read (default: all).
    select: Option<Vec<String>>,
    /// A column to order by, `column` or `column:desc`.
    order_by: Option<String>,
    /// The most rows to return.
    limit: Option<u32>,
    /// For a replay: the tick to play to (default its end).
    tick: Option<u64>,
    /// Content layer directories a replay is built from.
    content: Option<Vec<String>>,
    /// Play a replay recorded with other content or another map.
    ignore_identity: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExplainArguments {
    /// A save or replay file.
    file: String,
    /// A rule-language expression to evaluate part by part.
    expr: Option<String>,
    /// The rows the expression or the event is about, each `name=slot`.
    scopes: Option<Vec<String>>,
    /// A cell, `table:row:column`: what wrote it last.
    cell: Option<String>,
    /// A cell, `table:row:column`: what its value is made of.
    why: Option<String>,
    /// A balance, `table:row:column`: what came into and left it in the month.
    postings: Option<String>,
    /// What the commands and events of the tick decided.
    decisions: Option<bool>,
    /// Why this content event did or did not happen.
    event: Option<String>,
    /// What was decided for this actor, `slot` or `table=slot`.
    actor: Option<String>,
    /// For a replay: the tick to play to (default its end); with `actor`, the
    /// tick of the decision (default the last one it decided in).
    tick: Option<u64>,
    /// Content layer directories a replay (or, with `why`, a save) is built
    /// from.
    content: Option<Vec<String>>,
    /// Play a replay (or, with `why`, load a save) made with other content or
    /// another map.
    ignore_identity: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DiffArguments {
    /// The save or replay to compare from.
    a: String,
    /// The save or replay to compare with it.
    b: String,
    /// For replays: the tick to play to.
    tick: Option<u64>,
    /// Content layer directories a replay is built from.
    content: Option<Vec<String>>,
    /// Play replays recorded with other content or another map.
    ignore_identity: Option<bool>,
    /// The most differences to return.
    limit: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct VerifyArguments {
    /// A replay file.
    file: String,
    /// Content layer directories.
    content: Option<Vec<String>>,
    /// Play a replay recorded with other content or another map.
    ignore_identity: Option<bool>,
    /// Threads the decide systems run on (default 1); the hashes do not depend
    /// on it.
    threads: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BisectArguments {
    /// A replay file.
    file: String,
    /// A trace file to compare the replay with.
    trace: Option<String>,
    /// A second replay to play beside it.
    against: Option<String>,
    /// Content layer directories of the second replay.
    against_content: Option<Vec<String>>,
    /// Content layer directories.
    content: Option<Vec<String>>,
    /// Play a replay recorded with other content or another map.
    ignore_identity: Option<bool>,
    /// The most differing cells to return.
    limit: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LabRunArguments {
    /// The experiment file (JSONC).
    experiment: String,
    /// The directory of the runs, in the work directory. The same call again
    /// plays only the seeds that have no run yet.
    out: String,
    /// Content layer directories, base first.
    content: Option<Vec<String>>,
    /// Worker threads.
    jobs: Option<u32>,
    /// Start no further seed after this long (at most half the ceiling of the
    /// server); `complete` says whether to call again.
    max_seconds: Option<u64>,
    /// Sample the memory of the seeds, for a soak.
    sample_memory: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LabReportArguments {
    /// The directory of a `lab_run`, in the work directory.
    dir: String,
    /// Also write the series of every seed to `series.csv`.
    csv: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LabCompareArguments {
    /// The directory to compare from.
    a: String,
    /// The directory to compare with it.
    b: String,
    /// Compare after this many years (default: the last sample year both have).
    at: Option<u32>,
}

// --- the commands the tools make ----------------------------------------------------------

fn describe(_: &Shared, arguments: DescribeArguments, call: &mut Invocation) -> Result<(), Stop> {
    let DescribeArguments { schema, command } = arguments;
    if matches!(schema, Some(SchemaChoice::Output)) != command.is_some() {
        return Err(Stop::Refused(
            "`command` goes with `schema` `output`, and `output` needs it".to_owned(),
        ));
    }
    let words: &'static [&'static str] = match schema {
        None => &["capabilities"],
        Some(SchemaChoice::Content) => &["schema", "content"],
        Some(SchemaChoice::Output) => &["schema", "output"],
        Some(SchemaChoice::Errors) => &["schema", "errors"],
        Some(SchemaChoice::Docs) => &["schema", "docs"],
        Some(SchemaChoice::Rules) => &["schema", "rules"],
    };
    call.command(
        if schema.is_some() {
            "schema"
        } else {
            "capabilities"
        },
        words,
    );
    if let Some(command) = command {
        // The one value of a client that is given by position: only a name of
        // the list, so it cannot be a flag.
        let known = OutputCommand::ALL
            .iter()
            .find(|known| known.name() == command)
            .ok_or_else(|| format!("no command has an output schema named `{command}`"))?;
        call.arguments.push(known.name().into());
    }
    Ok(())
}

fn validate(
    shared: &Shared,
    arguments: ValidateArguments,
    call: &mut Invocation,
) -> Result<(), Stop> {
    call.command("validate", &["validate"]);
    call.layers(&shared.area, "--content", arguments.content)?;
    call.switch("--warnings-as-errors", arguments.warnings_as_errors);
    Ok(())
}

fn test_rules(
    shared: &Shared,
    arguments: TestRulesArguments,
    call: &mut Invocation,
) -> Result<(), Stop> {
    call.command("test-rules", &["test-rules"]);
    if arguments.paths.is_empty() {
        return Err(Stop::Refused("`paths` is empty".to_owned()));
    }
    for text in &arguments.paths {
        let path = call.input(&shared.area, text, Kind::FileOrDir)?;
        call.positional(path);
    }
    call.layers(&shared.area, "--content", arguments.content)
}

fn run_simulation(
    shared: &Shared,
    arguments: RunArguments,
    call: &mut Invocation,
) -> Result<(), Stop> {
    call.command("run", &["run"]);
    if let Some(years) = arguments.years {
        shared.check_years(years.into(), shared.max_years.into(), "years")?;
    }
    if let Some(ticks) = arguments.ticks {
        let ceiling = u64::from(shared.max_years) * TICKS_PER_YEAR;
        shared.check_years(ticks, ceiling, "ticks")?;
    }
    call.number("--years", arguments.years);
    call.number("--ticks", arguments.ticks);
    call.number("--seed", arguments.seed);
    call.text("--scenario", arguments.scenario);
    call.optional_input(&shared.area, "--from-save", arguments.from_save)?;
    call.layers(&shared.area, "--content", arguments.content)?;
    for (flag, extension, text) in [
        ("--save-out", "prvs", arguments.save_out),
        ("--replay-out", "prvr", arguments.replay_out),
    ] {
        if let Some(text) = text {
            let path = call.keep(shared.area.output_file(&text, extension)?);
            call.value(flag, path);
        }
    }
    call.number("--hash-interval", arguments.hash_interval);
    call.number("--threads", arguments.threads);
    // The command keeps its crash bundle in the work directory and reads no
    // configuration of the user.
    let data = shared.data_dir()?;
    call.value("--data-dir", &data);
    call.value("--set", "log.file=false");
    call.data = Some(data);
    Ok(())
}

fn inspect(
    shared: &Shared,
    arguments: InspectArguments,
    call: &mut Invocation,
) -> Result<(), Stop> {
    call.command("inspect", &["inspect"]);
    let file = call.input(&shared.area, &arguments.file, Kind::File)?;
    call.positional(file);
    call.number("--tick", arguments.tick);
    call.layers(&shared.area, "--content", arguments.content)?;
    call.switch("--ignore-identity", arguments.ignore_identity);
    call.text("--table", arguments.table);
    Ok(())
}

fn query(shared: &Shared, arguments: QueryArguments, call: &mut Invocation) -> Result<(), Stop> {
    call.command("query", &["query"]);
    let file = call.input(&shared.area, &arguments.file, Kind::File)?;
    call.positional(file);
    call.value("--table", arguments.table);
    call.text("--where", arguments.r#where);
    if let Some(select) = arguments.select {
        call.value("--select", select.join(","));
    }
    call.text("--order-by", arguments.order_by);
    call.number("--limit", arguments.limit);
    call.number("--tick", arguments.tick);
    call.layers(&shared.area, "--content", arguments.content)?;
    call.switch("--ignore-identity", arguments.ignore_identity);
    Ok(())
}

fn explain(
    shared: &Shared,
    arguments: ExplainArguments,
    call: &mut Invocation,
) -> Result<(), Stop> {
    call.command("explain", &["explain"]);
    let file = call.input(&shared.area, &arguments.file, Kind::File)?;
    call.positional(file);
    call.text("--expr", arguments.expr);
    for scope in arguments.scopes.into_iter().flatten() {
        call.value("--scope", scope);
    }
    call.text("--cell", arguments.cell);
    call.text("--why", arguments.why);
    call.text("--postings", arguments.postings);
    call.switch("--decisions", arguments.decisions);
    call.text("--event", arguments.event);
    call.text("--actor", arguments.actor);
    call.number("--tick", arguments.tick);
    call.layers(&shared.area, "--content", arguments.content)?;
    call.switch("--ignore-identity", arguments.ignore_identity);
    Ok(())
}

fn diff(shared: &Shared, arguments: DiffArguments, call: &mut Invocation) -> Result<(), Stop> {
    call.command("diff", &["diff"]);
    for text in [&arguments.a, &arguments.b] {
        let file = call.input(&shared.area, text, Kind::File)?;
        call.positional(file);
    }
    call.number("--tick", arguments.tick);
    call.layers(&shared.area, "--content", arguments.content)?;
    call.switch("--ignore-identity", arguments.ignore_identity);
    call.number("--limit", arguments.limit);
    Ok(())
}

fn verify(shared: &Shared, arguments: VerifyArguments, call: &mut Invocation) -> Result<(), Stop> {
    call.command("replay", &["replay"]);
    let file = call.input(&shared.area, &arguments.file, Kind::File)?;
    call.positional(file);
    call.layers(&shared.area, "--content", arguments.content)?;
    call.switch("--ignore-identity", arguments.ignore_identity);
    call.number("--threads", arguments.threads);
    Ok(())
}

fn bisect(shared: &Shared, arguments: BisectArguments, call: &mut Invocation) -> Result<(), Stop> {
    call.command("bisect", &["bisect"]);
    let file = call.input(&shared.area, &arguments.file, Kind::File)?;
    call.positional(file);
    call.optional_input(&shared.area, "--trace", arguments.trace)?;
    call.optional_input(&shared.area, "--against", arguments.against)?;
    call.layers(&shared.area, "--against-content", arguments.against_content)?;
    call.layers(&shared.area, "--content", arguments.content)?;
    call.switch("--ignore-identity", arguments.ignore_identity);
    call.number("--limit", arguments.limit);
    Ok(())
}

fn lab_run(shared: &Shared, arguments: LabRunArguments, call: &mut Invocation) -> Result<(), Stop> {
    call.command("lab-run", &["lab", "run"]);
    let experiment = call.input(&shared.area, &arguments.experiment, Kind::File)?;
    let out = call.keep(shared.area.output_dir(&arguments.out)?);
    call.layers(&shared.area, "--content", arguments.content)?;
    // The ceilings are of what the experiment asks for. A file that does not
    // read is the same failure the command would report.
    let document = Document::read(&experiment).map_err(Stop::Failed)?;
    if !call.checked.iter().all(Checked::unchanged) {
        return Err(Stop::Refused(
            "a path of this call changed while the experiment was read".to_owned(),
        ));
    }
    let asked = &document.experiment;
    shared.check_years(asked.years.into(), shared.max_years.into(), "years")?;
    if asked.seeds.count > shared.max_seeds {
        return Err(Stop::Refused(format!(
            "{} seeds are above the ceiling of {} of this server (`--max-seeds`)",
            asked.seeds.count, shared.max_seeds
        )));
    }
    call.positional(experiment);
    call.value("--out", out);
    call.number("--jobs", arguments.jobs);
    // Half the ceiling: the seeds that are running then have the other half.
    let half = shared.max_seconds / 2;
    let budget = arguments.max_seconds.map_or(half, |asked| asked.min(half));
    call.number("--max-seconds", Some(budget));
    call.switch("--sample-memory", arguments.sample_memory);
    Ok(())
}

fn lab_report(
    shared: &Shared,
    arguments: LabReportArguments,
    call: &mut Invocation,
) -> Result<(), Stop> {
    call.command("lab-report", &["lab", "report"]);
    let dir = call.keep(shared.area.output_dir(&arguments.dir)?);
    call.positional(dir);
    call.switch("--csv", arguments.csv);
    Ok(())
}

fn lab_compare(
    shared: &Shared,
    arguments: LabCompareArguments,
    call: &mut Invocation,
) -> Result<(), Stop> {
    call.command("lab-compare", &["lab", "compare"]);
    for text in [&arguments.a, &arguments.b] {
        let dir = call.input(&shared.area, text, Kind::Dir)?;
        call.positional(dir);
    }
    call.number("--at", arguments.at);
    Ok(())
}

// --- the server ---------------------------------------------------------------------------

fn add<A: DeserializeOwned + JsonSchema + 'static>(
    server: &mut Server,
    shared: &Arc<Shared>,
    (name, writes, description): (&'static str, bool, &'static str),
    plan: fn(&Shared, A, &mut Invocation) -> Result<(), Stop>,
) -> Result<(), CliError> {
    server
        .add_tool(CommandTool {
            shared: Arc::clone(shared),
            name,
            description,
            writes,
            plan,
            arguments: PhantomData,
        })
        .map_err(|error| CliError::new(codes::INTERNAL, error.to_string()))
}

/// A server whose tools run the commands of `launcher`.
///
/// # Errors
///
/// `mcp.directory_invalid` when a root or the work directory cannot be used.
pub fn server(arguments: &McpArgs, launcher: Launcher) -> Result<Server, CliError> {
    let area = Area::open(&arguments.root, &arguments.work_dir)
        .map_err(|problem| CliError::new(codes::MCP_DIRECTORY, problem))?;
    let shared = Arc::new(Shared {
        area,
        launcher,
        max_seconds: arguments.max_seconds,
        max_years: arguments.max_years,
        max_seeds: arguments.max_seeds,
        made: AtomicU64::new(0),
        kept: Mutex::new(Kept::new(MAX_KEPT_BYTES)),
    });
    let mut server = Server::new(ServerInfo {
        name: "parva",
        version: env!("CARGO_PKG_VERSION"),
    })
    .with_instructions(INSTRUCTIONS);
    let server_ref = &mut server;
    let read = false;
    let writes = true;
    add(
        server_ref,
        &shared,
        (
            "describe",
            read,
            "What the game can do: its commands, flags, error codes and content kinds, or one of \
             its published schemas.",
        ),
        describe,
    )?;
    add(
        server_ref,
        &shared,
        (
            "validate_content",
            read,
            "Compile content and report every problem with its file, line and column.",
        ),
        validate,
    )?;
    add(
        server_ref,
        &shared,
        (
            "test_rules",
            read,
            "Run rule unit tests: conditions, values and effects against a small stated world.",
        ),
        test_rules,
    )?;
    add(
        server_ref,
        &shared,
        (
            "run_simulation",
            writes,
            "Run the simulation and report its final hash; optionally write a save and a replay \
             to new files of the work directory.",
        ),
        run_simulation,
    )?;
    add(
        server_ref,
        &shared,
        (
            "inspect_state",
            read,
            "Describe the tables, columns and systems of a save or a replay.",
        ),
        inspect,
    )?;
    add(
        server_ref,
        &shared,
        (
            "query_state",
            read,
            "Read the rows of a table of a save or a replay, filtered with a rule-language \
             condition.",
        ),
        query,
    )?;
    add(
        server_ref,
        &shared,
        (
            "explain_state",
            read,
            "Explain an expression, a cell, what a cell is made of, the postings of a balance, \
             the decisions of a tick or of an actor, or an event of a save or a replay.",
        ),
        explain,
    )?;
    add(
        server_ref,
        &shared,
        (
            "diff_states",
            read,
            "List what differs between two saves or replays, cell by cell.",
        ),
        diff,
    )?;
    add(
        server_ref,
        &shared,
        (
            "verify_replay",
            read,
            "Run a replay again and verify every recorded hash.",
        ),
        verify,
    )?;
    add(
        server_ref,
        &shared,
        (
            "bisect_replay",
            read,
            "Find the first tick, table and cell where a replay diverges.",
        ),
        bisect,
    )?;
    add(
        server_ref,
        &shared,
        (
            "lab_run",
            writes,
            "Play the seeds of an experiment and leave their series in a directory of the work \
             directory; call again while `complete` is false.",
        ),
        lab_run,
    )?;
    add(
        server_ref,
        &shared,
        (
            "lab_report",
            writes,
            "Report how the metrics of a lab_run directory are distributed and whether the \
             expectations of the experiment hold; writes report.json there.",
        ),
        lab_report,
    )?;
    add(
        server_ref,
        &shared,
        (
            "lab_compare",
            read,
            "Compare the runs of two lab_run directories, seed by seed.",
        ),
        lab_compare,
    )?;
    Ok(server)
}

/// Runs `mcp`: serves the client on stdin and stdout until stdin ends.
///
/// Stdout carries the protocol and nothing else, so this command prints an
/// envelope only when the server cannot start. A failure of the streams while
/// it serves is reported on stderr.
pub(crate) fn run(arguments: &McpArgs, format: Format, io: &mut Io<'_>) -> u8 {
    let launched = Launcher::this_binary()
        .map_err(|error| {
            CliError::new(
                codes::IO_READ,
                format!("the program cannot be located: {error}"),
            )
        })
        .and_then(|launcher| server(arguments, launcher));
    let server = match launched {
        Ok(server) => server,
        Err(error) => return emit_error("mcp", format, error, io),
    };
    // Not the streams of `io`: the server writes from two threads.
    match server.serve(io::stdin().lock(), io::stdout()) {
        Ok(()) => exit::OK,
        // The client closed the pipe: it is gone, which is how a session ends.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => exit::OK,
        Err(error) => emit_error(
            "mcp",
            Format::Text,
            CliError::new(codes::IO_WRITE, format!("the client: {error}")),
            io,
        ),
    }
}

/// The result `schema output mcp` describes: there is none.
pub(crate) type McpResult = Nothing;

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(file: &str) -> Result<Saved, String> {
        Ok(Saved {
            file: file.to_owned(),
            removed: Vec::new(),
        })
    }

    #[test]
    fn a_summary_keeps_what_says_how_the_command_ended() {
        let envelope = json!({
            "schema_version": 1,
            "command": "query",
            "ok": false,
            "result": { "total": 3, "rows": "x".repeat(MAX_RESULT_BYTES) },
            "error": { "code": "a.b", "message": "é".repeat(MAX_SUMMARY_FIELD_BYTES) },
        });
        let Value::Object(envelope) = envelope else {
            unreachable!("an object");
        };
        let summed = summary(&envelope, 60_000, saved("work:r.json"));
        assert_eq!(summed["truncated"].get("removed"), None);
        assert_eq!(summed["ok"], false);
        assert_eq!(summed["error"]["code"], "a.b");
        assert_eq!(summed["result"], json!({ "total": 3 }));
        assert_eq!(summed["truncated"]["omitted"], json!(["rows"]));
        assert_eq!(summed["truncated"]["file"], "work:r.json");
        assert_eq!(summed["truncated"].get("file_error"), None);
        assert!(Value::Object(summed).to_string().len() <= MAX_RESULT_BYTES);
    }

    #[test]
    fn a_summary_says_that_it_left_the_details_of_an_error_out() {
        let envelope = Map::from_iter([
            ("ok".to_owned(), Value::Bool(false)),
            ("result".to_owned(), Value::Null),
            (
                "error".to_owned(),
                json!({ "code": "a.b", "details": ["x".repeat(MAX_RESULT_BYTES)] }),
            ),
        ]);
        let summed = summary(&envelope, 60_000, Err("work:r.json: full".to_owned()));
        assert_eq!(summed["error"]["details"], Value::Null);
        assert_eq!(summed["truncated"]["omitted"], json!(["error.details"]));
        assert_eq!(summed["truncated"]["file"], Value::Null);
        assert_eq!(summed["truncated"]["file_error"], "work:r.json: full");
    }

    #[test]
    fn a_result_of_many_short_fields_is_dropped() {
        let many: Map<String, Value> = (0..100)
            .map(|index| (index.to_string(), "x".repeat(1_000).into()))
            .collect();
        let envelope = Map::from_iter([
            ("ok".to_owned(), Value::Bool(true)),
            ("result".to_owned(), Value::Object(many)),
        ]);
        let summed = summary(&envelope, 100_000, saved("work:r.json"));
        assert_eq!(summed["result"], Value::Null);
        assert_eq!(summed["truncated"]["omitted"], json!(["result"]));
        assert!(Value::Object(summed).to_string().len() <= MAX_RESULT_BYTES);
    }

    #[test]
    fn a_server_removes_only_its_own_old_results_and_says_so() {
        let base = std::env::temp_dir().join(format!("parva-mcp-kept-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (root, work) = (base.join("root"), base.join("work"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(work.join(RESULTS_DIR)).unwrap();
        let other = work.join(RESULTS_DIR).join("query-1-0.json");
        fs::write(&other, "x".repeat(100)).unwrap();
        let shared = Shared {
            area: Area::open(&[root], &work).unwrap(),
            launcher: Launcher {
                program: PathBuf::new(),
                arguments: Vec::new(),
            },
            max_seconds: 1,
            max_years: 1,
            max_seeds: 1,
            made: AtomicU64::new(0),
            // Room for two of the results below, not for three.
            kept: Mutex::new(Kept::new(3 * MAX_RESULT_BYTES as u64)),
        };
        let envelope = Map::from_iter([(
            "result".to_owned(),
            json!({ "rows": "x".repeat(MAX_RESULT_BYTES) }),
        )]);
        let summaries: Vec<_> = (0..3)
            .map(|_| shared.bounded("query", envelope.clone()))
            .collect();
        let shown: Vec<&str> = summaries
            .iter()
            .map(|summed| summed["truncated"]["file"].as_str().unwrap())
            .collect();
        let paths: Vec<PathBuf> = shown
            .iter()
            .map(|shown| work.join(shown.strip_prefix("work:").unwrap()))
            .collect();
        assert_eq!(summaries[1]["truncated"].get("removed"), None);
        assert_eq!(
            summaries[2]["truncated"]["removed"],
            json!({ "count": 1, "files": [shown[0]] })
        );
        assert!(!paths[0].exists(), "the oldest is gone");
        assert!(paths[1].exists() && paths[2].exists());
        assert!(other.exists(), "not a file of this server");
        let problem = shared.area.input(shown[0], Kind::File).err().unwrap();
        assert!(problem.contains("probably removed"), "{problem}");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_summary_names_only_so_many_removed_results() {
        let removed: Vec<String> = (0..700).map(|index| format!("work:{index}")).collect();
        let summed = summary(
            &Map::new(),
            60_000,
            Ok(Saved {
                file: "work:r.json".to_owned(),
                removed,
            }),
        );
        assert_eq!(summed["truncated"]["removed"]["count"], 700);
        let named = summed["truncated"]["removed"]["files"].as_array().unwrap();
        assert_eq!(named.len(), MAX_REMOVED_NAMED);
        assert_eq!(named[0], "work:0");
    }

    #[test]
    fn the_oldest_long_results_give_way_to_new_ones() {
        let mut kept = Kept::new(25);
        assert!(kept.add("a".to_owned(), 10).is_empty());
        assert!(kept.add("b".to_owned(), 10).is_empty());
        assert_eq!(kept.add("c".to_owned(), 10), ["a"]);
        // One that does not fit by itself stays until the next.
        assert_eq!(kept.add("d".to_owned(), 100), ["b", "c"]);
        assert_eq!(kept.add("e".to_owned(), 1), ["d"]);
        assert_eq!(kept.bytes, 1);
    }
}
