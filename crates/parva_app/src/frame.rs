//! One frame of the client: the presentation state and the steps that make a picture.
//!
//! A frame goes: deliver the UI events and let the module update (`update`), lay the UI out,
//! sync GPU resources, prepare the map, the UI and the overlay, then record one render pass (the
//! map, then the UI and the overlay over it) and submit it. The pass writes the GPU start and end
//! stamps. One pass rather than two: on a tile-based GPU (Apple) every pass stores the whole
//! target to memory and the next loads it back, and a second pass leaves a gap in which other
//! work can run between the stamps. The diagnostic switch [`FrameCx::split_passes`] restores two
//! passes (the map; the UI and the overlay) with a stamp pair each.
//!
//! The window and the offscreen driver share everything here; they differ in where the target
//! comes from and in what happens around the frame (acquire and present, or a read-back).

use std::sync::Arc;
use std::time::{Duration, Instant};

use parva_gfx::wgpu;
use parva_gfx::{
    Color, Gpu, GpuFrameTime, GpuTimer, OffscreenTarget, PassList, PassTarget, Resources,
    Submission,
};
use parva_map::{BakedMap, ProvinceId};
use parva_map_render::{Camera, MapFrame, MapRenderer, MapTheme, Viewport};
use parva_platform::{InputEvent, Key, NamedKey, PointerButton, ScrollDelta, Window};
use parva_text::TextSystem;
use parva_ui::{Ui, UiRenderer};

use crate::module::{CpuPhases, FrameProfile, KeyPress, OverlayCx, WindowFacts};
use crate::{AppError, FrameCx, FrameTimes, GameModule, HostHandle, Overlay, RunMode};

/// Pointer travel, in physical pixels, under which a press and release is a click.
const CLICK_SLOP: f32 = 4.0;
/// Frames of history the profiler panel gets.
const PROFILE_FRAMES: usize = 240;
/// Zoom factor of one wheel notch.
const NOTCH_ZOOM: f64 = 1.15;
/// Pixels the arrow keys pan the camera.
const KEY_PAN: f64 = 80.0;

/// The GPU-side state of the client.
pub(crate) struct Engine {
    pub(crate) gpu: Gpu,
    pub(crate) resources: Resources,
    pub(crate) text: TextSystem,
    pub(crate) ui: Ui,
    pub(crate) ui_renderer: UiRenderer,
    pub(crate) map: MapRenderer,
    pub(crate) camera: Camera,
    pub(crate) timer: Option<GpuTimer>,
    pub(crate) format: wgpu::TextureFormat,
    pub(crate) scale: f32,
    pub(crate) viewport: (u32, u32),
    pub(crate) frame: u64,
    pub(crate) theme_background: Color,
    pub(crate) draw_borders: bool,
    pub(crate) border_lod: bool,
    pub(crate) split_passes: bool,
    pub(crate) gpu_filler: u32,
    filler_target: Option<OffscreenTarget>,
}

impl Engine {
    pub(crate) fn new(
        gpu: Gpu,
        format: wgpu::TextureFormat,
        viewport: (u32, u32),
        scale: f32,
        map: Arc<BakedMap>,
        theme: MapTheme,
    ) -> Result<Engine, AppError> {
        let mut resources = Resources::new();
        let ui_renderer = UiRenderer::new(&gpu, &mut resources, format)?;
        let mut camera = Camera::new(map.size());
        camera.fit(Viewport::new(viewport.0, viewport.1));
        let theme_background = theme.background;
        let map = MapRenderer::new(map, theme, format)?;
        let timer = GpuTimer::new(&gpu);
        Ok(Engine {
            ui: Ui::new(viewport.0 as f32, viewport.1 as f32, scale),
            gpu,
            resources,
            text: TextSystem::new(),
            ui_renderer,
            map,
            camera,
            timer,
            format,
            scale,
            viewport,
            frame: 0,
            theme_background,
            draw_borders: true,
            border_lod: true,
            split_passes: false,
            gpu_filler: 0,
            filler_target: None,
        })
    }
}

