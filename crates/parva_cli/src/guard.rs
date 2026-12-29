//! Panics never leave a command.
//!
//! A game's systems are arbitrary code, and the whole point of `replay` and
//! `bisect` is to run a build that may behave differently from the one that made
//! the recording. A panic there must not end the process with exit 101 and a
//! Rust message: the contract of this crate is one JSON document, a catalogue
//! code and a documented exit code. Two layers keep it:
//!
//! - [`catch_sim`] wraps every call that runs simulation ticks (`replay`,
//!   `bisect`; `run` and `bench` get the same from
//!   [`run_headless`](parva_host::run_headless), which reports through the same
//!   [`sim_panic`]). A panic becomes `sim.failed` with the tick it happened at;
//! - [`contain`] wraps a whole command. Code the game provides (`build_sim`, the
//!   content compiler, the save registry: every [`Game`] callback, reached
//!   through [`Guarded`]) that panics becomes `game.panicked`, naming the
//!   callback; anything else that panics is a bug in this tool and becomes
//!   `internal.error`.
//!
//! While a command runs, the default panic message is silenced on this thread
//! and on the worker threads of its simulation, and stderr stays empty in JSON
//! mode whatever `--threads` is. A panic that stops a command is in the error's
//! message. A row of a row system that a simulation which is not strict leaves
//! out is counted in `row_failures` of `run`, `replay` and `bench` (in the
//! result, or in the error's details when there is none), and `explain --actor`
//! shows its message; `lab run` reports neither.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, Once, PoisonError};

use parva_content::{ContentCompiler, ContentDb};
use parva_host::ContentBinder;
use parva_rules::ExplainNode;
use parva_save::TableRegistry;
use parva_sim::{ContentSwap, Sim, Snapshot, WORKER_THREAD_PREFIX};

use crate::codes;
use crate::game::{BoxError, ContentLayer, Game, SetupFinding, SimStart};
use crate::output::{CliError, Format, Io, emit_error};

thread_local! {
    static QUIET: Cell<bool> = const { Cell::new(false) };
}

static HOOK: Once = Once::new();

/// The guards alive in the process: while there is one, the workers of a
/// simulation are quiet too.
static GUARDS: AtomicUsize = AtomicUsize::new(0);

/// Whether the thread this runs on is a worker of a simulation.
fn on_worker() -> bool {
    std::thread::current()
        .name()
        .is_some_and(|name| name.starts_with(WORKER_THREAD_PREFIX))
}

/// Silences the default panic message on this thread, and on the workers of a
/// simulation, until dropped. Panics on other threads, and on this one outside
/// the guard, still print.
struct Quiet {
    was: bool,
}

impl Quiet {
    fn new() -> Quiet {
        HOOK.call_once(|| {
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                let silenced =
                    QUIET.with(Cell::get) || (GUARDS.load(Ordering::SeqCst) > 0 && on_worker());
                if !silenced {
                    previous(info);
                }
            }));
        });
        GUARDS.fetch_add(1, Ordering::SeqCst);
        Quiet {
            was: QUIET.with(|quiet| quiet.replace(true)),
        }
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        QUIET.with(|quiet| quiet.set(self.was));
        GUARDS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The text of a panic payload.
pub(crate) fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a panic with a non-text payload".to_owned()
    }
}

/// The error for a tick that panicked.
pub(crate) fn sim_panic(tick: u64, message: &str) -> CliError {
    CliError::new(
        codes::SIM_FAILED,
        format!("tick {tick} panicked: {message}"),
    )
    .with_details(serde_json::json!({ "tick": tick, "kind": "panic" }))
}

/// Runs `f`, which runs ticks of `sim`; a panic becomes `sim.failed` at the
/// tick the simulation was at (a panicking tick does not advance it).
pub(crate) fn catch_sim<T>(sim: &mut Sim, f: impl FnOnce(&mut Sim) -> T) -> Result<T, CliError> {
    let _quiet = Quiet::new();
    catch_unwind(AssertUnwindSafe(|| f(&mut *sim)))
        .map_err(|payload| sim_panic(sim.tick(), &panic_text(payload.as_ref())))
}

/// Runs `f` on a worker thread of a command: as in the command itself, a panic
/// prints nothing and becomes an error.
pub(crate) fn quietly<T>(f: impl FnOnce() -> T) -> Result<T, CliError> {
    let _quiet = Quiet::new();
    catch_unwind(AssertUnwindSafe(f)).map_err(|payload| panic_error(payload.as_ref()))
}

/// The error for a panic nothing narrower caught.
fn panic_error(payload: &(dyn std::any::Any + Send)) -> CliError {
    match payload.downcast_ref::<GamePanic>() {
        Some(panic) => CliError::new(
            codes::GAME_PANICKED,
            format!(
                "the game panicked in `{}`: {}",
                panic.callback, panic.message
            ),
        )
        .with_details(serde_json::json!({ "callback": panic.callback })),
        None => CliError::new(
            codes::INTERNAL,
            format!("the command panicked: {}", panic_text(payload)),
        ),
    }
}

