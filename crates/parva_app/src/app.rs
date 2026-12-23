//! The `App` builder and the two ways to run it: in a window, and offscreen.
//!
//! [`App::run`] opens a window and drives the frame loop until the window closes or the module
//! asks to exit. [`App::run_offscreen`] runs the same loop for a fixed number of frames into an
//! offscreen target, which is how the smoke run and the tests exercise the whole client without
//! a display.

use std::sync::Arc;
use std::time::{Duration, Instant};

use parva_gfx::wgpu;
use parva_gfx::{
    Acquire, AdapterSummary, GfxError, Gpu, GpuConfig, GpuFrameTime, OffscreenTarget, PassTarget,
    SkipReason, StampTally, SurfaceOptions, WindowSurface, open_window,
};
use parva_host::{HostConfig, TimelineConfig};
use parva_map::BakedMap;
use parva_map_render::{MapRenderError, MapTheme};
use parva_platform::winit::event::WindowEvent;
use parva_platform::{
    Context, Handler, InputEvent, PlatformError, ScrollDelta, Window, WindowConfig,
    run as run_window,
};
use parva_sim::Sim;
use parva_ui::UiError;

use crate::dev_reload::ShaderReload;
use crate::frame::{Core, Engine};
use crate::{GameModule, HostHandle, Overlay, RunMode};

