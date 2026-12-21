//! The data-driven UI definition: what a screen is made of, written as JSON.
//!
//! A definition has three sections. `theme` adds colour tokens and icon colours, `styles` names
//! reusable [`StyleDef`]s (style classes) and `screens` maps a screen name to its root
//! [`NodeDef`]. A node names a widget `kind`, may carry a stable `id`, a style, text, a
//! visibility and an enabled binding, an action, a tooltip, children and the properties its
//! widget kind understands.
//!
//! ```json
//! {
//!   "styles": { "card": { "width": 320, "padding": 12 } },
//!   "screens": {
//!     "province": {
//!       "kind": "panel", "class": "card", "text": { "key": "province-title" },
//!       "visible": "ui.province_selected",
//!       "children": [
//!         { "kind": "rich_label", "text": { "key": "province-owner", "args": { "owner": "province.owner" } } },
//!         { "kind": "button", "text": "Raise tax", "on_click": { "action": "raise_tax" } }
//!       ]
//!     }
//!   }
//! }
//! ```
//!
//! Screens are added to the UI in name order, so a later name paints over an earlier one.
//!
//! Binding names, action names and row-source names are looked up when the definition is
//! loaded ([`Ui::reload_definition`](crate::Ui::reload_definition)), so a typo is an error with
//! a `file:line:column` position and not a blank panel. Files may carry `//` and `/* */`
//! comments and trailing commas.
//!
//! The types derive a JSON schema ([`ui_def_schema`]); `deny_unknown_fields` is on everywhere,
//! so a misspelt key is reported too.

mod source;
mod style;

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use source::{
    DefError, DefSource, MAX_DEF_FILE_BYTES, MAX_DEF_NAME_BYTES, MAX_DEF_OBJECTS, Seg,
    parse_sources, path_string,
};
pub(crate) use source::{clip_message, parse_all};
pub use style::{Gap, Length, Sides};
pub(crate) use style::{apply_layout, apply_text, apply_visual, number};

/// The whole definition.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct UiDef {
    /// Colour tokens and icon colours.
    pub theme: ThemeDef,
    /// Style classes by name.
    pub styles: BTreeMap<String, StyleDef>,
    /// Root node of each screen, by screen name.
    pub screens: BTreeMap<String, NodeDef>,
}

/// Extra tokens of the theme.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct ThemeDef {
    /// Colour token to `#rrggbb` or `#rrggbbaa`.
    pub colors: BTreeMap<String, String>,
    /// Icon name to the colour token it is drawn in.
    pub icons: BTreeMap<String, String>,
}

/// How a node is laid out and looks. Lengths are logical pixels (the display scale is applied
/// when the node is built); colours are theme tokens. Every field is optional: a class and the
/// node's own `style` are merged field by field, the node's own value winning.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct StyleDef {
    /// `row` or `column`.
    pub direction: Option<String>,
    /// Flex grow factor.
    pub grow: Option<f32>,
    /// Flex shrink factor.
    pub shrink: Option<f32>,
    /// Width: pixels, `"auto"` or a percentage such as `"50%"`.
    pub width: Option<Length>,
    /// Height, like `width`.
    pub height: Option<Length>,
    /// Minimum width.
    pub min_width: Option<Length>,
    /// Minimum height.
    pub min_height: Option<Length>,
    /// Maximum width.
    pub max_width: Option<Length>,
    /// Maximum height.
    pub max_height: Option<Length>,
    /// Padding: one number or `[left, top, right, bottom]`.
    pub padding: Option<Sides>,
    /// Margin, like `padding`.
    pub margin: Option<Sides>,
    /// Gap between children: one number or `[column, row]`.
    pub gap: Option<Gap>,
    /// `start`, `end`, `center`, `stretch` or `baseline`.
    pub align_items: Option<String>,
    /// Like `align_items`, for this node in its parent.
    pub align_self: Option<String>,
    /// `start`, `end`, `center`, `space_between`, `space_around` or `space_evenly`.
    pub justify_content: Option<String>,
    /// `relative` or `absolute`.
    pub position: Option<String>,
    /// Offset from the left edge (absolute nodes).
    pub left: Option<Length>,
    /// Offset from the top edge.
    pub top: Option<Length>,
    /// Offset from the right edge.
    pub right: Option<Length>,
    /// Offset from the bottom edge.
    pub bottom: Option<Length>,
    /// Hides the node (`display: none`) when `false`.
    pub shown: Option<bool>,
    /// Fill colour token, or `none`.
    pub bg: Option<String>,
    /// Border colour token.
    pub border_color: Option<String>,
    /// Border width.
    pub border_width: Option<f32>,
    /// Corner radius.
    pub radius: Option<f32>,
    /// Clip children to the node.
    pub clip: Option<bool>,
    /// Text colour token.
    pub text_color: Option<String>,
    /// Font size.
    pub text_size: Option<f32>,
    /// Bold text.
    pub bold: Option<bool>,
    /// Wrap width of the text.
    pub wrap: Option<f32>,
}

