//! The panels draw over a running session, and a panel that panics is closed without taking the
//! window, the other panels or the frame down.

#![allow(missing_docs)]

mod common;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use parva_app::{FrameProfile, HostHandle};
use parva_devtools::capture::capture_sim;
use parva_devtools::commands::CommandsPanel;
use parva_devtools::console::ConsolePanel;
use parva_devtools::events::EventsPanel;
use parva_devtools::rules::RulesPanel;
use parva_devtools::strings::StringsPanel;
use parva_devtools::timeline::TimelinePanel;
use parva_devtools::writes::WritesPanel;
use parva_devtools::{
    CaptureRequest, ExplainTree, HostTimeline, NoNames, NoVerbs, Panel, PanelCx, PanelSlot,
    RestartCause, RuleEntry, RuleSource, Shared, SimCapture, StringsReport, StringsSource,
    TimelineControl, TimelineInfo,
};
use parva_host::{SeekError, SeekReport, Speed, Status, TimelineConfig, TimelineStats};
use parva_sim::{Issuer, Snapshot};

use common::{Bump, Busy, egui_context, frame, host, paused, run_ticks, sim, wait_for};

struct Rules;

impl RuleSource for Rules {
    fn rules(&self) -> Vec<RuleEntry> {
        vec![RuleEntry {
            kind: "trigger".to_owned(),
            name: "can_bump".to_owned(),
            scope_table: Some("counter".to_owned()),
            source: "counter.value < 100".to_owned(),
        }]
    }

    fn explain(
        &self,
        _snapshot: &Snapshot,
        rule: &str,
        row: Option<u32>,
    ) -> Result<ExplainTree, String> {
        if rule != "can_bump" {
            return Err(format!("no rule `{rule}`"));
        }
        Ok(ExplainTree {
            text: "counter.value < 100".to_owned(),
            value: "true".to_owned(),
            children: vec![ExplainTree {
                text: format!("counter[{}].value", row.unwrap_or(0)),
                value: "10".to_owned(),
                children: Vec::new(),
            }],
        })
    }
}

struct Strings;

impl StringsSource for Strings {
    fn report(&self) -> StringsReport {
        StringsReport {
            locale: "tr".to_owned(),
            missing: vec![("tr".to_owned(), "ui.war".to_owned())],
            format_errors: vec![(
                "tr".to_owned(),
                "event.plague".to_owned(),
                "unknown variable".to_owned(),
            )],
        }
    }

    fn clear(&self) {}
}

/// A panel that breaks on its first frame.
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

fn captured() -> (parva_app::HostHandle, Result<SimCapture, String>) {
    let mut sim = sim();
    sim.set_attribution(true);
    sim.set_causality(Some(256));
    let host = host(sim);
    host.view()
        .submit(Issuer(1), 1, Bump { row: 0, by: 3 })
        .expect("queued");
    run_ticks(&host, 6);
    let capture = host
        .inspect(|host| {
            capture_sim(
                host.sim(),
                &CaptureRequest {
                    writers_of: Some("counter".to_owned()),
                    ..CaptureRequest::default()
                },
            )
        })
        .map_err(|error| error.to_string());
    (host, capture)
}

fn draw(
    ctx: &egui::Context,
    slot: &mut PanelSlot,
    host: &parva_app::HostHandle,
    capture: Option<&Result<SimCapture, String>>,
    shared: &mut Shared,
    time: f64,
) -> egui::FullOutput {
    let published = host.latest();
    let metrics = host.metrics();
    let profile = FrameProfile::default();
    let view = host.view().clone();
    frame(ctx, time, |ui| {
        let mut cx = PanelCx {
            published: &published,
            view: &view,
            host,
            generation: host.generation(),
            metrics: &metrics,
            profile: &profile,
            names: &NoNames,
            capture,
            shared: &mut *shared,
        };
        slot.show(ui, &mut cx);
    })
}

#[test]
fn every_panel_draws_over_a_running_session_with_and_without_a_capture() {
    let Some(ctx) = egui_context() else {
        return;
    };
    let (host, capture) = captured();
    let capture = capture.expect("a capture");
    assert!(capture.attribution.enabled);
    let capture = Ok(capture);
    let mut shared = Shared {
        table: Some("counter".to_owned()),
        ..Shared::default()
    };
    let mut time = 0.0;
    for with_capture in [false, true] {
        let capture = with_capture.then_some(&capture);
        let panels: Vec<Box<dyn Panel>> = vec![
            Box::new(EventsPanel::new()),
            Box::new(CommandsPanel::new()),
            Box::new(WritesPanel::new()),
            Box::new(TimelinePanel::new(Box::new(HostTimeline))),
            Box::new(ConsolePanel::new(Box::new(NoVerbs))),
            Box::new(RulesPanel::new(Box::new(Rules))),
            Box::new(StringsPanel::new(Box::new(Strings))),
        ];
        for panel in panels {
            let mut slot = PanelSlot::new(panel);
            // egui lays a window out over a few passes; draw as a loop would.
            let mut shapes = 0;
            for _ in 0..3 {
                time += 0.016;
                shapes = draw(&ctx, &mut slot, &host, capture, &mut shared, time)
                    .shapes
                    .len();
            }
            assert_eq!(slot.failure(), None, "panel {}", slot.title());
            assert!(shapes > 0, "panel {} drew nothing", slot.title());
        }
    }
}

