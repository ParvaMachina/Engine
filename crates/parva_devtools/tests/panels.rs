//! The panels draw over a running session, and a panel that panics is closed without taking the
//! window, the other panels or the frame down. The knowledge and AI panels draw what their sources
//! hand over, and the AI panel reads the decision log of the running simulation.

#![allow(missing_docs)]

mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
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
    ActorEntry, ActorState, AiPanel, AiRequest, AiRow, AiSource, CandidateView, CaptureRequest,
    ExplainTree, GoalRow, HostTimeline, KnowledgePanel, KnowledgeRow, KnowledgeSource, MapLayer,
    MapRequest, MemoryRow, NoNames, NoVerbs, OrderOutcome, Panel, PanelCx, PanelSlot,
    PendingReplay, ReplayReply, Replayed, RestartCause, RuleEntry, RuleSource, Shared, SimCapture,
    StringsReport, StringsSource, TimelineControl, TimelineInfo, TurnView, capture_ai,
    replay_channel,
};
use parva_host::{SeekError, SeekReport, Speed, Status, TimelineConfig, TimelineStats};
use parva_sim::{
    Access, AiRecord, DayCalendar, DecideCtx, EffectSink, Issuer, Schedule, Sim, SimBuilder,
    Snapshot, Source, SystemError, SystemSpec, Table, TaggedRow, WorkBudget, World,
};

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

// --- the knowledge and AI panels --------------------------------------------------------------------

#[derive(Table)]
#[table(name = "herder", id = HerderId, kind = Static)]
struct Herder {
    /// How much it adds to counter `0` each tick; `0` is refused.
    by: u32,
}

/// Every herder asks each tick to add its `by` to counter `0`; two herders ask for the same.
fn graze(
    ctx: &DecideCtx<'_>,
    row: u32,
    _work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    let by = ctx
        .table::<HerderTable>()?
        .get_by(HerderId::new(row, 0))
        .unwrap_or_default();
    out.command(Issuer(9), Bump { row: 0, by });
    Ok(())
}

fn herd(causality: bool) -> Sim {
    let mut counters = common::CounterTable::new();
    counters
        .insert(common::Counter { value: 0 })
        .expect("a row");
    let mut herders = HerderTable::new();
    for by in [2, 0, 2] {
        herders.insert(Herder { by }).expect("a row");
    }
    let mut world = World::new();
    world.insert(counters).expect("the counters");
    world.insert(herders).expect("the herders");
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(7);
    builder
        .register_command::<Bump>()
        .expect("a command")
        .add_system(SystemSpec::decide_each::<HerderTable>(
            "graze",
            Schedule::daily(),
            Access::new().read::<HerderTable>(),
            0,
            graze,
        ))
        .expect("a system");
    let mut sim = builder.build(world).expect("a simulation");
    sim.set_causality(causality.then_some(1024));
    sim
}

fn herder(row: u32, records: usize) -> AiRequest {
    AiRequest {
        table: "herder".to_owned(),
        row,
        records,
    }
}

#[test]
fn the_decisions_of_an_actor_carry_what_became_of_their_orders() {
    let host = host(herd(true));
    run_ticks(&host, 4);
    let read = |request: AiRequest| {
        host.inspect(move |host| capture_ai(host.sim(), &request))
            .expect("a read")
    };
    let refused = read(herder(1, 100));
    assert!(refused.causality);
    assert_eq!(refused.tick, 4);
    let ticks: Vec<u64> = refused.rows.iter().map(|row| row.record.tick).collect();
    assert_eq!(ticks, [3, 2, 1, 0], "newest first");
    // The boundary after the last tick has not run yet.
    assert_eq!(refused.rows[0].orders, [OrderOutcome::Pending]);
    for row in &refused.rows[1..] {
        assert!(
            matches!(&row.orders[..], [OrderOutcome::Refused(denial)] if denial.key == "bump.nothing"),
            "{:?}",
            row.orders
        );
    }
    // Two herders ask for the very same command: each still finds its own.
    for row in [0, 2] {
        let applied = read(herder(row, 100));
        assert_eq!(applied.rows.len(), 4);
        assert!(
            applied.rows[1..]
                .iter()
                .all(|row| row.orders == [OrderOutcome::Applied]),
            "{:?}",
            applied.rows
        );
    }
    let newest = read(herder(0, 2));
    assert_eq!(
        newest
            .rows
            .iter()
            .map(|row| row.record.tick)
            .collect::<Vec<_>>(),
        [3, 2]
    );
    assert!(read(herder(9, 100)).rows.is_empty());
}

