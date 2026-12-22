//! Development-mode reload: the file watcher and the shader reload.
//!
//! Hot reload of the UI definition, the translations and the shaders is a development tool
//! (ADR-017): it runs only in [`Mode::Dev`] and only when the configuration asks for it
//! (`dev.hot_reload`). In release mode **no watcher thread is started**: asking for one is a
//! refusal ([`DevWatchError::Mode`]), not a silent no-op, so a misconfigured release build is
//! noticed. Not asking gives `Ok(None)`.
//!
//! None of it touches the simulation: a reload here writes nothing to the command log and
//! cannot move the world hash (the simulation is not even reachable from this module). Content
//! swaps for the simulation are the host's business (`PendingSwap`, `Session::swap_content`).
//!
//! * [`DevWatch`] wraps `parva_watch`: a background thread ([`DevWatch::start`]) or a poller
//!   the caller drives ([`DevWatch::manual`]), both behind the same [`DevWatch::poll`].
//! * [`ShaderReload`] watches shader source files and hands the new text to the renderers'
//!   `reload_shader`. A shader that does not compile is logged and the old one keeps drawing.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

use parva_gfx::{Gpu, QUAD_SHADER};
use parva_host::{EngineConfig, Mode, ModeError};
use parva_map_render::{BORDER_SHADER, MAP_SHADER, MapRenderer};
use parva_ui::UiRenderer;
use parva_watch::{Change, ChangeKind, Poller, Watcher};

/// Largest shader source read, in bytes.
pub const MAX_SHADER_BYTES: u64 = 1024 * 1024;

