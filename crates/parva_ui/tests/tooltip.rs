//! Acceptance 3: a third-level tooltip opens and locks. Also nesting limits, the overlap that
//! keeps the pointer from crossing a gap, Esc, dismissal, replacement, and the display of a
//! refusal ([`DenialView`]) in a disabled button's tooltip.

mod common;

use common::{center, click, move_to, settle};
use parva_gfx::Rect;
use parva_platform::{InputEvent, Key, KeyCode, Modifiers, NamedKey};
use parva_ui::style::{flex_row, size};
use parva_ui::taffy::NodeId;
use parva_ui::{
    ActionId, Button, ButtonSpec, DenialView, Interact, KeyLocalizer, MAX_TOOLTIP_DEPTH,
    TooltipAnchor, TooltipContent, TooltipLine, Ui, Visual,
};

use std::sync::Arc;

fn level3() -> TooltipContent {
    TooltipContent::titled("Examples")
        .with_body("Click inside to lock.")
        .with_line(TooltipLine::plain("Cem < \u{c7}a\u{11f}lar"))
}

fn level2() -> TooltipContent {
    TooltipContent::titled("Sort rule")
        .with_body("Text sorts by the Turkish alphabet.")
        .with_line(TooltipLine::nested("Show examples", level3()))
}

fn level1() -> TooltipContent {
    TooltipContent::titled("Column: Name")
        .with_body("The person's name.")
        .with_line(TooltipLine::nested("Sort rule", level2()))
}

/// A UI with two 120x30 anchors side by side at the top left.
fn setup(first: TooltipContent) -> (Ui, NodeId, NodeId) {
    let mut ui = Ui::new(1280.0, 800.0, 1.0);
    let root = ui.root();
    let row = ui.tree_mut().add_box(
        root,
        parva_ui::taffy::Style {
            size: parva_ui::taffy::Size {
                width: parva_ui::taffy::style_helpers::auto(),
                height: parva_ui::style::px(30.0),
            },
            flex_shrink: 0.0,
            ..flex_row()
        },
        Visual::default(),
    );
    let mut anchors = [NodeId::from(0u64); 2];
    for (i, slot) in anchors.iter_mut().enumerate() {
        let content = if i == 0 {
            first.clone()
        } else {
            TooltipContent::titled("Other").with_body("Another anchor.")
        };
        let node = ui.tree_mut().add_box(
            row,
            parva_ui::taffy::Style {
                size: size(120.0, 30.0),
                flex_shrink: 0.0,
                ..flex_row()
            },
            Visual::default(),
        );
        ui.tree_mut().set_interact(
            node,
            Interact {
                tooltip: Some(Arc::new(content)),
                ..Interact::default()
            },
        );
        *slot = node;
    }
    settle(&mut ui, |_| {});
    (ui, anchors[0], anchors[1])
}

fn hover(ui: &mut Ui, p: (f32, f32)) {
    move_to(ui, p);
    settle(ui, |_| {});
}

macro_rules! hover_rect {
    ($ui:ident, $rect:expr) => {{
        let rect: Rect = $rect;
        hover(&mut $ui, center(rect));
    }};
}

macro_rules! click_rect {
    ($ui:ident, $rect:expr) => {{
        let rect: Rect = $rect;
        click(&mut $ui, center(rect));
    }};
}

fn escape(ui: &mut Ui) -> bool {
    ui.handle(&InputEvent::Key {
        key: Key::Named(NamedKey::Escape),
        code: KeyCode::Named(NamedKey::Escape),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::default(),
    })
    .consumed
}

