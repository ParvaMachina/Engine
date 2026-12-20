//! GPU frame timing with timestamp queries.
//!
//! A frame's passes write one timestamp pair: the first pass the start, the last pass the end.
//! Every frame in flight owns a slot (its queries plus a resolve and a read-back buffer); a slot
//! is reused only after its result has been read.
//!
//! **Pass detail (diagnostic, off by default).** With [`GpuTimer::set_pass_detail`] every pass of
//! a frame of up to [`MAX_TIMED_PASSES`] passes also writes its own begin and end, so a frame's
//! time can be split into its passes and the gaps between them ([`GpuFrameTime::passes`]). The
//! frame time itself stays the first pass's start to the last pass's end. On Metal the begin of a
//! render pass is the start of its vertex stage and the end the end of its fragment stage
//! (stage-boundary sampling, which is what Apple GPUs offer).
//!
//! **Resolve runs late (the M0 rule).** On Metal `resolve_query_set` recorded in the frame's own
//! command buffer can run before the fragment stage of the frame's last pass has written its end
//! stamp: the end came back zero on a slot's first use and the previous use's value afterwards
//! (`ui_retained` on an M4 Pro: 2397 of 2995 pairs reversed in-frame, 2995 of 2995 valid when the
//! resolve was a separate submit after the frame had finished). So the frame carries no resolve.
//! [`GpuTimer::submitted`] arms a completion callback, and once the frame's GPU work is done
//! [`GpuTimer::collect`] resolves the pair in a separate submit and reads it back.
//!
//! **A pair is judged against what its slot returned before.** A pass that wrote no stamps reads
//! back what the slot's previous use left behind, which is well-formed and wrong, so a pair that
//! does not start after the previous read's start and end is [`StampClass::Stale`], never a
//! measurement. The previous read counts even when it was itself rejected (an `end zero` first
//! use must not let the later, completed pair of the same pass through as new).

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::Gpu;

/// Read-back slots: enough that one is always free (results arrive within a few frames).
const SLOTS: usize = 16;
/// Passes of a frame that can be timed one by one (see [`GpuTimer::set_pass_detail`]).
pub const MAX_TIMED_PASSES: usize = 4;
/// Queries per slot: `0` the frame's start (the first pass's begin), `1` its end (the last pass's
/// end); with pass detail `2 + 2i` is the end of pass `i` and `3 + 2i` the begin of pass `i + 1`.
const QUERIES_PER_SLOT: u32 = 2 * MAX_TIMED_PASSES as u32;
/// Bytes a slot resolves and reads back.
const SLOT_BYTES: u64 = QUERIES_PER_SLOT as u64 * 8;

/// Slot lifecycle.
const FREE: u8 = 0;
/// Reserved and submitted; the frame's GPU work may still be running.
const IN_FLIGHT: u8 = 1;
/// The frame's GPU work is done; the late resolve is not submitted yet.
const DONE: u8 = 2;
/// The late resolve is submitted and its read-back is being mapped.
const LATE_PENDING: u8 = 3;

/// Why a timestamp pair is, or is not, a measurement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StampClass {
    /// Start before end, neither zero: a measurement.
    Ok,
    /// A tick index outside the read-back (or no timestamp period): never read.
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
    /// A well-formed pair that is a leftover of the slot's previous use: the pass wrote no
    /// stamps. Never a measurement. Only [`classify_against`] returns it.
    Stale,
}

const STAMP_CLASSES: usize = 9;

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

