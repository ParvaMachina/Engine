//! The timeline panel: where the simulation can be put back to, and the seek that does it.
//!
//! A host in development mode can keep a [`Timeline`](parva_host::Timeline): keyframes of the
//! world every few ticks and the commands that ran. A seek puts the simulation at an earlier (or a
//! later, already lived) tick and replays to it; the host pauses and publishes the state it reached.
//!
//! Two things the panel makes plain, because both surprise:
//!
//! - **The timeline restarts.** Swapping content (hot reload) starts a new timeline at the swap,
//!   and so does a restart of the session (a save or a load), so ticks before it cannot be sought
//!   any more. The earliest keyframe tick shown here is where the timeline starts now.
//! - **A seek drops what waits.** Commands queued but not yet run are dropped by a seek back, and a
//!   new command after a seek back forks the history: the ticks ahead are no longer there to
//!   re-live.
//!
//! The panel reaches the host through a [`TimelineControl`]. The default, [`HostTimeline`], is the
//! client loop's [`HostHandle`](parva_app::HostHandle): it reads the timeline with a read-only look
//! at the running host and asks it to seek. The panel never waits for either: it asks, draws what
//! it knows, and takes the answer in a later frame, so a slow tick or a long seek does not stall
//! the window. The session must have been started with a timeline
//! ([`HostHandle::spawn_with_timeline`](parva_app::HostHandle::spawn_with_timeline)); without one the
//! panel says so. A game that owns its host some other way implements the trait itself.
//!
//! A seek is a **host operation**, not a command, and the panel says what it does before it is asked
//! for: it puts the simulation at that tick, drops the commands waiting for a boundary and pauses the
//! host.

use std::sync::mpsc::{Receiver, TryRecvError};

use parva_app::HostHandle;
use parva_host::{SeekError, SeekReport, TimelineStats};

use crate::panel::{Panel, PanelCx};

/// What the timeline holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineInfo {
    /// The totals: keyframes, the span they cover, the bytes they keep alive, the command count.
    pub stats: TimelineStats,
    /// The ticks that have a keyframe, ascending.
    pub keyframes: Vec<u64>,
}

/// The way to the timeline of a running host.
pub trait TimelineControl {
    /// Asks what the timeline holds and returns at once. The answer arrives on the channel, `None`
    /// when the host records no timeline; a channel that disconnects without an answer is a read
    /// that failed. This runs on the render thread, so it must not wait for the simulation.
    ///
    /// # Errors
    ///
    /// Why the request could not be made (the session is gone).
    fn request_info(&mut self, host: &HostHandle)
    -> Result<Receiver<Option<TimelineInfo>>, String>;

    /// Asks the host to seek to `tick`. Returns at once; [`take_result`](Self::take_result) says
    /// what came of it.
    ///
    /// # Errors
    ///
    /// Why the request could not be made (the session is gone).
    fn seek(&mut self, host: &HostHandle, tick: u64) -> Result<(), String>;

    /// What the last seek came to, once it finished.
    fn take_result(&mut self, host: &HostHandle) -> Option<Result<SeekReport, SeekError>>;
}

/// The [`TimelineControl`] over the session of a [`HostHandle`].
#[derive(Clone, Copy, Debug, Default)]
pub struct HostTimeline;

impl TimelineControl for HostTimeline {
    fn request_info(
        &mut self,
        host: &HostHandle,
    ) -> Result<Receiver<Option<TimelineInfo>>, String> {
        host.inspect_later(|host| {
            host.timeline().map(|timeline| TimelineInfo {
                stats: timeline.stats(),
                keyframes: timeline.keyframe_ticks().collect(),
            })
        })
        .map_err(|error| error.to_string())
    }

    fn seek(&mut self, host: &HostHandle, tick: u64) -> Result<(), String> {
        host.seek(tick).map_err(|error| error.to_string())
    }

    fn take_result(&mut self, host: &HostHandle) -> Option<Result<SeekReport, SeekError>> {
        host.view().take_seek_result()
    }
}

/// What a seek to some tick would do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekPlan {
    /// The simulation is already there.
    Here,
    /// Forward from where it is: the recorded commands are fed and the ticks run.
    Forward {
        /// Ticks that run.
        ticks: u64,
    },
    /// Back to a keyframe, then forward.
    Rewind {
        /// The keyframe the simulation is put at.
        keyframe: u64,
        /// Ticks that run from it.
        ticks: u64,
    },
}