#[test]
fn a_panel_that_panics_is_closed_and_the_rest_keeps_drawing() {
    let Some(ctx) = egui_context() else {
        return;
    };
    let host = host(sim());
    let mut shared = Shared::default();
    let mut broken = PanelSlot::new(Box::new(Breaks));
    let mut events = PanelSlot::new(Box::new(EventsPanel::new()));

    // The first frame breaks the panel; the frame itself still comes out of egui.
    let output = draw(&ctx, &mut broken, &host, None, &mut shared, 0.0);
    assert!(!output.shapes.is_empty());
    assert_eq!(broken.failure(), Some("the panel broke"));

    // The panel stays closed and says so; it is not run again.
    let output = draw(&ctx, &mut broken, &host, None, &mut shared, 0.016);
    assert!(!output.shapes.is_empty());
    assert_eq!(broken.failure(), Some("the panel broke"));

    // Another panel on the same context is not affected.
    let output = draw(&ctx, &mut events, &host, None, &mut shared, 0.032);
    assert!(!output.shapes.is_empty());
    assert_eq!(events.failure(), None);
}

// --- the timeline over a real session ------------------------------------------------------------

fn timeline_session(ticks: u64) -> parva_app::HostHandle {
    let host = HostHandle::spawn_with_timeline(
        sim(),
        paused(),
        Some(TimelineConfig {
            interval: 10,
            ..TimelineConfig::default()
        }),
    )
    .expect("a session with a timeline");
    host.view()
        .submit(Issuer(1), 1, Bump { row: 1, by: 4 })
        .expect("queued");
    run_ticks(&host, ticks);
    host
}

fn draw_timeline(
    ctx: &egui::Context,
    panel: &mut TimelinePanel,
    host: &HostHandle,
    time: f64,
) -> egui::FullOutput {
    let published = host.latest();
    let metrics = host.metrics();
    let profile = FrameProfile::default();
    let view = host.view().clone();
    let mut shared = Shared::default();
    frame(ctx, time, |ui| {
        let mut cx = PanelCx {
            published: &published,
            view: &view,
            host,
            generation: host.generation(),
            metrics: &metrics,
            profile: &profile,
            names: &NoNames,
            capture: None,
            shared: &mut shared,
        };
        panel.show(ui, &mut cx);
    })
}

/// Draws the panel, as a client loop would, until `done` holds: what the panel asks for arrives in a
/// later frame.
fn draw_until(
    ctx: &egui::Context,
    panel: &mut TimelinePanel,
    host: &HostHandle,
    mut done: impl FnMut(&TimelinePanel) -> bool,
) {
    let mut time = 1.0;
    wait_for(|| {
        time += 0.016;
        draw_timeline(ctx, panel, host, time);
        done(panel)
    });
}

#[test]
fn a_seek_through_the_real_session_reaches_the_state_a_direct_run_reaches() {
    let Some(ctx) = egui_context() else {
        return;
    };
    // The reference: the same game and command, run straight to tick 37, and to tick 100.
    let direct = timeline_session(37);
    let at_37 = direct.latest().hash;
    run_ticks(&direct, 63);
    let at_100 = direct.latest().hash;

    let host = timeline_session(100);
    assert_eq!(host.latest().hash, at_100);
    let mut panel = TimelinePanel::new(Box::new(HostTimeline));
    assert!(
        !draw_timeline(&ctx, &mut panel, &host, 0.0)
            .shapes
            .is_empty()
    );
    draw_until(&ctx, &mut panel, &host, |panel| panel.info().is_some());
    let info = panel.info().expect("read");
    assert_eq!(info.keyframes, [0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100]);

    // What the Seek button does: a host operation through the session; the session is not restarted.
    panel.seek_to(&host, 37);
    wait_for(|| host.latest().tick == 37);
    assert_eq!(host.latest().hash, at_37, "the same state as a direct run");
    assert_eq!(host.generation(), 0);
    assert_eq!(host.status(), parva_host::Status::Paused);
    // The panel picks the result up and shows it.
    assert!(
        !draw_timeline(&ctx, &mut panel, &host, 0.016)
            .shapes
            .is_empty()
    );

    // On from there the recorded history is re-lived: the same world as the undisturbed run.
    run_ticks(&host, 63);
    assert_eq!(host.latest().tick, 100);
    assert_eq!(host.latest().hash, at_100);
}

