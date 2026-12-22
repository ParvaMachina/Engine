//! The smoke run: `sandbox --smoke-offscreen --frames N`.
//!
//! The whole client loop runs without a window. A script drives it like a player would, and every
//! step it takes is a recorded check:
//!
//! 1. select the capital of the country played; the province panel shows it;
//! 2. send the tax command from the panel's own code path; it is accepted, it applies in the next
//!    snapshot, and the panel shows the new rate;
//! 3. ask for the explanation of the tax efficiency: the items are the content's modifiers, a
//!    source with a condition opens its explanation as a second tooltip level, and hovering the
//!    efficiency line opens the tooltip for real;
//! 4. save, change the tax, load: the HUD shows the hash of the save again.
//!
//! After the last frame the picture is checked: the map filled the target with more than the
//! background colour, the UI drew its panels, and the developer tools (when attached) drew meshes
//! and decoded every row of the province table.
//!
//! The run needs a GPU adapter (lavapipe in the container). Without one it reports that it could
//! not run, which the callers turn into a skip or, with `PARVA_REQUIRE_GPU=1`, a failure.

use std::collections::BTreeSet;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use parva_app::{App, AppError, FrameCx, OffscreenOptions};
use parva_det::Fx;
use parva_gfx::{GfxError, Rect};
use parva_map_render::MapTheme;
use parva_platform::InputEvent;

use super::commands::{Attempt, CommandPort, TAX_STEP};
use super::names::percent;
use super::{
    ClientMode, ClientOptions, SandboxClient, Script, app_config, developer_tools, explain,
    new_game,
};
use crate::sim::tables::CountryTable;

/// Frames a wait gives the simulation thread before the check counts as failed.
const WAIT_FRAMES: u64 = 240;
/// Frames of a smoke run when `--frames` is not given.
pub const DEFAULT_FRAMES: u64 = 120;
/// The size of the offscreen target.
pub const TARGET_SIZE: (u32, u32) = (1280, 800);

/// One thing the run verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// What was verified.
    pub name: String,
    /// Whether it held.
    pub passed: bool,
    /// What was observed.
    pub detail: String,
}

/// Why the run could not even start or finish.
#[derive(Debug, thiserror::Error)]
pub enum SmokeError {
    /// No GPU adapter (a machine without a software rasteriser).
    #[error("no GPU adapter: {0}")]
    NoAdapter(String),
    /// The game could not be set up.
    #[error("{0}")]
    Setup(String),
    /// The frame loop failed.
    #[error("{0}")]
    Run(String),
}

/// What a smoke run found.
#[derive(Clone, Debug)]
pub struct SmokeReport {
    /// Every check, in the order it was made.
    pub checks: Vec<Check>,
    /// Frames drawn.
    pub frames: u64,
    /// The adapter that drew them.
    pub adapter: String,
}

impl SmokeReport {
    /// Whether every check held.
    pub fn passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|check| check.passed)
    }

    /// The checks that did not hold.
    pub fn failures(&self) -> Vec<&Check> {
        self.checks.iter().filter(|check| !check.passed).collect()
    }

    /// The report as text, one line per check.
    pub fn render(&self) -> String {
        let mut out = format!(
            "sandbox smoke (offscreen): {} frames on {}\n",
            self.frames, self.adapter
        );
        for check in &self.checks {
            out.push_str(&format!(
                "  [{}] {} - {}\n",
                if check.passed { "ok" } else { "FAIL" },
                check.name,
                check.detail
            ));
        }
        out.push_str(if self.passed() {
            "result: PASS\n"
        } else {
            "result: FAIL\n"
        });
        out
    }
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Warmup,
    Selected { at: u64 },
    TaxSent { at: u64, tick: u64, expected: Fx },
    TaxApplied { at: u64, expected: Fx },
    Hover { at: u64 },
    Nested { at: u64 },
    Closed { at: u64 },
    Saved { at: u64 },
    Mutated { at: u64, tick: u64 },
    Loaded { at: u64 },
    Done,
}

/// The script of the smoke run.
pub struct SmokeScript {
    phase: Phase,
    checks: Vec<Check>,
    rate_before: Fx,
    saved_hash: u64,
}

impl SmokeScript {
    /// A script at its first step.
    pub fn new() -> SmokeScript {
        SmokeScript {
            phase: Phase::Warmup,
            checks: Vec::new(),
            rate_before: Fx::ZERO,
            saved_hash: 0,
        }
    }

    /// The checks made so far.
    pub fn checks(&self) -> &[Check] {
        &self.checks
    }