/// Runs a whole command and returns its exit code. A panic that nothing
/// narrower caught is reported as `internal.error` in the command's format.
pub(crate) fn contain(
    command: &str,
    format: Format,
    io: &mut Io<'_>,
    run: impl FnOnce(&mut Io<'_>) -> u8,
) -> u8 {
    let _quiet = Quiet::new();
    match catch_unwind(AssertUnwindSafe(|| run(&mut *io))) {
        Ok(code) => code,
        Err(payload) => emit_error(command, format, panic_error(payload.as_ref()), io),
    }
}

/// A panic in a [`Game`] callback, carried out of the callback as the payload
/// of the unwind so that [`contain`] can tell it from a bug in this tool.
pub(crate) struct GamePanic {
    callback: &'static str,
    message: String,
}

/// Runs a game callback; a panic is re-raised as a [`GamePanic`] (without
/// printing the panic message a second time).
fn call<T>(callback: &'static str, f: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(Box::new(GamePanic {
            callback,
            message: panic_text(payload.as_ref()),
        })),
    }
}

/// The game as the commands see it: every callback is run under [`call`].
pub(crate) struct Guarded<'a>(pub(crate) &'a dyn Game);

impl Game for Guarded<'_> {
    fn id(&self) -> &str {
        call("id", || self.0.id())
    }

    fn version(&self) -> &str {
        call("version", || self.0.version())
    }

    fn content_compiler(&self) -> Result<ContentCompiler, BoxError> {
        call("content_compiler", || self.0.content_compiler())
    }

    fn default_content_layers(&self) -> Vec<ContentLayer> {
        call("default_content_layers", || self.0.default_content_layers())
    }

    fn table_registry(&self) -> Result<TableRegistry, BoxError> {
        call("table_registry", || self.0.table_registry())
    }

    fn content_registry(&self, content: &ContentDb) -> Result<TableRegistry, BoxError> {
        call("content_registry", || self.0.content_registry(content))
    }

    fn map_fingerprint(&self) -> [u8; 32] {
        call("map_fingerprint", || self.0.map_fingerprint())
    }

    fn base_locale(&self) -> &str {
        call("base_locale", || self.0.base_locale())
    }

    fn check_setup(&self, content: &ContentDb) -> Vec<SetupFinding> {
        call("check_setup", || self.0.check_setup(content))
    }

    fn bind_content(&self, content: &ContentDb) -> Result<ContentSwap, BoxError> {
        call("bind_content", || self.0.bind_content(content))
    }

    fn derivation(
        &self,
        snapshot: &Snapshot,
        table: &str,
        column: &str,
        row: u32,
    ) -> Option<ExplainNode> {
        call("derivation", || {
            self.0.derivation(snapshot, table, column, row)
        })
    }

    fn build_sim(
        &self,
        content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError> {
        call("build_sim", || self.0.build_sim(content, seed, start))
    }
}

/// The game's [`bind_content`](Game::bind_content) as the host's content binder
/// (`replay`, `bisect` and `run --watch-content`).
///
/// The binder cannot let a panic unwind: the caller would report it as the
/// failure of a tick. It keeps the panic instead and the command reports it as
/// `game.panicked` ([`Binder::panic_error`]).
pub(crate) struct Binder<'a> {
    game: &'a dyn Game,
    panicked: Mutex<Option<String>>,
}

impl<'a> Binder<'a> {
    pub(crate) fn new(game: &'a dyn Game) -> Binder<'a> {
        Binder {
            game,
            panicked: Mutex::new(None),
        }
    }

    /// `game.panicked`, when `bind_content` panicked: that, and not the swap
    /// error that came of it, is what to report.
    pub(crate) fn panic_error(&self) -> Option<CliError> {
        self.panicked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|message| {
                CliError::new(
                    codes::GAME_PANICKED,
                    format!("the game panicked in `bind_content`: {message}"),
                )
                .with_details(serde_json::json!({ "callback": "bind_content" }))
            })
    }
}

impl ContentBinder for Binder<'_> {
    fn bind(&self, db: &ContentDb) -> Result<ContentSwap, String> {
        // The command's panic guard is on (`contain`), so nothing is printed.
        match catch_unwind(AssertUnwindSafe(|| self.game.bind_content(db))) {
            Ok(bound) => bound.map_err(|error| error.to_string()),
            Err(payload) => {
                let message = match payload.downcast_ref::<GamePanic>() {
                    Some(panic) => panic.message.clone(),
                    None => panic_text(payload.as_ref()),
                };
                *self.panicked.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(message.clone());
                Err(format!("the game panicked in `bind_content`: {message}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contained(run: impl FnOnce(&mut Io<'_>) -> u8) -> (u8, serde_json::Value) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = contain(
            "run",
            Format::Json,
            &mut Io {
                out: &mut out,
                err: &mut err,
            },
            run,
        );
        assert!(err.is_empty(), "stderr stays empty");
        (code, serde_json::from_slice(&out).unwrap())
    }

    #[test]
    fn a_panic_in_game_code_is_not_the_tools_bug() {
        let (code, value) = contained(|_| {
            call("build_sim", || -> u8 { panic!("the game is broken") });
            0
        });
        assert_eq!(value["error"]["code"], "game.panicked");
        assert_eq!(value["error"]["details"]["callback"], "build_sim");
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("the game is broken")
        );
        assert_eq!(code, codes::GAME_PANICKED.exit);
    }

    #[test]
    fn any_other_panic_is_an_internal_error() {
        let (code, value) = contained(|_| panic!("a bug in the tool"));
        assert_eq!(value["error"]["code"], "internal.error");
        assert_eq!(code, codes::INTERNAL.exit);
    }
}
