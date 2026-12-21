//! Retained UI layer: node tree, taffy layout, styling, painting, input routing, the UI data
//! layer, the widget set and the data-driven UI definition (presentation layer, ADR-014).
//!
//! * [`Tree`] is a thin retained layer over taffy; [`layout`] runs and walks it.
//! * [`binding`] is the data layer: snapshot queries, bindings that re-run only when a column
//!   (or one row of a column) they read changed, virtual row sources and Turkish collation. It
//!   knows nothing about widgets.
//! * [`explain`] holds tooltip content and the display of a refusal ([`DenialView`]);
//!   [`L10nLocalizer`] makes it speak through `parva_l10n`.
//! * [`widgets`] has the label, button, panel, virtual sortable table, nested lockable
//!   tooltips, the speed control, the event window and the notification list; [`Ui`] ties them
//!   to input routing.
//! * [`RichSpec`] is text with colours, bold, icons and links: the translator's tags turned
//!   into styled spans. Links open concept tooltips or fire actions.
//! * [`def`] is the data-driven definition (`UiDef`, JSON); [`Ui::reload_definition`] builds it
//!   into the tree, [`Ui::update_definition`] keeps it fresh from a [`BindingResolver`], and a
//!   reload keeps the state of widgets with an `id`.
//! * [`mod@paint`] records the tree into `parva_gfx`'s 2D draw list; [`UiRenderer`] draws it.
//!
//! The crate depends on `parva_gfx`, `parva_text`, `parva_platform`, `parva_l10n` and
//! `parva_det` only; it never sees the simulation and it does not watch files or read the
//! content pipeline: the caller hands over definition text and the resolver. The application
//! maps simulation values onto [`Snapshot`], [`RowSource`], [`BindingResolver`] and
//! [`DenialView`].
//!
//! Not here yet: clipboard, multi-line text input, accessibility, icon textures (an icon is a
//! swatch of its theme colour until the asset pipeline brings atlases).

pub mod binding;
mod build;
pub mod def;
pub mod explain;
pub mod input;
pub mod layout;
mod localize;
pub mod paint;
pub mod registry;
pub mod resolve;
mod rich;
mod runtime;
pub mod style;
pub mod theme;
pub mod tree;
mod ui;
pub mod widgets;

pub use binding::{
    Binding, ColumnKey, ColumnRef, ColumnVersion, RowSource, Snapshot, SortKey, collation_key,
    sorted_view,
};
pub use def::{
    DefError, DefSource, MAX_DEF_FILE_BYTES, MAX_DEF_NAME_BYTES, MAX_DEF_OBJECTS, UiDef,
    parse_sources, ui_def_schema,
};
pub use explain::{
    DenialView, KeyLocalizer, Localizer, MAX_TOOLTIP_DEPTH, TooltipContent, TooltipLine,
};
pub use input::{ActionId, DefEvent, Interact, Routed, TableId, TablePart, Target, UiEvent};
pub use layout::{Probe, TextMeasure};
pub use localize::{L10nLocalizer, TextSrc};
pub use paint::{AtlasSink, GlyphSink, PaintState, UiError, UiRenderer, paint};
pub use registry::{Built, DefLookup, Driver, NodeState, WidgetBuilder, WidgetCx};
pub use resolve::{
    BindingId, BindingResolver, ConceptSource, EventOptionView, EventSource, EventView,
    NotificationSource, NotificationView, ReadRow, ReadSpec, Scope, SourceKind, SourceRef,
    UiContext, UiValue,
};
pub use rich::RichSpec;
pub use runtime::{
    MAX_DEF_DEPTH, MAX_DEF_ERRORS, MAX_DEF_NODES, MAX_DEF_REPEATS, MAX_REPEAT, ReloadReport,
    UpdateStats,
};
pub use style::{TextSpec, Visual};
pub use taffy;
pub use theme::{Theme, parse_color};
pub use tree::{Content, NodeData, Tree};
pub use ui::Ui;
pub use widgets::{
    BoundPanel, Button, ButtonSpec, Label, LabelSpec, Panel, PanelSpec, SpeedControl, SpeedLabels,
    SpeedRequest, SpeedState, Table, TableColumn, TableSpec, TooltipAnchor, TooltipLabels,
    TooltipStack,
};
