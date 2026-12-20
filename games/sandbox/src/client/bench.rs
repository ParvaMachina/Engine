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
//! left out, it may be the worst), or the window was not 1920x1080 logical points for every
//! measured frame. The window is opened without decorations so that the title bar does not take
//! part of the screen, but it cannot be larger than the display lets it be.
//!
//! The run needs a display, so it is the user's to run on the M4 Pro; the container only tests
//! the verdict arithmetic.

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::sync::Arc;

use parva_app::{App, FrameCx, FrameTimes};
use parva_gfx::{GpuFrameTime, StampTally};
use parva_platform::InputEvent;

use super::commands::CommandPort;
use super::{ClientMode, ClientOptions, SandboxClient, Script, app_config, level_speed, new_game};

/// The worst work time that passes, in milliseconds (ADR-023).
pub const GATE_MS: f64 = 8.0;
/// Frames measured when `--frames` is not given.
pub const DEFAULT_FRAMES: u64 = 1500;
/// Frames drawn and not measured first: shaders compile, atlases fill, caches warm up.
pub const WARMUP_FRAMES: u64 = 120;
/// The window of the measurement, in logical pixels (ADR-023).
pub const LOGICAL_SIZE: (f64, f64) = (1920.0, 1080.0);
/// How far the measured window may be from [`LOGICAL_SIZE`], in logical points per side.
pub const SIZE_TOLERANCE: f64 = 1.5;

/// What was measured for one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameSample {
    /// CPU work of the frame without `acquire`, milliseconds.
    pub cpu_ms: f64,
    /// GPU time of the frame, milliseconds, when it was measured.
    pub gpu_ms: Option<f64>,
    /// Wait for the drawable, milliseconds (information).
    pub acquire_ms: f64,
    /// Period since the previous frame, milliseconds (information).
    pub period_ms: f64,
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

/// The size of the window over the measured frames.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowSpan {
    /// Physical size of the first measured frame.
    pub physical: (u32, u32),
    /// Display scale of the first measured frame.
    pub scale: f32,
    /// Smallest logical size seen over the measured frames.
    pub min: (f64, f64),
    /// Largest logical size seen over the measured frames.
    pub max: (f64, f64),
}

impl WindowSpan {
    /// Why this window is not the one ADR-023 measures in, if it is not: 1920x1080 logical
    /// points ([`SIZE_TOLERANCE`]) and the same for every measured frame.
    pub fn problem(&self) -> Option<String> {
        let off = |value: f64, wanted: f64| (value - wanted).abs() > SIZE_TOLERANCE;
        if off(self.min.0, LOGICAL_SIZE.0)
            || off(self.max.0, LOGICAL_SIZE.0)
            || off(self.min.1, LOGICAL_SIZE.1)
            || off(self.max.1, LOGICAL_SIZE.1)
        {
            Some(format!(
                "the window was {:.0}x{:.0} to {:.0}x{:.0} logical points, not {:.0}x{:.0} \
                 (the display may be too small for it, or the window changed size)",
                self.min.0, self.min.1, self.max.0, self.max.1, LOGICAL_SIZE.0, LOGICAL_SIZE.1
            ))
        } else {
            None
        }
    }
}

