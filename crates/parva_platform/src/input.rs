//! The engine's own input events and their translation from winit.
//!
//! Positions and sizes are **physical pixels**; [`InputEvent::ScaleFactorChanged`] and
//! [`InputTranslator::scale_factor`] give the factor to a logical size. Nothing outside this crate
//! depends on winit's event types.

use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::keyboard::{Key as WKey, KeyCode as WKeyCode, NamedKey as WNamedKey, PhysicalKey};

use crate::ime::{ImeEvent, translate_ime};

/// Which modifier keys are held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    /// Shift.
    pub shift: bool,
    /// Control.
    pub ctrl: bool,
    /// Alt / Option.
    pub alt: bool,
    /// The logo key: Command on macOS, Windows key elsewhere.
    pub logo: bool,
}

impl Modifiers {
    /// The platform's shortcut modifier: Command on macOS, Control elsewhere.
    pub fn command(&self) -> bool {
        if cfg!(target_os = "macos") {
            self.logo
        } else {
            self.ctrl
        }
    }

    /// Whether Control or the logo key is held (such key presses are shortcuts, not text).
    pub fn is_shortcut(&self) -> bool {
        self.ctrl || self.logo
    }
}

impl From<winit::keyboard::ModifiersState> for Modifiers {
    fn from(state: winit::keyboard::ModifiersState) -> Self {
        Self {
            shift: state.shift_key(),
            ctrl: state.control_key(),
            alt: state.alt_key(),
            logo: state.super_key(),
        }
    }
}

/// A pointer (mouse) button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    /// Primary button.
    Left,
    /// Secondary button.
    Right,
    /// Wheel click.
    Middle,
    /// "Back" thumb button.
    Back,
    /// "Forward" thumb button.
    Forward,
    /// Any other button, by platform number.
    Other(u16),
}

/// How far the wheel or trackpad scrolled. Positive `y` scrolls the content up (wheel away from
/// the user), as winit reports it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollDelta {
    /// Wheel notches.
    Lines {
        /// Horizontal notches.
        x: f32,
        /// Vertical notches.
        y: f32,
    },
    /// Physical pixels (trackpads).
    Pixels {
        /// Horizontal pixels.
        x: f32,
        /// Vertical pixels.
        y: f32,
    },
}

/// Keys without a character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamedKey {
    /// Enter / Return.
    Enter,
    /// Escape.
    Escape,
    /// Backspace.
    Backspace,
    /// Delete (forward).
    Delete,
    /// Tab.
    Tab,
    /// Space bar.
    Space,
    /// Cursor left.
    ArrowLeft,
    /// Cursor right.
    ArrowRight,
    /// Cursor up.
    ArrowUp,
    /// Cursor down.
    ArrowDown,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Insert.
    Insert,
    /// Function key `F1`..`F12`.
    F(u8),
    /// Shift.
    Shift,
    /// Control.
    Control,
    /// Alt / Option.
    Alt,
    /// Logo key (Command / Windows).
    Logo,
    /// Caps lock.
    CapsLock,
}

/// The logical key: what the key means under the active layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    /// A key without a character.
    Named(NamedKey),
    /// A character key; the string is what the layout produces (e.g. `"ç"`, `"İ"`).
    Character(String),
    /// A key this crate does not map.
    Unidentified,
}

/// The physical key: its position on the keyboard, independent of the layout (WASD stays WASD
/// on any layout).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCode {
    /// A letter key, `'A'..='Z'`.
    Letter(char),
    /// A digit key on the main row, `0..=9`.
    Digit(u8),
    /// Function key `F1`..`F12`.
    F(u8),
    /// A key without a character.
    Named(NamedKey),
    /// Another or unknown key.
    Other,
}