/// Why a watcher could not be started.
#[derive(Debug, thiserror::Error)]
pub enum DevWatchError {
    /// Development tools were asked for in release mode.
    #[error(transparent)]
    Mode(#[from] ModeError),
    /// The watcher thread could not be spawned.
    #[error("the file watcher could not start: {0}")]
    Spawn(#[from] std::io::Error),
}

enum Source {
    Thread(Watcher),
    Manual(Box<Poller>),
}

/// A file watcher for development reload.
pub struct DevWatch {
    source: Source,
    roots: Vec<PathBuf>,
    ended: bool,
}

impl std::fmt::Debug for DevWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevWatch")
            .field("roots", &self.roots)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

fn gate(mode: Mode, enabled: bool) -> Result<bool, DevWatchError> {
    if !enabled {
        return Ok(false);
    }
    mode.require_dev("file watching for hot reload")?;
    Ok(true)
}

impl DevWatch {
    /// Starts a watcher thread over `roots`, polling every `interval`.
    ///
    /// `Ok(None)` when `enabled` is false or there is nothing to watch (no thread is started).
    ///
    /// # Errors
    ///
    /// [`DevWatchError::Mode`] when `enabled` is true in release mode, and
    /// [`DevWatchError::Spawn`] when the thread cannot start.
    pub fn start(
        mode: Mode,
        enabled: bool,
        roots: Vec<PathBuf>,
        interval: Duration,
    ) -> Result<Option<DevWatch>, DevWatchError> {
        // Nothing to watch needs no thread.
        if !gate(mode, enabled)? || roots.is_empty() {
            return Ok(None);
        }
        let watcher = Poller::new(roots.clone(), interval).spawn()?;
        Ok(Some(DevWatch {
            source: Source::Thread(watcher),
            roots,
            ended: false,
        }))
    }

    /// Like [`DevWatch::start`], taking the mode and the switch from the engine configuration.
    ///
    /// # Errors
    ///
    /// As [`DevWatch::start`].
    pub fn from_config(
        config: &EngineConfig,
        roots: Vec<PathBuf>,
        interval: Duration,
    ) -> Result<Option<DevWatch>, DevWatchError> {
        DevWatch::start(config.mode, config.dev.hot_reload, roots, interval)
    }

    /// A watcher with no thread: every [`DevWatch::poll`] walks the roots on the calling
    /// thread. The first poll only records the starting state.
    ///
    /// # Errors
    ///
    /// [`DevWatchError::Mode`] when `enabled` is true in release mode.
    pub fn manual(
        mode: Mode,
        enabled: bool,
        roots: Vec<PathBuf>,
    ) -> Result<Option<DevWatch>, DevWatchError> {
        if !gate(mode, enabled)? || roots.is_empty() {
            return Ok(None);
        }
        Ok(Some(DevWatch {
            source: Source::Manual(Box::new(Poller::new(roots.clone(), Duration::ZERO))),
            roots,
            ended: false,
        }))
    }

    /// The watched roots.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Whether the watcher thread is gone (the application goes on without reload).
    pub fn has_ended(&self) -> bool {
        self.ended
    }

    /// Everything that changed since the last call, in the order the watcher reported it. Never
    /// blocks.
    pub fn poll(&mut self) -> Vec<Change> {
        match &mut self.source {
            Source::Manual(poller) => poller.poll(),
            Source::Thread(watcher) => {
                let mut changes = Vec::new();
                loop {
                    match watcher.try_recv() {
                        Ok(batch) => changes.extend(batch),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            if !self.ended {
                                self.ended = true;
                                tracing::warn!(
                                    target: "parva_watch",
                                    "the file watcher stopped; reload is off until restart"
                                );
                            }
                            break;
                        }
                    }
                }
                changes
            }
        }
    }
}

/// Whether some change is a created, modified or removed file under `root` (a file watcher
/// also reports roots that went missing and paths it cannot read; those are logged, not
/// reload triggers).
pub fn changed_under(changes: &[Change], root: &Path) -> bool {
    changes.iter().any(|change| {
        matches!(
            change.kind,
            ChangeKind::Created | ChangeKind::Modified | ChangeKind::Removed
        ) && change.path.starts_with(root)
    })
}

/// Logs what a watcher reported that is not a file change.
pub fn log_watch_problems(changes: &[Change]) {
    for change in changes {
        match change.kind {
            ChangeKind::RootMissing => tracing::warn!(
                target: "parva_watch",
                path = %change.path.display(),
                "a watched directory does not exist"
            ),
            ChangeKind::Unreadable => tracing::warn!(
                target: "parva_watch",
                path = %change.path.display(),
                "a watched path cannot be read"
            ),
            _ => {}
        }
    }
}

/// The shaders the client can reload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ShaderTarget {
    /// The UI's quad batcher ([`QUAD_SHADER`]), through `UiRenderer::reload_shader`.
    Quad,
    /// The map's fill pass ([`MAP_SHADER`]).
    Map,
    /// The map's border pass ([`BORDER_SHADER`]).
    Border,
}

impl ShaderTarget {
    /// The name the renderers know the shader by.
    pub fn shader_name(self) -> &'static str {
        match self {
            ShaderTarget::Quad => QUAD_SHADER,
            ShaderTarget::Map => MAP_SHADER,
            ShaderTarget::Border => BORDER_SHADER,
        }
    }
}

/// What reloading one shader file did.
#[derive(Debug)]
pub struct ShaderOutcome {
    /// Which shader.
    pub target: ShaderTarget,
    /// The file.
    pub path: PathBuf,
    /// `Ok` when the renderer draws with the new text now; the reason otherwise (the old
    /// shader keeps drawing).
    pub result: Result<(), String>,
}

/// Reads a shader source: a regular file of at most [`MAX_SHADER_BYTES`] of UTF-8 text.
///
/// # Errors
///
/// The reason it cannot be used.
pub fn read_shader(path: &Path) -> Result<String, String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("not a regular file".to_owned());
    }
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take(MAX_SHADER_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_SHADER_BYTES {
        return Err(format!("larger than {MAX_SHADER_BYTES} bytes"));
    }
    String::from_utf8(bytes).map_err(|_| "not valid UTF-8".to_owned())
}

/// Reloads shaders when their source files change (development mode only).
pub struct ShaderReload {
    watch: DevWatch,
    files: Vec<(ShaderTarget, PathBuf)>,
}

impl std::fmt::Debug for ShaderReload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShaderReload")
            .field("files", &self.files)
            .finish_non_exhaustive()
    }
}

