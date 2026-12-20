//! Benchmark script and statistics for `--bench`.
//!
//! The script is a pure function of time: a scripted camera tour (zoom in and
//! out, pan across the wrap seam), 50 ownership changes every second and a map
//! mode switch every two seconds. The runner records one sample per frame and
//! tags it with the events that happened in that frame, so a slow frame can be
//! traced to its cause.
//!
//! The pass criterion is the *work time* of a frame (ADR-023 note): the CPU work of
//! the frame without the `acquire` wait, plus the GPU time of the frame measured
//! with timestamp queries, worst frame <= budget. The frame period (which contains the
//! swap-chain wait) is information only.

use std::fmt::Write as _;

/// Frames rendered (and not measured) before the script starts.
pub const WARMUP_FRAMES: usize = 120;
/// Default script length in seconds.
pub const DEFAULT_DURATION_S: f64 = 24.0;
/// Provinces that change owner each second.
pub const OWNER_CHANGES_PER_SECOND: usize = 50;
/// Logical window size the pass criterion is defined for (ADR-023 proxy threshold).
pub const EXPECTED_LOGICAL: (f64, f64) = (1920.0, 1080.0);

/// Logical size of a surface given in physical pixels.
pub fn logical_size(physical: (u32, u32), scale_factor: f64) -> (f64, f64) {
    (
        f64::from(physical.0) / scale_factor,
        f64::from(physical.1) / scale_factor,
    )
}

/// Whether a logical size is the 1920x1080 the criterion needs (rounding tolerance of 1.5 px).
pub fn is_expected_logical(logical: (f64, f64)) -> bool {
    (logical.0 - EXPECTED_LOGICAL.0).abs() <= 1.5 && (logical.1 - EXPECTED_LOGICAL.1).abs() <= 1.5
}

/// Time the window size must stay unchanged before measuring starts, seconds.
pub const SETTLE_S: f64 = 1.0;
/// Default worst-frame budget in milliseconds (proxy threshold, ADR-023; 8 ms since the 2026-12-20 decision).
pub const DEFAULT_BUDGET_MS: f64 = 8.0;

/// Camera keyframes: `(seconds, centre x / map width, centre y / map height, logical scale)`.
/// A centre x past 1.0 wraps around the map seam.
const KEYFRAMES: [(f64, f64, f64, f64); 9] = [
    (0.0, 0.50, 0.50, 0.30),
    (3.0, 0.50, 0.50, 1.00),
    (6.0, 0.60, 0.45, 4.00),
    (9.0, 0.65, 0.40, 4.00),
    (12.0, 0.65, 0.40, 0.60),
    (15.0, 0.95, 0.55, 0.60),
    (18.0, 1.15, 0.55, 0.60),
    (21.0, 1.20, 0.50, 2.00),
    (24.0, 1.50, 0.50, 0.30),
];

/// Camera pose from the script at script time `t` seconds (`duration` stretches the tour).
///
/// Returns `(centre x, centre y, logical scale)` with the centre in map pixels.
pub fn camera_at(t: f64, duration: f64, map_w: f64, map_h: f64) -> (f64, f64, f64) {
    let last = KEYFRAMES[KEYFRAMES.len() - 1].0;
    let k = (t / duration * last).clamp(0.0, last);
    let i = KEYFRAMES
        .windows(2)
        .position(|w| k < w[1].0)
        .unwrap_or(KEYFRAMES.len() - 2);
    let (a, b) = (KEYFRAMES[i], KEYFRAMES[i + 1]);
    let f = ((k - a.0) / (b.0 - a.0)).clamp(0.0, 1.0);
    let f = f * f * (3.0 - 2.0 * f);
    let lerp = |p: f64, q: f64| p + (q - p) * f;
    (
        lerp(a.1, b.1) * map_w,
        lerp(a.2, b.2) * map_h,
        (a.3.ln() + (b.3.ln() - a.3.ln()) * f).exp(),
    )
}

/// Events the script fires between two frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Events {
    /// A new second began: change ownership.
    pub owner_change: bool,
    /// A new two-second slot began: switch the map mode.
    pub mode_switch: bool,
}

/// Events that fire when script time moves from `prev` to `now` (seconds).
pub fn events_between(prev: f64, now: f64) -> Events {
    Events {
        owner_change: now.floor() > prev.floor() && now >= 1.0,
        mode_switch: (now / 2.0).floor() > (prev / 2.0).floor() && now >= 2.0,
    }
}

/// What a measured frame contained besides drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    /// Nothing but drawing.
    Plain,
    /// Ownership change applied this frame.
    Owner,
    /// Map-mode switch applied this frame.
    Mode,
    /// Both in the same frame.
    Both,
}

impl Tag {
    /// Tag for a set of events.
    pub fn from_events(e: Events) -> Self {
        match (e.owner_change, e.mode_switch) {
            (false, false) => Tag::Plain,
            (true, false) => Tag::Owner,
            (false, true) => Tag::Mode,
            (true, true) => Tag::Both,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Tag::Plain => "plain",
            Tag::Owner => "owner-change",
            Tag::Mode => "mode-switch",
            Tag::Both => "owner+mode",
        }
    }
}

/// CPU time of the phases of one frame, milliseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct Phases {
    /// `get_current_texture`: blocks while the swap chain has no free drawable.
    pub acquire: f64,
    /// Scripted events applied before drawing (ownership change, map-mode palette rewrite):
    /// CPU simulation plus every `queue.write_*` call they make.
    pub update: f64,
    /// Uniform write and command encoding.
    pub encode: f64,
    /// `queue.submit`.
    pub submit: f64,
    /// `queue.present`.
    pub present: f64,
    /// `device.poll(Poll)` after the frame.
    pub poll: f64,
}

/// Number of timed CPU phases of a frame.
pub const PHASE_COUNT: usize = 6;

impl Phases {
    const NAMES: [&'static str; PHASE_COUNT] =
        ["acquire", "update", "encode", "submit", "present", "poll"];

    fn as_array(&self) -> [f64; PHASE_COUNT] {
        [
            self.acquire,
            self.update,
            self.encode,
            self.submit,
            self.present,
            self.poll,
        ]
    }

    fn from_array(v: &[f64; PHASE_COUNT]) -> Self {
        Self {
            acquire: v[0],
            update: v[1],
            encode: v[2],
            submit: v[3],
            present: v[4],
            poll: v[5],
        }
    }

    /// Sum of the phases except the `acquire` wait.
    pub fn work(&self) -> f64 {
        self.update + self.encode + self.submit + self.present + self.poll
    }

    fn describe(&self) -> String {
        Self::NAMES
            .iter()
            .zip(self.as_array())
            .map(|(n, v)| format!("{n} {v:.2}"))
            .collect::<Vec<_>>()
            .join("  ")
    }
}

/// What the scripted events of one frame cost on the CPU, milliseconds. Every field is a
/// part of [`Phases::update`].
#[derive(Clone, Copy, Debug, Default)]
pub struct EventCost {
    /// Ownership simulation: picking provinces, new owners, restyled polylines.
    pub sim_ms: f64,
    /// Border style upload (`queue.write_buffer`).
    pub style_ms: f64,
    /// Number of `queue.write_buffer` calls the style upload made.
    pub style_writes: usize,
    /// Rewriting the CPU palette for a map-mode switch.
    pub fill_ms: f64,
    /// Palette upload (`queue.write_texture`).
    pub palette_ms: f64,
}

impl EventCost {
    /// Add the parts of another cost (a frame with both events).
    pub fn add(&mut self, other: EventCost) {
        self.sim_ms += other.sim_ms;
        self.style_ms += other.style_ms;
        self.style_writes += other.style_writes;
        self.fill_ms += other.fill_ms;
        self.palette_ms += other.palette_ms;
    }
}

/// Why a timestamp pair is, or is not, a measurement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StampClass {
    /// Start before end, neither zero: a measurement.
    Ok,
    /// A tick index outside the readback (or no timestamp period): never read.
    Missing,
    /// Either value is `u64::MAX` (`MTLCounterErrorValue` on Metal: the sample failed).
    ErrorValue,
    /// Both values are zero: the counters were never written.
    BothZero,
    /// Only the start is zero.
    StartZero,
    /// Only the end is zero.
    EndZero,
    /// The end is before the start.
    Reversed,
    /// Start and end are the same non-zero value.
    Empty,
    /// A well-formed pair that is a leftover of the slot's previous use (same pair, or it
    /// starts before the previous pass on the slot ended): the pass wrote no stamps. Never a
    /// measurement. Only [`classify_against`] returns it.
    Stale,
}

/// Number of [`StampClass`] variants.
pub const STAMP_CLASSES: usize = 9;

impl StampClass {
    /// Every class, in report order.
    pub const ALL: [StampClass; STAMP_CLASSES] = [
        StampClass::Ok,
        StampClass::Missing,
        StampClass::ErrorValue,
        StampClass::BothZero,
        StampClass::StartZero,
        StampClass::EndZero,
        StampClass::Reversed,
        StampClass::Empty,
        StampClass::Stale,
    ];

