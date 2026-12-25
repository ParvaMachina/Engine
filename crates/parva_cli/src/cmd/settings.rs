//! The engine settings of a `run`: the data directory, the run mode, the
//! configuration (`config.jsonc` and `--set`), the development flags and the
//! log file.
//!
//! A development flag (`--shuffle-order`, `--verify-caches`, `--watch-content`,
//! `--replay-content`, `--inject-fault`) is refused with `mode.dev_only` in
//! release mode, and so is a development setting switched on by the file or by
//! `--set`.

use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use clap::{Args, ValueEnum};
use parva_host::{
    BuildId, ConfigError, EngineConfig, FaultKind, FaultPlan, LogFile, Mode, ReplayContentPolicy,
    UserDirs,
};
use parva_sim::Sim;
use tracing_subscriber::fmt::MakeWriter;

use super::LogLevel;
use crate::codes;
use crate::game::Game;
use crate::output::CliError;

/// The most ticks per second `--ticks-per-second` paces a run to.
pub(super) const MAX_PACE: u64 = 10_000;

/// The run mode, as `--mode` takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ModeArg {
    /// Development: the development flags are allowed.
    Dev,
    /// Release: they are refused.
    Release,
}

impl ModeArg {
    fn name(self) -> &'static str {
        match self {
            ModeArg::Dev => "dev",
            ModeArg::Release => "release",
        }
    }
}

/// What a replay carries of content swapped during the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ReplayContentArg {
    /// The content's source bundle: the replay runs anywhere.
    Embed,
    /// Only the fingerprint.
    Fingerprint,
}

impl ReplayContentArg {
    fn name(self) -> &'static str {
        match self {
            ReplayContentArg::Embed => ReplayContentPolicy::Embed.as_str(),
            ReplayContentArg::Fingerprint => ReplayContentPolicy::Fingerprint.as_str(),
        }
    }
}

/// The value of `--shuffle-order`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShuffleArg {
    /// The seed the orders are drawn from.
    pub seed: u64,
    /// Whether the entities inside effects are shuffled too.
    pub entities: bool,
}

fn parse_shuffle(text: &str) -> Result<ShuffleArg, String> {
    let (seed, scope) = text.split_once(':').unwrap_or((text, "systems"));
    let entities = match scope {
        "systems" => false,
        "entities" => true,
        other => return Err(format!("`{other}` is not `systems` or `entities`")),
    };
    let seed = seed
        .parse()
        .map_err(|_| format!("`{seed}` is not a seed (a whole number)"))?;
    Ok(ShuffleArg { seed, entities })
}

fn parse_fault(text: &str) -> Result<FaultPlan, String> {
    let (kind, tick) = text
        .split_once('@')
        .ok_or_else(|| "expected `<panic|error>@<tick>`".to_owned())?;
    let kind = match kind {
        "panic" => FaultKind::Panic,
        "error" => FaultKind::Error,
        other => return Err(format!("`{other}` is not `panic` or `error`")),
    };
    let tick = tick
        .parse()
        .map_err(|_| format!("`{tick}` is not a tick (a whole number)"))?;
    Ok(FaultPlan::new(tick, kind))
}

fn parse_setting(text: &str) -> Result<(String, String), String> {
    text.split_once('=')
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .ok_or_else(|| "expected `<key>=<value>`".to_owned())
}

/// The settings flags of `run`.
#[derive(Args, Clone, Debug, Default)]
pub struct RunSettingsArgs {
    /// Run mode; by default `dev` in a debug build and `release` otherwise.
    #[arg(long, value_enum)]
    pub mode: Option<ModeArg>,
    /// Directory for the engine's user files: `config.jsonc`, autosaves, crash
    /// bundles and logs. By default the platform's user directories.
    #[arg(long, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,
    /// Set a configuration value over `config.jsonc`, e.g.
    /// `recovery.enabled=false`; repeat for more.
    #[arg(long = "set", value_name = "KEY=VALUE", value_parser = parse_setting)]
    pub settings: Vec<(String, String)>,
    /// Shuffle the order of systems (`:entities` also the entities inside
    /// effects), drawn from this seed; the hashes must not change.
    /// Development mode only.
    #[arg(long, value_name = "SEED[:entities]", value_parser = parse_shuffle)]
    pub shuffle_order: Option<ShuffleArg>,
    /// Recompute every derived cache after every tick and compare. Development
    /// mode only.
    #[arg(long)]
    pub verify_caches: bool,
    /// Rebuild the content and swap it into the running simulation when a
    /// content file changes. Development mode only.
    #[arg(long)]
    pub watch_content: bool,
    /// Run at most this many ticks per second, so that content can be edited
    /// while the run goes on.
    #[arg(
        long,
        value_name = "N",
        requires = "watch_content",
        value_parser = clap::value_parser!(u64).range(1..=MAX_PACE)
    )]
    pub ticks_per_second: Option<u64>,
    /// What the replay carries of swapped content. Development mode only.
    #[arg(long, value_enum, requires = "watch_content")]
    pub replay_content: Option<ReplayContentArg>,
    /// Make the tick at `<tick>` fail on purpose (`panic@<tick>` or
    /// `error@<tick>`), to test what follows a halt. Development mode only.
    #[arg(long, value_name = "KIND@TICK", value_parser = parse_fault)]
    pub inject_fault: Option<FaultPlan>,
    /// Write numbered autosaves (every `autosave.interval_ticks` ticks) and the
    /// exit save into the data directory.
    #[arg(long)]
    pub autosave: bool,
}