#[test]
fn a_third_level_tooltip_opens_and_locks() {
    let (mut ui, anchor, _) = setup(level1());
    assert_eq!(ui.tooltips().depth(), 0);

    hover_rect!(ui, ui.rect(anchor));
    assert_eq!(ui.tooltips().depth(), 1);
    assert_eq!(ui.tooltips().anchor(1), Some(TooltipAnchor::Node(anchor)));
    assert_eq!(
        ui.tooltips().content(1).map(|c| c.title.as_str()),
        Some("Column: Name")
    );
    // Level 1 hangs right under the anchor.
    let anchor_rect = ui.rect(anchor);
    let tip1 = ui.tooltips().level_rect(ui.tree(), 1).expect("level 1");
    assert_eq!((tip1.x, tip1.y), (anchor_rect.x, anchor_rect.bottom()));

    let line = ui
        .tooltips()
        .line_rect(ui.tree(), 1, 0)
        .expect("nested line");
    hover_rect!(ui, line);
    assert_eq!(ui.tooltips().depth(), 2);
    assert_eq!(
        ui.tooltips().content(2).map(|c| c.title.as_str()),
        Some("Sort rule")
    );

    let line = ui
        .tooltips()
        .line_rect(ui.tree(), 2, 0)
        .expect("nested line");
    hover_rect!(ui, line);
    assert_eq!(ui.tooltips().depth(), 3, "the third level opens");
    assert_eq!(
        ui.tooltips().content(3).map(|c| c.title.as_str()),
        Some("Examples")
    );

    // Neighbouring levels overlap by two pixels, so the pointer never crosses a gap.
    let tip1 = ui.tooltips().level_rect(ui.tree(), 1).expect("level 1");
    let tip2 = ui.tooltips().level_rect(ui.tree(), 2).expect("level 2");
    let tip3 = ui.tooltips().level_rect(ui.tree(), 3).expect("level 3");
    assert_eq!(tip2.x, tip1.right() - 2.0);
    assert_eq!(tip3.x, tip2.right() - 2.0);
    // Everything stays inside the viewport.
    for rect in [tip1, tip2, tip3] {
        assert!(rect.x >= 0.0 && rect.right() <= 1280.0 && rect.bottom() <= 800.0);
    }

    // Nothing is locked yet; a click inside the third level locks all three.
    assert_eq!(ui.tooltips().locked(), 0);
    let inside = center(tip3);
    click(&mut ui, inside);
    assert_eq!(ui.tooltips().locked(), 3, "the third level locks");
    assert_eq!(ui.tooltips().depth(), 3);
    let hint = ui.tooltips().hint_node(3).expect("hint");
    assert_eq!(ui.tree().text(hint), Some("locked - Esc closes"));

    // The locked chain survives the pointer leaving...
    hover(&mut ui, (900.0, 700.0));
    assert_eq!(ui.tooltips().depth(), 3);
    ui.handle(&InputEvent::PointerLeft);
    assert_eq!(ui.tooltips().depth(), 3);
    // ...and can be walked: moving inside it keeps it.
    hover_rect!(ui, ui.tooltips().level_rect(ui.tree(), 1).expect("level 1"));
    assert_eq!(ui.tooltips().depth(), 3);

    // Esc closes the deepest level, then the next.
    assert!(escape(&mut ui));
    assert_eq!(ui.tooltips().depth(), 2);
    assert_eq!(ui.tooltips().locked(), 2);
    assert!(escape(&mut ui));
    assert!(escape(&mut ui));
    assert_eq!(ui.tooltips().depth(), 0);
    assert!(!escape(&mut ui), "Esc with nothing open is not the UI's");
}

#[test]
fn unlocked_tooltips_follow_the_pointer_and_vanish_with_it() {
    let (mut ui, anchor, other) = setup(level1());
    hover_rect!(ui, ui.rect(anchor));
    assert_eq!(ui.tooltips().depth(), 1);
    // Off the anchor, off the tooltip: gone.
    hover(&mut ui, (900.0, 700.0));
    assert_eq!(ui.tooltips().depth(), 0);
    // Another anchor shows its own content.
    hover_rect!(ui, ui.rect(other));
    assert_eq!(
        ui.tooltips().content(1).map(|c| c.title.as_str()),
        Some("Other")
    );
    // The pointer leaving the window closes unlocked tooltips.
    ui.handle(&InputEvent::PointerLeft);
    assert_eq!(ui.tooltips().depth(), 0);
}

#[test]
fn hovering_another_anchor_replaces_a_locked_chain_and_a_click_elsewhere_dismisses_it() {
    let (mut ui, anchor, other) = setup(level1());
    hover_rect!(ui, ui.rect(anchor));
    let line = ui.tooltips().line_rect(ui.tree(), 1, 0).expect("line");
    hover_rect!(ui, line);
    assert_eq!(ui.tooltips().depth(), 2);
    let tip2 = ui.tooltips().level_rect(ui.tree(), 2).expect("level 2");
    click(&mut ui, center(tip2));
    assert_eq!(ui.tooltips().locked(), 2);

    // Off the chain, the chain stays; onto another anchor, it is replaced.
    hover(&mut ui, (900.0, 700.0));
    assert_eq!(ui.tooltips().depth(), 2);
    hover_rect!(ui, ui.rect(other));
    assert_eq!(ui.tooltips().depth(), 1);
    assert_eq!(ui.tooltips().locked(), 0);
    assert_eq!(
        ui.tooltips().content(1).map(|c| c.title.as_str()),
        Some("Other")
    );

    // A click elsewhere dismisses everything, locked or not.
    let tip1 = ui.tooltips().level_rect(ui.tree(), 1).expect("level 1");
    click(&mut ui, center(tip1));
    assert_eq!(ui.tooltips().locked(), 1);
    click(&mut ui, (900.0, 700.0));
    assert_eq!(ui.tooltips().depth(), 0);
    assert_eq!(ui.tooltips().locked(), 0);
}

#[test]
fn tooltips_never_nest_deeper_than_the_limit() {
    let mut content = TooltipContent::titled("Level 5");
    for level in (1..=4).rev() {
        content = TooltipContent::titled(format!("Level {level}")).with_line(TooltipLine::nested(
            format!("To level {}", level + 1),
            content,
        ));
    }
    assert_eq!(content.depth(), 5);
    let (mut ui, anchor, _) = setup(content);
    hover_rect!(ui, ui.rect(anchor));
    for depth in 1..MAX_TOOLTIP_DEPTH {
        let line = ui.tooltips().line_rect(ui.tree(), depth, 0).expect("line");
        hover_rect!(ui, line);
    }
    assert_eq!(ui.tooltips().depth(), MAX_TOOLTIP_DEPTH);
    let line = ui
        .tooltips()
        .line_rect(ui.tree(), MAX_TOOLTIP_DEPTH, 0)
        .expect("line");
    hover_rect!(ui, line);
    assert_eq!(ui.tooltips().depth(), MAX_TOOLTIP_DEPTH, "no fourth level");
}

