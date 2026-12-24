//! The frame-time measurement of ADR-023: `sandbox --bench`.
//!
//! A scripted session runs in a real window: the camera pans and zooms over the whole map, the map
//! mode flips, provinces are selected (which rebuilds the province panel), the pointer opens the
//! nested tooltips, the country table scrolls and re-sorts, and the simulation runs at 120 ticks
//! per second so snapshots keep arriving and the map keeps repainting its changed provinces.
//!
//! **The measure** (ADR-023, as the user redefined it): the *work time* of a frame is the CPU work
//! of the frame (its start to the end of `present`, without the wait for a drawable, `acquire`)
//! plus the GPU time the frame's timestamps measured. The period of the frame is information only
//! (with vsync it measures the display). The gate is the worst work time over every frame after
//! the warm-up: it passes at 8 ms or less. The verdict is `INVALID`, never `PASS`, when the
//! measurement does not fit the definition: the device has no timestamp support, a single
//! measured frame came back without a GPU time (a frame without one is no frame that can be
//! left out, it may be the worst), a measured frame was not drawn into 1920x1080 physical
//! pixels at an interface scale of `1` ([`SURFACE_SIZE`]), or the game measured was not the
//! shipped one: a content or UI layer was given, or a step of the scenario found nothing on
//! screen to work with ([`scene_problem`]).
//!
//! That surface does not depend on the display ([`parva_app::AppConfig::surface_size`]). The
//! window is 1920x1080 logical points, without decorations so that the title bar does not take
//! part of the screen; on a HiDPI display macOS stretches the surface over it. Elsewhere the
//! window itself is 1920x1080 physical pixels.
//!
//! **The diagnostics** (printed before the `RESULT:` line, they change neither the verdict nor the
//! scenario): what the scenario did in every frame (map mode change, selection, panel rebuild,
//! zoom, tooltip depth) and what the map renderer and the UI uploaded and drew, kept in a buffer
//! reserved before the first frame and written once per frame; the report then lists the worst 15
//! frames, the GPU time per window of 150 frames, and the GPU and CPU time per kind of frame.
//! The diagnostics also place each frame's GPU work in time (the raw stamps, the GPU idle time
//! before it, how long after its submission it started), split its CPU work into phases, show the
//! spread of the GPU time and list the GPU spikes (a frame far above its neighbours).
//! `--bench-dump FILE` writes all of it as one CSV row per measured frame.
//!
//! **Diagnostic switches** ([`BenchSwitches`], each opt-in, each makes the verdict `INVALID`):
//! `--bench-native-scale` (the display's own resolution and scale), `--bench-no-borders` (no
//! border pass), `--bench-no-lod` (baked border geometry at every zoom),
//! `--bench-split-passes` (the map and the UI in two passes, each timed: the GPU time splits into
//! map, gap and UI), `--bench-gpu-filler N` (after every frame, `N` untimed extra map passes keep
//! the GPU busy, which shows how much of the GPU time is the GPU's power state) and
//! `--bench-no-vsync` (present without waiting for the display).
//!
//! The run needs a display, so it is the user's to run on the M4 Pro; the container only tests
//! the verdict arithmetic and the report.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use parva_app::{App, CpuPhases, FrameCx, FrameTimes, WindowFacts};
use parva_gfx::{GpuFrameTime, MAX_TIMED_PASSES, StampTally};
use parva_map_render::{FrameStats, PALETTE_SIDE};
use parva_platform::InputEvent;

use super::commands::CommandPort;
use super::map_modes::ModeKind;
use super::panels::country_table;
use super::{
    ClientMode, ClientOptions, SandboxClient, Script, app_config, level_speed, new_game, new_panels,
};

/// The worst work time that passes, in milliseconds (ADR-023).
pub const GATE_MS: f64 = 8.0;
/// Frames measured when `--frames` is not given.
pub const DEFAULT_FRAMES: u64 = 1500;
/// Frames drawn and not measured first: shaders compile, atlases fill, caches warm up.
pub const WARMUP_FRAMES: u64 = 120;
/// The window of the measurement, in logical points.
pub const LOGICAL_SIZE: (f64, f64) = (1920.0, 1080.0);
/// The surface the measured frames are drawn into, in physical pixels, at an interface scale of
/// `1`, whatever the display (ADR-023).
pub const SURFACE_SIZE: (u32, u32) = (1920, 1080);

/// What the scenario did in one frame and what the renderers did for it.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameNote {
    /// The map mode was switched this frame: `0` no, `1` political, `2` development.
    pub mode_change: u8,
    /// A province was selected this frame (the panel is rebuilt by the next frame's update).
    pub selected: bool,
    /// Rebuilds of the province panel since the start (cumulative).
    pub panel_rebuilds: u64,
    /// Camera zoom as a multiple of the zoom that fits the map.
    pub zoom: f32,
    /// Open tooltip levels.
    pub tooltip_depth: u8,
    /// Whether the country table the scenario scrolls was on screen.
    pub table_shown: bool,
    /// The tick of the newest snapshot.
    pub tick: u64,
    /// What the map renderer uploaded and drew.
    pub map: FrameStats,
    /// UI quads recorded.
    pub ui_quads: u32,
    /// UI mesh vertices recorded.
    pub ui_vertices: u32,
    /// UI mesh indices recorded.
    pub ui_indices: u32,
    /// Glyphs rasterised and uploaded since the start (cumulative; one texture write each).
    pub glyphs: u64,
    /// Texts shaped since the start (cumulative).
    pub shapes: u64,
}

/// The diagnostic switches of a bench run. All off is the measurement of ADR-023; any switch
/// makes the run a diagnostic one, whose verdict is `INVALID`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BenchSwitches {
    /// Draw at the display's own resolution and scale instead of [`SURFACE_SIZE`].
    pub native_scale: bool,
    /// Leave the border pass out.
    pub no_borders: bool,
    /// Draw the baked border geometry at every zoom.
    pub no_lod: bool,
    /// Draw the map and the UI in two passes and time each.
    pub split_passes: bool,
    /// Untimed extra map passes after every frame (`0`: none).
    pub gpu_filler: u32,
    /// Present without waiting for the display.
    pub no_vsync: bool,
}

impl BenchSwitches {
    /// Whether any switch is on.
    pub fn is_ablation(&self) -> bool {
        *self != BenchSwitches::default()
    }

    /// The switches that are on, for the report; empty when none is.
    pub fn describe(&self) -> String {
        let mut on = Vec::new();
        if self.native_scale {
            on.push("the display's own resolution and scale".to_owned());
        }
        if self.no_borders {
            on.push("no border pass".to_owned());
        }
        if self.no_lod {
            on.push("baked borders at every zoom (no LOD)".to_owned());
        }
        if self.split_passes {
            on.push("map and UI in two timed passes".to_owned());
        }
        if self.gpu_filler > 0 {
            on.push(format!(
                "{} untimed GPU filler pass(es) after each frame",
                self.gpu_filler
            ));
        }
        if self.no_vsync {
            on.push("no vsync".to_owned());
        }
        on.join(", ")
    }
}

/// Number of [`CpuPhases`] a sample keeps (see [`PHASE_NAMES`]).
pub const PHASES: usize = 7;
/// Names of the CPU phases, in the order of [`FrameDetail::phases_ms`].
pub const PHASE_NAMES: [&str; PHASES] = [
    "update", "layout", "map", "ui", "overlay", "record", "present",
];

/// Where a frame's work went and when its GPU work ran (diagnostics only).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameDetail {
    /// Raw GPU start and end ticks.
    pub gpu_ticks: Option<(u64, u64)>,
    /// Nanoseconds per GPU tick.
    pub period_ns: f64,
    /// Raw begin and end ticks of each pass (with `--bench-split-passes`).
    pub passes: [Option<(u64, u64)>; MAX_TIMED_PASSES],
    /// The presentation clock right after the submission, nanoseconds.
    pub submitted_ns: Option<u128>,
    /// CPU phases in milliseconds, in the order of [`PHASE_NAMES`].
    pub phases_ms: [f64; PHASES],
}

impl FrameDetail {
    fn ms(&self, from: u64, to: u64) -> f64 {
        let delta = if to >= from {
            (to - from) as f64
        } else {
            -((from - to) as f64)
        };
        delta * self.period_ns / 1.0e6
    }

    /// Duration of pass `i`, milliseconds.
    pub fn pass_ms(&self, i: usize) -> Option<f64> {
        self.passes
            .get(i)
            .copied()
            .flatten()
            .map(|(begin, end)| self.ms(begin, end))
    }

    /// From the end of pass `i` to the begin of pass `i + 1`, milliseconds; negative when the
    /// next pass's vertex stage started before this one's fragment stage ended.
    pub fn gap_ms(&self, i: usize) -> Option<f64> {
        let end = self.passes.get(i).copied().flatten()?.1;
        let begin = self.passes.get(i + 1).copied().flatten()?.0;
        Some(self.ms(end, begin))
    }

    /// GPU idle time between the end of `previous` and the start of this frame, milliseconds
    /// (negative when they overlapped).
    pub fn idle_after(&self, previous: &FrameDetail) -> Option<f64> {
        let (_, previous_end) = previous.gpu_ticks?;
        let (start, _) = self.gpu_ticks?;
        Some(self.ms(previous_end, start))
    }

