//! P3 prototype: retained UI on taffy + parley + wgpu.
//!
//!   cargo run --release -- --bench          scripted frame-time benchmark
//!   cargo run --release                     interactive window
//!   cargo run --release -- --selftest DIR   headless render + checks (container)
//!   cargo run --release -- --cpu-bench      CPU-side stages without a window (container)

// The modules below are also compiled into tests/layout.rs, which uses a wider
// accessor surface than the binary does.
#![allow(dead_code)]
// The repository-wide `clippy.toml` bans floats and `Instant` for the deterministic
// simulation (ADR-010). UI, rendering and benchmarking live outside it.
#![allow(clippy::disallowed_types)]

mod bench;
mod layout;
mod paint;
mod text;
mod tree;
mod widgets;

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key as WKey, ModifiersState, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

use bench::{Bench, Stages};
use paint::{Painter, paint_ui};
use widgets::{Key, Ui};

/// Logical window size the proxy gate is defined for (ADR-023 note).
const LOGICAL_W: f64 = 1920.0;
const LOGICAL_H: f64 = 1080.0;

fn request_gpu(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'_>>,
) -> (wgpu::Adapter, wgpu::Device, wgpu::Queue) {
    let mut options = wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: surface,
        apply_limit_buckets: false,
    };
    let adapter = pollster::block_on(instance.request_adapter(&options)).unwrap_or_else(|_| {
        // Headless containers only offer a software adapter.
        options.force_fallback_adapter = true;
        pollster::block_on(instance.request_adapter(&options)).expect("no GPU adapter")
    });
    // GPU timestamps are how the benchmark measures GPU time; ask for them
    // whenever the adapter has them.
    let required_features = adapter.features() & wgpu::Features::TIMESTAMP_QUERY;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("ui_retained"),
        required_features,
        ..Default::default()
    }))
    .expect("device");
    (adapter, device, queue)
}

const TIMER_SLOTS: usize = 16;
const SLOT_FREE: u8 = 0;
const SLOT_PENDING: u8 = 1;
const SLOT_READY: u8 = 2;
const SLOT_FAILED: u8 = 3;
/// The late resolve was submitted; its readback is being mapped.
const SLOT_LATE_PENDING: u8 = 4;
const SLOT_LATE_READY: u8 = 5;
const SLOT_LATE_FAILED: u8 = 6;

/// One in-flight frame's own timestamp resources: query set, resolve buffers and
/// readback buffers. Frames never share any of them while in flight.
struct TimerSlot {
    query_set: wgpu::QuerySet,
    /// Resolve encoded in the frame's own command buffer.
    resolve: wgpu::Buffer,
    readback: wgpu::Buffer,
    /// Second, independent resolve, submitted after the frame's GPU work is
    /// known to be finished (diagnostic for Metal returning zero stamps).
    late_resolve: wgpu::Buffer,
    late_readback: wgpu::Buffer,
    state: Arc<AtomicU8>,
    frame: usize,
    submitted_at: Instant,
    /// Stamps of the in-frame resolve and when they were seen ready.
    first: (u64, u64),
    first_ready_after: Duration,
}

/// GPU time of the UI render pass, from wgpu timestamp queries.
///
/// Method (chosen to disturb the frame as little as possible): the two
/// timestamps are written by the render pass itself (`timestamp_writes`), so no
/// extra pass or encoder-level query is needed (Metal on Apple silicon supports
/// stage-boundary sampling, which wgpu exposes as `TIMESTAMP_QUERY`). The 16
/// bytes are resolved and copied inside the frame's own command buffer into one
/// of a ring of readback buffers; each is mapped after submit and collected a
/// few frames later with a non-blocking poll, so the CPU never waits on the GPU
/// here. What it costs the CPU is visible: the resolve/copy encoding sits in
/// `submit`, the poll/collect in the separate `query` stage.
///
/// Diagnostic second resolve: once a frame's own readback shows its GPU work is
/// done, the same two queries are resolved again in a small separate submit and
/// read back. Both stamp pairs are reported, so a zero in the first and a real
/// value in the second says the in-frame resolve ran before the pass wrote its
/// stamps; zeros in both say the stamps were never written.
///
/// Not covered: GPU work wgpu schedules outside the pass (staging copies behind
/// `write_buffer` / `write_texture`: a few hundred KB per frame at most).
struct GpuTimer {
    slots: Vec<TimerSlot>,
    next: usize,
    period_ns: f64,
    /// Origin of the CPU submit times handed to the benchmark.
    base: Instant,
    stats: bench::TimerStats,
    /// Shared with the map callbacks: counts `map_async` errors.
    map_failed: Arc<AtomicU32>,
}

