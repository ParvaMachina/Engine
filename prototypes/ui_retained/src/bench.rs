//! Scripted benchmark: scrolling, sorting, nested tooltips, typing and IME,
//! hover sweeps. The script is a pure function of the frame number, so every
//! run exercises the same interactions in the same order.

use std::time::Duration;

use crate::widgets::{Key, MAX_TIP_DEPTH, Ui};

/// Frames per script pass.
pub const PASS_FRAMES: usize = 1500;
/// Number of passes: pass 0 is cold (empty caches), pass 1 is warm.
pub const PASSES: usize = 2;
/// Frames ignored at the start of the run (window and swapchain bring-up).
pub const SETTLE_FRAMES: usize = 5;
/// The proxy gate from ADR-023 (worst frame, milliseconds); user decision
/// 2026-12-20: 8 ms.
pub const GATE_MS: f64 = 8.0;
/// Accepted ratio between the GPU clock span (first-timestamp differences,
/// converted with the reported tick period) and the CPU time span of the same
/// frames. Outside this range the tick scale is wrong and GPU times can't be trusted.
pub const GPU_SCALE_RANGE: (f64, f64) = (0.8, 1.25);

/// What a raw timestamp pair turned out to be. Only `Ok` is a measurement; every
/// other class is kept apart so a run with missing GPU times says *why*.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StampClass {
    Ok,
    /// Begin stamp 0, end stamp valid.
    StartZero,
    /// End stamp 0, begin stamp valid.
    EndZero,
    /// Both stamps 0 (the query was never written, or the driver dropped the sample).
    BothZero,
    /// A stamp is `u64::MAX` (Metal's `MTLCounterErrorValue`: the sample failed).
    ErrorValue,
    /// Both stamps valid and equal.
    Equal,
    /// End stamp before the begin stamp.
    Inverted,
    /// The tick period is zero, negative or not finite.
    BadPeriod,
    /// A well-formed pair that is not this frame's: the readback slot's query set
    /// still holds what its previous use wrote (same pair, or a pass that began
    /// before the previous pass on the slot ended). Never a measurement.
    Stale,
}

impl StampClass {
    pub const ALL: [StampClass; 9] = [
        StampClass::Ok,
        StampClass::StartZero,
        StampClass::EndZero,
        StampClass::BothZero,
        StampClass::ErrorValue,
        StampClass::Equal,
        StampClass::Inverted,
        StampClass::BadPeriod,
        StampClass::Stale,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StampClass::Ok => "geçerli",
            StampClass::StartZero => "başlangıç=0",
            StampClass::EndZero => "bitiş=0",
            StampClass::BothZero => "ikisi=0",
            StampClass::ErrorValue => "hata değeri (u64::MAX)",
            StampClass::Equal => "eşit",
            StampClass::Inverted => "ters",
            StampClass::BadPeriod => "geçersiz tick",
            StampClass::Stale => "bayat (yuvanın önceki kullanımı)",
        }
    }
}

/// Classifies a raw timestamp pair.
pub fn classify_stamps(t0: u64, t1: u64, period_ns: f64) -> StampClass {
    if !period_ns.is_finite() || period_ns <= 0.0 {
        StampClass::BadPeriod
    } else if t0 == u64::MAX || t1 == u64::MAX {
        StampClass::ErrorValue
    } else if t0 == 0 && t1 == 0 {
        StampClass::BothZero
    } else if t0 == 0 {
        StampClass::StartZero
    } else if t1 == 0 {
        StampClass::EndZero
    } else if t1 == t0 {
        StampClass::Equal
    } else if t1 < t0 {
        StampClass::Inverted
    } else {
        StampClass::Ok
    }
}

/// Like [`classify_stamps`], but also rejects a pair that is a leftover of the
/// readback slot's previous use. `prev` is the pair last accepted from the same
/// slot. The slot's query set is reused every few frames and Metal does not clear
/// it (`reset_queries` is a no-op in wgpu-hal), so a pass that wrote no stamps
/// reads back the previous frame's, which is well-formed and wrong. A genuine
/// new pass on the slot begins strictly after the previous one ended: the slot
/// is only reused after the previous frame's results were read back.
pub fn classify_against(t0: u64, t1: u64, period_ns: f64, prev: Option<(u64, u64)>) -> StampClass {
    let class = classify_stamps(t0, t1, period_ns);
    match prev {
        Some((p0, p1)) if class == StampClass::Ok && ((t0, t1) == (p0, p1) || t0 <= p1) => {
            StampClass::Stale
        }
        _ => class,
    }
}

/// GPU time of a pass from its two raw timestamps. A zero stamp (query never
/// written), an error value, an equal or backward pair, or a nonsensical tick
/// period is not a measurement: `None`, never "0 ms".
pub fn gpu_duration(t0: u64, t1: u64, period_ns: f64) -> Option<Duration> {
    (classify_stamps(t0, t1, period_ns) == StampClass::Ok)
        .then(|| Duration::from_secs_f64((t1 - t0) as f64 * period_ns * 1e-9))
}

/// What the timer knew about a frame when it was submitted (known for every
/// frame, whether or not its timestamps ever arrive).
#[derive(Clone, Copy, Debug, Default)]
pub struct SubmitInfo {
    /// Frames submitted earlier whose timestamps had not been read back yet.
    pub inflight: u8,
    /// CPU time of the submit, nanoseconds since the timer was created.
    pub submit_ns: f64,
    /// A readback slot was reserved. `false`: every slot was still in flight.
    pub slot: bool,
}

/// One timestamp readback, before it is judged.
///
/// The stamps are resolved twice: `t0`/`t1` come from the resolve encoded in the
/// frame's own command buffer, `late` from a resolve submitted separately,
/// after the frame's GPU work was known to be finished. If the first one reads
/// back zeros while the second does not, the in-frame resolve ran before the
/// pass had written its stamps.
#[derive(Clone, Copy, Debug)]
pub struct GpuRead {
    pub frame: usize,
    /// Readback slot (query set) the stamps came from; staleness is judged per slot.
    pub slot: usize,
    pub t0: u64,
    pub t1: u64,
    /// Stamps of the late resolve (`None`: that readback failed or did not run).
    pub late: Option<(u64, u64)>,
    /// CPU time between the submit and the poll that saw the result ready.
    pub ready_after: Duration,
}

/// A readback together with how each of its two resolves was judged.
#[derive(Clone, Copy, Debug)]
pub struct ReadInfo {
    pub read: GpuRead,
    pub class: StampClass,
    pub late_class: Option<StampClass>,
    /// The frame's GPU time came from the late resolve (the in-frame one was not valid).
    pub used_late: bool,
}