#[test]
fn without_a_causality_log_there_are_no_decisions_to_read() {
    let host = host(herd(false));
    run_ticks(&host, 2);
    let capture = host
        .inspect(|host| capture_ai(host.sim(), &herder(0, 10)))
        .expect("a read");
    assert!(!capture.causality);
    assert!(capture.rows.is_empty());
}

/// A knowledge source with one difference, that keeps the map request it was given.
struct Knows {
    painted: Rc<Cell<Option<MapRequest>>>,
    breaks: bool,
}

impl KnowledgeSource for Knows {
    fn observers(&self, _snapshot: &Snapshot) -> Vec<ActorEntry> {
        vec![
            ActorEntry {
                row: 0,
                name: "France".to_owned(),
            },
            ActorEntry {
                row: 1,
                name: "Italy".to_owned(),
            },
        ]
    }

    fn default_observer(&self, _snapshot: &Snapshot) -> Option<u32> {
        Some(1)
    }

    fn report(&self, _snapshot: &Snapshot, observer: u32) -> Result<Vec<KnowledgeRow>, String> {
        assert!(!self.breaks, "the knowledge source broke");
        Ok(vec![KnowledgeRow {
            subject: format!("seen by {observer}"),
            column: "province.owner".to_owned(),
            known: Some("France".to_owned()),
            truth: "Italy".to_owned(),
            age: Some(12),
            source: Source::Report,
            differs: true,
        }])
    }

    fn paint(&mut self, request: Option<MapRequest>) {
        self.painted.set(request);
    }

    fn painted(&self) -> Option<MapRequest> {
        self.painted.get()
    }
}

/// The replays asked of [`Herds`]: the record of each and the end its answer goes into.
type Asked = Rc<RefCell<Vec<(AiRecord, ReplayReply)>>>;

/// An AI source over the herders; a replay is answered when the test says so.
struct Herds {
    asked: Asked,
}

impl AiSource for Herds {
    fn table(&self) -> &str {
        "herder"
    }

    fn actors(&self, _snapshot: &Snapshot) -> Vec<ActorEntry> {
        vec![
            ActorEntry {
                row: 1,
                name: "the second herder".to_owned(),
            },
            ActorEntry {
                row: 0,
                name: "the first herder".to_owned(),
            },
        ]
    }

    fn state(&self, _snapshot: &Snapshot, _row: u32) -> Result<ActorState, String> {
        Ok(ActorState {
            goals: vec![GoalRow {
                kind: "graze".to_owned(),
                target: "-".to_owned(),
                priority: "1".to_owned(),
                stage: "execute".to_owned(),
                adopted_at: 0,
                expires_at: 90,
            }],
            memory: vec![MemoryRow {
                key: "graze".to_owned(),
                subject: "-".to_owned(),
                value: "2".to_owned(),
                updated_at: 1,
                expires_at: 30,
            }],
        })
    }

    fn row_name(&self, _snapshot: &Snapshot, row: TaggedRow) -> String {
        format!("row {}", row.raw)
    }

    fn explain(&mut self, _host: &HostHandle, record: &AiRecord) -> PendingReplay {
        let (reply, pending) = replay_channel();
        self.asked.borrow_mut().push((record.clone(), reply));
        pending
    }
}

