//! The client loop with a trivial game: the module's callbacks, the session restart, and an overlay
//! that fails.
//!
//! The loop tests run offscreen (lavapipe in the container); without a usable adapter they skip
//! with a message, and `PARVA_REQUIRE_GPU=1` turns the missing adapter into a failure. The session
//! test needs no GPU.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use parva_app::{
    App, AppConfig, AppError, FrameCx, FrameTimes, GameModule, HostHandle, OffscreenOptions,
    Overlay, OverlayCx,
};
use parva_gfx::{GfxError, wgpu};
use parva_host::{
    HostConfig, PauseCondition, Speed, Status, Stopwatch, SubmitError, TimelineConfig,
};
use parva_map::{
    BakedMap, BorderPolyline, Borders, IdRaster, MapGraph, MapSize, Province, ProvinceId,
    ProvinceKind,
};
use parva_sim::{
    ApplyCtx, ByteReader, CanonWriter, Command, DayCalendar, DecodeError, Denial, Issuer, Sim,
    SimBuilder, Snapshot, World,
};
use parva_text::FamilyChoice;
use parva_ui::UiEvent;

fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

/// A 12 x 6 map of two land provinces and a sea, built by hand.
fn tiny_map() -> Arc<BakedMap> {
    let size = MapSize::new(12, 6).expect("size");
    let mut ids = vec![3u16; 12];
    for _ in 1..5 {
        let mut row = vec![1u16; 6];
        row.extend(vec![2u16; 6]);
        ids.extend(row);
    }
    ids.extend(vec![3u16; 12]);
    let provinces = [
        (1u16, "alpha", ProvinceKind::Land),
        (2, "beta", ProvinceKind::Land),
        (3, "sea", ProvinceKind::Water),
    ]
    .iter()
    .map(|&(id, key, kind)| {
        let mut aabb = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
        let mut count = 0;
        for (i, &value) in ids.iter().enumerate() {
            if value == id {
                let (x, y) = ((i % 12) as i32, (i / 12) as i32);
                aabb = [
                    aabb[0].min(x),
                    aabb[1].min(y),
                    aabb[2].max(x),
                    aabb[3].max(y),
                ];
                count += 1;
            }
        }
        Province {
            id: ProvinceId(id),
            key: key.to_owned(),
            kind,
            center: [(aabb[0] + aabb[2]) / 2, (aabb[1] + aabb[3]) / 2],
            aabb,
            pixel_count: count,
        }
    })
    .collect();
    let graph = MapGraph::from_links(provinces, &[]).expect("graph");
    // One polyline per unit pixel edge between different provinces, in corner coordinates.
    let at = |x: usize, y: usize| ids[y * 12 + x % 12];
    let mut edges: BTreeMap<(u16, u16), Vec<[[i32; 2]; 2]>> = BTreeMap::new();
    for y in 0..6usize {
        for x in 0..12usize {
            let (id, right) = (at(x, y), at(x + 1, y));
            if id != right {
                edges
                    .entry((id.min(right), id.max(right)))
                    .or_default()
                    .push([[x as i32 + 1, y as i32], [x as i32 + 1, y as i32 + 1]]);
            }
            if y + 1 < 6 {
                let below = at(x, y + 1);
                if id != below {
                    edges
                        .entry((id.min(below), id.max(below)))
                        .or_default()
                        .push([[x as i32, y as i32 + 1], [x as i32 + 1, y as i32 + 1]]);
                }
            }
        }
    }
    let (mut polylines, mut points) = (Vec::new(), Vec::new());
    for ((a, b), list) in edges {
        for edge in list {
            polylines.push(BorderPolyline {
                a: ProvinceId(a),
                b: ProvinceId(b),
                start: points.len() as u32,
                len: 2,
            });
            points.extend(edge);
        }
    }
    let borders = Borders::new(polylines, points).expect("borders");
    let raster = IdRaster::new(size, ids).expect("raster");
    Arc::new(BakedMap::new(1, graph, borders, raster).expect("map"))
}

fn empty_sim() -> Sim {
    SimBuilder::new(Arc::new(DayCalendar))
        .build(World::new())
        .expect("an empty simulation")
}

fn paused() -> HostConfig {
    HostConfig {
        speed: Speed::Paused,
        ..HostConfig::default()
    }
}