    /// Whether the script reached its last step.
    pub fn is_done(&self) -> bool {
        matches!(self.phase, Phase::Done)
    }

    fn check(&mut self, name: &str, passed: bool, detail: impl Into<String>) {
        self.checks.push(Check {
            name: name.to_owned(),
            passed,
            detail: detail.into(),
        });
    }

    /// Takes the next step of the script.
    pub fn step(&mut self, client: &mut SandboxClient, cx: &mut FrameCx<'_>) {
        let frame = cx.frame;
        let published = cx.host.latest();
        match self.phase {
            Phase::Warmup => {
                if frame < 3 {
                    return;
                }
                let Some(player) = client.player else {
                    self.check("a country is played", false, "the world has no country");
                    self.phase = Phase::Done;
                    return;
                };
                let capital = published
                    .snapshot
                    .table::<CountryTable>()
                    .and_then(|countries| countries.get_capital(player))
                    .and_then(|capital| SandboxClient::province_at_row(cx, capital.index()));
                let Some(capital) = capital else {
                    self.check("the capital is on the map", false, "no capital province");
                    self.phase = Phase::Done;
                    return;
                };
                self.rate_before = published
                    .snapshot
                    .table::<CountryTable>()
                    .and_then(|countries| countries.get_tax_rate(player))
                    .unwrap_or(Fx::ZERO);
                client.select_and_show(cx, capital);
                self.phase = Phase::Selected { at: frame };
            }
            Phase::Selected { at } => {
                if frame < at + 2 {
                    return;
                }
                let text = client.province_text(cx);
                let tag = client
                    .player_label(&published.snapshot)
                    .to_ascii_uppercase();
                self.check(
                    "the province panel shows the selected province and its owner",
                    text.contains(&format!("Owner: {tag}")) && text.contains("Tax rate"),
                    first_lines(&text, 3),
                );
                let attempt = client.issue_tax(cx, true);
                let queued = matches!(attempt, Attempt::Queued(_));
                self.check(
                    "the tax command is accepted for the country played",
                    queued,
                    match &attempt {
                        Attempt::Queued(text) | Attempt::Refused(text) => text.clone(),
                    },
                );
                if !queued {
                    self.phase = Phase::Done;
                    return;
                }
                let stepped = cx.host.step(1).is_ok();
                self.check("the host takes a step request", stepped, "step(1)");
                self.phase = Phase::TaxSent {
                    at: frame,
                    tick: published.tick,
                    expected: self.rate_before + TAX_STEP,
                };
            }
            Phase::TaxSent { at, tick, expected } => {
                if published.tick > tick {
                    let rate = client
                        .player
                        .and_then(|player| {
                            published
                                .snapshot
                                .table::<CountryTable>()
                                .and_then(|countries| countries.get_tax_rate(player))
                        })
                        .unwrap_or(Fx::ZERO);
                    self.check(
                        "the command shows in the next snapshot",
                        rate == expected,
                        format!(
                            "tick {} -> {}, tax {} -> {}",
                            tick,
                            published.tick,
                            percent(self.rate_before),
                            percent(rate)
                        ),
                    );
                    self.phase = Phase::TaxApplied {
                        at: frame,
                        expected,
                    };
                } else if frame > at + WAIT_FRAMES {
                    self.check(
                        "the command shows in the next snapshot",
                        false,
                        "no new snapshot arrived",
                    );
                    self.phase = Phase::Done;
                }
            }
            Phase::TaxApplied { at, expected } => {
                if frame < at + 2 {
                    return;
                }
                let text = client.province_text(cx);
                let wanted = format!("Tax rate {}", percent(expected));
                self.check(
                    "the panel shows the new tax rate",
                    text.contains(&wanted),
                    format!("looking for `{wanted}`"),
                );
                self.explain_checks(client, cx, &published.snapshot);
                let line = client
                    .panels
                    .as_ref()
                    .and_then(|panels| panels.province.landmarks().efficiency);
                if let Some(node) = line {
                    let rect = cx.ui.rect(node);
                    point_at(cx, rect);
                    self.phase = Phase::Hover { at: frame };
                } else {
                    self.phase = Phase::Saved { at: frame };
                    self.save_step(client, cx);
                }
            }
            Phase::Hover { at } => {
                if frame < at + 2 {
                    return;
                }
                let depth = cx.ui.tooltips().depth();
                let title = cx
                    .ui
                    .tooltips()
                    .content(1)
                    .map(|content| content.title.clone())
                    .unwrap_or_default();
                self.check(
                    "hovering the efficiency line opens its tooltip",
                    depth >= 1 && title == "Tax efficiency",
                    format!("{depth} level(s), title `{title}`"),
                );
                match cx.ui.tooltips().line_rect(cx.ui.tree(), 1, 0) {
                    Some(rect) => {
                        point_at(cx, rect);
                        self.phase = Phase::Nested { at: frame };
                    }
                    None => {
                        self.check(
                            "a source opens the explanation of its condition",
                            false,
                            "the first line has no nested content",
                        );
                        self.phase = Phase::Closed { at: frame };
                    }
                }
            }
            Phase::Nested { at } => {
                if frame < at + 2 {
                    return;
                }
                let depth = cx.ui.tooltips().depth();
                let lines = cx
                    .ui
                    .tooltips()
                    .content(2)
                    .map(|content| content.lines.len())
                    .unwrap_or(0);
                self.check(
                    "a source opens the explanation of its condition",
                    depth == 2 && lines > 0,
                    format!("{depth} level(s), {lines} line(s) on the second"),
                );
                let _ = cx.ui.handle(&InputEvent::PointerMoved { x: 1.0, y: 1.0 });
                self.phase = Phase::Closed { at: frame };
            }
            Phase::Closed { at } => {
                if frame < at + 1 {
                    return;
                }
                self.phase = Phase::Saved { at: frame };
                self.save_step(client, cx);
            }
            Phase::Saved { at } => {
                if frame < at + 3 {
                    return;
                }
                let hash = self.saved_hash;
                let hud = client.hud_hash_text(cx);
                self.check(
                    "the HUD shows the hash of the saved state",
                    hud.contains(&format!("{hash:#018x}")),
                    format!("saved {hash:#018x}, HUD `{hud}`"),
                );
                // Change the world so a load has something to undo.
                let attempt = client.issue_tax(cx, true);
                let queued = matches!(attempt, Attempt::Queued(_));
                let _ = cx.host.step(1);
                self.check(
                    "an order after the save is accepted",
                    queued,
                    match &attempt {
                        Attempt::Queued(text) | Attempt::Refused(text) => text.clone(),
                    },
                );
                self.phase = Phase::Mutated {
                    at: frame,
                    tick: published.tick,
                };
            }
            Phase::Mutated { at, tick } => {
                if published.tick > tick || frame > at + WAIT_FRAMES {
                    let moved = published.hash != self.saved_hash;
                    self.check(
                        "the game moved on after the save",
                        moved,
                        format!("hash {:#018x}", published.hash),
                    );
                    let loaded = client.load(cx);
                    let hash = self.saved_hash;
                    match loaded {
                        Ok(report) => self.check(
                            "the saved game loads",
                            report.hash == hash,
                            format!("loaded tick {} hash {:#018x}", report.tick, report.hash),
                        ),
                        Err(why) => self.check("the saved game loads", false, why),
                    }
                    self.phase = Phase::Loaded { at: frame };
                }
            }
            Phase::Loaded { at } => {
                if frame < at + 3 {
                    return;
                }
                let hash = self.saved_hash;
                let hud = client.hud_hash_text(cx);
                self.check(
                    "after loading, the HUD shows the saved hash again",
                    hud.contains(&format!("{hash:#018x}")),
                    format!("saved {hash:#018x}, HUD `{hud}`"),
                );
                self.phase = Phase::Done;
            }
            Phase::Done => {}
        }
    }
}