/// Classifies the timestamp pair `(lo, hi)` of a read-back. Returns the raw `(start, end)` ticks
/// too when both were read.
fn classify_stamps(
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

/// Like [`classify_stamps`], but a well-formed pair that is the leftover of the slot's previous
/// use is [`StampClass::Stale`]. `prev` is the pair last *read* from the same slot, broken or not:
/// the slot's queries are reused every few frames and Metal does not clear them, so a pass that
/// wrote no stamps reads back the previous frame's. A real new pass begins strictly after the
/// previous one ended.
pub fn classify_against(
    ticks: &[u64],
    lo: usize,
    hi: usize,
    period_ns: f64,
    prev: Option<(u64, u64)>,
) -> (StampClass, Option<(u64, u64)>) {
    let (class, raw) = classify_stamps(ticks, lo, hi, period_ns);
    match (class, raw, prev) {
        // Later than the previous pass's start *and* end (the previous read may have been
        // broken, e.g. an end of zero, so the start alone must not be reusable either).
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

/// How the timestamp pairs of a run came back, per class.
#[derive(Clone, Debug, Default)]
pub struct StampTally {
    /// Pairs per [`StampClass::index`].
    pub measured: [usize; STAMP_CLASSES],
    /// Frames drawn untimed because every slot was busy.
    pub no_slot: usize,
    /// Read-backs whose buffer mapping failed.
    pub map_failed: usize,
}

impl StampTally {
    /// Pairs that were accepted as measurements.
    pub fn ok(&self) -> usize {
        self.measured[StampClass::Ok.index()]
    }

    /// Pairs that were read but rejected.
    pub fn rejected(&self) -> usize {
        self.measured.iter().sum::<usize>() - self.ok()
    }
}

/// GPU execution time of one frame.
#[derive(Clone, Copy, Debug)]
pub struct GpuFrameTime {
    /// The tag the frame was submitted with.
    pub tag: u64,
    /// Time from the first pass's start to the last pass's end, milliseconds.
    pub ms: f64,
    /// Raw start and end ticks.
    pub ticks: (u64, u64),
    /// Nanoseconds per tick.
    pub period_ns: f64,
    /// Raw begin and end ticks of each pass, in pass order, when the frame was timed with pass
    /// detail and every stamp came back within the frame; `None` otherwise.
    pub passes: [Option<(u64, u64)>; MAX_TIMED_PASSES],
}

impl GpuFrameTime {
    /// Milliseconds from tick `from` to tick `to` (negative when `to` is earlier).
    pub fn ms_between(&self, from: u64, to: u64) -> f64 {
        // Tick differences are far below 2^53, so the conversions are exact.
        let delta = if to >= from {
            (to - from) as f64
        } else {
            -((from - to) as f64)
        };
        delta * self.period_ns / 1.0e6
    }
}

/// A reserved timing slot; hand it to [`GpuTimer::pass_writes`] and [`GpuTimer::submitted`].
#[derive(Clone, Copy, Debug)]
pub struct TimerSlot(usize);

#[derive(Default)]
struct SlotData {
    tag: u64,
    /// Passes of the frame when it writes per-pass stamps (`0`: only the frame's pair).
    detail_passes: usize,
    /// Pair last read from this slot, whether accepted or not.
    prev: Option<(u64, u64)>,
    /// The last read had no usable start: the pass may still write its stamps later, so the next
    /// read could be that pass's completed pair. One use of the slot is given up.
    suspect: bool,
}

struct Slot {
    resolve: wgpu::Buffer,
    readback: wgpu::Buffer,
    state: Arc<AtomicU8>,
    data: Arc<Mutex<SlotData>>,
}

struct Shared {
    period_ns: f64,
    results: Mutex<Vec<GpuFrameTime>>,
    tally: Mutex<StampTally>,
}

impl Shared {
    /// Judges a read-back against the slot's previous pair, tallies it and publishes the time
    /// when it is a measurement.
    fn finalize(&self, data: &mut SlotData, ticks: &[u64]) {
        let (mut class, raw) = classify_against(ticks, 0, 1, self.period_ns, data.prev);
        if data.suspect && class == StampClass::Ok {
            class = StampClass::Stale;
        }
        if let Ok(mut tally) = self.tally.lock() {
            tally.measured[class.index()] += 1;
        }
        // Remember what the slot returned, also when it was rejected: a start seen once is never
        // a new pass. Zero and error values carry no start, so the older memory is kept then.
        let usable_start = raw.is_some_and(|(start, _)| start != 0 && start != u64::MAX);
        if usable_start {
            data.prev = raw;
        }
        data.suspect = !usable_start;
        if class != StampClass::Ok {
            return;
        }
        if let Some((start, end)) = raw
            && let Ok(mut list) = self.results.lock()
        {
            // Tick deltas are far below 2^53, so the conversion to f64 is exact.
            let ticks_elapsed = (end - start) as f64;
            list.push(GpuFrameTime {
                tag: data.tag,
                ms: ticks_elapsed * self.period_ns / 1.0e6,
                ticks: (start, end),
                period_ns: self.period_ns,
                passes: pass_detail(ticks, data.detail_passes, start, end),
            });
        }
    }

    fn count_map_failure(&self) {
        if let Ok(mut tally) = self.tally.lock() {
            tally.map_failed += 1;
        }
    }
}

/// Splits a frame's read-back into its passes (see the slot layout at [`QUERIES_PER_SLOT`]).
/// Every inner stamp must lie within the frame: a query the pass did not write holds what the
/// slot's previous use left there, which is before this frame's start.
fn pass_detail(
    ticks: &[u64],
    passes: usize,
    start: u64,
    end: u64,
) -> [Option<(u64, u64)>; MAX_TIMED_PASSES] {
    let mut out = [None; MAX_TIMED_PASSES];
    if !(2..=MAX_TIMED_PASSES).contains(&passes) {
        return out;
    }
    let inner = |at: usize| {
        ticks
            .get(at)
            .copied()
            .filter(|&v| v != u64::MAX && (start..=end).contains(&v))
    };
    for (i, slot) in out.iter_mut().enumerate().take(passes) {
        let begin = if i == 0 {
            Some(start)
        } else {
            inner(3 + 2 * (i - 1))
        };
        let finish = if i + 1 == passes {
            Some(end)
        } else {
            inner(2 + 2 * i)
        };
        match (begin, finish) {
            (Some(b), Some(f)) => *slot = Some((b, f)),
            // One stamp missing makes the split meaningless: report none of it.
            _ => return [None; MAX_TIMED_PASSES],
        }
    }
    out
}

/// GPU timestamps of the frames of a run.
pub struct GpuTimer {
    query_set: wgpu::QuerySet,
    slots: Vec<Slot>,
    next: AtomicUsize,
    shared: Arc<Shared>,
    built_for: u64,
    detail: AtomicBool,
}

impl GpuTimer {
    /// Creates the timer, or `None` when the device has no `TIMESTAMP_QUERY`.
    pub fn new(gpu: &Gpu) -> Option<Self> {
        if !gpu.has_timestamps() {
            return None;
        }
        let device = gpu.device();
        let query_set = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("frame timestamps"),
            ty: wgpu::QueryType::Timestamp,
            count: QUERIES_PER_SLOT * SLOTS as u32,
        });
        let buffer = |label: &str, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: SLOT_BYTES,
                usage,
                mapped_at_creation: false,
            })
        };
        let slots = (0..SLOTS)
            .map(|_| Slot {
                resolve: buffer(
                    "timestamp resolve",
                    wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                ),
                readback: buffer(
                    "timestamp readback",
                    wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                ),
                state: Arc::new(AtomicU8::new(FREE)),
                data: Arc::new(Mutex::new(SlotData::default())),
            })
            .collect();
        Some(Self {
            query_set,
            slots,
            next: AtomicUsize::new(0),
            shared: Arc::new(Shared {
                period_ns: f64::from(gpu.queue().get_timestamp_period()),
                results: Mutex::new(Vec::new()),
                tally: Mutex::new(StampTally::default()),
            }),
            built_for: gpu.generation(),
            detail: AtomicBool::new(false),
        })
    }

    /// Times every pass of a frame on its own as well (a diagnostic; off by default). Takes
    /// effect from the next frame that reserves a slot.
    pub fn set_pass_detail(&self, on: bool) {
        self.detail.store(on, Ordering::Relaxed);
    }

    /// Whether every pass is timed on its own.
    pub fn pass_detail(&self) -> bool {
        self.detail.load(Ordering::Relaxed)
    }

    /// Whether the timer was built for the current device (it must be recreated after
    /// [`Gpu::recover`]).
    pub fn is_current(&self, gpu: &Gpu) -> bool {
        self.built_for == gpu.generation()
    }

    /// Timestamp period in nanoseconds per tick.
    pub fn period_ns(&self) -> f64 {
        self.shared.period_ns
    }

    /// Reserves a slot for the frame `tag`; `None` (counted) when every slot is busy, in which
    /// case the frame is drawn untimed.
    pub fn reserve(&self, tag: u64) -> Option<TimerSlot> {
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        let slot = (0..SLOTS).map(|i| (start + i) % SLOTS).find(|&s| {
            self.slots[s]
                .state
                .compare_exchange(FREE, IN_FLIGHT, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        });
        match slot {
            Some(index) => {
                if let Ok(mut data) = self.slots[index].data.lock() {
                    data.tag = tag;
                }
                Some(TimerSlot(index))
            }
            None => {
                if let Ok(mut tally) = self.shared.tally.lock() {
                    tally.no_slot += 1;
                }
                None
            }
        }
    }

    /// Gives a reserved slot back without a measurement (the frame was never submitted).
    pub fn release(&self, slot: TimerSlot) {
        self.slots[slot.0].state.store(FREE, Ordering::Release);
    }

    /// Timestamp writes of pass `index` of a frame of `count` passes: the first pass writes the
    /// frame's start, the last its end, and with pass detail every pass writes both. `None` for a
    /// pass that writes nothing (wgpu refuses timestamp writes with neither index set).
    pub fn pass_writes(
        &self,
        slot: TimerSlot,
        index: usize,
        count: usize,
    ) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let base = slot.0 as u32 * QUERIES_PER_SLOT;
        let detail = self.pass_detail() && (2..=MAX_TIMED_PASSES).contains(&count);
        if index == 0
            && let Ok(mut data) = self.slots[slot.0].data.lock()
        {
            data.detail_passes = if detail { count } else { 0 };
        }
        // `index < MAX_TIMED_PASSES` whenever `detail` holds, so the indices stay in the slot.
        let inner = |at: usize| u32::try_from(at).ok().map(|at| base + at);
        let begin = if index == 0 {
            Some(base)
        } else if detail {
            inner(3 + 2 * (index - 1))
        } else {
            None
        };
        let end = if index + 1 == count {
            Some(base + 1)
        } else if detail {
            inner(2 + 2 * index)
        } else {
            None
        };
        (begin.is_some() || end.is_some()).then_some(wgpu::RenderPassTimestampWrites {
            query_set: &self.query_set,
            beginning_of_pass_write_index: begin,
            end_of_pass_write_index: end,
        })
    }

    /// Arms the completion callback of a frame. Call right after the frame's `queue.submit`.
    pub fn submitted(&self, gpu: &Gpu, slot: TimerSlot) {
        let state = Arc::clone(&self.slots[slot.0].state);
        gpu.queue().on_submitted_work_done(move || {
            state.store(DONE, Ordering::Release);
        });
    }

    /// Resolves the frames whose GPU work is done, in a separate submit, and starts their
    /// read-back. Call after every `Gpu::poll`; costs nothing when nothing is ready.
    pub fn collect(&self, gpu: &Gpu) {
        let ready: Vec<usize> = (0..SLOTS)
            .filter(|&i| {
                self.slots[i]
                    .state
                    .compare_exchange(DONE, LATE_PENDING, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            })
            .collect();
        if ready.is_empty() {
            return;
        }
        let mut encoder = gpu
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("timestamp late resolve"),
            });
        for &i in &ready {
            let slot = &self.slots[i];
            let base = i as u32 * QUERIES_PER_SLOT;
            encoder.resolve_query_set(
                &self.query_set,
                base..base + QUERIES_PER_SLOT,
                &slot.resolve,
                0,
            );
            encoder.copy_buffer_to_buffer(&slot.resolve, 0, &slot.readback, 0, SLOT_BYTES);
        }
        if gpu.submit([encoder.finish()]).is_err() {
            // Lost device: the frames can never be read; give the slots back.
            for &i in &ready {
                self.slots[i].state.store(FREE, Ordering::Release);
            }
            return;
        }
        for &i in &ready {
            let slot = &self.slots[i];
            let (shared, state, data, buffer) = (
                Arc::clone(&self.shared),
                Arc::clone(&slot.state),
                Arc::clone(&slot.data),
                slot.readback.clone(),
            );
            slot.readback
                .slice(..SLOT_BYTES)
                .map_async(wgpu::MapMode::Read, move |outcome| {
                    match read_ticks(&buffer, outcome.is_ok()) {
                        Some(ticks) => {
                            if let Ok(mut data) = data.lock() {
                                shared.finalize(&mut data, &ticks);
                            }
                        }
                        None => shared.count_map_failure(),
                    }
                    state.store(FREE, Ordering::Release);
                });
        }
    }

    /// Waits until every submitted frame has been resolved and read back (end of a run).
    pub fn drain(&self, gpu: &Gpu) {
        for _ in 0..64 {
            gpu.poll(true);
            self.collect(gpu);
            gpu.poll(true);
            if self
                .slots
                .iter()
                .all(|s| s.state.load(Ordering::Acquire) == FREE)
            {
                return;
            }
        }
    }

    /// Takes the finished GPU times collected so far.
    pub fn take_results(&self) -> Vec<GpuFrameTime> {
        self.shared
            .results
            .lock()
            .map(|mut list| std::mem::take(&mut *list))
            .unwrap_or_default()
    }

    /// How the pairs came back so far.
    pub fn tally(&self) -> StampTally {
        self.shared
            .tally
            .lock()
            .map(|t| t.clone())
            .unwrap_or_default()
    }
}