/// The resolved settings of a run.
pub(crate) struct Settings {
    pub(crate) config: EngineConfig,
    /// `None` when the platform has no user directory and `--data-dir` is absent.
    pub(crate) dirs: Option<UserDirs>,
    /// Whether `--data-dir` was given.
    explicit_dirs: bool,
    pub(crate) build: BuildId,
    pub(crate) fault: Option<FaultPlan>,
    pub(crate) autosave: bool,
    pub(crate) watch: bool,
    pub(crate) pace: Option<u64>,
}

impl Settings {
    /// Whether the run needs a host and not the plain headless loop.
    pub(crate) fn needs_host(&self) -> bool {
        self.fault.is_some() || self.autosave || self.watch
    }

    /// Applies the development tools of the simulation itself.
    pub(crate) fn apply_to(&self, sim: &mut Sim) {
        sim.set_attribution(self.config.dev.attribution);
        sim.set_causality(match self.config.dev.causality {
            0 => None,
            capacity => Some(usize::try_from(capacity).unwrap_or(usize::MAX)),
        });
        sim.set_cache_verification(self.config.dev.cache_verification_every);
        sim.set_shuffle(self.config.shuffle());
    }

    /// Runs `f` with its log also written to the log file of the data
    /// directory, as `log.file` and `log.level` say.
    pub(crate) fn with_log<T>(
        &self,
        stderr: LogLevel,
        f: impl FnOnce() -> T,
    ) -> Result<T, CliError> {
        let Some(dirs) = self.dirs.as_ref().filter(|_| self.config.log.file) else {
            return Ok(f());
        };
        let file = match LogFile::open(self.config.log_file_config(dirs)) {
            Ok(file) => file,
            Err(error) if self.explicit_dirs => {
                return Err(CliError::new(
                    codes::CONFIG_IO,
                    format!("the log file: {error}"),
                ));
            }
            // The default directory of this machine is not writable: the run
            // does not depend on its log.
            Err(_) => return Ok(f()),
        };
        let file_level = match self.config.log.level {
            parva_host::LogLevel::Error => tracing::Level::ERROR,
            parva_host::LogLevel::Warn => tracing::Level::WARN,
            parva_host::LogLevel::Info => tracing::Level::INFO,
            parva_host::LogLevel::Debug => tracing::Level::DEBUG,
            parva_host::LogLevel::Trace => tracing::Level::TRACE,
        };
        let stderr = stderr.level();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(stderr.map_or(file_level, |level| level.max(file_level)))
            .with_writer(Tee {
                file,
                file_level,
                stderr,
            })
            .finish();
        Ok(tracing::subscriber::with_default(subscriber, f))
    }
}

/// Writes each log line to the log file and, as `--log-level` says, to stderr.
struct Tee {
    file: LogFile,
    file_level: tracing::Level,
    stderr: Option<tracing::Level>,
}

struct TeeWriter {
    file: Option<LogFile>,
    stderr: bool,
}