impl GpuTimer {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let slots = (0..TIMER_SLOTS)
            .map(|_| TimerSlot {
                query_set: device.create_query_set(&wgpu::QuerySetDescriptor {
                    label: Some("pass timestamps"),
                    ty: wgpu::QueryType::Timestamp,
                    count: 2,
                }),
                resolve: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("timestamp resolve"),
                    size: 16,
                    usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                }),
                readback: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("timestamp readback"),
                    size: 16,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                late_resolve: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("timestamp late resolve"),
                    size: 16,
                    usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                }),
                late_readback: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("timestamp late readback"),
                    size: 16,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                state: Arc::new(AtomicU8::new(SLOT_FREE)),
                frame: 0,
                submitted_at: Instant::now(),
                first: (0, 0),
                first_ready_after: Duration::ZERO,
            })
            .collect();
        Some(Self {
            slots,
            next: 0,
            period_ns: f64::from(queue.get_timestamp_period()),
            base: Instant::now(),
            stats: bench::TimerStats::default(),
            map_failed: Arc::new(AtomicU32::new(0)),
        })
    }

    /// Frames submitted earlier whose timestamps have not been read back yet.
    fn inflight(&self) -> u8 {
        self.slots
            .iter()
            .filter(|s| s.state.load(Ordering::Acquire) != SLOT_FREE)
            .count() as u8
    }

    /// Reserves a readback slot for the next frame, or `None` if all are busy.
    fn begin(&mut self) -> Option<usize> {
        let slot = self.next;
        if self.slots[slot].state.load(Ordering::Acquire) != SLOT_FREE {
            self.stats.busy_skips += 1;
            return None;
        }
        self.stats.reserved += 1;
        self.next = (self.next + 1) % self.slots.len();
        Some(slot)
    }

    /// CPU time of "now", in the unit the benchmark stores submit times in.
    fn now_ns(&self) -> f64 {
        self.base.elapsed().as_secs_f64() * 1e9
    }

    /// Pairs the timer with a reserved slot for `encode_and_submit`.
    fn next_timer(&self, slot: Option<usize>) -> Option<(&GpuTimer, usize)> {
        slot.map(|s| (self, s))
    }

    fn pass_writes(&self, slot: usize) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            query_set: &self.slots[slot].query_set,
            beginning_of_pass_write_index: Some(0),
            end_of_pass_write_index: Some(1),
        }
    }

    fn encode_resolve(&self, encoder: &mut wgpu::CommandEncoder, slot: usize) {
        let s = &self.slots[slot];
        encoder.resolve_query_set(&s.query_set, 0..2, &s.resolve, 0);
        encoder.copy_buffer_to_buffer(&s.resolve, 0, &s.readback, 0, 16);
    }

    /// Call right after `queue.submit` of the frame that used `slot`.
    fn after_submit(&mut self, slot: usize, frame: usize) {
        let s = &mut self.slots[slot];
        s.frame = frame;
        s.submitted_at = Instant::now();
        s.state.store(SLOT_PENDING, Ordering::Release);
        let state = s.state.clone();
        let failed = self.map_failed.clone();
        s.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |r| {
                if r.is_err() {
                    failed.fetch_add(1, Ordering::Relaxed);
                }
                state.store(
                    if r.is_ok() { SLOT_READY } else { SLOT_FAILED },
                    Ordering::Release,
                );
            });
    }

    /// Polls the device and returns every finished readback as raw stamps (the
    /// benchmark judges them). A frame's stamps are returned once both of its
    /// resolves are read (or the second failed). With `wait` it blocks until
    /// all pending slots have finished.
    fn collect(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        wait: bool,
    ) -> Vec<bench::GpuRead> {
        let poll = if wait {
            wgpu::PollType::wait_indefinitely()
        } else {
            wgpu::PollType::Poll
        };
        let _ = device.poll(poll);
        let now = Instant::now();
        let read_pair = |buf: &wgpu::Buffer| -> (u64, u64) {
            let pair = {
                let view = buf.slice(..).get_mapped_range().expect("range");
                let t0 = u64::from_le_bytes(view[0..8].try_into().expect("8 bytes"));
                let t1 = u64::from_le_bytes(view[8..16].try_into().expect("8 bytes"));
                (t0, t1)
            };
            buf.unmap();
            pair
        };
        let mut out = Vec::new();
        // Frames whose own readback just arrived: take the stamps, then resolve
        // them again below, now that their GPU work is certainly finished.
        let mut late_now = Vec::new();
        for (i, s) in self.slots.iter_mut().enumerate() {
            match s.state.load(Ordering::Acquire) {
                SLOT_READY => {
                    // Raw stamps, whatever they are: zero, equal, inverted or error
                    // values are classified (and counted) by the benchmark, never "0 ms".
                    s.first = read_pair(&s.readback);
                    s.first_ready_after = now.saturating_duration_since(s.submitted_at);
                    late_now.push(i);
                }
                SLOT_FAILED => s.state.store(SLOT_FREE, Ordering::Release),
                SLOT_LATE_READY | SLOT_LATE_FAILED => {
                    let late = (s.state.load(Ordering::Acquire) == SLOT_LATE_READY)
                        .then(|| read_pair(&s.late_readback));
                    s.state.store(SLOT_FREE, Ordering::Release);
                    out.push(bench::GpuRead {
                        frame: s.frame,
                        slot: i,
                        t0: s.first.0,
                        t1: s.first.1,
                        late,
                        ready_after: s.first_ready_after,
                    });
                }
                _ => {}
            }
        }
        if !late_now.is_empty() {
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("timestamp late resolve"),
            });
            for &i in &late_now {
                let s = &self.slots[i];
                encoder.resolve_query_set(&s.query_set, 0..2, &s.late_resolve, 0);
                encoder.copy_buffer_to_buffer(&s.late_resolve, 0, &s.late_readback, 0, 16);
            }
            queue.submit(Some(encoder.finish()));
            for &i in &late_now {
                let s = &self.slots[i];
                s.state.store(SLOT_LATE_PENDING, Ordering::Release);
                let state = s.state.clone();
                let failed = self.map_failed.clone();
                s.late_readback
                    .slice(..)
                    .map_async(wgpu::MapMode::Read, move |r| {
                        if r.is_err() {
                            failed.fetch_add(1, Ordering::Relaxed);
                        }
                        state.store(
                            if r.is_ok() {
                                SLOT_LATE_READY
                            } else {
                                SLOT_LATE_FAILED
                            },
                            Ordering::Release,
                        );
                    });
            }
        }
        self.stats.map_failed = self.map_failed.load(Ordering::Relaxed);
        out
    }

    /// Waits for every in-flight slot and returns the remaining results.
    fn drain(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<bench::GpuRead> {
        let mut out = Vec::new();
        for _ in 0..32 {
            out.extend(self.collect(device, queue, true));
            if self
                .slots
                .iter()
                .all(|s| s.state.load(Ordering::Acquire) == SLOT_FREE)
            {
                break;
            }
        }
        out
    }
}

