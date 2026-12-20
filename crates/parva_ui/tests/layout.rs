//! Acceptance 5: the same panel tree yields the expected rectangles at two window sizes.

mod common;

use common::{Fake, center, move_to, move_to_node, settle};
use parva_gfx::Rect;
use parva_platform::InputEvent;
use parva_ui::style::{flex_column, flex_row, px, size};
use parva_ui::taffy::{JustifyContent, Style};
use parva_ui::{
    ActionId, Label, LabelSpec, Panel, PanelSpec, SpeedControl, SpeedLabels, SpeedRequest, Ui,
};

struct Screen {
    top_bar: taffy_node::N,
    body: taffy_node::N,
    panel: Panel,
    spacer: taffy_node::N,
    speed: SpeedControl,
}

mod taffy_node {
    pub type N = parva_ui::taffy::NodeId;
}

fn build(width: f32, height: f32) -> (Ui, Screen) {
    let mut ui = Ui::new(width, height, 1.0);
    let root = ui.root();
    let tree = ui.tree_mut();
    let top_bar = tree.add_box(
        root,
        Style {
            size: parva_ui::taffy::Size {
                width: parva_ui::taffy::style_helpers::auto(),
                height: px(40.0),
            },
            justify_content: JustifyContent::END,
            flex_shrink: 0.0,
            ..flex_row()
        },
        parva_ui::Visual::default(),
    );
    let speed = SpeedControl::build(tree, top_bar, SpeedLabels::default(), 5, ActionId(100), 1.0);
    let body = tree.add_box(
        root,
        Style {
            flex_grow: 1.0,
            ..flex_row()
        },
        parva_ui::Visual::default(),
    );
    let panel = Panel::build(
        tree,
        body,
        &PanelSpec::new(Style {
            size: parva_ui::taffy::Size {
                width: px(300.0),
                height: parva_ui::taffy::style_helpers::auto(),
            },
            flex_shrink: 0.0,
            ..flex_column()
        })
        .titled("Province"),
        1.0,
    );
    Label::build(tree, panel.body(), &LabelSpec::new("Owner: Rome"), 1.0);
    let spacer = tree.add_box(
        body,
        Style {
            flex_grow: 1.0,
            ..flex_column()
        },
        parva_ui::Visual::default(),
    );
    (
        ui,
        Screen {
            top_bar,
            body,
            panel,
            spacer,
            speed,
        },
    )
}

fn rect(ui: &Ui, node: taffy_node::N) -> Rect {
    ui.rect(node)
}

fn check(width: f32, height: f32) {
    let (mut ui, screen) = build(width, height);
    settle(&mut ui, |_| {});
    assert_eq!(rect(&ui, screen.top_bar), Rect::new(0.0, 0.0, width, 40.0));
    assert_eq!(
        rect(&ui, screen.body),
        Rect::new(0.0, 40.0, width, height - 40.0)
    );
    assert_eq!(
        rect(&ui, screen.panel.node()),
        Rect::new(0.0, 40.0, 300.0, height - 40.0)
    );
    assert_eq!(
        rect(&ui, screen.spacer),
        Rect::new(300.0, 40.0, width - 300.0, height - 40.0)
    );
    // The speed control hugs the right edge: pause (88) + five levels (36) + five gaps (6).
    let speed = rect(&ui, screen.speed.node());
    assert_eq!(speed.w, 88.0 + 5.0 * 36.0 + 5.0 * 6.0);
    assert_eq!(speed.right(), width);
    assert_eq!(speed.y, 0.0);
    // The panel body sits inside the padded, bordered card under the title.
    let body = rect(&ui, screen.panel.body());
    let card = rect(&ui, screen.panel.node());
    assert_eq!(body.x, card.x + 10.0 + 1.0);
    assert_eq!(body.w, 300.0 - 2.0 * 11.0);
    assert!(body.y > card.y + 10.0 + 16.0 - 0.5);
}

#[test]
fn the_panel_tree_gives_the_expected_rectangles_at_two_window_sizes() {
    check(1280.0, 800.0);
    check(1920.0, 1080.0);
}

#[test]
fn resizing_the_window_re_lays_the_same_tree_out() {
    let (mut ui, screen) = build(1280.0, 800.0);
    settle(&mut ui, |_| {});
    assert_eq!(rect(&ui, screen.spacer).w, 980.0);
    ui.handle(&InputEvent::Resized {
        width: 1920,
        height: 1080,
    });
    settle(&mut ui, |_| {});
    assert_eq!(ui.size(), (1920.0, 1080.0));
    assert_eq!(
        rect(&ui, screen.spacer),
        Rect::new(300.0, 40.0, 1620.0, 1040.0)
    );
}

#[test]
fn the_ui_swallows_input_over_panels_and_lets_the_rest_through_to_the_map() {
    let (mut ui, screen) = build(1280.0, 800.0);
    settle(&mut ui, |_| {});
    // Over the panel: consumed. Over the empty spacer and the empty top bar: the map's.
    assert!(move_to_node(&mut ui, screen.panel.node()));
    assert!(!move_to_node(&mut ui, screen.spacer));
    assert!(!move_to(&mut ui, (10.0, 10.0)));
    // Over a speed button: consumed.
    let button = screen.speed.pause_button().node();
    assert!(move_to_node(&mut ui, button));
}

#[test]
fn speed_buttons_report_their_requests_and_show_the_state() {
    let (mut ui, mut screen) = build(1280.0, 800.0);
    settle(&mut ui, |_| {});
    let pause = screen.speed.pause_button().node();
    let level3 = screen.speed.level_buttons()[2].node();
    common::click_node(&mut ui, pause);
    common::click_node(&mut ui, level3);
    let events = ui.drain_events();
    let requests: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            parva_ui::UiEvent::Action(action) => screen.speed.decode(*action),
            _ => None,
        })
        .collect();
    assert_eq!(
        requests,
        vec![SpeedRequest::TogglePause, SpeedRequest::SetLevel(3)]
    );
    assert_eq!(screen.speed.decode(ActionId(999)), None);

    screen.speed.set_state(
        ui.tree_mut(),
        parva_ui::SpeedState {
            paused: true,
            level: 2,
        },
    );
    let tree = ui.tree();
    assert_eq!(
        tree.text(screen.speed.pause_button().label_node()),
        Some("Resume")
    );
    assert!(screen.speed.pause_button().is_selected());
    assert!(
        screen
            .speed
            .level_buttons()
            .iter()
            .all(|b| !b.is_selected())
    );
    screen.speed.set_state(
        ui.tree_mut(),
        parva_ui::SpeedState {
            paused: false,
            level: 2,
        },
    );
    assert!(screen.speed.level_buttons()[1].is_selected());
    assert_eq!(
        ui.tree().text(screen.speed.pause_button().label_node()),
        Some("Pause")
    );
}

#[test]
fn a_disabled_button_does_not_emit() {
    let mut ui = Ui::new(400.0, 200.0, 1.0);
    let root = ui.root();
    let mut button = parva_ui::Button::build(
        ui.tree_mut(),
        root,
        &parva_ui::ButtonSpec::new("Do it", ActionId(1)),
        1.0,
    );
    button.set_enabled(ui.tree_mut(), false);
    settle(&mut ui, |_| {});
    let at = center(ui.rect(button.node()));
    common::click(&mut ui, at);
    assert!(ui.drain_events().is_empty());
    button.set_enabled(ui.tree_mut(), true);
    common::click(&mut ui, at);
    assert_eq!(
        ui.drain_events(),
        vec![parva_ui::UiEvent::Action(ActionId(1))]
    );
    let _ = (size(1.0, 1.0), Fake);
}