#[derive(Clone, Copy)]
struct Drag {
    start: (f32, f32),
    last: (f32, f32),
    moved: bool,
}

/// What a frame produced besides the picture.
pub(crate) struct Drawn {
    pub(crate) submission: Submission,
}

/// The engine, the module and the session: everything a frame needs.
pub(crate) struct Core<M: GameModule> {
    pub(crate) module: M,
    pub(crate) engine: Engine,
    pub(crate) host: HostHandle,
    pub(crate) overlay: Option<Box<dyn Overlay>>,
    pub(crate) overlay_failure: Option<String>,
    overlay_has_content: bool,
    last_map_stats: parva_map_render::FrameStats,
    pub(crate) mode: RunMode,
    pub(crate) exit: bool,
    pub(crate) window: Option<Window>,
    /// [`AppConfig::ui_font_family`](crate::AppConfig::ui_font_family).
    pub(crate) ui_font_family: Option<String>,
    pub(crate) profile: FrameProfile,
    drag: Option<Drag>,
    pointer: (f32, f32),
    frame_started: Option<Instant>,
    previous_frame_started: Option<Instant>,
    /// GPU times that arrived and were not handed to the module yet.
    gpu_arrived: Vec<GpuFrameTime>,
    /// Where the CPU work of the frame in progress went so far.
    phases: CpuPhases,
    /// The presentation clock right after the frame in progress was submitted.
    submitted_ns: Option<u128>,
}

impl<M: GameModule> Core<M> {
    pub(crate) fn new(
        module: M,
        engine: Engine,
        host: HostHandle,
        overlay: Option<Box<dyn Overlay>>,
        mode: RunMode,
        window: Option<Window>,
    ) -> Core<M> {
        Core {
            module,
            engine,
            host,
            overlay,
            overlay_failure: None,
            overlay_has_content: false,
            last_map_stats: parva_map_render::FrameStats::default(),
            mode,
            exit: false,
            window,
            ui_font_family: None,
            profile: FrameProfile::default(),
            drag: None,
            pointer: (0.0, 0.0),
            frame_started: None,
            previous_frame_started: None,
            gpu_arrived: Vec::new(),
            phases: CpuPhases::default(),
            submitted_ns: None,
        }
    }

    /// Runs `f` with the module and a context over the engine.
    pub(crate) fn with_cx<R>(&mut self, f: impl FnOnce(&mut M, &mut FrameCx<'_>) -> R) -> R {
        let shown = self.window.as_ref().map(|window| WindowFacts {
            size: window.size(),
            scale_factor: window.scale_factor(),
        });
        let Core {
            module,
            engine,
            host,
            overlay_failure,
            mode,
            exit,
            ..
        } = self;
        let mut cx = FrameCx {
            ui: &mut engine.ui,
            map: &mut engine.map,
            camera: &mut engine.camera,
            text: &mut engine.text,
            host,
            viewport: engine.viewport,
            scale: engine.scale,
            window: shown,
            frame: engine.frame,
            mode: *mode,
            overlay_failure: overlay_failure.as_deref(),
            draw_borders: &mut engine.draw_borders,
            border_lod: &mut engine.border_lod,
            split_passes: &mut engine.split_passes,
            gpu_filler: &mut engine.gpu_filler,
            exit,
        };
        f(module, &mut cx)
    }

    /// Lets the module build its panels, then sets the interface in the configured font: after
    /// the module, which may register it, and before the first layout.
    pub(crate) fn build(&mut self) -> Result<(), AppError> {
        self.with_cx(|module, cx| module.build(cx))?;
        if let Some(family) = &self.ui_font_family {
            self.engine.text.set_ui_family(family);
        }
        Ok(())
    }

    /// The window changed size.
    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = (width.max(1), height.max(1));
        self.engine.viewport = (width, height);
        self.engine.ui.resize(width as f32, height as f32);
        self.engine.camera.normalize(Viewport::new(width, height));
    }