/// Everything that exists only while the window does.
struct Gfx {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
    painter: Painter,
    ui: Ui,
    gpu_timer: Option<GpuTimer>,
}

struct App {
    bench: Option<Bench>,
    gfx: Option<Gfx>,
    modifiers: ModifiersState,
    started: Instant,
    last_frame_start: Option<Instant>,
    adapter_info: String,
    exit_code: ExitCode,
    ime_on: bool,
    /// Bench only: the window reached the required size and stayed there.
    ready: bool,
    settle_started: Option<Instant>,
    /// Since when the surface has had the required size without changing.
    stable_since: Option<Instant>,
    last_size: (u32, u32),
    fullscreen_tried: bool,
    /// `--gpu-sync`: wait for each frame's GPU work before starting the next.
    sync_gpu: bool,
    /// Event-loop timeline of the previous frame (see `bench::GapParts`).
    chain_end: Option<Instant>,
    redraw_enter: Option<Instant>,
    redraw_exit: Option<Instant>,
    /// Time in other window events / `about_to_wait` since the last redraw returned.
    events_acc: Duration,
    about_acc: Duration,
}

/// Try borderless fullscreen if the window is still too small after this long.
const FULLSCREEN_AFTER: Duration = Duration::from_millis(500);
/// The surface must keep the required size unchanged this long (covers the
/// macOS fullscreen transition, which lasts several hundred milliseconds).
const STABLE_FOR: Duration = Duration::from_millis(1000);
/// Give up waiting and measure anyway (the verdict will be INVALID).
const GIVE_UP_AFTER: Duration = Duration::from_secs(8);

impl App {
    fn new(bench: bool, sync_gpu: bool) -> Self {
        Self {
            bench: bench.then(|| {
                let mut b = Bench::new((LOGICAL_W, LOGICAL_H), true);
                b.sync_mode = sync_gpu;
                b
            }),
            gfx: None,
            modifiers: ModifiersState::default(),
            started: Instant::now(),
            last_frame_start: None,
            adapter_info: String::new(),
            exit_code: ExitCode::SUCCESS,
            ime_on: false,
            ready: false,
            settle_started: None,
            stable_since: None,
            last_size: (0, 0),
            fullscreen_tried: false,
            sync_gpu: bench && sync_gpu,
            chain_end: None,
            redraw_enter: None,
            redraw_exit: None,
            events_acc: Duration::ZERO,
            about_acc: Duration::ZERO,
        }
    }

