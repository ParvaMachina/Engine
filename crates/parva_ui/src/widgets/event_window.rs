//! The event window: the first pending choice event of the player, with a button per option.
//!
//! The window reads an [`EventSource`](crate::resolve::EventSource): the pending events in
//! order, already translated. It shows the first one, hides itself when none is pending and
//! rebuilds its nodes only when the source's version or the shown event changes. Picking an
//! option emits [`DefEvent::EventChoice`](crate::DefEvent::EventChoice) with the event instance
//! and the option's index; turning that into a command is the application's job. An option the
//! player cannot pick is shown dimmed and keeps its tooltip, which is where the reason goes.

use std::sync::Arc;

use parva_gfx::Color;
use parva_l10n::Localization;
use serde::Deserialize;
use taffy::style_helpers::auto;
use taffy::{NodeId, Style};

use crate::Ui;
use crate::input::{Interact, Target};
use crate::localize::parse_markup;
use crate::registry::{Built, Driver, WidgetCx};
use crate::resolve::{EventView, SourceKind, SourceRef};
use crate::rich::RichSpec;
use crate::style::{Visual, all_sides, border_width, flex_column, flex_row, gap, pal, px, sides};
use crate::tree::{Content, NodeData};

/// Design constants in logical pixels.
const DEFAULT_WIDTH: f32 = 420.0;
const PADDING: f32 = 14.0;
const TITLE_SIZE: f32 = 17.0;
const TEXT_SIZE: f32 = 14.0;
const COUNT_SIZE: f32 = 11.0;
const OPTION_PADDING_X: f32 = 10.0;
const OPTION_PADDING_Y: f32 = 7.0;
const DIMMED: f32 = 0.55;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Props {
    source: String,
    width: Option<f32>,
}

/// Builds the `event_window` kind.
pub(crate) fn build(cx: &mut WidgetCx<'_>) -> Result<Built, String> {
    let props: Props = cx.props()?;
    if let Some(width) = props.width {
        crate::def::number("width", width, 1.0)?;
    }
    if cx.lookup.source_kind(&props.source) != Some(SourceKind::Events) {
        return Err(format!("unknown event source `{}`", props.source));
    }
    let scale = cx.scale();
    let border = border_width(scale);
    let width = props.width.unwrap_or(DEFAULT_WIDTH);
    let mut style = cx.placement.clone();
    let unset: taffy::Dimension = auto();
    if style.size.width == unset {
        style.size.width = px(width * scale);
    }
    style.padding = all_sides(PADDING * scale);
    style.border = all_sides(border);
    style.gap = gap(0.0, 8.0 * scale);
    style.flex_direction = flex_column().flex_direction;
    // Nothing is pending until the first update says so.
    style.display = taffy::Display::None;
    let node = cx.ui.tree_mut().add(
        cx.parent,
        style,
        NodeData {
            visual: Visual {
                bg: Some(pal::PANEL),
                border: Some((pal::ACCENT, border)),
                radius: 8.0 * scale,
                ..Visual::default()
            },
            content: Content::None,
            interact: Interact::blocking(),
        },
    );
    Ok(Built {
        driver: Some(Box::new(EventWindow {
            node,
            source: props.source,
            text_width: (width - 2.0 * PADDING) * scale,
            seen: None,
            shown: None,
        })),
        ..Built::leaf(node)
    })
}

struct EventWindow {
    node: NodeId,
    source: String,
    /// Wrap width of the texts, physical pixels.
    text_width: f32,
    seen: Option<u64>,
    shown: Option<u64>,
}

impl EventWindow {
    fn rebuild(&mut self, ui: &mut Ui, event: &EventView, pending: usize) {
        let scale = ui.scale();
        let border = border_width(scale);
        let theme = ui.theme.clone();
        let tree = ui.tree_mut();
        tree.clear_children(self.node);
        if pending > 1 {
            let spec = RichSpec::plain(
                format!("1 / {pending}"),
                COUNT_SIZE * scale,
                pal::MUTED,
                pal::ACCENT,
            );
            tree.add_rich(self.node, Style::default(), Visual::default(), spec);
        }
        let text = |markup: &str, size: f32, color: Color| {
            RichSpec::from_marked(&parse_markup(markup), &theme, size * scale, color)
                .wrapped(self.text_width)
        };
        if !event.title.is_empty() {
            let spec = text(&event.title, TITLE_SIZE, pal::TEXT).bold();
            tree.add_rich(self.node, Style::default(), Visual::default(), spec);
        }
        if !event.body.is_empty() {
            let spec = text(&event.body, TEXT_SIZE, pal::TEXT);
            tree.add_rich(self.node, Style::default(), Visual::default(), spec);
        }
        let options = tree.add_box(
            self.node,
            Style {
                gap: gap(0.0, 6.0 * scale),
                ..flex_column()
            },
            Visual::default(),
        );
        for (index, option) in event.options.iter().enumerate() {
            let color = if option.enabled {
                pal::TEXT
            } else {
                pal::MUTED.with_alpha_scaled(DIMMED)
            };
            let spec = text(&option.text, TEXT_SIZE, color)
                .wrapped(self.text_width - 2.0 * (OPTION_PADDING_X + 1.0) * scale);
            let row = tree.add(
                options,
                Style {
                    padding: sides(
                        OPTION_PADDING_X * scale,
                        OPTION_PADDING_Y * scale,
                        OPTION_PADDING_X * scale,
                        OPTION_PADDING_Y * scale,
                    ),
                    border: all_sides(border),
                    ..flex_row()
                },
                NodeData {
                    visual: Visual {
                        bg: Some(pal::HEADER),
                        hover_bg: option.enabled.then_some(pal::HOVER),
                        pressed_bg: option.enabled.then_some(pal::BORDER),
                        border: Some((pal::BORDER, border)),
                        radius: 6.0 * scale,
                        clip: false,
                    },
                    content: Content::None,
                    interact: Interact {
                        target: Some(Target::Choice {
                            instance: event.instance,
                            option: u32::try_from(index).unwrap_or(u32::MAX),
                        }),
                        tooltip: option.tooltip.clone().map(Arc::new),
                        hoverable: true,
                        blocking: true,
                        enabled: option.enabled,
                    },
                },
            );
            tree.add_rich(row, Style::default(), Visual::default(), spec);
        }
    }
}

impl Driver for EventWindow {
    fn source(&self) -> Option<(SourceKind, &str)> {
        Some((SourceKind::Events, &self.source))
    }

    fn drive(&mut self, ui: &mut Ui, source: SourceRef<'_>, _l10n: &Localization) {
        let first = match source {
            SourceRef::Events(events) => events
                .event(0)
                .map(|event| (event, events.len(), events.version())),
            _ => None,
        };
        let Some((event, pending, version)) = first else {
            ui.tree_mut().set_visible(self.node, false);
            self.seen = None;
            self.shown = None;
            return;
        };
        if self.seen != Some(version) || self.shown != Some(event.instance) {
            self.rebuild(ui, &event, pending);
            self.seen = Some(version);
            self.shown = Some(event.instance);
        }
        ui.tree_mut().set_visible(self.node, true);
    }
}
