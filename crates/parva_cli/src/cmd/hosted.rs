//! The parts of `run` that need a [`Host`]: autosave, an injected fault and
//! content hot reload (`--watch-content`).
//!
//! The host runs one tick per frame, so a content swap, an autosave and the
//! fault all act at a tick boundary. A content change that does not build or
//! cannot be swapped is reported in the result and the run keeps the content it
//! had.

use std::path::Path;
use std::thread;
use std::time::Duration;

use parva_content::{ContentCompiler, ContentDb, DiskSource, LiveContent, Vfs};
use parva_host::{
    FaultPlan, HaltReason, Host, PendingSwap, SaveContext, Speed, Status, SwapError, exit_save_path,
};
use parva_save::{ReplayStart, SaveIdentity, TableRegistry};
use parva_sim::{Sim, TickError};
use parva_watch::{Poller, Watcher};

use super::run::{
    AutosaveOut, Completed, Failed, ReloadErrorOut, SaveFailureOut, SavedFileOut, SwapOut,
    SwappedContent, TraceRecorder, WatchOut, add_row_failures, attach_bundle, row_failures,
    tick_code,
};
use super::settings::Settings;
use super::{ContentArgs, DiagnosticOut, content_layers, hex32, path_text};
use crate::codes::{self, ErrorCode};
use crate::game::{ContentLayer, Game};
use crate::guard::{Binder, sim_panic};
use crate::output::CliError;

/// How often the watcher looks at the content files.
const WATCH_INTERVAL: Duration = Duration::from_millis(100);

/// Content databases kept by a watching run.
const CONTENT_HISTORY: usize = 4;

/// The watched content, recorded before the content of the run is read so that
/// no change between the two is missed.
pub(super) struct Watch {
    layers: Vec<ContentLayer>,
    poller: Poller,
}

impl Watch {
    pub(super) fn baseline(game: &dyn Game, content: &ContentArgs) -> Watch {
        let layers = content_layers(game, content);
        let mut poller = Poller::new(
            layers.iter().map(|layer| layer.path.clone()),
            WATCH_INTERVAL,
        );
        poller.poll();
        Watch { layers, poller }
    }
}

/// What [`execute`] runs.
pub(super) struct Hosted<'a> {
    pub(super) game: &'a dyn Game,
    pub(super) settings: &'a Settings,
    pub(super) identity: SaveIdentity,
    pub(super) replay_start: ReplayStart,
    pub(super) ticks: u64,
    pub(super) hash_interval: u64,
    pub(super) record_replay: bool,
    pub(super) measure: bool,
}

/// The content reload of a watching run.
struct Reload<'a> {
    game: &'a dyn Game,
    /// Who writes the saves, with the fingerprint of the content at the start.
    identity: SaveIdentity,
    layers: Vec<ContentLayer>,
    changes: Watcher,
    live: LiveContent,
    compiler: ContentCompiler,
    binder: Binder<'a>,
    out: WatchOut,
    /// The content of the last swap applied.
    swapped: Option<SwappedContent>,
}

impl Reload<'_> {
    fn vfs(&self) -> Result<Vfs, String> {
        let mut vfs = Vfs::new();
        for layer in &self.layers {
            let source = DiskSource::new(&layer.path)
                .map_err(|error| format!("layer `{}`: {error}", layer.name))?;
            vfs.add_layer(layer.name.clone(), source)
                .map_err(|error| format!("layer `{}`: {error}", layer.name))?;
        }
        Ok(vfs)
    }

    /// Builds the content as it is now and swaps it in.
    fn apply(&mut self, host: &mut Host) -> Result<(), CliError> {
        let tick = host.sim().tick();
        let vfs = match self.vfs() {
            Ok(vfs) => vfs,
            Err(message) => {
                self.refused(tick, codes::SWAP_BUILD_FAILED.code, message, Vec::new());
                return Ok(());
            }
        };
        let policy = host.replay_content_policy();
        let outcome =
            PendingSwap::prepare(&self.live, &self.compiler, &vfs, None, &self.binder, policy)
                .and_then(|pending| host.swap_content(&self.live, pending));
        if let Some(error) = self.binder.panic_error() {
            return Err(error);
        }
        match outcome {
            Ok(report) if report.applied => {
                tracing::info!(tick = report.tick, "content reloaded");
                // The host took the new fingerprint; its saves must carry the
                // new content's ids too.
                let registry = self
                    .game
                    .content_registry(&self.live.current())
                    .map_err(|error| setup_failed("save registry", &error))?;
                let mut identity = self.identity.clone();
                identity.content_fingerprint = report.fingerprint;
                host.set_save_context(SaveContext::new(identity, registry.clone()));
                self.swapped = Some(SwappedContent {
                    fingerprint: report.fingerprint,
                    registry,
                });
                self.out.swaps.push(SwapOut {
                    tick: report.tick,
                    fingerprint: hex32(&report.fingerprint),
                });
            }
            Ok(_) => {}
            Err(error) => {
                let diagnostics = match &error {
                    SwapError::Build(build) => DiagnosticOut::all(build.diagnostics()),
                    _ => Vec::new(),
                };
                self.refused(tick, error.code(), error.to_string(), diagnostics);
            }
        }
        Ok(())
    }

    fn refused(&mut self, tick: u64, code: &str, message: String, diagnostics: Vec<DiagnosticOut>) {
        tracing::warn!(tick, code, %message, "content reload refused");
        self.out.errors.push(ReloadErrorOut {
            tick,
            code: code.to_owned(),
            message,
            diagnostics,
        });
    }
}