impl ShaderReload {
    /// Watches `files` (a shader and its source file each). `Ok(None)` when `enabled` is
    /// false.
    ///
    /// # Errors
    ///
    /// As [`DevWatch::start`].
    pub fn start(
        mode: Mode,
        enabled: bool,
        files: Vec<(ShaderTarget, PathBuf)>,
        interval: Duration,
    ) -> Result<Option<ShaderReload>, DevWatchError> {
        let roots = files.iter().map(|(_, path)| path.clone()).collect();
        Ok(DevWatch::start(mode, enabled, roots, interval)?
            .map(|watch| ShaderReload { watch, files }))
    }

    /// Like [`ShaderReload::start`], with the mode and the switch from the engine
    /// configuration.
    ///
    /// # Errors
    ///
    /// As [`DevWatch::start`].
    pub fn from_config(
        config: &EngineConfig,
        files: Vec<(ShaderTarget, PathBuf)>,
        interval: Duration,
    ) -> Result<Option<ShaderReload>, DevWatchError> {
        ShaderReload::start(config.mode, config.dev.hot_reload, files, interval)
    }

    /// The same, with a watcher the caller polls (no thread); see [`DevWatch::manual`].
    ///
    /// # Errors
    ///
    /// [`DevWatchError::Mode`] in release mode when `enabled` is true.
    pub fn manual(
        mode: Mode,
        enabled: bool,
        files: Vec<(ShaderTarget, PathBuf)>,
    ) -> Result<Option<ShaderReload>, DevWatchError> {
        let roots = files.iter().map(|(_, path)| path.clone()).collect();
        Ok(DevWatch::manual(mode, enabled, roots)?.map(|watch| ShaderReload { watch, files }))
    }

    /// Hands `text` to the renderer that owns `target`. One path per shader: only `reload`.
    ///
    /// The renderers are optional: a target whose renderer was not given is refused with that
    /// reason (code that has no map renderer passes `None` for it).
    ///
    /// # Errors
    ///
    /// The renderer's refusal; the old shader keeps drawing.
    pub fn apply(
        target: ShaderTarget,
        text: &str,
        gpu: &Gpu,
        ui: Option<&mut UiRenderer>,
        map: Option<&mut MapRenderer>,
    ) -> Result<(), String> {
        match target {
            ShaderTarget::Quad => ui
                .ok_or_else(|| "no UI renderer was given".to_owned())?
                .reload_shader(gpu, QUAD_SHADER, text)
                .map_err(|error| error.to_string()),
            ShaderTarget::Map | ShaderTarget::Border => map
                .ok_or_else(|| "no map renderer was given".to_owned())?
                .reload_shader(gpu, target.shader_name(), text)
                .map_err(|error| error.to_string()),
        }
    }

    /// Reloads the shaders whose files changed since the last call. Call once per frame, with
    /// the device and the renderers; a failure is logged (`parva_ui::reload`) and returned.
    pub fn tick(
        &mut self,
        gpu: &Gpu,
        mut ui: Option<&mut UiRenderer>,
        mut map: Option<&mut MapRenderer>,
    ) -> Vec<ShaderOutcome> {
        let changes = self.watch.poll();
        log_watch_problems(&changes);
        let mut outcomes = Vec::new();
        for (target, path) in &self.files {
            if !changed_under(&changes, path) {
                continue;
            }
            let result = read_shader(path).and_then(|text| {
                ShaderReload::apply(*target, &text, gpu, ui.as_deref_mut(), map.as_deref_mut())
            });
            match &result {
                Ok(()) => tracing::info!(
                    target: "parva_ui::reload",
                    shader = target.shader_name(),
                    path = %path.display(),
                    "shader reloaded"
                ),
                Err(reason) => tracing::warn!(
                    target: "parva_ui::reload",
                    shader = target.shader_name(),
                    path = %path.display(),
                    %reason,
                    "shader reload refused; the old shader keeps drawing"
                ),
            }
            outcomes.push(ShaderOutcome {
                target: *target,
                path: path.clone(),
                result,
            });
        }
        outcomes
    }
}
