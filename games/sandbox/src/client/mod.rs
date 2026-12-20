//! The windowed client of the Sandbox Realm (the `client` feature).
//!
//! `parva_app` owns the window, the GPU, the map renderer, the UI and the simulation session;
//! this module is the game on top of it ([`SandboxClient`], a `GameModule`): a political and a
//! development map mode, a province panel with the owner's tax commands, a country table, the
//! explanation of the tax efficiency as nested tooltips, the speed control, save and load, and
//! the world hash on screen.
//!
//! The client never writes the world. It reads published snapshots and sends commands
//! (`HostView::submit`), which the host validates against the newest snapshot and the simulation
//! validates again at the tick boundary (ADR-008, ADR-011).
//!
//! Three ways to run it, chosen by the command line of the `sandbox` binary:
//!
//! - no arguments (or `--play`): the game in a window;
//! - `--smoke-offscreen [--frames N]`: the same frame loop without a window, driven by a script
//!   that selects a province, sends a tax command, reads the explanation, saves and loads, and
//!   checks that the map and the UI were drawn ([`smoke`]);
//! - `--bench`: the frame-time measurement of ADR-023 in a window ([`mod@bench`]).

#![allow(
    clippy::disallowed_types,
    reason = "the client is presentation code: floats and wall-clock time are legitimate here and never reach the simulation (ADR-010 bans them in the simulation only)"
)]

pub mod bench;
pub mod commands;
pub mod country_table;
pub mod devtools;
pub mod explain;
pub mod hud;
pub mod map_modes;
pub mod names;
pub mod png;
pub mod province_panel;
pub mod save;
pub mod smoke;
pub mod world;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use parva_app::{
    App, AppConfig, AppError, FrameCx, FrameTimes, GameModule, KeyPress, Overlay, RunMode,
};
use parva_cli::{DEFAULT_SCENARIO, Game, SimStart};
use parva_content::{ContentDb, DiskSource, Vfs};
use parva_devtools::InspectorStats;
use parva_host::{HostConfig, HostView, Speed};
use parva_map::{BakedMap, ProvinceId};
use parva_platform::{Key, WindowConfig};
use parva_sim::{Day, Sim, Snapshot};
use parva_ui::style::{Visual, flex_column, flex_row, gap, lpa, px};
use parva_ui::taffy::{AlignItems, Position, Rect, Style};
use parva_ui::{SpeedRequest, SpeedState, TableId, UiEvent};

use self::commands::{Attempt, CommandPort, SandboxLocalizer, TaxGate, submit_tax};
use self::country_table::CountryRows;
use self::hud::{
    ACTION_LOAD, ACTION_MODE_DEVELOPMENT, ACTION_MODE_POLITICAL, ACTION_SAVE, Hud, HudInfo,
    SPEED_LEVELS,
};
use self::map_modes::{FactsCache, ModeKind};
use self::names::{country_name, province_title};
use self::province_panel::{
    ACTION_PLAY_AS, ACTION_TAX_DOWN, ACTION_TAX_UP, OwnerView, ProvinceDetails, ProvincePanel,
    ProvinceView,
};
use self::world::SimView;
use crate::SandboxGame;
use crate::sim::calendar::{calendar, start_day};
use crate::sim::map::baked_map;
use crate::sim::tables::{CountryId, CountryTable, ProvinceId as ProvinceRow, ProvinceTable};
use crate::sim::{KIND_IMPASSABLE, KIND_LAND, KIND_WATER};

/// Ticks per second at each level of the speed control (a tick is a day).
pub const SPEEDS: [u32; SPEED_LEVELS as usize] = [2, 8, 30, 120, 480];

/// The save file of a game that was not told another.
pub const DEFAULT_SAVE_FILE: &str = "sandbox.prvs";

/// The country the player starts as.
const DEFAULT_PLAYER: &str = "ita";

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

/// The fewest frames `--smoke-offscreen --frames` accepts. The smoke script needs about 25 frames
/// on a software adapter (it waits for the simulation thread, so the exact number depends on the
/// machine); this leaves room, and a value below it is a command line error (exit 2) instead of a
/// run that fails its own script.
pub const MIN_SMOKE_FRAMES: u64 = 60;