/// Why a seek would be refused before it is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekRefusal {
    /// The tick is past anything the timeline has seen.
    AheadOfTimeline {
        /// The newest tick the timeline knows.
        head: u64,
    },
    /// No keyframe at or before the tick: the timeline starts later (it restarts when content is
    /// swapped) or the keyframes of that span were thinned away.
    NoKeyframe {
        /// The earliest keyframe.
        earliest: u64,
    },
}

impl std::fmt::Display for SeekRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SeekRefusal::AheadOfTimeline { head } => {
                write!(
                    f,
                    "that tick is ahead of the timeline, which reaches tick {head}"
                )
            }
            SeekRefusal::NoKeyframe { earliest } => write!(
                f,
                "no keyframe at or before that tick; the timeline starts at tick {earliest} \
                 (it restarts when content is swapped or the session restarts)"
            ),
        }
    }
}

/// What a seek from tick `now` to `target` would do, or why it would be refused. The host decides in
/// the end; this is the same arithmetic, for showing the developer before they ask.
///
/// # Errors
///
/// [`SeekRefusal`].
pub fn plan_seek(info: &TimelineInfo, now: u64, target: u64) -> Result<SeekPlan, SeekRefusal> {
    if target > info.stats.head {
        return Err(SeekRefusal::AheadOfTimeline {
            head: info.stats.head,
        });
    }
    if target == now {
        return Ok(SeekPlan::Here);
    }
    // The nearest keyframe at or before the target.
    let nearest = info
        .keyframes
        .iter()
        .copied()
        .take_while(|&tick| tick <= target)
        .last();
    // Forward from where the simulation is needs no keyframe, unless one lies closer to the target.
    if target > now {
        return match nearest {
            Some(keyframe) if keyframe > now => Ok(SeekPlan::Rewind {
                keyframe,
                ticks: target - keyframe,
            }),
            _ => Ok(SeekPlan::Forward {
                ticks: target - now,
            }),
        };
    }
    match nearest {
        Some(keyframe) => Ok(SeekPlan::Rewind {
            keyframe,
            ticks: target - keyframe,
        }),
        None => Err(SeekRefusal::NoKeyframe {
            earliest: info.stats.first_keyframe,
        }),
    }
}

/// The keyframe before `tick` (the one a step back lands on), or `None` from the first.
pub fn previous_keyframe(info: &TimelineInfo, tick: u64) -> Option<u64> {
    info.keyframes.iter().copied().rfind(|&at| at < tick)
}

/// The keyframe after `tick`, or `None` from the last.
pub fn next_keyframe(info: &TimelineInfo, tick: u64) -> Option<u64> {
    info.keyframes.iter().copied().find(|&at| at > tick)
}

/// A seek's report as one line.
pub fn report_line(report: &SeekReport) -> String {
    format!(
        "Seeked from tick {} to tick {}: {} the simulation was {}, {} tick(s) and {} command(s) \
         replayed in {:.1} ms. The simulation is paused.",
        report.from_tick,
        report.to_tick,
        if report.rewound { "rewound;" } else { "kept;" },
        if report.rewound {
            format!("put back at the keyframe of tick {}", report.replay_from)
        } else {
            "run on from where it was".to_owned()
        },
        report.replayed_ticks,
        report.replayed_commands,
        report.elapsed.as_secs_f64() * 1_000.0,
    )
}

/// Why a timeline started again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartCause {
    /// The content was swapped while the session ran.
    ContentSwap,
    /// The session was restarted around the simulation, or around a loaded one (a save, a load).
    Session,
}

/// What the panel knows about the host's timeline.
enum Known {
    /// No answer yet.
    Nothing,
    /// The host records none.
    NoTimeline,
    /// What it held at the last answer.
    Timeline(TimelineInfo),
}

/// The timeline tab.
pub struct TimelinePanel {
    control: Box<dyn TimelineControl>,
    known: Known,
    /// The request that has not been answered.
    pending: Option<Receiver<Option<TimelineInfo>>>,
    /// The session and publication the last request was made for.
    asked: Option<(u64, u64)>,
    /// The session the panel last saw.
    generation: Option<u64>,
    /// Why the last read failed, until one succeeds.
    read_error: Option<String>,
    /// The session and first keyframe of the last timeline seen.
    start: Option<(u64, u64)>,
    restarted: Option<(u64, RestartCause)>,
    target: Option<u64>,
    waiting: bool,
    last: Option<Result<SeekReport, String>>,
}

