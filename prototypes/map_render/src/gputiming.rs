//! GPU pass timing with wgpu timestamp queries.
//!
//! One timestamp pair is written by the frame's single render pass (`timestamp_writes`), or in
//! the two-pass diagnostic one pair per pass. Every in-flight frame owns a readback slot (its
//! own queries, resolve and readback buffers) and a slot is reused only after its result has
//! been read.
//!
//! **Why the result is resolved late.** On Metal `resolve_query_set` is a blit encoder
//! (`resolveCounters`) recorded after the render encoder (`wgpu-hal` 30, `metal/command.rs`), and
//! the code records nothing that orders it after the *fragment* stage of the render pass (the
//! counter sample buffer is not a tracked resource). That is the likely cause, not a proven
//! one: resolved inside the frame's own command buffer, the end stamp came back zero the
//! first time a slot was used and the previous use's value afterwards (`end zero`, then
//! `reversed`), which is what an end stamp written after the resolve would look like. What
//! was measured is the A/B, not the ordering itself: `ui_retained` on the same M4 Pro got
//! 2397 of 2995 frames `reversed` with the resolve in the frame's command buffer and 2995 of
//! 2995 valid with the resolve in a separate submit after the frame had finished. That a late
//! resolve makes every pair valid in *this* prototype is not yet confirmed on Metal; the next
//! M4 Pro run settles it, and the in-frame resolve is kept as a diagnostic, tallied apart, so
//! the A/B stays visible in every run.
//! The authoritative resolve here ([`ResolveMode::Late`]) therefore runs in a separate submit
//! once the frame's own readback shows its GPU work is done.
//!
//! **A pair is judged against what the slot returned before, in every mode.** A pass that wrote
//! no stamps reads back what the slot's previous use left behind, which is well-formed and
//! wrong, so a pair that does not start after the previous read's start and end is
//! [`bench::StampClass::Stale`], never a measurement. The previous read counts even when it was
//! itself rejected (an `end zero` first use must not let the later, completed pair of the same
//! pass through as "new").

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::bench::{self, StampClass, StampTally};

/// Readback slots: enough that a slot is always free (results arrive within a few frames).
pub const SLOTS: usize = 16;
/// Queries reserved per slot (two passes need four).
const QUERIES_PER_SLOT: u32 = 4;

/// Slot lifecycle.
const FREE: u8 = 0;
/// Recorded and submitted; the in-frame readback is not ready, so the GPU work may be running.
const IN_FLIGHT: u8 = 1;
/// The GPU work is done (the in-frame readback arrived); the late resolve is not submitted yet.
const DONE: u8 = 2;
/// The late resolve is submitted, its readback is not ready.
const LATE_PENDING: u8 = 3;

/// GPU time of one frame.
#[derive(Clone, Copy, Debug)]
pub struct GpuTimes {
    /// Raw start and end ticks of the single-pass pair (`None` in the two-pass diagnostic).
    pub ticks: Option<(u64, u64)>,
    /// GPU execution time of the frame's render pass(es), milliseconds.
    pub total_ms: f64,
    /// `[fill pass, border pass]` in the two-pass diagnostic.
    pub split: Option<[f64; 2]>,
    /// Frames submitted before this one whose GPU work had not finished when it was recorded.
    pub inflight: u8,
}

/// Finished GPU timings `(frame tag, times)`.
pub type TimingResults = Arc<Mutex<Vec<(usize, GpuTimes)>>>;

/// How the timestamp queries of the in-flight frames are laid out in query sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimingLayout {
    /// One query set for all slots (slot `i` uses queries `4i..4i+4`). On Metal this is one
    /// counter sample buffer shared by every frame in flight.
    Shared,
    /// One query set per slot (4 queries each): no frame in flight shares a sample buffer.
    PerSlot,
}

impl TimingLayout {
    /// Name used in reports and on the command line.
    pub fn name(self) -> &'static str {
        match self {
            TimingLayout::Shared => "shared",
            TimingLayout::PerSlot => "per-slot",
        }
    }
}

/// Where the authoritative resolve of a frame's timestamps happens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveMode {
    /// A separate submit after the frame's GPU work is known to be done (the default). The
    /// in-frame resolve still runs, as a tallied diagnostic.
    Late,
    /// Only the resolve inside the frame's own command buffer (the original behaviour, which
    /// returns zero / stale end stamps on Metal). A/B diagnostic: the run says so.
    InFrame,
}