impl Default for SmokeScript {
    fn default() -> Self {
        SmokeScript::new()
    }
}

fn point_at(cx: &mut FrameCx<'_>, rect: Rect) {
    let _ = cx.ui.handle(&InputEvent::PointerMoved {
        x: rect.x + rect.w / 2.0,
        y: rect.y + rect.h / 2.0,
    });
}

fn first_lines(text: &str, count: usize) -> String {
    text.lines().take(count).collect::<Vec<_>>().join(" / ")
}

impl SmokeScript {
    fn explain_checks(
        &mut self,
        client: &mut SandboxClient,
        cx: &mut FrameCx<'_>,
        snapshot: &parva_sim::Snapshot,
    ) {
        let Some(player) = client.player else {
            return;
        };
        // The modifiers of the tax efficiency; those of the construction speed
        // are another key.
        let modifiers = client
            .db
            .kind(crate::sim::content::KIND_MODIFIER)
            .map_or(0, |kind| {
                kind.iter()
                    .filter(|definition| definition.data()["key"] != "construction_speed")
                    .count()
            });
        match explain::tax_efficiency_tooltip(snapshot, &client.db, player) {
            Some((breakdown, tooltip)) => {
                self.check(
                    "the explanation itemises every tax modifier",
                    breakdown.items.len() == modifiers
                        && tooltip.lines.len() == modifiers
                        && modifiers > 0,
                    format!(
                        "{} item(s) for {modifiers} modifier(s): {}",
                        breakdown.items.len(),
                        tooltip
                            .lines
                            .iter()
                            .map(|line| line.text.as_str())
                            .collect::<Vec<_>>()
                            .join("; ")
                    ),
                );
                self.check(
                    "the breakdown adds up",
                    breakdown.is_consistent(),
                    format!("total {}", percent(breakdown.total)),
                );
                self.check(
                    "a source with a condition opens a second level",
                    tooltip.depth() >= 2,
                    format!("depth {}", tooltip.depth()),
                );
            }
            None => self.check("the explanation is available", false, "no breakdown"),
        }
        let carried = client
            .panels
            .as_ref()
            .and_then(|panels| panels.province.landmarks().efficiency)
            .and_then(|node| cx.ui.tree().data(node))
            .is_some_and(|data| data.interact.tooltip.is_some());
        self.check(
            "the efficiency line carries the explanation",
            carried,
            "tooltip on the panel's efficiency line",
        );
    }

