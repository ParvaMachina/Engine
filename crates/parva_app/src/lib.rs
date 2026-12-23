//! Client application loop: the `App` builder and the `GameModule` trait tying platform, host, rendering and UI together (layer 4).
//!
//! The loop owns the window, the GPU, the map renderer ([`parva_map_render`]), the retained UI
//! ([`parva_ui`]) and a simulation session ([`parva_host`]). A game is a [`GameModule`]: it builds
//! its panels, feeds them from the newest published snapshot and turns clicks into commands. The
//! simulation is reached only through [`HostHandle`]: snapshots to read and `submit` to change
//! (ADR-008, ADR-011); nothing here can write the world.
//!
//! - [`App`] runs the loop in a window ([`App::run`]) or offscreen ([`App::run_offscreen`]), the
//!   latter for smoke runs and tests on machines without a display.
//! - Each frame draws one render pass: the map, then the UI and an optional [`Overlay`] (the
//!   developer tools) over it. The GPU timestamps of the pass give the frame's GPU time;
//!   [`FrameTimes`] splits the CPU time into work and the `acquire` wait. A diagnostic switch
//!   ([`FrameCx::split_passes`]) draws the map and the UI in two passes timed one by one.
//! - An overlay is its own failure domain: a panic or a returned error while it prepares its
//!   frame, and a panic while it records its draws, switch it off and the game goes on. A wgpu
//!   validation error that its draws cause is not attributed to it: wgpu reports those
//!   asynchronously and without saying which pass caused them, so they only show up in the
//!   `gpu_errors` of the run's outcome.
//!
//! - The UI content pipeline joins `parva_content`, `parva_rules`, `parva_l10n` and `parva_ui`:
//!   UI definitions are content that layers, namespaces and patches like the rest
//!   ([`ui_content`]), binding expressions are rule-language programs whose read sets come from
//!   the compiler ([`ui_bind`]), translations load in layer order ([`l10n`]), and in
//!   development mode a file watcher reloads definitions, translations and shaders
//!   ([`dev_reload`]). None of that reload touches the simulation: it writes no command and
//!   cannot move the world hash.
//!
//! Wall-clock time and floats are legitimate here (presentation layer); none of it reaches the
//! simulation.

mod app;
pub mod dev_reload;
mod frame;
mod host;
pub mod l10n;
mod module;
pub mod ui_bind;
pub mod ui_content;

pub use app::{App, AppConfig, AppError, AppOutcome, OffscreenOptions, OffscreenOutcome};
pub use dev_reload::{DevWatch, DevWatchError, ShaderOutcome, ShaderReload, ShaderTarget};
pub use host::HostHandle;
pub use l10n::{FtlIssue, FtlLayer, FtlLayers, FtlLoad};
pub use module::{
    CpuPhases, FrameCx, FrameProfile, FrameTimes, GameModule, KeyPress, Overlay, OverlayCx,
    RunMode, WindowFacts,
};
pub use ui_bind::{
    BindError, BindingSet, ColumnMap, ExprResolver, SourceProvider, UI_TABLE, UiSnapshot, UiState,
    WithUi,
};
pub use ui_content::{
    DevReload, FrameOutcome, PipelineStats, UiContent, UiContentCompiler, UiContentError,
    UiDiagnostic, UiLayer, UiPipeline,
};