impl TimelinePanel {
    /// A panel over `control`.
    pub fn new(control: Box<dyn TimelineControl>) -> TimelinePanel {
        TimelinePanel {
            control,
            known: Known::Nothing,
            pending: None,
            asked: None,
            generation: None,
            read_error: None,
            start: None,
            restarted: None,
            target: None,
            waiting: false,
            last: None,
        }
    }

    /// What the timeline held at the last answer; `None` before the first and on a host that records
    /// none.
    pub fn info(&self) -> Option<&TimelineInfo> {
        match &self.known {
            Known::Timeline(info) => Some(info),
            Known::Nothing | Known::NoTimeline => None,
        }
    }

    /// Why the last read of the timeline failed, until one succeeds.
    pub fn read_error(&self) -> Option<&str> {
        self.read_error.as_deref()
    }

    /// The tick the timeline last started again at, once the panel has seen it move; `None` while it
    /// has only ever started at one place.
    pub fn restarted_at(&self) -> Option<u64> {
        self.restarted.map(|(at, _)| at)
    }

    /// Why it started again there.
    pub fn restart_cause(&self) -> Option<RestartCause> {
        self.restarted.map(|(_, cause)| cause)
    }

    /// Asks the control to seek to `tick`: what the Seek button does. The outcome shows in the panel
    /// once the host has finished (or at once, when the request cannot be made).
    pub fn seek_to(&mut self, host: &HostHandle, tick: u64) {
        match self.control.seek(host, tick) {
            Ok(()) => {
                self.waiting = true;
                self.last = None;
            }
            Err(why) => {
                self.waiting = false;
                self.last = Some(Err(why));
            }
        }
    }

    /// Takes what has arrived and asks again when there is something new to learn. Never waits.
    fn refresh(&mut self, cx: &PanelCx<'_>) {
        if self.generation.is_some_and(|seen| seen != cx.generation) {
            // A new session: what was asked of the old one, and waited for from it, is gone.
            self.known = Known::Nothing;
            self.pending = None;
            self.asked = None;
            self.read_error = None;
            self.target = None;
            self.waiting = false;
            self.last = None;
        }
        self.generation = Some(cx.generation);
        if let Some(result) = self.control.take_result(cx.host) {
            self.waiting = false;
            self.last = Some(result.map_err(|error| error.to_string()));
            self.asked = None;
        }
        if let Some(answer) = &self.pending {
            match answer.try_recv() {
                Ok(info) => {
                    self.pending = None;
                    self.read_error = None;
                    self.learn(cx.generation, info);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.failed("the host did not answer".to_owned());
                }
            }
        }
        // Keyframes change only when a tick runs or a seek lands: ask once per publication, one
        // request at a time, and not while a seek is under way.
        let key = (cx.generation, cx.published.sequence);
        if self.pending.is_none() && !self.waiting && self.asked != Some(key) {
            self.asked = Some(key);
            match self.control.request_info(cx.host) {
                Ok(answer) => self.pending = Some(answer),
                Err(why) => self.failed(why),
            }
        }
    }

    fn failed(&mut self, why: String) {
        tracing::warn!(%why, "reading the timeline failed");
        self.read_error = Some(why);
    }

    fn learn(&mut self, generation: u64, info: Option<TimelineInfo>) {
        let Some(info) = info else {
            self.known = Known::NoTimeline;
            return;
        };
        // The first keyframe never moves while a timeline runs: when it does, in either direction,
        // or when the session changed, this is another timeline.
        let first = info.stats.first_keyframe;
        match self.start {
            Some((before, _)) if before != generation => {
                self.restarted = Some((first, RestartCause::Session));
            }
            Some((_, before)) if before != first => {
                self.restarted = Some((first, RestartCause::ContentSwap));
            }
            _ => {}
        }
        self.start = Some((generation, first));
        self.known = Known::Timeline(info);
    }
}

