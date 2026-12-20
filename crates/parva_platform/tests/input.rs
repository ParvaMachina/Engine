//! winit events become the engine's `InputEvent`s as expected.
//!
//! winit builds events that carry a `DeviceId` or a `KeyEvent` only through `unsafe` or private
//! constructors, which the workspace forbids; those events are translated by small public
//! methods (`pointer_moved`, `key`, ...) that `InputTranslator::translate` calls with the event's
//! fields, and the tests call the methods directly. Events without such fields go through
//! `translate` itself.

use parva_platform::winit::dpi::PhysicalSize;
use parva_platform::winit::event::{
    ElementState, Ime, Modifiers as WModifiers, MouseButton, MouseScrollDelta, WindowEvent,
};
use parva_platform::winit::keyboard::{
    Key as WKey, KeyCode as WKeyCode, ModifiersState, NamedKey as WNamedKey, PhysicalKey, SmolStr,
};
use parva_platform::{
    Handler, ImeEvent, InputEvent, InputTranslator, Key, KeyCode, Modifiers, NamedKey,
    PointerButton, ScrollDelta,
};

fn translate(translator: &mut InputTranslator, event: &WindowEvent) -> Vec<InputEvent> {
    let mut out = Vec::new();
    translator.translate(event, &mut out);
    out
}

fn character(text: &str) -> WKey {
    WKey::Character(SmolStr::new(text))
}

#[test]
fn resize_close_focus_and_occlusion_translate_directly() {
    let mut t = InputTranslator::new(2.0);
    assert_eq!(
        translate(&mut t, &WindowEvent::Resized(PhysicalSize::new(1600, 900))),
        vec![InputEvent::Resized {
            width: 1600,
            height: 900
        }]
    );
    assert_eq!(
        translate(&mut t, &WindowEvent::CloseRequested),
        vec![InputEvent::CloseRequested]
    );
    assert_eq!(
        translate(&mut t, &WindowEvent::Focused(true)),
        vec![InputEvent::Focus(true)]
    );
    assert_eq!(
        translate(&mut t, &WindowEvent::Occluded(true)),
        vec![InputEvent::Occluded(true)]
    );
    // Redraws belong to the event loop, not to the input stream.
    assert!(translate(&mut t, &WindowEvent::RedrawRequested).is_empty());
}

#[test]
fn modifier_changes_are_reported_once_and_reset_on_focus_loss() {
    let mut t = InputTranslator::new(1.0);
    let held = WModifiers::from(ModifiersState::SHIFT | ModifiersState::CONTROL);
    let expected = Modifiers {
        shift: true,
        ctrl: true,
        alt: false,
        logo: false,
    };
    assert_eq!(
        translate(&mut t, &WindowEvent::ModifiersChanged(held)),
        vec![InputEvent::ModifiersChanged(expected)]
    );
    assert_eq!(t.modifiers(), expected);
    // The same state again adds nothing.
    assert!(translate(&mut t, &WindowEvent::ModifiersChanged(held)).is_empty());
    // Losing focus releases everything: the release would never be seen.
    assert_eq!(
        translate(&mut t, &WindowEvent::Focused(false)),
        vec![
            InputEvent::Focus(false),
            InputEvent::ModifiersChanged(Modifiers::default())
        ]
    );
    assert_eq!(t.modifiers(), Modifiers::default());
}

#[test]
fn ime_events_translate_with_turkish_text() {
    let ime = |event| translate(&mut InputTranslator::new(1.0), &WindowEvent::Ime(event));
    assert_eq!(ime(Ime::Enabled), vec![InputEvent::Ime(ImeEvent::Enabled)]);
    assert_eq!(
        ime(Ime::Preedit("çğ".to_owned(), Some((0, 2)))),
        vec![InputEvent::Ime(ImeEvent::Preedit {
            text: "çğ".to_owned(),
            cursor: Some((0, 2)),
        })]
    );
    assert_eq!(
        ime(Ime::Preedit(String::new(), None)),
        vec![InputEvent::Ime(ImeEvent::Preedit {
            text: String::new(),
            cursor: None,
        })]
    );
    assert_eq!(
        ime(Ime::Commit("İstanbul".to_owned())),
        vec![InputEvent::Ime(ImeEvent::Commit("İstanbul".to_owned()))]
    );
    assert_eq!(
        ime(Ime::Disabled),
        vec![InputEvent::Ime(ImeEvent::Disabled)]
    );
}

