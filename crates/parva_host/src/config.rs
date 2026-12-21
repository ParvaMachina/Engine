//! Typed, schema-described engine configuration.
//!
//! [`EngineConfig`] is a plain struct of settings. It is built in layers, each
//! one on top of the one before:
//!
//! 1. the defaults ([`EngineConfig::default`]);
//! 2. the user's `config.jsonc` ([`EngineConfig::apply_file`], found through
//!    [`UserDirs::config_file`]);
//! 3. the command line, as `key=value` pairs ([`EngineConfig::set`]).
//!
//! The file is JSONC (comments and trailing commas are allowed). Its keys are
//! the sections and fields listed by [`EngineConfig::fields`], written as nested
//! objects; **a key that is not in the list is an error**
//! ([`CODE_UNKNOWN_KEY`]), with the nearest known name as a suggestion, and so is
//! a value of the wrong type or outside its range ([`CODE_INVALID_VALUE`]).
//! [`EngineConfig::schema_json`] writes the JSON Schema of the file for editors.
//!
//! The configuration has no free-form paths: every directory comes from
//! [`UserDirs`], so a configuration file cannot point the engine at a place of its
//! choosing. The file is untrusted input all the same: it is read through a size
//! ceiling ([`MAX_CONFIG_BYTES`]) and parsed with the content pipeline's bounded
//! JSONC parser.
//!
//! The configuration **cannot change the world hash**. Its settings pace and
//! observe a run (speed, saves, logging, the timeline, the development tools);
//! none of them is an input of the simulation. The tests run the same game under
//! several configurations and compare hashes.
//!
//! Development tools ([`Mode`]) set in release mode are refused when the
//! configuration is loaded ([`EngineConfig::check_mode`]).

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use parva_content::Limits;
use parva_content::jsonc::{self, Node, NodeValue};
use parva_sim::{MAX_CAUSALITY_CAPACITY, Shuffle};

use crate::autosave::AutosaveConfig;
use crate::build_id::BuildId;
use crate::dirs::UserDirs;
use crate::json;
use crate::logfile::{LogFileConfig, MAX_LOG_KEEP, MIN_LOG_BYTES};
use crate::mode::{Mode, ModeError};
use crate::recovery::RecoveryConfig;
use crate::session::HostConfig;
use crate::speed::{MAX_TICKS_PER_SECOND, Speed};
use crate::swap::ReplayContentPolicy;
use crate::timeline::{
    DEFAULT_KEYFRAME_BUDGET, DEFAULT_KEYFRAME_INTERVAL, DEFAULT_RECENT_WINDOW, TimelineConfig,
};

/// Error code of a key the configuration does not have (exit code 3).
pub const CODE_UNKNOWN_KEY: &str = "config.unknown_key";
/// Error code of a value that is of the wrong type, out of range, or a file that
/// is not valid JSONC or too large (exit code 3).
pub const CODE_INVALID_VALUE: &str = "config.invalid_value";
/// Error code of a file or directory that could not be read or made (exit code 3).
pub const CODE_IO_FAILED: &str = "config.io_failed";

/// The largest configuration file read, in bytes.
pub const MAX_CONFIG_BYTES: u64 = 64 * 1024;

/// How much a log line is worth: the least important level that is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
    /// Only errors.
    Error,
    /// Errors and warnings.
    Warn,
    /// Plus the host's progress notes.
    #[default]
    Info,
    /// Plus details for developers.
    Debug,
    /// Everything.
    Trace,
}

impl LogLevel {
    const NAMES: &'static [&'static str] = &["error", "warn", "info", "debug", "trace"];

    /// `error`, `warn`, `info`, `debug` or `trace`.
    pub const fn as_str(self) -> &'static str {
        match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
            LogLevel::Trace => "trace",
        }
    }

    /// The level called `name`.
    pub fn parse(name: &str) -> Option<LogLevel> {
        match name {
            "error" => Some(LogLevel::Error),
            "warn" => Some(LogLevel::Warn),
            "info" => Some(LogLevel::Info),
            "debug" => Some(LogLevel::Debug),
            "trace" => Some(LogLevel::Trace),
            _ => None,
        }
    }

    /// The matching `tracing` level.
    pub const fn to_tracing(self) -> tracing::Level {
        match self {
            LogLevel::Error => tracing::Level::ERROR,
            LogLevel::Warn => tracing::Level::WARN,
            LogLevel::Info => tracing::Level::INFO,
            LogLevel::Debug => tracing::Level::DEBUG,
            LogLevel::Trace => tracing::Level::TRACE,
        }
    }
}

/// How the order of systems is shuffled, to find a game that depends on it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShuffleMode {
    /// Not shuffled.
    #[default]
    Off,
    /// The order of the systems is.
    Systems,
    /// The systems and the entities inside each system's effects are.
    Entities,
}

