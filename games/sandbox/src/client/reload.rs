//! Hot reload in development builds (ADR-017): the content of the running game, and the shaders.
//!
//! The content layers are watched; a change is compiled and, when it only changes values, swapped
//! into the running simulation at a tick boundary. A change that adds, removes or reorders what
//! the state refers to by position (an event's options among them) is refused and the game keeps
//! what it has. The UI definition and the translations are reloaded by the engine's UI pipeline.

use std::path::{Path, PathBuf};
use std::time::Duration;

use parva_app::{DevWatch, HostHandle, ShaderReload, ShaderTarget};
use parva_cli::Game;
use parva_content::{ContentDb, ContentError, DiskSource, LiveContent, Severity, UI_DIR, Vfs};
use parva_host::Mode;

use crate::SandboxGame;

/// How often the watcher looks.
pub const INTERVAL: Duration = Duration::from_millis(500);

/// The databases the history keeps: the current one and the one it replaced.
const HISTORY: usize = 2;

/// What a change of the content came to.
#[derive(Debug)]
pub enum ContentReloaded {
    /// The running game has the new content; the database now current.
    Swapped(std::sync::Arc<ContentDb>),
    /// The change needs a restart of the game (`swap.needs_restart`): the content kinds whose
    /// definitions or event options were added, removed or reordered.
    NeedsRestart(Vec<String>),
    /// The content did not build or could not be swapped; the reason.
    Failed(Failure),
    /// The files are back at the content the game runs, after a change that was not applied.
    Recovered,
}

/// Why a change could not be applied, short enough for the panels: the first problem and how
/// many more there are. All of them are in the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// The first problem.
    pub first: String,
    /// How many more there are.
    pub more: usize,
}

impl From<String> for Failure {
    fn from(first: String) -> Failure {
        tracing::warn!(reason = %first, "the content was not reloaded");
        Failure { first, more: 0 }
    }
}

impl From<ContentError> for Failure {
    fn from(error: ContentError) -> Failure {
        tracing::warn!("the content was not reloaded:\n{error}");
        let diagnostics = error.diagnostics();
        let first = diagnostics
            .items()
            .iter()
            .find(|diagnostic| diagnostic.severity == Severity::Error)
            .or_else(|| diagnostics.items().first())
            .map_or_else(
                || error.to_string(),
                |diagnostic| match &diagnostic.location {
                    Some(at) => format!("{at}: {}", diagnostic.message),
                    None => diagnostic.message.clone(),
                },
            );
        Failure {
            first,
            more: (diagnostics.len() + diagnostics.dropped()).saturating_sub(1),
        }
    }
}

/// The watched content of the running game.
pub struct ContentReload {
    live: LiveContent,
    watch: DevWatch,
    layers: Vec<(String, PathBuf)>,
    /// Whether the last change of the files was not applied.
    pending_problem: bool,
}

impl ContentReload {
    /// Watches `layers`, the directories `db` was compiled from, when `mode` is development.
    /// `interval` of `None` is a watcher the caller drives ([`DevWatch::manual`]). `None` when
    /// nothing is watched.
    ///
    /// # Errors
    ///
    /// Fails when the watcher cannot start.
    pub fn new(
        db: &ContentDb,
        layers: Vec<(String, PathBuf)>,
        mode: Mode,
        interval: Option<Duration>,
    ) -> Result<Option<ContentReload>, String> {
        if mode != Mode::Dev {
            return Ok(None);
        }
        let roots = layers.iter().map(|(_, path)| path.clone()).collect();
        let watch = match interval {
            Some(interval) => DevWatch::start(mode, true, roots, interval),
            None => DevWatch::manual(mode, true, roots),
        }
        .map_err(|error| error.to_string())?;
        Ok(watch.map(|watch| ContentReload {
            live: LiveContent::new(db.clone(), HISTORY),
            watch,
            layers,
            pending_problem: false,
        }))
    }

