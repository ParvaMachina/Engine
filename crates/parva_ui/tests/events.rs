//! The event window and the notification list: sources that are read only when their version
//! changed, choices that come back as events, and options that explain why they are refused.

mod common;

use common::world::{Resolver, World, l10n};
use common::{click_node, move_to_node, settle};
use parva_ui::taffy::NodeId;
use parva_ui::{
    DefEvent, DefSource, EventOptionView, EventView, NotificationView, Scope, TooltipContent, Ui,
    UiContext,
};

const DEFINITION: &str = r#"{ "screens": { "main": { "kind": "list", "children": [
    { "kind": "event_window", "id": "event", "props": { "source": "pending", "width": 360 },
      "style": { "position": "absolute", "left": 100, "top": 80 } },
    { "kind": "notification_list", "id": "news", "props": { "source": "history", "max_rows": 3, "width": 300 } }
] } } }"#;

struct Fixture {
    ui: Ui,
    resolver: Resolver,
    world: World,
    l10n: parva_l10n::Localization,
}

impl Fixture {
    fn new() -> Self {
        let mut ui = Ui::new(800.0, 600.0, 1.0);
        let resolver = Resolver::default();
        ui.reload_definition(
            &[DefSource {
                file: "events.json",
                text: DEFINITION,
            }],
            &resolver,
        )
        .expect("loads");
        Self {
            ui,
            resolver,
            world: World::default(),
            l10n: l10n(false),
        }
    }

    fn frame(&mut self) {
        let scope = Scope::new();
        let cx = UiContext {
            snapshot: &self.world,
            resolver: &self.resolver,
            l10n: &self.l10n,
            scope: &scope,
        };
        let ui = &mut self.ui;
        settle(ui, |ui| {
            ui.update_definition(&cx);
        });
    }

    fn push_event(&mut self, instance: u64, title: &str, options: Vec<EventOptionView>) {
        self.world.events.push(EventView {
            instance,
            title: title.to_owned(),
            body: "A [b]stranger[/b] arrives at the [c=accent]gate[/c].".to_owned(),
            options,
        });
        self.world.events_version += 1;
    }

    fn children(&self, node: NodeId) -> Vec<NodeId> {
        (0..self.ui.tree().child_count(node))
            .filter_map(|i| self.ui.tree().child_at(node, i))
            .collect()
    }
}

fn option(text: &str, enabled: bool, why: Option<&str>) -> EventOptionView {
    EventOptionView {
        text: text.to_owned(),
        enabled,
        tooltip: why.map(|why| TooltipContent::titled("Why not").with_body(why)),
    }
}

#[test]
fn the_window_shows_the_first_pending_event_and_hides_when_none_is() {
    let mut f = Fixture::new();
    f.frame();
    let window = f.ui.node_by_id("event").expect("window");
    assert!(!f.ui.tree().is_visible(window), "nothing pending");

    f.push_event(
        11,
        "Stranger",
        vec![
            option("Welcome him", true, None),
            option("Turn him away", true, None),
        ],
    );
    f.push_event(12, "Second", vec![option("Fine", true, None)]);
    f.frame();
    assert!(f.ui.tree().is_visible(window));
    let rect = f.ui.rect(window);
    assert_eq!((rect.x, rect.y, rect.w), (100.0, 80.0, 360.0));

    // Children: the "1 / 2" counter, title, body, the options box.
    let kids = f.children(window);
    assert_eq!(f.ui.tree().text(kids[0]), Some("1 / 2"));
    assert_eq!(f.ui.tree().text(kids[1]), Some("Stranger"));
    assert_eq!(
        f.ui.tree().text(kids[2]),
        Some("A stranger arrives at the gate.")
    );
    let options = f.children(kids[3]);
    assert_eq!(options.len(), 2);

    f.world.events.clear();
    f.world.events_version += 1;
    f.frame();
    assert!(!f.ui.tree().is_visible(window));
}

#[test]
fn choosing_an_option_returns_the_instance_and_the_option_as_an_event() {
    let mut f = Fixture::new();
    f.push_event(
        11,
        "Stranger",
        vec![
            option("Welcome him", true, None),
            option("Turn him away", true, None),
        ],
    );
    f.frame();
    let window = f.ui.node_by_id("event").expect("window");
    let kids = f.children(window);
    let options = f.children(kids[2]);
    // No counter with a single event: title, body, options.
    assert_eq!(options.len(), 2);
    click_node(&mut f.ui, options[1]);
    assert_eq!(
        f.ui.drain_def_events(),
        vec![DefEvent::EventChoice {
            instance: 11,
            option: 1
        }]
    );
    click_node(&mut f.ui, options[0]);
    assert_eq!(
        f.ui.drain_def_events(),
        vec![DefEvent::EventChoice {
            instance: 11,
            option: 0
        }]
    );
}

#[test]
fn an_option_the_player_cannot_pick_explains_itself_and_returns_nothing() {
    let mut f = Fixture::new();
    f.push_event(
        11,
        "Stranger",
        vec![
            option("Bribe him", false, Some("You need 50 gold.")),
            option("Wave", true, None),
        ],
    );
    f.frame();
    let window = f.ui.node_by_id("event").expect("window");
    let options = f.children(f.children(window)[2]);
    click_node(&mut f.ui, options[0]);
    assert!(f.ui.drain_def_events().is_empty());
    move_to_node(&mut f.ui, options[0]);
    f.frame();
    assert_eq!(f.ui.tooltips().depth(), 1);
    assert_eq!(
        f.ui.tooltips().content(1).and_then(|c| c.body.as_deref()),
        Some("You need 50 gold.")
    );
}