/// Counts what the loop does to it.
#[derive(Default)]
struct Recorder {
    builds: u32,
    updates: u64,
    frames_done: u64,
    exit_at: Option<u64>,
    overlay_failure: Option<String>,
    last_frame_times: Option<FrameTimes>,
    events: Vec<UiEvent>,
    split_passes: bool,
    gpu_times: Vec<parva_gfx::GpuFrameTime>,
    /// Whether the session the loop started records a timeline.
    has_timeline: Option<bool>,
    /// The family of the interface text during the last frame, and whether the machine has the
    /// family the font test configures.
    ui_family: Option<(FamilyChoice, bool)>,
}

impl GameModule for Recorder {
    fn build(&mut self, cx: &mut FrameCx<'_>) -> Result<(), AppError> {
        self.builds += 1;
        self.has_timeline = Some(cx.host.timeline_info()?.is_some());
        Ok(())
    }

    fn update(&mut self, cx: &mut FrameCx<'_>) {
        self.updates += 1;
        self.overlay_failure = cx.overlay_failure.map(str::to_owned);
        let family = cx.text.ui_family().clone();
        self.ui_family = Some((family, cx.text.fonts.has_family(CONFIGURED_FAMILY)));
        *cx.split_passes = self.split_passes;
        if Some(cx.frame) == self.exit_at {
            cx.request_exit();
        }
    }

    fn ui_event(&mut self, _cx: &mut FrameCx<'_>, event: UiEvent) {
        self.events.push(event);
    }

