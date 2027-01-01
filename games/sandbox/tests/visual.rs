//! Visual regression: fixed frames of the windowed client, drawn offscreen and compared with the
//! reference pictures in `tests/visual/`. The client is put together as for a game to be played,
//! with the developer tools closed; the frames with an event are taken after the running game
//! was stopped by the host for the player's choice. The map labels wait for their axes, so that
//! a picture does not depend on how fast the machine is.
//!
//! The pictures are rendered on lavapipe (the software Vulkan driver of Mesa), on Linux only:
//! the file is empty elsewhere, and a run on another adapter skips with a message
//! (`PARVA_REQUIRE_GPU=1` turns a missing or another adapter into a failure, and so does
//! writing the references: a run that was asked to write them must not pass without).
//!
//! Every picture is compared with [`parva_gfx::capture::compare`] under the tolerance of this
//! test and its counts are printed (run with `--nocapture` to see them when
//! the test passes). A picture that differs leaves `<name>.actual.png` and `<name>.diff.png` in
//! `PARVA_VISUAL_DIR` (default: `visual/` under Cargo's temporary directory of the target).
//!
//! After an intended change of the interface, render the references again, look at them, and
//! commit them:
//!
//! ```sh
//! tools/dev/run.sh sh -c 'PARVA_UPDATE_VISUAL=1 cargo test -p sandbox --test visual'
//! ```

#![cfg(all(feature = "client", target_os = "linux"))]
#![allow(
    clippy::disallowed_types,
    reason = "these tests drive presentation code: floats are legitimate here and never reach the simulation"
)]

mod common;

use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use common::{country, manifest_dir};
use parva_app::{App, AppError, FrameCx, OffscreenOptions};
use parva_gfx::capture::{Image, Tolerance, compare, decode_png, write_png};
use parva_gfx::{AdapterSummary, GfxError, wgpu};
use parva_platform::{InputEvent, Modifiers, PointerButton};
use parva_sim::{PendingChoiceTable, RowId, Sim};
use parva_ui::Ui;
use parva_ui::taffy::NodeId;
use sandbox::client::commands::CommandPort;
use sandbox::client::map_modes::ModeKind;
use sandbox::client::strings::locale_index;
use sandbox::client::{
    ClientOptions, SandboxClient, Script, app_config, content_layers, developer_tools, level_speed,
    new_game, new_panels, text_layers,
};
use sandbox::sim::commands::{SetController, issuer_of};
use sandbox::sim::tables::{CountryId, CountryTable};

/// Frames of a shot: enough for the panels, the map facts and a tooltip to settle.
const FRAMES: u64 = 90;
/// Frames before the first step and between steps.
const SETTLE: u32 = 3;
const SIZE: (u32, u32) = (1280, 720);
/// Twice what CI measured against references rendered elsewhere (ubuntu x86_64 with Mesa 26.2.4,
/// references from aarch64 with Mesa 22.3.6): at most 4 pixels differing by more than the
/// noise (scattered along the borders of `countries-en`), their channels by at most 51, none of
/// them hard. Measure again when a runner fails on it
/// without a change of the interface.
const TOLERANCE: Tolerance = Tolerance {
    noise: 8,
    max_pixels: 8,
    hard: 102,
    max_hard: 0,
};
/// The speed level the game runs at until it is stopped for a choice.
const RUNNING: u8 = 3;
/// The smallest window the client allows.
const SMALLEST: (u32, u32) = (800, 520);

