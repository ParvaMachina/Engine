//! The developer window as an overlay: a panel that panics closes while the window keeps drawing,
//! and what a panel asks for (a capture) is carried out after the frame.
//!
//! These tests draw with the GPU (lavapipe in the container). Without a usable adapter they skip
//! with a message; `PARVA_REQUIRE_GPU=1` turns that into a failure, and `PARVA_REQUIRE_FONTS=1` does
//! the same for a missing font. That the client loop switches a whole overlay off when its `prepare`
//! panics or fails is pinned by `crates/parva_app/tests/loop.rs`.

#![allow(missing_docs)]

mod common;

use std::sync::atomic::Ordering;

use parva_app::{FrameProfile, HostHandle, Overlay, OverlayCx};
use parva_devtools::{
    Action, ActorEntry, ActorState, AiPanel, AiSource, CaptureRequest, DevtoolsError, Inspector,
    InspectorConfig, KnowledgePanel, KnowledgeRow, KnowledgeSource, MapRequest, Panel, PanelCx,
    PendingReplay, ReadOnly, SimCapture, TableSource, replay_channel,
};
use parva_gfx::wgpu;
use parva_gfx::{Color, Gpu, GpuConfig, OffscreenTarget, PassList, PassTarget, Resources};
use parva_host::{Status, TimelineConfig};
use parva_sim::{AiRecord, AnyTable, Issuer, Snapshot, TaggedRow};

use common::{
    Bump, Busy, CounterTable, FAILS_AT, env_is_one, host, paused, run_ticks, sim, sim_failing,
    wait_for,
};

const WIDTH: u32 = 640;
const HEIGHT: u32 = 360;

struct Counters;

impl TableSource for Counters {
    fn tables<'a>(&self, snapshot: &'a Snapshot) -> Vec<&'a dyn AnyTable> {
        snapshot
            .table::<CounterTable>()
            .map(|table| table as &dyn AnyTable)
            .into_iter()
            .collect()
    }
}

struct Breaks;

impl Panel for Breaks {
    fn title(&self) -> &str {
        "Breaks"
    }

    fn show(&mut self, ui: &mut egui::Ui, _cx: &mut PanelCx<'_>) {
        ui.label("about to break");
        panic!("the panel broke");
    }
}

/// Asks for a capture on its first frame.
struct Asks {
    asked: bool,
}

impl Panel for Asks {
    fn title(&self) -> &str {
        "Asks"
    }

    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        ui.label("asking");
        if !self.asked {
            self.asked = true;
            cx.shared.actions.push(Action::Capture(CaptureRequest {
                writers_of: cx.shared.table.clone(),
                ..CaptureRequest::default()
            }));
        }
    }
}

fn gpu() -> Option<Gpu> {
    match Gpu::new(GpuConfig::default()) {
        Ok(gpu) => Some(gpu),
        Err(error) => {
            assert!(
                !env_is_one("PARVA_REQUIRE_GPU"),
                "PARVA_REQUIRE_GPU=1 but no adapter is available: {error}"
            );
            eprintln!("SKIP: no GPU adapter ({error})");
            None
        }
    }
}

fn inspector() -> Option<Inspector> {
    match Inspector::new(
        &InspectorConfig::default(),
        Box::new(Counters),
        Box::new(ReadOnly),
    ) {
        Ok(inspector) => Some(inspector),
        Err(DevtoolsError::NoFont { tried }) => {
            assert!(
                !env_is_one("PARVA_REQUIRE_FONTS"),
                "PARVA_REQUIRE_FONTS=1 but none of {tried} font files could be read"
            );
            eprintln!("SKIP: no system font");
            None
        }
    }
}

/// What a frame of the loop does with the overlay: prepare, then record its draws.
struct Frames {
    gpu: Gpu,
    resources: Resources,
    target: OffscreenTarget,
    format: wgpu::TextureFormat,
    profile: FrameProfile,
    frame: u64,
}

