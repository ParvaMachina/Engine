//! Input routing vocabulary: what a node does when it is pointed at, and what the UI reports
//! back to the application.
//!
//! The UI sits on top of the map. [`Interact::blocking`] marks the nodes that swallow pointer
//! input: when the pointer is over one, [`Routed::consumed`] is `true` and the application must
//! not hand the event to the map. [`Interact::target`] says what a click on the node means; the
//! UI turns it into a [`UiEvent`] that the application drains with `Ui::drain_events`.

use std::sync::Arc;

use crate::explain::TooltipContent;

/// An application-chosen identifier of a button action. The UI only carries it back in
/// [`UiEvent::Action`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ActionId(pub u32);

/// Identifies a table created with `Ui::add_table`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TableId(pub(crate) u32);

/// Which part of a table a node is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TablePart {
    /// The card around the table, or its scrolling viewport.
    Body,
    /// The header cell of a column.
    Header(usize),
    /// A pooled row node (by pool slot, not by data row).
    Row(usize),
}

/// What activating a node means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A button: emits [`UiEvent::Action`].
    Action(ActionId),
    /// A part of a table.
    Table(TableId, TablePart),
}

/// How a node reacts to the pointer.
#[derive(Clone, Debug)]
pub struct Interact {
    /// What a click means.
    pub target: Option<Target>,
    /// A tooltip shown while the pointer rests on the node.
    pub tooltip: Option<Arc<TooltipContent>>,
    /// The node highlights and counts as the hovered node.
    pub hoverable: bool,
    /// The node swallows pointer input: the map below does not see it.
    pub blocking: bool,
    /// A disabled node keeps its tooltip but its target does nothing.
    pub enabled: bool,
}

impl Default for Interact {
    fn default() -> Self {
        Self {
            target: None,
            tooltip: None,
            hoverable: false,
            blocking: false,
            enabled: true,
        }
    }
}

impl Interact {
    /// A node that only swallows pointer input (a panel background).
    pub fn blocking() -> Self {
        Self {
            blocking: true,
            ..Self::default()
        }
    }

    /// Whether the node can be the hovered node.
    pub fn is_interactive(&self) -> bool {
        self.hoverable || self.target.is_some() || self.tooltip.is_some()
    }
}

/// Something the user did that the application has to act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiEvent {
    /// A button was clicked.
    Action(ActionId),
    /// A table row was clicked; `row` is the index in the table's data source.
    RowActivated {
        /// The table.
        table: TableId,
        /// Row in the source.
        row: usize,
    },
    /// A header click changed the table's sort order.
    SortChanged {
        /// The table.
        table: TableId,
        /// Column index.
        column: usize,
        /// Ascending order.
        ascending: bool,
    },
}

/// Whether the UI took an input event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Routed {
    /// `true`: the UI used the event and the map must not see it.
    pub consumed: bool,
}

impl Routed {
    /// The event is the UI's.
    pub const CONSUMED: Routed = Routed { consumed: true };
    /// The event passes through to the map.
    pub const PASS: Routed = Routed { consumed: false };
}