impl ShuffleMode {
    const NAMES: &'static [&'static str] = &["off", "systems", "entities"];

    /// `off`, `systems` or `entities`.
    pub const fn as_str(self) -> &'static str {
        match self {
            ShuffleMode::Off => "off",
            ShuffleMode::Systems => "systems",
            ShuffleMode::Entities => "entities",
        }
    }

    fn parse(name: &str) -> Option<ShuffleMode> {
        match name {
            "off" => Some(ShuffleMode::Off),
            "systems" => Some(ShuffleMode::Systems),
            "entities" => Some(ShuffleMode::Entities),
            _ => None,
        }
    }
}

/// Pacing and queues of the host ([`HostConfig`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostSettings {
    /// Ticks per second at the start; `0` starts paused.
    pub speed: u64,
    /// Milliseconds between the frames of a session's thread.
    pub frame_interval_ms: u64,
    /// Milliseconds of wall time one frame may spend running ticks.
    pub frame_budget_ms: u64,
    /// Most ticks one frame runs.
    pub max_ticks_per_frame: u64,
    /// Most owed ticks kept when the host falls behind.
    pub max_catch_up_ticks: u64,
    /// Commands the queue holds before submissions answer `Busy`.
    pub command_capacity: u64,
    /// Refusals kept for the interface.
    pub refusal_log_capacity: u64,
    /// Whether to time every system stage.
    pub time_systems: bool,
}

/// The autosave ([`AutosaveConfig`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutosaveSettings {
    /// Whether the host writes autosaves.
    pub enabled: bool,
    /// How many autosaves to keep.
    pub keep: u64,
    /// Ticks between two autosaves.
    pub interval_ticks: u64,
}

/// The crash bundle ([`RecoveryConfig`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoverySettings {
    /// Whether the host writes a bundle when a tick fails.
    pub enabled: bool,
    /// Whether to capture the backtrace of a panic.
    pub capture_backtrace: bool,
    /// How many of the last commands and tick hashes the bundle's log tail keeps.
    pub log_tail: u64,
}

/// The timeline ([`TimelineConfig`]); a development tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineSettings {
    /// Whether the host keeps a timeline.
    pub enabled: bool,
    /// Ticks between two keyframes.
    pub interval: u64,
    /// Mebibytes keyframes may hold alone before old ones are thinned.
    pub budget_mib: u64,
    /// Ticks behind the head that thinning leaves alone.
    pub recent_window: u64,
}

/// The log ([`LogFileConfig`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogSettings {
    /// The least important level that is written.
    pub level: LogLevel,
    /// Whether to write a log file at all.
    pub file: bool,
    /// Kibibytes after which the log file rotates.
    pub max_file_kib: u64,
    /// How many rotated files to keep.
    pub keep: u64,
}

/// The development tools ([`Mode::Dev`] only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevSettings {
    /// Whether to record which writer last changed each cell.
    pub attribution: bool,
    /// Records the causality log keeps; `0` switches it off.
    pub causality: u64,
    /// Verify the caches every this many ticks; `0` switches it off.
    pub cache_verification_every: u64,
    /// How to shuffle the order of systems.
    pub shuffle: ShuffleMode,
    /// The seed the shuffled orders are drawn from.
    pub shuffle_seed: u64,
    /// Whether a running game rebuilds and swaps content when its files change.
    pub hot_reload: bool,
    /// What a replay of a run with content swaps carries of the content.
    pub replay_content: ReplayContentPolicy,
}

/// Every setting of the engine. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineConfig {
    /// The run mode.
    pub mode: Mode,
    /// Pacing and queues.
    pub host: HostSettings,
    /// The autosave.
    pub autosave: AutosaveSettings,
    /// The crash bundle.
    pub recovery: RecoverySettings,
    /// The timeline.
    pub timeline: TimelineSettings,
    /// The log.
    pub log: LogSettings,
    /// The development tools.
    pub dev: DevSettings,
}

impl Default for EngineConfig {
    fn default() -> EngineConfig {
        let host = HostConfig::default();
        EngineConfig {
            mode: Mode::for_build(),
            host: HostSettings {
                speed: 0,
                frame_interval_ms: millis(host.frame_interval),
                frame_budget_ms: millis(host.frame_budget),
                max_ticks_per_frame: u64::from(host.max_ticks_per_frame),
                max_catch_up_ticks: u64::from(host.max_catch_up_ticks),
                command_capacity: host.command_capacity as u64,
                refusal_log_capacity: host.refusal_log_capacity as u64,
                time_systems: host.time_systems,
            },
            autosave: AutosaveSettings {
                enabled: true,
                keep: 3,
                interval_ticks: 365,
            },
            recovery: RecoverySettings {
                enabled: true,
                capture_backtrace: true,
                log_tail: 64,
            },
            timeline: TimelineSettings {
                enabled: false,
                interval: DEFAULT_KEYFRAME_INTERVAL,
                budget_mib: DEFAULT_KEYFRAME_BUDGET / MIB,
                recent_window: DEFAULT_RECENT_WINDOW,
            },
            log: LogSettings {
                level: LogLevel::Info,
                file: true,
                max_file_kib: 8 * 1024,
                keep: 5,
            },
            dev: DevSettings {
                attribution: false,
                causality: 0,
                cache_verification_every: 0,
                shuffle: ShuffleMode::Off,
                shuffle_seed: 0,
                hot_reload: false,
                replay_content: ReplayContentPolicy::Embed,
            },
        }
    }
}

