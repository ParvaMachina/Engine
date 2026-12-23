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
//! 4. save, change the tax, load: the HUD shows the hash of the save again;
//! 5. show the debug map mode and the next of its columns, and the panels in Turkish;
//! 6. swap the content: a layer of the run makes a harvest failure certain, so the event chain
//!    starts, and the running game takes it without a restart;
//! 7. run until the peasants' demands wait for the player: the event window shows them, a click
//!    on an option answers, and the notifications tell what happened;
//! 8. load the save made before the swap: the player is told the content changed.
//!
//! After the last frame the picture is checked: the map filled the target with more than the
//! background colour, the UI drew its panels, and the developer tools (when attached) drew meshes
//! and decoded every row of the province table.
//!
//! The run needs a GPU adapter (lavapipe in the container). Without one it reports that it could
//! not run, which the callers turn into a skip or, with `PARVA_REQUIRE_GPU=1`, a failure.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parva_app::{App, AppError, FrameCx, OffscreenOptions};
use parva_det::Fx;
use parva_gfx::capture::{Image, write_png};
use parva_gfx::{GfxError, Rect};
use parva_host::Mode;
use parva_l10n::Arg;
use parva_map_render::MapTheme;
use parva_platform::{InputEvent, Modifiers, PointerButton};

use super::commands::{Attempt, CommandPort, TAX_STEP};
use super::map_modes::ModeKind;
use super::panels::{find_text, texts_under};
use super::save::LoadOutcome;
use super::strings::{EventText, LOCALES, event_text, percent, text};
use super::{
    ClientMode, ClientOptions, SandboxClient, Script, app_config, content_layers, developer_tools,
    explain, new_game, new_panels, text_layers,
};
use crate::sim::tables::CountryTable;

/// Frames a wait gives the simulation thread before the check counts as failed.
const WAIT_FRAMES: u64 = 240;
/// Frames of a smoke run when `--frames` is not given.
pub const DEFAULT_FRAMES: u64 = 240;
/// Days the event chain may take to reach the player before the check fails.
const CHAIN_DAYS: u64 = 120;
/// Days the script runs at a time while it waits for the chain.
const CHAIN_STEP: u32 = 5;

/// The layer of the run before the swap: a namespace and nothing else.
const LAYER_MANIFEST: &str = "{ \"namespace\": \"smoke\" }\n";
const LAYER_EMPTY: &str = "{ \"definitions\": [] }\n";
/// The content swapped in: a harvest failure that certainly happens, and whose riots lead to
/// the peasants' demands the next day.
const LAYER_CHAIN: &str = r#"{ "definitions": [
  { "op": "patch", "kind": "event", "id": "harvest_failure",
    "patch": { "chance": "1", "trigger": "actor.treasury > -1000000",
      "immediate": [ { "op": "trigger_event", "id": "bread_riots", "delay_days": 1 } ] } },
  { "op": "patch", "kind": "event", "id": "bread_riots",
    "patch": { "immediate": [ { "op": "trigger_event", "id": "peasant_demands", "delay_days": 1 } ] } }
] }
"#;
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
    Debug { at: u64 },
    NextColumn { at: u64 },
    Switched { at: u64 },
    SwitchedBack { at: u64 },
    Swapping { at: u64 },
    Chain { at: u64, start: u64, target: u64 },
    Asked { at: u64 },
    Answered { at: u64, tick: u64 },
    Resolved { at: u64 },
    OldLoaded { at: u64 },
    Done,
}

/// Words of each language of [`LOCALES`] that the panels show: the tax rate's label and the
/// political map mode. Written out, so that a panel left in the other language does not pass.
/// Every other expected text is asked of the messages, so that the script runs in any language.
const LANGUAGE_WORDS: [[&str; 2]; LOCALES.len()] =
    [["Tax rate", "Political"], ["Vergi oranı", "Siyasi"]];

/// The script of the smoke run.
pub struct SmokeScript {
    phase: Phase,
    checks: Vec<Check>,
    rate_before: Fx,
    saved_hash: u64,
    layer: PathBuf,
    /// The messages of the last load of the save: that it loaded, and that the content changed.
    old_load: Option<(String, String)>,
}