/// An input event, in the engine's own terms.
#[derive(Clone, Debug, PartialEq)]
pub enum InputEvent {
    /// The pointer moved to `(x, y)` physical pixels.
    PointerMoved {
        /// Horizontal position.
        x: f32,
        /// Vertical position.
        y: f32,
    },
    /// The pointer entered the window.
    PointerEntered,
    /// The pointer left the window.
    PointerLeft,
    /// A pointer button changed state at the last known pointer position.
    PointerButton {
        /// Which button.
        button: PointerButton,
        /// `true` on press, `false` on release.
        pressed: bool,
        /// Horizontal position.
        x: f32,
        /// Vertical position.
        y: f32,
        /// Modifiers held at that moment.
        modifiers: Modifiers,
    },
    /// The wheel or trackpad scrolled.
    Scroll {
        /// How far.
        delta: ScrollDelta,
        /// Pointer position (the last known one).
        x: f32,
        /// Pointer position (the last known one).
        y: f32,
        /// Modifiers held at that moment.
        modifiers: Modifiers,
    },
    /// A key changed state.
    Key {
        /// Layout-dependent meaning.
        key: Key,
        /// Layout-independent position.
        code: KeyCode,
        /// `true` on press (including auto-repeat), `false` on release.
        pressed: bool,
        /// Auto-repeat of a held key.
        repeat: bool,
        /// Modifiers held at that moment.
        modifiers: Modifiers,
    },
    /// Text typed by a key press (never produced for shortcuts or control characters). Text
    /// entered through an input method arrives as [`InputEvent::Ime`] instead.
    Text(String),
    /// An input-method event.
    Ime(ImeEvent),
    /// The set of held modifiers changed.
    ModifiersChanged(Modifiers),
    /// The window gained (`true`) or lost focus.
    Focus(bool),
    /// The window was hidden (`true`) or became visible again.
    Occluded(bool),
    /// The window's content area changed size, in physical pixels.
    Resized {
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
    },
    /// The display scale factor changed (window moved to another monitor, setting changed).
    ScaleFactorChanged {
        /// Physical pixels per logical point.
        scale_factor: f64,
    },
    /// The user asked to close the window.
    CloseRequested,
}

/// Translates winit window events into [`InputEvent`]s, tracking the state the engine's events
/// need (pointer position, modifiers, scale factor).
#[derive(Debug)]
pub struct InputTranslator {
    scale_factor: f64,
    modifiers: Modifiers,
    pointer: Option<(f32, f32)>,
}

impl InputTranslator {
    /// A translator for a window with the given scale factor.
    pub fn new(scale_factor: f64) -> Self {
        Self {
            scale_factor,
            modifiers: Modifiers::default(),
            pointer: None,
        }
    }

    /// Current scale factor.
    pub fn scale_factor(&self) -> f64 {
        self.scale_factor
    }

    /// Modifiers currently held.
    pub fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// Last known pointer position, `None` while the pointer is outside the window.
    pub fn pointer(&self) -> Option<(f32, f32)> {
        self.pointer
    }

    fn position(&self) -> (f32, f32) {
        self.pointer.unwrap_or((0.0, 0.0))
    }