    /// The display scale changed: widgets bake the scale into their styles, so the UI is rebuilt.
    pub(crate) fn rescale(&mut self, scale: f32) -> Result<(), AppError> {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        if (scale - self.engine.scale).abs() < f32::EPSILON {
            return Ok(());
        }
        // The camera counts physical pixels per map pixel: the same map stays in view. The
        // bounds are applied by the resize that follows, against the new size.
        rescale_camera(&mut self.engine.camera, self.engine.scale, scale);
        self.engine.scale = scale;
        let (width, height) = self.engine.viewport;
        self.engine.ui = Ui::new(width as f32, height as f32, scale);
        self.build()
    }

    /// Routes one input event: the UI first, then the map and the module.
    pub(crate) fn input(&mut self, event: &InputEvent) -> Result<(), AppError> {
        if let InputEvent::ScaleFactorChanged { scale_factor } = event {
            return self.rescale(*scale_factor as f32);
        }
        if let InputEvent::Resized { width, height } = event {
            self.resize(*width, *height);
        }
        let routed = self.engine.ui.handle(event);
        if let InputEvent::PointerMoved { x, y } = event {
            self.pointer = (*x, *y);
        }
        if routed.consumed {
            return Ok(());
        }
        let viewport = Viewport::new(self.engine.viewport.0, self.engine.viewport.1);
        match event {
            InputEvent::PointerButton {
                button: PointerButton::Left,
                pressed: true,
                x,
                y,
                ..
            } => {
                self.drag = Some(Drag {
                    start: (*x, *y),
                    last: (*x, *y),
                    moved: false,
                });
            }
            InputEvent::PointerMoved { x, y } => {
                if let Some(drag) = &mut self.drag {
                    let (dx, dy) = (*x - drag.last.0, *y - drag.last.1);
                    drag.last = (*x, *y);
                    let travelled = (*x - drag.start.0).hypot(*y - drag.start.1);
                    if travelled > CLICK_SLOP {
                        drag.moved = true;
                    }
                    self.engine
                        .camera
                        .pan_by_pixels(f64::from(dx), f64::from(dy), viewport);
                }
            }
            InputEvent::PointerButton {
                button: PointerButton::Left,
                pressed: false,
                x,
                y,
                ..
            } => {
                if let Some(drag) = self.drag.take()
                    && !drag.moved
                {
                    let province = self.engine.map.pick(
                        &self.engine.camera,
                        viewport,
                        f64::from(*x),
                        f64::from(*y),
                    );
                    self.map_clicked(province);
                }
            }
            InputEvent::PointerLeft | InputEvent::Focus(false) => self.drag = None,
            InputEvent::Scroll { delta, x, y, .. } => {
                let notches = match delta {
                    ScrollDelta::Lines { y, .. } => f64::from(*y),
                    ScrollDelta::Pixels { y, .. } => f64::from(*y) / 60.0,
                };
                let factor = NOTCH_ZOOM.powf(notches);
                self.engine
                    .camera
                    .zoom_at(factor, f64::from(*x), f64::from(*y), viewport);
            }
            InputEvent::Key {
                key,
                code,
                pressed: true,
                repeat,
                modifiers,
            } => self.key(key, *code, *modifiers, *repeat, viewport),
            _ => {}
        }
        Ok(())
    }

    fn map_clicked(&mut self, province: Option<ProvinceId>) {
        self.with_cx(|module, cx| module.map_clicked(cx, province));
    }