/// What a shot does to the client before its picture is taken.
#[derive(Clone, Copy, Debug)]
enum Action {
    SelectCapital(&'static str),
    Hover(&'static str),
    Mode(ModeKind),
    /// Zooms in by this factor on the capital of a country.
    ZoomTo(&'static str, f64),
    /// Clicks the button with this id.
    Click(&'static str),
    /// Points at the first row on screen of the table with this id.
    HoverRow(&'static str),
}

struct Shot {
    name: &'static str,
    locale: &'static str,
    size: (u32, u32),
    /// Days the game runs, all of it played by the computer, before the client opens it: for
    /// news to have an age.
    days: u64,
    /// Whether the game runs into a choice of the player, which stops it, before the actions.
    event: bool,
    actions: &'static [Action],
    /// Words the picture has to show, checked before the pixels so that a new reference cannot
    /// accept an empty or untranslated frame.
    words: &'static [&'static str],
    tooltip: bool,
}

const ITALY: &[Action] = &[Action::SelectCapital("ita")];
const EXPLAIN: &[Action] = &[Action::SelectCapital("ita"), Action::Hover("efficiency")];
const DEVELOPMENT: &[Action] = &[
    Action::SelectCapital("ita"),
    Action::Mode(ModeKind::Development),
];

/// Another country's province, its refused tax button hovered.
const FOREIGN: &[Action] = &[Action::SelectCapital("pol"), Action::Hover("tax_up")];
const NEWS: &[Action] = &[
    Action::SelectCapital("pol"),
    Action::Mode(ModeKind::NewsAge),
];
/// Long enough for every frame of news to hold its own day.
const DAYS_OF_NEWS: u64 = 200;

/// The price map beside the market of Italy.
const PRICES: &[Action] = &[
    Action::SelectCapital("ita"),
    Action::Click("panel_market"),
    Action::Click("mode_price"),
];
/// The makeup of a price of the player's own market.
const PRICE_WHY: &[Action] = &[
    Action::SelectCapital("ita"),
    Action::Click("panel_market"),
    Action::HoverRow("market"),
];
const PEOPLE: &[Action] = &[
    Action::SelectCapital("ita"),
    Action::Click("panel_population"),
    Action::Click("mode_population"),
];
/// The player's own books: the treasury and its income and expenses.
const OWN_BUDGET: &[Action] = &[Action::SelectCapital("ita"), Action::Click("panel_budget")];
/// What is known of another country's money, and what is not.
const FOREIGN_BUDGET: &[Action] = &[Action::SelectCapital("pol"), Action::Click("panel_budget")];
/// A market abroad in the smallest window: what is on offer there is not known.
const FOREIGN_MARKET: &[Action] = &[Action::SelectCapital("pol"), Action::Click("panel_market")];

const BALKANS: &[Action] = &[Action::ZoomTo("bih", 2.0)];
const NORTH_ITALY: &[Action] = &[Action::SelectCapital("ita"), Action::ZoomTo("che", 7.0)];

const SHOTS: &[Shot] = &[
    Shot {
        name: "overview-en",
        locale: "en",
        size: SIZE,
        days: 0,
        event: false,
        actions: ITALY,
        words: &["Tax rate", "Political"],
        tooltip: false,
    },
    Shot {
        name: "tooltip-tr",
        locale: "tr",
        size: SIZE,
        days: 0,
        event: false,
        actions: EXPLAIN,
        words: &["Vergi oranı"],
        tooltip: true,
    },
    Shot {
        name: "event-en",
        locale: "en",
        size: SIZE,
        days: 0,
        event: true,
        actions: ITALY,
        words: &[
            "Peasant demands",
            "Paused: Peasant demands needs your answer",
            "The game is paused for this",
        ],
        tooltip: false,
    },
    Shot {
        name: "event-tr",
        locale: "tr",
        size: SIZE,
        days: 0,
        event: true,
        actions: ITALY,
        words: &[
            "Köylü talepleri",
            "Duraklatıldı: Köylü talepleri yanıtınızı bekliyor",
            "Oyun bunun için duraklatıldı",
        ],
        tooltip: false,
    },
    Shot {
        name: "compact-tr",
        locale: "tr",
        size: SMALLEST,
        days: 0,
        event: false,
        actions: ITALY,
        words: &["Vergi oranı"],
        tooltip: false,
    },
    Shot {
        name: "development-en",
        locale: "en",
        size: SIZE,
        days: 0,
        event: false,
        actions: DEVELOPMENT,
        words: &["Tax rate"],
        tooltip: false,
    },
    // Country names, curved where the country is long.
    Shot {
        name: "countries-en",
        locale: "en",
        size: SIZE,
        days: 0,
        event: false,
        actions: BALKANS,
        words: &["Political"],
        tooltip: false,
    },
    // Province names, up close.
    Shot {
        name: "provinces-tr",
        locale: "tr",
        size: SIZE,
        days: 0,
        event: false,
        actions: NORTH_ITALY,
        words: &["Vergi oranı"],
        tooltip: false,
    },
    Shot {
        name: "foreign-en",
        locale: "en",
        size: SIZE,
        days: DAYS_OF_NEWS,
        event: false,
        actions: FOREIGN,
        words: &[
            "days ago)",
            "Tax rate ?",
            "You can only give orders for your own country",
        ],
        tooltip: true,
    },
    Shot {
        name: "news-tr",
        locale: "tr",
        size: SIZE,
        days: DAYS_OF_NEWS,
        event: false,
        actions: NEWS,
        words: &["gün önce)", "Haber yaşı", "Haritada haber yaşı"],
        tooltip: false,
    },
    Shot {
        name: "prices-en",
        locale: "en",
        size: SIZE,
        days: DAYS_OF_NEWS,
        event: false,
        actions: PRICES,
        words: &[
            "Price: Grain",
            "Price of Grain",
            "Market of Italy",
            "Supply",
        ],
        tooltip: false,
    },
    Shot {
        name: "price-tooltip-tr",
        locale: "tr",
        size: SIZE,
        days: DAYS_OF_NEWS,
        event: false,
        actions: PRICE_WHY,
        words: &["fiyatı", "Taban fiyat", "Hedefe giden yolun payı"],
        tooltip: true,
    },
    Shot {
        name: "population-en",
        locale: "en",
        size: SIZE,
        days: DAYS_OF_NEWS,
        event: false,
        actions: PEOPLE,
        words: &["People per province", "At work:", "Italy:", "Peasants"],
        tooltip: false,
    },
    Shot {
        name: "budget-en",
        locale: "en",
        size: SIZE,
        days: DAYS_OF_NEWS,
        event: false,
        actions: OWN_BUDGET,
        words: &["Budget", "Income and expenses", "Upkeep", "Opening"],
        tooltip: false,
    },
    Shot {
        name: "budget-foreign-tr",
        locale: "tr",
        size: SIZE,
        days: DAYS_OF_NEWS,
        event: false,
        actions: FOREIGN_BUDGET,
        words: &["Bütçe", "Polonya", "Hazine", "Gelir ve gider", "?"],
        tooltip: false,
    },
    Shot {
        name: "market-compact-en",
        locale: "en",
        size: SMALLEST,
        days: DAYS_OF_NEWS,
        event: false,
        actions: FOREIGN_MARKET,
        words: &["Market of", "days old", "only of your own markets", "?"],
        tooltip: false,
    },
];

fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| value == "1")
}

/// Every visible text of the panels and tooltips.
fn visible_text(ui: &Ui) -> String {
    fn walk(ui: &Ui, node: NodeId, out: &mut Vec<String>) {
        let rect = ui.rect(node);
        if rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        if let Some(text) = ui.tree().text(node) {
            out.push(text.to_owned());
        }
        for index in 0..ui.tree().child_count(node) {
            if let Some(child) = ui.tree().child_at(node, index) {
                walk(ui, child, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(ui, ui.root(), &mut out);
    let tooltips = ui.tooltips();
    for level in 1..=tooltips.depth() {
        if let Some(content) = tooltips.content(level) {
            out.push(content.title.clone());
            out.extend(content.lines.iter().map(|line| line.text.clone()));
        }
    }
    out.join("\n")
}

/// The capital of the country tagged `tag`, as an index into the map's provinces.
fn capital_of(cx: &FrameCx<'_>, tag: &str) -> usize {
    let published = cx.host.latest();
    let country = country(&published.snapshot, tag);
    let capital = published
        .snapshot
        .table::<CountryTable>()
        .and_then(|countries| countries.get_capital(country))
        .expect("a capital");
    capital.index() as usize
}

fn apply(action: Action, client: &mut SandboxClient, cx: &mut FrameCx<'_>) {
    match action {
        Action::SelectCapital(tag) => {
            let province = cx.map.map().graph().provinces()[capital_of(cx, tag)].id;
            client.select(cx, Some(province));
        }
        Action::ZoomTo(tag, factor) => {
            let center = cx.map.map().graph().provinces()[capital_of(cx, tag)].center;
            let viewport = cx.camera_viewport();
            cx.camera.scale *= factor;
            cx.camera
                .look_at(f64::from(center[0]), f64::from(center[1]), viewport);
        }
        Action::Hover(id) => {
            let node = cx.ui.node_by_id(id).expect("the node to hover");
            let rect = cx.ui.rect(node);
            let _ = cx.ui.handle(&InputEvent::PointerMoved {
                x: rect.x + rect.w / 2.0,
                y: rect.y + rect.h / 2.0,
            });
        }
        Action::Mode(mode) => client.set_mode(cx, mode),
        Action::Click(id) => {
            let node = cx.ui.node_by_id(id).expect("the button");
            let rect = cx.ui.rect(node);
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
        Action::HoverRow(id) => {
            let node = cx.ui.node_by_id(id).expect("the table");
            let row = cx
                .ui
                .table_ids()
                .filter_map(|table| cx.ui.table(table))
                .find(|table| table.node() == node)
                .and_then(|table| table.row_node(0))
                .expect("a row");
            let rect = cx.ui.rect(row);
            let _ = cx.ui.handle(&InputEvent::PointerMoved {
                x: rect.x + rect.w / 2.0,
                y: rect.y + rect.h / 2.0,
            });
        }
    }
}

/// Puts Italy in a player's hands.
fn take_italy(sim: &mut Sim) -> CountryId {
    let ita = country(&sim.snapshot(), "ita");
    sim.submit(
        issuer_of(ita),
        1,
        SetController {
            country: ita,
            ai: false,
        },
    )
    .expect("Italy can be taken");
    ita
}

fn waits_for(sim: &Sim, country: CountryId) -> bool {
    sim.snapshot()
        .table::<PendingChoiceTable>()
        .is_some_and(|pending| {
            pending
                .ids()
                .any(|id| pending.get_scope(id) == Some(country.to_raw()))
        })
}

/// Runs `sim`, with Italy in a player's hands, to the day before it is asked something, so that
/// the host runs into the choice and stops the game for it. The day is found on a second world
/// of the same content.
fn run_to_the_eve(options: &ClientOptions, sim: &mut Sim) {
    let asked = {
        let mut probe = new_game(options).expect("the game").sim;
        let ita = take_italy(&mut probe);
        for _ in 0..60 {
            probe.step().expect("a day runs");
            if waits_for(&probe, ita) {
                break;
            }
        }
        assert!(waits_for(&probe, ita), "no choice waits after sixty days");
        probe.tick()
    };
    let ita = take_italy(sim);
    while sim.tick() + 1 < asked {
        sim.step().expect("a day runs");
    }
    assert!(!waits_for(sim, ita), "the choice is already open");
}

struct Frame {
    image: Image,
    text: String,
    tooltip_depth: usize,
    adapter: AdapterSummary,
}

/// Draws `shot`; `None` without a GPU adapter.
fn draw(shot: &Shot) -> Option<Frame> {
    let mut content: Vec<PathBuf> = content_layers(&[])
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    if shot.event {
        content.push(manifest_dir().join("tests/scenarios/layers/certain_harvest_failure"));
    }
    let options = ClientOptions {
        content,
        locale: locale_index(shot.locale).expect("a shipped locale"),
        devtools: false,
        ..ClientOptions::default()
    };
    let mut game = new_game(&options).expect("the game");
    game.sim.run(shot.days).expect("the days run");
    if shot.event {
        run_to_the_eve(&options, &mut game.sim);
    }
    let panels = new_panels(&options).expect("the panels");
    // As in a game to be played: the developer tools are there, and closed.
    let port = CommandPort::new();
    let (tools, _, _) = developer_tools(
        Arc::clone(&port),
        &game.db,
        text_layers(&options),
        &game.country_tags(),
        false,
    )
    .expect("the developer tools");

    let seen = Rc::new(RefCell::new((String::new(), 0, 0, false)));
    let driver = {
        let seen = Rc::clone(&seen);
        let mut actions: VecDeque<Action> = shot.actions.iter().copied().collect();
        let mut settle = SETTLE;
        // Whether the game still has to run into the choice, and whether it was told to run.
        let (mut to_the_choice, mut running) = (shot.event, false);
        Box::new(move |client: &mut SandboxClient, cx: &mut FrameCx<'_>| {
            client.wait_for_labels();
            if settle > 0 {
                settle -= 1;
            } else if to_the_choice {
                if !running {
                    cx.host.set_speed(level_speed(RUNNING)).expect("the speed");
                    running = true;
                } else if client.holds_for_choice() && cx.host.speed().is_paused() {
                    to_the_choice = false;
                    settle = SETTLE;
                }
            } else if let Some(action) = actions.pop_front() {
                apply(action, client, cx);
                settle = SETTLE;
            }
            *seen.borrow_mut() = (
                visible_text(cx.ui),
                cx.ui.tooltips().depth(),
                actions.len(),
                to_the_choice,
            );
        })
    };
    let client = SandboxClient::new(
        Arc::clone(&game.db),
        port,
        common::scratch(&format!("visual-{}", shot.name)).join("frame.prvs"),
        panels,
        Some(Script::Custom(driver)),
    );
    let app = App::new(
        app_config(
            "sandbox visual",
            (f64::from(shot.size.0), f64::from(shot.size.1)),
        ),
        game.map,
        game.sim,
        client,
    )
    .with_overlay(tools);
    let outcome = match app.run_offscreen(&OffscreenOptions {
        size: shot.size,
        scale: 1.0,
        frames: FRAMES,
        frame_interval: Duration::from_millis(5),
        capture: true,
    }) {
        Ok(outcome) => outcome,
        Err(AppError::Gfx(GfxError::NoAdapter(why))) => {
            assert!(
                !must_draw(),
                "PARVA_REQUIRE_GPU=1 or PARVA_UPDATE_VISUAL=1, but no adapter is available: {why}"
            );
            eprintln!("SKIP the visual tests: no GPU adapter ({why})");
            return None;
        }
        Err(error) => panic!("{}: {error}", shot.name),
    };
    assert_eq!(outcome.gpu_errors.0, 0, "{:?}", outcome.gpu_errors.1);
    let (width, height) = outcome.size;
    let pixels = outcome.pixels.expect("the last frame");
    let (text, tooltip_depth, left, unstopped) = seen.borrow().clone();
    assert!(
        !unstopped,
        "{}: the game was not stopped for the choice",
        shot.name
    );
    assert_eq!(left, 0, "{}: not every action was taken", shot.name);
    Some(Frame {
        image: Image::new(width, height, pixels).expect("an image of the target"),
        text,
        tooltip_depth,
        adapter: outcome.adapter,
    })
}

/// Whether a run that cannot draw on lavapipe fails instead of skipping.
fn must_draw() -> bool {
    env_is_one("PARVA_REQUIRE_GPU") || env_is_one("PARVA_UPDATE_VISUAL")
}

/// Writes the frame of `name` as `<name>.actual.png` below `output`, for a person to look at.
fn write_actual(frame: &Frame, output: &Path, name: &str) {
    std::fs::create_dir_all(output).expect("the output directory");
    write_png(&frame.image, &output.join(format!("{name}.actual.png")))
        .expect("the picture is written");
}

/// Why the frame cannot be a reference, whatever its pixels are.
fn content_problem(shot: &Shot, frame: &Frame) -> Option<String> {
    if frame.text.contains('⟦') {
        return Some("a text is missing its translation".to_owned());
    }
    if let Some(word) = shot.words.iter().find(|word| !frame.text.contains(*word)) {
        return Some(format!("`{word}` is not shown"));
    }
    if (frame.tooltip_depth >= 1) != shot.tooltip {
        return Some(format!("{} tooltip level(s)", frame.tooltip_depth));
    }
    let colours: BTreeSet<&[u8; 4]> = frame.image.rgba().as_chunks::<4>().0.iter().collect();
    (colours.len() < 64).then(|| format!("only {} colours: a blank frame", colours.len()))
}

#[test]
fn the_frames_look_like_their_references() {
    let references = manifest_dir().join("tests/visual");
    let output = std::env::var_os("PARVA_VISUAL_DIR").map_or_else(
        || PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("visual"),
        PathBuf::from,
    );
    let update = env_is_one("PARVA_UPDATE_VISUAL");
    let mut failures = Vec::new();

    for shot in SHOTS {
        let Some(frame) = draw(shot) else {
            return;
        };
        let name = shot.name;
        if !frame.adapter.name.contains("llvmpipe")
            || frame.adapter.device_type != wgpu::DeviceType::Cpu
        {
            assert!(
                !must_draw(),
                "the references are rendered on lavapipe, not on `{}`",
                frame.adapter.name
            );
            eprintln!(
                "SKIP the visual tests: the references are rendered on lavapipe, not on `{}`",
                frame.adapter.name
            );
            return;
        }
        if let Some(problem) = content_problem(shot, &frame) {
            eprintln!("visual {name}: {problem}");
            failures.push(format!("{name}: {problem}"));
            write_actual(&frame, &output, name);
            continue;
        }
        let reference = references.join(format!("{name}.png"));
        if update {
            std::fs::create_dir_all(&references).expect("the reference directory");
            write_png(&frame.image, &reference).expect("the reference is written");
            eprintln!("visual {name}: reference written");
            continue;
        }
        let expected = match std::fs::read(&reference) {
            Ok(bytes) => decode_png(&bytes).expect("the reference decodes"),
            Err(error) => {
                failures.push(format!("{name}: no reference ({error})"));
                continue;
            }
        };
        let outcome = compare(&expected, &frame.image, TOLERANCE);
        let passed = match &outcome {
            Ok(diff) => {
                eprintln!(
                    "visual {name}: differing={} hard={} max_delta={} passed={} \
                     (noise {}, max_pixels {}, hard above {}, max_hard {}; adapter {}, driver {})",
                    diff.differing,
                    diff.hard,
                    diff.max_delta,
                    diff.passed,
                    TOLERANCE.noise,
                    TOLERANCE.max_pixels,
                    TOLERANCE.hard,
                    TOLERANCE.max_hard,
                    frame.adapter.name,
                    frame.adapter.driver,
                );
                diff.passed
            }
            Err(error) => {
                eprintln!("visual {name}: {error}");
                false
            }
        };
        if !passed {
            write_actual(&frame, &output, name);
            if let Ok(diff) = &outcome {
                write_png(&diff.diff_image, &output.join(format!("{name}.diff.png")))
                    .expect("the difference is written");
            }
            failures.push(format!(
                "{name}: differs from its reference, see {}",
                output.display()
            ));
        }
    }

    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// A reference that no shot draws any more would sit in the repository unchecked.
#[test]
fn every_reference_belongs_to_a_shot() {
    // While the references are being written the directory is not complete yet.
    if env_is_one("PARVA_UPDATE_VISUAL") {
        return;
    }
    let shots: BTreeSet<String> = SHOTS
        .iter()
        .map(|shot| format!("{}.png", shot.name))
        .collect();
    let references: BTreeSet<String> = std::fs::read_dir(manifest_dir().join("tests/visual"))
        .expect("the reference directory")
        .map(|entry| {
            let name = entry.expect("a directory entry").file_name();
            name.to_string_lossy().into_owned()
        })
        .collect();
    assert_eq!(references, shots);
}