    fn map_clicked(&mut self, _cx: &mut FrameCx<'_>, _province: Option<parva_map::ProvinceId>) {}

    fn frame_done(&mut self, _cx: &mut FrameCx<'_>, times: &FrameTimes) {
        self.frames_done += 1;
        self.last_frame_times = Some(times.clone());
        self.gpu_times.extend(times.gpu_arrived.iter().copied());
    }
}

fn run(
    module: Recorder,
    overlay: Option<Box<dyn Overlay>>,
    frames: u64,
) -> Option<parva_app::OffscreenOutcome<Recorder>> {
    run_with(AppConfig::default(), module, overlay, frames)
}

fn run_with(
    config: AppConfig,
    module: Recorder,
    overlay: Option<Box<dyn Overlay>>,
    frames: u64,
) -> Option<parva_app::OffscreenOutcome<Recorder>> {
    let mut app = App::new(config, tiny_map(), empty_sim(), module);
    if let Some(overlay) = overlay {
        app = app.with_overlay(overlay);
    }
    let options = OffscreenOptions {
        size: (96, 48),
        scale: 1.0,
        frames,
        frame_interval: Duration::ZERO,
        capture: true,
    };
    match app.run_offscreen(&options) {
        Ok(outcome) => Some(outcome),
        Err(AppError::Gfx(GfxError::NoAdapter(why))) => {
            assert!(
                !env_is_one("PARVA_REQUIRE_GPU"),
                "PARVA_REQUIRE_GPU=1 but no adapter is available: {why}"
            );
            eprintln!("SKIP: no GPU adapter ({why})");
            None
        }
        Err(other) => panic!("the offscreen run failed: {other}"),
    }
}

/// A family of the development container that is not its system UI font.
const CONFIGURED_FAMILY: &str = "DejaVu Sans Mono";

#[test]
fn the_interface_is_set_in_the_configured_font_family() {
    let family_of = |name: Option<&str>| {
        let config = AppConfig {
            ui_font_family: name.map(str::to_owned),
            ..AppConfig::default()
        };
        run_with(config, Recorder::default(), None, 1)
            .map(|outcome| outcome.module.ui_family.expect("a frame ran"))
    };
    let Some((family, installed)) = family_of(None) else {
        return;
    };
    assert_eq!(family, FamilyChoice::SystemUi, "the default");
    let Some((family, _)) = family_of(Some("No Such Family")) else {
        return;
    };
    assert_eq!(
        family,
        FamilyChoice::SystemUi,
        "a name no font has falls back"
    );
    if !installed {
        assert!(
            !env_is_one("PARVA_REQUIRE_FONTS"),
            "PARVA_REQUIRE_FONTS=1 but {CONFIGURED_FAMILY} is not installed"
        );
        eprintln!("SKIP: {CONFIGURED_FAMILY} is not installed");
        return;
    }
    let Some((family, _)) = family_of(Some(CONFIGURED_FAMILY)) else {
        return;
    };
    assert_eq!(family, FamilyChoice::Named(CONFIGURED_FAMILY.to_owned()));
}

#[test]
fn the_session_records_a_timeline_only_when_the_configuration_asks_for_one() {
    // The default configuration records none.
    let Some(outcome) = run(Recorder::default(), None, 1) else {
        return;
    };
    assert_eq!(outcome.module.has_timeline, Some(false));

    let config = AppConfig {
        timeline: Some(TimelineConfig::default()),
        ..AppConfig::default()
    };
    let Some(outcome) = run_with(config, Recorder::default(), None, 1) else {
        return;
    };
    assert_eq!(outcome.module.has_timeline, Some(true));
}

#[test]
fn the_loop_builds_once_updates_every_frame_and_draws_the_map() {
    let Some(outcome) = run(Recorder::default(), None, 12) else {
        return;
    };
    assert_eq!(outcome.frames, 12);
    assert_eq!(outcome.module.builds, 1);
    assert_eq!(outcome.module.updates, 12);
    assert_eq!(outcome.module.frames_done, 12);
    assert!(outcome.gpu_errors.0 == 0, "{:?}", outcome.gpu_errors);

    let times = outcome.module.last_frame_times.expect("frame times");
    assert_eq!(times.index, 11);
    assert!(
        times.acquire.is_zero(),
        "an offscreen frame waits for no drawable"
    );
    // The map fills the target: the pixels are not all one colour.
    let pixels = outcome.pixels.expect("a capture");
    assert_eq!(pixels.len(), 96 * 48 * 4);
    let first = &pixels[..4];
    assert!(
        pixels.as_chunks::<4>().0.iter().any(|pixel| pixel != first),
        "the frame is one flat colour"
    );
}

#[test]
fn one_pass_and_two_timed_passes_draw_the_same_picture() {
    let Some(one) = run(Recorder::default(), None, 6) else {
        return;
    };
    let split = Recorder {
        split_passes: true,
        ..Recorder::default()
    };
    let Some(two) = run(split, None, 6) else {
        return;
    };
    assert_eq!(one.gpu_errors.0, 0, "{:?}", one.gpu_errors);
    assert_eq!(two.gpu_errors.0, 0, "{:?}", two.gpu_errors);
    assert_eq!(
        one.pixels.expect("a capture"),
        two.pixels.expect("a capture"),
        "the split is a diagnostic: the picture must not change"
    );
    // The CPU phases are recorded; the split frames carry a stamp pair per pass when the device
    // can time them, the one-pass frames none.
    let times = one.module.last_frame_times.expect("frame times");
    assert!(times.phases.total() > Duration::ZERO);
    assert!(times.phases.total() <= times.cpu_work);
    let all_one: Vec<_> = one.module.gpu_times.iter().chain(&one.gpu_times).collect();
    assert!(all_one.iter().all(|t| t.passes.iter().all(Option::is_none)));
    let all_two: Vec<_> = two.module.gpu_times.iter().chain(&two.gpu_times).collect();
    for time in &all_two {
        let (map, ui) = (
            time.passes[0].expect("map pass"),
            time.passes[1].expect("ui pass"),
        );
        assert_eq!(map.0, time.ticks.0);
        assert_eq!(ui.1, time.ticks.1);
        assert!(map.0 <= map.1 && ui.0 <= ui.1);
    }
    eprintln!(
        "timed frames: one pass {}, two passes {}",
        all_one.len(),
        all_two.len()
    );
}

#[test]
fn a_module_can_end_the_run_early() {
    let module = Recorder {
        exit_at: Some(4),
        ..Recorder::default()
    };
    let Some(outcome) = run(module, None, 50) else {
        return;
    };
    assert_eq!(outcome.frames, 5, "frames 0 to 4 were drawn");
    assert_eq!(outcome.module.updates, 5);
}

#[test]
fn a_fixed_surface_without_area_or_with_an_overlay_is_refused() {
    let overlay = || Box::new(Panicky { frames: 0 }) as Box<dyn Overlay>;
    for (size, overlay, why) in [
        ((1920, 1080), Some(overlay()), "overlay"),
        ((0, 0), None, "at least 1 pixel"),
        ((1920, 0), None, "at least 1 pixel"),
    ] {
        let config = AppConfig {
            surface_size: Some(size),
            ..AppConfig::default()
        };
        let mut app = App::new(config, tiny_map(), empty_sim(), Recorder::default());
        if let Some(overlay) = overlay {
            app = app.with_overlay(overlay);
        }
        // Refused before a window is opened, so this needs no display.
        match app.run() {
            Err(AppError::Module(message)) => assert!(message.contains(why), "{message}"),
            Err(other) => panic!("{size:?}: {other}"),
            Ok(_) => panic!("{size:?} started"),
        }
    }
}

/// An overlay that panics on its third frame.
struct Panicky {
    frames: u32,
}

impl Overlay for Panicky {
    fn prepare(&mut self, _cx: &mut OverlayCx<'_>) -> Result<bool, GfxError> {
        self.frames += 1;
        assert!(self.frames < 3, "the overlay breaks");
        Ok(false)
    }