#[test]
fn pointer_events_carry_position_and_modifiers() {
    let mut t = InputTranslator::new(2.0);
    let mut out = Vec::new();

    // Before the pointer has been seen, a button press reports the origin.
    t.pointer_button(MouseButton::Left, ElementState::Pressed, &mut out);
    assert_eq!(
        out.pop(),
        Some(InputEvent::PointerButton {
            button: PointerButton::Left,
            pressed: true,
            x: 0.0,
            y: 0.0,
            modifiers: Modifiers::default(),
        })
    );

    t.pointer_moved(120.5, 64.0, &mut out);
    assert_eq!(
        out.pop(),
        Some(InputEvent::PointerMoved { x: 120.5, y: 64.0 })
    );
    assert_eq!(t.pointer(), Some((120.5, 64.0)));

    t.set_modifiers(
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
        &mut out,
    );
    out.clear();
    t.pointer_button(MouseButton::Right, ElementState::Released, &mut out);
    assert_eq!(
        out,
        vec![InputEvent::PointerButton {
            button: PointerButton::Right,
            pressed: false,
            x: 120.5,
            y: 64.0,
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        }]
    );

    out.clear();
    t.pointer_left(&mut out);
    assert_eq!(out, vec![InputEvent::PointerLeft]);
    assert_eq!(t.pointer(), None);
}

#[test]
fn every_mouse_button_has_an_engine_button() {
    use parva_platform::translate_button;
    assert_eq!(translate_button(MouseButton::Left), PointerButton::Left);
    assert_eq!(translate_button(MouseButton::Right), PointerButton::Right);
    assert_eq!(translate_button(MouseButton::Middle), PointerButton::Middle);
    assert_eq!(translate_button(MouseButton::Back), PointerButton::Back);
    assert_eq!(
        translate_button(MouseButton::Forward),
        PointerButton::Forward
    );
    assert_eq!(
        translate_button(MouseButton::Other(7)),
        PointerButton::Other(7)
    );
}

#[test]
fn scroll_keeps_the_unit_and_the_pointer_position() {
    let mut t = InputTranslator::new(1.0);
    let mut out = Vec::new();
    t.pointer_moved(10.0, 20.0, &mut out);
    out.clear();
    t.scroll(MouseScrollDelta::LineDelta(0.0, -3.0), &mut out);
    t.scroll(
        MouseScrollDelta::PixelDelta(parva_platform::winit::dpi::PhysicalPosition::new(1.5, 24.0)),
        &mut out,
    );
    assert_eq!(
        out,
        vec![
            InputEvent::Scroll {
                delta: ScrollDelta::Lines { x: 0.0, y: -3.0 },
                x: 10.0,
                y: 20.0,
                modifiers: Modifiers::default(),
            },
            InputEvent::Scroll {
                delta: ScrollDelta::Pixels { x: 1.5, y: 24.0 },
                x: 10.0,
                y: 20.0,
                modifiers: Modifiers::default(),
            },
        ]
    );
}

#[test]
fn a_character_key_press_gives_a_key_and_its_text() {
    let mut t = InputTranslator::new(1.0);
    let mut out = Vec::new();
    for text in ["ç", "ğ", "ı", "İ", "ö", "ş", "ü"] {
        out.clear();
        t.key(
            &PhysicalKey::Code(WKeyCode::KeyC),
            &character(text),
            Some(text),
            ElementState::Pressed,
            false,
            &mut out,
        );
        assert_eq!(
            out,
            vec![
                InputEvent::Key {
                    key: Key::Character(text.to_owned()),
                    code: KeyCode::Letter('C'),
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::default(),
                },
                InputEvent::Text(text.to_owned()),
            ],
            "{text}"
        );
    }
}

#[test]
fn releases_shortcuts_and_control_characters_type_no_text() {
    let mut t = InputTranslator::new(1.0);
    let mut out = Vec::new();
    // Release: a Key event only.
    t.key(
        &PhysicalKey::Code(WKeyCode::KeyA),
        &character("a"),
        Some("a"),
        ElementState::Released,
        false,
        &mut out,
    );
    assert_eq!(out.len(), 1);
    assert!(matches!(out[0], InputEvent::Key { pressed: false, .. }));
    // Enter's text is a control character.
    out.clear();
    t.key(
        &PhysicalKey::Code(WKeyCode::Enter),
        &WKey::Named(WNamedKey::Enter),
        Some("\r"),
        ElementState::Pressed,
        false,
        &mut out,
    );
    assert_eq!(out.len(), 1);
    assert!(matches!(
        &out[0],
        InputEvent::Key {
            key: Key::Named(NamedKey::Enter),
            code: KeyCode::Named(NamedKey::Enter),
            ..
        }
    ));
    // Control+A is a shortcut: the Key event carries the modifier, no text follows.
    out.clear();
    t.set_modifiers(
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
        &mut out,
    );
    out.clear();
    t.key(
        &PhysicalKey::Code(WKeyCode::KeyA),
        &character("a"),
        Some("\u{1}"),
        ElementState::Pressed,
        false,
        &mut out,
    );
    assert_eq!(out.len(), 1);
    assert!(matches!(
        &out[0],
        InputEvent::Key {
            modifiers: Modifiers { ctrl: true, .. },
            ..
        }
    ));
}

#[test]
fn space_and_repeat_and_named_keys() {
    let mut t = InputTranslator::new(1.0);
    let mut out = Vec::new();
    t.key(
        &PhysicalKey::Code(WKeyCode::Space),
        &WKey::Named(WNamedKey::Space),
        Some(" "),
        ElementState::Pressed,
        true,
        &mut out,
    );
    assert_eq!(
        out,
        vec![
            InputEvent::Key {
                key: Key::Named(NamedKey::Space),
                code: KeyCode::Named(NamedKey::Space),
                pressed: true,
                repeat: true,
                modifiers: Modifiers::default(),
            },
            InputEvent::Text(" ".to_owned()),
        ]
    );
}