/// Counters the timer keeps about its own plumbing (not about frames).
#[derive(Clone, Copy, Debug, Default)]
pub struct TimerStats {
    /// Frames that got a readback slot.
    pub reserved: u32,
    /// Frames that got none (all slots busy).
    pub busy_skips: u32,
    /// `map_async` completed with an error.
    pub map_failed: u32,
}

/// Where the time between the end of one frame's measured stages and the start
/// of the next frame went. Together with `query` it explains the part of the
/// frame period that no stage timer covers.
#[derive(Clone, Copy, Debug, Default)]
pub struct GapParts {
    /// End of the frame's last stage to the return of the `RedrawRequested`
    /// handler: bookkeeping (`record`, `request_redraw`) and drops of the
    /// frame's GPU objects (view, encoder buffers).
    pub tail: Duration,
    /// Other window events handled before the next redraw.
    pub events: Duration,
    /// `about_to_wait` body.
    pub about: Duration,
    /// Handler return to next handler start, minus the two above: winit
    /// internals, autorelease-pool drain, run-loop wake-up latency.
    pub os_loop: Duration,
    /// Next `RedrawRequested` handler start to the frame's start `t0`.
    pub pre: Duration,
}

impl GapParts {
    pub fn total(&self) -> Duration {
        self.tail + self.events + self.about + self.os_loop + self.pre
    }

    fn named(&self) -> [(&'static str, Duration); 5] {
        [
            ("kuyruk", self.tail),
            ("olaylar", self.events),
            ("about", self.about),
            ("döngü/OS", self.os_loop),
            ("giriş", self.pre),
        ]
    }
}

/// Time spent in each stage of one frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stages {
    /// Scripted input (what real events would cost).
    pub script: Duration,
    /// Table rebind, scroll offset, tooltip placement, status line.
    pub update: Duration,
    pub layout: Duration,
    /// Tree walk, shaping, glyph raster and atlas upload, instance building.
    pub paint: Duration,
    /// `get_current_texture` (waits for a free drawable).
    pub acquire: Duration,
    /// Buffer upload, encoding and `queue.submit`.
    pub submit: Duration,
    pub present: Duration,
    /// IME cursor-area calls to the window system (only while the field has focus).
    pub ime: Duration,
    /// GPU timestamp readback (poll + collect). Measurement overhead, reported
    /// on its own and excluded from the sum of `Stages::cpu_work`; the gate's
    /// `Bench::cpu_work` (period minus `acquire`) still includes it.
    pub query: Duration,
    /// `--gpu-sync` only: wait for the frame's GPU work to finish so no other
    /// frame is in flight. Like `acquire`, a wait and not work: excluded from
    /// `cpu_work`.
    pub sync: Duration,
}

impl Stages {
    /// CPU work of the frame: everything except the drawable wait (`acquire`)
    /// and the timestamp readback. `submit` and `present` are included, so a
    /// blocking wait inside them shows up as work (and in their own columns).
    pub fn cpu_work(&self) -> Duration {
        self.script + self.update + self.layout + self.paint + self.submit + self.present + self.ime
    }

    fn named(&self) -> [(&'static str, Duration); 10] {
        [
            ("script", self.script),
            ("update", self.update),
            ("layout", self.layout),
            ("paint", self.paint),
            ("acquire", self.acquire),
            ("submit", self.submit),
            ("present", self.present),
            ("ime", self.ime),
            ("query", self.query),
            ("gpu_bekleme", self.sync),
        ]
    }
}

/// Conditions under which the measurement counts. Any violation makes the
/// verdict `INVALID` instead of `PASS`/`FAIL`.
#[derive(Clone, Debug)]
pub struct Validity {
    /// Smallest logical window size seen while frames were measured.
    pub min_logical: Option<(f64, f64)>,
    pub max_logical: Option<(f64, f64)>,
    /// `ScaleFactorChanged` events after the measured run started.
    pub scale_changes: u32,
    /// Frames skipped because no surface texture could be acquired.
    pub skipped: u32,
    /// Resizes after the measured run started.
    pub resizes: u32,
    /// The adapter is a CPU/software rasterizer.
    pub software_adapter: bool,
    /// The user cancelled the run (Esc).
    pub cancelled: bool,
    /// The adapter/device provides GPU timestamp queries. Without them the GPU
    /// time cannot be measured and the verdict is INVALID.
    pub gpu_supported: bool,
    /// Logical size the gate is defined for.
    pub required: (f64, f64),
}

impl Validity {
    fn new(required: (f64, f64)) -> Self {
        Self {
            min_logical: None,
            max_logical: None,
            scale_changes: 0,
            skipped: 0,
            resizes: 0,
            software_adapter: false,
            cancelled: false,
            gpu_supported: true,
            required,
        }
    }

    /// Reasons the run is invalid; empty when the conditions held.
    pub fn problems(&self) -> Vec<String> {
        let mut p = Vec::new();
        if self.cancelled {
            p.push("çalışma kullanıcı tarafından iptal edildi (Esc)".to_string());
        }
        match self.min_logical {
            None => p.push("hiç kare ölçülmedi".to_string()),
            Some((w, h)) => {
                if w + 0.5 < self.required.0 || h + 0.5 < self.required.1 {
                    p.push(format!(
                        "pencere {w:.0}x{h:.0} mantıksal px; gereken {:.0}x{:.0}",
                        self.required.0, self.required.1
                    ));
                }
            }
        }
        if self.min_logical != self.max_logical {
            p.push("pencere boyutu ölçüm sırasında değişti".to_string());
        }
        if self.scale_changes > 0 {
            p.push(format!(
                "{} ölçek değişikliği (Ui sıfırlandı)",
                self.scale_changes
            ));
        }
        if self.resizes > 0 {
            p.push(format!("{} yeniden boyutlandırma", self.resizes));
        }
        if self.skipped > 0 {
            p.push(format!("{} kare atlandı (surface alınamadı)", self.skipped));
        }
        if self.software_adapter {
            p.push("adapter yazılım (CPU) rasterleştiricisi".to_string());
        }
        p
    }
}

/// Final decision of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail,
    Invalid,
    /// A diagnosis run (`--gpu-sync`): informative only, never a gate result.
    Diagnostic,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Pass => "PASS",
            Verdict::Fail => "FAIL",
            Verdict::Invalid => "INVALID",
            Verdict::Diagnostic => "DIAG",
        }
    }
}

