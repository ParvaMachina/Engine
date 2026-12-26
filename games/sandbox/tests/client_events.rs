//! The client loop around what waits for the player and what the client tells: the game stops for
//! a choice and goes on after the answer, a loaded game and the timeline, a save of a game
//! nobody played yet, the developer window at the start and the log on stderr.

#![cfg(feature = "client")]
#![allow(
    clippy::disallowed_types,
    reason = "these tests drive presentation code: floats are legitimate here and never reach the simulation"
)]

mod common;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{chain_layer, scratch};
use parva_app::{App, AppError, FrameCx, GameModule, KeyPress, OffscreenOptions};
use parva_gfx::{GfxError, Rect};
use parva_host::{Status, TimelineConfig};
use parva_platform::{InputEvent, Key, KeyCode, Modifiers, NamedKey, PointerButton};
use parva_sim::{EventHistoryTable, PendingChoiceTable, RowId};
use sandbox::client::commands::{Attempt, CommandPort};
use sandbox::client::panels::texts_under;
use sandbox::client::{
    ClientOptions, SandboxClient, Script, app_config, content_layers, developer_tools, level_speed,
    new_game, new_panels, text_layers,
};
use sandbox::sim::tables::CountryTable;

/// One step of a scripted run; taken again on the next frame while it returns `false`.
type Step = Box<dyn FnMut(&mut SandboxClient, &mut FrameCx<'_>) -> bool>;

const SIZE: (u32, u32) = (1280, 800);
const TITLE: &str = "Peasant demands";

fn once(mut action: impl FnMut(&mut SandboxClient, &mut FrameCx<'_>) + 'static) -> Step {
    Box::new(move |client, cx| {
        action(client, cx);
        true
    })
}

fn until(done: impl FnMut(&mut SandboxClient, &mut FrameCx<'_>) -> bool + 'static) -> Step {
    Box::new(done)
}

fn offscreen(frames: u64) -> OffscreenOptions {
    OffscreenOptions {
        size: SIZE,
        scale: 1.0,
        frames,
        frame_interval: Duration::from_millis(5),
        capture: false,
    }
}

fn no_adapter(name: &str, why: &str) {
    assert!(
        !std::env::var_os("PARVA_REQUIRE_GPU").is_some_and(|value| value == "1"),
        "PARVA_REQUIRE_GPU=1 but no adapter is available: {why}"
    );
    eprintln!("SKIP {name}: no GPU adapter ({why})");
}

/// The base game in which the player is soon asked something.
fn game_options(name: &str) -> ClientOptions {
    let mut content: Vec<PathBuf> = content_layers(&[])
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    content.push(chain_layer(&format!("{name}_chain")));
    ClientOptions {
        content,
        devtools: false,
        ..ClientOptions::default()
    }
}

/// The tick the event of the one waiting choice happened at, as the history tells it.
fn asked_at(client: &SandboxClient, cx: &FrameCx<'_>) -> u64 {
    let instance = client.panels().pending_events()[0].instance;
    let published = cx.host.latest();
    let pending = published
        .snapshot
        .table::<PendingChoiceTable>()
        .expect("choices");
    let choice = pending
        .ids()
        .find(|id| id.to_raw() == instance)
        .and_then(|id| pending.get(id))
        .expect("the choice waits");
    published
        .snapshot
        .table::<EventHistoryTable>()
        .and_then(|history| history.get(choice.history))
        .expect("its history")
        .tick
}

/// Runs the client offscreen over the base game in which the player is soon asked something,
/// taking `steps` in order, a few frames apart.
fn play(name: &str, timeline: bool, steps: Vec<Step>) {
    play_sized(name, SIZE, timeline, steps);
}

fn play_sized(name: &str, size: (u32, u32), timeline: bool, steps: Vec<Step>) {
    play_options(name, game_options(name), size, timeline, steps);
}

fn play_options(
    name: &str,
    options: ClientOptions,
    size: (u32, u32),
    timeline: bool,
    steps: Vec<Step>,
) {
    let game = new_game(&options).expect("the game");
    let panels = new_panels(&options).expect("the panels");
    let total = steps.len();
    let remaining = Rc::new(RefCell::new(total));
    let driver = {
        let remaining = Rc::clone(&remaining);
        let mut steps: VecDeque<Step> = steps.into();
        let mut settle = 3;
        Box::new(move |client: &mut SandboxClient, cx: &mut FrameCx<'_>| {
            if settle > 0 {
                settle -= 1;
            } else if let Some(step) = steps.front_mut() {
                if step(client, cx) {
                    steps.pop_front();
                    *remaining.borrow_mut() = steps.len();
                    settle = 3;
                }
            } else {
                cx.request_exit();
            }
        })
    };
    let client = SandboxClient::new(
        Arc::clone(&game.db),
        CommandPort::new(),
        scratch(name).join("events.prvs"),
        panels,
        Some(Script::Custom(driver)),
    );
    let mut config = app_config(name, (f64::from(size.0), f64::from(size.1)));
    config.timeline = timeline.then(TimelineConfig::default);
    let options = OffscreenOptions {
        size,
        ..offscreen(3000)
    };
    let outcome = match App::new(config, game.map, game.sim, client).run_offscreen(&options) {
        Ok(outcome) => outcome,
        Err(AppError::Gfx(GfxError::NoAdapter(why))) => return no_adapter(name, &why),
        Err(error) => panic!("{name}: {error}"),
    };
    assert_eq!(outcome.gpu_errors.0, 0, "{:?}", outcome.gpu_errors.1);
    let remaining = *remaining.borrow();
    assert_eq!(remaining, 0, "{name}: stuck at step {}", total - remaining);
}

/// The harvest fails once, so no second choice comes up while a test lets the game run on.
const ONE_HARVEST: &str =
    r#"{ "op": "patch", "kind": "event", "id": "harvest_failure", "patch": { "once": true } }"#;

/// The demands are not answered for the player, however long the game runs.
const PATIENT_DEMANDS: &str = r#"{ "op": "patch", "kind": "event", "id": "peasant_demands",
    "patch": { "choice_timeout_days": 365000 } }"#;

/// [`game_options`] with the definition `patches` layered on top. A test that lets the game run
/// after the choice came up needs them: at speed, 30 days and the next harvest are a second or
/// two of wall clock away, and a slow machine gets there before the test does.
fn patched_game_options(name: &str, patches: &[&str]) -> ClientOptions {
    let layer = scratch(&format!("{name}_patch"));
    std::fs::write(layer.join("layer.jsonc"), r#"{ "namespace": "patch" }"#).expect("written");
    let definitions = patches.join(",\n");
    std::fs::write(
        layer.join("patch.jsonc"),
        format!(r#"{{ "definitions": [ {definitions} ] }}"#),
    )
    .expect("written");
    let mut options = game_options(name);
    options.content.push(layer);
    options
}

fn asked(client: &SandboxClient) -> bool {
    !client.panels().pending_events().is_empty()
}

/// The client holds the paused game and shows the window.
fn held() -> Step {
    until(|client, cx| client.holds_for_choice() && cx.host.speed().is_paused() && asked(client))
}

/// The speed the game runs at: the 30 days of a choice last a second, longer than a slow frame.
const RUNNING: u8 = 3;

/// The game runs on its own.
fn run() -> Step {
    once(|_, cx| cx.host.set_speed(level_speed(RUNNING)).expect("the speed"))
}

/// Steps the paused game until the player is asked.
fn step_until_asked() -> Step {
    let mut target = 0;
    until(move |client, cx| {
        if asked(client) {
            return true;
        }
        let tick = cx.host.latest().tick;
        if tick >= target && cx.host.step(5).is_ok() {
            target = tick + 5;
        }
        false
    })
}

fn answer() -> Step {
    once(|client, cx| {
        let instance = client.panels().pending_events()[0].instance;
        client.choose(cx, instance, 0);
    })
}

/// The window is closed.
fn settled() -> Step {
    until(|client, _| !asked(client))
}

fn press(client: &mut SandboxClient, cx: &mut FrameCx<'_>, key: Key, code: KeyCode) {
    let press = KeyPress {
        key,
        code,
        modifiers: Modifiers::default(),
        repeat: false,
    };
    client.key(cx, &press);
}

fn space() -> Step {
    once(|client, cx| {
        press(
            client,
            cx,
            Key::Named(NamedKey::Space),
            KeyCode::Named(NamedKey::Space),
        );
    })
}

/// Waits until the game ran `ticks` more ticks.
fn ticks_pass(ticks: u64) -> Step {
    let mut target = None;
    until(move |_, cx| {
        let tick = cx.host.latest().tick;
        tick >= *target.get_or_insert(tick + ticks)
    })
}

#[test]
fn a_choice_stops_the_running_game_and_the_answer_lets_it_go_on() {
    let held_at = Rc::new(RefCell::new(0));
    let (noted, checked) = (Rc::clone(&held_at), Rc::clone(&held_at));
    play(
        "events_resume",
        false,
        vec![
            run(),
            held(),
            once(move |client, cx| {
                let hud = texts_under(cx.ui, "hud");
                assert!(
                    hud.contains(&format!("Paused: {TITLE} needs your answer")),
                    "{hud}"
                );
                let window = texts_under(cx.ui, "event_window");
                assert!(window.contains("The game is paused for this"), "{window}");
                assert_eq!(client.panels().pending_events().len(), 1);
                *noted.borrow_mut() = cx.host.latest().tick;
            }),
            once(move |_, cx| {
                assert_eq!(cx.host.latest().tick, *checked.borrow(), "it stands still");
            }),
            answer(),
            settled(),
            once(|client, cx| {
                assert_eq!(cx.host.speed(), level_speed(RUNNING), "the speed it had");
                assert!(!client.holds_for_choice());
                let hud = texts_under(cx.ui, "hud");
                assert!(!hud.contains("Paused:"), "{hud}");
            }),
            ticks_pass(3),
        ],
    );
}

#[test]
fn a_choice_is_not_missed_at_the_highest_speed_while_no_frame_is_drawn() {
    let held_at = Rc::new(RefCell::new(0));
    let (noted, checked) = (Rc::clone(&held_at), Rc::clone(&held_at));
    play_options(
        "events_asleep",
        // The demands keep their 30 days: stopping before they are over is what is tried.
        patched_game_options("events_asleep", &[ONE_HARVEST]),
        SIZE,
        false,
        vec![
            once(|_, cx| {
                cx.host.set_speed(level_speed(5)).expect("the speed");
                // No frame is drawn meanwhile, as with a minimised window. At 480 days a
                // second the 30 days of the choice would be over in a sixteenth of this.
                std::thread::sleep(Duration::from_secs(1));
            }),
            held(),
            once(move |client, cx| {
                assert_eq!(client.panels().pending_events().len(), 1);
                // The tick that asked is the last one that ran.
                assert_eq!(cx.host.latest().tick, asked_at(client, cx) + 1);
                *noted.borrow_mut() = cx.host.latest().tick;
            }),
            answer(),
            settled(),
            once(move |_, cx| {
                // It goes on at the speed it had, unless it has been stopped for a later one.
                match cx.host.status() {
                    Status::Held(hold) => assert!(hold.tick > *checked.borrow(), "{hold:?}"),
                    _ => assert_eq!(cx.host.speed(), level_speed(5)),
                }
            }),
        ],
    );
}

/// Runs the game at the highest speed and presses `key` as soon as the host has stopped it,
/// before any frame has shown the stop.
fn press_unseen(key: Key, code: KeyCode) -> Step {
    once(move |client, cx| {
        cx.host.set_speed(level_speed(5)).expect("the speed");
        let mut waited = 0;
        while !matches!(cx.host.status(), Status::Held(_)) {
            assert!(waited < 1000, "the game is not stopped");
            waited += 1;
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!client.holds_for_choice(), "no frame has shown it");
        press(client, cx, key.clone(), code);
        assert!(cx.host.speed().is_paused(), "the key did not run past it");
    })
}

/// The host still holds, to go back to `resume`, and the window is there.
fn still_held(resume: parva_host::Speed) -> Step {
    until(move |client, cx| {
        matches!(cx.host.status(), Status::Held(hold) if hold.resume == resume) && asked(client)
    })
}

#[test]
fn space_pressed_before_the_stop_is_on_the_screen_pauses_the_game() {
    let held_at = Rc::new(RefCell::new(0));
    let (noted, checked) = (Rc::clone(&held_at), Rc::clone(&held_at));
    play(
        "events_unseen_space",
        false,
        vec![
            press_unseen(Key::Named(NamedKey::Space), KeyCode::Named(NamedKey::Space)),
            still_held(parva_host::Speed::Paused),
            once(move |_, cx| {
                let hud = texts_under(cx.ui, "hud");
                assert!(
                    hud.contains(&format!("Paused: {TITLE} needs your answer")),
                    "{hud}"
                );
                *noted.borrow_mut() = cx.host.latest().tick;
            }),
            answer(),
            settled(),
            // The player asked for a pause: the answer does not set the game going.
            once(move |_, cx| {
                assert!(cx.host.speed().is_paused());
                assert_eq!(cx.host.latest().tick, *checked.borrow() + 1);
            }),
        ],
    );
}

#[test]
fn a_speed_key_pressed_before_the_stop_is_on_the_screen_sets_the_speed_to_go_on_at() {
    let held_at = Rc::new(RefCell::new(0));
    let (noted, checked) = (Rc::clone(&held_at), Rc::clone(&held_at));
    play(
        "events_unseen_level",
        false,
        vec![
            press_unseen(Key::Character("3".into()), KeyCode::Digit(3)),
            still_held(level_speed(3)),
            once(move |_, cx| *noted.borrow_mut() = cx.host.latest().tick),
            // Shown by now: it has not moved, and the answer goes on at the speed asked for.
            once(move |_, cx| assert_eq!(cx.host.latest().tick, *checked.borrow())),
            answer(),
            settled(),
            once(|_, cx| assert_eq!(cx.host.speed(), level_speed(3))),
        ],
    );
}

#[test]
fn a_game_the_player_paused_stays_paused_after_the_answer() {
    let asked_at = Rc::new(RefCell::new(0));
    let (noted, checked) = (Rc::clone(&asked_at), Rc::clone(&asked_at));
    play(
        "events_paused",
        false,
        vec![
            step_until_asked(),
            // The steps that were asked for are over.
            ticks_pass(0),
            once(move |client, cx| {
                assert!(!client.holds_for_choice());
                assert!(cx.host.speed().is_paused());
                *noted.borrow_mut() = cx.host.latest().tick;
            }),
            answer(),
            // The window closes although the game does not run.
            settled(),
            once(move |_, cx| {
                assert!(cx.host.speed().is_paused());
                assert_eq!(cx.host.latest().tick, *checked.borrow() + 1);
            }),
        ],
    );
}

#[test]
fn the_player_may_run_on_without_answering_and_a_speed_set_by_hand_is_kept() {
    play_options(
        "events_by_hand",
        patched_game_options("events_by_hand", &[ONE_HARVEST, PATIENT_DEMANDS]),
        SIZE,
        false,
        vec![
            run(),
            held(),
            space(),
            ticks_pass(6),
            once(|client, cx| {
                assert!(!cx.host.speed().is_paused(), "not stopped again");
                assert!(!client.holds_for_choice());
                assert!(asked(client), "the window stays for the unanswered choice");
            }),
            // Paused by hand: the answer does not set the game going.
            space(),
            once(|_, cx| assert!(cx.host.speed().is_paused())),
            answer(),
            settled(),
            once(|_, cx| assert!(cx.host.speed().is_paused())),
        ],
    );
}

#[test]
fn a_loaded_game_with_a_waiting_choice_stops_again() {
    play(
        "events_load",
        false,
        vec![
            step_until_asked(),
            once(|client, cx| {
                client.save(cx).expect("saved");
                cx.host.set_speed(level_speed(1)).expect("the speed");
            }),
            // Seen while the game was paused: running on does not stop for it.
            once(|client, cx| {
                assert!(!cx.host.speed().is_paused());
                assert!(!client.holds_for_choice());
                client.load(cx).expect("loaded");
            }),
            held(),
            // Loading a paused game keeps it paused, and the answer does not start it.
            space(),
            space(),
            once(|client, cx| {
                assert!(cx.host.speed().is_paused());
                client.load(cx).expect("loaded");
            }),
            until(|client, _| asked(client)),
            once(|client, cx| {
                assert!(cx.host.speed().is_paused());
                assert!(!client.holds_for_choice());
            }),
            answer(),
            settled(),
            once(|_, cx| assert!(cx.host.speed().is_paused())),
        ],
    );
}

#[test]
fn going_back_on_the_timeline_takes_back_the_stop_and_what_was_told() {
    play(
        "events_timeline",
        true,
        vec![
            run(),
            held(),
            once(|client, cx| {
                let told = client.panels().notifications();
                assert!(told.iter().any(|line| line.contains(TITLE)), "{told:?}");
                cx.host.seek(1).expect("sought");
            }),
            until(|client, cx| cx.host.latest().tick == 1 && !asked(client)),
            once(|client, cx| {
                assert!(cx.host.speed().is_paused());
                assert!(!client.holds_for_choice());
                let told = client.panels().notifications();
                assert!(!told.iter().any(|line| line.contains(TITLE)), "{told:?}");
                let hud = texts_under(cx.ui, "hud");
                assert!(!hud.contains("Paused:"), "{hud}");
            }),
            // The same choice opens again on the way forward and stops the game again.
            run(),
            held(),
            once(|client, _| {
                let told = client.panels().notifications();
                let waiting = told
                    .iter()
                    .filter(|line| line.contains(TITLE) && line.contains("needs"))
                    .count();
                assert_eq!(waiting, 1, "{told:?}");
            }),
        ],
    );
}

#[test]
fn saving_a_game_nobody_gave_an_order_to_runs_no_day() {
    let saved = Rc::new(RefCell::new(0));
    let (noted, checked) = (Rc::clone(&saved), Rc::clone(&saved));
    play(
        "events_save",
        false,
        vec![
            once(move |client, cx| {
                let report = client.save(cx).expect("saved");
                assert_eq!((report.tick, report.flushed_ticks), (0, 0));
                assert_eq!(cx.host.latest().tick, 0);
                assert_eq!(report.hash, cx.host.latest().hash);
                *noted.borrow_mut() = report.hash;
            }),
            once(move |client, cx| {
                assert_eq!(cx.host.latest().tick, 0, "the game did not run");
                let outcome = client.load(cx).expect("loaded");
                assert_eq!(
                    (outcome.report.tick, outcome.report.hash),
                    (0, *checked.borrow())
                );
            }),
            // The order that says who plays still waits; one day applies it.
            once(|_, cx| cx.host.step(1).expect("a step")),
            until(|_, cx| cx.host.latest().tick == 1),
            // An order of the player's own is applied before the save, which takes a day.
            once(|client, cx| {
                let player = client.player().expect("a player");
                let published = cx.host.latest();
                let capital = published
                    .snapshot
                    .table::<CountryTable>()
                    .and_then(|countries| countries.get_capital(player))
                    .expect("a capital");
                let province = cx.map.map().graph().provinces()[capital.index() as usize].id;
                client.select(cx, Some(province));
                let attempt = client.issue_tax(cx, true);
                assert!(matches!(attempt, Attempt::Queued(_)), "{attempt:?}");
                let report = client.save(cx).expect("saved");
                assert_eq!((report.tick, report.flushed_ticks), (2, 1));
            }),
        ],
    );
}

/// In the smallest window a row of the country table puts the capital between the panels, not
/// behind one of them.
#[test]
fn a_capital_that_is_gone_to_shows_between_the_panels() {
    let shown = Rc::new(RefCell::new(None));
    let noted = Rc::clone(&shown);
    play_sized(
        "events_centre",
        (800, 520),
        false,
        vec![
            once(|_, cx| {
                let node = cx.ui.node_by_id("countries_narrow").expect("the table");
                let table = cx
                    .ui
                    .table_ids()
                    .filter_map(|id| cx.ui.table(id))
                    .find(|table| table.node() == node)
                    .expect("the table's widget");
                // The third row: a country other than the player's.
                let rect = cx.ui.rect(table.cell_node(2, 0).expect("a cell"));
                click(cx, rect);
            }),
            once(move |client, cx| {
                let province = client.selected().expect("a capital is selected");
                let graph = cx.map.map().graph();
                let row = graph.index_of(province).expect("a province");
                let info = &graph.provinces()[row];
                let viewport = cx.camera_viewport();
                let (x, y) = cx.camera.map_to_screen(
                    f64::from(info.center[0]) + 0.5,
                    f64::from(info.center[1]) + 0.5,
                    viewport,
                );
                // The map wraps: take the copy nearest to the middle of the window.
                let period = cx.camera.map_width() * cx.camera.scale;
                let x = x - ((x - viewport.width / 2.0) / period).round() * period;
                let area = cx.ui.rect(cx.ui.node_by_id("map_area").expect("the strip"));
                *noted.borrow_mut() = Some(((x, y), area));
            }),
        ],
    );
    let Some(((x, y), area)) = *shown.borrow() else {
        return;
    };
    let middle = f64::from(area.x + area.w / 2.0);
    assert!(
        (x - middle).abs() < 2.0,
        "{x},{y} is not in the middle of {area:?}"
    );
}

fn click(cx: &mut FrameCx<'_>, rect: Rect) {
    let (x, y) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
    let _ = cx.ui.handle(&InputEvent::PointerMoved { x, y });
    for pressed in [true, false] {
        let _ = cx.ui.handle(&InputEvent::PointerButton {
            button: PointerButton::Left,
            pressed,
            x,
            y,
            modifiers: Modifiers::default(),
        });
    }
}

#[test]
fn the_developer_window_starts_closed_in_a_game_to_be_played() {
    let options = ClientOptions::default();
    for start_visible in [false, true] {
        let game = new_game(&options).expect("the game");
        let port = CommandPort::new();
        let (overlay, stats, _) = developer_tools(
            Arc::clone(&port),
            &game.db,
            text_layers(&options),
            &game.country_tags(),
            start_visible,
        )
        .expect("the developer tools");
        let client = SandboxClient::new(
            Arc::clone(&game.db),
            port,
            scratch("events_devtools").join("events.prvs"),
            new_panels(&options).expect("the panels"),
            None,
        );
        let config = app_config("devtools", (f64::from(SIZE.0), f64::from(SIZE.1)));
        let app = App::new(config, game.map, game.sim, client).with_overlay(overlay);
        match app.run_offscreen(&offscreen(10)) {
            Ok(_) => {}
            Err(AppError::Gfx(GfxError::NoAdapter(why))) => return no_adapter("devtools", &why),
            Err(error) => panic!("{error}"),
        }
        let drawn = stats.frames_drawn.load(Ordering::Relaxed);
        assert_eq!(drawn > 0, start_visible, "drawn {drawn} times");
    }
}

#[test]
fn what_the_client_says_to_see_in_the_log_is_on_stderr() {
    let layer = scratch("events_log_layer");
    let ui = layer.join("ui");
    std::fs::create_dir_all(&ui).expect("created");
    std::fs::write(layer.join("layer.jsonc"), r#"{ "namespace": "logs" }"#).expect("written");
    std::fs::write(
        ui.join("patch.jsonc"),
        r#"{ "definitions": [ { "op": "patch", "kind": "ui_screen", "id": "main",
  "patch": { "children": { "$append": [
    { "kind": "label", "id": "untranslated", "text": { "key": "nobody-wrote-this" } } ] } } } ] }"#,
    )
    .expect("written");
    let output = Command::new(env!("CARGO_BIN_EXE_sandbox"))
        .args(["--smoke-offscreen", "--no-devtools", "--ui-layer"])
        .arg(&layer)
        .current_dir(scratch("events_log_run"))
        .output()
        .expect("the binary runs");
    if output.status.code() == Some(3) {
        return no_adapter("log", &String::from_utf8_lossy(&output.stderr));
    }
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(
        log.contains("a text of the UI definition has no message")
            && log.contains("nobody-wrote-this"),
        "{log}"
    );
}