impl SmokeScript {
    /// A script at its first step. `layer` is a content layer of the run that the script may
    /// write to (the content it swaps in).
    pub fn new(layer: PathBuf) -> SmokeScript {
        SmokeScript {
            layer,
            phase: Phase::Warmup,
            checks: Vec::new(),
            rate_before: Fx::ZERO,
            saved_hash: 0,
            old_load: None,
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
                let panel = texts_under(cx.ui, "province");
                let owner = client
                    .panels()
                    .details()
                    .and_then(|details| details.owner.as_ref())
                    .map_or_else(String::new, |owner| owner.name.clone());
                self.check(
                    "the province panel shows the selected province and its owner",
                    !owner.is_empty()
                        && panel.contains(
                            &client
                                .panels()
                                .l10n()
                                .format("province-owner", &[("name", Arg::Text(owner.clone()))]),
                        )
                        && panel.contains(&tax_rate_line(client, self.rate_before)),
                    first_lines(&panel, 4),
                );
                let attempt = client.issue_tax(cx, true);
                let queued = matches!(attempt, Attempt::Queued(_));
                self.check(
                    "the tax command is accepted for the country played",
                    queued,
                    attempt.status().render(
                        client.panels().l10n(),
                        client.db(),
                        &published.snapshot,
                    ),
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
                            percent(client.panels().l10n(), self.rate_before),
                            percent(client.panels().l10n(), rate)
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
                let panel = texts_under(cx.ui, "province");
                let wanted = tax_rate_line(client, expected);
                self.check(
                    "the panel shows the new tax rate",
                    panel.contains(&wanted),
                    format!("looking for `{wanted}`"),
                );
                self.explain_checks(client, cx, &published.snapshot);
                if let Some(node) = cx.ui.node_by_id("efficiency") {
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
                    depth >= 1 && title == text(client.panels().l10n(), "tooltip-tax-title"),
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
                let hud = texts_under(cx.ui, "hud");
                self.check(
                    "the HUD shows the hash of the saved state",
                    hud.contains(&format!("{hash:#018x}")),
                    format!("saved {hash:#018x}, HUD `{}`", first_lines(&hud, 4)),
                );
                // Change the world so a load has something to undo.
                let attempt = client.issue_tax(cx, true);
                let queued = matches!(attempt, Attempt::Queued(_));
                let _ = cx.host.step(1);
                self.check(
                    "an order after the save is accepted",
                    queued,
                    attempt.status().render(
                        client.panels().l10n(),
                        client.db(),
                        &published.snapshot,
                    ),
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
                        Ok(outcome) => self.check(
                            "the saved game loads",
                            outcome.report.hash == hash && outcome.changes.is_none(),
                            format!(
                                "loaded tick {} hash {:#018x}",
                                outcome.report.tick, outcome.report.hash
                            ),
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
                let hud = texts_under(cx.ui, "hud");
                self.check(
                    "after loading, the HUD shows the saved hash again",
                    hud.contains(&format!("{hash:#018x}")),
                    format!("saved {hash:#018x}, HUD `{}`", first_lines(&hud, 4)),
                );
                client.set_mode(cx, ModeKind::Debug);
                self.phase = Phase::Debug { at: frame };
            }
            Phase::Debug { at } => {
                if frame < at + 2 {
                    return;
                }
                self.column_check(client, cx, "column-development");
                client.set_mode(cx, ModeKind::Debug);
                self.phase = Phase::NextColumn { at: frame };
            }
            Phase::NextColumn { at } => {
                if frame < at + 2 {
                    return;
                }
                self.column_check(client, cx, "column-owner");
                client.set_mode(cx, ModeKind::Political);
                client.switch_language();
                self.phase = Phase::Switched { at: frame };
            }
            Phase::Switched { at } => {
                if frame < at + 3 {
                    return;
                }
                let panel = texts_under(cx.ui, "province");
                let hud = texts_under(cx.ui, "hud");
                let [tax, political] = LANGUAGE_WORDS[client.panels().locale()];
                self.check(
                    "the panels are in the other language after the language switch",
                    panel.contains(tax) && hud.contains(political),
                    first_lines(&panel, 4),
                );
                client.switch_language();
                self.phase = Phase::SwitchedBack { at: frame };
            }
            Phase::SwitchedBack { at } => {
                if frame < at + 3 {
                    return;
                }
                let panel = texts_under(cx.ui, "province");
                let [tax, _] = LANGUAGE_WORDS[client.panels().locale()];
                self.check(
                    "the panels are back in the first language after switching again",
                    panel.contains(tax),
                    first_lines(&panel, 4),
                );
                match std::fs::write(self.layer.join("chain.jsonc"), LAYER_CHAIN) {
                    Ok(()) => self.phase = Phase::Swapping { at: frame },
                    Err(error) => {
                        self.check("the content layer is written", false, error.to_string());
                        self.phase = Phase::Done;
                    }
                }
            }
            Phase::Swapping { at } => {
                let wanted = text(client.panels().l10n(), "notice-swap");
                let notices = client.panels().notifications();
                let swapped = notices.iter().any(|notice| notice.contains(&wanted));
                if swapped || frame > at + WAIT_FRAMES {
                    self.check(
                        "the running game takes the changed content",
                        swapped,
                        notices.last().cloned().unwrap_or_default(),
                    );
                    if !swapped {
                        self.phase = Phase::Done;
                        return;
                    }
                    self.phase = Phase::Chain {
                        at: frame,
                        start: published.tick,
                        target: published.tick,
                    };
                }
            }
            Phase::Chain { at, start, target } => {
                if !client.panels().pending_events().is_empty() {
                    self.phase = Phase::Asked { at: frame };
                } else if published.tick >= start + CHAIN_DAYS || frame > at + WAIT_FRAMES {
                    self.check(
                        "the event chain reaches the player",
                        false,
                        format!("no choice after {} days", published.tick - start),
                    );
                    self.phase = Phase::Done;
                } else if published.tick >= target && cx.host.step(u64::from(CHAIN_STEP)).is_ok() {
                    self.phase = Phase::Chain {
                        at: frame,
                        start,
                        target: published.tick + u64::from(CHAIN_STEP),
                    };
                }
            }
            Phase::Asked { at } => {
                if frame < at + 3 {
                    return;
                }
                let l10n = client.panels().l10n();
                let title = event_text(l10n, client.db(), "peasant_demands", EventText::Title, &[]);
                let concede = event_text(
                    l10n,
                    client.db(),
                    "peasant_demands",
                    EventText::Option("concede"),
                    &[],
                );
                let window = texts_under(cx.ui, "event_window");
                self.check(
                    "the event window shows the peasants' demands and their options",
                    window.contains(&title) && window.contains(&concede),
                    first_lines(&window, 3),
                );
                let needs = client.panels().notifications();
                self.check(
                    "a notification says the event waits for an answer",
                    needs.iter().any(|notice| notice.contains(&title)),
                    needs.last().cloned().unwrap_or_default(),
                );
                match find_text(cx.ui, "event_window", &concede) {
                    Some(node) => {
                        let rect = cx.ui.rect(node);
                        click(cx, rect);
                        self.phase = Phase::Answered {
                            at: frame,
                            tick: published.tick,
                        };
                    }
                    None => {
                        self.check("an option can be clicked", false, "no option in the window");
                        self.phase = Phase::Done;
                    }
                }
            }
            Phase::Answered { at, tick } => {
                if frame < at + 3 {
                    return;
                }
                let window = texts_under(cx.ui, "event_window");
                let sent = text(client.panels().l10n(), "event-answered");
                self.check(
                    "a click on an option sends the choice",
                    window.contains(&sent),
                    first_lines(&window, 4),
                );
                let stepped = cx.host.step(1).is_ok();
                self.check(
                    "the host takes the step that applies the choice",
                    stepped,
                    format!("step(1) from day {tick}"),
                );
                self.phase = Phase::Resolved { at: frame };
            }
            Phase::Resolved { at } => {
                let l10n = client.panels().l10n();
                let title = event_text(l10n, client.db(), "peasant_demands", EventText::Title, &[]);
                let concede = event_text(
                    l10n,
                    client.db(),
                    "peasant_demands",
                    EventText::Option("concede"),
                    &[],
                );
                let wanted = format!("{title} - {concede}");
                let notices = client.panels().notifications();
                let told = notices.iter().any(|notice| notice.contains(&wanted));
                let closed = client.panels().pending_events().is_empty();
                if (told && closed) || frame > at + WAIT_FRAMES {
                    self.check(
                        "the choice applies and a notification tells the outcome",
                        told && closed,
                        notices.last().cloned().unwrap_or_default(),
                    );
                    match client.load(cx) {
                        Ok(outcome) => {
                            self.old_load = load_messages(client, &outcome);
                            self.check(
                                "a save made before the content swap loads and says the content \
                                 changed",
                                outcome.report.hash != 0 && outcome.changes.is_some(),
                                format!("loaded tick {}", outcome.report.tick),
                            );
                        }
                        Err(why) => self.check(
                            "a save made before the content swap loads and says the content changed",
                            false,
                            why,
                        ),
                    }
                    self.phase = Phase::OldLoaded { at: frame };
                }
            }
            Phase::OldLoaded { at } => {
                if frame < at + 3 {
                    return;
                }
                let shown = texts_under(cx.ui, "notifications");
                let (load, warning) = self.old_load.clone().unwrap_or_default();
                self.check(
                    "the player is shown that the save was made with other content",
                    !warning.is_empty() && shown.contains(&warning),
                    first_lines(&shown, 6),
                );
                let notices = client.panels().notifications();
                let newest = |wanted: &str| notices.iter().rposition(|n| n == wanted);
                self.check(
                    "the warning about the other content is newer than the load it belongs to",
                    matches!(
                        (newest(&load), newest(&warning)),
                        (Some(load), Some(warning)) if load < warning
                    ),
                    notices.join(" | "),
                );
                self.phase = Phase::Done;
            }
            Phase::Done => {}
        }
    }
}

/// The line of the province panel that shows the tax rate `rate`, in the language in use.
fn tax_rate_line(client: &SandboxClient, rate: Fx) -> String {
    let percent = Arg::Fx(rate.saturating_mul_int(100));
    client
        .panels()
        .l10n()
        .format("tax-rate", &[("rate", percent)])
}

/// The notifications a load of other content comes with, in the language in use: that the game
/// loaded, and that its content changed. `None` when the content did not change.
fn load_messages(client: &SandboxClient, outcome: &LoadOutcome) -> Option<(String, String)> {
    let changes = outcome.changes.as_ref()?;
    let l10n = client.panels().l10n();
    let count = i64::try_from(changes.changes).unwrap_or(i64::MAX);
    Some((
        l10n.format("notice-loaded", &client.file_args(&outcome.report)),
        l10n.format("notice-content-changed", &[("count", Arg::Int(count))]),
    ))
}

fn point_at(cx: &mut FrameCx<'_>, rect: Rect) {
    let _ = cx.ui.handle(&InputEvent::PointerMoved {
        x: rect.x + rect.w / 2.0,
        y: rect.y + rect.h / 2.0,
    });
}

fn click(cx: &mut FrameCx<'_>, rect: Rect) {
    point_at(cx, rect);
    for pressed in [true, false] {
        let _ = cx.ui.handle(&InputEvent::PointerButton {
            button: PointerButton::Left,
            pressed,
            x: rect.x + rect.w / 2.0,
            y: rect.y + rect.h / 2.0,
            modifiers: Modifiers::default(),
        });
    }
}

fn first_lines(text: &str, count: usize) -> String {
    text.lines().take(count).collect::<Vec<_>>().join(" / ")
}

impl SmokeScript {
    fn column_check(&mut self, client: &SandboxClient, cx: &FrameCx<'_>, column: &str) {
        let l10n = client.panels().l10n();
        let wanted = l10n.format("mode-debug", &[("column", Arg::Text(text(l10n, column)))]);
        let hud = texts_under(cx.ui, "hud");
        self.check(
            "the debug map mode shows a column of the province table",
            hud.contains(&wanted),
            format!("looking for `{wanted}`"),
        );
    }

    fn explain_checks(
        &mut self,
        client: &mut SandboxClient,
        cx: &mut FrameCx<'_>,
        snapshot: &parva_sim::Snapshot,
    ) {
        let Some(player) = client.player else {
            return;
        };
        let l10n = client.panels().l10n();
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
        match explain::tax_efficiency_tooltip(l10n, snapshot, &client.db, player) {
            Some((breakdown, tooltip)) => {
                let stages = explain::stage_lines(l10n, &breakdown).len();
                self.check(
                    "the explanation itemises every tax modifier and its stacking stages",
                    breakdown.items.len() == modifiers
                        && tooltip.lines.len() == modifiers + stages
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
                    format!("total {}", percent(l10n, breakdown.total)),
                );
                self.check(
                    "a source with a condition opens a second level",
                    tooltip.depth() >= 2,
                    format!("depth {}", tooltip.depth()),
                );
            }
            None => self.check("the explanation is available", false, "no breakdown"),
        }
        let carried = cx
            .ui
            .node_by_id("efficiency")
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
                self.check("the game saves", false, why.to_string());
                self.phase = Phase::Done;
            }
        }
    }
}

/// Files of one smoke run that are removed when it ends.
struct Scratch {
    /// The content layer the script writes to.
    layer: PathBuf,
    /// The save file, when the command line named none.
    save: Option<PathBuf>,
}

impl Scratch {
    fn new(options: &ClientOptions) -> Result<(Scratch, PathBuf), SmokeError> {
        static RUNS: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "sandbox-smoke-{}-{}",
            std::process::id(),
            RUNS.fetch_add(1, Ordering::Relaxed)
        );
        let layer = std::env::temp_dir().join(&name);
        let write = |file: &str, content: &str| std::fs::write(layer.join(file), content);
        std::fs::create_dir_all(&layer)
            .and_then(|()| write("layer.jsonc", LAYER_MANIFEST))
            .and_then(|()| write("chain.jsonc", LAYER_EMPTY))
            .map_err(|error| SmokeError::Setup(format!("{}: {error}", layer.display())))?;
        let save = options
            .save_path
            .is_none()
            .then(|| std::env::temp_dir().join(format!("{name}.prvs")));
        let path = options
            .save_path
            .clone()
            .or_else(|| save.clone())
            .unwrap_or_default();
        Ok((Scratch { layer, save }, path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.layer);
        if let Some(save) = &self.save {
            let _ = std::fs::remove_file(save);
        }
    }
}

/// Writes a frame as a PNG.
///
/// # Errors
///
/// The reason in words.
pub fn save_frame(path: &Path, size: (u32, u32), pixels: &[u8]) -> Result<(), String> {
    let image = Image::new(size.0, size.1, pixels.to_vec()).map_err(|error| error.to_string())?;
    write_png(&image, path).map_err(|error| error.to_string())
}

/// Runs the smoke script and checks the picture.
///
/// # Errors
///
/// [`SmokeError::NoAdapter`] when there is no GPU, the others when the game or the loop fails.
pub fn run(options: &ClientOptions) -> Result<SmokeReport, SmokeError> {
    let (scratch, save_path) = Scratch::new(options)?;
    let mut content: Vec<PathBuf> = content_layers(&options.content)
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    content.push(scratch.layer.clone());
    let options = &ClientOptions {
        content,
        ..options.clone()
    };
    let game = new_game(options).map_err(SmokeError::Setup)?;
    let panels = new_panels(options).map_err(SmokeError::Setup)?;
    let tags = game.country_tags();
    let port = CommandPort::new();
    let mut client = SandboxClient::new(
        Arc::clone(&game.db),
        Arc::clone(&port),
        save_path,
        panels,
        Some(Script::Smoke(Box::new(SmokeScript::new(
            scratch.layer.clone(),
        )))),
    );
    // The script drives the watcher itself (a release build reloads nothing on its own).
    client
        .watch(Mode::Dev, &options.content, None)
        .map_err(SmokeError::Setup)?;
    let mut tools = None;
    let mut inspector_note = None;
    if options.devtools {
        match developer_tools(Arc::clone(&port), &game.db, text_layers(options), &tags) {
            Ok((overlay, stats, strings)) => {
                client.share_strings(strings);
                tools = Some((overlay, stats));
            }
            Err(why) => inspector_note = Some(why),
        }
    }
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
    if let Some((overlay, stats)) = tools {
        app = app.with_overlay(overlay);
        inspector = Some(stats);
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
            && let Err(error) = save_frame(&path, outcome.size, pixels)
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