    fn create_gfx(&mut self, event_loop: &ActiveEventLoop) {
        let mut attrs = Window::default_attributes()
            .with_title("ParvaMachina — P3 retained UI")
            .with_inner_size(LogicalSize::new(LOGICAL_W, LOGICAL_H));
        if self.bench.is_some() {
            // A title bar and the menu bar eat into the content area (a 1920x1080
            // screen gave 1920x1018). The benchmark needs the full surface.
            attrs = attrs
                .with_decorations(false)
                .with_resizable(false)
                .with_position(LogicalPosition::new(0.0, 0.0));
        }
        let window = Arc::new(event_loop.create_window(attrs).expect("window"));
        let instance = wgpu::Instance::default();
        let surface = instance.create_surface(window.clone()).expect("surface");
        let (adapter, device, queue) = request_gpu(&instance, Some(&surface));
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .expect("surface config");
        // Blend in gamma space, as UI toolkits usually do: prefer a non-sRGB format.
        let caps = surface.get_capabilities(&adapter);
        if let Some(f) = caps.formats.iter().copied().find(|f| !f.has_srgb_suffix()) {
            config.format = f;
        }
        config.present_mode = if self.bench.is_some() {
            wgpu::PresentMode::AutoNoVsync
        } else {
            wgpu::PresentMode::AutoVsync
        };
        config.desired_maximum_frame_latency = 2;
        surface.configure(&device, &config);
        let info = adapter.get_info();
        if let Some(b) = self.bench.as_mut() {
            b.validity.software_adapter = info.device_type == wgpu::DeviceType::Cpu;
        }
        let scale = window.scale_factor();
        self.adapter_info = format!(
            "adapter: {} ({:?}, {:?}) | surface {}x{} px, ölçek {scale}, mantıksal {:.0}x{:.0}, biçim {:?}, present {:?}",
            info.name,
            info.backend,
            info.device_type,
            config.width,
            config.height,
            f64::from(config.width) / scale,
            f64::from(config.height) / scale,
            config.format,
            config.present_mode,
        );
        println!("{}", self.adapter_info);
        let painter = Painter::new(&device, config.format);
        let ui = Ui::new(config.width as f32, config.height as f32, scale as f32);
        window.set_ime_allowed(false);
        if self.bench.is_some() {
            println!(
                "bench: pencere dekorasyonsuz ve gerektiğinde tam ekran olur; ölçüm ~{} kare sürer ve KENDİLİĞİNDEN biter, pencere kapanır.\n       İptal: Esc (sonuç INVALID, çıkış kodu 2). Esc çalışmazsa: Cmd+Q ya da Cmd+Tab ile terminale geçip Ctrl+C.",
                bench::PASSES * bench::PASS_FRAMES
            );
        }
        let gpu_timer = if self.bench.is_some() {
            let timer = GpuTimer::new(&device, &queue);
            match (&timer, self.bench.as_mut()) {
                (Some(t), _) => println!(
                    "GPU zamanı: TIMESTAMP_QUERY var (render pass başı/sonu), tick = {} ns | adapter: INSIDE_ENCODERS {} INSIDE_PASSES {} | yuva {}",
                    t.period_ns,
                    adapter
                        .features()
                        .contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS),
                    adapter
                        .features()
                        .contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES),
                    TIMER_SLOTS
                ),
                (None, Some(b)) => {
                    b.validity.gpu_supported = false;
                    println!(
                        "GPU zamanı: TIMESTAMP_QUERY YOK; GPU süresi ölçülemez, sonuç INVALID olacak"
                    );
                }
                _ => {}
            }
            timer
        } else {
            None
        };
        self.gfx = Some(Gfx {
            window,
            surface,
            config,
            device,
            queue,
            painter,
            ui,
            gpu_timer,
        });
    }

    /// Bench only: waits (without rendering or counting frames) until the
    /// surface has the required logical size and has kept it, unchanged, for
    /// `STABLE_FOR`. Time-based, not event-based: if the plain undecorated window
    /// is too small after `FULLSCREEN_AFTER`, borderless fullscreen is requested
    /// once and the same stability rule then covers its transition. After
    /// `GIVE_UP_AFTER` it measures anyway and the verdict will be INVALID.
    /// Returns `true` when measurement may start.
    fn bench_window_ready(&mut self) -> bool {
        if self.ready {
            return true;
        }
        let Some(g) = self.gfx.as_mut() else {
            return false;
        };
        let now = Instant::now();
        let start = *self.settle_started.get_or_insert(now);
        let size = g.window.inner_size();
        let dims = (size.width, size.height);
        if dims != self.last_size {
            self.last_size = dims;
            self.stable_since = None;
        }
        if size.width > 0 && size.height > 0 && dims != (g.config.width, g.config.height) {
            g.config.width = size.width;
            g.config.height = size.height;
            g.surface.configure(&g.device, &g.config);
            g.ui.resize(size.width as f32, size.height as f32);
        }
        let scale = g.window.scale_factor();
        let (lw, lh) = (
            f64::from(size.width) / scale,
            f64::from(size.height) / scale,
        );
        let ok = lw + 0.5 >= LOGICAL_W && lh + 0.5 >= LOGICAL_H;
        if ok {
            let since = *self.stable_since.get_or_insert(now);
            if now - since >= STABLE_FOR {
                self.ready = true;
            }
        } else {
            self.stable_since = None;
            if !self.fullscreen_tried && now - start >= FULLSCREEN_AFTER {
                self.fullscreen_tried = true;
                println!(
                    "pencere {lw:.0}x{lh:.0} mantıksal px; tam ekran isteniyor (macOS geçiş animasyonu bitene kadar beklenecek)"
                );
                g.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            }
        }
        if !self.ready && now - start >= GIVE_UP_AFTER {
            self.ready = true;
        }
        if self.ready {
            println!(
                "pencere hazır: {lw:.0}x{lh:.0} mantıksal px ({}x{} px), ölçek {scale}, tam ekran denemesi: {}, bekleme {:.1} s",
                size.width,
                size.height,
                self.fullscreen_tried,
                (now - start).as_secs_f64()
            );
        } else {
            g.window.request_redraw();
        }
        self.ready
    }

    /// Runs one redraw and timestamps its entry and exit (the exit includes
    /// the drops of everything the frame created).
    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        self.redraw_enter = Some(Instant::now());
        self.redraw_inner(event_loop);
        self.redraw_exit = Some(Instant::now());
        self.events_acc = Duration::ZERO;
        self.about_acc = Duration::ZERO;
    }

    fn redraw_inner(&mut self, event_loop: &ActiveEventLoop) {
        if self.bench.is_some() && !self.bench_window_ready() {
            return;
        }
        let Some(g) = self.gfx.as_mut() else { return };
        let t0 = Instant::now();

        let mut stages = Stages::default();
        // Script (input handling) and per-frame state sync. A frame that is
        // skipped below is retried without running its script again.
        if let Some(bench) = self.bench.as_mut()
            && !bench.step(&mut g.ui)
        {
            self.finish_bench(event_loop);
            return;
        }
        let t_script = Instant::now();
        stages.script = t_script - t0;
        let time_ms = if self.bench.is_some() {
            g.ui.time_ms
        } else {
            self.started.elapsed().as_secs_f64() * 1000.0
        };
        g.ui.update(time_ms);
        let t1 = Instant::now();
        stages.update = t1 - t_script;

        g.ui.layout();
        let t2 = Instant::now();
        stages.layout = t2 - t1;

        g.painter.begin(g.config.width, g.config.height);
        paint_ui(&mut g.ui, &mut g.painter, &g.queue);
        let t3 = Instant::now();
        stages.paint = t3 - t2;

        let acquired = match g.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            other => {
                if matches!(
                    other,
                    wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost
                ) {
                    g.surface.configure(&g.device, &g.config);
                }
                if let Some(bench) = self.bench.as_mut() {
                    bench.validity.skipped += 1;
                }
                g.window.request_redraw();
                return;
            }
        };
        let t4 = Instant::now();
        stages.acquire = t4 - t3;
        // The frame is going to be recorded: now (not on skipped attempts) it
        // closes the previous frame's period.
        if let Some(bench) = self.bench.as_mut() {
            if let Some(prev) = self.last_frame_start {
                bench.set_period(t0 - prev);
                // Where the time between the previous frame's last stage and
                // this frame's start went.
                if let (Some(chain), Some(exit), Some(enter)) =
                    (self.chain_end, self.redraw_exit, self.redraw_enter)
                {
                    let between = enter.saturating_duration_since(exit);
                    bench.set_gap(bench::GapParts {
                        tail: exit.saturating_duration_since(chain),
                        events: self.events_acc,
                        about: self.about_acc,
                        os_loop: between.saturating_sub(self.events_acc + self.about_acc),
                        pre: t0.saturating_duration_since(enter),
                    });
                }
            }
            self.last_frame_start = Some(t0);
        }
        let frame_index = self.bench.as_ref().map_or(0, |b| b.total_frames);
        let inflight = g.gpu_timer.as_ref().map_or(0, GpuTimer::inflight);
        let slot = g.gpu_timer.as_mut().and_then(GpuTimer::begin);
        g.painter.upload(&g.device, &g.queue);
        let view = acquired
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        encode_and_submit(
            &g.device,
            &g.queue,
            &g.painter,
            &view,
            g.gpu_timer.as_ref().zip(slot),
        );
        if let (Some(t), Some(s)) = (g.gpu_timer.as_mut(), slot) {
            t.after_submit(s, frame_index);
        }
        if let (Some(bench), Some(t)) = (self.bench.as_mut(), g.gpu_timer.as_ref()) {
            bench.set_submit(
                frame_index,
                bench::SubmitInfo {
                    inflight,
                    submit_ns: t.now_ns(),
                    slot: slot.is_some(),
                },
            );
        }
        let t5 = Instant::now();
        stages.submit = t5 - t4;

        g.window.pre_present_notify();
        g.queue.present(acquired);
        let t6 = Instant::now();
        stages.present = t6 - t5;

        // IME candidate window follows the caret while the field is focused.
        let t_ime = Instant::now();
        if g.ui.focused != self.ime_on {
            self.ime_on = g.ui.focused;
            g.window.set_ime_allowed(self.ime_on);
        }
        if self.ime_on {
            let a = g.ui.ime_area_px();
            g.window.set_ime_cursor_area(
                PhysicalPosition::new(f64::from(a.x), f64::from(a.y)),
                PhysicalSize::new(f64::from(a.w), f64::from(a.h)),
            );
        }
        g.ui.dirty = g.ui.focused; // caret blink keeps the loop alive
        let t7 = Instant::now();
        stages.ime = t7 - t_ime;

        // `--gpu-sync`: let the GPU finish this frame before the next one starts,
        // so no other frame is in flight while it is timed. A wait, not work:
        // excluded from the CPU work like `acquire`.
        let mut gpu_results = Vec::new();
        if self.sync_gpu
            && let Some(t) = g.gpu_timer.as_mut()
        {
            gpu_results = t.drain(&g.device, &g.queue);
        }
        let t_query = Instant::now();
        stages.sync = t_query - t7;

        // GPU timestamps that have finished by now (frames submitted earlier).
        if let Some(t) = g.gpu_timer.as_mut() {
            gpu_results.extend(t.collect(&g.device, &g.queue, false));
        }
        stages.query = t_query.elapsed();
        self.chain_end = Some(Instant::now());

        if let Some(bench) = self.bench.as_mut() {
            let period_ns = g.gpu_timer.as_ref().map_or(1.0, |t| t.period_ns);
            for r in gpu_results {
                bench.set_read(r, period_ns);
            }
            let scale = g.window.scale_factor();
            bench.observe_size(
                f64::from(g.config.width) / scale,
                f64::from(g.config.height) / scale,
            );
            bench.record(t6 - t0, stages);
            if bench.done() {
                self.finish_bench(event_loop);
                return;
            }
        }
        if self.bench.is_some() {
            g.window.request_redraw();
        }
    }

    fn finish_bench(&mut self, event_loop: &ActiveEventLoop) {
        // Collect the GPU times of the last frames still in flight.
        if let (Some(bench), Some(g)) = (self.bench.as_mut(), self.gfx.as_mut())
            && let Some(t) = g.gpu_timer.as_mut()
        {
            let period_ns = t.period_ns;
            for r in t.drain(&g.device, &g.queue) {
                bench.set_read(r, period_ns);
            }
            bench.timer_stats = t.stats;
            bench.timer_period_ns = t.period_ns;
        }
        if let (Some(bench), Some(g)) = (self.bench.as_ref(), self.gfx.as_ref()) {
            let st = g.ui.stats();
            let extra = format!(
                "{}\nsatır: {} toplam, {} havuz düğümü, düğüm sayısı {}\nparley: {} şekillendirme, {} cache isabeti, {} cache girdisi | glyph atlas: {} raster, {} sıfırlama | örnek sayısı son kare: {} (kapasite {})",
                self.adapter_info,
                st.total_rows,
                st.pool_rows,
                st.nodes,
                g.ui.text.stats.shapes,
                g.ui.text.stats.hits,
                g.ui.text.cached(),
                g.painter.stats.glyphs_rasterized,
                g.painter.stats.atlas_resets,
                g.painter.stats.instances,
                g.painter.stats.instance_capacity,
            );
            print!("{}", bench.report("BENCH_RESULT", &extra));
            self.exit_code = match bench.verdict() {
                bench::Verdict::Pass => ExitCode::SUCCESS,
                bench::Verdict::Fail => ExitCode::from(1),
                bench::Verdict::Invalid => ExitCode::from(2),
                bench::Verdict::Diagnostic => ExitCode::from(3),
            };
        }
        event_loop.exit();
    }
}