const MIB: u64 = 1024 * 1024;

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn narrow(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

// --- the field table -------------------------------------------------------

/// What a setting holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// `true` or `false`.
    Bool,
    /// A whole number in `min..=max`.
    Uint {
        /// Smallest value.
        min: u64,
        /// Largest value.
        max: u64,
    },
    /// One of these names.
    Choice(&'static [&'static str]),
}

/// A setting's value, in the form the table works with.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Value {
    Bool(bool),
    Uint(u64),
    Name(&'static str),
}

impl Value {
    fn flag(&self) -> bool {
        matches!(self, Value::Bool(true))
    }

    fn uint(&self) -> u64 {
        match self {
            Value::Uint(value) => *value,
            _ => 0,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Value::Name(name) => name,
            _ => "",
        }
    }

    fn to_json(&self) -> String {
        match self {
            Value::Bool(flag) => flag.to_string(),
            Value::Uint(value) => value.to_string(),
            Value::Name(name) => json::string(name),
        }
    }
}

struct FieldDef {
    path: &'static str,
    kind: FieldKind,
    doc: &'static str,
    dev_only: bool,
    get: fn(&EngineConfig) -> Value,
    set: fn(&mut EngineConfig, &Value),
}

macro_rules! flag {
    ($path:literal, $dev:literal, $doc:literal, $($field:ident).+) => {
        FieldDef {
            path: $path,
            kind: FieldKind::Bool,
            doc: $doc,
            dev_only: $dev,
            get: |c| Value::Bool(c.$($field).+),
            set: |c, v| c.$($field).+ = v.flag(),
        }
    };
}

macro_rules! number {
    ($path:literal, $min:expr, $max:expr, $dev:literal, $doc:literal, $($field:ident).+) => {
        FieldDef {
            path: $path,
            kind: FieldKind::Uint { min: $min, max: $max },
            doc: $doc,
            dev_only: $dev,
            get: |c| Value::Uint(c.$($field).+),
            set: |c, v| c.$($field).+ = v.uint(),
        }
    };
}