const _: () = assert!(smoke::DEFAULT_FRAMES >= MIN_SMOKE_FRAMES);

/// What the command line asked for.
#[derive(Clone, Debug)]
pub struct ClientOptions {
    /// What to run.
    pub mode: ClientMode,
    /// World seed of a new game.
    pub seed: u64,
    /// Frames of a smoke or bench run (`None`: the mode's default).
    pub frames: Option<u64>,
    /// Where Save writes and Load reads (`None`: `sandbox.prvs`, or a temporary file in a smoke
    /// run).
    pub save_path: Option<PathBuf>,
    /// Content layers, base first (`None`: the game's own).
    pub content: Vec<PathBuf>,
    /// Whether to attach the developer tools.
    pub devtools: bool,
    /// The diagnostic switches of a bench run (all off by default; any of them makes the
    /// verdict `INVALID`).
    pub bench: bench::BenchSwitches,
    /// Where a bench run writes one CSV row per measured frame (a diagnostic; it does not change
    /// the verdict).
    pub bench_dump: Option<PathBuf>,
    /// Where a smoke run leaves a picture of its last frame (`PARVA_DUMP_DIR` also sets it).
    pub screenshot: Option<PathBuf>,
}

impl Default for ClientOptions {
    fn default() -> Self {
        ClientOptions {
            mode: ClientMode::Play,
            seed: 1,
            frames: None,
            save_path: None,
            content: Vec::new(),
            devtools: true,
            bench: bench::BenchSwitches::default(),
            bench_dump: None,
            screenshot: None,
        }
    }
}

/// The text printed for `--help` of the client modes.
pub const USAGE: &str = "\
sandbox client:
  sandbox [--play]                 play in a window
  sandbox --smoke-offscreen        draw frames without a window and check them
  sandbox --bench                  measure the frame work time (ADR-023)
options:
  --frames N        frames of a smoke or bench run (a smoke run needs at least 60; default 120)
  --seed N          world seed of a new game (default 1)
  --save FILE       the file Save writes and Load reads (default sandbox.prvs)
  --content DIR     a content layer, base first; repeat for more
  --screenshot FILE write the last frame of a smoke run as a PNG
  --bench-dump FILE with --bench: write one CSV row per measured frame (the verdict stands)
diagnostic switches of --bench (each makes the verdict INVALID):
  --bench-no-lod    draw the baked border geometry at every zoom
  --bench-no-borders  do not draw the border pass
  --bench-split-passes  draw the map and the UI in two passes and time each
  --bench-gpu-filler N  after each frame, N untimed extra map passes keep the GPU busy
  --bench-no-vsync  present without waiting for the display
  --no-devtools     leave the developer tools off (F12 toggles them in a window)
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
            "--save" => options.save_path = Some(PathBuf::from(value("--save")?)),
            "--content" => options.content.push(PathBuf::from(value("--content")?)),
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
    Ok(options)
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
    let layers: Vec<(String, PathBuf)> = if layers.is_empty() {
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
    };
    let mut vfs = Vfs::new();
    for (name, path) in layers {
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

/// Builds the content, a new simulation and the map.
///
/// # Errors
///
/// The reason in words.
pub fn new_game(options: &ClientOptions) -> Result<NewGame, String> {
    let db = compile_content(&options.content)?;
    let sim = SandboxGame
        .build_sim(
            &db,
            options.seed,
            SimStart::New {
                scenario: DEFAULT_SCENARIO,
            },
        )
        .map_err(|error| error.to_string())?;
    let map = baked_map().map_err(|error| error.to_string())?.clone();
    Ok(NewGame {
        db: Arc::new(db),
        sim,
        map: Arc::new(map),
    })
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
        ..AppConfig::default()
    }
}

/// The developer tools for the sandbox and a handle on what they did, or why they are off.
pub fn developer_tools(
    port: Arc<CommandPort>,
) -> Result<(Box<dyn Overlay>, Arc<InspectorStats>), String> {
    let inspector = parva_devtools::Inspector::new(
        &parva_devtools::InspectorConfig::default(),
        Box::new(devtools::SandboxTables),
        Box::new(devtools::SandboxEdits::new(port)),
    )
    .map_err(|error| error.to_string())?;
    let stats = inspector.stats();
    Ok((Box::new(inspector), stats))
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
    match options.mode {
        ClientMode::Play => play(&options),
        ClientMode::SmokeOffscreen => smoke::main(&options),
        ClientMode::Bench => bench::main(&options),
    }
}