fn setup_failed(what: &str, error: &dyn std::fmt::Display) -> CliError {
    CliError::new(codes::GAME_SETUP, format!("{what}: {error}"))
}

/// A host ready to run `sim`, with the features the settings ask for.
fn host_for(run: &Hosted<'_>, registry: TableRegistry, sim: Sim) -> Result<Host, CliError> {
    let config = &run.settings.config;
    let mut host_config = config.host_config();
    host_config.speed = Speed::Paused;
    host_config.max_ticks_per_frame = 1;
    host_config.time_systems = run.measure;
    let mut host =
        Host::new(sim, host_config).map_err(|error| setup_failed("starting the host", &error))?;
    host.set_mode(config.mode);
    host.set_replay_content_policy(config.dev.replay_content);
    host.set_save_context(SaveContext::new(run.identity.clone(), registry));
    if let Some(dirs) = &run.settings.dirs {
        if config.recovery.enabled {
            host.enable_recovery(config.recovery_config(dirs, &run.settings.build))
                .map_err(|error| setup_failed("crash recovery", &error))?;
        }
        if run.settings.autosave {
            host.enable_autosave(config.autosave_config(dirs))
                .map_err(|error| {
                    CliError::new(codes::IO_WRITE, format!("the autosave directory: {error}"))
                })?;
        }
    }
    if let Some(plan) = run.settings.fault {
        host.inject_fault(plan);
    }
    Ok(host)
}

/// Runs `run.ticks` ticks of `sim` in a host.
pub(super) fn execute(
    run: Hosted<'_>,
    sim: Sim,
    db: ContentDb,
    watch: Option<Watch>,
    recorder: &mut Option<TraceRecorder>,
) -> Result<Completed, Box<Failed>> {
    let fail = |error: CliError| {
        Box::new(Failed {
            error,
            replay: None,
        })
    };
    let start_tick = sim.tick();
    let registry = run
        .game
        .content_registry(&db)
        .map_err(|error| fail(setup_failed("save registry", &error)))?;
    let mut reload = match watch {
        Some(watch) => {
            let compiler = run
                .game
                .content_compiler()
                .map_err(|error| fail(setup_failed("content compiler", &error)))?;
            let changes = watch
                .poller
                .spawn()
                .map_err(|error| fail(setup_failed("starting the content watcher", &error)))?;
            Some(Reload {
                game: run.game,
                identity: run.identity.clone(),
                layers: watch.layers,
                changes,
                live: LiveContent::new(db, CONTENT_HISTORY),
                compiler,
                binder: Binder::new(run.game),
                out: WatchOut {
                    swaps: Vec::new(),
                    errors: Vec::new(),
                },
                swapped: None,
            })
        }
        None => None,
    };
    let mut host = host_for(&run, registry, sim).map_err(fail)?;
    let pause = run
        .settings
        .pace
        .map(|rate| Duration::from_nanos(1_000_000_000 / rate.max(1)));

    let mut saves = run
        .settings
        .autosave
        .then(|| AutosaveLog::new(run.settings));
    host.step(run.ticks);
    let mut done = 0u64;
    while done < run.ticks && !host.is_halted() {
        if let Some(reload) = &mut reload
            && reload.changes.try_recv().is_ok()
            && let Err(mut error) = reload.apply(&mut host)
        {
            add_row_failures(&mut error, &row_failures(host.sim()));
            return Err(fail(error));
        }
        let frame = host.frame(Duration::ZERO);
        if frame.ticks_run == 0 {
            break;
        }
        done += u64::from(frame.ticks_run);
        // The host keeps only the latest outcomes: take them as they come.
        if let Some(saves) = &mut saves {
            saves.collect(&host);
        }
        if let Some(recorder) = recorder.as_mut() {
            let sim = host.sim();
            let tick = sim.tick().saturating_sub(1);
            recorder.record(sim, tick, sim.world().hash());
        }
        if let Some(pause) = pause {
            thread::sleep(pause);
        }
    }

    let replay = run.record_replay.then(|| {
        host.record_replay(
            run.identity.clone(),
            run.replay_start.clone(),
            start_tick,
            run.hash_interval,
        )
        .with_origin(
            run.settings.build.to_string(),
            Some(run.settings.config.mode.as_str()),
        )
    });
    if let Status::Halted(reason) = host.status() {
        let mut error = halt_error(&reason, run.settings.fault);
        if let Some(bundle) = host.view().take_crash_report() {
            attach_bundle(&mut error, bundle.map_err(|problem| problem.to_string()));
        }
        add_row_failures(&mut error, &row_failures(host.sim()));
        return Err(Box::new(Failed { error, replay }));
    }
    if done < run.ticks {
        let mut error = CliError::new(
            codes::INTERNAL,
            format!("the host stopped after {done} of {} tick(s)", run.ticks),
        );
        add_row_failures(&mut error, &row_failures(host.sim()));
        return Err(fail(error));
    }
    let (autosave, exit_save_error) = match saves {
        Some(saves) => {
            let (out, error) = saves.finish(&mut host);
            (Some(out), error)
        }
        None => (None, None),
    };
    let metrics = host.metrics();
    let (watch, swapped_content) = match reload {
        Some(reload) => (Some(reload.out), reload.swapped),
        None => (None, None),
    };
    Ok(Completed {
        sim: host.into_sim(),
        replay,
        metrics,
        watch,
        autosave,
        swapped_content,
        exit_save_error,
    })
}