#[test]
fn a_tooltip_near_the_right_edge_flips_to_the_left_and_stays_on_screen() {
    let (mut ui, anchor, _) = setup(level1());
    ui.resize(330.0, 400.0);
    settle(&mut ui, |_| {});
    hover_rect!(ui, ui.rect(anchor));
    let line = ui.tooltips().line_rect(ui.tree(), 1, 0).expect("line");
    hover_rect!(ui, line);
    assert_eq!(ui.tooltips().depth(), 2);
    let tip1 = ui.tooltips().level_rect(ui.tree(), 1).expect("level 1");
    let tip2 = ui.tooltips().level_rect(ui.tree(), 2).expect("level 2");
    assert!(tip2.right() <= 330.0 && tip2.x >= 0.0);
    // Both tooltips are wider than half the viewport, so the second one overlaps the first.
    assert!(tip2.x < tip1.right());
}

#[test]
fn a_refusal_is_explained_in_nested_tooltips_on_a_disabled_button() {
    // Cannot raise an army: not enough gold; the gold shortfall is itself caused by upkeep,
    // which has a cause of its own (four levels of reasons; the last one is shown inline).
    let denial = DenialView::new("deny.cannot_recruit")
        .with_param("province", "Roma")
        .with_cause(
            DenialView::new("deny.not_enough_gold")
                .with_param("need", "120")
                .with_param("have", "80")
                .with_cause(
                    DenialView::new("deny.upkeep_too_high").with_cause(
                        DenialView::new("deny.garrison_size")
                            .with_cause(DenialView::new("deny.edict_in_force")),
                    ),
                ),
        )
        .with_cause(DenialView::new("deny.province_in_revolt"));
    let content = denial.to_tooltip("Cannot recruit", &KeyLocalizer);
    assert!(content.depth() <= MAX_TOOLTIP_DEPTH);
    assert_eq!(
        content.body.as_deref(),
        Some("deny.cannot_recruit (province = Roma)")
    );
    // A leaf cause is a plain line, a cause with causes opens the next level.
    assert!(content.lines[1].nested.is_none());
    assert_eq!(content.lines[1].text, "deny.province_in_revolt");
    assert!(content.lines[0].nested.is_some());

    let mut ui = Ui::new(1280.0, 800.0, 1.0);
    let root = ui.root();
    let mut button = Button::build(
        ui.tree_mut(),
        root,
        &ButtonSpec::new("Recruit", ActionId(7)),
        1.0,
    );
    button.set_enabled(ui.tree_mut(), false);
    button.set_tooltip(ui.tree_mut(), Some(content));
    settle(&mut ui, |_| {});

    // Clicking the disabled button does nothing...
    click_rect!(ui, ui.rect(button.node()));
    assert!(ui.drain_events().is_empty());
    // ...but hovering it explains why, level by level.
    hover_rect!(ui, ui.rect(button.node()));
    assert_eq!(ui.tooltips().depth(), 1);
    let line = ui
        .tooltips()
        .line_rect(ui.tree(), 1, 0)
        .expect("cause line");
    hover_rect!(ui, line);
    assert_eq!(ui.tooltips().depth(), 2);
    assert_eq!(
        ui.tooltips()
            .content(2)
            .and_then(|c| c.body.clone())
            .as_deref(),
        Some("deny.not_enough_gold (need = 120, have = 80)")
    );
    let line = ui
        .tooltips()
        .line_rect(ui.tree(), 2, 0)
        .expect("cause line");
    hover_rect!(ui, line);
    assert_eq!(ui.tooltips().depth(), 3);
    let third = ui.tooltips().content(3).expect("level 3");
    assert_eq!(third.body.as_deref(), Some("deny.upkeep_too_high"));
    // Deeper causes are listed inline, indented, in the deepest level.
    let inline: Vec<(&str, u8)> = third
        .lines
        .iter()
        .map(|l| (l.text.as_str(), l.indent))
        .collect();
    assert_eq!(
        inline,
        vec![("deny.garrison_size", 0), ("deny.edict_in_force", 1)]
    );
    assert!(third.lines.iter().all(|l| l.nested.is_none()));

    // Enabling the button emits its action again.
    button.set_enabled(ui.tree_mut(), true);
    ui.handle(&InputEvent::PointerLeft);
    settle(&mut ui, |_| {});
    click_rect!(ui, ui.rect(button.node()));
    assert_eq!(
        ui.drain_events(),
        vec![parva_ui::UiEvent::Action(ActionId(7))]
    );
}