    fn key(
        &mut self,
        key: &Key,
        code: parva_platform::KeyCode,
        modifiers: parva_platform::Modifiers,
        repeat: bool,
        viewport: Viewport,
    ) {
        match key {
            Key::Named(NamedKey::F(12)) => {
                if !repeat && let Some(overlay) = self.overlay.as_mut() {
                    overlay.toggle();
                }
            }
            Key::Named(NamedKey::ArrowLeft) => {
                self.engine.camera.pan_by_pixels(KEY_PAN, 0.0, viewport);
            }
            Key::Named(NamedKey::ArrowRight) => {
                self.engine.camera.pan_by_pixels(-KEY_PAN, 0.0, viewport);
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.engine.camera.pan_by_pixels(0.0, KEY_PAN, viewport);
            }
            Key::Named(NamedKey::ArrowDown) => {
                self.engine.camera.pan_by_pixels(0.0, -KEY_PAN, viewport);
            }
            Key::Character(text) if text == "+" || text == "=" => {
                self.engine.camera.zoom_center(NOTCH_ZOOM, viewport);
            }
            Key::Character(text) if text == "-" => {
                self.engine.camera.zoom_center(1.0 / NOTCH_ZOOM, viewport);
            }
            _ => {
                let press = KeyPress {
                    key: key.clone(),
                    code,
                    modifiers,
                    repeat,
                };
                self.with_cx(|module, cx| module.key(cx, &press));
            }
        }
    }

    /// Marks the start of a frame.
    pub(crate) fn begin_frame(&mut self) {
        self.previous_frame_started = self.frame_started;
        self.frame_started = Some(Instant::now());
        self.phases = CpuPhases::default();
        self.submitted_ns = None;
        self.engine.text.begin_frame();
    }