    fn save_step(&mut self, client: &mut SandboxClient, cx: &mut FrameCx<'_>) {
        match client.save(cx) {
            Ok(report) => {
                self.saved_hash = report.hash;
                self.check(
                    "the game saves",
                    true,
                    format!(
                        "tick {} hash {:#018x}, {} tick(s) stepped to apply orders",
                        report.tick, report.hash, report.flushed_ticks
                    ),
                );
            }
            Err(why) => {
                self.check("the game saves", false, why);
                self.phase = Phase::Done;
            }
        }
    }
}

/// Runs the smoke script and checks the picture.
///
/// # Errors
///
/// [`SmokeError::NoAdapter`] when there is no GPU, the others when the game or the loop fails.
pub fn run(options: &ClientOptions) -> Result<SmokeReport, SmokeError> {
    let game = new_game(options).map_err(SmokeError::Setup)?;
    let port = CommandPort::new();
    let created_save = options.save_path.is_none();
    let save_path = options.save_path.clone().unwrap_or_else(|| {
        std::env::temp_dir().join(format!("sandbox-smoke-{}.prvs", std::process::id()))
    });
    let client = SandboxClient::new(
        Arc::clone(&game.db),
        Arc::clone(&port),
        save_path.clone(),
        Some(Script::Smoke(SmokeScript::new())),
    );
    let mut app = App::new(
        app_config(
            "sandbox smoke",
            (f64::from(TARGET_SIZE.0), f64::from(TARGET_SIZE.1)),
        ),
        game.map,
        game.sim,
        client,
    );
    let mut inspector = None;
    let mut inspector_note = None;
    if options.devtools {
        match developer_tools(port) {
            Ok((overlay, stats)) => {
                app = app.with_overlay(overlay);
                inspector = Some(stats);
            }
            Err(why) => inspector_note = Some(why),
        }
    }
    let frames = options.frames.unwrap_or(DEFAULT_FRAMES);
    let outcome = app
        .run_offscreen(&OffscreenOptions {
            size: TARGET_SIZE,
            scale: 1.0,
            frames,
            frame_interval: Duration::from_millis(5),
            capture: true,
        })
        .map_err(|error| match error {
            AppError::Gfx(GfxError::NoAdapter(why)) => SmokeError::NoAdapter(why),
            other => SmokeError::Run(other.to_string()),
        })?;
    if created_save {
        let _ = std::fs::remove_file(&save_path);
    }

    let mut checks = match outcome.module.into_script() {
        Some(Script::Smoke(script)) => {
            let mut checks = script.checks().to_vec();
            if !script.is_done() {
                checks.push(Check {
                    name: "the script finished".to_owned(),
                    passed: false,
                    detail: format!("not within {frames} frames; give --frames more"),
                });
            }
            checks
        }
        _ => Vec::new(),
    };
    if let Some(pixels) = &outcome.pixels {
        let dump = options.screenshot.clone().or_else(|| {
            std::env::var_os("PARVA_DUMP_DIR")
                .map(|dir| std::path::PathBuf::from(dir).join("sandbox-smoke.png"))
        });
        if let Some(path) = dump
            && let Err(error) = super::png::write_png(&path, pixels, outcome.size.0, outcome.size.1)
        {
            eprintln!("sandbox smoke: the screenshot was not written: {error}");
        }
        checks.extend(picture_checks(pixels, outcome.size, outcome.ui_instances));
    }
    checks.push(Check {
        name: "the GPU reports no validation errors".to_owned(),
        passed: outcome.gpu_errors.0 == 0,
        detail: match &outcome.gpu_errors.1 {
            Some(last) => format!("{} error(s), the last: {last}", outcome.gpu_errors.0),
            None => "none".to_owned(),
        },
    });
    match (&inspector, &outcome.overlay_failure, &inspector_note) {
        (_, Some(why), _) => checks.push(Check {
            name: "the developer tools stay up".to_owned(),
            passed: false,
            detail: why.clone(),
        }),
        (Some(stats), None, _) => {
            let meshes = stats.meshes.load(Ordering::Relaxed);
            let rows = stats.rows_decoded.load(Ordering::Relaxed);
            let drawn = stats.frames_drawn.load(Ordering::Relaxed);
            checks.push(Check {
                name: "the developer tools draw and read the tables".to_owned(),
                passed: drawn > 0 && meshes > 0 && rows > 0,
                detail: format!("{drawn} frame(s), {meshes} mesh(es), {rows} row(s) decoded"),
            });
        }
        (None, None, Some(why)) => checks.push(Check {
            name: "the developer tools draw and read the tables".to_owned(),
            // No font on this machine: the run is still valid, the tools are simply off.
            passed: true,
            detail: format!("skipped, the tools are off: {why}"),
        }),
        (None, None, None) => {}
    }
    Ok(SmokeReport {
        checks,
        frames: outcome.frames,
        adapter: outcome.adapter.name,
    })
}

