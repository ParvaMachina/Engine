//! Window, input events and IME behind a thin winit wrapper (presentation layer).
//!
//! winit is used only in this crate (ADR-012). The application sees the engine's own
//! [`InputEvent`] type; [`translate`](InputTranslator::translate) converts winit's events and
//! is the only place that knows both vocabularies.
//!
//! * [`run`] opens the window and drives a [`Handler`].
//! * Positions and sizes are physical pixels; the scale factor travels with the window
//!   ([`Window::scale_factor`], [`InputEvent::ScaleFactorChanged`]).
//! * [`Handler::raw_event`] hands out raw winit events (and `Context::window().winit()` the
//!   winit window) for libraries that consume them directly, such as `egui-winit`. A consumed
//!   event is not delivered as [`InputEvent`]s but still updates the translator's pointer and
//!   modifier state ([`InputTranslator::translate_filtered`]).
//! * [`Window`] implements the raw window and display handle traits, so the renderer creates its
//!   surface from a clone without naming winit.
//! * Text from an input method arrives as [`InputEvent::Ime`]; [`Context::set_ime`] enables the
//!   method and positions its candidate window.
//!
//! The event loop and window need a display, so no container test opens one; the translation is
//! covered by `tests/input.rs`.

mod event_loop;
mod ime;
mod input;
mod window;

pub use event_loop::{Context, Handler, PlatformError, run};
pub use ime::{ImeArea, ImeEvent, ImeState, translate_ime};
pub use input::{
    InputEvent, InputTranslator, Key, KeyCode, Modifiers, NamedKey, PointerButton, ScrollDelta,
    translate_button, translate_key, translate_key_code, translate_scroll,
};
pub use window::{Window, WindowConfig};
pub use winit;