    fn draw(&self, _pass: &mut wgpu::RenderPass<'_>) {}

    fn name(&self) -> &str {
        "panicky"
    }
}

/// An overlay whose GPU work fails.
struct Failing;

impl Overlay for Failing {
    fn prepare(&mut self, _cx: &mut OverlayCx<'_>) -> Result<bool, GfxError> {
        Err(GfxError::Invalid("no good".to_owned()))
    }

    fn draw(&self, _pass: &mut wgpu::RenderPass<'_>) {}
}

#[test]
fn an_overlay_that_panics_is_switched_off_and_the_game_goes_on() {
    let Some(outcome) = run(
        Recorder::default(),
        Some(Box::new(Panicky { frames: 0 })),
        10,
    ) else {
        return;
    };
    assert_eq!(outcome.frames, 10, "every frame was still drawn");
    assert_eq!(outcome.module.updates, 10);
    let failure = outcome.overlay_failure.expect("the failure is recorded");
    assert!(failure.contains("panicky panicked"), "{failure}");
    assert!(failure.contains("the overlay breaks"), "{failure}");
    // The module is told, so a HUD can say so.
    assert_eq!(
        outcome.module.overlay_failure.as_deref(),
        Some(failure.as_str())
    );
}

/// An overlay that has something to draw and panics when it records the draw.
struct PanickyDraw;

impl Overlay for PanickyDraw {
    fn prepare(&mut self, _cx: &mut OverlayCx<'_>) -> Result<bool, GfxError> {
        Ok(true)
    }

    fn draw(&self, _pass: &mut wgpu::RenderPass<'_>) {
        panic!("the overlay cannot draw");
    }