impl Frames {
    fn new(gpu: Gpu) -> Frames {
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let target = OffscreenTarget::new(&gpu, "devtools boundary", WIDTH, HEIGHT, format)
            .expect("a target");
        Frames {
            gpu,
            resources: Resources::new(),
            target,
            format,
            profile: FrameProfile::default(),
            frame: 0,
        }
    }

    /// Prepares and draws one frame; whether the overlay had something to draw.
    fn run(&mut self, overlay: &mut Inspector, host: &mut parva_app::HostHandle) -> bool {
        self.resources.sync(&self.gpu).expect("a sync");
        let mut cx = OverlayCx {
            gpu: &self.gpu,
            resources: &mut self.resources,
            window: None,
            size: (WIDTH, HEIGHT),
            scale: 1.0,
            format: self.format,
            host,
            frame: self.frame,
            profile: &self.profile,
        };
        let drawn = overlay.prepare(&mut cx).expect("the frame is prepared");
        self.frame += 1;
        let mut passes = PassList::new("devtools boundary");
        let overlay: &Inspector = overlay;
        passes.pass(
            "overlay",
            PassTarget::Offscreen(&self.target),
            Some(Color::rgba(0.0, 0.0, 0.0, 1.0)),
            move |pass| overlay.draw(pass),
        );
        passes.submit(&self.gpu, None).expect("a submit");
        drawn
    }

    /// Runs frames until the inspector's capture satisfies `done`: a capture arrives in a frame
    /// after the one that asked for it.
    fn run_until(
        &mut self,
        overlay: &mut Inspector,
        host: &mut parva_app::HostHandle,
        done: impl Fn(Option<&Result<SimCapture, String>>) -> bool,
    ) {
        wait_for(|| {
            self.run(overlay, host);
            done(overlay.capture())
        });
    }
}

#[test]
fn a_panel_that_panics_is_closed_and_the_window_keeps_drawing() {
    let Some(gpu) = gpu() else {
        return;
    };
    let Some(inspector) = inspector() else {
        return;
    };
    let mut inspector = inspector.with_panel(Box::new(Breaks));
    let stats = inspector.stats();
    let mut host = host(sim());
    let mut frames = Frames::new(gpu);

    assert!(inspector.select_panel("Breaks"));
    let mut drawn = 0;
    for _ in 0..6 {
        drawn += usize::from(frames.run(&mut inspector, &mut host));
    }
    // The panel broke on its first frame; every frame after it, and that one, still drew.
    assert!(drawn >= 5, "only {drawn} of 6 frames drew");
    let failures = inspector.panel_failures();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].0, "Breaks");
    assert_eq!(failures[0].1, "the panel broke");
    assert_eq!(stats.panels_closed.load(Ordering::Relaxed), 1);
    assert!(stats.frames_drawn.load(Ordering::Relaxed) >= 5);

    // The other tabs are untouched: the table inspector decodes the world.
    assert!(inspector.select_panel("Tables"));
    for _ in 0..3 {
        assert!(frames.run(&mut inspector, &mut host));
    }
    assert!(stats.rows_decoded.load(Ordering::Relaxed) >= 2);
    assert_eq!(inspector.panel_failures().len(), 1);
    assert!(inspector.is_visible());

    frames.gpu.poll(true);
    assert_eq!(
        frames.gpu.uncaptured_error_count(),
        0,
        "{:?}",
        frames.gpu.last_uncaptured_error()
    );
}

#[test]
fn the_window_lists_its_tabs_in_a_fixed_order_and_custom_panels_join_them() {
    let Some(inspector) = inspector() else {
        return;
    };
    let inspector = inspector.with_panel(Box::new(Breaks));
    assert_eq!(
        inspector.panel_titles(),
        [
            "Tables",
            "Events",
            "Commands",
            "Writes",
            "Timeline",
            "Console",
            "Breaks",
            "System profile"
        ]
    );
}

