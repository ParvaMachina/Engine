//! The notification list: the latest entries of the notification history, newest first.
//!
//! Only whole entries are shown: a list with less room than its entries need keeps the newest
//! ones that fit and leaves the rest out, instead of cutting one in half.
//!
//! The list reads a [`NotificationSource`](crate::resolve::NotificationSource) (the history is
//! the event log's sibling: one versioned source, no side channel) and rebuilds its rows only
//! when the source's version changes. A click on a row emits
//! [`DefEvent::NotificationActivated`](crate::DefEvent::NotificationActivated) with the
//! notification's id.

use parva_l10n::Localization;
use serde::Deserialize;
use taffy::{NodeId, Style};

use crate::Ui;
use crate::input::{Interact, Target};
use crate::localize::parse_markup;
use crate::registry::{Built, Driver, WidgetCx};
use crate::resolve::{SourceKind, SourceRef};
use crate::rich::RichSpec;
use crate::style::{
    Visual, all_sides, border_width, flex_column, flex_row, gap, lpa, pal, px, sides,
};
use crate::tree::{Content, NodeData};

/// Design constants in logical pixels.
const DEFAULT_WIDTH: f32 = 320.0;
const DEFAULT_ROWS: usize = 5;
const TEXT_SIZE: f32 = 13.0;
const ROW_PADDING_X: f32 = 10.0;
const ROW_PADDING_Y: f32 = 6.0;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Props {
    source: String,
    max_rows: Option<usize>,
    width: Option<f32>,
}

/// Builds the `notification_list` kind.
pub(crate) fn build(cx: &mut WidgetCx<'_>) -> Result<Built, String> {
    let props: Props = cx.props()?;
    if let Some(width) = props.width {
        crate::def::number("width", width, 1.0)?;
    }
    if cx.lookup.source_kind(&props.source) != Some(SourceKind::Notifications) {
        return Err(format!("unknown notification source `{}`", props.source));
    }
    let scale = cx.scale();
    let width = props.width.unwrap_or(DEFAULT_WIDTH);
    let mut style = cx.placement.clone();
    style.flex_direction = flex_column().flex_direction;
    style.gap = gap(0.0, 4.0 * scale);
    // Entries that do not fit wrap into a further column, which lies outside the list and is
    // clipped away (painting and pointer hits honour the clip).
    style.flex_wrap = taffy::FlexWrap::Wrap;
    style.align_content = taffy::AlignContent::FLEX_START;
    if style.min_size.height == taffy::style_helpers::auto() {
        style.min_size.height = lpa(0.0);
    }
    let unset: taffy::Dimension = taffy::style_helpers::auto();
    if style.size.width == unset {
        style.size.width = px(width * scale);
    }
    let node = cx.ui.tree_mut().add_box(
        cx.parent,
        style,
        Visual {
            clip: true,
            ..Visual::default()
        },
    );
    Ok(Built {
        driver: Some(Box::new(NotificationList {
            node,
            source: props.source,
            max_rows: props.max_rows.unwrap_or(DEFAULT_ROWS).max(1),
            text_width: (width - 2.0 * ROW_PADDING_X - 2.0) * scale,
            seen: None,
        })),
        ..Built::leaf(node)
    })
}

struct NotificationList {
    node: NodeId,
    source: String,
    max_rows: usize,
    text_width: f32,
    seen: Option<u64>,
}

impl Driver for NotificationList {
    fn source(&self) -> Option<(SourceKind, &str)> {
        Some((SourceKind::Notifications, &self.source))
    }

    fn drive(&mut self, ui: &mut Ui, source: SourceRef<'_>, _l10n: &Localization) {
        let SourceRef::Notifications(list) = source else {
            if self.seen.take().is_some() {
                ui.tree_mut().clear_children(self.node);
            }
            return;
        };
        if self.seen == Some(list.version()) {
            return;
        }
        self.seen = Some(list.version());
        let scale = ui.scale();
        let border = border_width(scale);
        let theme = ui.theme.clone();
        let tree = ui.tree_mut();
        tree.clear_children(self.node);
        for index in (0..list.len()).rev().take(self.max_rows) {
            let Some(item) = list.notification(index) else {
                continue;
            };
            let color = theme.color(&item.tone).unwrap_or(pal::TEXT);
            let spec =
                RichSpec::from_marked(&parse_markup(&item.text), &theme, TEXT_SIZE * scale, color)
                    .wrapped(self.text_width);
            let row = tree.add(
                self.node,
                Style {
                    padding: sides(
                        ROW_PADDING_X * scale,
                        ROW_PADDING_Y * scale,
                        ROW_PADDING_X * scale,
                        ROW_PADDING_Y * scale,
                    ),
                    border: all_sides(border),
                    size: taffy::Size {
                        width: taffy::style_helpers::percent(1.0),
                        height: taffy::style_helpers::auto(),
                    },
                    flex_shrink: 0.0,
                    ..flex_row()
                },
                NodeData {
                    visual: Visual {
                        bg: Some(pal::PANEL),
                        hover_bg: Some(pal::HOVER),
                        pressed_bg: Some(pal::BORDER),
                        border: Some((pal::BORDER, border)),
                        radius: 6.0 * scale,
                        clip: false,
                    },
                    content: Content::None,
                    interact: Interact {
                        target: Some(Target::Notification(item.id)),
                        hoverable: true,
                        blocking: true,
                        ..Interact::default()
                    },
                },
            );
            tree.add_rich(row, Style::default(), Visual::default(), spec);
        }
    }
}