#[test]
fn a_restarted_timeline_is_shown_and_cannot_seek_before_its_start() {
    use parva_devtools::timeline::{SeekRefusal, plan_seek};

    let Some(ctx) = egui_context() else {
        return;
    };
    let mut host = timeline_session(50);
    let mut panel = TimelinePanel::new(Box::new(HostTimeline));
    draw_until(&ctx, &mut panel, &host, |panel| panel.info().is_some());
    assert_eq!(panel.restarted_at(), None);

    // A save restarts the session, and the host's timeline with it.
    host.swap(|_| ()).expect("a restart");
    draw_until(&ctx, &mut panel, &host, |panel| {
        panel.restarted_at() == Some(50)
    });
    assert_eq!(panel.restart_cause(), Some(RestartCause::Session));

    let info = panel.info().expect("read").clone();
    assert_eq!(info.stats.first_keyframe, 50);
    assert_eq!(
        plan_seek(&info, 50, 20),
        Err(SeekRefusal::NoKeyframe { earliest: 50 })
    );
    // The host refuses the same seek for the same reason, and the state is left alone.
    host.seek(20).expect("requested");
    let mut outcome = None;
    wait_for(|| {
        outcome = host.view().take_seek_result();
        outcome.is_some()
    });
    assert!(
        matches!(
            outcome,
            Some(Err(SeekError::NoKeyframe { earliest: 50, .. }))
        ),
        "{outcome:?}"
    );
    assert_eq!(host.latest().tick, 50);

    // Loading an earlier game moves the start back: the warning follows it.
    let mut loaded = sim();
    loaded.run(20).expect("twenty ticks");
    host.replace(loaded).expect("a load");
    draw_until(&ctx, &mut panel, &host, |panel| {
        panel.restarted_at() == Some(20)
    });
    assert_eq!(panel.restart_cause(), Some(RestartCause::Session));
    assert_eq!(panel.info().expect("read").stats.first_keyframe, 20);
}

/// A timeline a test writes: where it starts, how often it was asked, and whether reads fail.
struct Scripted {
    first: Rc<Cell<u64>>,
    requests: Rc<Cell<u32>>,
    fails: Rc<Cell<bool>>,
}

impl TimelineControl for Scripted {
    fn request_info(
        &mut self,
        _host: &HostHandle,
    ) -> Result<Receiver<Option<TimelineInfo>>, String> {
        self.requests.set(self.requests.get() + 1);
        let (reply, answer) = mpsc::channel();
        if !self.fails.get() {
            let first = self.first.get();
            let _ = reply.send(Some(TimelineInfo {
                stats: TimelineStats {
                    keyframes: 1,
                    first_keyframe: first,
                    last_keyframe: first,
                    held_bytes: 0,
                    budget_bytes: 1,
                    over_budget: false,
                    thinned: 0,
                    head: 100,
                    commands: 0,
                },
                keyframes: vec![first],
            }));
        }
        Ok(answer)
    }

    fn seek(&mut self, _host: &HostHandle, _tick: u64) -> Result<(), String> {
        Ok(())
    }

    fn take_result(&mut self, _host: &HostHandle) -> Option<Result<SeekReport, SeekError>> {
        None
    }
}

#[test]
fn a_swap_is_told_from_a_restart_and_a_failed_read_from_no_timeline() {
    let Some(ctx) = egui_context() else {
        return;
    };
    let host = host(sim());
    let (first, requests, fails) = (
        Rc::new(Cell::new(0)),
        Rc::new(Cell::new(0)),
        Rc::new(Cell::new(true)),
    );
    let mut panel = TimelinePanel::new(Box::new(Scripted {
        first: Rc::clone(&first),
        requests: Rc::clone(&requests),
        fails: Rc::clone(&fails),
    }));

    // A read that fails is reported as such; it is not a host without a timeline.
    draw_until(&ctx, &mut panel, &host, |panel| {
        panel.read_error().is_some()
    });
    assert!(panel.info().is_none());
    assert_eq!(requests.get(), 1, "one request per publication");

    // The next publication reads again; the error goes with the first answer.
    fails.set(false);
    run_ticks(&host, 1);
    draw_until(&ctx, &mut panel, &host, |panel| panel.info().is_some());
    assert_eq!(panel.read_error(), None);
    assert_eq!(panel.restarted_at(), None);

    // The same session with another start: the content was swapped.
    first.set(1);
    run_ticks(&host, 1);
    draw_until(&ctx, &mut panel, &host, |panel| {
        panel.restarted_at() == Some(1)
    });
    assert_eq!(panel.restart_cause(), Some(RestartCause::ContentSwap));

    // While a seek is under way the panel asks for nothing.
    panel.seek_to(&host, 1);
    run_ticks(&host, 1);
    let before = requests.get();
    for _ in 0..3 {
        draw_timeline(&ctx, &mut panel, &host, 9.0);
    }
    assert_eq!(requests.get(), before);
}