    /// From the submission to the start of the GPU work, milliseconds, assuming the GPU stamps
    /// and the presentation clock count the same nanoseconds (true on Apple GPUs; check the
    /// report's plausibility line).
    pub fn submit_to_start_ms(&self) -> Option<f64> {
        let submitted = self.submitted_ns?;
        let (start, _) = self.gpu_ticks?;
        let start_ns = start as f64 * self.period_ns;
        Some((start_ns - submitted as f64) / 1.0e6)
    }

    /// CPU work not in any phase (frame start and end: polling, timestamp collection).
    pub fn rest_ms(&self, cpu_ms: f64) -> f64 {
        cpu_ms - self.phases_ms.iter().sum::<f64>()
    }
}

fn phases_ms(phases: &CpuPhases) -> [f64; PHASES] {
    [
        phases.update,
        phases.layout,
        phases.map,
        phases.ui,
        phases.overlay,
        phases.record,
        phases.present,
    ]
    .map(|d| d.as_secs_f64() * 1000.0)
}

/// What was measured for one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameSample {
    /// Index of the frame, from the first drawn frame.
    pub index: u64,
    /// CPU work of the frame without `acquire`, milliseconds.
    pub cpu_ms: f64,
    /// GPU time of the frame, milliseconds, when it was measured.
    pub gpu_ms: Option<f64>,
    /// Wait for the drawable, milliseconds (information).
    pub acquire_ms: f64,
    /// Period since the previous frame, milliseconds (information).
    pub period_ms: f64,
    /// Diagnostics of the frame; not part of the verdict.
    pub detail: FrameDetail,
}

impl FrameSample {
    /// CPU work plus GPU time; `None` for a frame whose GPU time was not measured (it has no
    /// work time, it is not a frame of zero GPU work).
    pub fn work_ms(&self) -> Option<f64> {
        self.gpu_ms.map(|gpu| self.cpu_ms + gpu)
    }
}

/// How the measurement came out.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// The worst work time is within the gate.
    Pass,
    /// The worst work time is over the gate.
    Fail,
    /// The measurement cannot be trusted; the reason.
    Invalid(String),
}

impl Verdict {
    /// The word of the result line.
    pub fn word(&self) -> &'static str {
        match self {
            Verdict::Pass => "PASS",
            Verdict::Fail => "FAIL",
            Verdict::Invalid(_) => "INVALID",
        }
    }
}

/// What the measured frames were drawn into, and on what.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceSpan {
    /// Smallest width and height of the render target over the measured frames, physical pixels.
    pub size_min: (u32, u32),
    /// Largest width and height of it.
    pub size_max: (u32, u32),
    /// Smallest interface scale the measured frames were drawn at.
    pub scale_min: f32,
    /// Largest one.
    pub scale_max: f32,
    /// The smallest and the largest window size and display scale seen over the measured
    /// frames; `None` without a window.
    pub window: Option<(WindowFacts, WindowFacts)>,
}

impl SurfaceSpan {
    /// The span of one frame.
    fn new(size: (u32, u32), scale: f32, window: Option<WindowFacts>) -> SurfaceSpan {
        SurfaceSpan {
            size_min: size,
            size_max: size,
            scale_min: scale,
            scale_max: scale,
            window: window.map(|window| (window, window)),
        }
    }

    /// Takes one more frame in.
    fn add(&mut self, size: (u32, u32), scale: f32, window: Option<WindowFacts>) {
        if let Some(window) = window {
            let (min, max) = self.window.get_or_insert((window, window));
            min.size = (min.size.0.min(window.size.0), min.size.1.min(window.size.1));
            max.size = (max.size.0.max(window.size.0), max.size.1.max(window.size.1));
            min.scale_factor = min.scale_factor.min(window.scale_factor);
            max.scale_factor = max.scale_factor.max(window.scale_factor);
        }
        self.size_min = (self.size_min.0.min(size.0), self.size_min.1.min(size.1));
        self.size_max = (self.size_max.0.max(size.0), self.size_max.1.max(size.1));
        self.scale_min = self.scale_min.min(scale);
        self.scale_max = self.scale_max.max(scale);
    }

    /// The sizes and scales drawn, as `1920x1080 px at scale 1.00`.
    fn drawn(&self) -> String {
        let size = |(width, height): (u32, u32)| format!("{width}x{height}");
        let mut sizes = size(self.size_min);
        if self.size_max != self.size_min {
            sizes = format!("{sizes} to {}", size(self.size_max));
        }
        let mut scales = format!("{:.2}", self.scale_min);
        if self.scale_max > self.scale_min {
            scales = format!("{scales} to {:.2}", self.scale_max);
        }
        format!("{sizes} px at scale {scales}")
    }

    /// The display's scale and the window's size, as `display scale 2.00, window 3840x2160 px`.
    fn shown(&self) -> String {
        let Some((min, max)) = self.window else {
            return "no window".to_owned();
        };
        let mut scales = format!("{:.2}", min.scale_factor);
        if max.scale_factor > min.scale_factor {
            scales = format!("{scales} to {:.2}", max.scale_factor);
        }
        let mut sizes = format!("{}x{}", min.size.0, min.size.1);
        if max.size != min.size {
            sizes = format!("{sizes} to {}x{}", max.size.0, max.size.1);
        }
        let changed = if min == max {
            ""
        } else {
            " (changed during the run)"
        };
        format!("display scale {scales}, window {sizes} px{changed}")
    }

    /// Why this is not the surface ADR-023 measures, if it is not: [`SURFACE_SIZE`] at scale `1`
    /// for every measured frame.
    pub fn problem(&self) -> Option<String> {
        let unit = |scale: f32| (scale - 1.0).abs() < 1.0e-3;
        let wanted = self.size_min == SURFACE_SIZE
            && self.size_max == SURFACE_SIZE
            && unit(self.scale_min)
            && unit(self.scale_max);
        (!wanted).then(|| {
            format!(
                "the frames were drawn into {}, not {}x{} px at scale 1.00",
                self.drawn(),
                SURFACE_SIZE.0,
                SURFACE_SIZE.1
            )
        })
    }
}

/// Why the scenario did not play out on the screen, if it did not: its steps look for the
/// country table and the tax efficiency's nested tooltip, and a step that finds nothing is
/// passed over, which would leave a lighter scene to measure. `notes` are by frame index.
pub fn scene_problem(notes: &[FrameNote]) -> Option<String> {
    let measured = notes
        .get(usize::try_from(WARMUP_FRAMES).unwrap_or(usize::MAX)..)
        .unwrap_or_default();
    let mut missing = Vec::new();
    if measured.iter().any(|note| !note.table_shown) {
        missing.push("the country table was not on screen");
    }
    if !measured.iter().any(|note| note.tooltip_depth >= 2) {
        missing.push("the nested tooltip never opened");
    }
    (!missing.is_empty()).then(|| {
        format!(
            "the scenario did not play out: {} in the measured frames",
            missing.join(" and ")
        )
    })
}

/// Why a run cannot be judged, if it cannot: it measured with a diagnostic switch, another game
/// than the shipped one, another surface than ADR-023's or only part of the scenario.
fn run_problem(
    options: &ClientOptions,
    surface: Option<&SurfaceSpan>,
    notes: &[FrameNote],
) -> Option<String> {
    if options.bench.is_ablation() {
        return Some(format!(
            "diagnostic run ({}): the time is not the game's",
            options.bench.describe()
        ));
    }
    let layers: Vec<String> = [
        ("--content", &options.content),
        ("--ui-layer", &options.ui_layers),
    ]
    .iter()
    .flat_map(|(flag, dirs)| {
        dirs.iter()
            .map(move |dir| format!("{flag} {}", dir.display()))
    })
    .collect();
    if !layers.is_empty() {
        return Some(format!(
            "the measured game is the shipped one, without {}",
            layers.join(", ")
        ));
    }
    match surface {
        Some(surface) => surface.problem().or_else(|| scene_problem(notes)),
        None => Some("no frame was measured".to_owned()),
    }
}

/// Judges a run: `samples` are the measured frames, `gpu_timed` whether the device can time
/// them, `surface_problem` why they were not drawn into the measured surface (see
/// [`SurfaceSpan::problem`]) or why the run measures something else.
pub fn verdict(
    samples: &[FrameSample],
    gpu_timed: bool,
    surface_problem: Option<&str>,
    gate_ms: f64,
) -> Verdict {
    if !gpu_timed {
        return Verdict::Invalid("the device has no GPU timestamp support".to_owned());
    }
    if let Some(problem) = surface_problem {
        return Verdict::Invalid(problem.to_owned());
    }
    if samples.len() < 100 {
        return Verdict::Invalid(format!(
            "only {} frame(s) were measured (at least 100 are needed)",
            samples.len()
        ));
    }
    let missing = samples
        .iter()
        .filter(|sample| sample.gpu_ms.is_none())
        .count();
    if missing > 0 {
        return Verdict::Invalid(format!(
            "{missing} of {} frames came back without a GPU time; ADR-023 judges the worst of \
             all frames, and an unmeasured frame may be that one",
            samples.len()
        ));
    }
    let worst = samples
        .iter()
        .filter_map(FrameSample::work_ms)
        .fold(0.0_f64, f64::max);
    if worst.is_nan() {
        return Verdict::Invalid("a frame time is not a number".to_owned());
    }
    if worst <= gate_ms {
        Verdict::Pass
    } else {
        Verdict::Fail
    }
}