#[test]
fn what_a_panel_asks_for_is_carried_out_after_the_frame() {
    let Some(gpu) = gpu() else {
        return;
    };
    let Some(inspector) = inspector() else {
        return;
    };
    let mut inspector = inspector.with_panel(Box::new(Asks { asked: false }));
    let mut host = host(sim());
    host.view()
        .submit(Issuer(1), 1, Bump { row: 1, by: 2 })
        .expect("queued");
    run_ticks(&host, 2);
    let mut frames = Frames::new(gpu);

    // Open the tables first so the capture is taken for the table in view. egui sizes a new window
    // over its first frame without drawing it, so the first frame is not asserted on.
    assert!(inspector.select_panel("Tables"));
    frames.run(&mut inspector, &mut host);
    assert!(frames.run(&mut inspector, &mut host));
    assert!(inspector.select_panel("Asks"));
    assert!(inspector.capture().is_none());
    assert!(frames.run(&mut inspector, &mut host));
    frames.run_until(&mut inspector, &mut host, |capture| capture.is_some());

    let capture = inspector
        .capture()
        .expect("the capture was taken")
        .as_ref()
        .expect("it worked");
    assert_eq!(capture.commands_total, 1);
    assert_eq!(capture.writers_table.as_deref(), Some("counter"));
    assert_eq!(
        host.generation(),
        0,
        "a capture does not restart the session"
    );

    // The window carries on over the same session.
    for _ in 0..3 {
        assert!(frames.run(&mut inspector, &mut host));
    }
    assert_eq!(host.generation(), 0, "the session was never restarted");
    assert!(inspector.panel_failures().is_empty());
}

#[test]
fn opening_the_window_and_capturing_never_restarts_the_session() {
    let Some(gpu) = gpu() else {
        return;
    };
    let Some(inspector) = inspector() else {
        return;
    };
    let mut inspector = inspector.with_panel(Box::new(Asks { asked: false }));
    // The same capture, about once a second, on its own.
    inspector.set_auto_capture(true);
    let mut host = host(sim());
    host.view()
        .submit(Issuer(1), 1, Bump { row: 0, by: 1 })
        .expect("queued");
    run_ticks(&host, 3);
    let view = host.view().clone();
    let hash = host.latest().hash;
    let mut frames = Frames::new(gpu);
    for _ in 0..130 {
        frames.run(&mut inspector, &mut host);
    }
    frames.run_until(&mut inspector, &mut host, |capture| capture.is_some());
    let Some(Ok(capture)) = inspector.capture() else {
        panic!("no capture: {:?}", inspector.capture());
    };
    // A refresh on a timer does not hash the whole world again to verify the caches.
    assert_eq!(capture.cache_check, None);
    assert_eq!(host.generation(), 0);
    assert_eq!(host.latest().hash, hash, "reading changes no state");
    // The sender taken before the window opened still works: its queue was never closed.
    view.submit(Issuer(1), 2, Bump { row: 0, by: 1 })
        .expect("the queue is open");
}

#[test]
fn a_capture_does_not_make_the_frame_wait_for_a_busy_simulation_thread() {
    let Some(gpu) = gpu() else {
        return;
    };
    let Some(inspector) = inspector() else {
        return;
    };
    let mut inspector = inspector.with_panel(Box::new(Asks { asked: false }));
    let mut host = host(sim());
    let mut frames = Frames::new(gpu);
    assert!(inspector.select_panel("Tables"));
    frames.run(&mut inspector, &mut host);
    frames.run(&mut inspector, &mut host);

    let busy = Busy::hold(&host);
    assert!(inspector.select_panel("Asks"));
    let started = std::time::Instant::now();
    for _ in 0..4 {
        frames.run(&mut inspector, &mut host);
    }
    // A frame that waited would sit out the host's five seconds here.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(inspector.capture().is_none());

    busy.release();
    frames.run_until(&mut inspector, &mut host, |capture| {
        matches!(capture, Some(Ok(_)))
    });
}

/// Whether the capture was dropped, with a reason that contains `why`.
fn dropped(capture: Option<&Result<SimCapture, String>>, why: &str) -> bool {
    matches!(capture, Some(Err(text)) if text.contains("was dropped") && text.contains(why))
}