impl ResolveMode {
    /// Name used in reports and on the command line.
    pub fn name(self) -> &'static str {
        match self {
            ResolveMode::Late => "late",
            ResolveMode::InFrame => "in-frame",
        }
    }

    /// Parse a command-line name.
    pub fn parse(name: &str) -> Option<Self> {
        [ResolveMode::Late, ResolveMode::InFrame]
            .into_iter()
            .find(|m| m.name() == name)
    }
}

/// Per-slot data shared with the readback callbacks.
#[derive(Default)]
struct SlotData {
    tag: usize,
    queries: u32,
    split: bool,
    /// Frames still in flight when this one was recorded.
    inflight: u8,
    /// Pairs last read from this slot by the authoritative resolve, whether accepted or not
    /// (`[fill or only pair, border pair]`).
    prev: [Option<(u64, u64)>; 2],
    /// The last authoritative read of this slot had no usable start (zero, error value): the
    /// pass may still write its stamps later, so the next read could be that pass's completed
    /// pair. One use of the slot is given up: that read is `Stale` whatever it looks like.
    suspect: bool,
}

struct Slot {
    /// In-frame resolve target (a buffer that is resolved into cannot also be mapped).
    resolve: wgpu::Buffer,
    /// In-frame readback copy.
    buffer: wgpu::Buffer,
    /// Late resolve target and readback copy.
    late_resolve: wgpu::Buffer,
    late_buffer: wgpu::Buffer,
    state: Arc<AtomicU8>,
    data: Arc<Mutex<SlotData>>,
}

/// State the readback callbacks share.
struct Shared {
    split: bool,
    mode: ResolveMode,
    period_ns: f64,
    results: TimingResults,
    /// The authoritative pairs (late resolve; in-frame in `ResolveMode::InFrame`).
    tally: Mutex<StampTally>,
    /// The in-frame pairs of `ResolveMode::Late` runs (diagnostic for the A/B).
    in_frame: Mutex<StampTally>,
}

impl Shared {
    /// Judge a readback against the slot's previous pair, tally it and, when it is the
    /// authoritative one and every pair is a measurement, publish the GPU time.
    fn finalize(&self, d: &mut SlotData, ticks: &[u64], authoritative: bool) {
        let pairs: &[(usize, usize)] = if d.split && d.queries == 4 {
            &[(0, 1), (2, 3)]
        } else {
            &[(0, 1)]
        };
        let mut classes: Vec<(StampClass, Option<(u64, u64)>)> = pairs
            .iter()
            .enumerate()
            .map(|(k, &(lo, hi))| bench::classify_against(ticks, lo, hi, self.period_ns, d.prev[k]))
            .collect();
        if d.suspect {
            for (class, _) in &mut classes {
                if *class == StampClass::Ok {
                    *class = StampClass::Stale;
                }
            }
        }
        let tally = if authoritative {
            &self.tally
        } else {
            &self.in_frame
        };
        if let Ok(mut tally) = tally.lock() {
            let first_bad = classes.iter().find(|(c, _)| *c != StampClass::Ok);
            if let Some(&(class, raw)) = first_bad.or(classes.first()) {
                tally.record(d.tag, class, raw);
            }
        }
        if !authoritative {
            return;
        }
        // Remember what the slot returned, also when it was rejected: a start seen once is
        // never a new pass. Zero and error values carry no start, keep the older memory then.
        for (k, (_, raw)) in classes.iter().enumerate() {
            if let Some((start, _)) = raw
                && *start != 0
                && *start != u64::MAX
            {
                d.prev[k] = *raw;
            }
        }
        // No usable start in a read: the pass may write it later, the next read is suspect.
        d.suspect = classes
            .iter()
            .any(|(_, raw)| !raw.is_some_and(|(start, _)| start != 0 && start != u64::MAX));
        if classes.iter().any(|(c, _)| *c != StampClass::Ok) {
            return;
        }
        let ms = |raw: Option<(u64, u64)>| {
            raw.map_or(0.0, |(a, b)| (b - a) as f64 * self.period_ns / 1.0e6)
        };
        let times = if d.split {
            let fill = ms(classes[0].1);
            let border = if classes.len() == 2 {
                ms(classes[1].1)
            } else {
                0.0
            };
            GpuTimes {
                ticks: None,
                total_ms: fill + border,
                split: Some([fill, border]),
                inflight: d.inflight,
            }
        } else {
            GpuTimes {
                ticks: classes[0].1,
                total_ms: ms(classes[0].1),
                split: None,
                inflight: d.inflight,
            }
        };
        if let Ok(mut list) = self.results.lock() {
            list.push((d.tag, times));
        }
    }
}