#[test]
fn key_codes_and_logical_keys_map_as_documented() {
    use parva_platform::{translate_key, translate_key_code};
    let code = |c| translate_key_code(&PhysicalKey::Code(c));
    assert_eq!(code(WKeyCode::KeyW), KeyCode::Letter('W'));
    assert_eq!(code(WKeyCode::KeyZ), KeyCode::Letter('Z'));
    assert_eq!(code(WKeyCode::Digit0), KeyCode::Digit(0));
    assert_eq!(code(WKeyCode::Digit9), KeyCode::Digit(9));
    assert_eq!(code(WKeyCode::F1), KeyCode::F(1));
    assert_eq!(code(WKeyCode::F12), KeyCode::F(12));
    assert_eq!(
        code(WKeyCode::ArrowLeft),
        KeyCode::Named(NamedKey::ArrowLeft)
    );
    assert_eq!(code(WKeyCode::ShiftRight), KeyCode::Named(NamedKey::Shift));
    assert_eq!(code(WKeyCode::SuperLeft), KeyCode::Named(NamedKey::Logo));
    assert_eq!(code(WKeyCode::NumpadEnter), KeyCode::Named(NamedKey::Enter));
    assert_eq!(code(WKeyCode::AudioVolumeUp), KeyCode::Other);

    assert_eq!(
        translate_key(&WKey::Named(WNamedKey::F5)),
        Key::Named(NamedKey::F(5))
    );
    assert_eq!(
        translate_key(&WKey::Named(WNamedKey::Super)),
        Key::Named(NamedKey::Logo)
    );
    assert_eq!(
        translate_key(&WKey::Named(WNamedKey::AudioVolumeUp)),
        Key::Unidentified
    );
    assert_eq!(
        translate_key(&character("ş")),
        Key::Character("ş".to_owned())
    );
    assert_eq!(translate_key(&WKey::Dead(Some('`'))), Key::Unidentified);
}

#[test]
fn scale_factor_changes_are_tracked() {
    let mut t = InputTranslator::new(1.0);
    let mut out = Vec::new();
    t.scale_factor_changed(2.0, &mut out);
    assert_eq!(
        out,
        vec![InputEvent::ScaleFactorChanged { scale_factor: 2.0 }]
    );
    assert!((t.scale_factor() - 2.0).abs() < f64::EPSILON);
}

#[test]
fn command_is_the_platform_shortcut_modifier() {
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    let logo = Modifiers {
        logo: true,
        ..Modifiers::default()
    };
    assert_eq!(ctrl.command(), !cfg!(target_os = "macos"));
    assert_eq!(logo.command(), cfg!(target_os = "macos"));
    assert!(ctrl.is_shortcut() && logo.is_shortcut());
    assert!(!Modifiers::default().is_shortcut());
}

/// The handler trait keeps its defaults: only `input` and `redraw` are required.
struct Minimal;

impl Handler for Minimal {
    fn input(&mut self, _ctx: &mut parva_platform::Context<'_>, _event: InputEvent) {}

    fn redraw(&mut self, _ctx: &mut parva_platform::Context<'_>) {}
}

#[test]
fn a_handler_needs_only_input_and_redraw() {
    let _handler: Box<dyn Handler> = Box::new(Minimal);
}

#[test]
fn a_consumed_event_still_updates_the_translator_state() {
    let mut t = InputTranslator::new(1.0);
    let mut out = Vec::new();
    let held = WModifiers::from(ModifiersState::SHIFT);
    t.translate_filtered(&WindowEvent::ModifiersChanged(held), true, &mut out);
    assert!(out.is_empty(), "a consumed event emits nothing");
    assert!(t.modifiers().shift, "but the modifier state is tracked");

    // A later key press carries the modifier of the consumed event.
    t.key(
        &PhysicalKey::Code(WKeyCode::KeyA),
        &character("A"),
        Some("A"),
        ElementState::Pressed,
        false,
        &mut out,
    );
    assert!(matches!(
        &out[0],
        InputEvent::Key {
            modifiers: Modifiers { shift: true, .. },
            ..
        }
    ));

    // Not consumed: the event is delivered as usual and `out` keeps what it already held.
    out.clear();
    t.translate_filtered(&WindowEvent::Focused(true), false, &mut out);
    assert_eq!(out, vec![InputEvent::Focus(true)]);
    t.translate_filtered(&WindowEvent::Focused(false), true, &mut out);
    assert_eq!(out, vec![InputEvent::Focus(true)], "earlier output is kept");
    assert_eq!(
        t.modifiers(),
        Modifiers::default(),
        "focus loss still released them"
    );

    // The scale factor is tracked through the consumed path as well.
    let mut scale_out = Vec::new();
    t.scale_factor_changed(2.0, &mut scale_out);
    assert!((t.scale_factor() - 2.0).abs() < f64::EPSILON);
}