#[test]
fn a_capture_is_dropped_after_a_rewind_or_a_restart_of_the_session() {
    let Some(gpu) = gpu() else {
        return;
    };
    let Some(inspector) = inspector() else {
        return;
    };
    let mut inspector = inspector.with_panel(Box::new(Asks { asked: false }));
    let mut host = parva_app::HostHandle::spawn_with_timeline(
        sim(),
        paused(),
        Some(TimelineConfig {
            interval: 10,
            ..TimelineConfig::default()
        }),
    )
    .expect("a session with a timeline");
    run_ticks(&host, 30);
    let mut frames = Frames::new(gpu);
    let taken = |capture: Option<&Result<SimCapture, String>>| matches!(capture, Some(Ok(_)));
    assert!(inspector.select_panel("Asks"));
    frames.run_until(&mut inspector, &mut host, taken);

    // Back to a tick before the capture: what it lists has not happened.
    host.seek(10).expect("requested");
    wait_for(|| host.latest().tick == 10);
    frames.run(&mut inspector, &mut host);
    assert!(
        dropped(inspector.capture(), "put back to tick 10"),
        "{:?}",
        inspector.capture()
    );

    // A restarted session (a save, a load) drops it too, also while the window is hidden.
    inspector.set_auto_capture(true);
    frames.run_until(&mut inspector, &mut host, taken);
    inspector.set_auto_capture(false);
    // Let a refresh that is still on its way arrive.
    for _ in 0..3 {
        frames.run(&mut inspector, &mut host);
    }
    inspector.set_visible(false);
    host.swap(|_| ()).expect("a restart");
    frames.run(&mut inspector, &mut host);
    assert!(
        dropped(inspector.capture(), "restarted"),
        "{:?}",
        inspector.capture()
    );
}

#[test]
fn a_capture_of_a_halted_host_stays_until_the_host_recovers() {
    let Some(gpu) = gpu() else {
        return;
    };
    let Some(inspector) = inspector() else {
        return;
    };
    let mut inspector = inspector.with_panel(Box::new(Asks { asked: false }));
    let mut host = parva_app::HostHandle::spawn_with_timeline(
        sim_failing(),
        paused(),
        Some(TimelineConfig::default()),
    )
    .expect("a session with a timeline");
    host.step(10).expect("a step");
    wait_for(|| matches!(host.status(), Status::Halted(_)));
    let mut frames = Frames::new(gpu);
    assert!(inspector.select_panel("Asks"));
    frames.run_until(&mut inspector, &mut host, |capture| capture.is_some());
    for _ in 0..3 {
        frames.run(&mut inspector, &mut host);
    }
    // The host published nothing for the frame that failed, so the capture is ahead of it. That
    // is no rewind: it is what there is to debug.
    let Some(Ok(capture)) = inspector.capture() else {
        panic!("the capture was lost: {:?}", inspector.capture());
    };
    assert_eq!(capture.tick, FAILS_AT);
    assert!(host.latest().tick <= FAILS_AT);

    // A seek recovers the host; what was captured of the halted one is gone with it.
    let back = host.latest().tick;
    host.seek(back).expect("requested");
    wait_for(|| host.status() == Status::Paused);
    frames.run(&mut inspector, &mut host);
    assert!(
        dropped(inspector.capture(), "recovered"),
        "{:?}",
        inspector.capture()
    );
}

/// Asks for a capture that verifies the caches, as the capture button does, on its first frame.
struct Verifies {
    asked: bool,
}

impl Panel for Verifies {
    fn title(&self) -> &str {
        "Verifies"
    }

    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        ui.label("verifying");
        if !self.asked {
            self.asked = true;
            cx.shared.actions.push(Action::Capture(CaptureRequest {
                verify_caches: true,
                ..CaptureRequest::default()
            }));
        }
    }
}