/// `per_cent`-th percentile of `values` (nearest rank); `0` for an empty series.
pub fn percentile(values: &[f64], per_cent: usize) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted[(sorted.len() - 1) * per_cent / 100]
}

/// The script of the measurement.
pub struct BenchScript {
    total: u64,
    warmup: u64,
    land: Vec<parva_map::ProvinceId>,
    cpu: BTreeMap<u64, CpuRecord>,
    gpu: BTreeMap<u64, GpuFrameTime>,
    surface: Option<SurfaceSpan>,
    notes: Vec<FrameNote>,
    pending: FrameNote,
    pending_frame: Option<u64>,
    switches: BenchSwitches,
    lod_levels: Vec<(f32, usize)>,
}

/// The CPU side of one frame as recorded.
#[derive(Clone, Copy, Debug)]
struct CpuRecord {
    cpu_ms: f64,
    acquire_ms: f64,
    period_ms: f64,
    phases_ms: [f64; PHASES],
    submitted_ns: Option<u128>,
}

impl BenchScript {
    /// A script that measures `frames` frames after the warm-up, with the diagnostic `switches`.
    pub fn new(frames: u64, switches: BenchSwitches) -> BenchScript {
        let total = frames + WARMUP_FRAMES;
        BenchScript {
            // Reserved now, so that recording a frame never allocates.
            notes: Vec::with_capacity(usize::try_from(total).unwrap_or(0)),
            pending: FrameNote::default(),
            pending_frame: None,
            switches,
            lod_levels: Vec::new(),
            total,
            warmup: WARMUP_FRAMES,
            land: Vec::new(),
            cpu: BTreeMap::new(),
            gpu: BTreeMap::new(),
            surface: None,
        }
    }

    /// Drives the scene for the frame about to be drawn.
    pub fn step(&mut self, client: &mut SandboxClient, cx: &mut FrameCx<'_>) {
        let frame = cx.frame;
        let viewport = cx.camera_viewport();
        if self.pending_frame != Some(frame) {
            self.pending = FrameNote::default();
            self.pending_frame = Some(frame);
        }
        *cx.draw_borders = !self.switches.no_borders;
        *cx.border_lod = !self.switches.no_lod;
        *cx.split_passes = self.switches.split_passes;
        *cx.gpu_filler = self.switches.gpu_filler;
        if frame == 0 {
            self.lod_levels = cx.map.lod_levels();
            self.land = cx
                .map
                .map()
                .graph()
                .provinces()
                .iter()
                .filter(|province| province.kind == parva_map::ProvinceKind::Land)
                .map(|province| province.id)
                .collect();
            // Snapshots keep arriving and the map keeps repainting while the frames are timed:
            // a choice that comes up opens its window, and the game runs on.
            client.keep_running_through_choices(cx);
            let _ = cx.host.set_speed(level_speed(4));
        }

        // The camera: a slow pan over the map and a zoom between the whole map and 12 times it.
        let t = frame as f64;
        let tau = std::f64::consts::TAU;
        let lowest = cx.camera.min_scale(viewport);
        let zoom = 1.0 + 11.0 * (0.5 - 0.5 * (t / 420.0 * tau).cos());
        cx.camera.scale = lowest * zoom;
        let width = cx.camera.map_width();
        let height = cx.camera.map_height();
        cx.camera.look_at(
            width * (0.5 + 0.35 * (t / 900.0 * tau).sin()),
            height * (0.5 + 0.25 * (t / 610.0 * tau).sin()),
            viewport,
        );

        if frame > 0 && frame.is_multiple_of(150) {
            let mode = client.mode.other();
            client.set_mode(cx, mode);
            self.pending.mode_change = if mode == ModeKind::Political { 1 } else { 2 };
        }
        if frame.is_multiple_of(90) && !self.land.is_empty() {
            let index = usize::try_from(frame / 90 * 7919).unwrap_or(0) % self.land.len();
            client.select(cx, Some(self.land[index]));
            self.pending.selected = true;
        }

        // The pointer opens the nested tooltips and leaves again.
        let efficiency = cx
            .ui
            .node_by_id("efficiency")
            .filter(|node| cx.ui.rect(*node).w > 0.0);
        match (frame % 240, efficiency) {
            (100, Some(node)) => {
                let rect = cx.ui.rect(node);
                let _ = cx.ui.handle(&InputEvent::PointerMoved {
                    x: rect.x + rect.w / 2.0,
                    y: rect.y + rect.h / 2.0,
                });
            }
            (130, Some(_)) => {
                if let Some(rect) = cx.ui.tooltips().line_rect(cx.ui.tree(), 1, 0) {
                    let _ = cx.ui.handle(&InputEvent::PointerMoved {
                        x: rect.x + rect.w / 2.0,
                        y: rect.y + rect.h / 2.0,
                    });
                }
            }
            (190, _) => {
                let _ = cx.ui.handle(&InputEvent::PointerMoved { x: 1.0, y: 1.0 });
            }
            _ => {}
        }

        // The country table scrolls every frame and changes its sort now and then.
        if let Some(table) = country_table(cx.ui) {
            cx.ui.scroll_table_to(table, (frame as f32 * 4.0) % 1500.0);
            if frame.is_multiple_of(200) {
                let column = usize::try_from(frame / 200 % 5).unwrap_or(0);
                cx.ui
                    .set_table_sort(table, Some((column, (frame / 200).is_multiple_of(2))));
            }
        }

        self.pending.table_shown = cx.ui.node_by_id("countries").is_some_and(|node| {
            let rect = cx.ui.rect(node);
            country_table(cx.ui).is_some() && rect.w > 0.0 && rect.h > 0.0
        });
        self.pending.panel_rebuilds = client.panels().rebuilds();
        self.pending.zoom = (cx.camera.scale / lowest) as f32;
        self.pending.tooltip_depth = u8::try_from(cx.ui.tooltips().depth()).unwrap_or(u8::MAX);
        self.pending.tick = cx.host.latest().tick;
    }

    /// Records what a frame took and ends the run after the last one.
    pub fn frame_done(&mut self, cx: &mut FrameCx<'_>, times: &FrameTimes) {
        for arrived in &times.gpu_arrived {
            self.gpu.insert(arrived.tag, *arrived);
        }
        self.cpu.insert(
            times.index,
            CpuRecord {
                cpu_ms: times.cpu_work.as_secs_f64() * 1000.0,
                acquire_ms: times.acquire.as_secs_f64() * 1000.0,
                period_ms: times.period.as_secs_f64() * 1000.0,
                phases_ms: phases_ms(&times.phases),
                submitted_ns: times.submitted_ns,
            },
        );
        if usize::try_from(times.index).is_ok_and(|index| index == self.notes.len()) {
            self.notes.push(FrameNote {
                map: times.map,
                ui_quads: times.ui_quads,
                ui_vertices: times.ui_vertices,
                ui_indices: times.ui_indices,
                glyphs: times.glyphs_rasterized,
                shapes: times.text_shapes,
                ..self.pending
            });
        }
        if times.index >= self.warmup {
            self.surface
                .get_or_insert_with(|| SurfaceSpan::new(cx.viewport, cx.scale, cx.window))
                .add(cx.viewport, cx.scale, cx.window);
        }
        if times.index + 1 >= self.total {
            cx.request_exit();
        }
    }

    /// The measured frames, once the GPU times that were still in flight were added.
    pub fn samples(&mut self, tail: &[GpuFrameTime]) -> Vec<FrameSample> {
        for arrived in tail {
            self.gpu.insert(arrived.tag, *arrived);
        }
        self.cpu
            .range(self.warmup..)
            .map(|(index, record)| {
                let gpu = self.gpu.get(index);
                FrameSample {
                    index: *index,
                    cpu_ms: record.cpu_ms,
                    gpu_ms: gpu.map(|g| g.ms),
                    acquire_ms: record.acquire_ms,
                    period_ms: record.period_ms,
                    detail: FrameDetail {
                        gpu_ticks: gpu.map(|g| g.ticks),
                        period_ns: gpu.map_or(1.0, |g| g.period_ns),
                        passes: gpu.map_or([None; MAX_TIMED_PASSES], |g| g.passes),
                        submitted_ns: record.submitted_ns,
                        phases_ms: record.phases_ms,
                    },
                }
            })
            .collect()
    }

    /// What the scenario did in each frame, by frame index.
    pub fn notes(&self) -> &[FrameNote] {
        &self.notes
    }

    /// The border levels of detail of the map: tolerance and segment count of each.
    pub fn lod_levels(&self) -> &[(f32, usize)] {
        &self.lod_levels
    }

    /// The diagnostic switches of the run.
    pub fn switches(&self) -> BenchSwitches {
        self.switches
    }

    /// What the measured frames were drawn into; `None` when no frame was measured.
    pub fn surface(&self) -> Option<SurfaceSpan> {
        self.surface
    }
}

/// Frames per window of the GPU time summary.
const DIAG_WINDOW: u64 = 150;
/// Frames listed in the worst-frame table.
const WORST_FRAMES: usize = 15;