/// The autosaves of a run, as they finish.
struct AutosaveLog {
    out: AutosaveOut,
}

impl AutosaveLog {
    fn new(settings: &Settings) -> AutosaveLog {
        let directory = settings
            .dirs
            .as_ref()
            .map(|dirs| path_text(&settings.config.autosave_config(dirs).directory))
            .unwrap_or_default();
        AutosaveLog {
            out: AutosaveOut {
                directory,
                saves: Vec::new(),
                failures: Vec::new(),
                exit_save: None,
            },
        }
    }

    /// Takes the saves that finished since the last call.
    fn collect(&mut self, host: &Host) {
        for outcome in host.view().take_save_outcomes() {
            match outcome.result {
                Ok(bytes) => self.out.saves.push(SavedFileOut {
                    path: path_text(&outcome.path),
                    tick: outcome.tick,
                    bytes,
                }),
                Err(error) => self.out.failures.push(SaveFailureOut {
                    path: path_text(&outcome.path),
                    message: error.to_string(),
                }),
            }
        }
    }

    /// Waits for the save in flight, writes the exit save and says what was
    /// written. An exit save that cannot be written is the run's error.
    fn finish(mut self, host: &mut Host) -> (AutosaveOut, Option<CliError>) {
        host.wait_for_saves();
        self.collect(host);
        // The rotation deletes the oldest autosaves: list those still there.
        self.out.saves.retain(|save| Path::new(&save.path).exists());
        let error = match host.write_exit_save() {
            Ok(path) => {
                self.out.exit_save = Some(path_text(&path));
                None
            }
            Err(error) => {
                let path = path_text(&exit_save_path(Path::new(&self.out.directory)));
                Some(
                    CliError::new(codes::IO_WRITE, format!("the exit save: {error}"))
                        .with_details(serde_json::json!({ "path": path, "kind": "exit_save" })),
                )
            }
        };
        (self.out, error)
    }
}

/// The catalogue code of a failed tick the host reports as text only.
fn message_code(message: &str) -> ErrorCode {
    let undeclared = TickError::UndeclaredEventAccess {
        tick: 0,
        system: "",
    }
    .to_string();
    let ending = undeclared.split_once(": ").map_or("", |(_, ending)| ending);
    if message.starts_with("after tick ") && message.ends_with(ending) {
        return tick_code(&TickError::UndeclaredEventAccess {
            tick: 0,
            system: "",
        });
    }
    if message.starts_with("after tick ")
        && message.contains(": cache `")
        && message.contains("` is wrong: ")
    {
        return tick_code(&TickError::CacheMismatch {
            tick: 0,
            cache: String::new(),
            detail: String::new(),
        });
    }
    codes::SIM_FAILED
}

/// The error of a halted host.
fn halt_error(reason: &HaltReason, fault: Option<FaultPlan>) -> CliError {
    let (tick, message, mut error) = match reason {
        HaltReason::Panicked { tick, message } => (*tick, message, sim_panic(*tick, message)),
        HaltReason::TickFailed { tick, message } => (
            *tick,
            message,
            CliError::new(
                message_code(message),
                format!("tick {tick} failed: {message}"),
            )
            .with_details(serde_json::json!({ "tick": tick, "kind": "tick_error" })),
        ),
    };
    let injected =
        fault.is_some_and(|plan| plan.tick() == tick) && message.starts_with("injected ");
    if let Some(details) = &mut error.details {
        details["injected"] = serde_json::json!(injected);
    }
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_of_a_halted_host_names_its_code() {
        let undeclared = TickError::UndeclaredEventAccess {
            tick: 12,
            system: "plan",
        };
        assert_eq!(
            message_code(&undeclared.to_string()).code,
            "sim.undeclared_event_access"
        );
        let cache = TickError::CacheMismatch {
            tick: 3,
            cache: "region.total".to_owned(),
            detail: "stale".to_owned(),
        };
        assert_eq!(message_code(&cache.to_string()).code, "sim.cache_mismatch");
        assert_eq!(
            message_code(&TickError::Halted.to_string()).code,
            "sim.failed"
        );
        assert_eq!(
            message_code("injected Error fault at tick 4").code,
            "sim.failed"
        );
    }
}