    fn name(&self) -> &str {
        "drawer"
    }
}

#[test]
fn an_overlay_that_panics_while_drawing_is_switched_off_and_the_map_is_still_drawn() {
    let Some(outcome) = run(Recorder::default(), Some(Box::new(PanickyDraw)), 8) else {
        return;
    };
    assert_eq!(outcome.frames, 8, "every frame was still drawn");
    let failure = outcome.overlay_failure.expect("the failure is recorded");
    assert!(
        failure.contains("drawer panicked while drawing"),
        "{failure}"
    );
    assert!(failure.contains("the overlay cannot draw"), "{failure}");
    assert_eq!(outcome.gpu_errors.0, 0, "{:?}", outcome.gpu_errors);
    let pixels = outcome.pixels.expect("a capture");
    let first = &pixels[..4];
    assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| pixel != first));
}

#[test]
fn an_overlay_whose_gpu_work_fails_is_switched_off_too() {
    let Some(outcome) = run(Recorder::default(), Some(Box::new(Failing)), 6) else {
        return;
    };
    assert_eq!(outcome.frames, 6);
    let failure = outcome.overlay_failure.expect("the failure is recorded");
    assert!(failure.contains("no good"), "{failure}");
}

#[test]
fn a_session_restarted_around_its_simulation_keeps_the_state_and_counts_restarts() {
    let mut sim = empty_sim();
    sim.run(5).expect("five ticks");
    let hash = sim.world().hash();
    let mut host = HostHandle::spawn(sim, paused()).expect("a session");
    assert_eq!(host.generation(), 0);
    assert!(host.speed().is_paused());
    assert_eq!(host.latest().tick, 5);

    // The simulation is lent to a closure and goes back under a new session.
    let seen = host
        .swap(|sim| (sim.tick(), sim.world().hash()))
        .expect("the swap works");
    assert_eq!(seen, (5, hash));
    assert_eq!(host.generation(), 1);
    assert_eq!(host.latest().tick, 5);
    assert!(host.is_alive());

    // Replacing it starts another simulation; the speed is kept.
    host.set_speed(Speed::running(100).expect("a speed"))
        .expect("set");
    let mut other = empty_sim();
    other.run(9).expect("nine ticks");
    host.replace(other).expect("the replacement starts");
    assert_eq!(host.generation(), 2);
    assert_eq!(host.speed(), Speed::running(100).expect("a speed"));
    assert!(host.latest().tick >= 9);
}

/// Waits until the session's status is as wanted; it is set on the session's thread.
fn wait_for(host: &HostHandle, wanted: impl Fn(&Status) -> bool) {
    for _ in 0..1000 {
        if wanted(&host.status()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("the status stays {:?}", host.status());
}

#[test]
fn a_pause_condition_stays_across_restarts_and_starts_over_for_a_replaced_world() {
    let speed = Speed::running(100).expect("a speed");
    let held = |status: &Status| matches!(status, Status::Held(hold) if hold.resume == speed);
    let config = HostConfig {
        speed,
        ..HostConfig::default()
    };
    let mut host = HostHandle::spawn(empty_sim(), config).expect("a session");
    // Something that always waits.
    host.set_pause_condition(Some(PauseCondition::new(|_, keys| {
        keys.insert(1);
    })))
    .expect("set");
    wait_for(&host, held);

    // A restart around the same simulation keeps the hold.
    host.swap(|_| ()).expect("swapped");
    assert!(held(&host.status()), "{:?}", host.status());
    assert!(host.speed().is_paused());

    // And what was seen: it does not pause the game again.
    host.set_speed(speed).expect("set");
    host.swap(|_| ()).expect("swapped");
    assert_eq!(host.status(), Status::Running);

    // Another world: what waits in it is new.
    host.replace(empty_sim()).expect("replaced");
    assert!(held(&host.status()), "{:?}", host.status());
    assert_eq!(host.latest().tick, 0, "no tick of it ran");

    host.set_pause_condition(None).expect("removed");
    wait_for(&host, |status| *status == Status::Paused);
}

/// A command that does nothing but exist, for the queue tests.
struct Note;

impl Command for Note {
    const KIND: &'static str = "test.note";

    fn encode(&self, _out: &mut CanonWriter<Vec<u8>>) {}

    fn decode(_input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Note)
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, _ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        Ok(())
    }
}

fn sim_with_notes() -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder.register_command::<Note>().expect("a command");
    builder.build(World::new()).expect("a simulation")
}

#[test]
fn a_swap_loses_no_command_and_a_stale_sender_is_told_the_session_is_gone() {
    let mut host = HostHandle::spawn(sim_with_notes(), paused()).expect("a session");
    let old_view = host.view().clone();
    for seq in 1..=20 {
        old_view.submit(Issuer(1), seq, Note).expect("accepted");
    }

    // The swap answers at once (no waiting for an idle frame) and the simulation it lends holds
    // every command that was accepted.
    let started = Stopwatch::start();
    let pending = host.swap(|sim| sim.pending_commands()).expect("the swap");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(pending, 20);
    assert_eq!(host.generation(), 1);

    // The old view is closed for good; the handle's own view works.
    assert_eq!(
        old_view.submit(Issuer(1), 21, Note),
        Err(SubmitError::Closed)
    );
    host.view()
        .submit(Issuer(1), 21, Note)
        .expect("the new session takes commands");

    // The commands run in the new session, at the first tick: 21 of them were accepted.
    host.step(1).expect("a step");
    let waited = Stopwatch::start();
    while host.latest().tick < 1 {
        assert!(
            waited.elapsed() < Duration::from_secs(30),
            "the tick never ran"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let applied = host
        .swap(|sim| sim.command_log().records().len())
        .expect("swap");
    assert_eq!(applied, 21);
}
