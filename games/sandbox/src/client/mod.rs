//! The windowed client of the Sandbox Realm (the `client` feature).
//!
//! `parva_app` owns the window, the GPU, the map renderer, the UI and the simulation session;
//! this module is the game on top of it ([`SandboxClient`], a `GameModule`): political,
//! development, news age, price, population and debug map modes, the data-driven panels of
//! `content/ui` ([`panels`]) with the province panel and the owner's tax commands, the country,
//! market, population and budget panels ([`economy`]), the explanation of the tax efficiency
//! and of a price as nested tooltips, the events that wait for a choice and the notifications, the
//! speed control, English and Turkish, save and load, the world hash on screen, and in
//! development builds hot reload of the content, the UI definition, the translations and the
//! shaders ([`reload`]).
//!
//! The panels show what the player's country knows of the world, not the world as it is
//! (ADR-031, [`view`]), and so do the news age, price and population maps; the political and
//! development maps show the world, which has no fog of war yet.
//!
//! The game in a window and `--bench` run the simulation's decide systems on up to four
//! threads ([`default_threads`]), a smoke run and a test on one, and `--threads` says otherwise.
//! The number changes no result, and a loaded game keeps it.
//!
//! The client never writes the world. It reads published snapshots and sends commands
//! (`HostView::submit`), which the host validates against the newest snapshot and the simulation
//! validates again at the tick boundary (ADR-008, ADR-011).
//!
//! Three ways to run it, chosen by the command line of the `sandbox` binary:
//!
//! - no arguments (or `--play`): the game in a window;
//! - `--smoke-offscreen [--frames N]`: the same frame loop without a window, driven by a script
//!   that selects a province, sends a tax command, reads the explanation, saves and loads, swaps
//!   the content, follows an event chain to the player's choice and checks that the map and the
//!   UI were drawn ([`smoke`]);
//! - `--bench`: the frame-time measurement of ADR-023 in a window, the median of several runs
//!   ([`mod@bench`]).

#![allow(
    clippy::disallowed_types,
    reason = "the client is presentation code: floats and wall-clock time are legitimate here and never reach the simulation (ADR-010 bans them in the simulation only)"
)]

pub mod bench;
pub mod commands;
pub mod devtools;
pub mod economy;
pub mod event_pause;
pub mod explain;
pub mod map_labels;
pub mod map_modes;
pub mod notices;
pub mod numbers;
pub mod panels;
pub mod reload;
pub mod save;
pub mod smoke;
pub mod sources;
pub mod strings;
pub mod view;
pub mod widgets;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use parva_app::{
    App, AppConfig, AppError, FrameCx, FrameTimes, GameModule, KeyPress, Overlay, RunMode,
};
use parva_cli::{DEFAULT_SCENARIO, Game, SimStart};
use parva_content::{ContentDb, DiskSource, Vfs};
use parva_devtools::{
    AiPanel, Inspector, InspectorConfig, InspectorStats, KnowledgePanel, MapLayer, MapRequest,
};
use parva_host::{Hold, HostConfig, Mode, Published, Speed, Status as HostStatus, TimelineConfig};
use parva_l10n::{Arg, MessageRef};
use parva_map::{BakedMap, ProvinceId};
use parva_map_render::{MapTheme, ModeColors};
use parva_platform::{Key, WindowConfig};
use parva_rules::event::EventRuntime;
use parva_sim::{
    DEFAULT_CAUSALITY_CAPACITY, MAX_THREADS, PendingChoiceTable, RowId, Sim, Snapshot,
};
use parva_ui::{ActionId, DefEvent, SpeedRequest, SpeedState, UiEvent};

use self::commands::{
    Attempt, CommandPort, Status, failure_status, submit_choice, submit_controller, submit_tax,
};
use self::event_pause::{AfterAnswer, EventPause};
use self::map_labels::ClientLabels;
use self::map_modes::{DEBUG_COLUMNS, EconomyLayer, FactsCache, IMPASSABLE_COLOR, ModeKind};
use self::notices::{NoticeKind, NoticeLog, Problem, Tone};
use self::panels::{
    ACTION_LANGUAGE, ACTION_LOAD, ACTION_MAP_MODE, ACTION_PLAY_AS, ACTION_SAVE, ACTION_SET_TAX,
    Frame, Panels,
};
use self::reload::{ContentReload, ContentReloaded};
use self::save::OwnOrder;
use self::sources::SpeedRow;
use self::strings::event_title_arg;
use self::view::{known_owner, with_country_view};
use self::widgets::{ACTION_SPEED, SPEED_LEVELS};
use crate::SandboxGame;
use crate::sim::commands::issuer_of;
use crate::sim::map::baked_map;
use crate::sim::setup::pack_tag;
use crate::sim::tables::{CountryId, CountryTable, ProvinceId as ProvinceRow, ProvinceTable};

/// Ticks per second at each level of the speed control (a tick is a day).
pub const SPEEDS: [u32; SPEED_LEVELS as usize] = [2, 8, 30, 120, 480];

/// The most threads the game takes for its simulation when it was not told a number.
pub const MAX_DEFAULT_THREADS: u32 = 4;

/// The threads of the game in a window and of `--bench` on a machine with `cores` cores, when
/// `--threads` is not given: one per core, at most [`MAX_DEFAULT_THREADS`].
pub fn default_threads(cores: usize) -> u32 {
    u32::try_from(cores)
        .unwrap_or(MAX_DEFAULT_THREADS)
        .clamp(1, MAX_DEFAULT_THREADS)
}

/// Gives `sim` `threads` threads for its decide systems. When they cannot be started the client
/// says so and the game goes on as it was, on one thread for a new simulation.
fn give_threads(sim: &mut Sim, threads: u32) {
    if let Err(error) = sim.set_threads(threads) {
        tracing::warn!(%error, threads, "the simulation runs on one thread");
    }
}

/// The save file of a game that was not told another.
pub const DEFAULT_SAVE_FILE: &str = "sandbox.prvs";

/// The country the player starts as.
const DEFAULT_PLAYER: &str = "ita";

/// Below this window width, in logical pixels, the country table shows its first columns only,
/// so that some of the map stays in view between the panels.
pub const NARROW_WIDTH: f32 = 1000.0;

/// The narrowest strip of map between the panels that a province is centred in, in logical
/// pixels.
const MIN_MAP_AREA: f32 = 40.0;

/// The family of the panels' text: the fonts of [`UI_FONTS`], so that the panels look the same
/// on every machine.
pub const UI_FONT_FAMILY: &str = "DejaVu Sans";

/// The fonts the client registers: DejaVu Sans (regular and bold), shipped with the game under
/// its licence (`assets/fonts`).
pub const UI_FONTS: [&[u8]; 2] = [
    include_bytes!("../../assets/fonts/DejaVuSans.ttf"),
    include_bytes!("../../assets/fonts/DejaVuSans-Bold.ttf"),
];

/// How the client was asked to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientMode {
    /// The game in a window.
    Play,
    /// The frame loop without a window, scripted ([`smoke`]).
    SmokeOffscreen,
    /// The frame-time measurement ([`mod@bench`]).
    Bench,
}

/// The fewest frames `--smoke-offscreen --frames` accepts. The smoke script needs about 110 frames
/// on a software adapter (it waits for the simulation thread, so the exact number depends on the
/// machine); this leaves room, and a value below it is a command line error (exit 2) instead of a
/// run that fails its own script.
pub const MIN_SMOKE_FRAMES: u64 = 180;

const _: () = assert!(smoke::DEFAULT_FRAMES >= MIN_SMOKE_FRAMES);