static FIELDS: &[FieldDef] = &[
    FieldDef {
        path: "mode",
        kind: FieldKind::Choice(&["dev", "release"]),
        doc: "The run mode. `dev` allows the development tools; `release` refuses them. Defaults to the mode of the build.",
        dev_only: false,
        get: |c| Value::Name(c.mode.as_str()),
        set: |c, v| c.mode = Mode::parse(v.name()).unwrap_or(c.mode),
    },
    number!(
        "host.speed",
        0,
        MAX_TICKS_PER_SECOND as u64,
        false,
        "Ticks per second the game starts at; 0 starts it paused.",
        host.speed
    ),
    number!(
        "host.frame_interval_ms",
        1,
        1000,
        false,
        "Milliseconds between the frames of the simulation thread.",
        host.frame_interval_ms
    ),
    number!(
        "host.frame_budget_ms",
        1,
        1000,
        false,
        "Milliseconds of wall time one frame may spend running ticks before it yields.",
        host.frame_budget_ms
    ),
    number!(
        "host.max_ticks_per_frame",
        1,
        100_000,
        false,
        "Most ticks one frame runs.",
        host.max_ticks_per_frame
    ),
    number!(
        "host.max_catch_up_ticks",
        1,
        1_000_000,
        false,
        "Most owed ticks kept when the host falls behind; the rest are dropped.",
        host.max_catch_up_ticks
    ),
    number!(
        "host.command_capacity",
        1,
        1_048_576,
        false,
        "Commands the queue holds before submissions are answered `Busy`.",
        host.command_capacity
    ),
    number!(
        "host.refusal_log_capacity",
        1,
        65_536,
        false,
        "Refused commands kept for the interface; the oldest are dropped.",
        host.refusal_log_capacity
    ),
    flag!(
        "host.time_systems",
        false,
        "Whether to time every system stage (two clock reads per stage per tick).",
        host.time_systems
    ),
    flag!(
        "autosave.enabled",
        false,
        "Whether the host writes numbered autosaves in the background.",
        autosave.enabled
    ),
    number!(
        "autosave.keep",
        1,
        1000,
        false,
        "How many autosaves to keep (the newest).",
        autosave.keep
    ),
    number!(
        "autosave.interval_ticks",
        1,
        100_000_000,
        false,
        "Ticks between two autosaves.",
        autosave.interval_ticks
    ),
    flag!(
        "recovery.enabled",
        false,
        "Whether the host writes a crash bundle when a tick fails.",
        recovery.enabled
    ),
    flag!(
        "recovery.capture_backtrace",
        false,
        "Whether to capture the backtrace of a panic into the crash bundle.",
        recovery.capture_backtrace
    ),
    number!(
        "recovery.log_tail",
        0,
        65_536,
        false,
        "How many of the last commands and tick hashes a crash bundle's log tail keeps.",
        recovery.log_tail
    ),
    flag!(
        "timeline.enabled",
        true,
        "Whether the host keeps keyframes so the game can seek back to an earlier tick.",
        timeline.enabled
    ),
    number!(
        "timeline.interval",
        1,
        1_000_000,
        true,
        "Ticks between two keyframes.",
        timeline.interval
    ),
    number!(
        "timeline.budget_mib",
        1,
        65_536,
        true,
        "Mebibytes keyframes may hold alone before old ones are thinned.",
        timeline.budget_mib
    ),
    number!(
        "timeline.recent_window",
        0,
        100_000_000,
        true,
        "Keyframes this many ticks behind the head or newer are thinned only after every older one is.",
        timeline.recent_window
    ),
    FieldDef {
        path: "log.level",
        kind: FieldKind::Choice(LogLevel::NAMES),
        doc: "The least important level that is written to the log.",
        dev_only: false,
        get: |c| Value::Name(c.log.level.as_str()),
        set: |c, v| c.log.level = LogLevel::parse(v.name()).unwrap_or(c.log.level),
    },
    flag!(
        "log.file",
        false,
        "Whether to write a log file in the user's log directory.",
        log.file
    ),
    number!(
        "log.max_file_kib",
        MIN_LOG_BYTES / 1024,
        1_048_576,
        false,
        "Kibibytes after which the log file rotates.",
        log.max_file_kib
    ),
    number!(
        "log.keep",
        0,
        MAX_LOG_KEEP as u64,
        false,
        "How many rotated log files to keep besides the active one.",
        log.keep
    ),
    flag!(
        "dev.attribution",
        true,
        "Whether to record which writer last changed each cell of the world.",
        dev.attribution
    ),
    number!(
        "dev.causality",
        0,
        MAX_CAUSALITY_CAPACITY as u64,
        true,
        "Records the causality log keeps; 0 switches it off.",
        dev.causality
    ),
    number!(
        "dev.cache_verification_every",
        0,
        1_000_000,
        true,
        "Verify the derived caches every this many ticks; 0 switches it off.",
        dev.cache_verification_every
    ),
    FieldDef {
        path: "dev.shuffle",
        kind: FieldKind::Choice(ShuffleMode::NAMES),
        doc: "Shuffle the order of systems (and of entities inside effects) to find a game that depends on it.",
        dev_only: true,
        get: |c| Value::Name(c.dev.shuffle.as_str()),
        set: |c, v| c.dev.shuffle = ShuffleMode::parse(v.name()).unwrap_or(c.dev.shuffle),
    },
    number!(
        "dev.shuffle_seed",
        0,
        u64::MAX,
        true,
        "The seed the shuffled orders are drawn from; it is not part of any hash.",
        dev.shuffle_seed
    ),
    flag!(
        "dev.hot_reload",
        true,
        "Whether a running game rebuilds and swaps content when its files change.",
        dev.hot_reload
    ),
    FieldDef {
        path: "dev.replay_content",
        kind: FieldKind::Choice(ReplayContentPolicy::NAMES),
        doc: "What a replay of a run with content swaps carries of the content: `embed` its source bundle (the replay runs anywhere) or only its `fingerprint` (smaller; the content is found in a local cache).",
        dev_only: true,
        get: |c| Value::Name(c.dev.replay_content.as_str()),
        set: |c, v| {
            c.dev.replay_content =
                ReplayContentPolicy::parse(v.name()).unwrap_or(c.dev.replay_content);
        },
    },
];

/// One setting, as [`EngineConfig::fields`] describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldInfo {
    /// The dotted path: `host.speed`, or `mode` at the top.
    pub path: &'static str,
    /// What the setting holds.
    pub kind: FieldKind,
    /// What it does.
    pub doc: &'static str,
    /// Whether the setting is a development tool, refused in release mode when it is switched on.
    pub dev_only: bool,
    /// The default, written as JSON.
    pub default: String,
}

fn field(path: &str) -> Option<&'static FieldDef> {
    FIELDS.iter().find(|field| field.path == path)
}

/// The settings that switch a development tool on. Setting one of them away from its
/// default (everything is off by default) in release mode is refused; the tunables
/// of a tool that stays off are harmless.
const DEV_SWITCHES: &[&str] = &[
    "timeline.enabled",
    "dev.attribution",
    "dev.causality",
    "dev.cache_verification_every",
    "dev.shuffle",
    "dev.hot_reload",
];

fn is_switched_on(field: &FieldDef, config: &EngineConfig) -> bool {
    DEV_SWITCHES.contains(&field.path)
        && (field.get)(config) != (field.get)(&EngineConfig::default())
}