    /// Translates a winit event, appending zero or more engine events to `out`. Events with no
    /// engine meaning (and `RedrawRequested`, which the event loop handles) add nothing.
    pub fn translate(&mut self, event: &WindowEvent, out: &mut Vec<InputEvent>) {
        match event {
            WindowEvent::Resized(size) => out.push(InputEvent::Resized {
                width: size.width,
                height: size.height,
            }),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.scale_factor_changed(*scale_factor, out);
            }
            WindowEvent::CloseRequested => out.push(InputEvent::CloseRequested),
            WindowEvent::Focused(focused) => self.focus(*focused, out),
            WindowEvent::Occluded(occluded) => out.push(InputEvent::Occluded(*occluded)),
            WindowEvent::ModifiersChanged(modifiers) => {
                self.set_modifiers(Modifiers::from(modifiers.state()), out);
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer_moved(position.x, position.y, out);
            }
            WindowEvent::CursorEntered { .. } => out.push(InputEvent::PointerEntered),
            WindowEvent::CursorLeft { .. } => self.pointer_left(out),
            WindowEvent::MouseInput { state, button, .. } => {
                self.pointer_button(*button, *state, out);
            }
            WindowEvent::MouseWheel { delta, .. } => self.scroll(*delta, out),
            WindowEvent::KeyboardInput { event, .. } => self.key(
                &event.physical_key,
                &event.logical_key,
                event.text.as_deref(),
                event.state,
                event.repeat,
                out,
            ),
            WindowEvent::Ime(ime) => out.push(InputEvent::Ime(translate_ime(ime))),
            _ => {}
        }
    }

    /// Like [`InputTranslator::translate`], but with `consumed` set the events are dropped after
    /// the translator's state (pointer position, modifiers, scale factor) has been updated. The
    /// event loop calls this for events a [`crate::Handler::raw_event`] consumed, so a later
    /// click still carries the true pointer position and modifiers.
    pub fn translate_filtered(
        &mut self,
        event: &WindowEvent,
        consumed: bool,
        out: &mut Vec<InputEvent>,
    ) {
        let start = out.len();
        self.translate(event, out);
        if consumed {
            out.truncate(start);
        }
    }

    /// The display scale factor changed.
    pub fn scale_factor_changed(&mut self, scale_factor: f64, out: &mut Vec<InputEvent>) {
        self.scale_factor = scale_factor;
        out.push(InputEvent::ScaleFactorChanged { scale_factor });
    }

    /// Focus changed. Losing focus releases the modifiers: their release is never seen.
    pub fn focus(&mut self, focused: bool, out: &mut Vec<InputEvent>) {
        out.push(InputEvent::Focus(focused));
        if !focused {
            self.set_modifiers(Modifiers::default(), out);
        }
    }

    /// The modifier state changed.
    pub fn set_modifiers(&mut self, modifiers: Modifiers, out: &mut Vec<InputEvent>) {
        if modifiers != self.modifiers {
            self.modifiers = modifiers;
            out.push(InputEvent::ModifiersChanged(modifiers));
        }
    }

    /// The pointer moved to `(x, y)` physical pixels.
    pub fn pointer_moved(&mut self, x: f64, y: f64, out: &mut Vec<InputEvent>) {
        // Window coordinates comfortably fit f32.
        let (x, y) = (x as f32, y as f32);
        self.pointer = Some((x, y));
        out.push(InputEvent::PointerMoved { x, y });
    }

    /// The pointer left the window.
    pub fn pointer_left(&mut self, out: &mut Vec<InputEvent>) {
        self.pointer = None;
        out.push(InputEvent::PointerLeft);
    }

    /// A pointer button changed state.
    pub fn pointer_button(
        &mut self,
        button: MouseButton,
        state: ElementState,
        out: &mut Vec<InputEvent>,
    ) {
        let (x, y) = self.position();
        out.push(InputEvent::PointerButton {
            button: translate_button(button),
            pressed: state == ElementState::Pressed,
            x,
            y,
            modifiers: self.modifiers,
        });
    }

    /// The wheel or trackpad scrolled.
    pub fn scroll(&mut self, delta: MouseScrollDelta, out: &mut Vec<InputEvent>) {
        let (x, y) = self.position();
        out.push(InputEvent::Scroll {
            delta: translate_scroll(delta),
            x,
            y,
            modifiers: self.modifiers,
        });
    }

    /// A key changed state. `text` is what the key press types, when anything.
    pub fn key(
        &mut self,
        physical: &PhysicalKey,
        logical: &WKey,
        text: Option<&str>,
        state: ElementState,
        repeat: bool,
        out: &mut Vec<InputEvent>,
    ) {
        let pressed = state == ElementState::Pressed;
        out.push(InputEvent::Key {
            key: translate_key(logical),
            code: translate_key_code(physical),
            pressed,
            repeat,
            modifiers: self.modifiers,
        });
        if pressed
            && !self.modifiers.is_shortcut()
            && let Some(text) = text
            && !text.is_empty()
            && !text.chars().any(char::is_control)
        {
            out.push(InputEvent::Text(text.to_owned()));
        }
    }
}