/// What the command line asked for.
#[derive(Clone, Debug)]
pub struct ClientOptions {
    /// What to run.
    pub mode: ClientMode,
    /// World seed of a new game.
    pub seed: u64,
    /// Threads the simulation's decide systems run on. [`parse_args`] gives the game in a
    /// window and `--bench` [`default_threads`] of the machine when `--threads` is not there.
    pub threads: u32,
    /// Frames of a smoke or bench run (`None`: the mode's default).
    pub frames: Option<u64>,
    /// Where Save writes and Load reads (`None`: `sandbox.prvs`, or a temporary file in a smoke
    /// run).
    pub save_path: Option<PathBuf>,
    /// Content layers, base first (`None`: the game's own).
    pub content: Vec<PathBuf>,
    /// UI layers over the built-in one: directories with `ui/` and `l10n/`.
    pub ui_layers: Vec<PathBuf>,
    /// The language, an index into [`strings::LOCALES`].
    pub locale: usize,
    /// Whether to attach the developer tools.
    pub devtools: bool,
    /// The diagnostic switches of a bench run (all off by default; any of them makes the
    /// verdict `INVALID`).
    pub bench: bench::BenchSwitches,
    /// Where a bench run writes one CSV row per measured frame (a diagnostic; it does not change
    /// the verdict). Every run of a `--bench` writes its own file ([`bench::run_dump_path`]);
    /// none of them may exist before the first run.
    pub bench_dump: Option<PathBuf>,
    /// Internal: set on the processes `--bench` starts, one per run. Such a process measures once
    /// and writes what it measured here ([`bench::RunRecord`]).
    pub bench_run_record: Option<PathBuf>,
    /// Where a smoke run leaves a picture of its last frame (`PARVA_DUMP_DIR` also sets it).
    pub screenshot: Option<PathBuf>,
}

impl Default for ClientOptions {
    fn default() -> Self {
        ClientOptions {
            mode: ClientMode::Play,
            seed: 1,
            threads: 1,
            frames: None,
            save_path: None,
            content: Vec::new(),
            ui_layers: Vec::new(),
            locale: 0,
            devtools: true,
            bench: bench::BenchSwitches::default(),
            bench_dump: None,
            bench_run_record: None,
            screenshot: None,
        }
    }
}

/// The text printed for `--help` of the client modes.
pub const USAGE: &str = "\
sandbox client:
  sandbox [--play]                 play in a window
  sandbox --smoke-offscreen        draw frames without a window and check them
  sandbox --bench                  measure the frame work time at 1920x1080 pixels, five runs in
                                   a row, judged by the per-frame median (ADR-023)
options:
  --frames N        frames of a smoke run (at least 180; default 240) or of each bench run
                    (default 1500)
  --seed N          world seed of a new game (default 1)
  --threads N       threads the simulation decides on, 1 to 256 (default: one per core, at most
                    4; 1 with --smoke-offscreen); the results do not depend on it
  --save FILE       the file Save writes and Load reads (default sandbox.prvs)
  --content DIR     a content layer, base first; repeat for more
  --ui-layer DIR    a layer of panels and texts (DIR/ui, DIR/l10n) over the built-in one
  --locale en|tr    the language of the game (default en)
  --screenshot FILE write the last frame of a smoke run as a PNG
  --bench-dump FILE with --bench: write one CSV row per measured frame, one file per run
                    (FILE with -1 to -5 before its extension; no run starts if one of
                    them exists)
diagnostic switches of --bench (each makes the verdict INVALID):
  --bench-native-scale  draw at the display's own resolution and scale
  --bench-no-lod    draw the baked border geometry at every zoom
  --bench-no-borders  do not draw the border pass
  --bench-split-passes  draw the map and the UI in two passes and time each
  --bench-gpu-filler N  after each frame, N untimed extra map passes keep the GPU busy
  --bench-no-vsync  present without waiting for the display
  --no-devtools     leave the developer tools out (otherwise F12 opens them in a window)
the command line commands (run, validate, replay, bisect, schema, bench) are unchanged";

/// Whether the arguments (without the program name) ask for the client rather than the command
/// line: no arguments at all, or one of the client's own flags.
pub fn wants_client(args: &[OsString]) -> bool {
    args.is_empty()
        || args.iter().any(|arg| {
            matches!(
                arg.to_str(),
                Some("--smoke-offscreen" | "--bench" | "--play")
            )
        })
}

/// Reads the client's flags.
///
/// # Errors
///
/// An unknown flag, a missing value or a value that is not a number.
pub fn parse_args(args: &[OsString]) -> Result<ClientOptions, String> {
    let mut options = ClientOptions::default();
    let mut threads = None;
    let mut args = args.iter().map(|arg| {
        arg.to_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("`{}` is not valid text", arg.to_string_lossy()))
    });
    while let Some(arg) = args.next() {
        let arg = arg?;
        let mut value = |name: &str| -> Result<String, String> {
            args.next().ok_or_else(|| format!("{name} needs a value"))?
        };
        match arg.as_str() {
            "--play" => options.mode = ClientMode::Play,
            "--smoke-offscreen" => options.mode = ClientMode::SmokeOffscreen,
            "--bench" => options.mode = ClientMode::Bench,
            "--no-devtools" => options.devtools = false,
            "--bench-native-scale" => options.bench.native_scale = true,
            "--bench-no-borders" => options.bench.no_borders = true,
            "--bench-no-lod" => options.bench.no_lod = true,
            "--bench-split-passes" => options.bench.split_passes = true,
            "--bench-no-vsync" => options.bench.no_vsync = true,
            "--bench-gpu-filler" => {
                options.bench.gpu_filler = value("--bench-gpu-filler")?
                    .parse()
                    .ok()
                    .filter(|n| (1..=64).contains(n))
                    .ok_or_else(|| {
                        "--bench-gpu-filler needs a whole number from 1 to 64".to_owned()
                    })?;
            }
            "--bench-dump" => options.bench_dump = Some(PathBuf::from(value("--bench-dump")?)),
            "--bench-run-record" => {
                options.bench_run_record = Some(PathBuf::from(value("--bench-run-record")?));
            }
            "--frames" => {
                options.frames = Some(
                    value("--frames")?
                        .parse()
                        .map_err(|_| "--frames needs a whole number".to_owned())?,
                );
            }
            "--seed" => {
                options.seed = value("--seed")?
                    .parse()
                    .map_err(|_| "--seed needs a whole number".to_owned())?;
            }
            "--threads" => {
                let number = value("--threads")?
                    .parse()
                    .ok()
                    .filter(|n| (1..=MAX_THREADS).contains(n))
                    .ok_or_else(|| {
                        format!("--threads needs a whole number from 1 to {MAX_THREADS}")
                    })?;
                threads = Some(number);
            }
            "--save" => options.save_path = Some(PathBuf::from(value("--save")?)),
            "--content" => options.content.push(PathBuf::from(value("--content")?)),
            "--ui-layer" => options.ui_layers.push(PathBuf::from(value("--ui-layer")?)),
            "--locale" => {
                let name = value("--locale")?;
                options.locale = strings::locale_index(&name).ok_or_else(|| {
                    format!(
                        "--locale is one of {}, not `{name}`",
                        strings::LOCALES.join(", ")
                    )
                })?;
            }
            "--screenshot" => options.screenshot = Some(PathBuf::from(value("--screenshot")?)),
            other => return Err(format!("unknown option `{other}`")),
        }
    }
    if options.mode == ClientMode::SmokeOffscreen
        && let Some(frames) = options.frames
        && frames < MIN_SMOKE_FRAMES
    {
        return Err(format!(
            "--frames needs at least {MIN_SMOKE_FRAMES} for --smoke-offscreen (got {frames}); \
             the smoke script cannot finish in fewer"
        ));
    }
    options.threads = threads.unwrap_or_else(|| match options.mode {
        ClientMode::SmokeOffscreen => 1,
        ClientMode::Play | ClientMode::Bench => {
            default_threads(std::thread::available_parallelism().map_or(1, NonZeroUsize::get))
        }
    });
    Ok(options)
}

/// The content layers of a run, by name and directory: `layers` when the command line named some,
/// the game's own otherwise.
pub fn content_layers(layers: &[PathBuf]) -> Vec<(String, PathBuf)> {
    if layers.is_empty() {
        SandboxGame
            .default_content_layers()
            .into_iter()
            .map(|layer| (layer.name, layer.path))
            .collect()
    } else {
        layers
            .iter()
            .enumerate()
            .map(|(index, path)| (format!("layer-{index}"), path.clone()))
            .collect()
    }
}