    /// Index into a per-class counter array.
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|c| *c == self).unwrap_or(0)
    }

    /// Short name for reports.
    pub fn name(self) -> &'static str {
        match self {
            StampClass::Ok => "ok",
            StampClass::Missing => "not read",
            StampClass::ErrorValue => "error value",
            StampClass::BothZero => "both zero",
            StampClass::StartZero => "start zero",
            StampClass::EndZero => "end zero",
            StampClass::Reversed => "reversed",
            StampClass::Empty => "empty",
            StampClass::Stale => "stale (slot's previous pair)",
        }
    }
}

/// Classify the timestamp pair `(lo, hi)` of a readback. Returns the raw `(start, end)` ticks too
/// when both were read.
pub fn classify_stamps(
    ticks: &[u64],
    lo: usize,
    hi: usize,
    period_ns: f64,
) -> (StampClass, Option<(u64, u64)>) {
    let (Some(&start), Some(&end)) = (ticks.get(lo), ticks.get(hi)) else {
        return (StampClass::Missing, None);
    };
    let raw = Some((start, end));
    if !period_ns.is_finite() || period_ns <= 0.0 {
        return (StampClass::Missing, raw);
    }
    let class = if start == u64::MAX || end == u64::MAX {
        StampClass::ErrorValue
    } else if start == 0 && end == 0 {
        StampClass::BothZero
    } else if start == 0 {
        StampClass::StartZero
    } else if end == 0 {
        StampClass::EndZero
    } else if end < start {
        StampClass::Reversed
    } else if end == start {
        StampClass::Empty
    } else {
        StampClass::Ok
    };
    (class, raw)
}

/// Like [`classify_stamps`], but a well-formed pair that is the leftover of the readback slot's
/// previous use is [`StampClass::Stale`]. `prev` is the pair last *read* from the same slot (broken or not, so a start that was seen once is never reusable):
/// the slot's queries are reused every few frames and Metal does not clear them, so a pass
/// that wrote no stamps reads back the previous frame's, which looks fine and is wrong. A real
/// new pass on a slot begins strictly after the previous one ended.
pub fn classify_against(
    ticks: &[u64],
    lo: usize,
    hi: usize,
    period_ns: f64,
    prev: Option<(u64, u64)>,
) -> (StampClass, Option<(u64, u64)>) {
    let (class, raw) = classify_stamps(ticks, lo, hi, period_ns);
    match (class, raw, prev) {
        // A genuine new pass starts after everything the slot returned before: later than the
        // previous pass's start *and* end (the previous read may have been broken, e.g. an end
        // of zero, so the start alone must not be reusable either).
        (StampClass::Ok, Some((start, _)), Some((p_start, p_end)))
            if [p_start, p_end]
                .into_iter()
                .filter(|v| *v != u64::MAX)
                .max()
                .is_some_and(|bound| start <= bound) =>
        {
            (StampClass::Stale, raw)
        }
        _ => (class, raw),
    }
}

/// One raw timestamp pair kept as evidence.
#[derive(Clone, Copy, Debug)]
pub struct StampExample {
    /// Frame tag (`usize::MAX` = warm-up frame).
    pub tag: usize,
    /// Classification.
    pub class: StampClass,
    /// Raw start and end ticks.
    pub ticks: Option<(u64, u64)>,
}

/// How the timestamp pairs of a run came back, per class, plus a few raw examples. Warm-up
/// frames are counted apart from measured frames.
#[derive(Clone, Debug, Default)]
pub struct StampTally {
    /// Pairs of measured frames, per [`StampClass::index`].
    pub measured: [usize; STAMP_CLASSES],
    /// Pairs of warm-up frames, per [`StampClass::index`].
    pub warmup: [usize; STAMP_CLASSES],
    /// Readbacks whose `map_async` failed (no ticks at all).
    pub map_failed: usize,
    /// Frames recorded without timestamps because every readback slot was busy.
    pub no_slot: usize,
    /// First invalid and first valid pairs, with raw ticks.
    pub examples: Vec<StampExample>,
}

impl StampTally {
    const MAX_INVALID_EXAMPLES: usize = 8;
    const MAX_VALID_EXAMPLES: usize = 4;

    /// Record one readback.
    pub fn record(&mut self, tag: usize, class: StampClass, ticks: Option<(u64, u64)>) {
        let counts = if tag == usize::MAX {
            &mut self.warmup
        } else {
            &mut self.measured
        };
        counts[class.index()] += 1;
        let count = |ok: bool| {
            self.examples
                .iter()
                .filter(|e| (e.class == StampClass::Ok) == ok)
                .count()
        };
        let keep = if class == StampClass::Ok {
            count(true) < Self::MAX_VALID_EXAMPLES
        } else {
            count(false) < Self::MAX_INVALID_EXAMPLES
        };
        if keep {
            self.examples.push(StampExample { tag, class, ticks });
        }
    }

    /// Pairs of measured frames that are not a measurement.
    pub fn measured_invalid(&self) -> usize {
        self.measured.iter().sum::<usize>() - self.measured[StampClass::Ok.index()]
    }