fn kib(bytes: u64) -> f64 {
    bytes as f64 / 1024.0
}

/// One line about a frame: what the scenario did and what was uploaded and drawn.
fn describe(note: &FrameNote, previous: Option<&FrameNote>) -> String {
    let before = previous.copied().unwrap_or_default();
    let mode = match note.mode_change {
        1 => "->political",
        2 => "->development",
        _ => "-",
    };
    let palette_bytes = u64::from(note.map.palette_rows) * u64::from(PALETTE_SIDE) * 4;
    let ui_bytes = u64::from(note.ui_quads) * 96
        + u64::from(note.ui_vertices) * 20
        + u64::from(note.ui_indices) * 4;
    format!(
        "zoom {:.1}x tip {} mode {} sel {} panel+{} | tick {} (+{}) | map: lod {} {} segs in {} draws, \
         palette {}w/{}r (~{:.0} KiB), styles {}w, gpu state rebuilt {} | ui: {} quads {}v/{}i \
         (~{:.0} KiB), glyph writes +{}, shaped +{}",
        note.zoom,
        note.tooltip_depth,
        mode,
        if note.selected { "yes" } else { "-" },
        note.panel_rebuilds.saturating_sub(before.panel_rebuilds),
        note.tick,
        note.tick.saturating_sub(before.tick),
        note.map.lod_level,
        note.map.segments_drawn,
        note.map.draw_calls,
        note.map.palette_writes,
        note.map.palette_rows,
        kib(palette_bytes),
        note.map.style_writes,
        note.map.rebuilt,
        note.ui_quads,
        note.ui_vertices,
        note.ui_indices,
        kib(ui_bytes),
        note.glyphs.saturating_sub(before.glyphs),
        note.shapes.saturating_sub(before.shapes),
    )
}

#[derive(Default)]
struct Tally {
    n: usize,
    gpu_sum: f64,
    gpu_max: f64,
    cpu_sum: f64,
    cpu_max: f64,
}

impl Tally {
    fn add(&mut self, sample: &FrameSample) {
        let Some(gpu) = sample.gpu_ms else {
            return;
        };
        self.n += 1;
        self.gpu_sum += gpu;
        self.gpu_max = self.gpu_max.max(gpu);
        self.cpu_sum += sample.cpu_ms;
        self.cpu_max = self.cpu_max.max(sample.cpu_ms);
    }

    fn line(&self, label: &str) -> String {
        if self.n == 0 {
            return format!("  {label:<46} 0 frames\n");
        }
        let n = self.n as f64;
        format!(
            "  {label:<46} {:>5} frames  gpu mean {:.2} max {:.2}  cpu mean {:.2} max {:.2}\n",
            self.n,
            self.gpu_sum / n,
            self.gpu_max,
            self.cpu_sum / n,
            self.cpu_max
        )
    }
}

type Kind = fn(&FrameNote, Option<&FrameNote>) -> bool;