#[test]
fn the_window_rebuilds_only_when_the_source_or_the_shown_event_changes() {
    let mut f = Fixture::new();
    f.push_event(11, "Stranger", vec![option("Welcome him", true, None)]);
    f.frame();
    let window = f.ui.node_by_id("event").expect("window");
    let first = f.children(window);
    for _ in 0..3 {
        f.frame();
    }
    assert_eq!(
        f.children(window),
        first,
        "same nodes while nothing changed"
    );

    f.world.events[0].options[0].enabled = false;
    f.world.events_version += 1;
    f.frame();
    assert_ne!(f.children(window), first, "a changed version rebuilds");

    f.world.events.clear();
    f.push_event(12, "Next", vec![option("Ok", true, None)]);
    f.frame();
    let kids = f.children(window);
    assert_eq!(f.ui.tree().text(kids[0]), Some("Next"));
}

fn note(id: u64, text: &str, tone: &str) -> NotificationView {
    NotificationView {
        id,
        text: text.to_owned(),
        tone: tone.to_owned(),
    }
}

#[test]
fn the_list_shows_the_newest_notifications_first_up_to_the_row_limit() {
    let mut f = Fixture::new();
    for id in 1..=5 {
        f.world
            .notifications
            .push(note(id, &format!("Event {id}"), "accent"));
    }
    f.world.notifications_version = 1;
    f.frame();
    let list = f.ui.node_by_id("news").expect("list");
    let rows = f.children(list);
    assert_eq!(rows.len(), 3, "max_rows");
    let texts: Vec<_> = rows
        .iter()
        .map(|row| f.ui.tree().text(f.children(*row)[0]).unwrap().to_owned())
        .collect();
    assert_eq!(texts, ["Event 5", "Event 4", "Event 3"]);

    // Unchanged version: the same row nodes. A new notification: rebuilt, newest on top.
    f.frame();
    assert_eq!(f.children(list), rows);
    f.world.notifications.push(note(6, "Event 6", "bad"));
    f.world.notifications_version += 1;
    f.frame();
    let rows = f.children(list);
    assert_eq!(f.ui.tree().text(f.children(rows[0])[0]), Some("Event 6"));
}

#[test]
fn clicking_a_notification_reports_its_id() {
    let mut f = Fixture::new();
    f.world
        .notifications
        .push(note(40, "Plague in [b]Rome[/b]", "accent"));
    f.world.notifications.push(note(41, "Harvest", "accent"));
    f.world.notifications_version = 1;
    f.frame();
    let list = f.ui.node_by_id("news").expect("list");
    let rows = f.children(list);
    click_node(&mut f.ui, rows[1]);
    assert_eq!(
        f.ui.drain_def_events(),
        vec![DefEvent::NotificationActivated { id: 40 }]
    );
    assert_eq!(
        f.ui.tree().text(f.children(rows[1])[0]),
        Some("Plague in Rome")
    );
}

#[test]
fn unknown_sources_are_definition_errors() {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let text = r#"{ "screens": { "main": { "kind": "list", "children": [
        { "kind": "event_window", "props": { "source": "history" } },
        { "kind": "notification_list", "props": { "source": "nowhere" } },
        { "kind": "event_window", "props": { "source": "pending", "colour": 1 } }
    ] } } }"#;
    let errors = ui
        .reload_definition(
            &[DefSource {
                file: "e.json",
                text,
            }],
            &Resolver::default(),
        )
        .expect_err("bad sources");
    assert_eq!(errors.len(), 3);
    assert_eq!(errors.iter().map(|e| e.line).collect::<Vec<_>>(), [2, 3, 4]);
}

#[test]
fn a_list_too_short_for_every_row_shows_whole_rows_only() {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let resolver = Resolver::default();
    let text = r#"{ "screens": { "main": { "kind": "list", "children": [
        { "kind": "notification_list", "id": "news", "props": { "source": "history", "max_rows": 8, "width": 300 },
          "style": { "height": 70 } }
    ] } } }"#;
    ui.reload_definition(
        &[DefSource {
            file: "short.json",
            text,
        }],
        &resolver,
    )
    .expect("loads");
    let mut f = Fixture {
        ui,
        resolver,
        world: World::default(),
        l10n: l10n(false),
    };
    for id in 1..=6 {
        f.world
            .notifications
            .push(note(id, &format!("Event {id}"), "accent"));
    }
    f.world.notifications_version = 1;
    f.frame();
    let list = f.ui.node_by_id("news").expect("list");
    let bounds = f.ui.rect(list);
    let mut shown = 0;
    for row in f.children(list) {
        let rect = f.ui.rect(row);
        let inside =
            rect.x >= bounds.x && rect.y >= bounds.y && rect.x + rect.w <= bounds.x + bounds.w;
        if inside {
            assert!(
                rect.y + rect.h <= bounds.y + bounds.h,
                "cut at the bottom: {rect:?} in {bounds:?}"
            );
            shown += 1;
        } else {
            assert!(
                rect.x >= bounds.x + bounds.w,
                "half shown: {rect:?} in {bounds:?}"
            );
        }
    }
    assert!((1..6).contains(&shown), "{shown} of 6 in {bounds:?}");
    let newest = f.children(list)[0];
    assert!(f.ui.rect(newest).y >= bounds.y && f.ui.rect(newest).x == bounds.x);
}