/// Checks the last frame: RGBA8 rows without padding.
pub fn picture_checks(pixels: &[u8], size: (u32, u32), ui_instances: usize) -> Vec<Check> {
    let background = MapTheme::default()
        .background
        .0
        .map(|v| (v * 255.0 + 0.5) as u8);
    let panel = parva_ui::style::pal::PANEL
        .0
        .map(|v| (v * 255.0 + 0.5) as u8);
    let close = |pixel: &[u8], wanted: [u8; 3]| {
        pixel
            .iter()
            .zip(wanted)
            .all(|(have, want)| have.abs_diff(want) <= 2)
    };
    let total = pixels.len() / 4;
    let mut not_background = 0usize;
    let mut panel_pixels = 0usize;
    let mut colours = BTreeSet::new();
    for pixel in pixels.as_chunks::<4>().0 {
        if !close(&pixel[..3], [background[0], background[1], background[2]]) {
            not_background += 1;
            if colours.len() < 64 {
                colours.insert([pixel[0], pixel[1], pixel[2]]);
            }
        }
        if close(&pixel[..3], [panel[0], panel[1], panel[2]]) {
            panel_pixels += 1;
        }
    }
    let share = not_background * 100 / total.max(1);
    vec![
        Check {
            name: "the map is drawn".to_owned(),
            passed: share >= 20 && colours.len() >= 8,
            detail: format!(
                "{share}% of the {}x{} target differs from the background, {} distinct colours",
                size.0,
                size.1,
                colours.len()
            ),
        },
        Check {
            name: "the UI is drawn".to_owned(),
            passed: ui_instances >= 20 && panel_pixels >= 2_000,
            detail: format!("{ui_instances} UI quads, {panel_pixels} panel-coloured pixels"),
        },
    ]
}

/// The entry point of `--smoke-offscreen`.
pub fn main(options: &ClientOptions) -> ExitCode {
    debug_assert_eq!(options.mode, ClientMode::SmokeOffscreen);
    match run(options) {
        Ok(report) => {
            print!("{}", report.render());
            if report.passed() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(SmokeError::NoAdapter(why)) => {
            let required = std::env::var_os("PARVA_REQUIRE_GPU").is_some_and(|value| value == "1");
            if required {
                eprintln!("sandbox smoke: PARVA_REQUIRE_GPU=1 but there is no GPU adapter: {why}");
                ExitCode::from(1)
            } else {
                eprintln!("sandbox smoke: SKIPPED, no GPU adapter ({why})");
                ExitCode::from(3)
            }
        }
        Err(error) => {
            eprintln!("sandbox smoke: {error}");
            ExitCode::from(1)
        }
    }
}