fn play(options: &ClientOptions) -> ExitCode {
    let game = match new_game(options) {
        Ok(game) => game,
        Err(message) => {
            eprintln!("sandbox: {message}");
            return ExitCode::from(1);
        }
    };
    let port = CommandPort::new();
    let client = SandboxClient::new(
        Arc::clone(&game.db),
        Arc::clone(&port),
        options
            .save_path
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_SAVE_FILE)),
        None,
    );
    let mut app = App::new(
        app_config("ParvaMachina - Sandbox Realm", (1280.0, 800.0)),
        game.map,
        game.sim,
        client,
    );
    if options.devtools {
        match developer_tools(port) {
            Ok((overlay, _)) => app = app.with_overlay(overlay),
            Err(message) => eprintln!("sandbox: the developer tools are off: {message}"),
        }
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

/// What a script can be.
pub enum Script {
    /// The smoke script of `--smoke-offscreen`.
    Smoke(smoke::SmokeScript),
    /// The measurement script of `--bench`.
    Bench(Box<bench::BenchScript>),
}

impl Script {
    fn step(&mut self, client: &mut SandboxClient, cx: &mut FrameCx<'_>) {
        match self {
            Script::Smoke(script) => script.step(client, cx),
            Script::Bench(script) => script.step(client, cx),
        }
    }
}

/// The panels, built once the UI exists.
struct Panels {
    hud: Hud,
    province: ProvincePanel,
    table: TableId,
}

/// The game module of the sandbox.
pub struct SandboxClient {
    db: Arc<ContentDb>,
    port: Arc<CommandPort>,
    save_path: PathBuf,
    panels: Option<Panels>,
    facts: Option<FactsCache>,
    countries: CountryRows,
    player: Option<CountryId>,
    player_version: u64,
    selected: Option<ProvinceId>,
    selection_version: u64,
    mode: ModeKind,
    level: u8,
    notice: String,
    seen_generation: u64,
    script: Option<Script>,
}

impl SandboxClient {
    /// A client over `db`. `script`, when given, drives it (smoke and bench runs).
    pub fn new(
        db: Arc<ContentDb>,
        port: Arc<CommandPort>,
        save_path: PathBuf,
        script: Option<Script>,
    ) -> SandboxClient {
        SandboxClient {
            db,
            port,
            save_path,
            panels: None,
            facts: None,
            countries: CountryRows::new(),
            player: None,
            player_version: 0,
            selected: None,
            selection_version: 0,
            mode: ModeKind::Political,
            level: 2,
            notice: String::new(),
            seen_generation: 0,
            script,
        }
    }

    /// The script, once the run is over.
    pub fn into_script(self) -> Option<Script> {
        self.script
    }

    /// Every text of the province panel (what a check reads).
    fn province_text(&self, cx: &FrameCx<'_>) -> String {
        self.panels
            .as_ref()
            .map(|panels| panels.province.text(cx.ui))
            .unwrap_or_default()
    }

    /// The text of the HUD's hash label.
    fn hud_hash_text(&self, cx: &FrameCx<'_>) -> String {
        self.panels
            .as_ref()
            .and_then(|panels| cx.ui.tree().text(panels.hud.hash_node()))
            .unwrap_or_default()
            .to_owned()
    }

    fn select(&mut self, cx: &mut FrameCx<'_>, province: Option<ProvinceId>) {
        self.selected = province;
        self.selection_version += 1;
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
    }

    fn set_player(&mut self, id: CountryId) {
        if self.player != Some(id) {
            self.player = Some(id);
            self.player_version += 1;
        }
    }

    fn player_label(&self, snapshot: &Snapshot) -> String {
        let tag = self.player.and_then(|id| {
            snapshot
                .table::<CountryTable>()
                .and_then(|countries| countries.get_tag(id))
        });
        tag.map_or_else(|| "nobody".to_owned(), country_name)
    }

    fn default_player(snapshot: &Snapshot) -> Option<CountryId> {
        let countries = snapshot.table::<CountryTable>()?;
        let wanted = crate::sim::setup::pack_tag(DEFAULT_PLAYER);
        countries
            .ids()
            .find(|id| countries.get_tag(*id) == wanted)
            .or_else(|| countries.ids().next())
    }

    /// The date of a tick, as text.
    fn date_text(tick: u64) -> String {
        let day = i64::try_from(tick)
            .ok()
            .and_then(|ticks| start_day().0.checked_add(ticks))
            .map(Day);
        match day.map(|day| calendar().date_of(day)) {
            Some(Ok(date)) => date.to_string(),
            _ => "unknown".to_owned(),
        }
    }

    /// The owner of the selected province and its tax rate, from the newest snapshot.
    fn selected_owner(&self, cx: &FrameCx<'_>) -> Option<(CountryId, parva_det::Fx)> {
        let selected = self.selected?;
        let row = cx.map.map().graph().index_of(selected)?;
        let published = cx.host.latest();
        let owner = published
            .snapshot
            .table::<ProvinceTable>()?
            .get_owner(ProvinceRow::new(u32::try_from(row).ok()?, 0))?;
        if owner.is_none() {
            return None;
        }
        let rate = published
            .snapshot
            .table::<CountryTable>()?
            .get_tax_rate(owner)?;
        Some((owner, rate))
    }

    /// Sends the command that moves the tax of the selected province's owner one step.
    pub fn issue_tax(&mut self, cx: &mut FrameCx<'_>, up: bool) -> Attempt {
        let attempt = self.try_tax(cx, up);
        self.notice = match &attempt {
            Attempt::Queued(text) | Attempt::Refused(text) => text.clone(),
        };
        attempt
    }

    fn try_tax(&mut self, cx: &mut FrameCx<'_>, up: bool) -> Attempt {
        let Some(player) = self.player else {
            return Attempt::Refused("There is no country to act for".to_owned());
        };
        let Some((owner, rate)) = self.selected_owner(cx) else {
            return Attempt::Refused("Select a province that has an owner first".to_owned());
        };
        let gate = TaxGate::check(cx.host.view(), player, owner, rate, up);
        if !gate.allowed {
            let reason = gate.why_not.map_or_else(
                || "refused".to_owned(),
                |why| why.message(&SandboxLocalizer),
            );
            return Attempt::Refused(reason);
        }
        let label = {
            let published = cx.host.latest();
            published
                .snapshot
                .table::<CountryTable>()
                .and_then(|countries| countries.get_tag(owner))
                .map_or_else(|| "the country".to_owned(), country_name)
        };
        submit_tax(
            cx.host.view(),
            &self.port,
            player,
            owner,
            gate.target,
            &label,
        )
    }

    fn set_mode(&mut self, cx: &mut FrameCx<'_>, mode: ModeKind) {
        self.mode = mode;
        cx.map.set_mode(mode.map_mode());
        if let Some(panels) = &mut self.panels {
            panels.hud.show_mode(cx.ui, mode);
        }
    }

    fn apply_speed(&mut self, cx: &mut FrameCx<'_>, request: SpeedRequest) {
        let speed = match request {
            SpeedRequest::TogglePause => {
                if cx.host.speed().is_paused() {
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
        if let Err(error) = cx.host.set_speed(speed) {
            self.notice = format!("The speed could not be changed: {error}");
        }
    }

    /// Saves the game to the save file.
    pub fn save(&mut self, cx: &mut FrameCx<'_>) -> Result<save::SaveReport, String> {
        let result = save::save_game(cx.host, &self.db, &self.save_path);
        self.notice = match &result {
            Ok(report) => format!(
                "Saved tick {} (hash {:#018x}) to {}",
                report.tick,
                report.hash,
                self.save_path.display()
            ),
            Err(why) => format!("Save failed: {why}"),
        };
        result
    }

    /// Loads the game from the save file.
    pub fn load(&mut self, cx: &mut FrameCx<'_>) -> Result<save::SaveReport, String> {
        let result = save::load_game(cx.host, &self.db, &self.port, &self.save_path);
        self.notice = match &result {
            Ok(report) => format!(
                "Loaded tick {} (hash {:#018x}) from {}",
                report.tick,
                report.hash,
                self.save_path.display()
            ),
            Err(why) => format!("Load failed: {why}"),
        };
        result
    }

    fn handle_action(&mut self, cx: &mut FrameCx<'_>, action: parva_ui::ActionId) {
        if let Some(request) = self
            .panels
            .as_ref()
            .and_then(|panels| panels.hud.speed.decode(action))
        {
            self.apply_speed(cx, request);
            return;
        }
        match action {
            ACTION_MODE_POLITICAL => self.set_mode(cx, ModeKind::Political),
            ACTION_MODE_DEVELOPMENT => self.set_mode(cx, ModeKind::Development),
            ACTION_SAVE => {
                let _ = self.save(cx);
            }
            ACTION_LOAD => {
                let _ = self.load(cx);
            }
            ACTION_TAX_DOWN => {
                let _ = self.issue_tax(cx, false);
            }
            ACTION_TAX_UP => {
                let _ = self.issue_tax(cx, true);
            }
            ACTION_PLAY_AS => {
                if let Some((owner, _)) = self.selected_owner(cx) {
                    self.set_player(owner);
                }
            }
            _ => {}
        }
    }

    fn build_panels(&mut self, cx: &mut FrameCx<'_>) {
        let scale = cx.ui.scale();
        let root = cx.ui.root();
        let margin = lpa(8.0 * scale);
        let layer = cx.ui.tree_mut().add_box(
            root,
            Style {
                position: Position::Absolute,
                inset: Rect {
                    left: margin,
                    right: margin,
                    top: margin,
                    bottom: margin,
                },
                gap: gap(0.0, 8.0 * scale),
                ..flex_column()
            },
            Visual::default(),
        );
        let hud = Hud::build(cx.ui, layer);
        let middle = cx.ui.tree_mut().add_box(
            layer,
            Style {
                flex_grow: 1.0,
                gap: gap(8.0 * scale, 0.0),
                min_size: parva_ui::taffy::Size {
                    width: lpa(0.0),
                    height: lpa(0.0),
                },
                align_items: AlignItems::STRETCH,
                ..flex_row()
            },
            Visual::default(),
        );
        let province = ProvincePanel::build(cx.ui, middle);
        cx.ui.tree_mut().add_box(
            middle,
            Style {
                flex_grow: 1.0,
                ..Style::default()
            },
            Visual::default(),
        );
        let table = cx.ui.add_table(
            middle,
            Style {
                size: parva_ui::taffy::Size {
                    width: px(460.0 * scale),
                    height: parva_ui::taffy::style_helpers::auto(),
                },
                flex_shrink: 0.0,
                ..Style::default()
            },
            &country_table::spec(),
        );
        self.panels = Some(Panels {
            hud,
            province,
            table,
        });
    }
}

/// What the province panel's query reads besides the snapshot.
pub struct ProvinceInputs<'a> {
    /// The province selected on the map.
    pub selected: Option<ProvinceId>,
    /// The country the player plays.
    pub player: Option<CountryId>,
    /// The content (the names of the modifiers).
    pub db: &'a ContentDb,
    /// The host, for the pre-validation of the tax commands.
    pub host: &'a HostView,
    /// The map.
    pub map: &'a BakedMap,
    /// The world.
    pub snapshot: &'a Snapshot,
}

/// The province panel's query: the selected province, its owner, the owner's tax commands as the
/// rules would take them now, and the explanation of the tax efficiency. It runs only when a
/// column the panel reads changed.
pub fn province_view(inputs: &ProvinceInputs<'_>) -> ProvinceView {
    let selected = inputs.selected.and_then(|id| {
        let row = inputs.map.graph().index_of(id)?;
        let info = inputs.map.graph().provinces().get(row)?;
        let provinces = inputs.snapshot.table::<ProvinceTable>()?;
        let countries = inputs.snapshot.table::<CountryTable>()?;
        let province = provinces.get(ProvinceRow::new(u32::try_from(row).ok()?, 0))?;
        let owner = (!province.owner.is_none())
            .then(|| {
                countries
                    .get(province.owner)
                    .map(|country| (province.owner, country))
            })
            .flatten()
            .map(|(id, country)| {
                let gate = |up: bool| match inputs.player {
                    Some(player) => TaxGate::check(inputs.host, player, id, country.tax_rate, up),
                    None => TaxGate {
                        target: country.tax_rate,
                        allowed: false,
                        why_not: None,
                    },
                };
                OwnerView {
                    name: country_name(country.tag),
                    treasury: country.treasury,
                    tax_rate: country.tax_rate,
                    stability: country.stability,
                    at_war: country.at_war,
                    is_player: inputs.player == Some(id),
                    down: gate(false),
                    up: gate(true),
                    efficiency: explain::tax_efficiency_tooltip(inputs.snapshot, inputs.db, id)
                        .map(|(breakdown, tooltip)| (breakdown.total, tooltip)),
                }
            });
        Some(ProvinceDetails {
            title: province_title(&info.key),
            kind: match province.kind {
                KIND_LAND => "Land",
                KIND_WATER => "Water",
                KIND_IMPASSABLE => "Impassable",
                _ => "Unknown",
            },
            development: province.development,
            population: province.population,
            besieger: (!province.besieger.is_none())
                .then(|| countries.get_tag(province.besieger))
                .flatten()
                .map(country_name),
            owner,
        })
    });
    ProvinceView { selected }
}

fn level_speed(level: u8) -> Speed {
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
        if self.facts.is_none() {
            self.facts = Some(FactsCache::new(cx.map));
        } else if let Some(facts) = &mut self.facts {
            facts.invalidate();
        }
        self.build_panels(cx);
        // Everything the panels show is read again on the next update.
        self.selection_version += 1;
        self.countries = CountryRows::new();
        cx.map.set_mode(self.mode.map_mode());
        cx.map.select(self.selected);
        if let Some(panels) = &mut self.panels {
            panels.hud.show_mode(cx.ui, self.mode);
        }
        Ok(())
    }

    fn update(&mut self, cx: &mut FrameCx<'_>) {
        let published = cx.host.latest();
        let snapshot = &published.snapshot;
        let generation = cx.host.generation();
        if generation != self.seen_generation {
            self.seen_generation = generation;
            if let Some(facts) = &mut self.facts {
                facts.invalidate();
            }
            // The world may have changed under the selection (a loaded game).
            self.selection_version += 1;
        }
        if self.player.is_none()
            && let Some(player) = Self::default_player(snapshot)
        {
            self.set_player(player);
        }
        if let Some(facts) = &mut self.facts
            && let Err(error) = facts.refresh(snapshot, cx.map)
        {
            tracing::error!(%error, "the map facts could not be applied");
        }

        let view = SimView::new(snapshot, self.selection_version, self.player_version);
        self.countries.refresh(snapshot, &view);
        let date = Self::date_text(published.tick);
        let player = self.player_label(snapshot);
        let speed = speed_state(cx.host.speed(), self.level);
        let notice = if let Some(failure) = cx.overlay_failure {
            format!("Developer tools stopped: {failure}")
        } else {
            self.notice.clone()
        };
        if let Some(panels) = &mut self.panels {
            panels.hud.show(
                cx.ui,
                &HudInfo {
                    date: &date,
                    tick: published.tick,
                    hash: published.hash,
                    player: &player,
                    status: &notice,
                },
            );
            panels.hud.show_speed(cx.ui, speed);
            let map = Arc::clone(cx.map.map());
            let host = cx.host.view().clone();
            panels.province.update(cx.ui, &view, |_| {
                province_view(&ProvinceInputs {
                    selected: self.selected,
                    player: self.player,
                    db: &self.db,
                    host: &host,
                    map: &map,
                    snapshot,
                })
            });
            cx.ui.update_table(panels.table, &self.countries);
        }

        if let Some(mut script) = self.script.take() {
            script.step(self, cx);
            self.script = Some(script);
        }
    }

    fn ui_event(&mut self, cx: &mut FrameCx<'_>, event: UiEvent) {
        match event {
            UiEvent::Action(action) => self.handle_action(cx, action),
            UiEvent::RowActivated { row, .. } => {
                let capital = self.countries.row(row).map(|country| country.capital);
                if let Some(province) = capital.and_then(|row| Self::province_at_row(cx, row)) {
                    self.select_and_show(cx, province);
                }
            }
            UiEvent::SortChanged { .. } => {}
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
                let mode = self.mode.other();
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