/// An explanation of the decision of `tick`, as a source would hand it over.
fn herd_replay(tick: u64) -> Replayed {
    let tree = ExplainTree {
        text: "1 + 1".to_owned(),
        value: "2".to_owned(),
        children: vec![ExplainTree {
            text: "1".to_owned(),
            value: "1".to_owned(),
            children: Vec::new(),
        }],
    };
    Replayed {
        tick,
        from: 0,
        matches_record: true,
        turns: vec![TurnView {
            kind: "operation".to_owned(),
            budget: "1 candidates".to_owned(),
            truncated: false,
            candidates: vec![CandidateView {
                name: "graze".to_owned(),
                target: "-".to_owned(),
                score: Some("2".to_owned()),
                verdict: "chosen".to_owned(),
                weight: Some(100),
                features: vec![("grass".to_owned(), "3".to_owned())],
                reads: vec!["herder.by of row 1 = 0 (live)".to_owned()],
                condition: None,
                tree: Some(tree),
                orders: vec!["`test.bump`".to_owned()],
            }],
        }],
    }
}

/// Answers the `index`th replay asked for.
fn answer(asked: &Asked, index: usize, result: Result<Replayed, String>) {
    let (_, reply) = asked.borrow_mut().remove(index);
    reply.send(result);
}

/// How long a held thread waits before it goes on by itself: less than the five seconds a waiting
/// read of the host (`HostHandle::inspect`) gives up after, so a caller that waits finds it gone.
const HOLD: Duration = Duration::from_secs(4);

/// Keeps the simulation's thread busy until [`Held::release`]: a slow tick or a long seek.
struct Held {
    release: mpsc::Sender<()>,
    left: Receiver<()>,
}

impl Held {
    fn new(host: &HostHandle) -> Held {
        let (release, wait) = mpsc::channel::<()>();
        let (reached, arrived) = mpsc::channel();
        let (leaving, left) = mpsc::channel();
        drop(
            host.inspect_later(move |_| {
                let _ = reached.send(());
                let _ = wait.recv_timeout(HOLD);
                let _ = leaving.send(());
            })
            .expect("queued"),
        );
        arrived
            .recv_timeout(Duration::from_secs(30))
            .expect("the thread takes the read");
        Held { release, left }
    }

    fn still_held(&self) -> bool {
        matches!(self.left.try_recv(), Err(mpsc::TryRecvError::Empty))
    }

    fn release(self) {
        self.release.send(()).expect("still waiting");
        self.left
            .recv_timeout(Duration::from_secs(30))
            .expect("the thread goes on");
    }
}