impl StyleDef {
    /// This style with every field `over` sets replaced.
    #[must_use]
    pub fn merged(&self, over: &StyleDef) -> StyleDef {
        macro_rules! pick {
            ($($field:ident),* $(,)?) => {
                StyleDef { $($field: over.$field.clone().or_else(|| self.$field.clone())),* }
            };
        }
        pick!(
            direction,
            grow,
            shrink,
            width,
            height,
            min_width,
            min_height,
            max_width,
            max_height,
            padding,
            margin,
            gap,
            align_items,
            align_self,
            justify_content,
            position,
            left,
            top,
            right,
            bottom,
            shown,
            bg,
            border_color,
            border_width,
            radius,
            clip,
            text_color,
            text_size,
            bold,
            wrap,
        )
    }
}

/// Text: a literal, or a message of the localisation with parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum TextDef {
    /// Shown as written.
    Literal(String),
    /// A message key; every argument is a binding.
    Message(MessageDef),
}

/// A localised message and where its parameters come from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessageDef {
    /// The message key.
    pub key: String,
    /// Parameter name to the binding that provides it.
    #[serde(default)]
    pub args: BTreeMap<String, String>,
}

/// What clicking a button does: an action the application registered, with fixed integer
/// arguments.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActionDef {
    /// The registered action name.
    pub action: String,
    /// Arguments handed to the application with the click.
    #[serde(default)]
    pub args: BTreeMap<String, i64>,
}

/// The tooltip of a node.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TooltipDef {
    /// Heading.
    #[serde(default)]
    pub title: Option<TextDef>,
    /// Paragraph under the heading.
    #[serde(default)]
    pub body: Option<TextDef>,
}

/// Repeats the children of a node: `count` is a binding that returns a number, `item` names the
/// scope entry that holds the index of the copy (0-based) for row-level reads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepeatDef {
    /// The binding that says how many copies there are.
    pub count: String,
    /// The scope name of the index.
    pub item: String,
}

/// One node of a screen.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct NodeDef {
    /// The widget kind: `panel`, `label`, `rich_label`, `button`, `icon`, `list`, `table`,
    /// `speed_control`, `event_window`, `notification_list` or a kind the game registered.
    pub kind: String,
    /// A stable name. State a reload keeps (a table's sort order and scroll position) is keyed
    /// by it; ids are unique in a definition and not allowed inside `repeat`.
    pub id: Option<String>,
    /// A style class from `styles`.
    pub class: Option<String>,
    /// Style fields of this node alone.
    pub style: Option<Box<StyleDef>>,
    /// The node's text (a panel's title, a button's label, a label's content).
    pub text: Option<TextDef>,
    /// A binding that says whether the node is shown.
    pub visible: Option<String>,
    /// A binding that says whether a button reacts.
    pub enabled: Option<String>,
    /// The action of a button.
    pub on_click: Option<ActionDef>,
    /// The node's tooltip.
    pub tooltip: Option<TooltipDef>,
    /// Repeats the children.
    pub repeat: Option<RepeatDef>,
    /// Properties of the widget kind (a table's columns and source, a speed control's levels).
    pub props: BTreeMap<String, serde_json::Value>,
    /// Child nodes.
    pub children: Vec<NodeDef>,
}

/// The JSON schema of [`UiDef`], for editors and for checking definitions without the engine.
pub fn ui_def_schema() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(UiDef)).unwrap_or(serde_json::Value::Null)
}