impl Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(file) = &mut self.file {
            file.write_all(buf)?;
        }
        if self.stderr {
            io::stderr().write_all(buf)?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.file {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

impl<'a> MakeWriter<'a> for Tee {
    type Writer = TeeWriter;

    fn make_writer(&'a self) -> TeeWriter {
        TeeWriter {
            file: Some(self.file.clone()),
            stderr: false,
        }
    }

    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> TeeWriter {
        TeeWriter {
            file: (*meta.level() <= self.file_level).then(|| self.file.clone()),
            stderr: self.stderr.is_some_and(|level| *meta.level() <= level),
        }
    }
}

/// `text` with a `'static` lifetime, leaked once per distinct value: the build
/// identity of the host takes the game's version that way.
fn static_text(text: &str) -> &'static str {
    static SEEN: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(found) = seen.get(text) {
        return found;
    }
    let leaked: &'static str = Box::leak(text.to_owned().into_boxed_str());
    seen.insert(leaked);
    leaked
}

fn config_error(error: &ConfigError) -> CliError {
    let code = codes::find(error.code()).copied();
    CliError::new(
        code.unwrap_or(codes::CONFIG_INVALID_VALUE),
        error.to_string(),
    )
}

/// The configuration of the run: defaults, `config.jsonc` of `dirs`, then
/// `overrides`.
fn load_config(
    dirs: Option<&UserDirs>,
    overrides: &[(&str, &str)],
) -> Result<EngineConfig, CliError> {
    match dirs {
        Some(dirs) => EngineConfig::load(dirs, overrides).map_err(|error| config_error(&error)),
        None => {
            let mut config = EngineConfig::default();
            for (key, value) in overrides {
                config
                    .set(key, value)
                    .map_err(|error| config_error(&error))?;
            }
            config
                .check_mode()
                .map_err(|error| CliError::new(codes::MODE_DEV_ONLY, error.to_string()))?;
            Ok(config)
        }
    }
}

/// Resolves the settings of a run of `game`.
pub(crate) fn resolve(game: &dyn Game, args: &RunSettingsArgs) -> Result<Settings, CliError> {
    let dirs = match UserDirs::resolve(game.id(), args.data_dir.as_deref()) {
        Ok(dirs) => Some(dirs),
        Err(error) if args.data_dir.is_some() => {
            let code = codes::find(error.code()).copied();
            return Err(CliError::new(
                code.unwrap_or(codes::CONFIG_INVALID_VALUE),
                error.to_string(),
            ));
        }
        Err(_) => None,
    };
    let mut overrides: Vec<(&str, &str)> = args
        .settings
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    if let Some(mode) = args.mode {
        overrides.push(("mode", mode.name()));
    }
    let mut config = load_config(dirs.as_ref(), &overrides)?;

    let flags: [(&'static str, bool); 5] = [
        ("--shuffle-order", args.shuffle_order.is_some()),
        ("--verify-caches", args.verify_caches),
        ("--watch-content", args.watch_content),
        ("--replay-content", args.replay_content.is_some()),
        ("--inject-fault", args.inject_fault.is_some()),
    ];
    for (flag, _) in flags.iter().filter(|(_, used)| *used) {
        require_dev(config.mode, flag)?;
    }
    let mut set =
        |key: &str, value: &str| config.set(key, value).map_err(|error| config_error(&error));
    if let Some(shuffle) = args.shuffle_order {
        set(
            "dev.shuffle",
            if shuffle.entities {
                "entities"
            } else {
                "systems"
            },
        )?;
        set("dev.shuffle_seed", &shuffle.seed.to_string())?;
    }
    if args.verify_caches {
        set("dev.cache_verification_every", "1")?;
    }
    if args.watch_content {
        set("dev.hot_reload", "true")?;
    }
    if let Some(policy) = args.replay_content {
        set("dev.replay_content", policy.name())?;
    }

    if args.autosave && dirs.is_none() {
        return Err(CliError::new(
            codes::CONFIG_INVALID_VALUE,
            "--autosave needs a data directory and this machine has no user directory; pass --data-dir",
        ));
    }
    Ok(Settings {
        watch: config.dev.hot_reload,
        config,
        dirs,
        explicit_dirs: args.data_dir.is_some(),
        build: BuildId::current(static_text(game.version())),
        fault: args.inject_fault,
        autosave: args.autosave,
        pace: args.ticks_per_second,
    })
}

fn require_dev(mode: Mode, flag: &'static str) -> Result<(), CliError> {
    mode.require_dev(flag)
        .map_err(|error| CliError::new(codes::MODE_DEV_ONLY, error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_values_parse() {
        assert_eq!(
            parse_shuffle("7").unwrap(),
            ShuffleArg {
                seed: 7,
                entities: false
            }
        );
        assert_eq!(
            parse_shuffle("7:entities").unwrap(),
            ShuffleArg {
                seed: 7,
                entities: true
            }
        );
        assert!(parse_shuffle("7:rows").is_err());
        assert!(parse_shuffle("-1").is_err());
        assert_eq!(parse_fault("panic@100").unwrap(), FaultPlan::panic_at(100));
        assert_eq!(parse_fault("error@0").unwrap(), FaultPlan::error_at(0));
        assert!(parse_fault("crash@1").is_err());
        assert!(parse_fault("panic").is_err());
        assert_eq!(
            parse_setting("a.b=c=d").unwrap(),
            ("a.b".to_owned(), "c=d".to_owned())
        );
        assert!(parse_setting("a.b").is_err());
    }
}