/// Draws `panel` as the window would, without a slot, so that the test can read the panel.
fn draw_panel(
    ctx: &egui::Context,
    panel: &mut dyn Panel,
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

#[test]
fn the_knowledge_panel_reads_through_the_chosen_observer() {
    let Some(ctx) = egui_context() else {
        return;
    };
    let host = host(sim());
    let painted = Rc::new(Cell::new(None));
    let mut panel = KnowledgePanel::new(Box::new(Knows {
        painted: Rc::clone(&painted),
        breaks: false,
    }));
    assert!(!draw_panel(&ctx, &mut panel, &host, 0.0).shapes.is_empty());
    assert_eq!(panel.rows().expect("read")[0].subject, "seen by 1");
    panel.select_observer(0);
    draw_panel(&ctx, &mut panel, &host, 0.016);
    assert_eq!(panel.rows().expect("read")[0].subject, "seen by 0");
    assert_eq!(painted.get(), None, "nothing is painted unasked");

    // A map that is painted follows the observer the panel looks through.
    painted.set(Some(MapRequest {
        observer: 0,
        layer: MapLayer::NewsAge,
    }));
    panel.select_observer(1);
    draw_panel(&ctx, &mut panel, &host, 0.032);
    assert_eq!(
        painted.get(),
        Some(MapRequest {
            observer: 1,
            layer: MapLayer::NewsAge,
        })
    );
}

#[test]
fn the_ai_panel_reads_the_decision_log_and_replays_the_picked_decision() {
    let Some(ctx) = egui_context() else {
        return;
    };
    let host = host(herd(true));
    run_ticks(&host, 3);
    let asked = Asked::default();
    let mut panel = AiPanel::new(Box::new(Herds {
        asked: Rc::clone(&asked),
    }));
    let mut time = 0.0;
    wait_for(|| {
        time += 1.0;
        draw_panel(&ctx, &mut panel, &host, time);
        panel.capture().is_some()
    });
    let rows = panel.capture().expect("read").rows.clone();
    assert_eq!(rows.len(), 3);

    panel.explain_selected(&host);
    assert!(asked.borrow().is_empty(), "nothing is picked yet");
    panel.select_decision(rows[1].record.id);
    panel.explain_selected(&host);
    assert_eq!(asked.borrow()[0].0, rows[1].record);
    // Frames go on while the answer is on its way.
    for _ in 0..3 {
        time += 0.016;
        assert!(!draw_panel(&ctx, &mut panel, &host, time).shapes.is_empty());
        assert!(panel.replaying() && panel.explained().is_none());
    }
    answer(&asked, 0, Ok(herd_replay(rows[1].record.tick)));
    // Refused orders, the replayed turn and its trees draw.
    for _ in 0..3 {
        time += 0.016;
        assert!(!draw_panel(&ctx, &mut panel, &host, time).shapes.is_empty());
    }
    assert!(!panel.replaying());
    assert_eq!(
        panel.explained(),
        Some(&Ok(herd_replay(rows[1].record.tick)))
    );

    // The log is read again when the simulation has moved on.
    run_ticks(&host, 2);
    wait_for(|| {
        time += 1.0;
        draw_panel(&ctx, &mut panel, &host, time);
        panel
            .capture()
            .is_some_and(|capture| capture.rows.len() == 5)
    });

    // Another actor never shows the records of the one before, not even while a read is on its way.
    run_ticks(&host, 1);
    time += 1.0;
    draw_panel(&ctx, &mut panel, &host, time);
    panel.select_actor(0);
    draw_panel(&ctx, &mut panel, &host, time + 0.016);
    assert!(panel.capture().is_none_or(|capture| {
        capture
            .rows
            .iter()
            .all(|row| row.record.decision.actor & u64::from(u32::MAX) == 0)
    }));
    wait_for(|| {
        time += 1.0;
        draw_panel(&ctx, &mut panel, &host, time);
        panel.capture().is_some()
    });
}

/// Draws `panel` until it has read a capture, then returns the records.
fn read_rows(
    ctx: &egui::Context,
    panel: &mut AiPanel,
    host: &HostHandle,
    time: &mut f64,
) -> Vec<AiRow> {
    wait_for(|| {
        *time += 1.0;
        draw_panel(ctx, panel, host, *time);
        panel.capture().is_some()
    });
    panel.capture().expect("read").rows.clone()
}

#[test]
fn a_replay_that_is_not_wanted_any_more_is_cancelled_and_never_shown() {
    let Some(ctx) = egui_context() else {
        return;
    };
    let mut host = host(herd(true));
    run_ticks(&host, 3);
    let asked = Asked::default();
    let mut panel = AiPanel::new(Box::new(Herds {
        asked: Rc::clone(&asked),
    }));
    let mut time = 0.0;
    let rows = read_rows(&ctx, &mut panel, &host, &mut time);
    let mut draw = |panel: &mut AiPanel, host: &HostHandle| {
        time += 0.016;
        draw_panel(&ctx, panel, host, time);
    };
    let cancelled = |index: usize| asked.borrow()[index].1.is_cancelled();

    panel.select_decision(rows[0].record.id);
    panel.explain_selected(&host);
    panel.explain_selected(&host);
    assert_eq!(asked.borrow().len(), 1, "one request at a time");

    // Another decision is picked: the one on its way is dropped, and its late answer with it.
    panel.select_decision(rows[1].record.id);
    draw(&mut panel, &host);
    assert!(cancelled(0));
    assert!(!panel.replaying());
    panel.explain_selected(&host);
    answer(&asked, 0, Ok(herd_replay(rows[0].record.tick)));
    draw(&mut panel, &host);
    assert!(panel.replaying() && panel.explained().is_none());
    answer(&asked, 0, Ok(herd_replay(rows[1].record.tick)));
    draw(&mut panel, &host);
    assert_eq!(
        panel.explained(),
        Some(&Ok(herd_replay(rows[1].record.tick)))
    );

    // A new request takes the place of an answer that is there already.
    panel.explain_selected(&host);
    assert!(panel.replaying() && panel.explained().is_none());

    // The worker fails, or dies without an answer.
    answer(&asked, 0, Err("no state is kept".to_owned()));
    draw(&mut panel, &host);
    assert_eq!(panel.explained(), Some(&Err("no state is kept".to_owned())));
    panel.explain_selected(&host);
    drop(asked.borrow_mut().remove(0));
    draw(&mut panel, &host);
    assert!(
        matches!(panel.explained(), Some(Err(why)) if why.contains("without a result")),
        "{:?}",
        panel.explained()
    );

    // Another actor.
    panel.explain_selected(&host);
    panel.select_actor(0);
    draw(&mut panel, &host);
    assert!(cancelled(0));
    panel.select_actor(1);
    draw(&mut panel, &host);
    assert!(!panel.replaying() && panel.explained().is_none());
    asked.borrow_mut().clear();

    // The session is restarted: what was asked of the one before does not count.
    let rows = read_rows(&ctx, &mut panel, &host, &mut time);
    panel.select_decision(rows[0].record.id);
    panel.explain_selected(&host);
    host.swap(|_| ()).expect("a restart");
    time += 1.0;
    draw_panel(&ctx, &mut panel, &host, time);
    assert!(asked.borrow()[0].1.is_cancelled());
    asked.borrow_mut().clear();

    // The panel goes away, with the window or the client.
    let rows = read_rows(&ctx, &mut panel, &host, &mut time);
    panel.select_decision(rows[0].record.id);
    panel.explain_selected(&host);
    drop(panel);
    assert!(asked.borrow()[0].1.is_cancelled());
}

#[test]
fn a_replay_is_dropped_when_the_game_goes_back_in_time() {
    let Some(ctx) = egui_context() else {
        return;
    };
    let host =
        HostHandle::spawn_with_timeline(herd(true), paused(), Some(TimelineConfig::default()))
            .expect("a session");
    run_ticks(&host, 5);
    let asked = Asked::default();
    let mut panel = AiPanel::new(Box::new(Herds {
        asked: Rc::clone(&asked),
    }));
    let mut time = 0.0;
    let rows = read_rows(&ctx, &mut panel, &host, &mut time);
    panel.select_decision(rows[0].record.id);
    panel.explain_selected(&host);
    host.seek(2).expect("requested");
    wait_for(|| host.latest().tick == 2);
    time += 0.016;
    draw_panel(&ctx, &mut panel, &host, time);
    assert!(asked.borrow()[0].1.is_cancelled());
    assert!(!panel.replaying() && panel.explained().is_none());
}

#[test]
fn the_ai_panel_draws_while_the_simulation_thread_is_busy() {
    let Some(ctx) = egui_context() else {
        return;
    };
    let host = host(herd(true));
    run_ticks(&host, 3);
    let asked = Asked::default();
    let mut panel = AiPanel::new(Box::new(Herds {
        asked: Rc::clone(&asked),
    }));
    let mut time = 0.0;
    let rows = read_rows(&ctx, &mut panel, &host, &mut time);
    panel.select_decision(rows[0].record.id);

    let held = Held::new(&host);
    panel.explain_selected(&host);
    // A read of the log is due too.
    for _ in 0..5 {
        time += 1.0;
        assert!(!draw_panel(&ctx, &mut panel, &host, time).shapes.is_empty());
    }
    assert!(panel.replaying());
    assert!(held.still_held(), "a frame waited the thread out");
    held.release();
}

#[test]
fn a_knowledge_source_that_panics_closes_its_panel_only() {
    let Some(ctx) = egui_context() else {
        return;
    };
    let host = host(herd(true));
    run_ticks(&host, 2);
    let mut shared = Shared::default();
    let mut knowledge = PanelSlot::new(Box::new(KnowledgePanel::new(Box::new(Knows {
        painted: Rc::new(Cell::new(None)),
        breaks: true,
    }))));
    let mut ai = PanelSlot::new(Box::new(AiPanel::new(Box::new(Herds {
        asked: Asked::default(),
    }))));
    draw(&ctx, &mut knowledge, &host, None, &mut shared, 0.0);
    assert_eq!(knowledge.failure(), Some("the knowledge source broke"));
    let output = draw(&ctx, &mut ai, &host, None, &mut shared, 0.016);
    assert!(!output.shapes.is_empty());
    assert_eq!(ai.failure(), None);
}
