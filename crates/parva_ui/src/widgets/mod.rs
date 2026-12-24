//! The widget set: label, button, panel, virtual sortable table, nested lockable tooltips and
//! the speed control.
//!
//! Widgets are thin: they build nodes in a [`Tree`](crate::Tree), keep the node ids they need
//! and expose setters that touch the tree only when a value changed. They sit on top of the data
//! layer in [`binding`](crate::binding) and [`explain`](crate::explain).

mod button;
pub(crate) mod event_window;
pub(crate) mod kinds;
mod label;
pub(crate) mod notifications;
mod panel;
mod speed;
mod table;
mod tooltip;

pub use button::{Button, ButtonSpec};
pub use label::{Label, LabelSpec};
pub use panel::{BoundPanel, Panel, PanelSpec};
pub use speed::{SpeedControl, SpeedLabels, SpeedRequest, SpeedState};
pub use table::{Table, TableColumn, TableSpec};
pub use tooltip::{TooltipAnchor, TooltipLabels, TooltipStack};