    /// Looks for changes and applies them; `None` when nothing changed.
    pub fn poll(&mut self, host: &mut HostHandle) -> Option<ContentReloaded> {
        let changes = self.watch.poll();
        if changes.iter().all(|change| self.is_interface(&change.path)) {
            return None;
        }
        let reloaded = match self.apply(host) {
            Ok(reloaded) => reloaded,
            Err(why) => Some(ContentReloaded::Failed(why)),
        };
        let had_problem = self.pending_problem;
        self.pending_problem = matches!(
            reloaded,
            Some(ContentReloaded::Failed(_) | ContentReloaded::NeedsRestart(_))
        );
        match reloaded {
            None if had_problem => Some(ContentReloaded::Recovered),
            reloaded => reloaded,
        }
    }

    /// Whether `path` is a file of the interface of a layer (its definitions or translations),
    /// which the UI pipeline reloads and which is no part of the content.
    fn is_interface(&self, path: &Path) -> bool {
        self.layers.iter().any(|(_, root)| {
            path.starts_with(root.join(UI_DIR)) || path.starts_with(root.join("l10n"))
        })
    }

    fn apply(&mut self, host: &mut HostHandle) -> Result<Option<ContentReloaded>, Failure> {
        let compiler = SandboxGame
            .content_compiler()
            .map_err(|error| error.to_string())?;
        let mut vfs = Vfs::new();
        for (name, path) in &self.layers {
            let source = DiskSource::new(path)
                .map_err(|error| format!("content layer {}: {error}", path.display()))?;
            vfs.add_layer(name.clone(), source)
                .map_err(|error| format!("content layer {}: {error}", path.display()))?;
        }
        let prepared = self.live.prepare(&compiler, &vfs, None)?;
        if prepared.is_unchanged() {
            return Ok(None);
        }
        if prepared.diff().changes_shape() {
            let kinds = prepared
                .diff()
                .kinds()
                .iter()
                .filter(|kind| !kind.added.is_empty() || !kind.removed.is_empty() || kind.reordered)
                .map(|kind| kind.kind.clone())
                .collect();
            return Ok(Some(ContentReloaded::NeedsRestart(kinds)));
        }
        let swap = SandboxGame
            .bind_content(prepared.db())
            .map_err(|error| error.to_string())?;
        let live = &self.live;
        let db = host
            .swap(move |sim| {
                sim.check_content_swap(&swap)
                    .map_err(|error| error.to_string())?;
                let outcome = live.commit(prepared).map_err(|error| error.to_string())?;
                sim.apply_content_swap(swap)
                    .map_err(|error| error.to_string())?;
                Ok::<_, String>(outcome.db)
            })
            .map_err(|error| error.to_string())??;
        Ok(Some(ContentReloaded::Swapped(db)))
    }
}

/// The shader files of the workspace, watched in development: the engine's sources, when the
/// game runs from a checkout.
///
/// # Errors
///
/// Fails when the watcher cannot start.
pub fn shader_reload(mode: Mode) -> Result<Option<ShaderReload>, String> {
    // A packaged build has no checkout to watch, and must not name the one it was built in.
    #[cfg(not(feature = "packaged"))]
    let checkout = Some(env!("CARGO_MANIFEST_DIR"));
    #[cfg(feature = "packaged")]
    let checkout: Option<&str> = None;
    let Some(checkout) = checkout.filter(|_| mode == Mode::Dev) else {
        return Ok(None);
    };
    let crates = Path::new(checkout).join("../../crates");
    let files: Vec<(ShaderTarget, PathBuf)> = [
        (ShaderTarget::Quad, "parva_gfx/src/shaders/quad.wgsl"),
        (ShaderTarget::Map, "parva_map_render/src/shaders/map.wgsl"),
        (
            ShaderTarget::Border,
            "parva_map_render/src/shaders/border.wgsl",
        ),
    ]
    .into_iter()
    .map(|(target, path)| (target, crates.join(path)))
    .filter(|(_, path)| path.is_file())
    .collect();
    if files.is_empty() {
        return Ok(None);
    }
    ShaderReload::start(mode, true, files, INTERVAL).map_err(|error| error.to_string())
}