/// Translates a winit mouse button.
pub fn translate_button(button: MouseButton) -> PointerButton {
    match button {
        MouseButton::Left => PointerButton::Left,
        MouseButton::Right => PointerButton::Right,
        MouseButton::Middle => PointerButton::Middle,
        MouseButton::Back => PointerButton::Back,
        MouseButton::Forward => PointerButton::Forward,
        MouseButton::Other(n) => PointerButton::Other(n),
    }
}

/// Translates a winit scroll delta.
pub fn translate_scroll(delta: MouseScrollDelta) -> ScrollDelta {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => ScrollDelta::Lines { x, y },
        MouseScrollDelta::PixelDelta(p) => ScrollDelta::Pixels {
            x: p.x as f32,
            y: p.y as f32,
        },
    }
}

fn translate_named(key: WNamedKey) -> Option<NamedKey> {
    Some(match key {
        WNamedKey::Enter => NamedKey::Enter,
        WNamedKey::Escape => NamedKey::Escape,
        WNamedKey::Backspace => NamedKey::Backspace,
        WNamedKey::Delete => NamedKey::Delete,
        WNamedKey::Tab => NamedKey::Tab,
        WNamedKey::Space => NamedKey::Space,
        WNamedKey::ArrowLeft => NamedKey::ArrowLeft,
        WNamedKey::ArrowRight => NamedKey::ArrowRight,
        WNamedKey::ArrowUp => NamedKey::ArrowUp,
        WNamedKey::ArrowDown => NamedKey::ArrowDown,
        WNamedKey::Home => NamedKey::Home,
        WNamedKey::End => NamedKey::End,
        WNamedKey::PageUp => NamedKey::PageUp,
        WNamedKey::PageDown => NamedKey::PageDown,
        WNamedKey::Insert => NamedKey::Insert,
        WNamedKey::Shift => NamedKey::Shift,
        WNamedKey::Control => NamedKey::Control,
        WNamedKey::Alt => NamedKey::Alt,
        WNamedKey::Super => NamedKey::Logo,
        WNamedKey::CapsLock => NamedKey::CapsLock,
        WNamedKey::F1 => NamedKey::F(1),
        WNamedKey::F2 => NamedKey::F(2),
        WNamedKey::F3 => NamedKey::F(3),
        WNamedKey::F4 => NamedKey::F(4),
        WNamedKey::F5 => NamedKey::F(5),
        WNamedKey::F6 => NamedKey::F(6),
        WNamedKey::F7 => NamedKey::F(7),
        WNamedKey::F8 => NamedKey::F(8),
        WNamedKey::F9 => NamedKey::F(9),
        WNamedKey::F10 => NamedKey::F(10),
        WNamedKey::F11 => NamedKey::F(11),
        WNamedKey::F12 => NamedKey::F(12),
        _ => return None,
    })
}

/// Translates a winit logical key.
pub fn translate_key(key: &WKey) -> Key {
    match key {
        WKey::Named(named) => translate_named(*named).map_or(Key::Unidentified, Key::Named),
        WKey::Character(text) => Key::Character(text.to_string()),
        WKey::Unidentified(_) | WKey::Dead(_) => Key::Unidentified,
    }
}