/// Read the ticks of a mapped timestamp readback (and unmap it). `None` when the map failed.
fn read_ticks(buffer: &wgpu::Buffer, bytes: u64, mapped: bool) -> Option<Vec<u64>> {
    if !mapped {
        return None;
    }
    let ticks = buffer.slice(..bytes).get_mapped_range().ok().map(|view| {
        view.as_chunks::<8>()
            .0
            .iter()
            .map(|c| u64::from_le_bytes(*c))
            .collect()
    });
    buffer.unmap();
    ticks
}

/// GPU timestamps of the frames of a run.
pub struct GpuTimer {
    layout: TimingLayout,
    /// One set (`Shared`, `QUERIES_PER_SLOT * SLOTS` queries) or one per slot (`PerSlot`).
    query_sets: Vec<wgpu::QuerySet>,
    slots: Vec<Slot>,
    next: AtomicUsize,
    shared: Arc<Shared>,
    /// Slot of the frame recorded and not yet handed to `after_submit`.
    pending: Mutex<Option<usize>>,
}

impl GpuTimer {
    /// Create the query sets and buffers.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        split: bool,
        layout: TimingLayout,
        mode: ResolveMode,
    ) -> Self {
        let make_set = |count: u32| {
            device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("pass timestamps"),
                ty: wgpu::QueryType::Timestamp,
                count,
            })
        };
        let query_sets = match layout {
            TimingLayout::Shared => vec![make_set(QUERIES_PER_SLOT * SLOTS as u32)],
            TimingLayout::PerSlot => (0..SLOTS).map(|_| make_set(QUERIES_PER_SLOT)).collect(),
        };
        let buffer = |label: &str, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: 32,
                usage,
                mapped_at_creation: false,
            })
        };
        let resolve_usage = wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC;
        let read_usage = wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ;
        let slots = (0..SLOTS)
            .map(|_| Slot {
                resolve: buffer("timestamp resolve", resolve_usage),
                buffer: buffer("timestamp readback", read_usage),
                late_resolve: buffer("timestamp late resolve", resolve_usage),
                late_buffer: buffer("timestamp late readback", read_usage),
                state: Arc::new(AtomicU8::new(FREE)),
                data: Arc::new(Mutex::new(SlotData::default())),
            })
            .collect();
        Self {
            layout,
            query_sets,
            slots,
            next: AtomicUsize::new(0),
            shared: Arc::new(Shared {
                split,
                mode,
                period_ns: f64::from(queue.get_timestamp_period()),
                results: Arc::new(Mutex::new(Vec::new())),
                tally: Mutex::new(StampTally::default()),
                in_frame: Mutex::new(StampTally::default()),
            }),
            pending: Mutex::new(None),
        }
    }

    /// Whether frames are timed as two passes.
    pub fn split(&self) -> bool {
        self.shared.split
    }

    /// Query set and first query index of a slot.
    fn queries_of(&self, slot: usize) -> (&wgpu::QuerySet, u32) {
        match self.layout {
            TimingLayout::Shared => (&self.query_sets[0], slot as u32 * QUERIES_PER_SLOT),
            TimingLayout::PerSlot => (&self.query_sets[slot], 0),
        }
    }

    /// Reserve a readback slot for the frame `tag`, or `None` (counted) when every slot is
    /// busy: the frame is then drawn untimed and has no GPU time.
    pub fn reserve(&self, tag: usize, queries: u32) -> Option<usize> {
        let inflight = self
            .slots
            .iter()
            .filter(|s| s.state.load(Ordering::Acquire) == IN_FLIGHT)
            .count()
            .min(255) as u8;
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        let slot = (0..SLOTS).map(|i| (start + i) % SLOTS).find(|&s| {
            self.slots[s]
                .state
                .compare_exchange(FREE, IN_FLIGHT, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        });
        match slot {
            Some(s) => {
                if let Ok(mut d) = self.slots[s].data.lock() {
                    d.tag = tag;
                    d.queries = queries;
                    d.split = self.shared.split;
                    d.inflight = inflight;
                }
            }
            None => {
                if let Ok(mut tally) = self.shared.tally.lock() {
                    tally.no_slot += 1;
                }
            }
        }
        slot
    }

    /// Timestamp writes of a pass: `offset` 0 for the first (or only) pass, 2 for the second.
    pub fn pass_writes(&self, slot: usize, offset: u32) -> wgpu::RenderPassTimestampWrites<'_> {
        let (query_set, first) = self.queries_of(slot);
        let begin = first + offset;
        wgpu::RenderPassTimestampWrites {
            query_set,
            beginning_of_pass_write_index: Some(begin),
            end_of_pass_write_index: Some(begin + 1),
        }
    }

    /// Record the in-frame resolve and copy after the pass(es) of `slot`.
    pub fn encode_in_frame_resolve(&self, encoder: &mut wgpu::CommandEncoder, slot: usize) {
        let queries = self.slots[slot].data.lock().map_or(2, |d| d.queries);
        let (query_set, base) = self.queries_of(slot);
        let s = &self.slots[slot];
        encoder.resolve_query_set(query_set, base..base + queries, &s.resolve, 0);
        encoder.copy_buffer_to_buffer(&s.resolve, 0, &s.buffer, 0, u64::from(queries) * 8);
        if let Ok(mut pending) = self.pending.lock() {
            *pending = Some(slot);
        }
    }

    /// Start the in-frame readback of the last recorded frame. Call after `queue.submit`.
    pub fn after_submit(&self) {
        let Some(slot) = self.pending.lock().ok().and_then(|mut p| p.take()) else {
            return;
        };
        let s = &self.slots[slot];
        let queries = s.data.lock().map_or(2, |d| d.queries);
        let bytes = u64::from(queries) * 8;
        let (shared, state, data, buffer) = (
            Arc::clone(&self.shared),
            Arc::clone(&s.state),
            Arc::clone(&s.data),
            s.buffer.clone(),
        );
        s.buffer
            .slice(..bytes)
            .map_async(wgpu::MapMode::Read, move |outcome| {
                let ticks = read_ticks(&buffer, bytes, outcome.is_ok());
                let Some(ticks) = ticks else {
                    if let Ok(mut t) = shared.tally.lock() {
                        t.map_failed += 1;
                    }
                    state.store(FREE, Ordering::Release);
                    return;
                };
                let late = shared.mode == ResolveMode::Late;
                if let Ok(mut d) = data.lock() {
                    // In `Late` mode this pair is the diagnostic; in `InFrame` mode it is the result.
                    shared.finalize(&mut d, &ticks, !late);
                }
                // The frame's GPU work is done (its copy ran): the slot waits for the late resolve.
                state.store(if late { DONE } else { FREE }, Ordering::Release);
            });
    }

    /// Resolve the slots whose GPU work is done in a separate submit and start their readback.
    /// Call after every `device.poll`; costs nothing when nothing is ready.
    pub fn collect(&self, device: &wgpu::Device, queue: &wgpu::Queue) {
        if self.shared.mode != ResolveMode::Late {
            return;
        }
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
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("timestamp late resolve"),
        });
        let mut bytes = Vec::with_capacity(ready.len());
        for &i in &ready {
            let s = &self.slots[i];
            let queries = s.data.lock().map_or(2, |d| d.queries);
            let (query_set, base) = self.queries_of(i);
            encoder.resolve_query_set(query_set, base..base + queries, &s.late_resolve, 0);
            encoder.copy_buffer_to_buffer(
                &s.late_resolve,
                0,
                &s.late_buffer,
                0,
                u64::from(queries) * 8,
            );
            bytes.push(u64::from(queries) * 8);
        }
        queue.submit([encoder.finish()]);
        for (&i, &bytes) in ready.iter().zip(&bytes) {
            let s = &self.slots[i];
            let (shared, state, data, buffer) = (
                Arc::clone(&self.shared),
                Arc::clone(&s.state),
                Arc::clone(&s.data),
                s.late_buffer.clone(),
            );
            s.late_buffer
                .slice(..bytes)
                .map_async(wgpu::MapMode::Read, move |outcome| {
                    match read_ticks(&buffer, bytes, outcome.is_ok()) {
                        Some(ticks) => {
                            if let Ok(mut d) = data.lock() {
                                shared.finalize(&mut d, &ticks, true);
                            }
                        }
                        None => {
                            if let Ok(mut t) = shared.tally.lock() {
                                t.map_failed += 1;
                            }
                        }
                    }
                    state.store(FREE, Ordering::Release);
                });
        }
    }

    /// Wait until every recorded frame has been resolved and read back (end of a run).
    pub fn drain(&self, device: &wgpu::Device, queue: &wgpu::Queue) {
        for _ in 0..64 {
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
            self.collect(device, queue);
            if self
                .slots
                .iter()
                .all(|s| s.state.load(Ordering::Acquire) == FREE)
            {
                return;
            }
        }
    }

    /// Shared list of finished GPU timings.
    pub fn results(&self) -> TimingResults {
        Arc::clone(&self.shared.results)
    }

    /// How the authoritative pairs came back.
    pub fn tally(&self) -> StampTally {
        self.shared
            .tally
            .lock()
            .map(|t| t.clone())
            .unwrap_or_default()
    }

    /// How the in-frame pairs came back (a diagnostic copy in `Late` mode).
    pub fn in_frame_tally(&self) -> StampTally {
        self.shared
            .in_frame
            .lock()
            .map(|t| t.clone())
            .unwrap_or_default()
    }

    /// Timestamp period (ns per tick), layout and resolve mode.
    pub fn info(&self) -> (f64, TimingLayout, ResolveMode) {
        (self.shared.period_ns, self.layout, self.shared.mode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(mode: ResolveMode) -> Shared {
        Shared {
            split: false,
            mode,
            period_ns: 1.0,
            results: Arc::new(Mutex::new(Vec::new())),
            tally: Mutex::new(StampTally::default()),
            in_frame: Mutex::new(StampTally::default()),
        }
    }

    fn slot_data(tag: usize) -> SlotData {
        SlotData {
            tag,
            queries: 2,
            ..SlotData::default()
        }
    }

    #[test]
    fn a_completed_pair_of_a_rejected_first_use_is_stale_in_every_mode() {
        for mode in [ResolveMode::InFrame, ResolveMode::Late] {
            let sh = shared(mode);
            let mut d = slot_data(1);
            // First use: the end stamp was not written yet (end zero): rejected.
            sh.finalize(&mut d, &[1_000, 0], true);
            assert!(sh.results.lock().expect("lock").is_empty());
            // Sixteen frames later the same slot returns the completed pair of that first pass:
            // the pass of THIS use wrote nothing. It is not a measurement.
            d.tag = 2;
            sh.finalize(&mut d, &[1_000, 1_900], true);
            assert!(
                sh.results.lock().expect("lock").is_empty(),
                "{mode:?}: a stale pair was published as a GPU time"
            );
            assert_eq!(
                sh.tally.lock().expect("lock").measured[StampClass::Stale.index()],
                1
            );
            // A genuine new pass starts after everything the slot returned before.
            d.tag = 3;
            sh.finalize(&mut d, &[5_000, 5_700], true);
            let list = sh.results.lock().expect("lock");
            assert_eq!(list.len(), 1, "{mode:?}");
            assert_eq!(list[0].0, 3);
            assert!((list[0].1.total_ms - 0.0007).abs() < 1e-9);
        }
    }

    #[test]
    fn a_first_read_without_any_start_does_not_let_the_completed_pair_through() {
        for mode in [ResolveMode::InFrame, ResolveMode::Late] {
            let sh = shared(mode);
            let mut d = slot_data(1);
            // First use: nothing written yet (both zero), so `prev` has nothing to compare with.
            sh.finalize(&mut d, &[0, 0], true);
            // Sixteen frames later: the completed pair of that first pass, not of this use.
            d.tag = 2;
            sh.finalize(&mut d, &[1_000, 1_900], true);
            assert!(
                sh.results.lock().expect("lock").is_empty(),
                "{mode:?}: the completed pair of an unread first pass was published"
            );
            assert_eq!(
                sh.tally.lock().expect("lock").measured[StampClass::Stale.index()],
                1
            );
            // One use was given up; the next genuine pass is accepted.
            d.tag = 3;
            sh.finalize(&mut d, &[5_000, 5_700], true);
            let list = sh.results.lock().expect("lock");
            assert_eq!(list.len(), 1, "{mode:?}");
            assert_eq!(list[0].0, 3);
        }
    }

    #[test]
    fn the_in_frame_diagnostic_never_publishes_a_time_in_late_mode() {
        let sh = shared(ResolveMode::Late);
        let mut d = slot_data(1);
        sh.finalize(&mut d, &[100, 200], false);
        assert!(sh.results.lock().expect("lock").is_empty());
        assert_eq!(
            sh.in_frame.lock().expect("lock").measured[StampClass::Ok.index()],
            1
        );
        // ...and does not move the slot's memory: the late read of the same frame is still new.
        sh.finalize(&mut d, &[100, 200], true);
        assert_eq!(sh.results.lock().expect("lock").len(), 1);
    }
}