/// Compiles the content a run starts from.
///
/// # Errors
///
/// A layer that cannot be read or content that does not compile.
pub fn compile_content(layers: &[PathBuf]) -> Result<ContentDb, String> {
    let compiler = SandboxGame
        .content_compiler()
        .map_err(|error| error.to_string())?;
    let mut vfs = Vfs::new();
    for (name, path) in content_layers(layers) {
        let source = DiskSource::new(&path)
            .map_err(|error| format!("content layer {}: {error}", path.display()))?;
        vfs.add_layer(name, source)
            .map_err(|error| format!("content layer {}: {error}", path.display()))?;
    }
    compiler.build(&vfs).map(|build| build.db).map_err(|error| {
        format!(
            "the content has {} error(s)",
            error.diagnostics().error_count()
        )
    })
}

/// Everything a run is made of.
pub struct NewGame {
    /// The compiled content.
    pub db: Arc<ContentDb>,
    /// The new simulation.
    pub sim: Sim,
    /// The map the renderer draws.
    pub map: Arc<BakedMap>,
}

impl NewGame {
    /// The tags of the countries, in row order.
    pub fn country_tags(&self) -> Vec<u32> {
        self.sim
            .world()
            .table::<CountryTable>()
            .map_or_else(Vec::new, |countries| {
                countries
                    .ids()
                    .filter_map(|id| countries.get_tag(id))
                    .collect()
            })
    }
}

/// Builds the content, a new simulation (on `options.threads` threads) and the map.
///
/// # Errors
///
/// The reason in words.
pub fn new_game(options: &ClientOptions) -> Result<NewGame, String> {
    let db = compile_content(&options.content)?;
    let mut sim = SandboxGame
        .build_sim(
            &db,
            options.seed,
            SimStart::New {
                scenario: DEFAULT_SCENARIO,
            },
        )
        .map_err(|error| error.to_string())?;
    give_threads(&mut sim, options.threads);
    let map = baked_map().map_err(|error| error.to_string())?.clone();
    Ok(NewGame {
        db: Arc::new(db),
        sim,
        map: Arc::new(map),
    })
}

/// The panels of a run: the language of the command line, and the content layers (their
/// translations and any `ui/`) and UI layers over the built-in one.
///
/// # Errors
///
/// The reason in words.
pub fn new_panels(options: &ClientOptions) -> Result<Panels, String> {
    Panels::new(options.locale, &text_layers(options))
}

/// The directories whose translations (and `ui/`) the client reads over its built-in UI layer:
/// the content layers, base first, then the UI layers of the command line.
pub fn text_layers(options: &ClientOptions) -> Vec<PathBuf> {
    content_layers(&options.content)
        .into_iter()
        .map(|(_, path)| path)
        .chain(options.ui_layers.iter().cloned())
        .collect()
}

/// The configuration shared by every mode.
pub fn app_config(title: &str, logical_size: (f64, f64)) -> AppConfig {
    AppConfig {
        window: WindowConfig {
            title: title.to_owned(),
            logical_size,
            min_logical_size: Some((800.0, 520.0)),
            ..WindowConfig::default()
        },
        host: HostConfig {
            speed: Speed::Paused,
            ..HostConfig::default()
        },
        ui_font_family: Some(UI_FONT_FAMILY.to_owned()),
        theme: MapTheme {
            modes: ModeColors {
                impassable: IMPASSABLE_COLOR,
                ..ModeColors::default()
            },
            ..MapTheme::default()
        },
        ..AppConfig::default()
    }
}

/// The developer tools, a handle on what they did and the place the client writes the
/// localisation problems the tools show.
pub type DeveloperTools = (
    Box<dyn Overlay>,
    Arc<InspectorStats>,
    devtools::SharedStrings,
);

/// The developer tools for the sandbox, open or closed at the start (F12 toggles them); or why
/// they are off.
///
/// # Errors
///
/// The reason in words (no font on the machine, a table the names cannot read).
pub fn developer_tools(
    port: Arc<CommandPort>,
    db: &ContentDb,
    layers: Vec<PathBuf>,
    countries: &[u32],
    start_visible: bool,
) -> Result<DeveloperTools, String> {
    let strings = devtools::SharedStrings::default();
    let content = devtools::ToolContent::new(db.clone(), layers);
    let names = devtools::SandboxNames::new(&content, countries)?;
    let knowledge = devtools::SandboxKnowledge::new(Arc::clone(&content), strings.clone());
    let ai = devtools::SandboxAi::new(Arc::clone(&content), strings.clone());
    let inspector = Inspector::new(
        &InspectorConfig {
            start_visible,
            ..InspectorConfig::default()
        },
        Box::new(devtools::SandboxTables),
        Box::new(devtools::SandboxEdits::new(
            Arc::clone(&port),
            Arc::clone(&content),
        )),
    )
    .map_err(|error| error.to_string())?
    .with_names(Box::new(names))
    .with_console(Box::new(devtools::SandboxConsole::new(port, content)))
    .with_rules(Box::new(devtools::SandboxRules))
    .with_strings(Box::new(strings.clone()))
    .with_panel(Box::new(KnowledgePanel::new(Box::new(knowledge))))
    .with_panel(Box::new(AiPanel::new(Box::new(ai))));
    let stats = inspector.stats();
    let tools = devtools::TrackedOverlay::new(Box::new(inspector), strings.clone(), start_visible);
    Ok((Box::new(tools), stats, strings))
}