/// Draws the span of the timeline: the keyframes as ticks, the simulation's tick and the target.
fn draw_strip(ui: &mut egui::Ui, info: &TimelineInfo, now: u64, target: u64) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width().max(60.0), 26.0),
        egui::Sense::hover(),
    );
    let first = info.stats.first_keyframe;
    let head = info.stats.head.max(first + 1);
    let span = (head - first) as f32;
    let x_of = |tick: u64| {
        let t = (tick.clamp(first, head) - first) as f32 / span;
        rect.left() + t * rect.width()
    };
    let visuals = ui.visuals();
    let painter = ui.painter_at(rect);
    let mid = rect.center().y;
    painter.line_segment(
        [egui::pos2(rect.left(), mid), egui::pos2(rect.right(), mid)],
        egui::Stroke::new(1.0, visuals.weak_text_color()),
    );
    // At most one mark per two pixels: a long timeline has more keyframes than the strip has width.
    let step = (info.keyframes.len() as f32 / (rect.width() / 2.0).max(1.0)).ceil() as usize;
    for tick in info.keyframes.iter().step_by(step.max(1)) {
        let x = x_of(*tick);
        painter.line_segment(
            [egui::pos2(x, mid - 4.0), egui::pos2(x, mid + 4.0)],
            egui::Stroke::new(1.0, visuals.text_color()),
        );
    }
    let x = x_of(target);
    painter.line_segment(
        [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
        egui::Stroke::new(2.0, visuals.selection.bg_fill),
    );
    painter.circle_filled(egui::pos2(x_of(now), mid), 5.0, visuals.warn_fg_color);
}