// --- errors ------------------------------------------------------------------

fn hint(suggestion: &Option<String>) -> String {
    match suggestion {
        Some(name) => format!("; did you mean `{name}`?"),
        None => String::new(),
    }
}

/// Why a configuration could not be read or applied.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A key the configuration does not have.
    #[error("{origin}: unknown key `{key}`{}", hint(.suggestion))]
    UnknownKey {
        /// Where it was written (`file:line:column` or the flag).
        origin: String,
        /// The key, as a dotted path.
        key: String,
        /// The nearest known name.
        suggestion: Option<String>,
    },
    /// A value of the wrong type or outside its range.
    #[error("{origin}: invalid value for `{key}`: {reason}")]
    InvalidValue {
        /// Where it was written.
        origin: String,
        /// The key, as a dotted path.
        key: String,
        /// What is wrong.
        reason: String,
    },
    /// The text is not valid JSONC, or is not an object.
    #[error("{origin}: {message}")]
    Syntax {
        /// Where it went wrong.
        origin: String,
        /// What went wrong.
        message: String,
    },
    /// The file is over the size ceiling.
    #[error(
        "{path}: the file is {size} bytes, over the {} byte ceiling",
        MAX_CONFIG_BYTES
    )]
    TooLarge {
        /// The file.
        path: String,
        /// Its size (at least, when it was cut short).
        size: u64,
    },
    /// The file could not be read.
    #[error("cannot read {path}: {source}")]
    Io {
        /// The file.
        path: String,
        /// The error.
        #[source]
        source: std::io::Error,
    },
    /// A development tool is switched on in release mode.
    #[error(transparent)]
    DevOnly(#[from] ModeError),
}

impl ConfigError {
    /// The stable error code: [`CODE_UNKNOWN_KEY`], [`CODE_INVALID_VALUE`],
    /// [`CODE_IO_FAILED`] or [`ModeError::CODE`].
    pub fn code(&self) -> &'static str {
        match self {
            ConfigError::UnknownKey { .. } => CODE_UNKNOWN_KEY,
            ConfigError::InvalidValue { .. }
            | ConfigError::Syntax { .. }
            | ConfigError::TooLarge { .. } => CODE_INVALID_VALUE,
            ConfigError::Io { .. } => CODE_IO_FAILED,
            ConfigError::DevOnly(_) => ModeError::CODE,
        }
    }
}

// --- reading -----------------------------------------------------------------

impl EngineConfig {
    /// Every setting, in the order the configuration lists them.
    pub fn fields() -> Vec<FieldInfo> {
        let defaults = EngineConfig::default();
        FIELDS
            .iter()
            .map(|field| FieldInfo {
                path: field.path,
                kind: field.kind,
                doc: field.doc,
                dev_only: field.dev_only,
                default: (field.get)(&defaults).to_json(),
            })
            .collect()
    }

    /// Applies the JSONC `text` on top of this configuration. `origin` names the
    /// text in messages (a file name). Nothing changes when it fails.
    ///
    /// # Errors
    ///
    /// [`ConfigError`]: a syntax error, an unknown key, or an invalid value; the
    /// first one in document order.
    pub fn apply_jsonc(&mut self, text: &str, origin: &str) -> Result<(), ConfigError> {
        let limits = Limits::default();
        let root = jsonc::parse(text, 0, &limits).map_err(|issues| {
            let issue = issues.into_iter().next();
            let (offset, message) = issue
                .map(|issue| (issue.offset, issue.message))
                .unwrap_or_default();
            let (line, column) = line_column(text, offset);
            ConfigError::Syntax {
                origin: format!("{origin}:{line}:{column}"),
                message,
            }
        })?;
        if root.members().is_none() {
            let (line, column) = line_column(text, root.span.start as usize);
            return Err(ConfigError::Syntax {
                origin: format!("{origin}:{line}:{column}"),
                message: format!("expected an object, found {}", root.type_name()),
            });
        }
        let mut next = self.clone();
        let mut walker = Walker {
            text,
            origin,
            config: &mut next,
        };
        walker.object(&root, "")?;
        *self = next;
        Ok(())
    }

