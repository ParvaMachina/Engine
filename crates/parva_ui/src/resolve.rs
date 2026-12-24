//! What a UI definition asks the application for: named values, row sources, pending events and
//! notifications.
//!
//! The application implements [`BindingResolver`] over its snapshot type. The UI never sees the
//! simulation: a definition says `"visible": "province.is_owned"`, the resolver says which
//! columns that binding reads ([`ReadSpec`], so the UI knows when to ask again) and what it
//! evaluates to ([`UiValue`]). Row sources, the pending choice events and the notification
//! history reach the widgets that show them through the same resolver.

use std::collections::BTreeMap;

use parva_det::Fx;
use parva_l10n::{Arg, Localization};

use crate::binding::{ColumnKey, RowSource, Snapshot};
use crate::explain::TooltipContent;

/// The resolver's number for a binding name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BindingId(pub u32);

/// Which row of a column a binding reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadRow {
    /// The whole column.
    All,
    /// A fixed row.
    Fixed(u32),
    /// The row the [`Scope`] holds under this name (the selected province, the current copy of
    /// a repeated node). With no such entry the read falls back to the whole column.
    Scope(String),
}

/// One read of a binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadSpec {
    /// The column.
    pub column: ColumnKey,
    /// The row.
    pub row: ReadRow,
}

impl ReadSpec {
    /// A read of a whole column.
    pub fn column(column: ColumnKey) -> Self {
        Self {
            column,
            row: ReadRow::All,
        }
    }

    /// A read of the row the scope holds under `name`.
    pub fn scoped(column: ColumnKey, name: impl Into<String>) -> Self {
        Self {
            column,
            row: ReadRow::Scope(name.into()),
        }
    }
}

/// What a binding evaluates to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiValue {
    /// A whole number.
    Int(i64),
    /// A fixed-point number.
    Fx(Fx),
    /// A truth value.
    Bool(bool),
    /// A row of some table.
    Row(u32),
    /// Text that needs no translation (a name from the data).
    Text(String),
}

impl UiValue {
    /// The value as a condition: non-zero numbers and rows are true; text is true when it is not
    /// empty.
    pub fn truthy(&self) -> bool {
        match self {
            Self::Int(value) => *value != 0,
            Self::Fx(value) => *value != Fx::ZERO,
            Self::Bool(value) => *value,
            Self::Row(_) => true,
            Self::Text(text) => !text.is_empty(),
        }
    }

    /// The value as a whole number (fixed-point numbers are truncated).
    pub fn as_int(&self) -> i64 {
        match self {
            Self::Int(value) => *value,
            Self::Fx(value) => value.to_int(),
            Self::Bool(value) => i64::from(*value),
            Self::Row(row) => i64::from(*row),
            Self::Text(_) => 0,
        }
    }

    /// The value as a message parameter.
    pub fn to_arg(&self) -> Arg {
        match self {
            Self::Int(value) => Arg::Int(*value),
            Self::Fx(value) => Arg::Fx(*value),
            Self::Bool(value) => Arg::Int(i64::from(*value)),
            Self::Row(row) => Arg::Int(i64::from(*row)),
            Self::Text(text) => Arg::Text(text.clone()),
        }
    }
}

/// Named rows the UI state selects: `province` is row 7, the current copy of a repeated node is
/// `item` 2. Row-level reads ([`ReadRow::Scope`]) look their row up here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    rows: BTreeMap<String, u32>,
}

impl Scope {
    /// An empty scope.
    pub fn new() -> Self {
        Self::default()
    }

    /// The same scope with an entry.
    #[must_use]
    pub fn with(mut self, name: impl Into<String>, row: u32) -> Self {
        self.rows.insert(name.into(), row);
        self
    }

    /// Sets an entry.
    pub fn set(&mut self, name: impl Into<String>, row: u32) {
        self.rows.insert(name.into(), row);
    }

    /// Removes an entry.
    pub fn clear(&mut self, name: &str) {
        self.rows.remove(name);
    }

    /// The row held under `name`.
    pub fn get(&self, name: &str) -> Option<u32> {
        self.rows.get(name).copied()
    }
}

/// The kind of a named data source a widget reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// A [`RowSource`] (tables).
    Rows,
    /// An [`EventSource`] (the event window).
    Events,
    /// A [`NotificationSource`] (the notification list).
    Notifications,
}

/// One choice of an event, already translated.
#[derive(Clone, Debug, PartialEq)]
pub struct EventOptionView {
    /// The option text, with the markup of translations (`[b]`, `[c=bad]`, `[icon=gold]`). It is
    /// parsed as markup: format it with `Localization::format_markup`, which escapes text
    /// parameters; a player's name formatted with `format` could carry `[link=action:...]`.
    pub text: String,
    /// Whether the player can pick it.
    pub enabled: bool,
    /// Why not (a refusal explanation), or what it does; shown on hover.
    pub tooltip: Option<TooltipContent>,
}

