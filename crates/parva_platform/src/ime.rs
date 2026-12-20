//! Input-method (IME) support: the engine's own event type, the winit translation, and a small
//! tracker that tells the window about the composition area only when it changes.

use winit::event::Ime;

use crate::Window;

/// An input-method event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImeEvent {
    /// The input method became active for the window.
    Enabled,
    /// The composition (preedit) text changed. `cursor` is the caret or selection as a byte
    /// range into `text`; empty text means the composition ended without a commit.
    Preedit {
        /// Text being composed.
        text: String,
        /// Caret or selection as a byte range into `text`, when the input method reports one.
        cursor: Option<(usize, usize)>,
    },
    /// The user committed final text.
    Commit(String),
    /// The input method was deactivated.
    Disabled,
}

/// Translates a winit IME event.
pub fn translate_ime(event: &Ime) -> ImeEvent {
    match event {
        Ime::Enabled => ImeEvent::Enabled,
        Ime::Preedit(text, cursor) => ImeEvent::Preedit {
            text: text.clone(),
            cursor: *cursor,
        },
        Ime::Commit(text) => ImeEvent::Commit(text.clone()),
        Ime::Disabled => ImeEvent::Disabled,
    }
}

/// The rectangle the candidate window should stay clear of, in physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImeArea {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
}

/// Remembers what the window was last told, so a per-frame call costs nothing when nothing
/// changed.
#[derive(Debug, Default)]
pub struct ImeState {
    allowed: bool,
    area: Option<ImeArea>,
}

impl ImeState {
    /// Whether text input is currently enabled.
    pub fn allowed(&self) -> bool {
        self.allowed
    }

    /// Enables or disables the input method and positions its candidate window. Call once per
    /// frame; the window is only touched when `allowed` or `area` changed.
    pub fn update(&mut self, window: &Window, allowed: bool, area: Option<ImeArea>) {
        if allowed != self.allowed {
            window.winit().set_ime_allowed(allowed);
            self.allowed = allowed;
            if !allowed {
                self.area = None;
            }
        }
        if allowed
            && let Some(area) = area
            && self.area != Some(area)
        {
            window.winit().set_ime_cursor_area(
                winit::dpi::PhysicalPosition::new(f64::from(area.x), f64::from(area.y)),
                winit::dpi::PhysicalSize::new(f64::from(area.width), f64::from(area.height)),
            );
            self.area = Some(area);
        }
    }
}
