//! Tooltip content written as translation markup: styled text, and links that open the next
//! tooltip level or fire an action.

mod common;

use common::{center, click, move_to, settle};
use parva_ui::taffy::NodeId;
use parva_ui::{ActionId, Button, ButtonSpec, ConceptSource, Content, TooltipContent, Ui, UiEvent};

struct Concepts;

impl ConceptSource for Concepts {
    fn concept(&self, key: &str) -> Option<TooltipContent> {
        match key {
            "concept.unrest" => Some(TooltipContent::titled("Unrest").with_body("Rebels.")),
            _ => None,
        }
    }
}

/// The first rich text node below `node` that has a link.
fn linked(ui: &Ui, node: NodeId) -> Option<NodeId> {
    if ui.tree().rich(node).is_some_and(|spec| spec.has_links()) {
        return Some(node);
    }
    (0..ui.tree().child_count(node))
        .filter_map(|i| ui.tree().child_at(node, i))
        .find_map(|child| linked(ui, child))
}

fn opened() -> (Ui, NodeId) {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    ui.set_concepts(Some(Box::new(Concepts)));
    let root = ui.root();
    let mut button = Button::build(
        ui.tree_mut(),
        root,
        &ButtonSpec::new("Tax", ActionId(1)),
        1.0,
    );
    let tip = TooltipContent::titled("[b]Stability[/b]")
        .with_body(
            "It feeds [link=concept.unrest]unrest[/link] and [link=action:open_map]the map[/link].",
        )
        .with_markup();
    button.set_tooltip(ui.tree_mut(), Some(tip));
    settle(&mut ui, |_| {});
    let at = center(ui.rect(button.node()));
    move_to(&mut ui, at);
    settle(&mut ui, |_| {});
    assert_eq!(ui.tooltips().depth(), 1);
    (ui, button.node())
}

#[test]
fn markup_content_is_styled_and_a_link_in_it_opens_the_next_level() {
    let (mut ui, _) = opened();
    let level = ui.tooltips().level_node(1).expect("level");
    // Title and body are rich nodes: the tags are not shown.
    let title = ui.tree().child_at(level, 1).expect("title");
    assert_eq!(ui.tree().text(title), Some("Stability"));
    assert!(matches!(
        ui.tree().data(title).expect("data").content,
        Content::Rich(_)
    ));

    let body = linked(&ui, level).expect("the body has links");
    let rect = ui.rect(body);
    // "It feeds unrest ..." : `unrest` is characters 8..14.
    let on_link = (rect.x + 8.0 * 11.0, rect.y + 8.0);
    move_to(&mut ui, on_link);
    settle(&mut ui, |_| {});
    assert_eq!(ui.tooltips().depth(), 2, "the concept opened as level 2");
    assert_eq!(
        ui.tooltips().content(2).map(|c| c.title.as_str()),
        Some("Unrest")
    );
    // Both levels stay while the pointer moves between them.
    let second = ui.tooltips().level_rect(ui.tree(), 2).expect("level 2");
    move_to(&mut ui, center(second));
    settle(&mut ui, |_| {});
    assert_eq!(ui.tooltips().depth(), 2);
    // Back on the plain text of level 1: level 2 closes.
    move_to(&mut ui, (rect.x + 2.0, rect.y + 8.0));
    settle(&mut ui, |_| {});
    assert_eq!(ui.tooltips().depth(), 1);
}

#[test]
fn an_action_link_in_a_tooltip_fires_on_release_and_the_press_locks_the_level() {
    let (mut ui, _) = opened();
    ui.register_action("open_map", ActionId(9));
    let level = ui.tooltips().level_node(1).expect("level");
    let body = linked(&ui, level).expect("body");
    let rect = ui.rect(body);
    // `the map` follows "It feeds unrest and " (20 characters).
    let at = (rect.x + 8.0 * 22.0, rect.y + 8.0);
    move_to(&mut ui, at);
    settle(&mut ui, |_| {});
    click(&mut ui, at);
    assert_eq!(ui.drain_events(), vec![UiEvent::Action(ActionId(9))]);
    assert_eq!(ui.tooltips().locked(), 1);
}