/// The entry point of the `sandbox` binary when it runs the client.
pub fn main(args: &[OsString]) -> ExitCode {
    if args
        .iter()
        .any(|arg| matches!(arg.to_str(), Some("--help" | "-h")))
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let options = match parse_args(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("sandbox: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    init_logging();
    match options.mode {
        ClientMode::Play => play(&options),
        ClientMode::SmokeOffscreen => smoke::main(&options),
        ClientMode::Bench => bench::main(&options, args),
    }
}

/// Sends warnings and errors to stderr: a notification that says "see the log" means there. The
/// command line commands set up their own logging and do not come through here.
fn init_logging() {
    // A second call in the same process finds the first subscriber installed; that is fine.
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(std::io::stderr)
        .try_init();
}

fn play(options: &ClientOptions) -> ExitCode {
    let mut game = match new_game(options) {
        Ok(game) => game,
        Err(message) => {
            eprintln!("sandbox: {message}");
            return ExitCode::from(1);
        }
    };
    let panels = match new_panels(options) {
        Ok(panels) => panels,
        Err(message) => {
            eprintln!("sandbox: {message}");
            return ExitCode::from(1);
        }
    };
    let port = CommandPort::new();
    let mut client = SandboxClient::new(
        Arc::clone(&game.db),
        Arc::clone(&port),
        options
            .save_path
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_SAVE_FILE)),
        panels,
        None,
    );
    client.use_threads(options.threads);
    let mode = Mode::for_build();
    let mut config = app_config("ParvaMachina - Sandbox Realm", (1280.0, 800.0));
    let mut overlay = None;
    if options.devtools {
        match developer_tools(
            Arc::clone(&port),
            &game.db,
            text_layers(options),
            &game.country_tags(),
            false,
        ) {
            Ok((tools, _, strings)) => {
                client.share_strings(strings);
                overlay = Some(tools);
                // The timeline records keyframes, which only development builds may do; the
                // decision log the AI and command panels read is theirs too.
                if mode == Mode::Dev {
                    config.timeline = Some(TimelineConfig::default());
                    client.keep_decision_log();
                    game.sim.set_causality(Some(DEFAULT_CAUSALITY_CAPACITY));
                }
            }
            Err(message) => eprintln!("sandbox: the developer tools are off: {message}"),
        }
    }
    if let Err(message) = client.watch(mode, &options.content, Some(reload::INTERVAL)) {
        eprintln!("sandbox: hot reload is off: {message}");
    }
    let mut app = App::new(config, game.map, game.sim, client);
    if let Some(overlay) = overlay {
        app = app.with_overlay(overlay);
    }
    match reload::shader_reload(mode) {
        Ok(Some(shaders)) => app = app.with_shader_reload(shaders),
        Ok(None) => {}
        Err(message) => eprintln!("sandbox: shader reload is off: {message}"),
    }
    match app.run() {
        Ok(outcome) => {
            if let Some(failure) = outcome.overlay_failure {
                eprintln!("sandbox: the developer tools stopped: {failure}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("sandbox: {error}");
            ExitCode::from(1)
        }
    }
}

/// A driver of the caller ([`Script::Custom`]).
pub type Driver = Box<dyn FnMut(&mut SandboxClient, &mut FrameCx<'_>)>;

/// What a script can be.
pub enum Script {
    /// The smoke script of `--smoke-offscreen`.
    Smoke(Box<smoke::SmokeScript>),
    /// The measurement script of `--bench`.
    Bench(Box<bench::BenchScript>),
    /// A driver of the caller, run after every frame's update (tests).
    Custom(Driver),
}

impl Script {
    fn step(&mut self, client: &mut SandboxClient, cx: &mut FrameCx<'_>) {
        match self {
            Script::Smoke(script) => script.step(client, cx),
            Script::Bench(script) => script.step(client, cx),
            Script::Custom(driver) => driver(client, cx),
        }
    }
}

/// The game module of the sandbox.
pub struct SandboxClient {
    db: Arc<ContentDb>,
    port: Arc<CommandPort>,
    save_path: PathBuf,
    panels: Panels,
    facts: Option<FactsCache>,
    /// The names on the map.
    labels: Option<ClientLabels>,
    /// Whether every frame waits for the label axes it asked for.
    waits_for_labels: bool,
    player: Option<CountryId>,
    selected: Option<ProvinceId>,
    mode: ModeKind,
    debug_column: usize,
    level: u8,
    status: Option<Status>,
    notices: NoticeLog,
    /// The waiting choices of the player and the answers on their way.
    pause: EventPause,
    /// Whether the host is to stop the game for a choice of the player.
    stops_for_choices: bool,
    /// Whether the host was given the rule it stops by.
    condition_given: bool,
    /// Whether the game is stopped for a choice and goes on when it is answered.
    held: bool,
    /// The hold of the host as the last frame showed it.
    shown_hold: Option<Hold>,
    /// The status that says why the client paused.
    pause_status: Option<Status>,
    /// What is wrong with the files, with the notification that says so.
    problems: BTreeMap<Problem, (u64, Status)>,
    /// The order that says who plays, when the client gave it on its own.
    own_order: Option<OwnOrder>,
    seen_generation: u64,
    reload: Option<ContentReload>,
    strings: Option<devtools::SharedStrings>,
    /// Whether a loaded game gets the decision log switched on, as the first one did.
    keeps_decision_log: bool,
    /// The threads a loaded game's simulation runs on, as the first one's.
    threads: u32,
    fonts_registered: bool,
    frames: u64,
    script: Option<Script>,
}

impl SandboxClient {
    /// A client over `db`, showing `panels`. `script`, when given, drives it (smoke and bench
    /// runs).
    pub fn new(
        db: Arc<ContentDb>,
        port: Arc<CommandPort>,
        save_path: PathBuf,
        panels: Panels,
        script: Option<Script>,
    ) -> SandboxClient {
        SandboxClient {
            db,
            port,
            save_path,
            panels,
            facts: None,
            labels: None,
            waits_for_labels: false,
            player: None,
            selected: None,
            mode: ModeKind::Political,
            debug_column: 0,
            level: 2,
            status: None,
            notices: NoticeLog::default(),
            pause: EventPause::default(),
            stops_for_choices: true,
            condition_given: false,
            held: false,
            shown_hold: None,
            pause_status: None,
            problems: BTreeMap::new(),
            own_order: None,
            seen_generation: 0,
            reload: None,
            strings: None,
            keeps_decision_log: false,
            threads: 1,
            fonts_registered: false,
            frames: 0,
            script,
        }
    }

    /// Shares with the developer tools what they read of the client: the localisation problems,
    /// the published states they replay decisions from and the map they ask to be painted.
    pub fn share_strings(&mut self, strings: devtools::SharedStrings) {
        self.strings = Some(strings);
    }

    /// Runs the simulation of every loaded game on `threads` threads. The caller gives the
    /// first simulation its own ([`new_game`] does).
    pub fn use_threads(&mut self, threads: u32) {
        self.threads = threads;
    }

    /// Switches the decision log on again after every load, so that the developer tools keep
    /// their records. The caller switches it on for the first simulation.
    pub fn keep_decision_log(&mut self) {
        self.keeps_decision_log = true;
    }

    /// Watches the content layers, the panels and the translations for changes, in development
    /// builds. `interval` of `None` is for a caller that drives the watchers itself.
    ///
    /// # Errors
    ///
    /// Fails when a watcher cannot start.
    pub fn watch(
        &mut self,
        mode: Mode,
        content: &[PathBuf],
        interval: Option<std::time::Duration>,
    ) -> Result<(), String> {
        if mode != Mode::Dev {
            return Ok(());
        }
        self.reload = ContentReload::new(&self.db, content_layers(content), mode, interval)?;
        let pipeline = self.panels.pipeline();
        match interval {
            Some(interval) => pipeline.start_watching(mode, true, interval),
            None => pipeline.watch_manually(mode, true),
        }
        .map_err(|error| error.to_string())?;
        Ok(())
    }

    /// The script, once the run is over.
    pub fn into_script(self) -> Option<Script> {
        self.script
    }

    /// The panels.
    pub fn panels(&self) -> &Panels {
        &self.panels
    }

    /// Never stop the game for a choice from now on (the measurement, whose scene must keep
    /// running).
    pub fn keep_running_through_choices(&mut self, cx: &mut FrameCx<'_>) {
        self.stops_for_choices = false;
        if let Err(error) = cx.host.set_pause_condition(None) {
            tracing::warn!(%error, "the game still stops for choices");
        }
    }

    /// Whether the game is stopped for a choice of the player and goes on when it is answered.
    pub fn holds_for_choice(&self) -> bool {
        self.held
    }

    /// The province the panel shows.
    pub fn selected(&self) -> Option<ProvinceId> {
        self.selected
    }

    /// The content in use (it changes with a content reload).
    pub fn db(&self) -> &Arc<ContentDb> {
        &self.db
    }

    /// The country the player plays.
    pub fn player(&self) -> Option<CountryId> {
        self.player
    }

    /// The notifications of the player.
    pub fn notices(&self) -> &NoticeLog {
        &self.notices
    }

    /// Selects `province` (`None`: nothing).
    pub fn select(&mut self, cx: &mut FrameCx<'_>, province: Option<ProvinceId>) {
        self.selected = province;
        cx.map.select(province);
    }

    /// The province with this row in the province table.
    fn province_at_row(cx: &FrameCx<'_>, row: u32) -> Option<ProvinceId> {
        let index = usize::try_from(row).ok()?;
        cx.map
            .map()
            .graph()
            .provinces()
            .get(index)
            .map(|province| province.id)
    }

    fn select_and_show(&mut self, cx: &mut FrameCx<'_>, province: ProvinceId) {
        self.select(cx, Some(province));
        let (x, y) = {
            let graph = cx.map.map().graph();
            match graph
                .index_of(province)
                .and_then(|row| graph.provinces().get(row))
            {
                Some(info) => (
                    f64::from(info.center[0]) + 0.5,
                    f64::from(info.center[1]) + 0.5,
                ),
                None => return,
            }
        };
        let viewport = cx.camera_viewport();
        cx.camera.look_at(x, y, viewport);
        // The middle of the window may lie under a panel: centre in the strip between them.
        let area = cx.ui.node_by_id("map_area").map(|node| cx.ui.rect(node));
        if let Some(area) = area
            && area.w >= MIN_MAP_AREA * cx.scale
        {
            let dx = f64::from(area.x + area.w / 2.0) - viewport.width / 2.0;
            let dy = f64::from(area.y + area.h / 2.0) - viewport.height / 2.0;
            let scale = cx.camera.scale;
            cx.camera.look_at(x - dx / scale, y - dy / scale, viewport);
        }
    }

    /// Plays `id`: the simulation is told that the player orders it and answers its choices, and
    /// that the AI takes the country the player played before.
    pub fn set_player(&mut self, cx: &mut FrameCx<'_>, id: CountryId) {
        if self.player == Some(id) {
            return;
        }
        let previous = self.player.replace(id);
        if let Some(previous) = previous {
            self.order_controller(cx, previous, true);
        }
        let published = cx.host.latest();
        let by_ai = published
            .snapshot
            .table::<CountryTable>()
            .and_then(|countries| countries.get_ai(id))
            .unwrap_or(false);
        // The order to the previous country may still wait, so this one may still read as the
        // player's when it was the player's a moment ago.
        if by_ai || previous.is_some() {
            let tick = published.tick;
            let sent = self.order_controller(cx, id, false);
            // Without a previous country this order is the client's, not the player's.
            self.own_order = (sent && previous.is_none()).then(|| OwnOrder {
                tick,
                seq: self.port.last_seq(),
            });
        }
    }

    fn order_controller(&mut self, cx: &mut FrameCx<'_>, country: CountryId, ai: bool) -> bool {
        let sent = submit_controller(cx.host.view(), &self.port, country, ai);
        if let Err(attempt) = &sent {
            self.status = Some(attempt.status().clone());
        }
        sent.is_ok()
    }

    /// The country a world is played as: the one it says a player orders, or the default one.
    fn world_player(snapshot: &Snapshot) -> Option<CountryId> {
        let countries = snapshot.table::<CountryTable>()?;
        let wanted = pack_tag(DEFAULT_PLAYER);
        countries
            .ids()
            .find(|id| countries.get_ai(*id) == Some(false))
            .or_else(|| countries.ids().find(|id| countries.get_tag(*id) == wanted))
            .or_else(|| countries.ids().next())
    }

    /// The owner of the selected province as the player's country knows it: the one the panel
    /// names, so the one the player's orders are about.
    fn selected_owner(&self, cx: &FrameCx<'_>) -> Option<CountryId> {
        let selected = self.selected?;
        let row = cx.map.map().graph().index_of(selected)?;
        let row = ProvinceRow::new(u32::try_from(row).ok()?, 0);
        let published = cx.host.latest();
        with_country_view(&published.snapshot, self.player?.index(), |view| {
            known_owner(view, row)
        })
        .ok()
        .flatten()
    }

    /// Sends the command that moves the tax of the selected province's owner one step.
    pub fn issue_tax(&mut self, cx: &mut FrameCx<'_>, up: bool) -> Attempt {
        let attempt = self.try_tax(cx, up);
        self.status = Some(attempt.status().clone());
        attempt
    }

    fn try_tax(&mut self, cx: &mut FrameCx<'_>, up: bool) -> Attempt {
        let Some(player) = self.player else {
            return Attempt::Refused(Status::plain("status-no-player"));
        };
        let Some(owner) = self.selected_owner(cx) else {
            return Attempt::Refused(Status::plain("status-select-owner"));
        };
        // Only the player's own rate is read: an order about another country is refused
        // without looking at it.
        let rate = (owner == player)
            .then(|| {
                cx.host
                    .latest()
                    .snapshot
                    .table::<CountryTable>()?
                    .get_tax_rate(player)
            })
            .flatten()
            .unwrap_or_default();
        let gate = commands::TaxGate::check(cx.host.view(), player, owner, rate, up);
        if !gate.allowed {
            return Attempt::Refused(
                gate.why_not
                    .map_or_else(|| Status::plain("status-queue-full"), Status::Refused),
            );
        }
        let tag = cx
            .host
            .latest()
            .snapshot
            .table::<CountryTable>()
            .and_then(|countries| countries.get_tag(owner))
            .unwrap_or_default();
        let name = MessageRef::new(strings::country_key(&self.db, tag));
        submit_tax(cx.host.view(), &self.port, player, owner, gate.target, name)
    }

    /// Whether the window of the developer tools is open. What is for developers only, the debug
    /// map, is there only while it is.
    pub fn tools_open(&self) -> bool {
        self.strings
            .as_ref()
            .is_some_and(devtools::SharedStrings::window_open)
    }

    /// Shows the map in `mode`; choosing the price mode again moves to the next good and the
    /// debug mode to the next column. The debug mode paints the world as it is, so it is refused
    /// while the developer tools are closed.
    pub fn set_mode(&mut self, cx: &mut FrameCx<'_>, mode: ModeKind) {
        if mode == ModeKind::Debug && !self.tools_open() {
            return;
        }
        if mode == ModeKind::Debug && self.mode == ModeKind::Debug {
            self.debug_column = (self.debug_column + 1) % DEBUG_COLUMNS.len();
        }
        if mode == ModeKind::Price && self.mode == ModeKind::Price {
            self.panels.next_price_good(&self.db);
        }
        if self.mode != mode
            && let Some(facts) = &mut self.facts
        {
            facts.invalidate();
        }
        self.mode = mode;
        // The player's choice takes the map back from the developer tools.
        if let Some(strings) = &self.strings {
            strings.clear_map_request();
        }
        cx.map.set_mode(mode.map_mode());
    }

    /// From now on every frame waits until the label axes it asked for are there, so that a
    /// run without a window draws the same pictures however fast its machine is.
    pub fn wait_for_labels(&mut self) {
        self.waits_for_labels = true;
    }

    /// Brings the names on the map up to date with `published` and the view.
    fn label_map(&mut self, cx: &mut FrameCx<'_>, published: &Published) {
        let Some(labels) = &mut self.labels else {
            return;
        };
        labels.refresh(
            &published.snapshot,
            cx.map.map(),
            self.panels.l10n(),
            &self.db,
        );
        if self.waits_for_labels {
            labels.wait();
        } else {
            labels.poll();
        }
        labels.show(cx.map, cx.text, *cx.camera, cx.viewport, cx.scale);
    }

    /// Shows the panels in the next language.
    pub fn switch_language(&mut self) {
        self.panels.switch_language();
    }

    fn apply_speed(&mut self, cx: &mut FrameCx<'_>, request: SpeedRequest) {
        let speed = match request {
            SpeedRequest::TogglePause => {
                // What the player sees: a stop that no frame has shown yet looks like the game
                // it stopped.
                let paused = match host_hold(cx).filter(|hold| !self.shows(hold)) {
                    Some(unseen) => unseen.resume.is_paused(),
                    None => cx.host.speed().is_paused(),
                };
                if paused {
                    level_speed(self.level)
                } else {
                    Speed::Paused
                }
            }
            SpeedRequest::SetLevel(level) => {
                self.level = level.clamp(1, SPEED_LEVELS);
                level_speed(self.level)
            }
        };
        self.clear_pause_status();
        self.set_speed(cx, speed);
    }

    /// Whether the last frame showed the stop `hold` stands for.
    fn shows(&self, hold: &Hold) -> bool {
        self.shown_hold
            .as_ref()
            .is_some_and(|shown| hold.same_as(shown))
    }

    /// Asks the host for `speed` for the player. A stop they have not been shown stands (see
    /// [`parva_host::Host::request_speed`]).
    fn set_speed(&mut self, cx: &mut FrameCx<'_>, speed: Speed) {
        if let Err(error) = cx.host.request_speed(speed, self.shown_hold.clone()) {
            self.status = Some(Status::message(
                "status-speed-failed",
                vec![("reason", Arg::Text(error.to_string()))],
            ));
        }
    }

    fn clear_pause_status(&mut self) {
        if let Some(status) = self.pause_status.take()
            && self.status.as_ref() == Some(&status)
        {
            self.status = None;
        }
    }

    /// Says why the host stopped the game (see [`event_pause`]), and keeps the answered choices
    /// apart from the open ones.
    fn watch_choices(&mut self, cx: &mut FrameCx<'_>, published: &Published) {
        let mut waiting = BTreeSet::new();
        if let Some(player) = self.player
            && let Some(pending) = published.snapshot.table::<PendingChoiceTable>()
        {
            let issuer = issuer_of(player).0;
            waiting.extend(
                pending
                    .ids()
                    .filter(|id| {
                        pending
                            .get(*id)
                            .is_some_and(|choice| choice.owner == issuer)
                    })
                    .map(RowId::to_raw),
            );
        }
        for choice in self.pause.observe(published.tick, waiting.clone()) {
            self.notices.reopened(choice);
        }
        let hold = host_hold(cx);
        // The host says it holds before it publishes the tick: the frame shows the stop once
        // its snapshot has that tick.
        self.shown_hold = hold.clone().filter(|hold| published.tick >= hold.tick);
        waiting.retain(|choice| !self.pause.answered().contains_key(choice));
        // What the host stopped for, or else what still waits of it.
        let cause = hold.as_ref().and_then(|hold| {
            hold.keys
                .iter()
                .find(|key| waiting.contains(key))
                .or_else(|| waiting.first())
                .copied()
        });
        self.held = cause.is_some() && hold.is_some_and(|hold| !hold.resume.is_paused());
        let title = cause.and_then(|cause| {
            let pending = published.snapshot.table::<PendingChoiceTable>()?;
            let choice = pending
                .ids()
                .find(|id| id.to_raw() == cause)
                .and_then(|id| pending.get(id))?;
            let events = published.snapshot.resource::<EventRuntime>()?;
            let event = events.set().get(choice.def)?;
            Some(event_title_arg(self.panels.l10n(), &self.db, event.id()))
        });
        let Some(title) = title else {
            self.clear_pause_status();
            return;
        };
        let status = Status::message("status-event-paused", vec![("event", title)]);
        // Said once: what the player does after it may take the status line.
        if self.pause_status.as_ref() != Some(&status) {
            self.pause_status = Some(status.clone());
            self.status = Some(status);
        }
    }

    /// Adds a notification and shows it in the status line.
    fn tell(&mut self, tone: Tone, status: Status) {
        self.notices.push(tone, NoticeKind::Client(status.clone()));
        self.status = Some(status);
    }

    fn file_args(&self, report: &save::SaveReport) -> Vec<(&'static str, Arg)> {
        vec![
            (
                "tick",
                Arg::Int(i64::try_from(report.tick).unwrap_or(i64::MAX)),
            ),
            ("hash", Arg::Text(format!("{:#018x}", report.hash))),
            ("path", Arg::Text(self.save_path.display().to_string())),
        ]
    }

    /// Saves the game to the save file.
    pub fn save(&mut self, cx: &mut FrameCx<'_>) -> Result<save::SaveReport, save::SaveError> {
        let own = self.own_order.map(|order| (order, self.port.as_ref()));
        let before = cx.host.generation();
        let result = save::save_game(cx.host, &self.db, &self.save_path, own);
        // A save restarts the session around the same simulation, so what the developer tools
        // kept of it still holds.
        if let Some(strings) = &self.strings {
            strings.carry_over(before, cx.host.generation());
        }
        match &result {
            Ok(report) => {
                let status = Status::message("notice-saved", self.file_args(report));
                self.tell(Tone::Good, status);
            }
            Err(why) => {
                tracing::warn!(%why, "the game was not saved");
                let status = Status::message("notice-save-failed", vec![("reason", why.reason())]);
                self.tell(Tone::Urgent, status);
            }
        }
        result
    }

    /// Loads the game from the save file.
    pub fn load(&mut self, cx: &mut FrameCx<'_>) -> Result<save::LoadOutcome, String> {
        let result =
            save::load_game_on(cx.host, &self.db, &self.port, &self.save_path, self.threads);
        if result.is_ok()
            && self.keeps_decision_log
            && let Err(error) = cx
                .host
                .swap(|sim| sim.set_causality(Some(DEFAULT_CAUSALITY_CAPACITY)))
        {
            tracing::error!(%error, "the decision log could not be switched on");
        }
        match &result {
            Ok(outcome) => {
                // The loaded world says who plays; what was pending before is gone.
                self.player = None;
                self.own_order = None;
                self.pause.world_replaced();
                self.held = false;
                self.shown_hold = None;
                self.clear_pause_status();
                self.notices.world_replaced();
                // The load first, so that what it has to warn about is the newest.
                let status = Status::message("notice-loaded", self.file_args(&outcome.report));
                self.tell(Tone::Good, status);
                if let Some(changes) = &outcome.changes {
                    let count = i64::try_from(changes.changes).unwrap_or(i64::MAX);
                    self.tell(
                        Tone::Urgent,
                        Status::message("notice-content-changed", vec![("count", Arg::Int(count))]),
                    );
                    if !changes.forgotten.is_empty() {
                        let options = changes.forgotten.join(", ");
                        self.tell(
                            Tone::Urgent,
                            Status::message(
                                "notice-options-forgotten",
                                vec![("options", Arg::Text(options))],
                            ),
                        );
                    }
                }
            }
            Err(why) => self.tell(
                Tone::Urgent,
                Status::message(
                    "notice-load-failed",
                    vec![("reason", Arg::Text(why.clone()))],
                ),
            ),
        }
        result
    }

    /// Answers the pending choice `instance` with option `option`.
    pub fn choose(&mut self, cx: &mut FrameCx<'_>, instance: u64, option: u32) {
        let Some(player) = self.player else {
            return;
        };
        let option = u16::try_from(option).unwrap_or(u16::MAX);
        let held = host_hold(cx).map(|hold| hold.resume);
        match submit_choice(cx.host.view(), &self.port, player, instance, option) {
            Ok(()) => {
                self.notices.answered(instance);
                match self
                    .pause
                    .answer(instance, held, cx.host.speed().is_paused())
                {
                    AfterAnswer::Resume(speed) => {
                        self.clear_pause_status();
                        self.set_speed(cx, speed);
                    }
                    // Commands apply at a tick boundary, and a paused game has none.
                    AfterAnswer::Step => {
                        if let Err(error) = cx.host.step(1) {
                            tracing::warn!(%error, "the answer waits until the game runs");
                        }
                    }
                    AfterAnswer::Nothing => {}
                }
            }
            Err(attempt) => {
                let published = cx.host.latest();
                let reason =
                    attempt
                        .status()
                        .render(self.panels.l10n(), &self.db, &published.snapshot);
                self.tell(
                    Tone::Urgent,
                    Status::message("notice-choice-failed", vec![("reason", Arg::Text(reason))]),
                );
            }
        }
    }

    fn handle_def_event(&mut self, cx: &mut FrameCx<'_>, event: DefEvent) {
        match event {
            DefEvent::Action { action, args } => {
                let arg = |name: &str| {
                    args.iter()
                        .find(|(candidate, _)| candidate == name)
                        .map_or(0, |(_, value)| *value)
                };
                match action {
                    ACTION_MAP_MODE => {
                        let mode = match arg("mode") {
                            1 => ModeKind::Development,
                            2 => ModeKind::Debug,
                            3 => ModeKind::NewsAge,
                            4 => ModeKind::Price,
                            5 => ModeKind::Population,
                            _ => ModeKind::Political,
                        };
                        self.set_mode(cx, mode);
                    }
                    ACTION_SET_TAX => {
                        let _ = self.issue_tax(cx, arg("up") != 0);
                    }
                    ACTION_PLAY_AS => {
                        if let Some(owner) = self.selected_owner(cx) {
                            self.set_player(cx, owner);
                        }
                    }
                    ACTION_SAVE => {
                        let _ = self.save(cx);
                    }
                    ACTION_LOAD => {
                        let _ = self.load(cx);
                    }
                    ACTION_LANGUAGE => self.switch_language(),
                    _ => {}
                }
            }
            DefEvent::EventChoice { instance, option } => self.choose(cx, instance, option),
            DefEvent::NotificationActivated { .. } => {
                let capital = self.player.and_then(|player| {
                    cx.host
                        .latest()
                        .snapshot
                        .table::<CountryTable>()?
                        .get_capital(player)
                });
                if let Some(province) =
                    capital.and_then(|capital| Self::province_at_row(cx, capital.index()))
                {
                    self.select_and_show(cx, province);
                }
            }
            DefEvent::LinkActivated { .. } => {}
        }
    }

    /// Tells that something does not reload, in place of what was said about it before.
    fn report_problem(&mut self, problem: Problem, status: Status) {
        self.clear_problem(problem);
        let id = self
            .notices
            .push(Tone::Urgent, NoticeKind::Client(status.clone()));
        self.status = Some(status.clone());
        self.problems.insert(problem, (id, status));
    }

    /// Takes back what was said about `problem`; `false` when there was none.
    fn clear_problem(&mut self, problem: Problem) -> bool {
        let Some((id, status)) = self.problems.remove(&problem) else {
            return false;
        };
        self.notices.remove(id);
        if self.status.as_ref() == Some(&status) {
            self.status = None;
        }
        true
    }

    fn reload_changes(&mut self, cx: &mut FrameCx<'_>) {
        let poll = self.panels.poll_dev(cx.ui);
        for problem in poll.reloaded {
            if self.clear_problem(problem) {
                self.tell(Tone::Good, Status::plain(problem.recovered_key()));
            }
        }
        for (problem, status) in poll.failures {
            self.report_problem(problem, status);
        }
        let Some(reload) = &mut self.reload else {
            return;
        };
        match reload.poll(cx.host) {
            None => {}
            Some(ContentReloaded::Swapped(db)) => {
                self.db = db;
                self.clear_problem(Problem::Content);
                self.tell(Tone::Good, Status::plain("notice-swap"));
            }
            Some(ContentReloaded::Recovered) => {
                self.clear_problem(Problem::Content);
                self.tell(Tone::Good, Status::plain(Problem::Content.recovered_key()));
            }
            Some(ContentReloaded::NeedsRestart(kinds)) => {
                let kinds = Arg::Text(kinds.join(", "));
                self.report_problem(
                    Problem::Content,
                    Status::message("notice-swap-restart", vec![("kinds", kinds)]),
                );
            }
            Some(ContentReloaded::Failed(why)) => {
                self.report_problem(
                    Problem::Content,
                    failure_status("notice-swap-failed", why.first, why.more),
                );
            }
        }
    }

    /// What the map is painted from in the "news age" mode: the player's knowledge.
    fn news_map(&self) -> Option<MapRequest> {
        let player = self.player.filter(|_| self.mode == ModeKind::NewsAge)?;
        Some(MapRequest {
            observer: player.index(),
            layer: MapLayer::NewsAge,
        })
    }

    /// Brings the player, the notifications and the map facts up to date with `published`.
    fn follow(&mut self, cx: &mut FrameCx<'_>, published: &Published) {
        let snapshot = &published.snapshot;
        if self.player.is_none()
            && let Some(player) = Self::world_player(snapshot)
        {
            self.set_player(cx, player);
        }
        if let Some(player) = self.player
            && let Some(events) = snapshot.resource::<EventRuntime>()
        {
            self.notices.observe(published, player, events.set());
        }
        self.watch_choices(cx, published);
        // Closing the developer tools takes their maps off the screen: what their panels asked to
        // be painted (the truth against what is known among it) and the debug mode. Neither
        // comes back when they are opened again.
        if !self.tools_open() {
            if let Some(strings) = &self.strings {
                strings.clear_map_request();
            }
            if self.mode == ModeKind::Debug {
                self.mode = ModeKind::Political;
                if let Some(facts) = &mut self.facts {
                    facts.invalidate();
                }
            }
        }
        // The developer tools' request first, until the player picks a mode; else the player's
        // own "news age" map.
        let painted = self
            .strings
            .as_ref()
            .and_then(devtools::SharedStrings::map_request)
            .or_else(|| self.news_map());
        let Some(facts) = &mut self.facts else {
            return;
        };
        if let Some(request) = painted {
            if let Err(error) =
                facts.refresh_knowledge(snapshot, cx.map, request, published.sequence)
            {
                tracing::error!(%error, "the knowledge map could not be applied");
            }
            return;
        }
        // The price and population maps, painted from what the player knows.
        let layer = match self.mode {
            ModeKind::Price => Some(EconomyLayer::Price(
                usize::try_from(self.panels.price_good()).unwrap_or(usize::MAX),
            )),
            ModeKind::Population => Some(EconomyLayer::Population),
            _ => None,
        };
        if let Some(layer) = layer {
            let observer = self.player.map(|player| player.index());
            if let Err(error) =
                facts.refresh_economy(snapshot, cx.map, observer, layer, published.sequence)
            {
                tracing::error!(%error, "the economy map could not be applied");
            }
            return;
        }
        cx.map.set_mode(self.mode.map_mode());
        // With no country played there is no news to show the age of.
        if self.mode == ModeKind::NewsAge {
            return;
        }
        let refreshed = if self.mode == ModeKind::Debug {
            let version = snapshot.table::<ProvinceTable>().map_or(0, |provinces| {
                use parva_sim::{AnyColumn, AnyTable};
                provinces
                    .column_by_name(DEBUG_COLUMNS[self.debug_column % DEBUG_COLUMNS.len()])
                    .map_or(0, AnyColumn::root_hash)
            });
            facts.refresh_debug(snapshot, cx.map, self.debug_column, version)
        } else {
            facts.refresh(snapshot, cx.map)
        };
        if let Err(error) = refreshed {
            tracing::error!(%error, "the map facts could not be applied");
        }
    }

    fn show(&mut self, cx: &mut FrameCx<'_>, published: Arc<Published>) {
        let speed = speed_state(cx.host.speed(), self.level);
        let overlay_failure = cx.overlay_failure.map(|failure| {
            Status::message(
                "status-devtools-stopped",
                vec![("reason", Arg::Text(failure.to_owned()))],
            )
        });
        let map = Arc::clone(cx.map.map());
        let host = cx.host.view().clone();
        let frame = Frame {
            db: &self.db,
            host: &host,
            map: &map,
            published,
            player: self.player,
            selected: self.selected,
            mode: self.mode,
            debug_column: self.debug_column,
            tools_open: self.tools_open(),
            speed: SpeedRow {
                paused: speed.paused,
                level: speed.level,
            },
            status: overlay_failure.as_ref().or(self.status.as_ref()),
            notices: &self.notices,
            answered: self.pause.answered(),
            held: self.held,
            narrow: cx.viewport.0 as f32 / cx.scale < NARROW_WIDTH,
        };
        for event in self.panels.update(cx.ui, &frame) {
            self.handle_def_event(cx, event);
        }
    }
}

/// The hold of a host that stopped by itself and has not been given a speed since.
fn host_hold(cx: &FrameCx<'_>) -> Option<Hold> {
    match cx.host.status() {
        HostStatus::Held(hold) if cx.host.speed().is_paused() => Some(hold),
        _ => None,
    }
}

/// The host speed of a level of the speed control.
pub fn level_speed(level: u8) -> Speed {
    let index = usize::from(level.clamp(1, SPEED_LEVELS)) - 1;
    Speed::running(SPEEDS[index]).unwrap_or(Speed::Paused)
}

/// The state of the speed control for a host speed.
pub fn speed_state(speed: Speed, last_level: u8) -> SpeedState {
    if speed.is_paused() {
        return SpeedState {
            paused: true,
            level: last_level,
        };
    }
    let level = SPEEDS
        .iter()
        .position(|&per_second| per_second == speed.ticks_per_second())
        .and_then(|index| u8::try_from(index + 1).ok())
        .unwrap_or(0);
    SpeedState {
        paused: false,
        level,
    }
}

impl GameModule for SandboxClient {
    fn title(&self) -> String {
        "ParvaMachina - Sandbox Realm".to_owned()
    }

    fn build(&mut self, cx: &mut FrameCx<'_>) -> Result<(), AppError> {
        if !self.fonts_registered {
            for font in UI_FONTS {
                cx.text
                    .fonts
                    .register_font(font.to_vec())
                    .map_err(|error| AppError::Module(error.to_string()))?;
            }
            self.fonts_registered = true;
        }
        match &mut self.facts {
            Some(facts) => facts.invalidate(),
            None => self.facts = Some(FactsCache::new(cx.map)),
        }
        if self.labels.is_none() {
            self.labels = Some(ClientLabels::new(cx.map.map()));
        }
        self.panels.build(cx.ui).map_err(AppError::Module)?;
        if self.stops_for_choices && !self.condition_given {
            cx.host
                .set_pause_condition(Some(event_pause::pause_condition()))?;
            self.condition_given = true;
        }
        cx.map.set_mode(self.mode.map_mode());
        cx.map.select(self.selected);
        Ok(())
    }

    fn update(&mut self, cx: &mut FrameCx<'_>) {
        self.reload_changes(cx);
        let generation = cx.host.generation();
        if generation != self.seen_generation {
            self.seen_generation = generation;
            // The world may have changed under the selection (a loaded game).
            if let Some(facts) = &mut self.facts {
                facts.invalidate();
            }
        }
        let published = cx.host.latest();
        if let Some(strings) = &self.strings {
            strings.observe(generation, &published, &self.db);
        }
        self.follow(cx, &published);
        self.show(cx, Arc::clone(&published));
        self.frames += 1;
        if self.frames % 30 == 1
            && let Some(strings) = &self.strings
        {
            strings.record(self.panels.l10n());
        }

        if let Some(mut script) = self.script.take() {
            script.step(self, cx);
            self.script = Some(script);
        }
        // Last, when the camera and the language of this frame are settled.
        self.label_map(cx, &published);
    }

    fn ui_event(&mut self, cx: &mut FrameCx<'_>, event: UiEvent) {
        match event {
            UiEvent::Action(ActionId(action))
                if (ACTION_SPEED..=ACTION_SPEED + u32::from(SPEED_LEVELS)).contains(&action) =>
            {
                let request = match u8::try_from(action - ACTION_SPEED) {
                    Ok(0) | Err(_) => SpeedRequest::TogglePause,
                    Ok(level) => SpeedRequest::SetLevel(level),
                };
                self.apply_speed(cx, request);
            }
            UiEvent::Action(_) | UiEvent::SortChanged { .. } => {}
            UiEvent::RowActivated { row, .. } => {
                let capital = self.panels.capital_of_row(row);
                if let Some(province) = capital.and_then(|row| Self::province_at_row(cx, row)) {
                    self.select_and_show(cx, province);
                }
            }
        }
    }

    fn map_clicked(&mut self, cx: &mut FrameCx<'_>, province: Option<ProvinceId>) {
        self.select(cx, province);
    }

    fn key(&mut self, cx: &mut FrameCx<'_>, press: &KeyPress) {
        if press.repeat {
            return;
        }
        let Key::Character(text) = &press.key else {
            if press.key == Key::Named(parva_platform::NamedKey::Space) {
                self.apply_speed(cx, SpeedRequest::TogglePause);
            }
            return;
        };
        match text.as_str() {
            " " => self.apply_speed(cx, SpeedRequest::TogglePause),
            "m" | "M" => {
                let mode = self.mode.next();
                self.set_mode(cx, mode);
            }
            digit => {
                if let Some(level) = digit
                    .parse::<u8>()
                    .ok()
                    .filter(|level| (1..=SPEED_LEVELS).contains(level))
                {
                    self.apply_speed(cx, SpeedRequest::SetLevel(level));
                }
            }
        }
    }

    fn frame_done(&mut self, cx: &mut FrameCx<'_>, times: &FrameTimes) {
        if let Some(Script::Bench(script)) = &mut self.script {
            script.frame_done(cx, times);
        }
    }
}

/// Whether the run is a windowed one (a smoke run has no display to hover over).
pub fn is_windowed(cx: &FrameCx<'_>) -> bool {
    cx.mode == RunMode::Windowed
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use parva_app::OffscreenOptions;
    use parva_gfx::GfxError;

    use super::*;

    fn parsed(args: &[&str]) -> Result<ClientOptions, String> {
        parse_args(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    /// What `--threads` left out gives the game in a window on this machine.
    fn window_default() -> u32 {
        default_threads(std::thread::available_parallelism().map_or(1, NonZeroUsize::get))
    }

    #[test]
    fn the_default_is_one_thread_per_core_and_at_most_four() {
        for (cores, threads) in [(1, 1), (2, 2), (3, 3), (4, 4), (12, 4), (usize::MAX, 4)] {
            assert_eq!(default_threads(cores), threads, "{cores} cores");
        }
    }

    #[test]
    fn the_window_and_the_bench_take_the_default_and_a_smoke_run_one_thread() {
        for args in [&[][..], &["--play"], &["--bench"]] {
            assert_eq!(parsed(args).unwrap().threads, window_default(), "{args:?}");
        }
        assert_eq!(parsed(&["--smoke-offscreen"]).unwrap().threads, 1);
        // What a test builds is on one thread.
        assert_eq!(ClientOptions::default().threads, 1);
        for mode in ["--play", "--bench", "--smoke-offscreen"] {
            for threads in [1, 3, 4, MAX_THREADS] {
                // The flag counts before the mode flag as after it.
                for args in [
                    [mode, "--threads", &threads.to_string()],
                    ["--threads", &threads.to_string(), mode],
                ] {
                    assert_eq!(parsed(&args).unwrap().threads, threads, "{args:?}");
                }
            }
        }
        for bad in ["0", "257", "-1", "four"] {
            assert!(parsed(&["--threads", bad]).is_err(), "{bad}");
        }
        assert!(parsed(&["--threads"]).is_err());
    }

    #[test]
    fn a_new_game_runs_on_the_threads_of_the_options() {
        for threads in [1, 4] {
            let options = ClientOptions {
                threads,
                ..ClientOptions::default()
            };
            assert_eq!(new_game(&options).unwrap().sim.threads(), threads);
        }
    }

    /// The whole path of the player's load, in the frame loop: needs a GPU adapter, a software
    /// one will do.
    #[test]
    fn a_game_the_client_loads_runs_on_the_threads_it_was_given() {
        const THREADS: u32 = 4;
        let options = ClientOptions {
            threads: THREADS,
            ..ClientOptions::default()
        };
        let game = new_game(&options).unwrap();
        let file = std::env::temp_dir().join(format!(
            "sandbox-client-threads-{}.prvs",
            std::process::id()
        ));
        let seen = Arc::new(AtomicU32::new(0));
        let mut frame = 0;
        let driver: Driver = {
            let seen = Arc::clone(&seen);
            Box::new(move |client, cx| {
                frame += 1;
                if frame == 3 {
                    client.save(cx).expect("the game saves");
                    client.load(cx).expect("the game loads");
                    let threads = cx.host.swap(|sim| sim.threads()).expect("the session");
                    seen.store(threads, Ordering::Relaxed);
                }
            })
        };
        let mut client = SandboxClient::new(
            Arc::clone(&game.db),
            CommandPort::new(),
            file.clone(),
            new_panels(&options).unwrap(),
            Some(Script::Custom(driver)),
        );
        client.use_threads(options.threads);
        let app = App::new(
            app_config("sandbox threads", (1280.0, 800.0)),
            game.map,
            game.sim,
            client,
        );
        let outcome = app.run_offscreen(&OffscreenOptions {
            size: (1280, 800),
            scale: 1.0,
            frames: 4,
            frame_interval: Duration::from_millis(5),
            capture: false,
        });
        let _ = std::fs::remove_file(&file);
        match outcome {
            Ok(_) => assert_eq!(seen.load(Ordering::Relaxed), THREADS),
            Err(AppError::Gfx(GfxError::NoAdapter(why))) => {
                assert!(
                    std::env::var_os("PARVA_REQUIRE_GPU").is_none_or(|value| value != "1"),
                    "PARVA_REQUIRE_GPU=1 but there is no GPU adapter: {why}"
                );
                eprintln!("SKIPPED, no GPU adapter ({why})");
            }
            Err(error) => panic!("{error}"),
        }
    }
}