/// The diagnostic tables: worst frames, GPU time over the run and per kind of frame. Built after
/// the measurement; it only reads what the run recorded.
pub fn diagnostics(
    samples: &[FrameSample],
    notes: &[FrameNote],
    lod_levels: &[(f32, usize)],
    switches: BenchSwitches,
) -> String {
    let note_of = |index: u64| usize::try_from(index).ok().and_then(|i| notes.get(i));
    let before = |index: u64| {
        index
            .checked_sub(1)
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| notes.get(i))
    };
    let mut out = String::from("-- diagnostics (they do not change the verdict) --\n");
    if switches.is_ablation() {
        out.push_str(&format!(
            "ablation: {} (a diagnostic run; the verdict is INVALID)\n",
            switches.describe()
        ));
    }
    if !lod_levels.is_empty() {
        out.push_str("border levels of detail (tolerance in map pixels: segments):");
        for (level, (tolerance, count)) in lod_levels.iter().enumerate() {
            out.push_str(&format!(" L{level} {tolerance}: {count};"));
        }
        out.push('\n');
    }
    if samples.is_empty() || notes.is_empty() {
        out.push_str("nothing was recorded\n");
        return out;
    }

    out.push_str(&format!("worst {WORST_FRAMES} frames by work time:\n"));
    let mut worst: Vec<&FrameSample> = samples
        .iter()
        .filter(|sample| sample.work_ms().is_some())
        .collect();
    worst.sort_by(|a, b| {
        b.work_ms()
            .partial_cmp(&a.work_ms())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for sample in worst.into_iter().take(WORST_FRAMES) {
        let what = note_of(sample.index).map_or_else(
            || "no record".to_owned(),
            |note| describe(note, before(sample.index)),
        );
        out.push_str(&format!(
            "  #{:<5} work {:.2} = cpu {:.2} + gpu {:.2} | {what}\n",
            sample.index,
            sample.work_ms().unwrap_or(0.0),
            sample.cpu_ms,
            sample.gpu_ms.unwrap_or(0.0),
        ));
        out.push_str(&format!(
            "         {}\n",
            timing_line(sample, previous_sample(samples, sample.index))
        ));
    }

    out.push_str(&format!("gpu time per window of {DIAG_WINDOW} frames:\n"));
    let first = samples[0].index;
    let mut start = 0;
    while start < samples.len() {
        let window = (samples[start].index - first) / DIAG_WINDOW;
        let end = samples[start..]
            .iter()
            .position(|sample| (sample.index - first) / DIAG_WINDOW != window)
            .map_or(samples.len(), |offset| start + offset);
        let slice = &samples[start..end];
        let gpu: Vec<f64> = slice.iter().filter_map(|sample| sample.gpu_ms).collect();
        let over_4 = gpu.iter().filter(|&&ms| ms > 4.0).count();
        let mean = gpu.iter().sum::<f64>() / gpu.len().max(1) as f64;
        out.push_str(&format!(
            "  frames {:>5}-{:<5} gpu mean {:.2} p99 {:.2} max {:.2}, {over_4} over 4 ms; cpu max {:.2}\n",
            slice[0].index,
            slice[slice.len() - 1].index,
            mean,
            percentile(&gpu, 99),
            percentile(&gpu, 100),
            slice.iter().map(|s| s.cpu_ms).fold(0.0_f64, f64::max),
        ));
        start = end;
    }

    let most_segments = notes
        .iter()
        .map(|note| note.map.segments_drawn)
        .max()
        .unwrap_or(0);
    out.push_str(&format!(
        "by kind of frame (border segments drawn: at most {most_segments}):\n"
    ));
    let kinds: [(&str, Kind); 16] = [
        ("all frames", |_, _| true),
        ("map mode switched", |n, _| n.mode_change != 0),
        ("the frame after a map mode switch", |_, p| {
            p.is_some_and(|p| p.mode_change != 0)
        }),
        ("province selected (the click)", |n, _| n.selected),
        ("province panel rebuilt", |n, p| {
            n.panel_rebuilds > p.map_or(0, |p| p.panel_rebuilds)
        }),
        ("palette uploaded", |n, _| n.map.palette_writes > 0),
        ("border styles uploaded", |n, _| n.map.style_writes > 0),
        ("a tooltip is open", |n, _| n.tooltip_depth > 0),
        ("a snapshot arrived (tick advanced)", |n, p| {
            n.tick > p.map_or(0, |p| p.tick)
        }),
        ("glyphs rasterised", |n, p| {
            n.glyphs > p.map_or(0, |p| p.glyphs)
        }),
        ("zoom under 2x the fit", |n, _| n.zoom < 2.0),
        ("zoom from 2x to 6x", |n, _| (2.0..6.0).contains(&n.zoom)),
        ("zoom 6x or more", |n, _| n.zoom >= 6.0),
        ("border level of detail 0 (as baked)", |n, _| {
            n.map.lod_level == 0
        }),
        ("border level of detail 1 or coarser", |n, _| {
            n.map.lod_level >= 1
        }),
        ("nothing special (none of the events above)", |n, p| {
            n.mode_change == 0
                && !n.selected
                && n.map.palette_writes == 0
                && n.map.style_writes == 0
                && n.tooltip_depth == 0
                && n.glyphs <= p.map_or(0, |p| p.glyphs)
        }),
    ];
    for (label, kind) in kinds {
        let mut tally = Tally::default();
        for sample in samples {
            if let Some(note) = note_of(sample.index)
                && kind(note, before(sample.index))
            {
                tally.add(sample);
            }
        }
        out.push_str(&tally.line(label));
    }
    // Quartiles of the border work, to see whether the GPU time follows it.
    let step = (most_segments / 4).max(1);
    for quarter in 0..4u32 {
        let (low, high) = (
            step * quarter,
            if quarter == 3 {
                u32::MAX
            } else {
                step * (quarter + 1)
            },
        );
        let mut tally = Tally::default();
        for sample in samples {
            if let Some(note) = note_of(sample.index)
                && (low..high).contains(&note.map.segments_drawn)
            {
                tally.add(sample);
            }
        }
        let label = if quarter == 3 {
            format!("border segments drawn {low} or more")
        } else {
            format!("border segments drawn {low} to {}", high - 1)
        };
        out.push_str(&tally.line(&label));
    }
    out.push_str(&timing_diagnostics(samples, notes));
    out
}

/// The sample of frame `index - 1`, when it was measured. `samples` ascend by index.
fn previous_sample(samples: &[FrameSample], index: u64) -> Option<&FrameSample> {
    let before = index.checked_sub(1)?;
    samples
        .binary_search_by_key(&before, |sample| sample.index)
        .ok()
        .map(|at| &samples[at])
}

fn opt_ms(value: Option<f64>) -> String {
    value.map_or_else(|| "-".to_owned(), |ms| format!("{ms:.2}"))
}

/// The second line of a listed frame: when its GPU work ran and where its CPU work went.
fn timing_line(sample: &FrameSample, previous: Option<&FrameSample>) -> String {
    let detail = &sample.detail;
    let idle = previous.and_then(|p| detail.idle_after(&p.detail));
    let mut line = format!(
        "gpu: idle before {}, prev gpu {}, submit->start {}",
        opt_ms(idle),
        opt_ms(previous.and_then(|p| p.gpu_ms)),
        opt_ms(detail.submit_to_start_ms()),
    );
    if let Some(map) = detail.pass_ms(0) {
        line.push_str(&format!(
            ", passes map {map:.2} gap {} ui {}",
            opt_ms(detail.gap_ms(0)),
            opt_ms(detail.pass_ms(1))
        ));
    }
    line.push_str(" | cpu:");
    for (name, ms) in PHASE_NAMES.iter().zip(detail.phases_ms) {
        line.push_str(&format!(" {name} {ms:.2}"));
    }
    line.push_str(&format!(" rest {:.2}", detail.rest_ms(sample.cpu_ms)));
    line
}

fn spread(values: &[f64]) -> String {
    if values.is_empty() {
        return "no data".to_owned();
    }
    format!(
        "min {:.3} / p50 {:.3} / p99 {:.3} / max {:.3} ms ({} frames)",
        percentile(values, 0),
        percentile(values, 50),
        percentile(values, 99),
        percentile(values, 100),
        values.len()
    )
}

/// Pearson correlation of `pairs`; `None` with fewer than three pairs or no spread.
fn correlation(pairs: &[(f64, f64)]) -> Option<f64> {
    if pairs.len() < 3 {
        return None;
    }
    let n = pairs.len() as f64;
    let (mx, my) = pairs
        .iter()
        .fold((0.0, 0.0), |(x, y), (a, b)| (x + a / n, y + b / n));
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for (a, b) in pairs {
        sxy += (a - mx) * (b - my);
        sxx += (a - mx) * (a - mx);
        syy += (b - my) * (b - my);
    }
    (sxx > 0.0 && syy > 0.0).then(|| sxy / (sxx * syy).sqrt())
}

/// Frames on each side whose GPU time a frame is compared with to call it a spike.
const SPIKE_NEIGHBOURS: usize = 5;
/// How far above the median of its neighbours a frame's GPU time must be to be a spike.
const SPIKE_EXCESS_MS: f64 = 1.5;
/// Spikes listed one by one.
const SPIKES_LISTED: usize = 12;
/// Width of a GPU time histogram bucket, milliseconds.
const HISTOGRAM_STEP_MS: f64 = 0.25;

/// The GPU spread and spikes, GPU time against idle time and submission, the pass split and the
/// CPU phases.
fn timing_diagnostics(samples: &[FrameSample], notes: &[FrameNote]) -> String {
    let mut out = String::new();
    let gpu: Vec<f64> = samples.iter().filter_map(|s| s.gpu_ms).collect();

    // The spread: a bimodal GPU time (the same work at two speeds) shows here.
    out.push_str(&format!(
        "gpu time histogram ({HISTOGRAM_STEP_MS} ms buckets, frames):\n"
    ));
    let mut buckets: BTreeMap<u32, usize> = BTreeMap::new();
    for ms in &gpu {
        let bucket = (ms / HISTOGRAM_STEP_MS).floor().clamp(0.0, 400.0) as u32;
        *buckets.entry(bucket).or_default() += 1;
    }
    let widest = buckets.values().copied().max().unwrap_or(1).max(1);
    for (bucket, count) in &buckets {
        let low = f64::from(*bucket) * HISTOGRAM_STEP_MS;
        let bar = "#".repeat((count * 50).div_ceil(widest));
        out.push_str(&format!(
            "  {low:>5.2}-{:<5.2} {count:>5} {bar}\n",
            low + HISTOGRAM_STEP_MS
        ));
    }

    // When the GPU work ran.
    let idle: Vec<(f64, f64)> = samples
        .iter()
        .filter_map(|s| {
            let previous = previous_sample(samples, s.index)?;
            Some((s.detail.idle_after(&previous.detail)?, s.gpu_ms?))
        })
        .collect();
    out.push_str(&format!(
        "gpu idle time before the frame (previous frame's end to this start): {}\n",
        spread(&idle.iter().map(|p| p.0).collect::<Vec<_>>())
    ));
    out.push_str("gpu time by gpu idle time before the frame:\n");
    let edges = [
        f64::NEG_INFINITY,
        0.0,
        1.0,
        2.0,
        4.0,
        6.0,
        8.0,
        12.0,
        f64::INFINITY,
    ];
    for pair in edges.windows(2) {
        let times: Vec<f64> = idle
            .iter()
            .filter(|(idle, _)| (pair[0]..pair[1]).contains(idle))
            .map(|(_, gpu)| *gpu)
            .collect();
        if times.is_empty() {
            continue;
        }
        let label = if pair[0].is_infinite() {
            "overlap (< 0)".to_owned()
        } else if pair[1].is_infinite() {
            format!("{} ms or more", pair[0])
        } else {
            format!("{} to {} ms", pair[0], pair[1])
        };
        out.push_str(&format!(
            "  idle {label:<14} gpu mean {:.2} p50 {:.2} max {:.2} ({} frames)\n",
            times.iter().sum::<f64>() / times.len() as f64,
            percentile(&times, 50),
            percentile(&times, 100),
            times.len()
        ));
    }
    let segments: Vec<(f64, f64)> = samples
        .iter()
        .filter_map(|s| {
            let note = notes.get(usize::try_from(s.index).ok()?)?;
            Some((f64::from(note.map.segments_drawn), s.gpu_ms?))
        })
        .collect();
    out.push_str(&format!(
        "correlation of the gpu time with: idle before {}, segments drawn {}\n",
        correlation(&idle).map_or_else(|| "-".to_owned(), |r| format!("{r:+.2}")),
        correlation(&segments).map_or_else(|| "-".to_owned(), |r| format!("{r:+.2}")),
    ));
    let submit: Vec<f64> = samples
        .iter()
        .filter_map(|s| s.detail.submit_to_start_ms())
        .collect();
    let plausible = !submit.is_empty() && percentile(&submit, 50).abs() < 1000.0;
    out.push_str(&format!(
        "submission to gpu start: {}{}\n",
        spread(&submit),
        if submit.is_empty() {
            ""
        } else if plausible {
            " (the clocks agree)"
        } else {
            " (the GPU and presentation clocks are not comparable on this backend: ignore)"
        }
    ));

    // The pass split (`--bench-split-passes`).
    let split: Vec<&FrameSample> = samples
        .iter()
        .filter(|s| s.detail.pass_ms(0).is_some())
        .collect();
    if !split.is_empty() {
        let series = |read: &dyn Fn(&FrameDetail) -> Option<f64>| -> Vec<f64> {
            split.iter().filter_map(|s| read(&s.detail)).collect()
        };
        out.push_str(&format!(
            "passes (split): map {}\n",
            spread(&series(&|d| d.pass_ms(0)))
        ));
        out.push_str(&format!(
            "                gap {}\n",
            spread(&series(&|d| d.gap_ms(0)))
        ));
        out.push_str(&format!(
            "                ui  {}\n",
            spread(&series(&|d| d.pass_ms(1)))
        ));
    }

    // Spikes: far above the frames around them, whatever the scenario did.
    let mut spikes: Vec<(f64, &FrameSample)> = Vec::new();
    for (at, sample) in samples.iter().enumerate() {
        let Some(ms) = sample.gpu_ms else { continue };
        let lo = at.saturating_sub(SPIKE_NEIGHBOURS);
        let hi = (at + SPIKE_NEIGHBOURS + 1).min(samples.len());
        let around: Vec<f64> = samples[lo..hi]
            .iter()
            .enumerate()
            .filter(|(i, _)| lo + i != at)
            .filter_map(|(_, s)| s.gpu_ms)
            .collect();
        if around.is_empty() {
            continue;
        }
        let excess = ms - percentile(&around, 50);
        if excess > SPIKE_EXCESS_MS {
            spikes.push((excess, sample));
        }
    }
    spikes.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.push_str(&format!(
        "gpu spikes (more than {SPIKE_EXCESS_MS} ms over the median of the {} frames around them): {}\n",
        2 * SPIKE_NEIGHBOURS,
        spikes.len()
    ));
    for (excess, sample) in spikes.iter().take(SPIKES_LISTED) {
        let note = usize::try_from(sample.index)
            .ok()
            .and_then(|i| notes.get(i))
            .copied()
            .unwrap_or_default();
        out.push_str(&format!(
            "  #{:<5} gpu {:.2} (+{excess:.2}) zoom {:.1}x lod {} {} segs | {}\n",
            sample.index,
            sample.gpu_ms.unwrap_or(0.0),
            note.zoom,
            note.map.lod_level,
            note.map.segments_drawn,
            timing_line(sample, previous_sample(samples, sample.index))
        ));
    }

    // CPU phases.
    out.push_str("cpu work by phase (mean / p99 / max ms):\n");
    for (i, name) in PHASE_NAMES.iter().enumerate() {
        let values: Vec<f64> = samples.iter().map(|s| s.detail.phases_ms[i]).collect();
        out.push_str(&phase_line(name, &values));
    }
    let rest: Vec<f64> = samples.iter().map(|s| s.detail.rest_ms(s.cpu_ms)).collect();
    out.push_str(&phase_line("rest", &rest));
    out
}

fn phase_line(name: &str, values: &[f64]) -> String {
    if values.is_empty() {
        return format!("  {name:<8} no data\n");
    }
    format!(
        "  {name:<8} {:.3} / {:.3} / {:.3}\n",
        values.iter().sum::<f64>() / values.len() as f64,
        percentile(values, 99),
        percentile(values, 100)
    )
}

/// One CSV row per measured frame: the measurement, the diagnostics and what the scenario did.
pub fn dump_csv(samples: &[FrameSample], notes: &[FrameNote]) -> String {
    let mut out = String::from(
        "index,work_ms,cpu_ms,gpu_ms,acquire_ms,period_ms,gpu_start_tick,gpu_end_tick,\
         idle_before_ms,submit_to_start_ms,map_pass_ms,pass_gap_ms,ui_pass_ms,",
    );
    for name in PHASE_NAMES {
        out.push_str(&format!("cpu_{name}_ms,"));
    }
    out.push_str(
        "cpu_rest_ms,zoom,lod,segments,draws,ui_quads,tooltip_depth,mode_change,selected,\
         palette_rows,style_writes,tick\n",
    );
    let cell = |value: Option<f64>| value.map_or_else(String::new, |v| format!("{v:.4}"));
    for sample in samples {
        let detail = &sample.detail;
        let previous = previous_sample(samples, sample.index);
        let note = usize::try_from(sample.index)
            .ok()
            .and_then(|i| notes.get(i))
            .copied()
            .unwrap_or_default();
        let (start, end) = detail
            .gpu_ticks
            .map_or((String::new(), String::new()), |(a, b)| {
                (a.to_string(), b.to_string())
            });
        out.push_str(&format!(
            "{},{},{:.4},{},{:.4},{:.4},{start},{end},{},{},{},{},{},",
            sample.index,
            cell(sample.work_ms()),
            sample.cpu_ms,
            cell(sample.gpu_ms),
            sample.acquire_ms,
            sample.period_ms,
            cell(previous.and_then(|p| detail.idle_after(&p.detail))),
            cell(detail.submit_to_start_ms()),
            cell(detail.pass_ms(0)),
            cell(detail.gap_ms(0)),
            cell(detail.pass_ms(1)),
        ));
        for ms in detail.phases_ms {
            out.push_str(&format!("{ms:.4},"));
        }
        out.push_str(&format!(
            "{:.4},{:.3},{},{},{},{},{},{},{},{},{},{}\n",
            detail.rest_ms(sample.cpu_ms),
            note.zoom,
            note.map.lod_level,
            note.map.segments_drawn,
            note.map.draw_calls,
            note.ui_quads,
            note.tooltip_depth,
            note.mode_change,
            u8::from(note.selected),
            note.map.palette_rows,
            note.map.style_writes,
            note.tick,
        ));
    }
    out
}

fn write_dump(path: &Path, text: &str) {
    match std::fs::write(path, text) {
        Ok(()) => eprintln!("sandbox bench: wrote {}", path.display()),
        Err(error) => eprintln!(
            "sandbox bench: could not write {}: {error} (the verdict stands)",
            path.display()
        ),
    }
}

/// The text of a finished run, ending with the result line.
pub fn render(
    samples: &[FrameSample],
    verdict: &Verdict,
    surface: Option<&SurfaceSpan>,
    adapter: &str,
    stamps: Option<&StampTally>,
    diagnostics: &str,
) -> String {
    let series = |read: fn(&FrameSample) -> Option<f64>| -> String {
        let values: Vec<f64> = samples.iter().filter_map(read).collect();
        format!(
            "p50 {:.3} / p99 {:.3} / max {:.3} ms",
            percentile(&values, 50),
            percentile(&values, 99),
            percentile(&values, 100)
        )
    };
    let gpu_values: Vec<f64> = samples.iter().filter_map(|sample| sample.gpu_ms).collect();
    let worst = samples
        .iter()
        .filter_map(FrameSample::work_ms)
        .fold(0.0_f64, f64::max);
    let mut out = String::new();
    out.push_str("== sandbox bench (ADR-023) ==\n");
    out.push_str(&format!("adapter: {adapter}\n"));
    match surface {
        Some(span) => {
            out.push_str(&format!(
                "window: drew {} (wanted {}x{} px at scale 1.00); {}\n",
                span.drawn(),
                SURFACE_SIZE.0,
                SURFACE_SIZE.1,
                span.shown()
            ));
        }
        None => out.push_str("window: no frame was measured\n"),
    }
    out.push_str(&format!(
        "frames measured: {} (warm-up of {WARMUP_FRAMES} not counted), {} with a GPU time\n",
        samples.len(),
        gpu_values.len()
    ));
    if let Some(stamps) = stamps {
        out.push_str(&format!(
            "timestamps: {} usable, {} rejected, {} frame(s) without a slot, {} map failure(s)\n",
            stamps.ok(),
            stamps.rejected(),
            stamps.no_slot,
            stamps.map_failed
        ));
    }
    out.push_str(&format!(
        "work time (gate): {}\n",
        series(FrameSample::work_ms)
    ));
    out.push_str(&format!(
        "  cpu work:      {}\n",
        series(|s| Some(s.cpu_ms))
    ));
    out.push_str(&format!(
        "  gpu:           p50 {:.3} / p99 {:.3} / max {:.3} ms\n",
        percentile(&gpu_values, 50),
        percentile(&gpu_values, 99),
        percentile(&gpu_values, 100)
    ));
    out.push_str(&format!(
        "  acquire (info): {}\n",
        series(|s| Some(s.acquire_ms))
    ));
    out.push_str(&format!(
        "  period (info):  {}\n",
        series(|s| Some(s.period_ms))
    ));
    out.push_str(diagnostics);
    if let Verdict::Invalid(why) = verdict {
        out.push_str(&format!("invalid: {why}\n"));
    }
    out.push_str(&format!(
        "RESULT: {} worst_work_ms={worst:.3} gate_ms={GATE_MS}\n",
        verdict.word()
    ));
    out
}

/// The entry point of `--bench`.
pub fn main(options: &ClientOptions) -> ExitCode {
    debug_assert_eq!(options.mode, ClientMode::Bench);
    let game = match new_game(options) {
        Ok(game) => game,
        Err(message) => {
            eprintln!("sandbox bench: {message}");
            return ExitCode::from(1);
        }
    };
    let panels = match new_panels(options) {
        Ok(panels) => panels,
        Err(message) => {
            eprintln!("sandbox bench: {message}");
            return ExitCode::from(1);
        }
    };
    let frames = options.frames.unwrap_or(DEFAULT_FRAMES);
    let client = SandboxClient::new(
        Arc::clone(&game.db),
        CommandPort::new(),
        std::env::temp_dir().join(format!("sandbox-bench-{}.prvs", std::process::id())),
        panels,
        Some(Script::Bench(Box::new(BenchScript::new(
            frames,
            options.bench,
        )))),
    );
    // The developer tools stay off: the measurement is of the game.
    let mut config = app_config("sandbox bench", LOGICAL_SIZE);
    // No title bar: it would take part of the display the 1920x1080 window needs.
    config.window.decorations = false;
    config.window.resizable = false;
    config.window.vsync = !options.bench.no_vsync;
    config.surface_size = (!options.bench.native_scale).then_some(SURFACE_SIZE);
    let app = App::new(config, game.map, game.sim, client);
    let outcome = match app.run() {
        Ok(outcome) => outcome,
        Err(error) => {
            eprintln!("sandbox bench: {error}");
            return ExitCode::from(1);
        }
    };
    let Some(Script::Bench(mut script)) = outcome.module.into_script() else {
        eprintln!("sandbox bench: the script was lost");
        return ExitCode::from(1);
    };
    let samples = script.samples(&outcome.gpu_tail);
    let gpu_timed = outcome.stamps.is_some();
    let surface = script.surface();
    let switches = script.switches();
    let problem = run_problem(options, surface.as_ref(), script.notes());
    let verdict = verdict(&samples, gpu_timed, problem.as_deref(), GATE_MS);
    let diagnostics = diagnostics(&samples, script.notes(), script.lod_levels(), switches);
    if let Some(path) = &options.bench_dump {
        write_dump(path, &dump_csv(&samples, script.notes()));
    }
    let adapter = outcome.adapter.as_ref().map_or_else(
        || "unknown".to_owned(),
        |a| format!("{} ({:?})", a.name, a.backend),
    );
    print!(
        "{}",
        render(
            &samples,
            &verdict,
            surface.as_ref(),
            &adapter,
            outcome.stamps.as_ref(),
            &diagnostics
        )
    );
    match verdict {
        Verdict::Pass => ExitCode::SUCCESS,
        Verdict::Fail => ExitCode::from(1),
        Verdict::Invalid(_) => ExitCode::from(2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(cpu_ms: f64, gpu_ms: Option<f64>) -> FrameSample {
        FrameSample {
            index: 0,
            cpu_ms,
            gpu_ms,
            acquire_ms: 10.0,
            period_ms: 16.6,
            detail: FrameDetail::default(),
        }
    }

    fn run_of(count: usize, cpu_ms: f64, gpu_ms: Option<f64>) -> Vec<FrameSample> {
        (0..count).map(|_| sample(cpu_ms, gpu_ms)).collect()
    }

    #[test]
    fn a_run_within_the_gate_passes() {
        let samples = run_of(200, 2.0, Some(3.0));
        assert_eq!(verdict(&samples, true, None, GATE_MS), Verdict::Pass);
    }

    #[test]
    fn one_frame_over_the_gate_fails_the_run() {
        let mut samples = run_of(200, 2.0, Some(3.0));
        samples[57] = sample(5.0, Some(3.5));
        assert_eq!(verdict(&samples, true, None, GATE_MS), Verdict::Fail);
    }

    #[test]
    fn the_wait_for_a_drawable_does_not_count() {
        // A 16.6 ms period of which 10 ms was `acquire`: the work is what is left.
        let samples = run_of(200, 2.0, Some(1.0));
        assert!(samples.iter().all(|s| s.period_ms > GATE_MS));
        assert_eq!(verdict(&samples, true, None, GATE_MS), Verdict::Pass);
    }

    #[test]
    fn an_unmeasured_gpu_is_invalid_not_a_pass() {
        let samples = run_of(200, 1.0, None);
        assert!(matches!(
            verdict(&samples, true, None, GATE_MS),
            Verdict::Invalid(_)
        ));
        assert!(matches!(
            verdict(&run_of(200, 1.0, Some(1.0)), false, None, GATE_MS),
            Verdict::Invalid(_)
        ));
    }

    #[test]
    fn one_frame_without_a_gpu_time_makes_the_run_invalid() {
        // Even when every measured frame is far under the gate: the unmeasured one may be the
        // worst of the run (here 6.5 ms of CPU and an unknown GPU time), and a PASS would count
        // it as zero.
        let mut samples = run_of(1500, 1.0, Some(1.0));
        samples[700] = sample(6.5, None);
        let result = verdict(&samples, true, None, GATE_MS);
        assert!(
            matches!(&result, Verdict::Invalid(why) if why.contains("1 of 1500")),
            "{result:?}"
        );
        assert_eq!(samples[700].work_ms(), None);
    }

    /// Frames drawn into `size` at `scale`, in a 1920x1080 point window of a Retina display.
    fn span(size: (u32, u32), scale: f32) -> SurfaceSpan {
        let window = WindowFacts {
            size: (3840, 2160),
            scale_factor: 2.0,
        };
        SurfaceSpan::new(size, scale, Some(window))
    }

    #[test]
    fn only_1920_by_1080_pixels_at_scale_1_can_pass() {
        let exact = span(SURFACE_SIZE, 1.0);
        assert_eq!(exact.problem(), None);
        let samples = run_of(200, 1.0, Some(1.0));
        assert_eq!(verdict(&samples, true, None, GATE_MS), Verdict::Pass);
        // The display's own resolution, a smaller surface, and the right size at another scale.
        for other in [
            span((3840, 2160), 2.0),
            span((1512, 982), 1.0),
            span(SURFACE_SIZE, 2.0),
        ] {
            let why = other.problem().expect("a problem");
            assert!(why.contains("not 1920x1080 px at scale 1.00"), "{why}");
            assert!(matches!(
                verdict(&samples, true, Some(&why), GATE_MS),
                Verdict::Invalid(_)
            ));
        }
        // A surface that was right and then changed for one frame.
        let mut changed = exact;
        changed.add((1920, 1200), 1.0, None);
        let why = changed.problem().expect("a problem");
        assert!(why.contains("1920x1080 to 1920x1200"), "{why}");
    }

    #[test]
    fn a_window_or_display_that_changes_during_the_run_is_in_the_report() {
        let mut moved = span(SURFACE_SIZE, 1.0);
        let steady = moved.shown();
        assert_eq!(steady, "display scale 2.00, window 3840x2160 px");
        moved.add(SURFACE_SIZE, 1.0, moved.window.map(|(first, _)| first));
        assert_eq!(moved.shown(), steady);
        moved.add(
            SURFACE_SIZE,
            1.0,
            Some(WindowFacts {
                size: (1920, 1080),
                scale_factor: 1.0,
            }),
        );
        assert_eq!(
            moved.shown(),
            "display scale 1.00 to 2.00, window 1920x1080 to 3840x2160 px (changed during the run)"
        );
        // The pixels drawn are the same, so the run can still be judged.
        assert_eq!(moved.problem(), None);
    }

    /// Notes of a run in which the whole scenario played out.
    fn played() -> Vec<FrameNote> {
        let note = FrameNote {
            table_shown: true,
            tooltip_depth: 2,
            ..FrameNote::default()
        };
        vec![note; usize::try_from(WARMUP_FRAMES).expect("small") + 200]
    }

    #[test]
    fn only_the_shipped_game_with_its_whole_scenario_can_be_judged() {
        let surface = span(SURFACE_SIZE, 1.0);
        let shipped = ClientOptions::default();
        assert_eq!(run_problem(&shipped, Some(&surface), &played()), None);
        for options in [
            ClientOptions {
                ui_layers: vec!["mods/bare".into()],
                ..ClientOptions::default()
            },
            ClientOptions {
                content: vec!["mods/bare".into()],
                ..ClientOptions::default()
            },
        ] {
            let why = run_problem(&options, Some(&surface), &played()).expect("a layer");
            assert!(why.contains("mods/bare"), "{why}");
        }
        // The table gone for one measured frame, and a tooltip that never got to its second level.
        let mut notes = played();
        notes[150].table_shown = false;
        let why = run_problem(&shipped, Some(&surface), &notes).expect("no table");
        assert!(why.contains("country table"), "{why}");
        let mut notes = played();
        for note in &mut notes {
            note.tooltip_depth = 1;
        }
        let why = run_problem(&shipped, Some(&surface), &notes).expect("no nested tooltip");
        assert!(why.contains("nested tooltip"), "{why}");
        // What happens during the warm-up is not judged.
        let mut notes = played();
        notes[0].table_shown = false;
        assert_eq!(run_problem(&shipped, Some(&surface), &notes), None);
        assert!(run_problem(&shipped, None, &[]).is_some());
    }

    #[test]
    fn too_few_frames_cannot_judge() {
        assert!(matches!(
            verdict(&run_of(10, 1.0, Some(1.0)), true, None, GATE_MS),
            Verdict::Invalid(_)
        ));
    }

    #[test]
    fn percentiles_pick_ranked_values() {
        let values: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(percentile(&values, 50), 50.0);
        assert_eq!(percentile(&values, 99), 99.0);
        assert_eq!(percentile(&values, 100), 100.0);
        assert_eq!(percentile(&[], 50), 0.0);
    }

    fn cpu_record(cpu_ms: f64) -> CpuRecord {
        CpuRecord {
            cpu_ms,
            acquire_ms: 0.0,
            period_ms: 0.0,
            phases_ms: [0.0; PHASES],
            submitted_ns: None,
        }
    }

    /// A GPU time of `ms` that starts at `start_ms` on a nanosecond clock.
    fn gpu_time(tag: u64, start_ms: f64, ms: f64) -> GpuFrameTime {
        let start = (start_ms * 1.0e6) as u64;
        let end = start + (ms * 1.0e6) as u64;
        GpuFrameTime {
            tag,
            ms,
            ticks: (start, end),
            period_ns: 1.0,
            passes: [None; MAX_TIMED_PASSES],
        }
    }

    #[test]
    fn the_warm_up_is_not_measured() {
        let mut script = BenchScript::new(10, BenchSwitches::default());
        for index in 0..(WARMUP_FRAMES + 10) {
            script.cpu.insert(index, cpu_record(1.0));
            script
                .gpu
                .insert(index, gpu_time(index, index as f64 * 8.0, 1.0));
        }
        let samples = script.samples(&[]);
        assert_eq!(samples.len(), 10);
        assert!(samples.iter().all(|s| s.gpu_ms == Some(1.0)));
    }

    #[test]
    fn a_sample_carries_when_its_gpu_work_ran_and_where_its_cpu_work_went() {
        let mut script = BenchScript::new(3, BenchSwitches::default());
        for index in 0..(WARMUP_FRAMES + 3) {
            let mut record = cpu_record(2.0);
            record.phases_ms = [0.5, 0.25, 0.1, 0.4, 0.0, 0.3, 0.2];
            // Submitted at 8 ms steps; the GPU starts 0.5 ms later and works 1 ms.
            record.submitted_ns = Some(index as u128 * 8_000_000);
            script.cpu.insert(index, record);
            let mut gpu = gpu_time(index, index as f64 * 8.0 + 0.5, 1.0);
            if index == WARMUP_FRAMES + 2 {
                gpu.passes[0] = Some((gpu.ticks.0, gpu.ticks.0 + 600_000));
                gpu.passes[1] = Some((gpu.ticks.0 + 700_000, gpu.ticks.1));
            }
            script.gpu.insert(index, gpu);
        }
        let samples = script.samples(&[]);
        let (first, last) = (&samples[1], &samples[2]);
        assert!((last.detail.idle_after(&first.detail).unwrap() - 7.0).abs() < 1e-9);
        assert!((last.detail.submit_to_start_ms().unwrap() - 0.5).abs() < 1e-9);
        assert!((last.detail.pass_ms(0).unwrap() - 0.6).abs() < 1e-9);
        assert!((last.detail.gap_ms(0).unwrap() - 0.1).abs() < 1e-9);
        assert!((last.detail.pass_ms(1).unwrap() - 0.3).abs() < 1e-9);
        assert!((last.detail.rest_ms(last.cpu_ms) - 0.25).abs() < 1e-9);
        assert_eq!(first.detail.pass_ms(0), None);
    }

    #[test]
    fn the_timing_diagnostics_show_the_spread_the_spikes_and_the_phases() {
        // Alternating fast and slow frames of the same work, one spike at frame 60.
        let mut samples = Vec::new();
        let mut notes = Vec::new();
        for index in 0..120u64 {
            notes.push(FrameNote::default());
            let ms = if index == 60 {
                4.5
            } else if index % 2 == 0 {
                0.4
            } else {
                1.8
            };
            let gpu = gpu_time(index, 1.0 + index as f64 * 8.0, ms);
            samples.push(FrameSample {
                index,
                cpu_ms: 1.5,
                gpu_ms: Some(ms),
                acquire_ms: 6.0,
                period_ms: 8.0,
                detail: FrameDetail {
                    gpu_ticks: Some(gpu.ticks),
                    period_ns: 1.0,
                    submitted_ns: Some(u128::from(gpu.ticks.0) - 200_000),
                    phases_ms: [0.5, 0.2, 0.1, 0.3, 0.0, 0.2, 0.1],
                    ..FrameDetail::default()
                },
            });
        }
        let text = timing_diagnostics(&samples, &notes);
        assert!(text.contains("  0.25-0.50     59 "), "{text}");
        assert!(text.contains("  1.75-2.00     60 "), "{text}");
        assert!(text.contains("gpu spikes (more than 1.5 ms"), "{text}");
        assert!(text.contains("): 1\n"), "{text}");
        assert!(text.contains("  #60    gpu 4.50"), "{text}");
        assert!(
            text.contains("submission to gpu start: min 0.200"),
            "{text}"
        );
        assert!(text.contains("(the clocks agree)"), "{text}");
        assert!(text.contains("  update   0.500 / 0.500 / 0.500"), "{text}");
        assert!(text.contains("  rest     0.100 /"), "{text}");
        assert!(!text.contains("passes (split)"), "{text}");
    }

    #[test]
    fn the_dump_has_a_header_and_one_row_per_frame() {
        let (samples, notes) = scenario();
        let csv = dump_csv(&samples, &notes);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), samples.len() + 1);
        let columns = lines[0].split(',').count();
        assert!(lines[0].starts_with("index,work_ms,cpu_ms,gpu_ms,"));
        assert!(lines.iter().all(|line| line.split(',').count() == columns));
        assert!(
            lines[1].starts_with("3,2.5000,1.0000,1.5000,"),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn any_switch_makes_a_diagnostic_run() {
        assert!(!BenchSwitches::default().is_ablation());
        let filler = BenchSwitches {
            gpu_filler: 4,
            no_vsync: true,
            ..BenchSwitches::default()
        };
        assert!(filler.is_ablation());
        assert_eq!(
            filler.describe(),
            "4 untimed GPU filler pass(es) after each frame, no vsync"
        );
    }

    #[test]
    fn the_report_ends_with_a_result_line() {
        let samples = run_of(200, 2.0, Some(3.0));
        let surface = span(SURFACE_SIZE, 1.0);
        let text = render(
            &samples,
            &Verdict::Pass,
            Some(&surface),
            "test",
            None,
            "-- d --\n",
        );
        let last = text.lines().last().expect("a line");
        assert!(
            last.starts_with("RESULT: PASS worst_work_ms=5.000"),
            "{last}"
        );
        assert!(
            text.contains(
                "window: drew 1920x1080 px at scale 1.00 (wanted 1920x1080 px at scale 1.00); \
                 display scale 2.00, window 3840x2160 px"
            ),
            "{text}"
        );
        // The diagnostics come before the result line.
        let at = |needle: &str| text.find(needle).expect(needle);
        assert!(at("-- d --") < at("RESULT:"));
    }

    /// 400 measured frames after a warm-up of 3: frame 50 is slow after a map mode switch, frame
    /// 210 is slow with a tooltip open.
    fn scenario() -> (Vec<FrameSample>, Vec<FrameNote>) {
        let mut samples = Vec::new();
        let mut notes = Vec::new();
        for index in 0..403u64 {
            let mut note = FrameNote {
                zoom: 1.0 + (index % 12) as f32,
                tick: index,
                ..FrameNote::default()
            };
            note.map.segments_drawn = 1000 + (index % 4) as u32 * 1000;
            let mut gpu = 1.5;
            if index == 50 {
                note.mode_change = 2;
                note.map.palette_writes = 1;
                note.map.palette_rows = 256;
                gpu = 7.0;
            }
            if index == 210 {
                note.tooltip_depth = 2;
                gpu = 6.0;
            }
            notes.push(note);
            if index >= 3 {
                samples.push(FrameSample {
                    index,
                    cpu_ms: 1.0,
                    gpu_ms: Some(gpu),
                    acquire_ms: 0.0,
                    period_ms: 16.6,
                    detail: FrameDetail::default(),
                });
            }
        }
        (samples, notes)
    }

    #[test]
    fn the_diagnostics_list_the_worst_frames_with_what_the_scenario_did() {
        let (samples, notes) = scenario();
        let text = diagnostics(
            &samples,
            &notes,
            &[(0.0, 100), (0.5, 40)],
            BenchSwitches::default(),
        );
        let worst: Vec<&str> = text
            .lines()
            .skip_while(|line| !line.starts_with("worst"))
            .skip(1)
            .filter(|line| line.starts_with("  #"))
            .take(WORST_FRAMES)
            .collect();
        assert_eq!(worst.len(), WORST_FRAMES);
        // The slowest first, with the map mode switch and the palette upload spelled out.
        assert!(worst[0].contains("#50"), "{}", worst[0]);
        assert!(
            worst[0].contains("work 8.00 = cpu 1.00 + gpu 7.00"),
            "{}",
            worst[0]
        );
        assert!(worst[0].contains("mode ->development"), "{}", worst[0]);
        assert!(
            worst[0].contains("palette 1w/256r (~256 KiB)"),
            "{}",
            worst[0]
        );
        assert!(
            worst[1].contains("#210") && worst[1].contains("tip 2"),
            "{}",
            worst[1]
        );
    }

    #[test]
    fn the_diagnostics_summarise_the_gpu_time_per_window_and_per_kind_of_frame() {
        let (samples, notes) = scenario();
        let text = diagnostics(
            &samples,
            &notes,
            &[(0.0, 100), (0.5, 40)],
            BenchSwitches::default(),
        );
        // 400 measured frames from #3: windows of 150 frames, the first holds #50.
        let windows: Vec<&str> = text
            .lines()
            .filter(|l| l.trim_start().starts_with("frames "))
            .collect();
        assert_eq!(windows.len(), 3, "{text}");
        assert!(windows[0].contains("max 7.00"), "{}", windows[0]);
        assert!(windows[1].contains("max 6.00"), "{}", windows[1]);
        assert!(windows[2].contains("max 1.50"), "{}", windows[2]);
        let kind = |label: &str| {
            text.lines()
                .find(|line| line.contains(label))
                .unwrap_or_else(|| panic!("{label} in {text}"))
        };
        assert!(
            kind("map mode switched").contains("1 frames")
                && kind("map mode switched").contains("gpu mean 7.00")
        );
        assert!(kind("a tooltip is open").contains("gpu mean 6.00"));
        assert!(kind("palette uploaded").contains("max 7.00"));
        assert!(kind("border segments drawn 0 to").contains("frames"));
        assert!(kind("border segments drawn 3000 or more").contains("frames"));
    }

    #[test]
    fn the_diagnostics_say_when_a_run_was_an_ablation_or_recorded_nothing() {
        let (samples, notes) = scenario();
        let split = BenchSwitches {
            split_passes: true,
            ..BenchSwitches::default()
        };
        let text = diagnostics(&samples, &notes, &[], split);
        assert!(
            text.contains("ablation: map and UI in two timed passes"),
            "{text}"
        );
        assert!(
            diagnostics(&[], &[], &[], BenchSwitches::default()).contains("nothing was recorded")
        );
    }

    #[test]
    fn recording_a_frame_does_not_grow_the_reserved_buffer() {
        let script = BenchScript::new(300, BenchSwitches::default());
        assert!(script.notes().is_empty());
        assert!(script.notes.capacity() >= 300 + WARMUP_FRAMES as usize);
    }
}