    /// Everything before the picture: events, module update, layout, uploads.
    pub(crate) fn prepare(&mut self, size: (u32, u32)) -> Result<(), AppError> {
        profiling::scope!("frame::prepare");
        let mut lap = Instant::now();
        let mut split = || {
            let now = Instant::now();
            let took = now - lap;
            lap = now;
            took
        };
        let events = self.engine.ui.drain_events();
        self.with_cx(|module, cx| {
            for event in events {
                module.ui_event(cx, event);
            }
            module.update(cx);
        });
        self.phases.update = split();
        self.engine.ui.layout(&mut self.engine.text);
        self.phases.layout = split();

        let Engine {
            gpu,
            resources,
            ui,
            ui_renderer,
            text,
            map,
            camera,
            format,
            scale,
            frame,
            draw_borders,
            border_lod,
            ..
        } = &mut self.engine;
        map.set_lod_enabled(*border_lod);
        resources.sync(gpu)?;

        self.last_map_stats = map.prepare(
            gpu,
            &MapFrame {
                camera: *camera,
                viewport: size,
                dpi: *scale,
                draw_borders: *draw_borders,
            },
        )?;
        self.phases.map = split();
        ui_renderer.prepare(gpu, resources, ui, text)?;
        self.phases.ui = split();

        self.overlay_has_content = false;
        if let Some(overlay) = self.overlay.as_mut() {
            let mut cx = OverlayCx {
                gpu,
                resources,
                window: self.window.as_ref(),
                size,
                scale: *scale,
                format: *format,
                host: &mut self.host,
                frame: *frame,
                profile: &self.profile,
            };
            let name = overlay.name().to_owned();
            // The overlay is a separate failure domain: a panic or a GPU error in it switches it
            // off and the game goes on.
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| overlay.prepare(&mut cx)));
            match outcome {
                Ok(Ok(has_content)) => self.overlay_has_content = has_content,
                Ok(Err(error)) => {
                    tracing::error!(overlay = %name, %error, "the overlay failed and is off");
                    self.overlay_failure = Some(format!("{name}: {error}"));
                    self.overlay = None;
                }
                Err(payload) => {
                    let message = panic_text(payload.as_ref());
                    tracing::error!(overlay = %name, %message, "the overlay panicked and is off");
                    self.overlay_failure = Some(format!("{name} panicked: {message}"));
                    self.overlay = None;
                }
            }
        }
        self.phases.overlay = split();
        Ok(())
    }

    /// Records the frame's pass (the map; the UI and the overlay over it) into `target` and
    /// submits it; two passes with [`FrameCx::split_passes`]. The target must have the size the
    /// frame was prepared for.
    pub(crate) fn draw(&mut self, target: PassTarget<'_>) -> Result<Drawn, AppError> {
        profiling::scope!("frame::draw");
        let started = Instant::now();
        let engine = &self.engine;
        let map = &engine.map;
        let ui_renderer = &engine.ui_renderer;
        let overlay = if self.overlay_has_content {
            self.overlay.as_deref()
        } else {
            None
        };
        let overlay_panic = std::cell::Cell::new(None::<(String, String)>);
        let mut passes = PassList::new("client frame");
        // A panic while the overlay records its draws is caught here, like one in `prepare`: the
        // overlay is switched off after the frame and the game's own draws are unaffected.
        let overlay_panic_slot = &overlay_panic;
        let draw_over = move |pass: &mut wgpu::RenderPass<'_>| {
            ui_renderer.draw(pass);
            if let Some(overlay) = overlay {
                let drew = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    overlay.draw(pass);
                }));
                if let Err(payload) = drew {
                    overlay_panic_slot.set(Some((
                        overlay.name().to_owned(),
                        panic_text(payload.as_ref()),
                    )));
                }
            }
        };
        if engine.split_passes {
            passes.pass("map", target, Some(engine.theme_background), move |pass| {
                map.draw(pass);
            });
            passes.pass("ui", target, None, draw_over);
        } else {
            passes.pass(
                "frame",
                target,
                Some(engine.theme_background),
                move |pass| {
                    map.draw(pass);
                    draw_over(pass);
                },
            );
        }
        if let Some(timer) = &engine.timer {
            timer.set_pass_detail(engine.split_passes);
        }
        let timing = engine.timer.as_ref().map(|timer| (timer, engine.frame));
        let submission = passes.submit(&engine.gpu, timing);
        let clock = engine.gpu.adapter().get_presentation_timestamp().0;
        self.submitted_ns = (clock != u128::MAX && clock != 0).then_some(clock);
        self.phases.record = started.elapsed();
        if let Some((name, message)) = overlay_panic.take() {
            tracing::error!(overlay = %name, %message, "the overlay panicked while drawing and is off");
            self.overlay_failure = Some(format!("{name} panicked while drawing: {message}"));
            self.overlay = None;
        }
        Ok(Drawn {
            submission: submission?,
        })
    }

    /// Lets wgpu run callbacks, collects GPU timestamps and tells the module the frame is done.
    /// `present` is how long presenting took (zero offscreen).
    pub(crate) fn end_frame(&mut self, acquire: Duration, present: Duration, drawn: &Drawn) {
        self.phases.present = present;
        let engine = &mut self.engine;
        engine.gpu.poll(false);
        if let Some(timer) = &engine.timer {
            timer.collect(&engine.gpu);
            self.gpu_arrived.extend(timer.take_results());
        }
        let started = self.frame_started.unwrap_or_else(Instant::now);
        let cpu_work = started.elapsed().saturating_sub(acquire);
        let period = match self.previous_frame_started {
            Some(previous) => started.saturating_duration_since(previous),
            None => Duration::ZERO,
        };
        let index = engine.frame;

        self.profile.cpu_ms.push(cpu_work.as_secs_f32() * 1000.0);
        for arrived in &self.gpu_arrived {
            self.profile.gpu_ms.push(arrived.ms as f32);
        }
        trim(&mut self.profile.cpu_ms);
        trim(&mut self.profile.gpu_ms);

        let times = FrameTimes {
            index,
            period,
            acquire,
            cpu_work,
            gpu_timed: drawn.submission.timed,
            gpu_arrived: std::mem::take(&mut self.gpu_arrived),
            map: self.last_map_stats,
            ui_quads: u32::try_from(self.engine.ui_renderer.batcher().instances().len())
                .unwrap_or(u32::MAX),
            ui_vertices: u32::try_from(self.engine.ui_renderer.batcher().vertices().len())
                .unwrap_or(u32::MAX),
            ui_indices: u32::try_from(self.engine.ui_renderer.batcher().indices().len())
                .unwrap_or(u32::MAX),
            glyphs_rasterized: self.engine.ui_renderer.atlas().stats().glyphs_rasterized,
            text_shapes: self.engine.text.stats().shapes,
            phases: self.phases,
            submitted_ns: self.submitted_ns,
        };
        self.with_cx(|module, cx| module.frame_done(cx, &times));
        self.engine.frame += 1;
    }

    /// The diagnostic GPU filler ([`FrameCx::gpu_filler`]): after a presented frame, draws the
    /// map again `gpu_filler` times into an offscreen target and submits that untimed. Nothing
    /// when the switch is `0`.
    pub(crate) fn gpu_filler(&mut self) -> Result<(), AppError> {
        let engine = &mut self.engine;
        if engine.gpu_filler == 0 {
            engine.filler_target = None;
            return Ok(());
        }
        let (width, height) = engine.viewport;
        let fits = engine
            .filler_target
            .as_ref()
            .is_some_and(|t| t.size() == (width, height) && t.format() == engine.format);
        if !fits {
            engine.filler_target = Some(OffscreenTarget::new(
                &engine.gpu,
                "gpu filler",
                width,
                height,
                engine.format,
            )?);
        }
        let Engine {
            gpu,
            map,
            filler_target,
            gpu_filler,
            theme_background,
            ..
        } = engine;
        let Some(target) = filler_target.as_mut() else {
            return Ok(());
        };
        target.ensure(gpu);
        let target: &OffscreenTarget = target;
        let map: &MapRenderer = map;
        let mut passes = PassList::new("gpu filler");
        for _ in 0..*gpu_filler {
            passes.pass(
                "gpu filler",
                PassTarget::Offscreen(target),
                Some(*theme_background),
                move |pass| map.draw(pass),
            );
        }
        passes.submit(gpu, None)?;
        Ok(())
    }

    /// Waits for the GPU and returns the timestamps that were still in flight.
    pub(crate) fn drain_gpu(&mut self) -> Vec<GpuFrameTime> {
        let mut rest = std::mem::take(&mut self.gpu_arrived);
        if let Some(timer) = &self.engine.timer {
            timer.drain(&self.engine.gpu);
            rest.extend(timer.take_results());
        }
        rest
    }

    /// Replaces a lost device: the timer belongs to the old one.
    pub(crate) fn device_recovered(&mut self) {
        self.engine.timer = GpuTimer::new(&self.engine.gpu);
    }
}