const LETTERS: [(WKeyCode, char); 26] = [
    (WKeyCode::KeyA, 'A'),
    (WKeyCode::KeyB, 'B'),
    (WKeyCode::KeyC, 'C'),
    (WKeyCode::KeyD, 'D'),
    (WKeyCode::KeyE, 'E'),
    (WKeyCode::KeyF, 'F'),
    (WKeyCode::KeyG, 'G'),
    (WKeyCode::KeyH, 'H'),
    (WKeyCode::KeyI, 'I'),
    (WKeyCode::KeyJ, 'J'),
    (WKeyCode::KeyK, 'K'),
    (WKeyCode::KeyL, 'L'),
    (WKeyCode::KeyM, 'M'),
    (WKeyCode::KeyN, 'N'),
    (WKeyCode::KeyO, 'O'),
    (WKeyCode::KeyP, 'P'),
    (WKeyCode::KeyQ, 'Q'),
    (WKeyCode::KeyR, 'R'),
    (WKeyCode::KeyS, 'S'),
    (WKeyCode::KeyT, 'T'),
    (WKeyCode::KeyU, 'U'),
    (WKeyCode::KeyV, 'V'),
    (WKeyCode::KeyW, 'W'),
    (WKeyCode::KeyX, 'X'),
    (WKeyCode::KeyY, 'Y'),
    (WKeyCode::KeyZ, 'Z'),
];

const DIGITS: [WKeyCode; 10] = [
    WKeyCode::Digit0,
    WKeyCode::Digit1,
    WKeyCode::Digit2,
    WKeyCode::Digit3,
    WKeyCode::Digit4,
    WKeyCode::Digit5,
    WKeyCode::Digit6,
    WKeyCode::Digit7,
    WKeyCode::Digit8,
    WKeyCode::Digit9,
];

const FUNCTION_KEYS: [WKeyCode; 12] = [
    WKeyCode::F1,
    WKeyCode::F2,
    WKeyCode::F3,
    WKeyCode::F4,
    WKeyCode::F5,
    WKeyCode::F6,
    WKeyCode::F7,
    WKeyCode::F8,
    WKeyCode::F9,
    WKeyCode::F10,
    WKeyCode::F11,
    WKeyCode::F12,
];

/// Translates a winit physical key.
pub fn translate_key_code(key: &PhysicalKey) -> KeyCode {
    let PhysicalKey::Code(code) = key else {
        return KeyCode::Other;
    };
    if let Some((_, letter)) = LETTERS.iter().find(|(c, _)| c == code) {
        return KeyCode::Letter(*letter);
    }
    if let Some(digit) = DIGITS.iter().position(|c| c == code) {
        return KeyCode::Digit(u8::try_from(digit).unwrap_or(0));
    }
    if let Some(index) = FUNCTION_KEYS.iter().position(|c| c == code) {
        return KeyCode::F(u8::try_from(index + 1).unwrap_or(1));
    }
    let named = match code {
        WKeyCode::Enter | WKeyCode::NumpadEnter => NamedKey::Enter,
        WKeyCode::Escape => NamedKey::Escape,
        WKeyCode::Backspace => NamedKey::Backspace,
        WKeyCode::Delete => NamedKey::Delete,
        WKeyCode::Tab => NamedKey::Tab,
        WKeyCode::Space => NamedKey::Space,
        WKeyCode::ArrowLeft => NamedKey::ArrowLeft,
        WKeyCode::ArrowRight => NamedKey::ArrowRight,
        WKeyCode::ArrowUp => NamedKey::ArrowUp,
        WKeyCode::ArrowDown => NamedKey::ArrowDown,
        WKeyCode::Home => NamedKey::Home,
        WKeyCode::End => NamedKey::End,
        WKeyCode::PageUp => NamedKey::PageUp,
        WKeyCode::PageDown => NamedKey::PageDown,
        WKeyCode::Insert => NamedKey::Insert,
        WKeyCode::ShiftLeft | WKeyCode::ShiftRight => NamedKey::Shift,
        WKeyCode::ControlLeft | WKeyCode::ControlRight => NamedKey::Control,
        WKeyCode::AltLeft | WKeyCode::AltRight => NamedKey::Alt,
        WKeyCode::SuperLeft | WKeyCode::SuperRight => NamedKey::Logo,
        WKeyCode::CapsLock => NamedKey::CapsLock,
        _ => return KeyCode::Other,
    };
    KeyCode::Named(named)
}