/// One measured frame.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    /// Position in the run (index into the GPU results).
    pub index: usize,
    pub pass: usize,
    pub frame: usize,
    /// Time from this frame's start to the next frame's start (information only).
    pub period: Duration,
    /// Time from frame start to the end of `present`, `acquire` included
    /// (information only).
    pub cpu: Duration,
    pub stages: Stages,
    /// Where the time after this frame's stages went (filled when the next frame starts).
    pub gap: GapParts,
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Which part of the script a frame belongs to.
pub fn phase_name(frame: usize) -> &'static str {
    match frame {
        0..400 => "kaydırma",
        400..640 => "sıralama",
        640..1000 => "tooltip",
        1000..1300 => "metin girişi",
        _ => "hover süpürme",
    }
}

/// Applies the scripted interaction for `frame` (0-based inside a pass).
pub fn script(frame: usize, ui: &mut Ui) {
    let s = ui.scale;
    let (w, h) = ui.size;
    ui.time_ms = frame as f64 * (1000.0 / 60.0);
    match frame {
        0..400 => ui.scroll_by(40.0 * s),
        400..640 => {
            ui.scroll_by(-40.0 * s);
            if frame.is_multiple_of(20) {
                let col = ((frame - 400) / 20) % 6;
                let (x, y) = ui.header_center(col);
                ui.pointer_moved(x, y);
                ui.pointer_pressed(x, y);
                ui.pointer_moved(x, y + 400.0 * s);
            }
        }
        640..1000 => {
            ui.scroll_by(12.0 * s);
            tooltip_step((frame - 640) % 120, ui, w, h);
        }
        1000..1300 => {
            ui.scroll_by(6.0 * s);
            input_step(frame - 1000, ui);
        }
        _ => {
            // Fast alternating scroll with the pointer sweeping across rows.
            let phase = (frame - 1300) / 50;
            let dy = if phase.is_multiple_of(2) { 90.0 } else { -90.0 };
            ui.scroll_by(dy * s);
            let t = (frame - 1300) as f32;
            let x = w * (0.1 + 0.6 * ((t * 0.07).sin() * 0.5 + 0.5));
            let y = h * (0.25 + 0.6 * ((t * 0.11).cos() * 0.5 + 0.5));
            ui.pointer_moved(x, y);
        }
    }
}

/// One 120-frame tooltip cycle: open three levels, lock the deepest, move
/// inside it, dismiss; then open and abandon an unlocked one.
fn tooltip_step(t: usize, ui: &mut Ui, w: f32, h: f32) {
    match t {
        0 => {
            let (x, y) = ui.header_center(1);
            ui.pointer_moved(x, y);
        }
        8 | 16 => {
            let depth = if t == 8 { 1 } else { 2 };
            if let Some((x, y)) = ui.tip_more_center(depth) {
                ui.pointer_moved(x, y);
            }
        }
        24 => {
            if let Some(r) = ui.tip_rect(MAX_TIP_DEPTH) {
                let (x, y) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
                ui.pointer_moved(x, y);
                ui.pointer_pressed(x, y);
            }
        }
        32..=64 if t.is_multiple_of(4) => {
            if let Some(r) = ui.tip_rect(MAX_TIP_DEPTH) {
                let k = (t - 32) as f32 / 32.0;
                ui.pointer_moved(
                    r.x + r.w * (0.15 + 0.7 * k),
                    r.y + r.h * (0.25 + 0.6 * (1.0 - k)),
                );
            }
        }
        72 => ui.pointer_moved(w * 0.5, h * 0.85),
        80 => {
            ui.pointer_moved(w * 0.5, h * 0.85);
            ui.pointer_pressed(w * 0.5, h * 0.85);
        }
        88 => {
            let (x, y) = ui.header_center(3);
            ui.pointer_moved(x, y);
        }
        96 => ui.pointer_moved(w * 0.5, h * 0.85),
        _ => {}
    }
}

/// Typing, IME composition and editing, one event every 10 frames.
fn input_step(t: usize, ui: &mut Ui) {
    match t {
        0 => {
            let (x, y) = ui.field_center();
            ui.pointer_moved(x, y);
            ui.pointer_pressed(x, y);
        }
        10 => ui.key_text("İ"),
        20 => ui.key_text("s"),
        30 => ui.key_text("t"),
        50 => ui.key(Key::Backspace, false),
        60 => ui.key(Key::Backspace, false),
        70 => ui.key(Key::Backspace, false),
        // IME: preedit "a", then the user converts it and commits "ğ".
        90 => ui.ime_preedit("a", Some((1, 1))),
        100 => ui.ime_preedit("ağ", Some((3, 3))),
        110 => ui.ime_commit("ağ"),
        130 => ui.key(Key::Left, false),
        140 => ui.key(Key::Right, true),
        150 => ui.key(Key::SelectAll, false),
        160 => ui.key_text("ş"),
        180 => ui.key(Key::Backspace, false),
        200 => ui.key_text("ü"),
        220 => ui.key(Key::SelectAll, false),
        230 => ui.key(Key::Backspace, false),
        _ => {}
    }
}

/// Collected samples and the final report.
pub struct Bench {
    pub samples: Vec<Sample>,
    pub total_frames: usize,
    pub validity: Validity,
    /// Whether validity conditions are enforced (the window benchmark) or not
    /// (the windowless `--cpu-bench`).
    enforce: bool,
    /// Frame index whose script already ran (a skipped frame is retried
    /// without applying its script a second time).
    applied: Option<usize>,
    /// GPU time of each frame (render pass, from timestamp queries), by frame
    /// index; arrives a few frames after the frame was submitted.
    gpu: Vec<Option<(Duration, f64)>>,
    /// Submit-time facts per frame index (timer present only).
    submits: Vec<Option<SubmitInfo>>,
    /// Every timestamp readback with its classification, per frame index.
    reads: Vec<Option<ReadInfo>>,
    /// Per readback slot: the stamp pair last accepted as a measurement (the
    /// reference for telling a stale leftover from a new pass).
    slot_last: Vec<Option<(u64, u64)>>,
    /// The timer's own plumbing counters.
    pub timer_stats: TimerStats,
    /// GPU tick period in ns (set by the app; 1.0 on Apple silicon).
    pub timer_period_ns: f64,
    /// `--gpu-sync`: one frame in flight at a time (the wait is excluded from
    /// CPU work). Printed in the result line; the definition of the gate is unchanged.
    pub sync_mode: bool,
}

/// Per-frame GPU facts derived from several frames (see `Bench::derive_gpu`).
#[derive(Clone, Copy, Debug, Default)]
struct GpuDerived {
    /// Queue delay of the pass, ms.
    queue_ms: Option<f64>,
    /// Gap (ms) to the nearest earlier measured pass and how many frames back.
    gap: Option<(f64, usize)>,
}

/// One column of the gap breakdown: a name's value for a sample, in ms.
type GapColumn<'a> = Box<dyn Fn(&Sample) -> f64 + 'a>;