fn trim(values: &mut Vec<f32>) {
    if values.len() > PROFILE_FRAMES {
        let excess = values.len() - PROFILE_FRAMES;
        values.drain(..excess);
    }
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a panic with a non-text payload".to_owned()
    }
}

/// Keeps the map as large in the window, in logical pixels, when the display scale changes from
/// `from` to `to`.
fn rescale_camera(camera: &mut Camera, from: f32, to: f32) {
    camera.scale *= f64::from(to) / f64::from(from);
}

#[cfg(test)]
mod tests {
    use parva_map::MapSize;

    use super::*;

    #[test]
    fn a_change_of_display_scale_and_back_leaves_the_zoom_as_it_was() {
        let mut camera = Camera::new(MapSize {
            width: 2000,
            height: 1000,
        });
        let small = Viewport::new(1280, 800);
        camera.fit(small);
        camera.zoom_center(3.0, small);
        let zoom = camera.scale;

        rescale_camera(&mut camera, 1.0, 2.0);
        camera.normalize(Viewport::new(2560, 1600));
        assert!((camera.scale - zoom * 2.0).abs() < 1e-9);
        rescale_camera(&mut camera, 2.0, 1.0);
        camera.normalize(small);
        assert!((camera.scale - zoom).abs() < 1e-9);
    }
}
