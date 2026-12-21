//! Widget kinds: how a node of a definition becomes nodes of the tree.
//!
//! A kind is a function from [`WidgetCx`] (the definition node, where it goes, the style it
//! resolved to) to [`Built`] (the nodes it made and, for a widget with live data, a [`Driver`]).
//! The engine registers its own kinds through the same table the game uses
//! ([`Ui::register_widget`](crate::Ui::register_widget)): a kind the game adds is a Rust
//! function, so it needs a rebuild; what a definition can change at run time is everything a
//! kind is configured with.

use serde::de::DeserializeOwned;
use taffy::{NodeId, Style};

use crate::Ui;
use crate::def::{NodeDef, StyleDef};
use crate::localize::TextSrc;
use crate::resolve::{BindingId, ReadSpec, SourceKind, SourceRef};
use crate::theme::Theme;
use crate::widgets::{Button, SpeedState};
use parva_l10n::Localization;

/// Answers the questions a definition asks the resolver while it is built.
pub trait DefLookup {
    /// The binding called `name`.
    fn binding(&self, name: &str) -> Option<BindingId>;
    /// What the binding reads.
    fn reads(&self, id: BindingId) -> Vec<ReadSpec>;
    /// The kind of the data source `name`.
    fn source_kind(&self, name: &str) -> Option<SourceKind>;
}

/// Builds the nodes of one definition node. A builder that fails returns `Err` before it adds
/// any node: nodes it added would stay under the screen root after a failed load.
pub type WidgetBuilder = fn(&mut WidgetCx<'_>) -> Result<Built, String>;

/// What a builder is given.
pub struct WidgetCx<'a> {
    /// The UI the nodes go into.
    pub ui: &'a mut Ui,
    /// The node the widget is added to.
    pub parent: NodeId,
    /// The definition node.
    pub def: &'a NodeDef,
    /// Where the node sits in the definition (`screens.main.children[1]`), for error messages.
    pub path: String,
    /// The node's stable id, if it has one.
    pub id: Option<&'a str>,
    /// The style the node's class and its own `style` merge to.
    pub style: &'a StyleDef,
    /// The layout that style resolves to, display scale applied.
    pub placement: Style,
    /// The theme.
    pub theme: &'a Theme,
    /// The node's text.
    pub text: Option<TextSrc>,
    /// Looks names up in the application's resolver.
    pub lookup: &'a dyn DefLookup,
}

impl WidgetCx<'_> {
    /// The display scale factor.
    pub fn scale(&self) -> f32 {
        self.ui.scale()
    }

    /// The text to build the node with: the literal, or nothing for a localised text (the first
    /// update fills it in).
    pub fn initial_text(&self) -> String {
        match &self.text {
            Some(TextSrc::Literal(text)) => text.clone(),
            _ => String::new(),
        }
    }

    /// The node's `props` read as a typed struct.
    ///
    /// # Errors
    ///
    /// A message naming what is wrong with the properties.
    pub fn props<T: DeserializeOwned>(&self) -> Result<T, String> {
        let object: serde_json::Map<String, serde_json::Value> = self
            .def
            .props
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        serde_json::from_value(serde_json::Value::Object(object))
            .map_err(|error| format!("props of `{}`: {error}", self.def.kind))
    }
}

/// What a builder made.
pub struct Built {
    /// The widget's own node: styles, `visible` and the tooltip apply to it.
    pub node: NodeId,
    /// The node children go into; `None` for a widget that takes no children.
    pub body: Option<NodeId>,
    /// The node a bound `text` goes into (a panel's title, a button's label).
    pub text: Option<NodeId>,
    /// A button: `enabled`, `tooltip` and `on_click` work through it.
    pub button: Option<Button>,
    /// What keeps the widget's data fresh, if it has any.
    pub driver: Option<Box<dyn Driver>>,
}

impl Built {
    /// A widget that is one node: no children, no text target, no data.
    pub fn leaf(node: NodeId) -> Self {
        Self {
            node,
            body: None,
            text: None,
            button: None,
            driver: None,
        }
    }
}

/// Widget state a reload carries from the old tree to the new one, keyed by the node's `id`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeState {
    /// A table's sort order.
    pub sort: Option<(usize, bool)>,
    /// A table's scroll offset in pixels.
    pub scroll: Option<f32>,
    /// A speed control's state.
    pub speed: Option<SpeedState>,
}

/// Keeps a widget with live data fresh. Built by the widget kind, run by the UI on every
/// [`update_definition`](crate::Ui::update_definition).
pub trait Driver {
    /// The data source the widget reads, if any: its kind and name.
    fn source(&self) -> Option<(SourceKind, &str)> {
        None
    }

    /// Brings the widget in line with its data. Called once per update with the source the
    /// resolver gave (`SourceRef::None` when the widget has none, or the resolver has none by
    /// that name).
    fn drive(&mut self, _ui: &mut Ui, _source: SourceRef<'_>, _l10n: &Localization) {}

    /// The definition this widget belongs to became the live one: the old tree is gone. A widget
    /// that registers itself by name (a speed control) does it here, not while it is built, so
    /// a build that fails leaves the old widget of that name in place.
    fn commit(&mut self, _ui: &mut Ui) {}

    /// The state worth keeping across a reload.
    fn save(&self, _ui: &Ui) -> NodeState {
        NodeState::default()
    }

    /// Puts a saved state back into the rebuilt widget.
    fn restore(&mut self, _ui: &mut Ui, _state: &NodeState) {}

    /// Releases what the widget registered outside the tree (a table's entry in the UI) when
    /// its nodes go away.
    fn teardown(&mut self, _ui: &mut Ui) {}
}