    /// Multi-line report, every line starts with `prefix`.
    pub fn render(&self, prefix: &str) -> String {
        let mut s = String::new();
        let line = |counts: &[usize; STAMP_CLASSES]| {
            StampClass::ALL
                .iter()
                .map(|c| format!("{} {}", c.name(), counts[c.index()]))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let _ = writeln!(s, "{prefix} measured frames: {}", line(&self.measured));
        let _ = writeln!(s, "{prefix} warm-up frames:   {}", line(&self.warmup));
        let _ = writeln!(
            s,
            "{prefix} no readback: map_async failed {}, no free slot (frame recorded untimed) {}",
            self.map_failed, self.no_slot
        );
        for e in &self.examples {
            let frame = if e.tag == usize::MAX {
                "warm-up".to_string()
            } else {
                format!("frame {}", e.tag)
            };
            let ticks = match e.ticks {
                Some((a, b)) => {
                    format!("start {a} end {b} delta {}", i128::from(b) - i128::from(a))
                }
                None => "no ticks".to_string(),
            };
            let _ = writeln!(s, "{prefix} raw {frame}: {} ({ticks})", e.class.name());
        }
        s
    }
}

/// Milliseconds between two timestamp ticks, `None` when the pair is not a measurement (see
/// [`classify_stamps`]). Such a frame has *no* GPU time; it must never count as 0 ms.
#[cfg(test)]
pub fn stamp_interval_ms(ticks: &[u64], lo: usize, hi: usize, period_ns: f64) -> Option<f64> {
    match classify_stamps(ticks, lo, hi, period_ns) {
        (StampClass::Ok, Some((start, end))) => Some((end - start) as f64 * period_ns / 1.0e6),
        _ => None,
    }
}

/// Settings of a bench run that decide whether its verdict may be PASS or FAIL.
#[derive(Clone, Copy, Debug)]
pub struct RunSettings {
    /// The surface is 1920x1080 logical.
    pub size_ok: bool,
    /// The window was resized during the measurement.
    pub viewport_changed: bool,
    /// Measured frames that were skipped (occluded window, lost surface).
    pub skipped_frames: usize,
    /// `--any-size`.
    pub any_size: bool,
    /// `--no-borders`.
    pub no_borders: bool,
    /// `--no-cull`.
    pub no_cull: bool,
    /// `--gpu-split`.
    pub gpu_split: bool,
    /// `--gpu-sync`.
    pub gpu_sync: bool,
    /// `--gpu-resolve in-frame` (anything but the default late resolve).
    pub non_default_resolve: bool,
    /// `--gpu-timing-layout per-slot` (anything but the default).
    pub non_default_layout: bool,
    /// `--vsync`.
    pub vsync: bool,
    /// `--budget-ms` differs from [`DEFAULT_BUDGET_MS`].
    pub budget_overridden: bool,
    /// `--duration` differs from [`DEFAULT_DURATION_S`]: a shorter script has fewer ownership
    /// changes and a compressed camera tour, so it is not the run the criterion describes.
    pub duration_overridden: bool,
}

/// Why a run cannot be a deciding run (empty: it can). Only the plain default run, with no
/// diagnostic flag, may end PASS or FAIL; every diagnostic run ends INVALID whatever it measured.
pub fn invalid_reasons(r: &RunSettings) -> Vec<&'static str> {
    let checks: [(bool, &'static str); 13] = [
        (!r.size_ok, "the window is not 1920x1080 logical"),
        (
            r.viewport_changed,
            "the window was resized during the measurement",
        ),
        (r.skipped_frames > 0, "measured frames were skipped"),
        (r.any_size, "--any-size"),
        (r.no_borders, "--no-borders (draws a different frame)"),
        (r.no_cull, "--no-cull (draws a different frame)"),
        (r.gpu_split, "--gpu-split (draws the frame in two passes)"),
        (
            r.gpu_sync,
            "--gpu-sync (waits for the GPU after every frame)",
        ),
        (
            r.non_default_resolve,
            "--gpu-resolve in-frame (diagnostic resolve)",
        ),
        (
            r.non_default_layout,
            "--gpu-timing-layout per-slot (diagnostic layout)",
        ),
        (r.vsync, "--vsync (changes the frame pacing)"),
        (
            r.budget_overridden,
            "--budget-ms differs from the default budget",
        ),
        (
            r.duration_overridden,
            "--duration differs from the default script length (a shortened run is not the 24 s tour)",
        ),
    ];
    checks
        .into_iter()
        .filter_map(|(bad, why)| bad.then_some(why))
        .collect()
}

/// Window-event kinds counted per frame (`LoopInfo::window`).
pub const WINDOW_KINDS: [&str; 12] = [
    "RedrawRequested",
    "CursorMoved",
    "Focused",
    "Occluded",
    "Moved",
    "Resized",
    "ScaleFactorChanged",
    "ThemeChanged",
    "MouseInput/Wheel",
    "KeyboardInput",
    "ModifiersChanged",
    "other",
];

/// What the event loop did between the end of a frame and the start of the next one. If a frame
/// has a long `outside` time, this says whether winit delivered events in it (and which) or
/// nothing happened and the time passed inside winit / AppKit / the OS scheduler.
#[derive(Clone, Copy, Debug, Default)]
pub struct LoopInfo {
    /// Callbacks winit made into the app (window, device, `about_to_wait`, `new_events`).
    pub callbacks: u16,
    /// Window events per [`WINDOW_KINDS`].
    pub window: [u16; 12],
    /// Device events.
    pub device: u16,
    /// `about_to_wait` calls.
    pub about_to_wait: u16,
    /// `new_events` calls by cause: `[Poll, WaitCancelled/ResumeTimeReached, Init]`.
    pub new_events: [u16; 3],
    /// Longest stretch between two callbacks (end of one, start of the next): time spent
    /// inside winit, AppKit and the OS, milliseconds.
    pub max_gap_ms: f64,
    /// Sum of those stretches, milliseconds.
    pub sum_gap_ms: f64,
    /// Time spent inside the app's callbacks other than the frame itself, milliseconds.
    pub inside_ms: f64,
}

impl LoopInfo {
    /// One line: the events the loop delivered and where the time went.
    pub fn describe(&self) -> String {
        let kinds: Vec<String> = WINDOW_KINDS
            .iter()
            .zip(self.window)
            .filter(|(_, n)| *n > 0)
            .map(|(k, n)| format!("{k} {n}"))
            .collect();
        format!(
            "{} callbacks: window events [{}], device events {}, about_to_wait {}, new_events poll/wait/init {}/{}/{}; \
             longest stretch inside winit/OS between callbacks {:.3} ms (sum {:.3} ms), time in own non-frame callbacks {:.3} ms",
            self.callbacks,
            kinds.join(", "),
            self.device,
            self.about_to_wait,
            self.new_events[0],
            self.new_events[1],
            self.new_events[2],
            self.max_gap_ms,
            self.sum_gap_ms,
            self.inside_ms
        )
    }
}

/// One measured frame.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    /// Script time at the start of the frame, seconds.
    pub t: f64,
    /// Frame period: interval to the next frame start, milliseconds. Includes the
    /// `acquire` wait; information only.
    pub frame_ms: f64,
    /// Total CPU time from frame start to the end of `poll`, milliseconds, `acquire` included.
    pub cpu_ms: f64,
    /// Time from `submit` until the work-done callback was observed by a `device.poll`,
    /// milliseconds (information only, quantised to the per-frame poll).
    pub gpu_ms: Option<f64>,
    /// What the frame contained.
    pub tag: Tag,
    /// CPU phases of the frame.
    pub phases: Phases,
    /// Border level of detail drawn.
    pub lod: usize,
    /// Border segment instances submitted.
    pub segments: u32,
    /// Border draw calls.
    pub draw_calls: u32,
    /// GPU execution time of the frame in ms (timestamp queries around the frame pass).
    pub gpu_work: Option<f64>,
    /// `[fill pass, border pass]` GPU ms, only in the two-pass `--gpu-split` diagnostic.
    pub gpu_split: Option<[f64; 2]>,
    /// What the frame's scripted events cost (all zero in a plain frame).
    pub events: EventCost,
    /// Raw start and end ticks of the frame's GPU pass.
    pub gpu_ticks: Option<(u64, u64)>,
    /// Frames submitted earlier whose GPU work was still running when this frame was recorded.
    pub gpu_inflight: Option<u8>,
    /// Start of this frame's GPU pass minus the end of the previous frame's, milliseconds:
    /// negative means the passes overlapped on the GPU (set when both frames were timed).
    pub gpu_gap_ms: Option<f64>,
    /// Event-loop activity in the time after this frame (its `outside` part).
    pub loop_info: LoopInfo,
}

impl Sample {
    /// CPU work of the frame, read conservatively: the whole frame period minus the
    /// swap-chain wait (`acquire`) and nothing else. Event application, encoding, submit,
    /// present, poll and also the time between frame codes (event loop, OS) count.
    pub fn cpu_work(&self) -> f64 {
        (self.frame_ms - self.phases.acquire).max(0.0)
    }

    /// The part of [`Sample::cpu_work`] that ran inside the frame code.
    pub fn frame_code_work(&self) -> f64 {
        (self.cpu_ms - self.phases.acquire).max(0.0)
    }

    /// Frame-code time that no phase accounts for (bench bookkeeping, camera, locks). If this
    /// is large the phase table is hiding something.
    pub fn unattributed(&self) -> f64 {
        (self.frame_code_work() - self.phases.work()).max(0.0)
    }

    /// Work time of the frame: CPU work plus GPU time, `None` when the GPU time is missing.
    pub fn work(&self) -> Option<f64> {
        self.gpu_work.map(|g| self.cpu_work() + g)
    }

    /// Time outside the frame code (event loop, OS): period minus CPU time. Included in
    /// the CPU work; reported separately for information.
    pub fn gap(&self) -> f64 {
        (self.frame_ms - self.cpu_ms).max(0.0)
    }
}

/// min / mean / p50 / p99 / max of a series, milliseconds.
#[derive(Clone, Copy, Debug)]
pub struct Stats {
    /// Mean.
    pub mean: f64,
    /// Median.
    pub p50: f64,
    /// 99th percentile.
    pub p99: f64,
    /// Maximum.
    pub max: f64,
}

impl Stats {
    fn of(values: &[f64]) -> Option<Stats> {
        if values.is_empty() {
            return None;
        }
        let mut v = values.to_vec();
        v.sort_by(f64::total_cmp);
        Some(Stats {
            mean: v.iter().sum::<f64>() / v.len() as f64,
            p50: percentile(&v, 0.5),
            p99: percentile(&v, 0.99),
            max: v[v.len() - 1],
        })
    }

    fn line(&self) -> String {
        format!(
            "mean {:.3} ms  p50 {:.3} ms  p99 {:.3} ms  max {:.3} ms",
            self.mean, self.p50, self.p99, self.max
        )
    }
}

/// Which part of an over-budget frame period was the largest.
#[derive(Clone, Copy, Debug, Default)]
pub struct PeriodBlame {
    /// Frames whose period exceeded the budget.
    pub over: usize,
    /// ...where the `acquire` wait was the largest part.
    pub acquire: usize,
    /// ...where the frame's own work (frame-code CPU work + GPU) was the largest part.
    pub work: usize,
    /// ...where time outside the frame code was the largest part.
    pub gap: usize,
}