    /// Applies the configuration file at `path`, when it exists. Returns whether
    /// it did. A file over [`MAX_CONFIG_BYTES`], or one that is not a regular
    /// file, is refused.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] for an unreadable, oversize or invalid file.
    pub fn apply_file(&mut self, path: &Path) -> Result<bool, ConfigError> {
        let shown = path.display().to_string();
        let io = |source| ConfigError::Io {
            path: shown.clone(),
            source,
        };
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(io(error)),
        };
        let meta = file.metadata().map_err(&io)?;
        if !meta.is_file() {
            return Err(io(std::io::Error::other("not a regular file")));
        }
        if meta.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge {
                path: shown,
                size: meta.len(),
            });
        }
        // The length above can be stale, so the read is bounded as well.
        let mut bytes = Vec::new();
        file.take(MAX_CONFIG_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(&io)?;
        if bytes.len() as u64 > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge {
                path: shown,
                size: bytes.len() as u64,
            });
        }
        let text = String::from_utf8(bytes).map_err(|_| ConfigError::Syntax {
            origin: shown.clone(),
            message: "the file is not valid UTF-8".to_owned(),
        })?;
        let name = path
            .file_name()
            .map_or_else(|| shown.clone(), |name| name.to_string_lossy().into_owned());
        self.apply_jsonc(&text, &name)?;
        Ok(true)
    }

    /// Sets one setting from the command line: `key` is the dotted path
    /// (`host.speed`), `value` is how it is written there (`true`, `120`, `dev`).
    ///
    /// # Errors
    ///
    /// [`ConfigError::UnknownKey`] or [`ConfigError::InvalidValue`]; nothing changes.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), ConfigError> {
        let origin = format!("--set {key}");
        let Some(def) = field(key) else {
            return Err(ConfigError::UnknownKey {
                origin,
                key: key.to_owned(),
                suggestion: nearest(key, FIELDS.iter().map(|field| field.path)),
            });
        };
        let invalid = |reason: String| ConfigError::InvalidValue {
            origin: origin.clone(),
            key: key.to_owned(),
            reason,
        };
        let parsed = match def.kind {
            FieldKind::Bool => match value {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => {
                    return Err(invalid(format!(
                        "expected `true` or `false`, found `{value}`"
                    )));
                }
            },
            FieldKind::Uint { min, max } => {
                let number = (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| value.parse::<u64>().ok())
                    .flatten()
                    .ok_or_else(|| invalid(format!("expected a whole number, found `{value}`")))?;
                check_range(number, min, max).map_err(invalid)?;
                Value::Uint(number)
            }
            FieldKind::Choice(names) => match names.iter().find(|name| **name == value) {
                Some(&name) => Value::Name(name),
                None => return Err(invalid(choice_reason(names, value))),
            },
        };
        (def.set)(self, &parsed);
        Ok(())
    }

    /// The configuration of a run: the defaults, then `config.jsonc` of `dirs`
    /// (when it exists), then the `overrides` (`key`, `value`) in order, and
    /// finally the check that no development tool is on in release mode.
    ///
    /// # Errors
    ///
    /// The first [`ConfigError`] of any layer.
    pub fn load(dirs: &UserDirs, overrides: &[(&str, &str)]) -> Result<EngineConfig, ConfigError> {
        let mut config = EngineConfig::default();
        config.apply_file(&dirs.config_file())?;
        for (key, value) in overrides {
            config.set(key, value)?;
        }
        config.check_mode()?;
        Ok(config)
    }

    /// Whether the development tools switched on are allowed by the mode.
    ///
    /// # Errors
    ///
    /// [`ModeError`] naming the first development tool that is on in release mode.
    pub fn check_mode(&self) -> Result<(), ModeError> {
        if self.mode.is_dev() {
            return Ok(());
        }
        match FIELDS.iter().find(|field| is_switched_on(field, self)) {
            Some(field) => Err(ModeError {
                feature: field.path,
            }),
            None => Ok(()),
        }
    }
}

struct Walker<'a> {
    text: &'a str,
    origin: &'a str,
    config: &'a mut EngineConfig,
}

impl Walker<'_> {
    fn at(&self, offset: u32) -> String {
        let (line, column) = line_column(self.text, offset as usize);
        format!("{}:{line}:{column}", self.origin)
    }

    fn object(&mut self, node: &Node, prefix: &str) -> Result<(), ConfigError> {
        for member in node.members().unwrap_or_default() {
            let path = if prefix.is_empty() {
                member.key.clone()
            } else {
                format!("{prefix}.{}", member.key)
            };
            if let Some(def) = field(&path) {
                let value = self.value(def, &member.value, &path)?;
                (def.set)(self.config, &value);
                continue;
            }
            let section = format!("{path}.");
            if FIELDS.iter().any(|field| field.path.starts_with(&section)) {
                if member.value.members().is_none() {
                    return Err(ConfigError::InvalidValue {
                        origin: self.at(member.value.span.start),
                        key: path,
                        reason: format!("expected an object, found {}", member.value.type_name()),
                    });
                }
                self.object(&member.value, &path)?;
                continue;
            }
            // The names that could stand here: the fields and sections one level
            // below the prefix.
            let siblings = FIELDS.iter().filter_map(|field| {
                let rest = if prefix.is_empty() {
                    field.path
                } else {
                    field.path.strip_prefix(prefix)?.strip_prefix('.')?
                };
                Some(rest.split('.').next().unwrap_or(rest))
            });
            let suggestion = nearest(&member.key, siblings).map(|name| {
                if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}.{name}")
                }
            });
            return Err(ConfigError::UnknownKey {
                origin: self.at(member.key_span.start),
                key: path,
                suggestion,
            });
        }
        Ok(())
    }

    fn value(&self, def: &FieldDef, node: &Node, path: &str) -> Result<Value, ConfigError> {
        let invalid = |reason: String| ConfigError::InvalidValue {
            origin: self.at(node.span.start),
            key: path.to_owned(),
            reason,
        };
        match (def.kind, &node.value) {
            (FieldKind::Bool, NodeValue::Bool(flag)) => Ok(Value::Bool(*flag)),
            (FieldKind::Bool, _) => Err(invalid(format!(
                "expected a boolean, found {}",
                node.type_name()
            ))),
            (FieldKind::Uint { min, max }, NodeValue::Number(number)) => {
                let Some(number) = number.as_u64() else {
                    return Err(invalid(format!(
                        "expected a whole number from {min} to {max}, found {}",
                        number_text(node)
                    )));
                };
                check_range(number, min, max).map_err(invalid)?;
                Ok(Value::Uint(number))
            }
            (FieldKind::Uint { min, max }, _) => Err(invalid(format!(
                "expected a whole number from {min} to {max}, found {}",
                node.type_name()
            ))),
            (FieldKind::Choice(names), NodeValue::String(text)) => {
                match names.iter().find(|name| **name == text.as_str()) {
                    Some(&name) => Ok(Value::Name(name)),
                    None => Err(invalid(choice_reason(names, text))),
                }
            }
            (FieldKind::Choice(names), _) => Err(invalid(format!(
                "expected one of {}, found {}",
                quoted(names),
                node.type_name()
            ))),
        }
    }
}

