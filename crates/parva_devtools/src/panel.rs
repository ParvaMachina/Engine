//! The panels of the developer window, and the failure boundary around each of them.
//!
//! A [`Panel`] draws one tab of the window. The window runs every panel inside [`guarded`]: a panel
//! that panics is closed (its tab says so and shows the message), and the other tabs, the
//! window and the frame loop go on. The [`Inspector`](crate::Inspector) as a whole is a second
//! boundary: the client loop switches an overlay off when its `prepare` panics or fails.
//!
//! Panels read; they do not write the world. What a panel wants done to the simulation or the host
//! it asks for as an [`Action`], and the window carries it out after the frame.

use std::panic::{AssertUnwindSafe, catch_unwind};

use parva_app::{FrameProfile, HostHandle};
use parva_host::{HostView, MetricsSnapshot, Published};

use crate::capture::{CaptureRequest, SimCapture};
use crate::names::NameSource;

/// A cell the user picked in the table inspector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellRef {
    /// Table name.
    pub table: String,
    /// Row slot.
    pub row: u32,
    /// Column name.
    pub column: String,
}

/// Something a panel asks the window to do after the frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Copy the simulation's logs out ([`capture_sim`](crate::capture_sim)), read-only.
    Capture(CaptureRequest),
}

/// What the panels share between frames.
#[derive(Debug, Default)]
pub struct Shared {
    /// The cell picked in the table inspector.
    pub selected: Option<CellRef>,
    /// The table the table inspector shows.
    pub table: Option<String>,
    /// Whether the capture is taken again about once a second while the window is open.
    pub auto_capture: bool,
    /// What the panels asked for during this frame.
    pub actions: Vec<Action>,
}

/// What a panel sees while it draws.
pub struct PanelCx<'a> {
    /// The newest published state.
    pub published: &'a Published,
    /// The handle on the running session: submit commands, read status.
    pub view: &'a HostView,
    /// The session's owner: read-only looks at the host ([`HostHandle::inspect`]), the timeline and
    /// the seek.
    pub host: &'a HostHandle,
    /// How many times the session was restarted; a view of the world taken at another value is stale.
    pub generation: u64,
    /// The metrics of the last host frame.
    pub metrics: &'a MetricsSnapshot,
    /// Recent client frame times.
    pub profile: &'a FrameProfile,
    /// What the game calls its content.
    pub names: &'a dyn NameSource,
    /// The last capture of the simulation's logs, or why it failed. `None` before the first.
    pub capture: Option<&'a Result<SimCapture, String>>,
    /// What the panels share.
    pub shared: &'a mut Shared,
}

/// One tab of the developer window.
pub trait Panel {
    /// The tab's title.
    fn title(&self) -> &str;

    /// Draws the panel. May panic: the window closes the panel and goes on.
    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>);
}

/// A panel in the window and what became of it: the failure boundary around one tab.
pub struct PanelSlot {
    panel: Box<dyn Panel>,
    failure: Option<String>,
}

impl PanelSlot {
    /// A slot around `panel`, open.
    pub fn new(panel: Box<dyn Panel>) -> PanelSlot {
        PanelSlot {
            panel,
            failure: None,
        }
    }

    /// The panel's title.
    pub fn title(&self) -> &str {
        self.panel.title()
    }

    /// Why the panel was closed, if it was.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Draws the panel, or says why it is closed. A panic closes the panel for good.
    pub fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        if let Some(failure) = &self.failure {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("The `{}` panel panicked and is closed.", self.panel.title()),
            );
            ui.label(failure.clone());
            ui.weak("The other tabs and the game are not affected.");
            return;
        }
        let panel = &mut self.panel;
        // The panel draws into a child `Ui`: when it panics the child is dropped and egui goes on
        // with the parent as it was.
        let drawn = guarded(|| {
            ui.scope(|ui| panel.show(ui, cx));
        });
        if let Err(message) = drawn {
            tracing::error!(panel = self.panel.title(), %message, "a developer panel panicked and is closed");
            self.failure = Some(message);
        }
    }
}

/// The height of a row in the panels' lists.
pub const ROW_HEIGHT: f32 = 20.0;

/// Splits the width left in `ui` between columns by `weights`, so a list fills the window and the
/// window does not grow with its content.
pub fn column_widths(ui: &egui::Ui, weights: &[f32]) -> Vec<f32> {
    let spacing = ui.spacing().item_spacing.x * weights.len() as f32;
    let total = (ui.available_width() - spacing).max(weights.len() as f32 * 24.0);
    let sum: f32 = weights.iter().sum::<f32>().max(f32::EPSILON);
    weights.iter().map(|weight| total * weight / sum).collect()
}

/// One row of a list: each text left-aligned in its column, cut short (with the whole text on hover)
/// when the column is narrower than it.
pub fn table_row(ui: &mut egui::Ui, widths: &[f32], texts: &[&str], strong: bool) {
    ui.horizontal(|ui| {
        for (width, text) in widths.iter().zip(texts) {
            let mut rich = egui::RichText::new(*text);
            if strong {
                rich = rich.strong();
            }
            let cell = ui.allocate_ui_with_layout(
                egui::vec2(*width, ROW_HEIGHT),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    // The column keeps its width whatever the text is.
                    ui.set_min_size(egui::vec2(*width, ROW_HEIGHT));
                    ui.add(egui::Label::new(rich).truncate())
                },
            );
            // A rough test (about seven points a character): the tooltip is for cells that were cut.
            if !strong && text.chars().count() as f32 * 7.0 > *width {
                cell.inner.on_hover_text(*text);
            }
        }
    });
}

/// The capture button and what the last capture was, for the panels that read a capture.
pub(crate) fn capture_bar(ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
    ui.horizontal_wrapped(|ui| {
        let button = ui.button("Capture logs").on_hover_text(
            "Copies the command log, the causality log and the write attribution out of the \
             simulation. A read-only look between two frames: nothing is written and the \
             session does not restart.",
        );
        if button.clicked() {
            cx.shared.actions.push(Action::Capture(CaptureRequest {
                writers_of: cx.shared.table.clone(),
                cell: cx.shared.selected.clone(),
                // Asked for by hand, so the caches are checked too.
                verify_caches: true,
                ..CaptureRequest::default()
            }));
        }
        ui.checkbox(&mut cx.shared.auto_capture, "refresh every second");
        match cx.capture {
            None => {
                ui.weak("Not captured yet: the logs live in the simulation.");
            }
            Some(Ok(capture)) => {
                let age = cx.published.tick.saturating_sub(capture.tick);
                ui.label(format!(
                    "Captured at tick {} (hash {:#018x}), {age} tick(s) ago.",
                    capture.tick, capture.hash
                ));
            }
            Some(Err(why)) => {
                ui.colored_label(ui.visuals().error_fg_color, why.clone());
            }
        }
    });
}

/// Runs `f`, turning a panic into its message.
pub fn guarded<R>(f: impl FnOnce() -> R) -> Result<R, String> {
    catch_unwind(AssertUnwindSafe(f)).map_err(|payload| panic_text(payload.as_ref()))
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a panic with a payload that is not text".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_becomes_its_message() {
        assert_eq!(guarded(|| 3), Ok(3));
        assert_eq!(
            guarded(|| -> u8 { panic!("the panel broke") }),
            Err("the panel broke".to_owned())
        );
        let code = 7;
        assert_eq!(
            guarded(|| -> u8 { panic!("code {code}") }),
            Err("code 7".to_owned())
        );
    }
}