/// Reads the ticks of a mapped read-back and unmaps it; `None` when the mapping failed.
fn read_ticks(buffer: &wgpu::Buffer, mapped: bool) -> Option<Vec<u64>> {
    if !mapped {
        return None;
    }
    let ticks = buffer
        .slice(..SLOT_BYTES)
        .get_mapped_range()
        .ok()
        .map(|view| {
            view.as_chunks::<8>()
                .0
                .iter()
                .copied()
                .map(u64::from_le_bytes)
                .collect()
        });
    buffer.unmap();
    ticks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> Shared {
        Shared {
            period_ns: 1.0,
            results: Mutex::new(Vec::new()),
            tally: Mutex::new(StampTally::default()),
        }
    }

    fn published(shared: &Shared) -> usize {
        shared.results.lock().expect("lock").len()
    }

    #[test]
    fn a_completed_pair_of_a_rejected_first_use_is_stale() {
        let sh = shared();
        let mut d = SlotData {
            tag: 1,
            ..SlotData::default()
        };
        // First use: the end stamp was not written yet (end zero): rejected.
        sh.finalize(&mut d, &[1_000, 0]);
        assert_eq!(published(&sh), 0);
        // Sixteen frames later the slot returns the completed pair of that first pass: the pass
        // of THIS use wrote nothing, so it is not a measurement.
        d.tag = 2;
        sh.finalize(&mut d, &[1_000, 1_900]);
        assert_eq!(published(&sh), 0);
        assert_eq!(
            sh.tally.lock().expect("lock").measured[StampClass::Stale.index()],
            1
        );
        // A genuine new pass starts after everything the slot returned before.
        d.tag = 3;
        sh.finalize(&mut d, &[5_000, 5_700]);
        let list = sh.results.lock().expect("lock");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].tag, 3);
        assert!((list[0].ms - 0.0007).abs() < 1e-9);
    }

    #[test]
    fn a_first_read_without_any_start_does_not_let_the_completed_pair_through() {
        let sh = shared();
        let mut d = SlotData {
            tag: 1,
            ..SlotData::default()
        };
        sh.finalize(&mut d, &[0, 0]);
        d.tag = 2;
        sh.finalize(&mut d, &[1_000, 1_900]);
        assert_eq!(published(&sh), 0);
        assert_eq!(
            sh.tally.lock().expect("lock").measured[StampClass::Stale.index()],
            1
        );
        // One use was given up; the next genuine pass is accepted.
        d.tag = 3;
        sh.finalize(&mut d, &[5_000, 5_700]);
        assert_eq!(published(&sh), 1);
    }

    #[test]
    fn broken_pairs_are_classified() {
        let c = |ticks: [u64; 2]| classify_against(&ticks, 0, 1, 1.0, None).0;
        assert_eq!(c([10, 20]), StampClass::Ok);
        assert_eq!(c([20, 10]), StampClass::Reversed);
        assert_eq!(c([10, 10]), StampClass::Empty);
        assert_eq!(c([0, 0]), StampClass::BothZero);
        assert_eq!(c([0, 5]), StampClass::StartZero);
        assert_eq!(c([5, 0]), StampClass::EndZero);
        assert_eq!(c([u64::MAX, 5]), StampClass::ErrorValue);
        assert_eq!(
            classify_against(&[10, 20], 0, 1, 0.0, None).0,
            StampClass::Missing
        );
        assert_eq!(
            classify_against(&[10], 0, 1, 1.0, None).0,
            StampClass::Missing
        );
    }

    #[test]
    fn pass_detail_splits_a_frame_and_refuses_stamps_from_outside_it() {
        // Two passes: begin 100, map end 160, ui begin 150 (the stages overlap), end 200.
        let ticks = [100, 200, 160, 150, 0, 0, 0, 0];
        let split = pass_detail(&ticks, 2, 100, 200);
        assert_eq!(split[0], Some((100, 160)));
        assert_eq!(split[1], Some((150, 200)));
        assert_eq!(split[2], None);
        // A stamp left over from the slot's previous use is before the frame: no split at all.
        let stale = [100, 200, 40, 150, 0, 0, 0, 0];
        assert_eq!(pass_detail(&stale, 2, 100, 200), [None; MAX_TIMED_PASSES]);
        // Without detail there is nothing to split.
        assert_eq!(pass_detail(&ticks, 0, 100, 200), [None; MAX_TIMED_PASSES]);
        // Three passes use the inner stamps in order.
        let three = [10, 90, 30, 35, 60, 62, 0, 0];
        assert_eq!(
            pass_detail(&three, 3, 10, 90),
            [Some((10, 30)), Some((35, 60)), Some((62, 90)), None]
        );
    }

    #[test]
    fn signed_milliseconds_between_ticks() {
        let time = GpuFrameTime {
            tag: 0,
            ms: 0.0,
            ticks: (0, 0),
            period_ns: 1.0,
            passes: [None; MAX_TIMED_PASSES],
        };
        assert!((time.ms_between(1_000_000, 3_500_000) - 2.5).abs() < 1e-12);
        assert!((time.ms_between(3_500_000, 1_000_000) + 2.5).abs() < 1e-12);
    }

    #[test]
    fn a_pair_that_does_not_start_after_the_previous_one_is_stale() {
        let (class, _) = classify_against(&[100, 200], 0, 1, 1.0, Some((100, 200)));
        assert_eq!(class, StampClass::Stale);
        let (class, _) = classify_against(&[201, 300], 0, 1, 1.0, Some((100, 200)));
        assert_eq!(class, StampClass::Ok);
    }
}