fn number_text(node: &Node) -> String {
    node.to_json().to_string()
}

fn check_range(value: u64, min: u64, max: u64) -> Result<(), String> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(format!("{value} is outside {min} to {max}"))
    }
}

fn quoted(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn choice_reason(names: &[&str], found: &str) -> String {
    format!("expected one of {}, found `{found}`", quoted(names))
}

/// One-based line and column (in characters) of byte `offset` in `text`.
fn line_column(text: &str, offset: usize) -> (usize, usize) {
    let mut end = offset.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let before = &text[..end];
    let line = before.matches('\n').count() + 1;
    let column = before
        .rsplit('\n')
        .next()
        .map_or(0, |last| last.chars().count())
        + 1;
    (line, column)
}

/// The candidate closest to `key`, when one is close enough to be a typo.
fn nearest<'a>(key: &str, candidates: impl Iterator<Item = &'a str>) -> Option<String> {
    let allowed = key.chars().count().div_ceil(3).clamp(1, 3);
    let mut best: Option<(usize, &str)> = None;
    for candidate in candidates {
        let distance = edit_distance(key, candidate);
        if distance <= allowed && best.is_none_or(|(least, _)| distance < least) {
            best = Some((distance, candidate));
        }
    }
    best.map(|(_, name)| name.to_owned())
}

/// Levenshtein distance. Both strings are short (keys are bounded by the parser).
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if ca == *cb {
                diagonal
            } else {
                1 + diagonal.min(above).min(row[j])
            };
            diagonal = above;
        }
    }
    row[b.len()]
}

// --- writing -----------------------------------------------------------------

/// What a leaf of the tree holds: a ready JSON value, or an object still to be laid out.
enum Leaf {
    Raw(String),
    Object(json::Object),
}

