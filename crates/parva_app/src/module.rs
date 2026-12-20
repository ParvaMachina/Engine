//! What a game gives the client loop, and what the loop gives back.
//!
//! The loop owns the window, the GPU, the map renderer, the UI and the simulation session. A game
//! is a [`GameModule`]: it builds its panels once ([`GameModule::build`]), reads the newest
//! snapshot every frame ([`GameModule::update`]) and answers input the UI and the map report. The
//! simulation is reached only through [`HostHandle`]: snapshots to read, commands to submit.
//!
//! An [`Overlay`] is a second UI that is not the game's: the developer tools draw one on top of
//! the frame. A failing overlay is switched off, it never takes the game down.

use parva_gfx::wgpu;
use parva_gfx::{GfxError, Gpu, Resources};
use parva_map::ProvinceId;
use parva_map_render::{Camera, MapRenderer, Viewport};
use parva_platform::winit::event::WindowEvent;
use parva_platform::{Key, KeyCode, Modifiers, Window};
use parva_text::TextSystem;
use parva_ui::{Ui, UiEvent};

use crate::{AppError, HostHandle};

/// How the loop is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunMode {
    /// A window on a display.
    Windowed,
    /// No window: frames are drawn into an offscreen target (smoke runs, tests).
    Offscreen,
}

/// What a module sees and can change during a callback.
pub struct FrameCx<'a> {
    /// The UI. Build panels in it and feed them data.
    pub ui: &'a mut Ui,
    /// The map renderer: mode, facts per province, selection.
    pub map: &'a mut MapRenderer,
    /// The camera.
    pub camera: &'a mut Camera,
    /// The text system (UI text is shaped through it).
    pub text: &'a mut TextSystem,
    /// The simulation session.
    pub host: &'a mut HostHandle,
    /// Size of the render target in physical pixels.
    pub viewport: (u32, u32),
    /// Physical pixels per logical pixel.
    pub scale: f32,
    /// Index of the frame being prepared, from `0`.
    pub frame: u64,
    /// Windowed or offscreen.
    pub mode: RunMode,
    /// Why the overlay was switched off, if it was.
    pub overlay_failure: Option<&'a str>,
    pub(crate) exit: &'a mut bool,
}

impl FrameCx<'_> {
    /// Ends the loop after this frame.
    pub fn request_exit(&mut self) {
        *self.exit = true;
    }

    /// The viewport in the camera's terms.
    pub fn camera_viewport(&self) -> Viewport {
        Viewport::new(self.viewport.0, self.viewport.1)
    }
}

/// A key press the UI and the overlay did not take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyPress {
    /// What the key means under the active layout.
    pub key: Key,
    /// Where the key sits on the keyboard.
    pub code: KeyCode,
    /// Modifiers held.
    pub modifiers: Modifiers,
    /// Auto-repeat of a held key.
    pub repeat: bool,
}

/// How long the parts of one frame took.
#[derive(Clone, Debug, Default)]
pub struct FrameTimes {
    /// Index of the frame, from `0`.
    pub index: u64,
    /// Wall time from the start of the previous frame to the start of this one. Information only:
    /// with vsync it measures the display, not the engine.
    pub period: std::time::Duration,
    /// Time spent waiting for a drawable (`acquire`); zero offscreen. A wait, not work.
    pub acquire: std::time::Duration,
    /// CPU work of the frame: everything from its start to the end of `present`, without
    /// `acquire`.
    pub cpu_work: std::time::Duration,
    /// Whether the frame's passes carried GPU timestamps.
    pub gpu_timed: bool,
    /// GPU times that arrived since the previous frame. Each carries the index of the frame it
    /// belongs to (results come back a few frames late).
    pub gpu_arrived: Vec<parva_gfx::GpuFrameTime>,
}

/// A game on top of the client loop.
pub trait GameModule {
    /// Window title.
    fn title(&self) -> String {
        "ParvaMachina".to_owned()
    }

    /// Builds the panels. Called once the GPU is ready, and again with a fresh [`Ui`] when the
    /// display scale changes: drop every node handle from an earlier call.
    ///
    /// # Errors
    ///
    /// A failure ends the run.
    fn build(&mut self, cx: &mut FrameCx<'_>) -> Result<(), AppError>;

    /// Called every frame, before layout, after the UI events of the frame were delivered. Read
    /// the newest snapshot and bring panels and map facts up to date.
    fn update(&mut self, cx: &mut FrameCx<'_>);

    /// A button was clicked, a table row was activated or a table was sorted.
    fn ui_event(&mut self, cx: &mut FrameCx<'_>, event: UiEvent);

    /// The map was clicked (a press and release without dragging) and the UI did not take it.
    /// `None`: nothing is under the pointer.
    fn map_clicked(&mut self, cx: &mut FrameCx<'_>, province: Option<ProvinceId>);

    /// A key was pressed and neither the UI nor the overlay took it.
    fn key(&mut self, _cx: &mut FrameCx<'_>, _key: &KeyPress) {}

    /// A frame was drawn and presented.
    fn frame_done(&mut self, _cx: &mut FrameCx<'_>, _times: &FrameTimes) {}
}

/// Recent frame times, for a profiler panel.
#[derive(Clone, Debug, Default)]
pub struct FrameProfile {
    /// CPU work per frame in milliseconds, oldest first.
    pub cpu_ms: Vec<f32>,
    /// GPU time per frame in milliseconds, oldest first (frames whose GPU time never arrived are
    /// missing, so this can be shorter).
    pub gpu_ms: Vec<f32>,
}

/// What an overlay sees while it prepares its frame.
pub struct OverlayCx<'a> {
    /// The device.
    pub gpu: &'a Gpu,
    /// Textures and buffers.
    pub resources: &'a mut Resources,
    /// The window, when there is one (offscreen runs have none).
    pub window: Option<&'a Window>,
    /// Size of the render target in physical pixels.
    pub size: (u32, u32),
    /// Physical pixels per logical pixel.
    pub scale: f32,
    /// Format of the render target.
    pub format: wgpu::TextureFormat,
    /// The simulation session: read snapshots and metrics, submit commands.
    pub host: &'a mut HostHandle,
    /// Index of the frame.
    pub frame: u64,
    /// Recent frame times.
    pub profile: &'a FrameProfile,
}

/// A layer drawn over the frame that is not part of the game.
pub trait Overlay {
    /// Sees every raw window event first; `true` consumes it (the game never sees it).
    fn raw_event(&mut self, _window: &Window, _event: &WindowEvent) -> bool {
        false
    }

    /// Builds the overlay's frame and uploads what it needs. `Ok(true)` when there is something
    /// to draw.
    ///
    /// # Errors
    ///
    /// A GPU failure; the loop switches the overlay off.
    fn prepare(&mut self, cx: &mut OverlayCx<'_>) -> Result<bool, GfxError>;

    /// Records the prepared frame.
    fn draw(&self, pass: &mut wgpu::RenderPass<'_>);

    /// Shows or hides the overlay (the loop calls this for the toggle key).
    fn toggle(&mut self) {}

    /// Name for logs.
    fn name(&self) -> &str {
        "overlay"
    }
}