/// Summary of a run.
#[derive(Clone, Debug)]
pub struct Report {
    /// Measured frames.
    pub frames: usize,
    /// Frames without a GPU timing (the criterion cannot be evaluated when any).
    pub untimed: usize,
    /// Timestamp pairs of measured frames that were not a measurement (set by the caller).
    pub invalid_stamps: usize,
    /// Work time (CPU work without `acquire` + GPU) per frame, over timed frames.
    pub work: Option<Stats>,
    /// CPU work per frame.
    pub cpu_work: Stats,
    /// GPU time per timed frame.
    pub gpu_work: Option<Stats>,
    /// Frame period, information only.
    pub period: Stats,
    /// `acquire` wait per frame.
    pub acquire: Stats,
    /// Time outside the frame code per frame (information; included in the CPU work).
    pub gap: Stats,
    /// Mean CPU time per phase.
    pub phases_mean: [f64; PHASE_COUNT],
    /// Worst CPU time per phase.
    pub phases_max: [f64; PHASE_COUNT],
    /// Frame-code time no phase accounts for.
    pub unattributed: Stats,
    /// Worst work time over *all* frames: CPU work + GPU where it is known, CPU work alone
    /// where the GPU time is missing. A lower bound of the true worst frame when frames are untimed.
    pub worst_known: f64,
    /// Frames whose CPU work alone exceeds the budget.
    pub cpu_over_budget: usize,
    /// Per event kind: `(tag, frames, mean cost, per-part max cost, update phase mean, update phase max)`.
    pub event_costs: Vec<(Tag, usize, EventCost, EventCost, f64, f64)>,
    /// Per tag: `(tag, frames, frames with a GPU time)`.
    pub timed_by_tag: Vec<(Tag, usize, usize)>,
    /// Index of the first and the last measured frame that has a GPU time.
    pub timed_span: Option<(usize, usize)>,
    /// Longest run of consecutive measured frames without a GPU time.
    pub longest_untimed_run: usize,
    /// Frames whose time outside the frame code exceeded 1 ms.
    pub outside_over_1ms: usize,
    /// ...of those, frames in which winit delivered nothing besides the redraw (the time passed
    /// inside winit / AppKit / the OS, not in event handling).
    pub outside_without_events: usize,
    /// The frames with the largest outside time (at most five, only above 1 ms).
    pub outside_worst: Vec<Sample>,
    /// GPU time by frames in flight at record time: `(label, frames, mean ms, max ms)`.
    pub gpu_by_inflight: Vec<(&'static str, usize, f64, f64)>,
    /// Timed frames whose previous frame was timed too, and how many of those overlapped it.
    pub gpu_pairs: usize,
    /// Overlapping pairs: count, mean and max overlap in ms.
    pub gpu_overlap: (usize, f64, f64),
    /// Mean GPU time of the frames that overlapped the previous one and of those that did not.
    pub gpu_mean_overlapping_vs_not: (f64, f64),
    /// Frames where `submit + present + poll` took longer than 1 ms (wait that did not
    /// show up in `acquire`; these are part of the CPU work, nothing is hidden).
    pub slow_submit_frames: usize,
    /// What an over-budget frame period was made of.
    pub blame: PeriodBlame,
    /// `(tag, frames, work mean, work max, period max)` per tag that occurred.
    pub by_tag: Vec<(Tag, usize, f64, f64, f64)>,
    /// `(lod, frames, work mean, work max, mean segments drawn)` per level of detail used.
    pub by_lod: Vec<(usize, usize, f64, f64, f64)>,
    /// Mean and worst GPU pass times `[fill, border]` from the two-pass diagnostic.
    pub gpu_split: Option<([f64; 2], [f64; 2])>,
    /// The five frames with the largest work time.
    pub worst: Vec<Sample>,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let rank = (p * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// Summarise samples against `budget_ms`. Returns `None` when there are none.
pub fn summarize(samples: &[Sample], budget_ms: f64) -> Option<Report> {
    if samples.is_empty() {
        return None;
    }
    let n = samples.len() as f64;
    let works: Vec<f64> = samples.iter().filter_map(Sample::work).collect();
    let gpu: Vec<f64> = samples.iter().filter_map(|s| s.gpu_work).collect();
    // Frames without GPU time rank by their CPU work only.
    let key = |s: &Sample| s.work().unwrap_or_else(|| s.cpu_work());

    let mut by_tag = Vec::new();
    for tag in [Tag::Plain, Tag::Owner, Tag::Mode, Tag::Both] {
        let of: Vec<&Sample> = samples.iter().filter(|s| s.tag == tag).collect();
        if !of.is_empty() {
            let k = of.len() as f64;
            by_tag.push((
                tag,
                of.len(),
                of.iter().map(|s| key(s)).sum::<f64>() / k,
                of.iter().map(|s| key(s)).fold(0.0, f64::max),
                of.iter().map(|s| s.frame_ms).fold(0.0, f64::max),
            ));
        }
    }
    let mut by_lod = Vec::new();
    for lod in 0..4 {
        let of: Vec<&Sample> = samples.iter().filter(|s| s.lod == lod).collect();
        if !of.is_empty() {
            let k = of.len() as f64;
            by_lod.push((
                lod,
                of.len(),
                of.iter().map(|s| key(s)).sum::<f64>() / k,
                of.iter().map(|s| key(s)).fold(0.0, f64::max),
                of.iter().map(|s| f64::from(s.segments)).sum::<f64>() / k,
            ));
        }
    }

    let mut phases_mean = [0.0; PHASE_COUNT];
    let mut phases_max = [0.0; PHASE_COUNT];
    for s in samples {
        for (i, v) in s.phases.as_array().into_iter().enumerate() {
            phases_mean[i] += v / n;
            phases_max[i] = f64::max(phases_max[i], v);
        }
    }

    let mut blame = PeriodBlame::default();
    for s in samples.iter().filter(|s| s.frame_ms > budget_ms) {
        blame.over += 1;
        let (a, w, g) = (
            s.phases.acquire,
            s.frame_code_work() + s.gpu_work.unwrap_or(0.0),
            s.gap(),
        );
        if a >= w && a >= g {
            blame.acquire += 1;
        } else if w >= g {
            blame.work += 1;
        } else {
            blame.gap += 1;
        }
    }

    let timed: Vec<[f64; 2]> = samples.iter().filter_map(|s| s.gpu_split).collect();
    let gpu_split = (!timed.is_empty()).then(|| {
        let k = timed.len() as f64;
        (
            [0, 1].map(|i| timed.iter().map(|t| t[i]).sum::<f64>() / k),
            [0, 1].map(|i| timed.iter().map(|t| t[i]).fold(0.0, f64::max)),
        )
    });

    let worst_known = samples.iter().map(key).fold(0.0, f64::max);
    let cpu_over_budget = samples.iter().filter(|s| s.cpu_work() > budget_ms).count();

    let mut event_costs = Vec::new();
    for tag in [Tag::Owner, Tag::Mode, Tag::Both] {
        let of: Vec<&Sample> = samples.iter().filter(|s| s.tag == tag).collect();
        if of.is_empty() {
            continue;
        }
        let k = of.len() as f64;
        let (mut mean, mut max) = (EventCost::default(), EventCost::default());
        for s in &of {
            let e = s.events;
            mean.add(e);
            max.sim_ms = max.sim_ms.max(e.sim_ms);
            max.style_ms = max.style_ms.max(e.style_ms);
            max.style_writes = max.style_writes.max(e.style_writes);
            max.fill_ms = max.fill_ms.max(e.fill_ms);
            max.palette_ms = max.palette_ms.max(e.palette_ms);
        }
        mean.sim_ms /= k;
        mean.style_ms /= k;
        mean.style_writes = (mean.style_writes as f64 / k).round() as usize;
        mean.fill_ms /= k;
        mean.palette_ms /= k;
        event_costs.push((
            tag,
            of.len(),
            mean,
            max,
            of.iter().map(|s| s.phases.update).sum::<f64>() / k,
            of.iter().map(|s| s.phases.update).fold(0.0, f64::max),
        ));
    }

    let timed_by_tag = [Tag::Plain, Tag::Owner, Tag::Mode, Tag::Both]
        .into_iter()
        .filter_map(|tag| {
            let of: Vec<&Sample> = samples.iter().filter(|s| s.tag == tag).collect();
            (!of.is_empty()).then(|| {
                (
                    tag,
                    of.len(),
                    of.iter().filter(|s| s.gpu_work.is_some()).count(),
                )
            })
        })
        .collect();
    let first = samples.iter().position(|s| s.gpu_work.is_some());
    let last = samples.iter().rposition(|s| s.gpu_work.is_some());
    let timed_span = first.zip(last);
    let (mut run, mut longest_untimed_run) = (0usize, 0usize);
    for s in samples {
        run = if s.gpu_work.is_none() { run + 1 } else { 0 };
        longest_untimed_run = longest_untimed_run.max(run);
    }

    let outside_of = |s: &Sample| s.gap();
    let mut outside_frames: Vec<Sample> = samples
        .iter()
        .filter(|s| outside_of(s) > 1.0)
        .copied()
        .collect();
    let outside_over_1ms = outside_frames.len();
    let outside_without_events = outside_frames
        .iter()
        .filter(|s| {
            let l = &s.loop_info;
            let others = l.window.iter().sum::<u16>() - l.window[0] + l.device;
            others == 0
        })
        .count();
    outside_frames.sort_by(|a, b| outside_of(b).total_cmp(&outside_of(a)));
    outside_frames.truncate(5);

    let buckets: [(&'static str, std::ops::RangeInclusive<u8>); 4] = [
        ("0-1", 0..=1),
        ("2-3", 2..=3),
        ("4-7", 4..=7),
        ("8+", 8..=u8::MAX),
    ];
    let gpu_by_inflight = buckets
        .iter()
        .filter_map(|(label, range)| {
            let v: Vec<f64> = samples
                .iter()
                .filter(|s| s.gpu_inflight.is_some_and(|i| range.contains(&i)))
                .filter_map(|s| s.gpu_work)
                .collect();
            (!v.is_empty()).then(|| {
                (
                    *label,
                    v.len(),
                    v.iter().sum::<f64>() / v.len() as f64,
                    v.iter().copied().fold(0.0, f64::max),
                )
            })
        })
        .collect();
    let gaps: Vec<(f64, f64)> = samples
        .iter()
        .filter_map(|s| s.gpu_gap_ms.zip(s.gpu_work))
        .collect();
    let overlapping: Vec<&(f64, f64)> = gaps.iter().filter(|(g, _)| *g < 0.0).collect();
    let mean_of = |v: Vec<f64>| {
        if v.is_empty() {
            0.0
        } else {
            v.iter().sum::<f64>() / v.len() as f64
        }
    };
    let gpu_overlap = (
        overlapping.len(),
        mean_of(overlapping.iter().map(|(g, _)| -g).collect()),
        overlapping.iter().map(|(g, _)| -g).fold(0.0, f64::max),
    );
    let gpu_mean_overlapping_vs_not = (
        mean_of(overlapping.iter().map(|(_, w)| *w).collect()),
        mean_of(
            gaps.iter()
                .filter(|(g, _)| *g >= 0.0)
                .map(|(_, w)| *w)
                .collect(),
        ),
    );

    let mut ranked: Vec<&Sample> = samples.iter().collect();
    ranked.sort_by(|a, b| key(b).total_cmp(&key(a)));
    let stats = |f: &dyn Fn(&Sample) -> f64| {
        Stats::of(&samples.iter().map(f).collect::<Vec<_>>()).expect("non-empty")
    };

    Some(Report {
        frames: samples.len(),
        untimed: samples.len() - works.len(),
        invalid_stamps: 0,
        work: Stats::of(&works),
        cpu_work: stats(&|s| s.cpu_work()),
        gpu_work: Stats::of(&gpu),
        period: stats(&|s| s.frame_ms),
        acquire: stats(&|s| s.phases.acquire),
        gap: stats(&|s| s.gap()),
        phases_mean,
        phases_max,
        unattributed: stats(&|s| s.unattributed()),
        worst_known,
        cpu_over_budget,
        event_costs,
        timed_by_tag,
        timed_span,
        longest_untimed_run,
        outside_over_1ms,
        outside_without_events,
        outside_worst: outside_frames,
        gpu_by_inflight,
        gpu_pairs: gaps.len(),
        gpu_overlap,
        gpu_mean_overlapping_vs_not,
        slow_submit_frames: samples
            .iter()
            .filter(|s| s.phases.submit + s.phases.present + s.phases.poll > 1.0)
            .count(),
        blame,
        by_tag,
        by_lod,
        gpu_split,
        worst: ranked.iter().take(5).map(|s| **s).collect(),
    })
}

impl Report {
    /// Whether the criterion could be evaluated: every measured frame has a GPU time.
    pub fn evaluable(&self) -> bool {
        self.untimed == 0 && self.work.is_some()
    }

    /// Whether the worst frame work time is within `budget_ms` (and could be evaluated).
    pub fn passes(&self, budget_ms: f64) -> bool {
        self.evaluable() && self.work.is_some_and(|w| w.max <= budget_ms)
    }

    /// Human-readable multi-line summary. `preconditions_ok` is false when the run
    /// did not meet the criterion's setup (window size, no frames skipped, diagnostic
    /// flags); the verdict is then INVALID whatever the times were. The verdict is also
    /// INVALID when a GPU time is missing.
    pub fn render(&self, budget_ms: f64, preconditions_ok: bool) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "BENCH frames        {}", self.frames);
        match (&self.work, self.untimed) {
            (Some(w), 0) => {
                let _ = writeln!(
                    s,
                    "BENCH work time     {}   <- criterion: worst frame <= {budget_ms:.1} ms",
                    w.line()
                );
            }
            (Some(w), untimed) => {
                let _ = writeln!(
                    s,
                    "BENCH work time     {}   ({untimed} frames have no GPU time and are NOT in this line, so the worst frame may be among them: the run is INVALID)",
                    w.line()
                );
            }
            (None, _) => {
                let _ = writeln!(
                    s,
                    "BENCH work time     not measurable: no GPU timing came back"
                );
            }
        }
        let _ = writeln!(
            s,
            "BENCH   cpu work    {}   (frame period minus the acquire wait, the event loop and OS time included)",
            self.cpu_work.line()
        );
        if let Some(g) = &self.gpu_work {
            let _ = writeln!(
                s,
                "BENCH   gpu work    {}   (timestamp queries around the frame's single render pass)",
                g.line()
            );
        }
        let _ = writeln!(
            s,
            "BENCH gpu stamps    {} frames without a valid GPU time, {} measured-frame timestamp pairs were not a measurement (classes below); \
             any such frame makes the run INVALID (the worst frame could be among them)",
            self.untimed, self.invalid_stamps
        );
        let _ = writeln!(
            s,
            "BENCH period (info) {}   (includes the acquire wait, not a criterion)",
            self.period.line()
        );
        let _ = writeln!(s, "BENCH   acquire     {}", self.acquire.line());
        let _ = writeln!(
            s,
            "BENCH   outside     {}   (information: time outside the frame code, event loop and OS; already INCLUDED in cpu work)",
            self.gap.line()
        );
        let phase = |v: &[f64; PHASE_COUNT]| Phases::from_array(v).describe();
        let _ = writeln!(s, "BENCH cpu phases    mean: {}", phase(&self.phases_mean));
        let _ = writeln!(s, "BENCH cpu phases    max:  {}", phase(&self.phases_max));
        let _ = writeln!(
            s,
            "BENCH unattributed  {}   (frame-code CPU time that no phase above accounts for; near 0 means the phase table is complete)",
            self.unattributed.line()
        );
        for (tag, count, mean, max, update_mean, update_max) in &self.event_costs {
            let _ = writeln!(
                s,
                "BENCH event cost    {:<13} {:>3} frames  update phase mean {update_mean:.3} ms max {update_max:.3} ms | \
                 mean: simulation {:.3}, style upload {:.3} ({} write_buffer calls), palette fill {:.3}, palette upload {:.3} | \
                 max: simulation {:.3}, style upload {:.3} ({} calls), palette fill {:.3}, palette upload {:.3}",
                tag.name(),
                count,
                mean.sim_ms,
                mean.style_ms,
                mean.style_writes,
                mean.fill_ms,
                mean.palette_ms,
                max.sim_ms,
                max.style_ms,
                max.style_writes,
                max.fill_ms,
                max.palette_ms,
            );
        }
        let timed: Vec<String> = self
            .timed_by_tag
            .iter()
            .map(|(tag, all, timed)| format!("{} {timed}/{all}", tag.name()))
            .collect();
        let span = self.timed_span.map_or("none".to_string(), |(a, b)| {
            format!("frame {a} .. frame {b}")
        });
        let _ = writeln!(
            s,
            "BENCH gpu pattern   frames with a GPU time by kind: {}; first..last timed frame: {span}; longest run of frames without: {}",
            timed.join(", "),
            self.longest_untimed_run
        );
        if !self.gpu_by_inflight.is_empty() {
            let by: Vec<String> = self
                .gpu_by_inflight
                .iter()
                .map(|(label, n, mean, max)| {
                    format!("{label}: {n} frames mean {mean:.3} ms max {max:.3} ms")
                })
                .collect();
            let _ = writeln!(
                s,
                "BENCH gpu in flight GPU time by frames still in flight when the frame was recorded: {}",
                by.join(" | ")
            );
            let (n, mean, max) = self.gpu_overlap;
            let (with, without) = self.gpu_mean_overlapping_vs_not;
            let _ = writeln!(
                s,
                "BENCH gpu overlap   {n} of {} timed frames with a timed predecessor started their pass before the previous pass ended \
                 (overlap mean {mean:.3} ms max {max:.3} ms); mean GPU time {with:.3} ms when overlapping vs {without:.3} ms when not: \
                 an overlapping pass's stamp interval can contain the previous frame's work and queueing, not only its own",
                self.gpu_pairs
            );
        }
        let b = &self.blame;
        let _ = writeln!(
            s,
            "BENCH wait leak     {} frames had submit+present+poll > 1 ms (counted in cpu work, not hidden); \
             {} frame periods exceeded {budget_ms:.1} ms: largest part was acquire in {}, own work in {}, outside the frame code in {}",
            self.slow_submit_frames, b.over, b.acquire, b.work, b.gap
        );
        if self.outside_over_1ms > 0 {
            let _ = writeln!(
                s,
                "BENCH outside detail {} frames had more than 1 ms outside the frame code; in {} of them winit delivered no event besides the redraw",
                self.outside_over_1ms, self.outside_without_events
            );
            for w in &self.outside_worst {
                let _ = writeln!(
                    s,
                    "BENCH outside frame t={:6.2}s  outside {:.3} ms (period {:.2}, frame code {:.2}): {}",
                    w.t,
                    w.gap(),
                    w.frame_ms,
                    w.cpu_ms,
                    w.loop_info.describe()
                );
            }
        }
        for (tag, count, mean, max, period_max) in &self.by_tag {
            let _ = writeln!(
                s,
                "BENCH {:<13} {:>6} frames  work mean {mean:.3} ms  work max {max:.3} ms  (period max {period_max:.3} ms)",
                tag.name(),
                count
            );
        }
        for (lod, count, mean, max, segments) in &self.by_lod {
            let _ = writeln!(
                s,
                "BENCH border lod {lod}   {count:>6} frames  work mean {mean:.3} ms  work max {max:.3} ms  mean segments drawn {segments:.0}"
            );
        }
        if let Some((mean, max)) = self.gpu_split {
            let _ = writeln!(
                s,
                "BENCH gpu passes    fill mean {:.3} ms max {:.3} ms | borders mean {:.3} ms max {:.3} ms  (two-pass diagnostic)",
                mean[0], max[0], mean[1], max[1]
            );
        }
        for w in &self.worst {
            let gpu = w
                .gpu_work
                .map(|g| format!("  gpu {g:.2}"))
                .unwrap_or_default();
            let gpu = format!(
                "{gpu}{}{}",
                w.gpu_inflight
                    .map(|i| format!("  in flight {i}"))
                    .unwrap_or_default(),
                w.gpu_gap_ms
                    .map(|g| format!("  start vs previous end {g:+.3} ms"))
                    .unwrap_or_default()
            );
            let split = w
                .gpu_split
                .map(|g| format!(" (fill {:.2} borders {:.2})", g[0], g[1]))
                .unwrap_or_default();
            let _ = writeln!(
                s,
                "BENCH worst         t={:6.2}s  work {:.3} ms ({})  lod {} segs {} draws {}  cpu work {:.2}{gpu}{split}  period {:.2}  cpu: {}",
                w.t,
                w.work().unwrap_or_else(|| w.cpu_work()),
                w.tag.name(),
                w.lod,
                w.segments,
                w.draw_calls,
                w.cpu_work(),
                w.frame_ms,
                w.phases.describe()
            );
        }
        let verdict = match (preconditions_ok && self.evaluable(), self.passes(budget_ms)) {
            (false, _) => "INVALID",
            (true, true) => "PASS",
            (true, false) => "FAIL",
        };
        if !self.evaluable() && self.cpu_over_budget > 0 {
            let _ = writeln!(
                s,
                "BENCH cpu bound     {} frames exceed {budget_ms:.1} ms with CPU work alone (max {:.3} ms); a GPU time can only add to that, \
                 so the criterion would be FAIL once the GPU time is measured. The verdict stays INVALID by definition (no GPU time, no verdict)",
                self.cpu_over_budget, self.cpu_work.max
            );
        }
        if self.evaluable() {
            let worst = self.work.map_or(f64::NAN, |w| w.max);
            let _ = writeln!(
                s,
                "BENCH verdict       {verdict}  (worst frame work time {worst:.3} ms = cpu work + gpu, budget {budget_ms:.1} ms)"
            );
        } else {
            let _ = writeln!(
                s,
                "BENCH verdict       {verdict}  ({} of {} frames have no GPU time; worst frame work time is AT LEAST {:.3} ms \
                 (cpu work alone where the GPU time is missing; cpu work max {:.3} ms), budget {budget_ms:.1} ms)",
                self.untimed, self.frames, self.worst_known, self.cpu_work.max
            );
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The criterion's budget (the tests use the default, so they follow the constant).
    const BUDGET: f64 = DEFAULT_BUDGET_MS;

    #[test]
    fn events_fire_once_per_slot() {
        assert_eq!(events_between(0.5, 0.9), Events::default());
        let e = events_between(0.9, 1.1);
        assert!(e.owner_change && !e.mode_switch);
        let e = events_between(1.9, 2.1);
        assert!(e.owner_change && e.mode_switch);
    }

    #[test]
    fn camera_tour_hits_keyframes() {
        let (x, y, s) = camera_at(0.0, 24.0, 8192.0, 4096.0);
        assert!((x - 4096.0).abs() < 1e-6 && (y - 2048.0).abs() < 1e-6 && (s - 0.30).abs() < 1e-9);
        let (_, _, s) = camera_at(6.0, 24.0, 8192.0, 4096.0);
        assert!((s - 4.0).abs() < 1e-9);
    }

    /// A frame with the given CPU work, acquire wait and GPU time (period = CPU time, no gap).
    fn frame(cpu_work: f64, acquire: f64, gpu: Option<f64>, tag: Tag) -> Sample {
        Sample {
            t: 0.0,
            frame_ms: cpu_work + acquire,
            cpu_ms: cpu_work + acquire,
            gpu_ms: None,
            tag,
            phases: Phases {
                acquire,
                ..Phases::default()
            },
            lod: 0,
            segments: 0,
            draw_calls: 0,
            gpu_work: gpu,
            gpu_split: None,
            events: EventCost::default(),
            gpu_ticks: None,
            gpu_inflight: None,
            gpu_gap_ms: None,
            loop_info: LoopInfo::default(),
        }
    }

    #[test]
    fn a_long_acquire_wait_does_not_fail_the_criterion_but_is_reported() {
        // 16 ms period dominated by the swap-chain wait, 1 ms of own work.
        let v: Vec<Sample> = (0..10)
            .map(|_| frame(0.4, 15.0, Some(0.6), Tag::Plain))
            .collect();
        let r = summarize(&v, BUDGET).expect("report");
        assert!(r.passes(BUDGET));
        assert!((r.work.expect("work").max - 1.0).abs() < 1e-9);
        assert!(r.period.max > 15.0);
        assert_eq!(r.blame.over, 10);
        assert_eq!(r.blame.acquire, 10);
        assert!(r.render(BUDGET, true).contains("verdict       PASS"));
    }

    #[test]
    fn work_is_cpu_work_plus_gpu_per_frame_and_the_worst_frame_decides() {
        let mut v: Vec<Sample> = (0..8)
            .map(|_| frame(1.0, 0.0, Some(1.0), Tag::Plain))
            .collect();
        // Not the worst CPU frame and not the worst GPU frame, but the worst sum.
        v[3] = frame(4.2, 0.0, Some(4.0), Tag::Owner);
        v[5] = frame(7.0, 0.0, Some(0.2), Tag::Plain);
        v[6] = frame(0.2, 0.0, Some(7.0), Tag::Plain);
        let r = summarize(&v, BUDGET).expect("report");
        assert!((r.work.expect("work").max - 8.2).abs() < 1e-9);
        assert!(!r.passes(BUDGET));
        assert!(r.render(BUDGET, true).contains("verdict       FAIL"));
        assert_eq!(
            r.by_tag.iter().find(|t| t.0 == Tag::Owner).map(|t| t.3),
            Some(8.2)
        );
    }

    #[test]
    fn a_missing_gpu_time_makes_the_run_invalid_never_a_pass() {
        let mut v: Vec<Sample> = (0..6)
            .map(|_| frame(0.5, 0.0, Some(0.5), Tag::Plain))
            .collect();
        v[2].gpu_work = None;
        let r = summarize(&v, BUDGET).expect("report");
        assert_eq!(r.untimed, 1);
        assert!(!r.passes(BUDGET));
        assert!(r.render(BUDGET, true).contains("verdict       INVALID"));
        let none: Vec<Sample> = (0..3).map(|_| frame(0.5, 0.0, None, Tag::Plain)).collect();
        let r = summarize(&none, BUDGET).expect("report");
        assert!(r.work.is_none() && !r.passes(BUDGET));
        assert!(r.render(BUDGET, true).contains("verdict       INVALID"));
    }

    #[test]
    fn work_hidden_in_submit_still_counts_and_is_flagged() {
        // The wait moved from acquire into submit: it must show up as work.
        let mut s = frame(0.0, 0.0, Some(0.5), Tag::Plain);
        s.cpu_ms = 10.0;
        s.phases.submit = 9.5;
        s.frame_ms = 10.2;
        let r = summarize(&[s], BUDGET).expect("report");
        assert!(!r.passes(BUDGET), "10.7 ms of work");
        assert_eq!(r.slow_submit_frames, 1);
        assert_eq!(r.blame.work, 1);
    }

    #[test]
    fn time_outside_the_frame_code_counts_as_work() {
        // 1 ms in the frame code, 7.5 ms between frames (event loop, OS), 0.5 ms GPU.
        let mut s = frame(1.0, 0.0, Some(0.5), Tag::Plain);
        s.frame_ms = 8.5;
        assert!((s.gap() - 7.5).abs() < 1e-9);
        let r = summarize(&[s], BUDGET).expect("report");
        assert!((r.work.expect("work").max - 9.0).abs() < 1e-9);
        assert!(
            !r.passes(BUDGET),
            "9.0 ms of work: the outside time is not subtracted"
        );
        assert!(
            r.render(BUDGET, true)
                .contains("already INCLUDED in cpu work")
        );
    }

    #[test]
    fn zero_or_reversed_timestamps_are_not_a_measurement() {
        let ok = [100u64, 1_100, 0, 0];
        assert_eq!(stamp_interval_ms(&ok, 0, 1, 1000.0), Some(1.0));
        assert_eq!(
            stamp_interval_ms(&[0, 5_000], 0, 1, 1000.0),
            None,
            "zero start"
        );
        assert_eq!(
            stamp_interval_ms(&[5_000, 0], 0, 1, 1000.0),
            None,
            "zero end"
        );
        assert_eq!(
            stamp_interval_ms(&[900, 800], 0, 1, 1000.0),
            None,
            "reversed"
        );
        assert_eq!(
            stamp_interval_ms(&[700, 700], 0, 1, 1000.0),
            None,
            "empty interval"
        );
        assert_eq!(
            stamp_interval_ms(&[100, 200], 0, 5, 1000.0),
            None,
            "missing index"
        );
        assert_eq!(
            stamp_interval_ms(&ok, 0, 1, 0.0),
            None,
            "no timestamp period"
        );
        assert_eq!(stamp_interval_ms(&ok, 0, 1, f64::NAN), None);
    }

    #[test]
    fn frames_with_invalid_stamps_make_the_run_invalid_not_a_pass() {
        // Four frames came back without a valid GPU time: cheap CPU work alone must not pass.
        let v: Vec<Sample> = (0..4).map(|_| frame(0.5, 0.0, None, Tag::Plain)).collect();
        let mut r = summarize(&v, BUDGET).expect("report");
        r.invalid_stamps = 4;
        let text = r.render(BUDGET, true);
        assert!(text.contains("verdict       INVALID"), "{text}");
        assert!(
            text.contains("4 frames without a valid GPU time, 4 measured-frame timestamp pairs")
        );
        assert!(!r.passes(BUDGET));
    }

    #[test]
    fn invalid_run_never_reports_pass() {
        let v: Vec<Sample> = (0..4)
            .map(|_| frame(0.5, 0.0, Some(0.5), Tag::Plain))
            .collect();
        let r = summarize(&v, BUDGET).expect("report");
        assert!(r.render(BUDGET, true).contains("verdict       PASS"));
        assert!(r.render(BUDGET, false).contains("verdict       INVALID"));
    }

    #[test]
    fn logical_size_check_accepts_only_1080p_logical() {
        assert!(is_expected_logical(logical_size((1920, 1080), 1.0)));
        assert!(is_expected_logical(logical_size((3840, 2160), 2.0)));
        assert!(is_expected_logical(logical_size((2880, 1620), 1.5)));
        // 14-inch MacBook Pro default scaled mode: the window gets clamped to the screen.
        assert!(!is_expected_logical(logical_size((3024, 1900), 2.0)));
        assert!(!is_expected_logical(logical_size((3840, 2000), 2.0)));
    }

    #[test]
    fn percentile_is_nearest_rank() {
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(percentile(&v, 0.99), 99.0);
        assert_eq!(percentile(&v, 0.5), 50.0);
    }

    #[test]
    fn every_kind_of_bad_timestamp_pair_has_its_own_class() {
        let class = |t: &[u64]| classify_stamps(t, 0, 1, 1.0).0;
        assert_eq!(class(&[10, 20]), StampClass::Ok);
        assert_eq!(class(&[0, 0]), StampClass::BothZero);
        assert_eq!(class(&[0, 20]), StampClass::StartZero);
        assert_eq!(class(&[10, 0]), StampClass::EndZero);
        assert_eq!(class(&[20, 10]), StampClass::Reversed);
        assert_eq!(class(&[10, 10]), StampClass::Empty);
        assert_eq!(class(&[u64::MAX, 20]), StampClass::ErrorValue);
        assert_eq!(class(&[10, u64::MAX]), StampClass::ErrorValue);
        assert_eq!(class(&[u64::MAX, u64::MAX]), StampClass::ErrorValue);
        assert_eq!(class(&[10]), StampClass::Missing);
        assert_eq!(classify_stamps(&[10, 20], 0, 1, 0.0).0, StampClass::Missing);
        // The raw ticks come back so a report can show them.
        assert_eq!(classify_stamps(&[20, 10], 0, 1, 1.0).1, Some((20, 10)));
    }

    #[test]
    fn the_tally_keeps_warm_up_apart_and_caps_the_raw_examples() {
        let mut t = StampTally::default();
        for _ in 0..5 {
            t.record(usize::MAX, StampClass::Reversed, Some((9, 3)));
        }
        for i in 0..20 {
            t.record(i, StampClass::BothZero, Some((0, 0)));
        }
        for i in 0..9 {
            t.record(i, StampClass::Ok, Some((1, 2)));
        }
        assert_eq!(t.measured[StampClass::BothZero.index()], 20);
        assert_eq!(t.measured[StampClass::Ok.index()], 9);
        assert_eq!(t.warmup[StampClass::Reversed.index()], 5);
        assert_eq!(
            t.measured_invalid(),
            20,
            "warm-up pairs are not measured frames"
        );
        let invalid = t
            .examples
            .iter()
            .filter(|e| e.class != StampClass::Ok)
            .count();
        let valid = t
            .examples
            .iter()
            .filter(|e| e.class == StampClass::Ok)
            .count();
        assert_eq!((invalid, valid), (8, 4));
        let text = t.render("X");
        assert!(
            text.contains("both zero 20") && text.contains("reversed 5"),
            "{text}"
        );
        assert!(text.contains("start 9 end 3 delta -6"), "{text}");
    }

    #[test]
    fn an_invalid_run_reports_its_worst_frame_honestly() {
        // The slow frame has no GPU time: the verdict line must not quote the 0.5+0.5 ms of
        // the timed frames as "worst".
        let mut v: Vec<Sample> = (0..6)
            .map(|_| frame(0.5, 0.0, Some(0.5), Tag::Plain))
            .collect();
        v[4] = frame(10.0, 0.0, None, Tag::Owner);
        let r = summarize(&v, BUDGET).expect("report");
        assert!((r.worst_known - 10.0).abs() < 1e-9);
        assert_eq!(r.cpu_over_budget, 1);
        let text = r.render(BUDGET, true);
        let verdict = text
            .lines()
            .find(|l| l.contains("BENCH verdict"))
            .expect("verdict");
        assert!(verdict.contains("INVALID"), "{verdict}");
        assert!(verdict.contains("AT LEAST 10.000"), "{verdict}");
        assert!(!verdict.contains("1.000 ms"), "{verdict}");
        assert!(text.contains("BENCH cpu bound"), "{text}");
        assert!(text.contains("stays INVALID by definition"), "{text}");
    }

    #[test]
    fn the_cpu_bound_line_needs_cpu_work_alone_over_budget() {
        // 7.5 ms CPU + 1.0 ms GPU is over the budget only with the GPU time added; the one frame
        // without a GPU time is under it on CPU work alone. Nothing is "CPU bound" here.
        let mut v: Vec<Sample> = (0..6)
            .map(|_| frame(0.5, 0.0, Some(0.5), Tag::Plain))
            .collect();
        v[2] = frame(7.5, 0.0, Some(1.0), Tag::Owner);
        v[4] = frame(0.5, 0.0, None, Tag::Plain);
        let r = summarize(&v, BUDGET).expect("report");
        assert_eq!(r.cpu_over_budget, 0);
        assert!(r.worst_known > BUDGET);
        let text = r.render(BUDGET, true);
        assert!(text.contains("INVALID"), "{text}");
        assert!(!text.contains("BENCH cpu bound"), "{text}");
    }

    #[test]
    fn the_run_pattern_shows_where_the_gpu_times_are() {
        let mut v: Vec<Sample> = (0..10).map(|_| frame(0.5, 0.0, None, Tag::Plain)).collect();
        v[3].gpu_work = Some(0.4);
        v[4] = frame(5.0, 0.0, Some(0.4), Tag::Owner);
        let r = summarize(&v, BUDGET).expect("report");
        assert_eq!(r.timed_span, Some((3, 4)));
        assert_eq!(r.longest_untimed_run, 5);
        assert!(r.timed_by_tag.contains(&(Tag::Owner, 1, 1)));
        assert!(r.timed_by_tag.contains(&(Tag::Plain, 9, 1)));
    }

    #[test]
    fn event_time_is_a_phase_and_its_parts_are_reported() {
        // 6 ms frame: 5.4 ms of events, 0.5 ms of encode/submit/present, nothing unattributed.
        let mut s = frame(0.0, 0.0, Some(0.5), Tag::Owner);
        s.cpu_ms = 6.0;
        s.frame_ms = 6.0;
        s.phases = Phases {
            update: 5.4,
            encode: 0.3,
            submit: 0.1,
            present: 0.2,
            ..Phases::default()
        };
        s.events = EventCost {
            sim_ms: 0.2,
            style_ms: 5.0,
            style_writes: 300,
            fill_ms: 0.0,
            palette_ms: 0.2,
        };
        assert!(s.unattributed() < 0.01, "{}", s.unattributed());
        let r = summarize(&[s], BUDGET).expect("report");
        assert_eq!(r.event_costs.len(), 1);
        let text = r.render(BUDGET, true);
        assert!(text.contains("BENCH event cost"), "{text}");
        assert!(text.contains("300 write_buffer calls"), "{text}");
        assert!(
            text.contains("cpu phases    mean: acquire 0.00  update 5.40"),
            "{text}"
        );
        // The same frame without the update phase would hide 5.4 ms.
        s.phases.update = 0.0;
        assert!((s.unattributed() - 5.4).abs() < 1e-9);
    }

    #[test]
    fn a_leftover_pair_of_the_slots_previous_use_is_stale_not_a_measurement() {
        let prev = Some((100, 200));
        let c = |t: [u64; 2], prev| classify_against(&t, 0, 1, 1.0, prev).0;
        assert_eq!(
            c([300, 400], prev),
            StampClass::Ok,
            "a new pass starts after the old one ended"
        );
        assert_eq!(
            c([100, 200], prev),
            StampClass::Stale,
            "the same pair again"
        );
        assert_eq!(
            c([150, 450], prev),
            StampClass::Stale,
            "starts before the previous pass ended"
        );
        assert_eq!(
            c([200, 300], prev),
            StampClass::Stale,
            "starts exactly at the previous end"
        );
        assert_eq!(
            c([100, 200], None),
            StampClass::Ok,
            "nothing to compare with"
        );
        // A broken pair keeps its own class, stale only rescues nothing.
        assert_eq!(c([0, 400], prev), StampClass::StartZero);
        assert_eq!(c([400, 300], prev), StampClass::Reversed);
        assert!(!StampClass::ALL.is_empty() && StampClass::ALL.len() == STAMP_CLASSES);
    }

    #[test]
    fn overlapping_gpu_passes_are_reported_with_their_in_flight_counts() {
        let mut v: Vec<Sample> = (0..4)
            .map(|_| frame(0.4, 0.0, Some(0.5), Tag::Plain))
            .collect();
        v[1].gpu_inflight = Some(1);
        v[1].gpu_gap_ms = Some(0.2);
        v[2].gpu_inflight = Some(5);
        v[2].gpu_gap_ms = Some(-0.7);
        v[2].gpu_work = Some(3.9);
        v[3].gpu_inflight = Some(2);
        v[3].gpu_gap_ms = Some(0.0);
        let r = summarize(&v, BUDGET).expect("report");
        assert_eq!(r.gpu_pairs, 3);
        assert_eq!(r.gpu_overlap.0, 1);
        assert!((r.gpu_overlap.1 - 0.7).abs() < 1e-9);
        assert!((r.gpu_mean_overlapping_vs_not.0 - 3.9).abs() < 1e-9);
        let text = r.render(BUDGET, true);
        assert!(
            text.contains("BENCH gpu in flight") && text.contains("4-7: 1 frames"),
            "{text}"
        );
        assert!(text.contains("BENCH gpu overlap   1 of 3"), "{text}");
        assert!(
            text.contains("in flight 5  start vs previous end -0.700 ms"),
            "{text}"
        );
    }

    #[test]
    fn a_long_outside_time_is_split_into_events_and_silence() {
        let mut quiet = frame(0.15, 0.0, Some(0.2), Tag::Plain);
        quiet.frame_ms = 7.75;
        quiet.loop_info.callbacks = 2;
        quiet.loop_info.window[0] = 1;
        quiet.loop_info.max_gap_ms = 7.6;
        let mut busy = frame(0.15, 0.0, Some(0.2), Tag::Plain);
        busy.frame_ms = 3.0;
        busy.loop_info.callbacks = 6;
        busy.loop_info.window[0] = 1;
        busy.loop_info.window[2] = 1;
        let r = summarize(
            &[quiet, busy, frame(0.2, 0.0, Some(0.2), Tag::Plain)],
            BUDGET,
        )
        .expect("report");
        assert_eq!(r.outside_over_1ms, 2);
        assert_eq!(r.outside_without_events, 1);
        let text = r.render(BUDGET, true);
        assert!(
            text.contains("2 frames had more than 1 ms outside the frame code; in 1 of them"),
            "{text}"
        );
        assert!(text.contains("window events [RedrawRequested 1]"), "{text}");
        assert!(
            text.contains("longest stretch inside winit/OS between callbacks 7.600 ms"),
            "{text}"
        );
    }

    fn plain_run() -> RunSettings {
        RunSettings {
            size_ok: true,
            viewport_changed: false,
            skipped_frames: 0,
            any_size: false,
            no_borders: false,
            no_cull: false,
            gpu_split: false,
            gpu_sync: false,
            non_default_resolve: false,
            non_default_layout: false,
            vsync: false,
            budget_overridden: false,
            duration_overridden: false,
        }
    }

    #[test]
    fn only_the_plain_default_run_can_decide() {
        assert!(invalid_reasons(&plain_run()).is_empty());
        // Every single diagnostic flag, and every precondition, makes the run INVALID.
        let cases: [fn(&mut RunSettings); 13] = [
            |r| r.size_ok = false,
            |r| r.viewport_changed = true,
            |r| r.skipped_frames = 1,
            |r| r.any_size = true,
            |r| r.no_borders = true,
            |r| r.no_cull = true,
            |r| r.gpu_split = true,
            |r| r.gpu_sync = true,
            |r| r.non_default_resolve = true,
            |r| r.non_default_layout = true,
            |r| r.vsync = true,
            |r| r.budget_overridden = true,
            |r| r.duration_overridden = true,
        ];
        for (i, set) in cases.iter().enumerate() {
            let mut run = plain_run();
            set(&mut run);
            assert_eq!(invalid_reasons(&run).len(), 1, "case {i}");
        }
    }

    #[test]
    fn a_diagnostic_run_never_reports_pass_even_with_perfect_frames() {
        // All frames timed and fast: the numbers say PASS, the in-frame resolve diagnostic says INVALID.
        let v: Vec<Sample> = (0..8)
            .map(|_| frame(0.4, 0.0, Some(0.4), Tag::Plain))
            .collect();
        let r = summarize(&v, BUDGET).expect("report");
        assert!(r.passes(BUDGET));
        let mut run = plain_run();
        run.non_default_resolve = true;
        let deciding = invalid_reasons(&run).is_empty();
        let text = r.render(BUDGET, deciding);
        assert!(text.contains("verdict       INVALID"), "{text}");
        assert!(!text.contains("verdict       PASS"), "{text}");
    }

    #[test]
    fn the_budget_is_8_ms_and_a_7_9_ms_worst_frame_passes() {
        assert_eq!(DEFAULT_BUDGET_MS, 8.0);
        let mut v: Vec<Sample> = (0..6)
            .map(|_| frame(0.5, 0.0, Some(0.5), Tag::Plain))
            .collect();
        v[2] = frame(5.9, 0.0, Some(2.0), Tag::Plain); // 7.9 ms: over the old 4 ms gate
        let r = summarize(&v, DEFAULT_BUDGET_MS).expect("report");
        assert!((r.work.expect("work").max - 7.9).abs() < 1e-9);
        assert!(
            r.render(DEFAULT_BUDGET_MS, true)
                .contains("verdict       PASS")
        );
        v[2] = frame(6.1, 0.0, Some(2.0), Tag::Plain); // 8.1 ms
        let r = summarize(&v, DEFAULT_BUDGET_MS).expect("report");
        assert!(
            r.render(DEFAULT_BUDGET_MS, true)
                .contains("verdict       FAIL")
        );
    }

    #[test]
    fn a_start_seen_before_is_never_a_new_pass() {
        // Slot used once with a broken read (end zero): its start must not come back as a
        // "new" pair once the GPU has written the end.
        let broken = Some((500, 0));
        let c = |t: [u64; 2], prev| classify_against(&t, 0, 1, 1.0, prev).0;
        assert_eq!(c([500, 800], broken), StampClass::Stale);
        assert_eq!(c([600, 700], broken), StampClass::Ok);
        // An error value in the previous end does not poison the slot for ever.
        assert_eq!(c([600, 700], Some((500, u64::MAX))), StampClass::Ok);
        assert_eq!(c([400, 450], Some((500, u64::MAX))), StampClass::Stale);
    }

    #[test]
    fn a_shortened_run_never_reports_pass() {
        // One second of script: perfect frames, the numbers say PASS, the gate says INVALID.
        let v: Vec<Sample> = (0..8)
            .map(|_| frame(0.4, 0.0, Some(0.4), Tag::Plain))
            .collect();
        let r = summarize(&v, BUDGET).expect("report");
        assert!(r.passes(BUDGET));
        let mut run = plain_run();
        run.duration_overridden = true;
        let reasons = invalid_reasons(&run);
        assert_eq!(reasons.len(), 1);
        assert!(reasons[0].contains("--duration"), "{reasons:?}");
        let text = r.render(BUDGET, reasons.is_empty());
        assert!(text.contains("verdict       INVALID") && !text.contains("verdict       PASS"));
        // The default script length decides again.
        assert!(invalid_reasons(&plain_run()).is_empty());
    }
}