/// Judges a run: `samples` are the measured frames, `gpu_timed` whether the device can time
/// them, `window_problem` why the window was not the measured one (see
/// [`WindowSpan::problem`]).
pub fn verdict(
    samples: &[FrameSample],
    gpu_timed: bool,
    window_problem: Option<&str>,
    gate_ms: f64,
) -> Verdict {
    if !gpu_timed {
        return Verdict::Invalid("the device has no GPU timestamp support".to_owned());
    }
    if let Some(problem) = window_problem {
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
    cpu: BTreeMap<u64, (f64, f64, f64)>,
    gpu: BTreeMap<u64, f64>,
    window: Option<WindowSpan>,
}

impl BenchScript {
    /// A script that measures `frames` frames after the warm-up.
    pub fn new(frames: u64) -> BenchScript {
        BenchScript {
            total: frames + WARMUP_FRAMES,
            warmup: WARMUP_FRAMES,
            land: Vec::new(),
            cpu: BTreeMap::new(),
            gpu: BTreeMap::new(),
            window: None,
        }
    }

    /// Drives the scene for the frame about to be drawn.
    pub fn step(&mut self, client: &mut SandboxClient, cx: &mut FrameCx<'_>) {
        let frame = cx.frame;
        let viewport = cx.camera_viewport();
        if frame == 0 {
            self.land = cx
                .map
                .map()
                .graph()
                .provinces()
                .iter()
                .filter(|province| province.kind == parva_map::ProvinceKind::Land)
                .map(|province| province.id)
                .collect();
            // Snapshots keep arriving and the map keeps repainting while the frames are timed.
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
        }
        if frame.is_multiple_of(90) && !self.land.is_empty() {
            let index = usize::try_from(frame / 90 * 7919).unwrap_or(0) % self.land.len();
            client.select(cx, Some(self.land[index]));
        }

        // The pointer opens the nested tooltips and leaves again.
        let efficiency = client
            .panels
            .as_ref()
            .and_then(|panels| panels.province.landmarks().efficiency);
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
        if let Some(panels) = &client.panels {
            cx.ui
                .scroll_table_to(panels.table, (frame as f32 * 4.0) % 1500.0);
            if frame.is_multiple_of(200) {
                let column = usize::try_from(frame / 200 % 5).unwrap_or(0);
                cx.ui.set_table_sort(
                    panels.table,
                    Some((column, (frame / 200).is_multiple_of(2))),
                );
            }
        }
    }

    /// Records what a frame took and ends the run after the last one.
    pub fn frame_done(&mut self, cx: &mut FrameCx<'_>, times: &FrameTimes) {
        for arrived in &times.gpu_arrived {
            self.gpu.insert(arrived.tag, arrived.ms);
        }
        self.cpu.insert(
            times.index,
            (
                times.cpu_work.as_secs_f64() * 1000.0,
                times.acquire.as_secs_f64() * 1000.0,
                times.period.as_secs_f64() * 1000.0,
            ),
        );
        if times.index >= self.warmup {
            let scale = f64::from(cx.scale);
            let logical = (
                f64::from(cx.viewport.0) / scale,
                f64::from(cx.viewport.1) / scale,
            );
            let span = self.window.get_or_insert(WindowSpan {
                physical: cx.viewport,
                scale: cx.scale,
                min: logical,
                max: logical,
            });
            span.min = (span.min.0.min(logical.0), span.min.1.min(logical.1));
            span.max = (span.max.0.max(logical.0), span.max.1.max(logical.1));
        }
        if times.index + 1 >= self.total {
            cx.request_exit();
        }
    }

    /// The measured frames, once the GPU times that were still in flight were added.
    pub fn samples(&mut self, tail: &[GpuFrameTime]) -> Vec<FrameSample> {
        for arrived in tail {
            self.gpu.insert(arrived.tag, arrived.ms);
        }
        self.cpu
            .range(self.warmup..)
            .map(|(index, &(cpu_ms, acquire_ms, period_ms))| FrameSample {
                cpu_ms,
                gpu_ms: self.gpu.get(index).copied(),
                acquire_ms,
                period_ms,
            })
            .collect()
    }

    /// The window the measured frames were drawn in; `None` when no frame was measured.
    pub fn window(&self) -> Option<WindowSpan> {
        self.window
    }
}

/// The text of a finished run, ending with the result line.
pub fn render(
    samples: &[FrameSample],
    verdict: &Verdict,
    window: Option<&WindowSpan>,
    adapter: &str,
    stamps: Option<&StampTally>,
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
    match window {
        Some(span) => out.push_str(&format!(
            "window: {}x{} physical, scale {:.2}, logical {:.0}x{:.0} to {:.0}x{:.0} (wanted {:.0}x{:.0})\n",
            span.physical.0,
            span.physical.1,
            span.scale,
            span.min.0,
            span.min.1,
            span.max.0,
            span.max.1,
            LOGICAL_SIZE.0,
            LOGICAL_SIZE.1
        )),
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
    let frames = options.frames.unwrap_or(DEFAULT_FRAMES);
    let client = SandboxClient::new(
        Arc::clone(&game.db),
        CommandPort::new(),
        std::env::temp_dir().join(format!("sandbox-bench-{}.prvs", std::process::id())),
        Some(Script::Bench(BenchScript::new(frames))),
    );
    // The developer tools stay off: the measurement is of the game.
    let mut config = app_config("sandbox bench", LOGICAL_SIZE);
    // No title bar: it would take part of the display the 1920x1080 window needs.
    config.window.decorations = false;
    config.window.resizable = false;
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
    let window = script.window();
    let problem = match &window {
        Some(span) => span.problem(),
        None => Some("no frame was measured".to_owned()),
    };
    let verdict = verdict(&samples, gpu_timed, problem.as_deref(), GATE_MS);
    let adapter = outcome.adapter.as_ref().map_or_else(
        || "unknown".to_owned(),
        |a| format!("{} ({:?})", a.name, a.backend),
    );
    print!(
        "{}",
        render(
            &samples,
            &verdict,
            window.as_ref(),
            &adapter,
            outcome.stamps.as_ref()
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
            cpu_ms,
            gpu_ms,
            acquire_ms: 10.0,
            period_ms: 16.6,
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

    fn span(min: (f64, f64), max: (f64, f64)) -> WindowSpan {
        WindowSpan {
            physical: (3840, 2160),
            scale: 2.0,
            min,
            max,
        }
    }

    #[test]
    fn a_window_that_is_not_1920_by_1080_logical_is_invalid() {
        let exact = span((1920.0, 1080.0), (1920.0, 1080.0));
        assert_eq!(exact.problem(), None);
        // Within the tolerance of a rounded physical size.
        assert_eq!(span((1919.5, 1079.5), (1920.5, 1080.5)).problem(), None);
        // A window the display cut down to a MacBook's 1512x982.
        let small = span((1512.0, 982.0), (1512.0, 982.0));
        let why = small.problem().expect("a problem");
        assert!(why.contains("1512x982"), "{why}");
        // A window that was the right size and then changed.
        assert!(span((1920.0, 1080.0), (1920.0, 1200.0)).problem().is_some());
        let samples = run_of(200, 1.0, Some(1.0));
        assert!(matches!(
            verdict(&samples, true, small.problem().as_deref(), GATE_MS),
            Verdict::Invalid(_)
        ));
        assert_eq!(verdict(&samples, true, None, GATE_MS), Verdict::Pass);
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

    #[test]
    fn the_warm_up_is_not_measured() {
        let mut script = BenchScript::new(10);
        for index in 0..(WARMUP_FRAMES + 10) {
            script.cpu.insert(index, (1.0, 0.0, 0.0));
            script.gpu.insert(index, 1.0);
        }
        let samples = script.samples(&[]);
        assert_eq!(samples.len(), 10);
        assert!(samples.iter().all(|s| s.gpu_ms == Some(1.0)));
    }

    #[test]
    fn the_report_ends_with_a_result_line() {
        let samples = run_of(200, 2.0, Some(3.0));
        let window = span((1920.0, 1080.0), (1920.0, 1080.0));
        let text = render(&samples, &Verdict::Pass, Some(&window), "test", None);
        let last = text.lines().last().expect("a line");
        assert!(
            last.starts_with("RESULT: PASS worst_work_ms=5.000"),
            "{last}"
        );
        assert!(text.contains("logical 1920x1080 to 1920x1080"), "{text}");
    }
}