/// Aggregated numbers for one slice of samples (milliseconds).
#[derive(Clone, Copy, Debug)]
pub struct Summary {
    pub frames: usize,
    pub mean: f64,
    pub p50: f64,
    pub p99: f64,
    pub max: f64,
    pub over_gate: usize,
}

fn summarize(mut values: Vec<f64>) -> Summary {
    if values.is_empty() {
        return Summary {
            frames: 0,
            mean: 0.0,
            p50: 0.0,
            p99: 0.0,
            max: 0.0,
            over_gate: 0,
        };
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let n = values.len();
    let at = |q: f64| values[((n as f64 * q).ceil() as usize).clamp(1, n) - 1];
    Summary {
        frames: values.len(),
        mean: values.iter().sum::<f64>() / n as f64,
        p50: at(0.50),
        p99: at(0.99),
        max: values.last().copied().unwrap_or(0.0),
        over_gate: values.iter().filter(|&&v| v > GATE_MS).count(),
    }
}

impl Bench {
    /// `required` is the logical window size the gate is defined for;
    /// `enforce` makes violations produce an `INVALID` verdict.
    pub fn new(required: (f64, f64), enforce: bool) -> Self {
        Self {
            samples: Vec::new(),
            total_frames: 0,
            validity: Validity::new(required),
            enforce,
            applied: None,
            gpu: Vec::new(),
            submits: Vec::new(),
            reads: Vec::new(),
            slot_last: Vec::new(),
            timer_stats: TimerStats::default(),
            timer_period_ns: 1.0,
            sync_mode: false,
        }
    }

    /// Runs the script for the next frame; returns `false` when finished.
    /// Calling it again for a frame that was skipped does not re-run the script.
    pub fn step(&mut self, ui: &mut Ui) -> bool {
        if self.total_frames >= PASSES * PASS_FRAMES {
            return false;
        }
        if self.applied == Some(self.total_frames) {
            return true;
        }
        let frame = self.total_frames % PASS_FRAMES;
        if frame == 0 && self.total_frames > 0 {
            ui.reset_interaction();
        }
        script(frame, ui);
        self.applied = Some(self.total_frames);
        true
    }

    /// Notes the logical window size of a frame that was rendered.
    pub fn observe_size(&mut self, w: f64, h: f64) {
        let v = &mut self.validity;
        v.min_logical = Some(match v.min_logical {
            Some((mw, mh)) => (mw.min(w), mh.min(h)),
            None => (w, h),
        });
        v.max_logical = Some(match v.max_logical {
            Some((mw, mh)) => (mw.max(w), mh.max(h)),
            None => (w, h),
        });
    }

    /// Stores the GPU time of frame `index` (global frame number) and the GPU
    /// clock time (ns) at which its pass began.
    pub fn set_gpu(&mut self, index: usize, d: Duration, start_ns: f64) {
        if self.gpu.len() <= index {
            self.gpu.resize(index + 1, None);
        }
        self.gpu[index] = Some((d, start_ns));
    }

    /// Notes what the timer knew when frame `index` was submitted.
    pub fn set_submit(&mut self, index: usize, info: SubmitInfo) {
        if self.submits.len() <= index {
            self.submits.resize(index + 1, None);
        }
        self.submits[index] = Some(info);
    }

    /// Judges one timestamp readback: stores it with its classes and, when a
    /// resolve gave a real measurement (the in-frame one first, else the late
    /// one), the GPU time of the frame.
    pub fn set_read(&mut self, r: GpuRead, period_ns: f64) {
        if self.slot_last.len() <= r.slot {
            self.slot_last.resize(r.slot + 1, None);
        }
        let prev = self.slot_last[r.slot];
        // Both resolves are judged against the slot's previous use, never against
        // each other: a stale pair must not be rescued by the other resolve.
        let class = classify_against(r.t0, r.t1, period_ns, prev);
        let late_class = r.late.map(|(a, b)| classify_against(a, b, period_ns, prev));
        let mut used_late = false;
        let mut accepted = None;
        if class == StampClass::Ok {
            if let Some(d) = gpu_duration(r.t0, r.t1, period_ns) {
                self.set_gpu(r.frame, d, r.t0 as f64 * period_ns);
                accepted = Some((r.t0, r.t1));
            }
        } else if late_class == Some(StampClass::Ok)
            && let Some((a, b)) = r.late
            && let Some(d) = gpu_duration(a, b, period_ns)
        {
            used_late = true;
            self.set_gpu(r.frame, d, a as f64 * period_ns);
            accepted = Some((a, b));
        }
        if accepted.is_some() {
            self.slot_last[r.slot] = accepted;
        }
        if self.reads.len() <= r.frame {
            self.reads.resize(r.frame + 1, None);
        }
        self.reads[r.frame] = Some(ReadInfo {
            read: r,
            class,
            late_class,
            used_late,
        });
    }

    /// Measured frames whose GPU pass began before the pass of an earlier measured
    /// frame. Frames of one queue start in submission order, so a timestamp that
    /// goes backwards is not from this frame's pass (a leftover the per-slot
    /// check could not see, such as a slot's very first use).
    pub fn gpu_out_of_order(&self) -> usize {
        let mut last = f64::NEG_INFINITY;
        let mut n = 0;
        for s in self.gate_samples() {
            if let Some((_, start)) = self.gpu.get(s.index).copied().flatten() {
                if start < last {
                    n += 1;
                } else {
                    last = start;
                }
            }
        }
        n
    }

    /// Fills in where the time after the previous frame went (see [`GapParts`]).
    pub fn set_gap(&mut self, gap: GapParts) {
        if let Some(last) = self.samples.last_mut() {
            last.gap = gap;
        }
    }

    fn gpu_of(&self, s: &Sample) -> Option<Duration> {
        self.gpu.get(s.index).copied().flatten().map(|(d, _)| d)
    }

    /// CPU work of a frame, read conservatively: the frame period minus the
    /// drawable wait (and, in `--gpu-sync`, the GPU wait). Anything the stage
    /// timers do not cover (event loop, window system, instrumentation) stays
    /// in; it is shown separately as `unaccounted` and itemised in the gap
    /// breakdown. Never below the sum of the stage timers.
    fn cpu_work(&self, s: &Sample) -> Duration {
        s.period
            .saturating_sub(s.stages.acquire)
            .saturating_sub(s.stages.sync)
            .max(s.stages.cpu_work())
    }

    /// Time inside the frame period that no stage timer accounts for (information).
    fn unaccounted(&self, s: &Sample) -> Duration {
        self.cpu_work(s).saturating_sub(s.stages.cpu_work())
    }

    /// Work time of a frame: CPU work (period minus `acquire`) plus its GPU
    /// time. A frame without a GPU sample counts its CPU work only; that is an
    /// INVALID run.
    fn work(&self, s: &Sample) -> Duration {
        self.cpu_work(s) + self.gpu_of(s).unwrap_or_default()
    }

    /// Measured frames (both passes, after the settle frames) without a GPU time.
    pub fn gpu_missing(&self) -> usize {
        self.gate_samples()
            .filter(|s| self.gpu_of(s).is_none())
            .count()
    }

    /// GPU clock span divided by CPU time span over the measured frames. A
    /// ratio near 1 shows the tick period is right; `None` without enough data.
    pub fn gpu_scale_ratio(&self) -> Option<f64> {
        let timed: Vec<(usize, f64)> = self
            .gate_samples()
            .filter_map(|s| {
                self.gpu
                    .get(s.index)
                    .copied()
                    .flatten()
                    .map(|(_, t)| (s.index, t))
            })
            .collect();
        let (first, last) = (timed.first()?, timed.last()?);
        if last.0 < first.0 + 100 {
            return None;
        }
        let gpu_span_ms = (last.1 - first.1) * 1e-6;
        let cpu_span_ms: f64 = self.samples[first.0..last.0]
            .iter()
            .map(|s| ms(s.period))
            .sum();
        (cpu_span_ms > 0.0 && gpu_span_ms > 0.0).then(|| gpu_span_ms / cpu_span_ms)
    }

    /// Reasons the run is invalid, including GPU timing.
    pub fn problems(&self) -> Vec<String> {
        let mut p = self.validity.problems();
        if !self.validity.gpu_supported {
            p.push(
                "GPU süresi ölçülemiyor: adapter TIMESTAMP_QUERY özelliğini sunmuyor".to_string(),
            );
        } else if self.enforce {
            if self.gpu_missing() > 0 {
                p.push(format!(
                    "{} karede GPU süresi alınamadı (zaman damgası okunamadı ya da geçersiz)",
                    self.gpu_missing()
                ));
            }
            if self.gpu_out_of_order() > 0 {
                p.push(format!(
                    "{} karede GPU pass başlangıcı önceki bir karenin gerisinde (zaman damgası bu kareye ait değil)",
                    self.gpu_out_of_order()
                ));
            }
            match self.gpu_scale_ratio() {
                Some(r) if r >= GPU_SCALE_RANGE.0 && r <= GPU_SCALE_RANGE.1 => {}
                Some(r) => p.push(format!(
                    "GPU zaman ölçeği tutarsız: GPU/CPU süre oranı {r:.3}, kabul {:.2}-{:.2}",
                    GPU_SCALE_RANGE.0, GPU_SCALE_RANGE.1
                )),
                None => p.push("GPU zaman ölçeği doğrulanamadı (yetersiz örnek)".to_string()),
            }
        }
        p
    }

    /// PASS/FAIL from the worst frame WORK time over BOTH passes (CPU work
    /// without `acquire` + GPU time), or INVALID when a validity condition was
    /// violated.
    ///
    /// A `--gpu-sync` run is a diagnosis, not a gate measurement: its frames are
    /// timed under a different condition (one frame in flight, the GPU wait taken
    /// out of the work time). It never gets `PASS`/`FAIL`, whatever the numbers.
    pub fn verdict(&self) -> Verdict {
        if self.sync_mode {
            Verdict::Diagnostic
        } else if self.enforce && !self.problems().is_empty() {
            Verdict::Invalid
        } else if self.gate_value() <= GATE_MS {
            Verdict::Pass
        } else {
            Verdict::Fail
        }
    }

    /// Records the finished frame (`period` is filled in by the next frame).
    pub fn record(&mut self, cpu: Duration, stages: Stages) {
        let pass = self.total_frames / PASS_FRAMES;
        let frame = self.total_frames % PASS_FRAMES;
        self.samples.push(Sample {
            index: self.total_frames,
            pass,
            frame,
            period: cpu,
            cpu,
            stages,
            gap: GapParts::default(),
        });
        self.total_frames += 1;
    }

    /// Overwrites the period of the previous frame once the next one starts.
    pub fn set_period(&mut self, period: Duration) {
        if let Some(last) = self.samples.last_mut() {
            last.period = period;
        }
    }

    pub fn done(&self) -> bool {
        self.total_frames >= PASSES * PASS_FRAMES
    }

    fn pass_samples(&self, pass: usize) -> impl Iterator<Item = &Sample> {
        self.samples
            .iter()
            .filter(move |s| s.pass == pass && !(pass == 0 && s.frame < SETTLE_FRAMES))
    }

    /// Every measured frame the gate looks at: both passes, minus the settle frames.
    fn gate_samples(&self) -> impl Iterator<Item = &Sample> {
        (0..PASSES).flat_map(|p| self.pass_samples(p))
    }

    fn series(&self, pass: usize, f: impl Fn(&Sample) -> Duration) -> Summary {
        summarize(self.pass_samples(pass).map(|s| ms(f(s))).collect())
    }

    /// Per-pass summary of the work time (the gated quantity).
    pub fn work_summary(&self, pass: usize) -> Summary {
        self.series(pass, |s| self.work(s))
    }

    /// Worst frame work time over both passes (CPU work without `acquire` +
    /// GPU): the number the gate (`GATE_MS`) applies to.
    pub fn gate_value(&self) -> f64 {
        self.worst_work_frame().map_or(0.0, |s| ms(self.work(s)))
    }

    /// The worst measured frame by work time, over both passes.
    fn worst_work_frame(&self) -> Option<&Sample> {
        self.gate_samples().max_by_key(|s| self.work(s))
    }

    /// Per frame index: `(queue delay ms, gap to the nearest earlier measured
    /// pass ms and how many frames back it was)`. Queue delay is the GPU pass
    /// start minus the CPU submit time, relative to the best (smallest) such lag
    /// in the same 128-frame block, so the unknown GPU/CPU clock offset and its
    /// slow drift drop out. A negative gap means this pass began before the
    /// earlier one finished (frames overlapped on the GPU).
    fn derive_gpu(&self) -> Vec<GpuDerived> {
        const BLOCK: usize = 128;
        let n = self.samples.len();
        let lag = |i: usize| -> Option<f64> {
            let (_, start) = self.gpu.get(i).copied().flatten()?;
            let sub = self.submits.get(i).copied().flatten()?;
            Some(start - sub.submit_ns)
        };
        let mut base: Vec<f64> = vec![f64::INFINITY; n / BLOCK + 1];
        for i in 0..n {
            if let Some(l) = lag(i) {
                base[i / BLOCK] = base[i / BLOCK].min(l);
            }
        }
        let mut out = vec![GpuDerived::default(); n];
        let mut last: Option<(usize, f64)> = None;
        for i in 0..n {
            let Some((d, start)) = self.gpu.get(i).copied().flatten() else {
                continue;
            };
            if let Some(l) = lag(i) {
                out[i].queue_ms = Some((l - base[i / BLOCK]) * 1e-6);
            }
            if let Some((j, end)) = last
                && i - j <= 8
            {
                out[i].gap = Some(((start - end) * 1e-6, i - j));
            }
            last = Some((i, start + d.as_secs_f64() * 1e9));
        }
        out
    }

    /// One-line GPU facts about a frame, for the worst-frame lists.
    fn gpu_note(&self, s: &Sample, derived: &[GpuDerived]) -> String {
        let inflight = self
            .submits
            .get(s.index)
            .copied()
            .flatten()
            .map_or_else(|| "?".to_string(), |i| i.inflight.to_string());
        match self.reads.get(s.index).copied().flatten() {
            None => format!("damga: okunmadı | uçuşta {inflight}"),
            Some(i) if self.gpu_of(s).is_none() => format!(
                "damga: kare içi {} (t0={} t1={}), geç çözümleme {} | uçuşta {inflight} | hazır {:.3}",
                i.class.label(),
                i.read.t0,
                i.read.t1,
                i.late_class.map_or("yok", StampClass::label),
                ms(i.read.ready_after)
            ),
            Some(i) => {
                let d = derived.get(s.index).copied().unwrap_or_default();
                let (q, g) = (d.queue_ms, d.gap);
                format!(
                    "gpu kaynak {} | kuyruk gecikmesi {} | önceki geçerli pass'e göre {} | uçuşta {inflight} | hazır {:.3}",
                    if i.used_late {
                        "geç çözümleme"
                    } else {
                        "kare içi"
                    },
                    q.map_or("?".to_string(), |v| format!("{v:.3}")),
                    g.map_or("yok".to_string(), |(v, back)| format!(
                        "{v:.3} ({back} kare önce)"
                    )),
                    ms(i.read.ready_after)
                )
            }
        }
    }

    /// Itemised "unaccounted" time and the worst frames by it, for one pass.
    fn gap_report(&self, pass: usize) -> String {
        let mut out = String::new();
        out.push_str("  aşamasız süre dökümü (ms ortalama / p99 / en büyük; boşluk bir önceki karenin sonundan bu karenin başına):\n");
        let rows: [(&str, GapColumn<'_>); 7] = [
            ("sorgu (query)", Box::new(|s| ms(s.stages.query))),
            ("kuyruk (kare sonu)", Box::new(|s| ms(s.gap.tail))),
            ("diğer olaylar", Box::new(|s| ms(s.gap.events))),
            ("about_to_wait", Box::new(|s| ms(s.gap.about))),
            ("döngü/OS", Box::new(|s| ms(s.gap.os_loop))),
            ("giriş", Box::new(|s| ms(s.gap.pre))),
            (
                "kalan",
                Box::new(|s| ms(self.unaccounted(s)) - ms(s.stages.query) - ms(s.gap.total())),
            ),
        ];
        for (name, f) in &rows {
            let sm = summarize(self.pass_samples(pass).map(f).collect());
            out.push_str(&format!(
                "    {name:<19} {:.3} / {:.3} / {:.3}\n",
                sm.mean, sm.p99, sm.max
            ));
        }
        let mut by_gap: Vec<&Sample> = self.pass_samples(pass).collect();
        by_gap.sort_by_key(|s| std::cmp::Reverse(self.unaccounted(s)));
        out.push_str("  aşamasız süresi en büyük 3 kare:\n");
        for s in by_gap.iter().take(3) {
            let parts: Vec<String> = s
                .gap
                .named()
                .iter()
                .map(|(n, d)| format!("{n} {:.3}", ms(*d)))
                .collect();
            out.push_str(&format!(
                "    #{} ({}) aşamasız {:.3} = query {:.3} + {} | period {:.3} acquire {:.3}\n",
                s.frame,
                phase_name(s.frame),
                ms(self.unaccounted(s)),
                ms(s.stages.query),
                parts.join("  "),
                ms(s.period),
                ms(s.stages.acquire)
            ));
        }
        out
    }

    /// Whether the GPU timer ran at all (there is something to diagnose).
    fn gpu_supported_diag(&self) -> bool {
        !self.submits.is_empty()
    }

    /// Why GPU times are missing, and whether the ones that exist are inflated
    /// by frames queueing behind each other. Facts only; no verdict depends on it.
    fn gpu_diag_report(&self) -> String {
        let samples: Vec<&Sample> = self.gate_samples().collect();
        let mut out = String::new();
        out.push_str(&format!(
            "GPU zaman damgası teşhisi ({} ölçülen kare{}):\n",
            samples.len(),
            if self.sync_mode {
                ", --gpu-sync: kare başına tek uçuş"
            } else {
                ""
            }
        ));
        let count_classes = |pick: &dyn Fn(&ReadInfo) -> Option<StampClass>| -> String {
            let mut counts = [0usize; StampClass::ALL.len()];
            let mut none = 0usize;
            for s in &samples {
                match self
                    .reads
                    .get(s.index)
                    .copied()
                    .flatten()
                    .and_then(|i| pick(&i))
                {
                    Some(c) => {
                        let k = StampClass::ALL.iter().position(|x| *x == c).unwrap_or(0);
                        counts[k] += 1;
                    }
                    None => none += 1,
                }
            }
            let mut parts: Vec<String> = StampClass::ALL
                .iter()
                .zip(counts)
                .filter(|(c, n)| **c == StampClass::Ok || *n > 0)
                .map(|(c, n)| format!("{} {n}", c.label()))
                .collect();
            parts.push(format!("yok/okunmadı {none}"));
            parts.join(" | ")
        };
        out.push_str(&format!(
            "  kare içi çözümleme (resolve aynı command buffer'da): {}\n",
            count_classes(&|i| Some(i.class))
        ));
        out.push_str(&format!(
            "  geç çözümleme (kare bitince ayrı submit):            {}\n",
            count_classes(&|i| i.late_class)
        ));
        let late_used = samples
            .iter()
            .filter(|s| {
                self.reads
                    .get(s.index)
                    .copied()
                    .flatten()
                    .is_some_and(|i| i.used_late)
            })
            .count();
        let both: Vec<f64> = samples
            .iter()
            .filter_map(|s| {
                let i = self.reads.get(s.index).copied().flatten()?;
                let (a, b) = i.read.late?;
                let p = self.timer_period_ns;
                if i.class != StampClass::Ok || i.late_class != Some(StampClass::Ok) {
                    return None;
                }
                let d0 = gpu_duration(i.read.t0, i.read.t1, p)?;
                let d1 = gpu_duration(a, b, p)?;
                Some((ms(d0) - ms(d1)).abs())
            })
            .collect();
        let diff = summarize(both);
        out.push_str(&format!(
            "  GPU süresi kaynağı: geç çözümlemeden {late_used} kare | iki kaynağın da geçerli olduğu {} karede |fark| ort {:.4} max {:.4} ms\n",
            diff.frames, diff.mean, diff.max
        ));
        out.push_str(&format!(
            "  pass başlangıcı geriye giden kare (sıra dışı): {}\n",
            self.gpu_out_of_order()
        ));
        let t = self.timer_stats;
        out.push_str(&format!(
            "  zamanlayıcı (tüm koşu): yuva ayrılan {} | yuva dolu (atlanan) {} | map hatası {}\n",
            t.reserved, t.busy_skips, t.map_failed
        ));
        let bad: Vec<&&Sample> = samples
            .iter()
            .filter(|s| {
                self.gpu_of(s).is_none() && self.reads.get(s.index).copied().flatten().is_some()
            })
            .take(5)
            .collect();
        for s in bad {
            if let Some(i) = self.reads.get(s.index).copied().flatten() {
                out.push_str(&format!(
                    "  geçersiz örnek: pass {} kare #{} -> kare içi {} (t0={} t1={}), geç {}{}\n",
                    s.pass,
                    s.frame,
                    i.class.label(),
                    i.read.t0,
                    i.read.t1,
                    i.late_class.map_or("yok", StampClass::label),
                    i.read
                        .late
                        .map_or(String::new(), |(a, b)| format!(" (t0={a} t1={b})"))
                ));
            }
        }
        // Valid versus the rest: what do the frames that got a time have in common?
        let derived = self.derive_gpu();
        let is_ok = |s: &&Sample| self.gpu_of(s).is_some();
        let (ok, missing): (Vec<&Sample>, Vec<&Sample>) =
            samples.iter().copied().partition(|s| is_ok(s));
        let inflight_of = |s: &Sample| {
            self.submits
                .get(s.index)
                .copied()
                .flatten()
                .map_or(0.0, |i| f64::from(i.inflight))
        };
        let ready_of = |s: &Sample| {
            self.reads
                .get(s.index)
                .copied()
                .flatten()
                .map_or(0.0, |i| ms(i.read.ready_after))
        };
        let group = |name: &str, g: &[&Sample]| {
            let period = summarize(g.iter().map(|s| ms(s.period)).collect());
            let cpu = summarize(g.iter().map(|s| ms(self.cpu_work(s))).collect());
            let inf = summarize(g.iter().map(|s| inflight_of(s)).collect());
            let rdy = summarize(g.iter().map(|s| ready_of(s)).collect());
            format!(
                "  {name:<22} {:>5} kare | period p50 {:.3} | cpu işi p50 {:.3} | uçuşta ort {:.2} p50 {:.0} | hazır gecikmesi p50 {:.3} p99 {:.3}\n",
                g.len(),
                period.p50,
                cpu.p50,
                inf.mean,
                inf.p50,
                rdy.p50,
                rdy.p99
            )
        };
        out.push_str(&group("GPU süresi alınan", &ok));
        out.push_str(&group("GPU süresi alınamayan", &missing));
        out.push_str(
            "  uçuştaki kare sayısına göre (submit anında; geçerli oranı ve GPU süresi ms):\n",
        );
        for k in 0..=4u8 {
            let g: Vec<&&Sample> = samples
                .iter()
                .filter(|s| {
                    let n = self
                        .submits
                        .get(s.index)
                        .copied()
                        .flatten()
                        .map(|i| i.inflight);
                    match n {
                        Some(n) => {
                            if k == 4 {
                                n >= 4
                            } else {
                                n == k
                            }
                        }
                        None => false,
                    }
                })
                .collect();
            if g.is_empty() {
                continue;
            }
            let gv: Vec<f64> = g.iter().filter_map(|s| self.gpu_of(s).map(ms)).collect();
            let sm = summarize(gv.clone());
            out.push_str(&format!(
                "    uçuşta {}{}: {:>5} kare, geçerli {:>5.1}% | gpu ort {:.3} p50 {:.3} p99 {:.3} max {:.3}\n",
                k,
                if k == 4 { "+" } else { "" },
                g.len(),
                100.0 * gv.len() as f64 / g.len() as f64,
                sm.mean, sm.p50, sm.p99, sm.max
            ));
        }
        out.push_str("  faz bazında geçerli oran:\n");
        for name in [
            "kaydırma",
            "sıralama",
            "tooltip",
            "metin girişi",
            "hover süpürme",
        ] {
            let g: Vec<&&Sample> = samples
                .iter()
                .filter(|s| phase_name(s.frame) == name)
                .collect();
            if g.is_empty() {
                continue;
            }
            let k = g.iter().filter(|s| self.gpu_of(s).is_some()).count();
            out.push_str(&format!(
                "    {name:<14} {:>5.1}% ({k}/{})\n",
                100.0 * k as f64 / g.len() as f64,
                g.len()
            ));
        }
        out.push_str("  GPU süresine göre kuyruk (geçerli kareler; kuyruk gecikmesi = pass başlangıcı − CPU submit, blok içi en iyiye göre ms; çakışma = önceki geçerli pass bitmeden başlama):\n");
        for (name, lo, hi) in [
            ("<= 0.5 ms", 0.0, 0.5),
            ("0.5-1 ms", 0.5, 1.0),
            ("1-2 ms", 1.0, 2.0),
            ("> 2 ms", 2.0, f64::INFINITY),
        ] {
            let g: Vec<&&Sample> = ok
                .iter()
                .filter(|s| {
                    let d = self.gpu_of(s).map_or(0.0, ms);
                    d > lo && d <= hi
                })
                .collect();
            if g.is_empty() {
                continue;
            }
            let q = summarize(
                g.iter()
                    .filter_map(|s| derived.get(s.index).and_then(|d| d.queue_ms))
                    .collect(),
            );
            let gaps: Vec<f64> = g
                .iter()
                .filter_map(|s| derived.get(s.index).and_then(|d| d.gap).map(|x| x.0))
                .collect();
            let overlap = gaps.iter().filter(|v| **v < 0.0).count();
            let inf = summarize(g.iter().map(|s| inflight_of(s)).collect());
            out.push_str(&format!(
                "    {name:<10} {:>5} kare | uçuşta ort {:.2} | kuyruk gecikmesi ort {:.3} p99 {:.3} | çakışma {}/{}\n",
                g.len(), inf.mean, q.mean, q.p99, overlap, gaps.len()
            ));
        }
        out
    }

    /// Human-readable report, ending with a PASS/FAIL/INVALID line.
    pub fn report(&self, tag: &str, extra: &str) -> String {
        let mut out = String::new();
        out.push_str("== ui_retained bench ==\n");
        out.push_str(extra);
        out.push_str(
            "\nkare iş süresi (kapı) = CPU işi (kare periyodu − acquire; aşamalarda görünmeyen süre DAHİL) + GPU süresi (render pass zaman damgaları); kapı soğuk ve sıcak geçişin TÜM karelerinin en kötüsüdür; period ve acquire yalnız bilgi.\n",
        );
        let derived = self.derive_gpu();
        let line = |name: &str, sm: Summary, gate: bool| {
            let over = if gate {
                format!("  >{GATE_MS} ms: {}", sm.over_gate)
            } else {
                String::new()
            };
            format!(
                "  {name:<18} mean {:.3}  p50 {:.3}  p99 {:.3}  max {:.3}{over}\n",
                sm.mean, sm.p50, sm.p99, sm.max
            )
        };
        for pass in 0..PASSES {
            let label = if pass == 0 {
                "soğuk (boş cache)"
            } else {
                "sıcak"
            };
            out.push_str(&format!(
                "pass {pass} {label}: {} kare (ms)\n",
                self.pass_samples(pass).count()
            ));
            out.push_str(&line("iş süresi (kapı)", self.work_summary(pass), true));
            out.push_str(&line(
                "  cpu işi",
                self.series(pass, |s| self.cpu_work(s)),
                false,
            ));
            out.push_str(&line(
                "    aşama toplamı",
                self.series(pass, |s| s.stages.cpu_work()),
                false,
            ));
            out.push_str(&line(
                "    aşamasız (bilgi)",
                self.series(pass, |s| self.unaccounted(s)),
                false,
            ));
            out.push_str(&line(
                "  gpu",
                self.series(pass, |s| self.gpu_of(s).unwrap_or_default()),
                false,
            ));
            out.push_str(&line(
                "acquire (bilgi)",
                self.series(pass, |s| s.stages.acquire),
                false,
            ));
            out.push_str(&line(
                "period (bilgi)",
                self.series(pass, |s| s.period),
                false,
            ));
            out.push_str("  aşama ms (ortalama / p99 / en büyük):\n");
            let names = Stages::default().named().map(|(n, _)| n);
            for (i, name) in names.iter().enumerate() {
                let sm = self.series(pass, |s| s.stages.named()[i].1);
                out.push_str(&format!(
                    "    {name:<8} {:.3} / {:.3} / {:.3}\n",
                    sm.mean, sm.p99, sm.max
                ));
            }
            out.push_str(&self.gap_report(pass));
            let mut worst: Vec<&Sample> = self.pass_samples(pass).collect();
            worst.sort_by_key(|s| std::cmp::Reverse(self.work(s)));
            out.push_str("  iş süresine göre en kötü 5 kare:\n");
            for s in worst.iter().take(5) {
                let parts: Vec<String> = s
                    .stages
                    .named()
                    .iter()
                    .map(|(n, d)| format!("{n} {:.3}", ms(*d)))
                    .collect();
                out.push_str(&format!(
                    "    #{} ({}) iş {:.3} = cpu {:.3} + gpu {} | period {:.3} | {}\n",
                    s.frame,
                    phase_name(s.frame),
                    ms(self.work(s)),
                    ms(self.cpu_work(s)),
                    self.gpu_of(s)
                        .map(|d| format!("{:.3}", ms(d)))
                        .unwrap_or_else(|| "?".to_string()),
                    ms(s.period),
                    parts.join("  ")
                ));
                if self.gpu_supported_diag() {
                    out.push_str(&format!("      {}\n", self.gpu_note(s, &derived)));
                }
            }
            for name in [
                "kaydırma",
                "sıralama",
                "tooltip",
                "metin girişi",
                "hover süpürme",
            ] {
                let v: Vec<f64> = self
                    .pass_samples(pass)
                    .filter(|s| phase_name(s.frame) == name)
                    .map(|s| ms(self.work(s)))
                    .collect();
                if !v.is_empty() {
                    let sm = summarize(v);
                    out.push_str(&format!(
                        "    {name:<14} iş: mean {:.3}  p99 {:.3}  max {:.3}\n",
                        sm.mean, sm.p99, sm.max
                    ));
                }
            }
        }
        if self.gpu_supported_diag() {
            out.push_str(&self.gpu_diag_report());
        }
        let gate = self.gate_value();
        let v = &self.validity;
        let (lw, lh) = v.min_logical.unwrap_or((0.0, 0.0));
        if self.enforce {
            for p in &self.problems() {
                out.push_str(&format!("GEÇERSİZ: {p}\n"));
            }
        }
        if self.sync_mode {
            out.push_str(
                "TEŞHİS: --gpu-sync koşusu kapı ölçümü değildir (kareler tek tek uçurulur, GPU beklemesi iş süresinden düşülür); sonuç DIAG, çıkış kodu 3. Kapı yalnız mode=free koşusuyla karara bağlanır.\n",
            );
        }
        let (cpu_c, gpu_c) = self
            .worst_work_frame()
            .map(|s| (ms(self.cpu_work(s)), self.gpu_of(s).map(ms).unwrap_or(0.0)))
            .unwrap_or((0.0, 0.0));
        let period_max = (0..PASSES)
            .map(|p| self.series(p, |s| s.period).max)
            .fold(0.0, f64::max);
        let acquire_max = (0..PASSES)
            .map(|p| self.series(p, |s| s.stages.acquire).max)
            .fold(0.0, f64::max);
        let (worst_pass, worst_frame) = self
            .worst_work_frame()
            .map_or((0, 0), |s| (s.pass, s.frame));
        let ratio = self.gpu_scale_ratio().unwrap_or(0.0);
        out.push_str(&format!(
            "{tag} worst_work_ms={gate:.3} worst_pass={worst_pass} worst_frame={worst_frame} cpu_work_ms={cpu_c:.3} gpu_ms={gpu_c:.3} gpu_scale={ratio:.3} period_max_ms={period_max:.3} acquire_max_ms={acquire_max:.3} logical={lw:.0}x{lh:.0} skipped={} rescale={} resized={} gpu_missing={} gate_ms={GATE_MS} mode={} {}\n",
            v.skipped,
            v.scale_changes,
            v.resizes,
            self.gpu_missing(),
            if self.sync_mode { "gpu_sync" } else { "free" },
            self.verdict().label()
        ));
        out
    }
}
