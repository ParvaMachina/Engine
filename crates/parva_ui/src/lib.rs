//! Retained UI layer: node tree, taffy layout, styling, painting, input routing, the UI data
//! layer and the M1 widget set (presentation layer, ADR-014).
//!
//! * [`Tree`] is a thin retained layer over taffy; [`layout`] runs and walks it.
//! * [`binding`] is the data layer: snapshot queries, bindings that re-run only when a column
//!   they read changed, virtual row sources and Turkish collation. It knows nothing about
//!   widgets.
//! * [`explain`] holds tooltip content and the display of a refusal ([`DenialView`]).
//! * [`widgets`] has the label, button, panel, virtual sortable table, nested lockable tooltips
//!   and the speed control; [`Ui`] ties them to input routing.
//! * [`paint`] records the tree into `parva_gfx`'s 2D draw list; [`UiRenderer`] draws it.
//!
//! The crate depends on `parva_gfx`, `parva_text` and `parva_platform` only; it never sees the
//! simulation. The application maps simulation values onto [`Snapshot`], [`RowSource`] and
//! [`DenialView`].
//!
//! Not here yet (M2, M6): theming, clipboard, multi-line text input, accessibility and a
//! data-driven UI definition.

pub mod binding;
pub mod explain;
pub mod input;
pub mod layout;
pub mod paint;
pub mod style;
pub mod tree;
mod ui;
pub mod widgets;

pub use binding::{
    Binding, ColumnKey, ColumnVersion, RowSource, Snapshot, SortKey, collation_key, lower_tr,
    sorted_view,
};
pub use explain::{
    DenialView, KeyLocalizer, Localizer, MAX_TOOLTIP_DEPTH, TooltipContent, TooltipLine,
};
pub use input::{ActionId, Interact, Routed, TableId, TablePart, Target, UiEvent};
pub use layout::{Probe, TextMeasure};
pub use paint::{AtlasSink, GlyphSink, PaintState, UiError, UiRenderer, paint};
pub use style::{TextSpec, Visual};
pub use taffy;
pub use tree::{Content, NodeData, Tree};
pub use ui::Ui;
pub use widgets::{
    BoundPanel, Button, ButtonSpec, Label, LabelSpec, Panel, PanelSpec, SpeedControl, SpeedLabels,
    SpeedRequest, SpeedState, Table, TableColumn, TableSpec, TooltipAnchor, TooltipLabels,
    TooltipStack,
};