fn encode_and_submit(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    painter: &Painter,
    view: &wgpu::TextureView,
    timer: Option<(&GpuTimer, usize)>,
) {
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("ui frame"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ui pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: f64::from(widgets::pal::BG.0[0]),
                        g: f64::from(widgets::pal::BG.0[1]),
                        b: f64::from(widgets::pal::BG.0[2]),
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: timer.map(|(t, slot)| t.pass_writes(slot)),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        painter.draw(&mut pass);
    }
    if let Some((t, slot)) = timer {
        t.encode_resolve(&mut encoder, slot);
    }
    queue.submit(Some(encoder.finish()));
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_none() {
            self.create_gfx(event_loop);
            if let Some(g) = &self.gfx {
                g.window.request_redraw();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let started = Instant::now();
        let is_redraw = matches!(event, WindowEvent::RedrawRequested);
        self.window_event_inner(event_loop, id, event);
        if !is_redraw {
            self.events_acc += started.elapsed();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let started = Instant::now();
        self.about_to_wait_inner(event_loop);
        self.about_acc += started.elapsed();
    }
}

impl App {
    fn window_event_inner(
        &mut self,
        event_loop: &ActiveEventLoop,
        _id: WindowId,
        event: WindowEvent,
    ) {
        let Some(g) = self.gfx.as_mut() else { return };
        let bench_mode = self.bench.is_some();
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if self.ready
                    && let Some(b) = self.bench.as_mut()
                    && (size.width, size.height) != (g.config.width, g.config.height)
                {
                    b.validity.resizes += 1;
                }
                if size.width > 0 && size.height > 0 {
                    g.config.width = size.width;
                    g.config.height = size.height;
                    g.surface.configure(&g.device, &g.config);
                    g.ui.resize(size.width as f32, size.height as f32);
                    g.window.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if self.ready
                    && let Some(b) = self.bench.as_mut()
                {
                    b.validity.scale_changes += 1;
                }
                let size = g.window.inner_size();
                g.ui = Ui::new(size.width as f32, size.height as f32, scale_factor as f32);
                g.window.request_redraw();
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            // Esc cancels the benchmark (verdict INVALID, exit code 2).
            WindowEvent::KeyboardInput { event, .. }
                if bench_mode
                    && event.state == ElementState::Pressed
                    && event.logical_key == WKey::Named(NamedKey::Escape) =>
            {
                if let Some(b) = self.bench.as_mut() {
                    b.validity.cancelled = true;
                }
                self.finish_bench(event_loop);
            }
            // Real input is ignored while the scripted benchmark drives the UI.
            _ if bench_mode => {}
            WindowEvent::CursorMoved { position, .. } => {
                g.ui.pointer_moved(position.x as f32, position.y as f32);
                g.window.request_redraw();
            }
            WindowEvent::CursorLeft { .. } => {
                g.ui.pointer_left();
                g.window.request_redraw();
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let (x, y) = g.ui_pointer();
                g.ui.pointer_pressed(x, y);
                g.window.request_redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y * 3.0 * 28.0 * g.ui.scale,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32,
                };
                g.ui.scroll_by(-dy);
                g.window.request_redraw();
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let shift = self.modifiers.shift_key();
                let command = self.modifiers.super_key() || self.modifiers.control_key();
                match &event.logical_key {
                    WKey::Named(NamedKey::Backspace) => g.ui.key(Key::Backspace, shift),
                    WKey::Named(NamedKey::Delete) => g.ui.key(Key::Delete, shift),
                    WKey::Named(NamedKey::ArrowLeft) => g.ui.key(Key::Left, shift),
                    WKey::Named(NamedKey::ArrowRight) => g.ui.key(Key::Right, shift),
                    WKey::Named(NamedKey::Home) => g.ui.key(Key::Home, shift),
                    WKey::Named(NamedKey::End) => g.ui.key(Key::End, shift),
                    WKey::Named(NamedKey::Escape) => g.ui.key(Key::Escape, shift),
                    WKey::Character(c) if command && c.eq_ignore_ascii_case("a") => {
                        g.ui.key(Key::SelectAll, shift);
                    }
                    _ if command => {}
                    _ => {
                        if let Some(t) = &event.text
                            && !t.chars().any(char::is_control)
                        {
                            g.ui.key_text(t);
                        }
                    }
                }
                g.window.request_redraw();
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                g.ui.ime_preedit(&text, cursor);
                g.window.request_redraw();
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                g.ui.ime_commit(&text);
                g.window.request_redraw();
            }
            _ => {}
        }
    }

    fn about_to_wait_inner(&mut self, event_loop: &ActiveEventLoop) {
        let Some(g) = self.gfx.as_ref() else { return };
        if self.bench.is_some() {
            if self.ready {
                event_loop.set_control_flow(ControlFlow::Poll);
            } else {
                // Waiting for the window: poll the size every 30 ms, no busy loop.
                event_loop.set_control_flow(ControlFlow::WaitUntil(
                    Instant::now() + Duration::from_millis(30),
                ));
                g.window.request_redraw();
            }
        } else if g.ui.focused {
            // Caret blink.
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + Duration::from_millis(265),
            ));
            g.window.request_redraw();
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
}

impl Gfx {
    fn ui_pointer(&self) -> (f32, f32) {
        self.ui.pointer_position()
    }
}

// --------------------------------------------------------------- selftest ----

/// Headless render of selected script frames; verifies the whole paint path
/// (shader, atlas, glyphs) without a window. Writes PPM screenshots.
fn selftest(dir: &str) -> ExitCode {
    const W: u32 = 1280;
    const H: u32 = 800;
    let instance = wgpu::Instance::default();
    let (_adapter, device, queue) = request_gpu(&instance, None);
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut painter = Painter::new(&device, format);
    let mut ui = Ui::new(W as f32, H as f32, 1.0);
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen"),
        size: wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: u64::from(W * H * 4),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    // (script frame to render, screenshot name)
    let shots: [(usize, &str); 4] = [
        (230, "scroll"),
        (610, "sort"),
        (680, "tooltip"),
        (1105, "ime"),
    ];
    let mut ok = true;
    let mut frame = 0usize;
    let last = shots[shots.len() - 1].0;
    // Replay the script prefix of each phase so state matches the benchmark.
    let mut replay: Vec<usize> = (0..=230).collect();
    replay.extend(400..=610);
    replay.extend(640..=680);
    replay.extend(1000..=last);
    for f in replay {
        bench::script(f, &mut ui);
        ui.update(ui.time_ms);
        ui.layout();
        let shot = shots.iter().find(|(sf, _)| *sf == f);
        if f % 40 == 0 || shot.is_some() {
            painter.begin(W, H);
            paint_ui(&mut ui, &mut painter, &queue);
            painter.upload(&device, &queue);
            encode_and_submit(&device, &queue, &painter, &view, None);
        }
        if let Some((_, name)) = shot {
            let mut enc =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &target,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(W * 4),
                        rows_per_image: Some(H),
                    },
                },
                wgpu::Extent3d {
                    width: W,
                    height: H,
                    depth_or_array_layers: 1,
                },
            );
            queue.submit(Some(enc.finish()));
            let slice = readback.slice(..);
            slice.map_async(wgpu::MapMode::Read, |r| r.expect("map"));
            device
                .poll(wgpu::PollType::wait_indefinitely())
                .expect("poll");
            let data = slice.get_mapped_range().expect("range").to_vec();
            readback.unmap();
            let bg = widgets::pal::BG.0;
            let bg8 = [
                (bg[0] * 255.0).round() as u8,
                (bg[1] * 255.0).round() as u8,
                (bg[2] * 255.0).round() as u8,
            ];
            let painted = data
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[0..3] != bg8)
                .count();
            let st = ui.stats();
            println!(
                "{name}: painted pixels {painted}, instances {}, glyphs rasterized {}, nodes {}, pool rows {}, tooltip levels {} (locked {}), filter rows {}",
                painter.stats.instances,
                painter.stats.glyphs_rasterized,
                st.nodes,
                st.pool_rows,
                st.tip_levels,
                ui.tip_locked(),
                ui.view_len(),
            );
            if painted < 10_000 {
                eprintln!("FAIL {name}: almost nothing was painted");
                ok = false;
            }
            let mut ppm = format!("P6\n{W} {H}\n255\n").into_bytes();
            for p in data.as_chunks::<4>().0 {
                ppm.extend_from_slice(&p[0..3]);
            }
            let path = format!("{dir}/selftest-{name}.ppm");
            if let Err(e) = std::fs::write(&path, ppm) {
                eprintln!("cannot write {path}: {e}");
            }
        }
        frame += 1;
    }
    // GPU timestamp path (lavapipe: the numbers mean nothing, the plumbing does).
    match GpuTimer::new(&device, &queue) {
        None => println!("gpu timer: TIMESTAMP_QUERY yok (atlandı)"),
        Some(mut timer) => {
            let mut got = Vec::new();
            for i in 0..40 {
                let slot = timer.begin();
                painter.begin(W, H);
                paint_ui(&mut ui, &mut painter, &queue);
                painter.upload(&device, &queue);
                encode_and_submit(&device, &queue, &painter, &view, timer.next_timer(slot));
                if let Some(s) = slot {
                    timer.after_submit(s, i);
                }
                got.extend(timer.collect(&device, &queue, true));
            }
            got.extend(timer.drain(&device, &queue));
            let durations: Vec<f64> = got
                .iter()
                .filter_map(|r| bench::gpu_duration(r.t0, r.t1, timer.period_ns))
                .map(|d| d.as_secs_f64() * 1000.0)
                .collect();
            let late_ok = got
                .iter()
                .filter(|r| {
                    r.late
                        .is_some_and(|(a, b)| bench::gpu_duration(a, b, timer.period_ns).is_some())
                })
                .count();
            println!(
                "gpu timer: {} okundu, {} / 40 kare ölçüldü (geç çözümleme geçerli: {late_ok}), ortalama {:.3} ms (lavapipe), dolu yuva {}",
                got.len(),
                durations.len(),
                durations.iter().sum::<f64>() / durations.len().max(1) as f64,
                timer.stats.busy_skips
            );
            if durations.len() != 40 || late_ok != 40 {
                eprintln!("FAIL: GPU zaman damgası okunamadı");
                ok = false;
            }
        }
    }
    println!("selftest frames: {frame}");
    if painter.stats.glyphs_rasterized == 0 {
        eprintln!("FAIL: no glyph was rasterized (no system font?)");
        ok = false;
    }
    if ok {
        println!("SELFTEST PASS");
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Runs the benchmark script without a window and times only the CPU-side
/// stages (script input, update, layout, paint). Not the gate: there is no
/// present, no real GPU, and the host is not the target machine.
fn cpu_bench(scale: f32) -> ExitCode {
    let (w, h) = ((1920.0 * scale) as u32, (1080.0 * scale) as u32);
    let instance = wgpu::Instance::default();
    let (_adapter, device, queue) = request_gpu(&instance, None);
    let mut painter = Painter::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let mut ui = Ui::new(w as f32, h as f32, scale);
    let mut bench = Bench::new((1920.0, 1080.0), false);
    let started = Instant::now();
    loop {
        let t0 = Instant::now();
        let mut stages = Stages::default();
        if !bench.step(&mut ui) {
            break;
        }
        ui.update(ui.time_ms);
        let t1 = Instant::now();
        stages.update = t1 - t0;
        ui.layout();
        let t2 = Instant::now();
        stages.layout = t2 - t1;
        painter.begin(w, h);
        paint_ui(&mut ui, &mut painter, &queue);
        painter.upload(&device, &queue);
        let t3 = Instant::now();
        stages.paint = t3 - t2;
        bench.record(t3 - t0, stages);
        // Retire queued writes so memory stays flat; this is not timed.
        queue.submit(None);
        let _ = device.poll(wgpu::PollType::Poll);
    }
    let st = ui.stats();
    let extra = format!(
        "CPU-only: update + layout + paint + buffer upload, 1920x1080 logical = {w}x{h} px, scale {scale}, no window/present, lavapipe\nwall {:.1}s | satır {} toplam, {} havuz düğümü, düğüm {} | parley {} şekillendirme / {} isabet / {} girdi | atlas {} raster, {} sıfırlama",
        started.elapsed().as_secs_f64(),
        st.total_rows,
        st.pool_rows,
        st.nodes,
        ui.text.stats.shapes,
        ui.text.stats.hits,
        ui.text.cached(),
        painter.stats.glyphs_rasterized,
        painter.stats.atlas_resets,
    );
    print!("{}", bench.report("CPU_ONLY_RESULT", &extra));
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--cpu-bench") {
        let scale = args
            .iter()
            .position(|a| a == "--scale")
            .and_then(|p| args.get(p + 1))
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(2.0);
        return cpu_bench(scale);
    }
    if let Some(pos) = args.iter().position(|a| a == "--selftest") {
        let dir = args.get(pos + 1).map(String::as_str).unwrap_or(".");
        return selftest(dir);
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "usage: ui_retained [--bench [--gpu-sync] | --selftest DIR | --cpu-bench [--scale N]]"
        );
        return ExitCode::SUCCESS;
    }
    let bench = args.iter().any(|a| a == "--bench");
    let sync_gpu = args.iter().any(|a| a == "--gpu-sync");
    let event_loop = EventLoop::new().expect("event loop");
    let mut app = App::new(bench, sync_gpu);
    event_loop.run_app(&mut app).expect("run");
    app.exit_code
}