/// A pending event the player has to answer.
#[derive(Clone, Debug, PartialEq)]
pub struct EventView {
    /// Identifies the event instance; comes back in `DefEvent::EventChoice`.
    pub instance: u64,
    /// The heading, with markup (see [`EventOptionView::text`] on escaping parameters).
    pub title: String,
    /// The text, with markup (see [`EventOptionView::text`] on escaping parameters).
    pub body: String,
    /// The choices, in display order; the index is what comes back.
    pub options: Vec<EventOptionView>,
}

/// The pending choice events of the player, oldest first. The event window shows the first.
pub trait EventSource {
    /// Changes whenever any event or option changed.
    fn version(&self) -> u64;
    /// Number of pending events.
    fn len(&self) -> usize;
    /// Whether none is pending.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The pending event at `index`.
    fn event(&self, index: usize) -> Option<EventView>;
}

/// One entry of the notification history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationView {
    /// Identifies the notification; comes back in `DefEvent::NotificationActivated`.
    pub id: u64,
    /// The text, with markup: format it with `Localization::format_markup` so text parameters
    /// are escaped.
    pub text: String,
    /// The colour token of the text (`bad`, `accent`); an unknown token keeps the normal colour.
    pub tone: String,
}

/// The notification history, oldest first. The list shows the newest at the top.
pub trait NotificationSource {
    /// Changes whenever the history changed.
    fn version(&self) -> u64;
    /// Number of notifications.
    fn len(&self) -> usize;
    /// Whether there are none.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The notification at `index` (0 is the oldest).
    fn notification(&self, index: usize) -> Option<NotificationView>;
}

/// The data source a widget is given on one frame.
pub enum SourceRef<'a> {
    /// The widget reads no source (or the resolver has none by that name).
    None,
    /// Rows for a table.
    Rows(&'a dyn RowSource),
    /// Pending events.
    Events(&'a dyn EventSource),
    /// The notification history.
    Notifications(&'a dyn NotificationSource),
}

/// The application's side of a data-driven UI, over its snapshot type `S`.
pub trait BindingResolver<S: Snapshot + ?Sized> {
    /// The binding called `name`, or `None` when there is none (a definition that names it
    /// does not load).
    fn lookup(&self, name: &str) -> Option<BindingId>;

    /// What the binding reads. The UI asks [`BindingResolver::eval`] again only when one of
    /// these changed (or when a scoped row changed).
    fn reads(&self, id: BindingId) -> &[ReadSpec];

    /// The value of the binding. Never fails: a missing row gives the default of the type.
    fn eval(&self, id: BindingId, snapshot: &S, scope: &Scope) -> UiValue;

    /// What kind of data source `name` is, or `None` when there is none.
    fn source_kind(&self, _name: &str) -> Option<SourceKind> {
        None
    }

    /// The rows of the source `name`.
    fn rows<'a>(
        &'a self,
        _name: &str,
        _snapshot: &'a S,
        _scope: &Scope,
    ) -> Option<Box<dyn RowSource + 'a>> {
        None
    }

    /// The pending events of the source `name`.
    fn events<'a>(
        &'a self,
        _name: &str,
        _snapshot: &'a S,
        _scope: &Scope,
    ) -> Option<Box<dyn EventSource + 'a>> {
        None
    }

    /// The notifications of the source `name`.
    fn notifications<'a>(
        &'a self,
        _name: &str,
        _snapshot: &'a S,
        _scope: &Scope,
    ) -> Option<Box<dyn NotificationSource + 'a>> {
        None
    }
}

/// Everything one frame of the UI definition needs from the application.
pub struct UiContext<'a, S: Snapshot + ?Sized> {
    /// The snapshot to read.
    pub snapshot: &'a S,
    /// The application's bindings.
    pub resolver: &'a dyn BindingResolver<S>,
    /// The localisation messages are formatted with.
    pub l10n: &'a Localization,
    /// The UI state that selects rows.
    pub scope: &'a Scope,
}

/// Resolves a concept key (`concept.stability`) to the tooltip a `[link=concept.stability]`
/// opens. The content depends on the locale: install a new source (or call
/// [`Ui::set_concepts`](crate::Ui::set_concepts) again) when it changes.
pub trait ConceptSource {
    /// The tooltip of a concept, or `None` when there is none.
    fn concept(&self, key: &str) -> Option<TooltipContent>;
}