#[test]
fn a_refresh_keeps_what_the_last_cache_verification_found() {
    let Some(gpu) = gpu() else {
        return;
    };
    let Some(inspector) = inspector() else {
        return;
    };
    let mut inspector = inspector.with_panel(Box::new(Verifies { asked: false }));
    let mut host = parva_app::HostHandle::spawn_with_timeline(
        sim(),
        paused(),
        Some(TimelineConfig::default()),
    )
    .expect("a session with a timeline");
    run_ticks(&host, 3);
    let mut frames = Frames::new(gpu);
    let checked_at = |capture: Option<&Result<SimCapture, String>>| match capture {
        Some(Ok(capture)) => capture.cache_check.as_ref().map(|check| check.tick),
        _ => None,
    };
    assert!(inspector.select_panel("Verifies"));
    frames.run_until(&mut inspector, &mut host, |capture| capture.is_some());
    assert_eq!(checked_at(inspector.capture()), Some(3));

    inspector.set_auto_capture(true);
    run_ticks(&host, 4);
    frames.run_until(
        &mut inspector,
        &mut host,
        |capture| matches!(capture, Some(Ok(capture)) if capture.tick == 7),
    );
    assert_eq!(checked_at(inspector.capture()), Some(3));

    // Put back before it, the check goes with the capture it came with.
    host.seek(1).expect("requested");
    wait_for(|| host.latest().tick == 1);
    frames.run_until(
        &mut inspector,
        &mut host,
        |capture| matches!(capture, Some(Ok(capture)) if capture.tick == 1),
    );
    assert_eq!(checked_at(inspector.capture()), None);
}

/// An AI source with one actor and nothing to say; `breaks` panics while its state is read.
struct OneActor {
    breaks: bool,
}

impl AiSource for OneActor {
    fn table(&self) -> &str {
        "counter"
    }

    fn actors(&self, _snapshot: &Snapshot) -> Vec<ActorEntry> {
        vec![ActorEntry {
            row: 0,
            name: "a counter".to_owned(),
        }]
    }

    fn state(&self, _snapshot: &Snapshot, _row: u32) -> Result<ActorState, String> {
        assert!(!self.breaks, "the AI source broke");
        Ok(ActorState::default())
    }

    fn row_name(&self, _snapshot: &Snapshot, _row: TaggedRow) -> String {
        String::new()
    }

    fn explain(&mut self, _host: &HostHandle, _record: &AiRecord) -> PendingReplay {
        replay_channel().1
    }
}

struct NothingKnown;

impl KnowledgeSource for NothingKnown {
    fn observers(&self, _snapshot: &Snapshot) -> Vec<ActorEntry> {
        vec![ActorEntry {
            row: 0,
            name: "a counter".to_owned(),
        }]
    }

    fn report(&self, _snapshot: &Snapshot, _observer: u32) -> Result<Vec<KnowledgeRow>, String> {
        Ok(Vec::new())
    }

    fn paint(&mut self, _request: Option<MapRequest>) {}

    fn painted(&self) -> Option<MapRequest> {
        None
    }
}

#[test]
fn a_failing_knowledge_or_ai_panel_leaves_the_others_drawing() {
    let Some(gpu) = gpu() else {
        return;
    };
    let Some(inspector) = inspector() else {
        return;
    };
    let mut inspector = inspector
        .with_panel(Box::new(KnowledgePanel::new(Box::new(NothingKnown))))
        .with_panel(Box::new(AiPanel::new(Box::new(OneActor { breaks: true }))));
    assert_eq!(
        inspector.panel_titles()[6..],
        ["Knowledge", "AI", "System profile"]
    );
    let mut host = host(sim());
    let mut frames = Frames::new(gpu);
    for title in ["AI", "Knowledge", "Tables"] {
        assert!(inspector.select_panel(title));
        for _ in 0..3 {
            frames.run(&mut inspector, &mut host);
        }
    }
    assert!(frames.run(&mut inspector, &mut host));
    assert_eq!(
        inspector.panel_failures(),
        [("AI".to_owned(), "the AI source broke".to_owned())]
    );
    frames.gpu.poll(true);
    assert_eq!(
        frames.gpu.uncaptured_error_count(),
        0,
        "{:?}",
        frames.gpu.last_uncaptured_error()
    );
}