impl Panel for TimelinePanel {
    fn title(&self) -> &str {
        "Timeline"
    }

    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        self.refresh(cx);
        let now = cx.published.tick;
        if let Some(why) = &self.read_error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Reading the timeline failed: {why}"),
            );
            if ui.button("Read again").clicked() {
                self.asked = None;
            }
        }
        let info = match &self.known {
            Known::Timeline(info) => info.clone(),
            Known::Nothing => {
                if self.read_error.is_none() {
                    ui.weak("Reading the timeline...");
                }
                return;
            }
            Known::NoTimeline => {
                ui.label(
                    "This session records no timeline. Start it with a timeline \
                     (`HostHandle::spawn_with_timeline`, development mode only).",
                );
                if let Some(Err(why)) = &self.last {
                    ui.colored_label(ui.visuals().error_fg_color, why.clone());
                }
                return;
            }
        };
        let stats = info.stats;
        let (first, head) = (stats.first_keyframe, stats.head);

        ui.label(format!(
            "tick {now} | timeline {first}..{head} | {} keyframe(s), {} thinned | {} external command(s) kept | {} of {} bytes held{}",
            stats.keyframes,
            stats.thinned,
            stats.commands,
            stats.held_bytes,
            stats.budget_bytes,
            if stats.over_budget {
                " | OVER BUDGET: only the first and the newest keyframe are kept"
            } else {
                ""
            },
        ));
        if now < head {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "Rewound: ticks {now}..{head} are recorded. Running on re-lives them; a new \
                     command forks the history and drops them."
                ),
            );
        }
        if let Some((at, cause)) = self.restarted {
            let why = match cause {
                RestartCause::ContentSwap => "content was swapped",
                RestartCause::Session => "the session was restarted: a save or a load",
            };
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "The timeline was restarted at tick {at} ({why}): ticks before it cannot be \
                     sought any more."
                ),
            );
        }
        ui.weak(format!(
            "The timeline starts at tick {first} (the start of the session, or the last content \
             swap, save or load: each restarts it). A seek is a host operation, not a command: it \
             drops the commands that wait for a tick boundary and pauses the simulation."
        ));

        // The target starts where the simulation is.
        let mut target = self.target.unwrap_or(now).clamp(first, head);
        draw_strip(ui, &info, now, target);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    previous_keyframe(&info, target).is_some(),
                    egui::Button::new("< keyframe"),
                )
                .clicked()
                && let Some(tick) = previous_keyframe(&info, target)
            {
                target = tick;
            }
            ui.spacing_mut().slider_width = (ui.available_width() - 330.0).max(80.0);
            ui.add(
                egui::Slider::new(&mut target, first..=head)
                    .text("tick")
                    .clamping(egui::SliderClamping::Always),
            );
            if ui
                .add_enabled(
                    next_keyframe(&info, target).is_some(),
                    egui::Button::new("keyframe >"),
                )
                .clicked()
                && let Some(tick) = next_keyframe(&info, target)
            {
                target = tick;
            }
            if ui.button("Now").clicked() {
                target = now.clamp(first, head);
            }
        });
        self.target = Some(target);

        let plan = plan_seek(&info, now, target);
        let can = plan.is_ok() && !matches!(plan, Ok(SeekPlan::Here)) && !self.waiting;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(can, egui::Button::new("Seek (pauses)"))
                .on_hover_text(
                    "Drops the commands waiting for a boundary and pauses the simulation.",
                )
                .clicked()
            {
                self.seek_to(cx.host, target);
            }
            match &plan {
                Ok(SeekPlan::Here) => {
                    ui.weak("The simulation is at this tick.");
                }
                Ok(SeekPlan::Forward { ticks }) => {
                    ui.label(format!("Runs {ticks} tick(s) forward from tick {now}."));
                }
                Ok(SeekPlan::Rewind { keyframe, ticks }) => {
                    ui.label(format!(
                        "Puts the simulation back at the keyframe of tick {keyframe} and replays {ticks} tick(s)."
                    ));
                }
                Err(refusal) => {
                    ui.colored_label(ui.visuals().error_fg_color, refusal.to_string());
                }
            }
        });
        if self.waiting {
            ui.weak("Seeking...");
        }
        match &self.last {
            Some(Ok(report)) => {
                ui.label(report_line(report));
            }
            Some(Err(why)) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("The seek failed: {why}"),
                );
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(keyframes: &[u64], head: u64) -> TimelineInfo {
        TimelineInfo {
            stats: TimelineStats {
                keyframes: keyframes.len(),
                first_keyframe: keyframes.first().copied().unwrap_or(0),
                last_keyframe: keyframes.last().copied().unwrap_or(0),
                held_bytes: 0,
                budget_bytes: 1,
                over_budget: false,
                thinned: 0,
                head,
                commands: 0,
            },
            keyframes: keyframes.to_vec(),
        }
    }

    #[test]
    fn going_back_lands_on_the_nearest_keyframe_before() {
        let info = info(&[10, 40, 70], 90);
        assert_eq!(
            plan_seek(&info, 90, 55),
            Ok(SeekPlan::Rewind {
                keyframe: 40,
                ticks: 15
            })
        );
        assert_eq!(
            plan_seek(&info, 90, 40),
            Ok(SeekPlan::Rewind {
                keyframe: 40,
                ticks: 0
            })
        );
    }

    #[test]
    fn going_forward_needs_no_keyframe_unless_one_is_closer() {
        let info = info(&[10, 40, 70], 90);
        assert_eq!(
            plan_seek(&info, 45, 60),
            Ok(SeekPlan::Forward { ticks: 15 })
        );
        // A keyframe at 70 lies between the simulation (45) and the target (80): start there.
        assert_eq!(
            plan_seek(&info, 45, 80),
            Ok(SeekPlan::Rewind {
                keyframe: 70,
                ticks: 10
            })
        );
        assert_eq!(plan_seek(&info, 45, 45), Ok(SeekPlan::Here));
    }

    #[test]
    fn a_seek_the_host_would_refuse_is_refused_here() {
        let info = info(&[10, 40, 70], 90);
        assert_eq!(
            plan_seek(&info, 90, 91),
            Err(SeekRefusal::AheadOfTimeline { head: 90 })
        );
        // Before the first keyframe: the timeline restarted (a content swap) or was thinned.
        assert_eq!(
            plan_seek(&info, 90, 5),
            Err(SeekRefusal::NoKeyframe { earliest: 10 })
        );
        let text = SeekRefusal::NoKeyframe { earliest: 10 }.to_string();
        assert!(
            text.contains("tick 10") && text.contains("content is swapped"),
            "{text}"
        );
    }

    #[test]
    fn keyframes_step_both_ways() {
        let info = info(&[10, 40, 70], 90);
        assert_eq!(previous_keyframe(&info, 70), Some(40));
        assert_eq!(previous_keyframe(&info, 10), None);
        assert_eq!(next_keyframe(&info, 40), Some(70));
        assert_eq!(next_keyframe(&info, 70), None);
    }

    #[test]
    fn a_report_reads_as_a_sentence() {
        let line = report_line(&SeekReport {
            from_tick: 90,
            to_tick: 55,
            replay_from: 40,
            rewound: true,
            replayed_ticks: 15,
            replayed_commands: 2,
            elapsed: std::time::Duration::from_millis(12),
        });
        assert!(line.contains("from tick 90 to tick 55"), "{line}");
        assert!(line.contains("keyframe of tick 40"), "{line}");
        assert!(line.contains("15 tick(s) and 2 command(s)"), "{line}");
    }
}