/// Everything that can end a run.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// The graphics layer failed (no adapter, device lost for good, shader error, ...).
    #[error(transparent)]
    Gfx(#[from] GfxError),
    /// The window or the event loop failed.
    #[error(transparent)]
    Platform(#[from] PlatformError),
    /// The simulation session could not start, stop or be controlled.
    #[error(transparent)]
    Host(#[from] parva_host::HostError),
    /// The map renderer failed.
    #[error(transparent)]
    Map(#[from] MapRenderError),
    /// The UI layer failed.
    #[error(transparent)]
    Ui(#[from] UiError),
    /// The game module refused to start.
    #[error("{0}")]
    Module(String),
}

/// How the client is configured.
#[derive(Clone, Debug, Default)]
pub struct AppConfig {
    /// The window (title, size, vsync).
    pub window: WindowConfig,
    /// How the simulation session runs.
    pub host: HostConfig,
    /// The session's timeline, a development tool: with `Some` the host keeps keyframes, so
    /// [`HostHandle::seek`] and the developer window's timeline tab work. `None`, the default,
    /// records nothing. The host must be in development mode: in a release build a run with
    /// `Some` fails to start.
    pub timeline: Option<TimelineConfig>,
    /// The map's colours.
    pub theme: MapTheme,
    /// Adapter selection and device features.
    pub gpu: GpuConfig,
    /// The font family of the interface, by name: an installed one, or one the module registers
    /// with [`FontSystem::register_font`] in its `build`. `None`, the default, is the system UI
    /// font; so is a name no font has, with a warning in the log. The developer tools keep their
    /// own font.
    ///
    /// [`FontSystem::register_font`]: parva_text::FontSystem::register_font
    pub ui_font_family: Option<String>,
    /// Draw a windowed run into a surface of exactly this many pixels, at an interface scale of
    /// `1`, whatever the display's scale: for a measurement that must not depend on the display.
    /// `None`, the default, follows the window's size and the display's scale. An offscreen run
    /// has its own [`OffscreenOptions`] and ignores this.
    ///
    /// On macOS the window keeps its logical size and Core Animation stretches the surface over
    /// it (pointer positions are mapped into the surface). Elsewhere a swap chain has to be the
    /// window's size, so the window is created with this many pixels and the surface follows
    /// what the window system gives it. [`FrameCx::viewport`](crate::FrameCx) says what is drawn.
    ///
    /// [`App::run`] refuses a size without area, and the combination with an overlay, which
    /// reads input in the window's coordinates.
    pub surface_size: Option<(u32, u32)>,
}

/// How an offscreen run is set up.
#[derive(Clone, Debug)]
pub struct OffscreenOptions {
    /// Target size in physical pixels.
    pub size: (u32, u32),
    /// Physical pixels per logical pixel.
    pub scale: f32,
    /// Frames to draw (the run ends earlier when the module asks to exit).
    pub frames: u64,
    /// Pause after each frame, so the simulation thread gets time to run; zero for none.
    pub frame_interval: Duration,
    /// Read the last frame back.
    pub capture: bool,
}

impl Default for OffscreenOptions {
    fn default() -> Self {
        OffscreenOptions {
            size: (1280, 720),
            scale: 1.0,
            frames: 120,
            frame_interval: Duration::from_millis(5),
            capture: true,
        }
    }
}

/// What a windowed run leaves behind.
pub struct AppOutcome<M> {
    /// The module, with whatever state it gathered.
    pub module: M,
    /// Frames drawn.
    pub frames: u64,
    /// GPU times still in flight when the loop ended.
    pub gpu_tail: Vec<GpuFrameTime>,
    /// How the GPU timestamps came back; `None` without timestamp support.
    pub stamps: Option<StampTally>,
    /// The adapter that drew.
    pub adapter: Option<AdapterSummary>,
    /// Why the overlay was switched off, if it was.
    pub overlay_failure: Option<String>,
    /// How many errors wgpu reported that no call returned (validation errors), and the last one.
    pub gpu_errors: (u64, Option<String>),
}

/// What an offscreen run leaves behind.
pub struct OffscreenOutcome<M> {
    /// The module, with whatever state it gathered.
    pub module: M,
    /// Frames drawn.
    pub frames: u64,
    /// Target size in pixels.
    pub size: (u32, u32),
    /// The last frame as RGBA8 rows without padding, when [`OffscreenOptions::capture`] was set.
    pub pixels: Option<Vec<u8>>,
    /// Quad instances the UI recorded in the last frame.
    pub ui_instances: usize,
    /// GPU times of the frames (as many as arrived).
    pub gpu_times: Vec<GpuFrameTime>,
    /// The adapter that drew.
    pub adapter: AdapterSummary,
    /// Why the overlay was switched off, if it was.
    pub overlay_failure: Option<String>,
    /// How many errors wgpu reported that no call returned (validation errors), and the last one.
    pub gpu_errors: (u64, Option<String>),
}

/// The client: a map, a simulation, a game module and optionally an overlay.
pub struct App<M: GameModule> {
    config: AppConfig,
    map: Arc<BakedMap>,
    sim: Sim,
    module: M,
    overlay: Option<Box<dyn Overlay>>,
    shader_reload: Option<ShaderReload>,
}

impl<M: GameModule> App<M> {
    /// A client for `sim` on `map`, driven by `module`.
    pub fn new(config: AppConfig, map: Arc<BakedMap>, sim: Sim, module: M) -> App<M> {
        App {
            config,
            map,
            sim,
            module,
            overlay: None,
            shader_reload: None,
        }
    }

    /// Adds an overlay (the developer tools).
    #[must_use]
    pub fn with_overlay(mut self, overlay: Box<dyn Overlay>) -> App<M> {
        self.overlay = Some(overlay);
        self
    }

    /// Reloads the map's shaders while the client runs (development mode; see
    /// [`ShaderReload`]). The loop hands the file watcher the GPU and the map renderer once per
    /// frame; a shader that does not compile is logged and the old one keeps drawing. Nothing of
    /// this reaches the simulation.
    ///
    /// The UI's own quad shader ([`ShaderTarget::Quad`](crate::dev_reload::ShaderTarget::Quad))
    /// is reloaded through `UiRenderer::reload_shader`.
    #[must_use]
    pub fn with_shader_reload(mut self, reload: ShaderReload) -> App<M> {
        self.shader_reload = Some(reload);
        self
    }

    /// Opens a window and runs until it closes. Must be called on the main thread.
    ///
    /// # Errors
    ///
    /// Fails when the window, the GPU or the simulation session cannot start, or the module's
    /// `build` fails. An [`AppConfig::surface_size`] without area or with an overlay is refused
    /// before any of that.
    pub fn run(self) -> Result<AppOutcome<M>, AppError> {
        let App {
            config,
            map,
            sim,
            module,
            overlay,
            shader_reload,
        } = self;
        let mut window = config.window;
        if let Some(size) = config.surface_size {
            if size.0 == 0 || size.1 == 0 {
                return Err(AppError::Module(
                    "a fixed surface needs a width and a height of at least 1 pixel".to_owned(),
                ));
            }
            if overlay.is_some() {
                return Err(AppError::Module(
                    "an overlay cannot be used with a fixed surface size".to_owned(),
                ));
            }
            if !STRETCHES_SURFACE {
                window.physical_size = Some(size);
            }
        }
        let host = HostHandle::spawn_with_timeline(sim, config.host.clone(), config.timeline)?;
        let runner = Runner {
            surface_size: config.surface_size,
            shader_reload,
            setup: Some(Setup {
                ui_font_family: config.ui_font_family,
                gpu: config.gpu,
                map,
                theme: config.theme,
                host,
                module,
                overlay,
            }),
            core: None,
            surface: None,
            error: None,
            adapter: None,
            gpu_tail: Vec::new(),
            stamps: None,
        };
        let runner = run_window(window, runner)?;
        if let Some(error) = runner.error {
            return Err(error);
        }
        let core = runner
            .core
            .ok_or_else(|| AppError::Module("the window never became ready".to_owned()))?;
        Ok(AppOutcome {
            frames: core.engine.frame,
            gpu_errors: (
                core.engine.gpu.uncaptured_error_count(),
                core.engine.gpu.last_uncaptured_error(),
            ),
            overlay_failure: core.overlay_failure,
            module: core.module,
            gpu_tail: runner.gpu_tail,
            stamps: runner.stamps,
            adapter: runner.adapter,
        })
    }

    /// Runs the frame loop without a window.
    ///
    /// # Errors
    ///
    /// Fails when no GPU adapter is available (callers that can skip say so), or the module's
    /// `build` fails, or a frame fails.
    pub fn run_offscreen(
        self,
        options: &OffscreenOptions,
    ) -> Result<OffscreenOutcome<M>, AppError> {
        let App {
            config,
            map,
            sim,
            module,
            overlay,
            mut shader_reload,
        } = self;
        let host = HostHandle::spawn_with_timeline(sim, config.host.clone(), config.timeline)?;
        let gpu = Gpu::new(config.gpu)?;
        let adapter = gpu.summary().clone();
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let (width, height) = (options.size.0.max(1), options.size.1.max(1));
        let target = OffscreenTarget::new(&gpu, "client offscreen", width, height, format)?;
        let engine = Engine::new(
            gpu,
            format,
            (width, height),
            options.scale,
            map,
            config.theme,
        )?;
        let mut core = Core::new(module, engine, host, overlay, RunMode::Offscreen, None);
        core.ui_font_family = config.ui_font_family;
        core.build()?;

        let mut target = target;
        for _ in 0..options.frames {
            if core.exit {
                break;
            }
            if core.engine.gpu.is_lost() {
                core.engine.gpu.recover(None)?;
                target.ensure(&core.engine.gpu);
                core.device_recovered();
            }
            if let Some(reload) = shader_reload.as_mut() {
                reload.tick(
                    &core.engine.gpu,
                    Some(&mut core.engine.ui_renderer),
                    Some(&mut core.engine.map),
                );
            }
            core.begin_frame();
            core.prepare((width, height))?;
            let drawn = core.draw(PassTarget::Offscreen(&target))?;
            core.end_frame(Duration::ZERO, Duration::ZERO, &drawn);
            if !options.frame_interval.is_zero() {
                std::thread::sleep(options.frame_interval);
            }
        }
        core.engine.gpu.poll(true);
        let pixels = if options.capture {
            Some(target.read_pixels(&core.engine.gpu)?)
        } else {
            None
        };
        let gpu_times = core.drain_gpu();
        Ok(OffscreenOutcome {
            frames: core.engine.frame,
            size: (width, height),
            pixels,
            ui_instances: core.engine.ui_renderer.batcher().instances().len(),
            gpu_times,
            adapter,
            gpu_errors: (
                core.engine.gpu.uncaptured_error_count(),
                core.engine.gpu.last_uncaptured_error(),
            ),
            overlay_failure: core.overlay_failure,
            module: core.module,
        })
    }
}

/// What the window handler needs to create the GPU state once the window exists.
struct Setup<M: GameModule> {
    ui_font_family: Option<String>,
    gpu: GpuConfig,
    map: Arc<BakedMap>,
    theme: MapTheme,
    host: HostHandle,
    module: M,
    overlay: Option<Box<dyn Overlay>>,
}

/// Whether the windowing system stretches a surface of another size over the window: Core
/// Animation does, a Vulkan or Direct3D swap chain has to be the window's size.
const STRETCHES_SURFACE: bool = cfg!(target_os = "macos");

/// `event` as a client with a fixed surface ([`AppConfig::surface_size`]) takes it, or `None`
/// for one that does not reach it. The display's scale never does. `stretch` is the window's
/// size and the surface's when the surface is shown stretched: then the window's size changes are
/// not the surface's, and positions and distances in the window are mapped into the surface.
fn fixed_surface_event(
    event: InputEvent,
    stretch: Option<((u32, u32), (u32, u32))>,
) -> Option<InputEvent> {
    if matches!(event, InputEvent::ScaleFactorChanged { .. }) {
        return None;
    }
    let Some((window, surface)) = stretch else {
        return Some(event);
    };
    let ratio = |window: u32, surface: u32| surface.max(1) as f32 / window.max(1) as f32;
    let (across, down) = (ratio(window.0, surface.0), ratio(window.1, surface.1));
    Some(match event {
        InputEvent::Resized { .. } => return None,
        InputEvent::PointerMoved { x, y } => InputEvent::PointerMoved {
            x: x * across,
            y: y * down,
        },
        InputEvent::PointerButton {
            button,
            pressed,
            x,
            y,
            modifiers,
        } => InputEvent::PointerButton {
            button,
            pressed,
            x: x * across,
            y: y * down,
            modifiers,
        },
        InputEvent::Scroll {
            delta,
            x,
            y,
            modifiers,
        } => InputEvent::Scroll {
            delta: match delta {
                ScrollDelta::Pixels { x, y } => ScrollDelta::Pixels {
                    x: x * across,
                    y: y * down,
                },
                lines @ ScrollDelta::Lines { .. } => lines,
            },
            x: x * across,
            y: y * down,
            modifiers,
        },
        other => other,
    })
}

struct Runner<M: GameModule> {
    surface_size: Option<(u32, u32)>,
    shader_reload: Option<ShaderReload>,
    setup: Option<Setup<M>>,
    core: Option<Core<M>>,
    surface: Option<WindowSurface>,
    error: Option<AppError>,
    adapter: Option<AdapterSummary>,
    gpu_tail: Vec<GpuFrameTime>,
    stamps: Option<StampTally>,
}

impl<M: GameModule> Runner<M> {
    fn fail(&mut self, ctx: &Context<'_>, error: AppError) {
        tracing::error!(%error, "the client stops");
        if self.error.is_none() {
            self.error = Some(error);
        }
        ctx.exit();
    }

    fn start(&mut self, window: &Window) -> Result<(), AppError> {
        let Some(setup) = self.setup.take() else {
            return Ok(());
        };
        let size = match self.surface_size {
            Some(fixed) if STRETCHES_SURFACE => fixed,
            _ => window.size(),
        };
        let (gpu, surface) = open_window(
            setup.gpu,
            window.clone(),
            size,
            SurfaceOptions {
                vsync: window.vsync(),
                ..SurfaceOptions::default()
            },
        )?;
        self.adapter = Some(gpu.summary().clone());
        let scale = if self.surface_size.is_some() {
            1.0
        } else {
            window.scale_factor() as f32
        };
        let engine = Engine::new(
            gpu,
            surface.format(),
            (size.0.max(1), size.1.max(1)),
            scale,
            setup.map,
            setup.theme,
        )?;
        let mut core = Core::new(
            setup.module,
            engine,
            setup.host,
            setup.overlay,
            RunMode::Windowed,
            Some(window.clone()),
        );
        core.ui_font_family = setup.ui_font_family;
        core.build()?;
        window.set_title(&core.module.title());
        self.core = Some(core);
        self.surface = Some(surface);
        Ok(())
    }

    fn draw_frame(&mut self, ctx: &Context<'_>) -> Result<(), AppError> {
        let (Some(core), Some(surface)) = (self.core.as_mut(), self.surface.as_mut()) else {
            return Ok(());
        };
        if core.exit {
            ctx.exit();
            return Ok(());
        }
        if core.engine.gpu.is_lost() {
            surface.recover(&mut core.engine.gpu)?;
            core.device_recovered();
        }
        let size = surface.size();
        if size.0 == 0 || size.1 == 0 {
            // Minimised: nothing to draw, nothing to spin on.
            std::thread::sleep(Duration::from_millis(16));
            return Ok(());
        }
        if core.engine.viewport != size {
            core.resize(size.0, size.1);
        }
        if let Some(reload) = self.shader_reload.as_mut() {
            reload.tick(
                &core.engine.gpu,
                Some(&mut core.engine.ui_renderer),
                Some(&mut core.engine.map),
            );
        }
        core.begin_frame();
        core.prepare(size)?;

        let waited = Instant::now();
        let acquired = surface.acquire(&core.engine.gpu)?;
        let acquire = waited.elapsed();
        match acquired {
            Acquire::Frame(frame) => {
                let drawn = core.draw(PassTarget::Surface(&frame))?;
                let presenting = Instant::now();
                ctx.window().pre_present_notify();
                frame.present(&core.engine.gpu);
                let present = presenting.elapsed();
                core.end_frame(acquire, present, &drawn);
                // Diagnostic only (off by default); outside the frame's work time.
                core.gpu_filler()?;
            }
            Acquire::Skip(reason) => {
                if matches!(reason, SkipReason::Occluded | SkipReason::Timeout) {
                    std::thread::sleep(Duration::from_millis(16));
                }
            }
        }
        Ok(())
    }
}

impl<M: GameModule> Handler for Runner<M> {
    fn window_ready(&mut self, ctx: &mut Context<'_>) {
        let window = ctx.window().clone();
        if let Err(error) = self.start(&window) {
            self.fail(ctx, error);
            return;
        }
        ctx.set_continuous(true);
        ctx.request_redraw();
    }

    fn raw_event(&mut self, ctx: &mut Context<'_>, event: &WindowEvent) -> bool {
        match self.core.as_mut().and_then(|core| core.overlay.as_mut()) {
            Some(overlay) => overlay.raw_event(ctx.window(), event),
            None => false,
        }
    }

    fn input(&mut self, ctx: &mut Context<'_>, event: InputEvent) {
        if matches!(event, InputEvent::CloseRequested) {
            ctx.exit();
            return;
        }
        let event = if self.surface_size.is_some() {
            let stretch = self
                .surface
                .as_ref()
                .filter(|_| STRETCHES_SURFACE)
                .map(|surface| (ctx.window().size(), surface.size()));
            // A change of the window or of its display may resize what Core Animation gave the
            // surface: configure it at its own size again.
            if stretch.is_some()
                && matches!(
                    event,
                    InputEvent::Resized { .. } | InputEvent::ScaleFactorChanged { .. }
                )
                && let Some(surface) = self.surface.as_mut()
            {
                surface.reconfigure();
            }
            match fixed_surface_event(event, stretch) {
                Some(event) => event,
                None => return,
            }
        } else {
            event
        };
        if let (InputEvent::Resized { width, height }, Some(surface)) =
            (&event, self.surface.as_mut())
        {
            surface.resize(*width, *height);
        }
        let Some(core) = self.core.as_mut() else {
            return;
        };
        if let Err(error) = core.input(&event) {
            self.fail(ctx, error);
        }
    }

    fn redraw(&mut self, ctx: &mut Context<'_>) {
        if let Err(error) = self.draw_frame(ctx) {
            self.fail(ctx, error);
        }
    }

    fn idle(&mut self, ctx: &mut Context<'_>) {
        ctx.request_redraw();
    }

    fn exiting(&mut self) {
        if let Some(core) = self.core.as_mut() {
            self.gpu_tail = core.drain_gpu();
            self.stamps = core.engine.timer.as_ref().map(|timer| timer.tally());
        }
    }
}

#[cfg(test)]
mod tests {
    use parva_platform::{Modifiers, PointerButton};

    use super::*;

    const RETINA: Option<((u32, u32), (u32, u32))> = Some(((3840, 2160), (1920, 1080)));

    #[test]
    fn a_stretched_surface_takes_positions_in_its_own_pixels() {
        let moved = InputEvent::PointerMoved {
            x: 3840.0,
            y: 540.0,
        };
        assert_eq!(
            fixed_surface_event(moved, RETINA),
            Some(InputEvent::PointerMoved {
                x: 1920.0,
                y: 270.0
            })
        );
        let button = InputEvent::PointerButton {
            button: PointerButton::Left,
            pressed: true,
            x: 100.0,
            y: 200.0,
            modifiers: Modifiers::default(),
        };
        assert_eq!(
            fixed_surface_event(button, RETINA),
            Some(InputEvent::PointerButton {
                button: PointerButton::Left,
                pressed: true,
                x: 50.0,
                y: 100.0,
                modifiers: Modifiers::default(),
            })
        );
        let scroll = |delta, x, y| InputEvent::Scroll {
            delta,
            x,
            y,
            modifiers: Modifiers::default(),
        };
        assert_eq!(
            fixed_surface_event(
                scroll(ScrollDelta::Pixels { x: 8.0, y: -4.0 }, 10.0, 20.0),
                RETINA
            ),
            Some(scroll(ScrollDelta::Pixels { x: 4.0, y: -2.0 }, 5.0, 10.0))
        );
        let lines = ScrollDelta::Lines { x: 0.0, y: 1.0 };
        assert_eq!(
            fixed_surface_event(scroll(lines, 10.0, 20.0), RETINA),
            Some(scroll(lines, 5.0, 10.0))
        );
    }

    #[test]
    fn the_display_and_a_stretched_window_do_not_resize_a_fixed_surface() {
        let scale = InputEvent::ScaleFactorChanged { scale_factor: 2.0 };
        let resized = InputEvent::Resized {
            width: 3000,
            height: 2000,
        };
        assert_eq!(fixed_surface_event(scale.clone(), RETINA), None);
        assert_eq!(fixed_surface_event(resized.clone(), RETINA), None);
        // Where the surface follows the window, only the display's scale is kept out.
        assert_eq!(fixed_surface_event(scale, None), None);
        assert_eq!(fixed_surface_event(resized.clone(), None), Some(resized));
        let focus = InputEvent::Focus(true);
        assert_eq!(fixed_surface_event(focus.clone(), RETINA), Some(focus));
    }
}