#[test]
fn the_timeline_tab_does_not_wait_for_a_busy_simulation_thread() {
    let Some(ctx) = egui_context() else {
        return;
    };
    let host = timeline_session(30);
    let mut panel = TimelinePanel::new(Box::new(HostTimeline));
    let busy = Busy::hold(&host);

    // A panel that waited would sit out the host's five seconds here.
    let started = Instant::now();
    for frame in 0..10 {
        draw_timeline(&ctx, &mut panel, &host, f64::from(frame) * 0.016);
    }
    // And with a seek queued behind what holds the thread.
    panel.seek_to(&host, 10);
    for frame in 10..20 {
        draw_timeline(&ctx, &mut panel, &host, f64::from(frame) * 0.016);
    }
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(panel.info().is_none(), "nothing has answered yet");
    assert_eq!(panel.read_error(), None);

    busy.release();
    wait_for(|| host.latest().tick == 10);
    draw_until(&ctx, &mut panel, &host, |panel| panel.info().is_some());
    assert_eq!(panel.info().expect("read").stats.head, 30);
}

/// A session with a timeline that has run 20 ticks and now runs on its own.
fn running_timeline_session() -> HostHandle {
    let mut host = timeline_session(20);
    host.set_speed(Speed::running(50).expect("a speed"))
        .expect("a session");
    wait_for(|| host.latest().tick >= 25);
    host
}

#[test]
fn a_seek_pauses_the_handle_too_so_a_save_does_not_resume_the_game() {
    let mut host = running_timeline_session();
    host.seek(10).expect("requested");
    let mut outcome = None;
    wait_for(|| {
        outcome = host.view().take_seek_result();
        outcome.is_some()
    });
    assert!(matches!(outcome, Some(Ok(_))), "{outcome:?}");
    assert_eq!(host.status(), Status::Paused);
    assert_eq!(host.speed(), Speed::Paused);

    // What a save does: the session restarts at the speed it had.
    host.swap(|_| ()).expect("a restart");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(host.status(), Status::Paused);
    assert_eq!(host.latest().tick, 10);

    // Resuming takes one request.
    host.set_speed(Speed::running(50).expect("a speed"))
        .expect("a session");
    wait_for(|| host.latest().tick > 10);
    assert_eq!(host.status(), Status::Running);
}

#[test]
fn a_save_right_after_the_seek_was_asked_for_finds_the_session_paused() {
    let mut host = running_timeline_session();
    // The result is never taken: the stopping session carries the seek out first.
    host.seek(10).expect("requested");
    host.swap(|_| ()).expect("a restart");
    assert_eq!(host.speed(), Speed::Paused);
    assert_eq!(host.status(), Status::Paused);
    assert_eq!(host.latest().tick, 10);
}

#[test]
fn a_refused_seek_leaves_the_speed_alone() {
    let mut host = running_timeline_session();
    let speed = host.speed();
    host.seek(1_000_000).expect("requested");
    let mut outcome = None;
    wait_for(|| {
        outcome = host.view().take_seek_result();
        outcome.is_some()
    });
    assert!(
        matches!(outcome, Some(Err(SeekError::AheadOfTimeline { .. }))),
        "{outcome:?}"
    );
    assert_eq!(host.speed(), speed);
    host.swap(|_| ()).expect("a restart");
    assert_eq!(host.speed(), speed);
    assert_eq!(host.status(), Status::Running);
}

#[test]
fn a_session_without_a_timeline_says_so_and_refuses_the_seek() {
    let Some(ctx) = egui_context() else {
        return;
    };
    let host = host(sim());
    assert_eq!(host.timeline_info().expect("a read"), None);
    let mut panel = TimelinePanel::new(Box::new(HostTimeline));
    assert!(
        !draw_timeline(&ctx, &mut panel, &host, 0.0)
            .shapes
            .is_empty()
    );
    panel.seek_to(&host, 3);
    let mut outcome = None;
    wait_for(|| {
        outcome = host.view().take_seek_result();
        outcome.is_some()
    });
    assert!(
        matches!(outcome, Some(Err(SeekError::NoTimeline))),
        "{outcome:?}"
    );
}