/// A tree of `path` segments, to write the flat table as nested objects.
enum Tree {
    Leaf(Leaf),
    Branch(Vec<(&'static str, Tree)>),
}

impl Tree {
    fn root() -> Tree {
        Tree::Branch(Vec::new())
    }

    fn insert(&mut self, path: &'static str, leaf: Leaf) {
        let Tree::Branch(children) = self else {
            return;
        };
        match path.split_once('.') {
            None => children.push((path, Tree::Leaf(leaf))),
            Some((head, rest)) => {
                let index = match children.iter().position(|(name, _)| *name == head) {
                    Some(index) => index,
                    None => {
                        children.push((head, Tree::Branch(Vec::new())));
                        children.len() - 1
                    }
                };
                children[index].1.insert(rest, leaf);
            }
        }
    }

    /// As a plain nested object, its opening brace at `depth` levels of indent.
    fn render(&self, depth: usize) -> String {
        match self {
            Tree::Leaf(Leaf::Raw(json)) => json.clone(),
            Tree::Leaf(Leaf::Object(object)) => object.render(depth),
            Tree::Branch(children) => {
                let mut object = json::Object::new();
                for (name, child) in children {
                    object = object.raw(name, child.render(depth + 1));
                }
                object.render(depth)
            }
        }
    }

    /// As a JSON Schema: every branch an object that refuses unknown properties.
    fn render_schema(&self, depth: usize, root: bool) -> String {
        match self {
            Tree::Leaf(_) => self.render(depth),
            Tree::Branch(children) => {
                let mut properties = json::Object::new();
                for (name, child) in children {
                    properties = properties.raw(name, child.render_schema(depth + 2, false));
                }
                let mut object = json::Object::new();
                if root {
                    object = object
                        .str("$schema", "https://json-schema.org/draft/2020-12/schema")
                        .str("title", "ParvaMachina engine configuration");
                }
                object
                    .str("type", "object")
                    .raw("additionalProperties", "false")
                    .raw("properties", properties.render(depth + 1))
                    .render(depth)
            }
        }
    }
}

impl EngineConfig {
    /// The effective configuration as pretty JSON, in the nested form the file
    /// is written in. Reading it back with [`EngineConfig::apply_jsonc`] gives
    /// the same configuration.
    pub fn to_json(&self) -> String {
        let mut tree = Tree::root();
        for field in FIELDS {
            tree.insert(field.path, Leaf::Raw((field.get)(self).to_json()));
        }
        tree.render(0)
    }

    /// The JSON Schema (draft 2020-12) of the configuration file: unknown
    /// properties are refused, ranges and choices are spelled out, and each
    /// property carries its default and what it does. Development tools are
    /// marked `x-dev-only`.
    pub fn schema_json() -> String {
        let defaults = EngineConfig::default();
        let mut tree = Tree::root();
        for field in FIELDS {
            let mut leaf = json::Object::new();
            match field.kind {
                FieldKind::Bool => leaf = leaf.str("type", "boolean"),
                FieldKind::Uint { min, max } => {
                    leaf = leaf
                        .str("type", "integer")
                        .num("minimum", min)
                        .num("maximum", max);
                }
                FieldKind::Choice(names) => {
                    let items: Vec<String> = names.iter().map(|name| json::string(name)).collect();
                    leaf = leaf
                        .str("type", "string")
                        .raw("enum", format!("[{}]", items.join(", ")));
                }
            }
            leaf = leaf
                .raw("default", (field.get)(&defaults).to_json())
                .str("description", field.doc);
            if field.dev_only {
                leaf = leaf.raw("x-dev-only", "true");
            }
            tree.insert(field.path, Leaf::Object(leaf));
        }
        tree.render_schema(0, true)
    }
}

// --- the settings the host takes ----------------------------------------------

impl EngineConfig {
    /// The host's pacing settings ([`Host::new`](crate::Host::new)).
    pub fn host_config(&self) -> HostConfig {
        let host = &self.host;
        HostConfig {
            speed: Speed::running(narrow(host.speed)).unwrap_or(Speed::Paused),
            frame_interval: Duration::from_millis(host.frame_interval_ms),
            frame_budget: Duration::from_millis(host.frame_budget_ms),
            max_ticks_per_frame: narrow(host.max_ticks_per_frame),
            max_catch_up_ticks: narrow(host.max_catch_up_ticks),
            command_capacity: usize::try_from(host.command_capacity).unwrap_or(usize::MAX),
            refusal_log_capacity: usize::try_from(host.refusal_log_capacity).unwrap_or(usize::MAX),
            time_systems: host.time_systems,
        }
    }

    /// The timeline's settings ([`Host::enable_timeline`](crate::Host::enable_timeline)).
    pub fn timeline_config(&self) -> TimelineConfig {
        TimelineConfig {
            interval: self.timeline.interval,
            budget_bytes: self.timeline.budget_mib.saturating_mul(MIB),
            recent_window: self.timeline.recent_window,
        }
    }

    /// The autosave's settings, writing into the autosave directory of `dirs`.
    pub fn autosave_config(&self, dirs: &UserDirs) -> AutosaveConfig {
        AutosaveConfig::new(
            dirs.autosave_dir(),
            usize::try_from(self.autosave.keep).unwrap_or(usize::MAX),
            self.autosave.interval_ticks,
        )
    }

    /// The crash bundle's settings, writing into the crash directory of `dirs`
    /// and naming `build` in the manifest.
    pub fn recovery_config(&self, dirs: &UserDirs, build: &BuildId) -> RecoveryConfig {
        let mut config = RecoveryConfig::new(dirs.crash_dir(), build.to_string());
        config.capture_backtrace = self.recovery.capture_backtrace;
        config.log_tail = usize::try_from(self.recovery.log_tail).unwrap_or(usize::MAX);
        config
    }

    /// The log file's settings, in the log directory of `dirs`.
    pub fn log_file_config(&self, dirs: &UserDirs) -> LogFileConfig {
        LogFileConfig::new(
            dirs.logs.clone(),
            self.log.max_file_kib.saturating_mul(1024),
            usize::try_from(self.log.keep).unwrap_or(usize::MAX),
        )
    }

    /// The shuffle the development settings ask for, if any.
    pub fn shuffle(&self) -> Option<Shuffle> {
        match self.dev.shuffle {
            ShuffleMode::Off => None,
            ShuffleMode::Systems => Some(Shuffle::systems(self.dev.shuffle_seed)),
            ShuffleMode::Entities => Some(Shuffle::with_entities(self.dev.shuffle_seed)),
        }
    }
}
