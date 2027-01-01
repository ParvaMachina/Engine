//! The client as the data-driven UI sees it: the published world, the client's own state (the
//! `ui` table of the bindings) and the lists the panels show.
//!
//! The UI definitions bind names to expressions of the rule language ([`rule_schema`]); the
//! engine evaluates them against [`ClientSnapshot`]. The rule language has no strings, so
//! [`ClientResolver`] answers the text bindings from the client's own texts, by name.
//!
//! The player's panels show what the player's country knows (ADR-031), not what is: they read
//! through a [`PlayerView`] ([`with_country_view`]), and so do the expressions of the
//! definition. A value of another country's is a report as old as news takes to arrive
//! ([`Reported`]), or not known at all.

use std::collections::BTreeMap;
use std::sync::Arc;

use parva_app::{ColumnMap, ExprResolver, SourceProvider, UiSnapshot, UiState, WithUi};
use parva_det::{Fx, StableHasher};
use parva_host::Published;
use parva_rules::{ColumnRef, DataSource, KnownData, Moment, Schema, Value};
use parva_sim::ledger::LedgerLineTable;
use parva_sim::{
    AnyColumn, AnyTable, ColumnMeta, CooldownTable, Known, Observer, PlayerView, ProcessTable,
    Reflect, Snapshot as World, Table, TableKind, TableMeta,
};
use parva_ui::{
    BindingId, BindingResolver, ColumnKey, ColumnVersion, EventSource, EventView,
    NotificationSource, NotificationView, ReadSpec, RowSource, Scope, Snapshot, SortKey,
    SourceKind, UiValue,
};

use super::economy::TableRows;
use super::sources::{CountryRows, EventList, NoticeList, SpeedRow};
use crate::sim::econ::markets::MarketMap;
use crate::sim::econ::tables::{CohortTable, MarketGoodTable, WorkplaceTable};
use crate::sim::knowledge::{Books, CountryKnowledge};
use crate::sim::map::{MapRoutes, borders};
use crate::sim::tables::{
    ArmyTable, CountryId, CountryTable, OpinionTable, ProvinceId, ProvinceTable,
};
use crate::sim::view::WorldData;

/// Reads the world as the country in row `observer` knows it: the same policy the computer's
/// countries read through, the markets of the economy included, and with the country's own
/// accounts (its treasury's lines and its cohorts), which only the panels ask about.
///
/// # Errors
///
/// There is no such country, or the world lacks a table or a resource the policy reads.
pub fn with_country_view<R>(
    snapshot: &World,
    observer: u32,
    read: impl FnOnce(&PlayerView<'_>) -> R,
) -> Result<R, String> {
    fn table<T: Table>(snapshot: &World) -> Result<&T, String> {
        snapshot
            .table::<T>()
            .ok_or_else(|| format!("the world has no `{}` table", T::table_meta().name))
    }
    let books = Books {
        countries: table::<CountryTable>(snapshot)?,
        provinces: table::<ProvinceTable>(snapshot)?,
        armies: table::<ArmyTable>(snapshot)?,
        opinions: table::<OpinionTable>(snapshot)?,
        processes: table::<ProcessTable>(snapshot)?,
        cooldowns: table::<CooldownTable>(snapshot)?,
    };
    let country = CountryId::new(observer, 0);
    if !books.countries.contains(country) {
        return Err(format!("row {observer} is not a country"));
    }
    let routes = snapshot
        .resource::<MapRoutes>()
        .ok_or("the world has no map routes")?;
    let adjacent = borders().ok_or("the map does not decode")?;
    let mut knowledge = CountryKnowledge::new(country, adjacent, routes, books);
    knowledge = knowledge.with_accounts(
        table::<LedgerLineTable>(snapshot)?,
        table::<CohortTable>(snapshot)?,
    );
    // A build without the markets has no map of them: the country then hears of no market.
    if let Some(map) = snapshot.resource::<MarketMap>() {
        knowledge = knowledge.with_economy(
            map,
            table::<MarketGoodTable>(snapshot)?,
            table::<WorkplaceTable>(snapshot)?,
        );
    }
    let view = PlayerView::new(snapshot, Observer::new::<CountryTable>(country), &knowledge);
    Ok(read(&view))
}

/// The country `view`'s observer believes owns `province`; `None` when it knows of no owner.
/// What the player's panel names, and so what the player's orders are about.
pub fn known_owner(view: &PlayerView<'_>, province: ProvinceId) -> Option<CountryId> {
    view.known(ProvinceTable::OWNER, province)
        .ok()
        .and_then(|known| known.value())
        .filter(|owner| !owner.is_none())
}

/// A value as a panel shows it: what is known and how old the news of it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reported<T> {
    /// The value; `None` when nothing is known.
    pub value: Option<T>,
    /// The age of the news in ticks (days); `0` for a value read as it is.
    pub age: u64,
}

impl<T> Default for Reported<T> {
    fn default() -> Self {
        Reported {
            value: None,
            age: 0,
        }
    }
}

impl<T: Clone + Default> From<Known<T>> for Reported<T> {
    fn from(known: Known<T>) -> Self {
        Reported {
            value: known.value(),
            age: known.age().unwrap_or(0),
        }
    }
}

impl<T> Reported<T> {
    /// The same report of the value `shown` makes of this one.
    pub fn map<U>(self, shown: impl FnOnce(T) -> U) -> Reported<U> {
        Reported {
            value: self.value.map(shown),
            age: self.age,
        }
    }
}

const fn column(name: &'static str, ty: &'static str) -> ColumnMeta {
    ColumnMeta {
        name,
        ty,
        relation: None,
        canonical: true,
        derived: false,
    }
}

/// The client's state as a table of one row. It exists only in the UI's rule schema: it is never
/// saved or hashed.
static UI_TABLE_META: TableMeta = TableMeta {
    name: parva_app::UI_TABLE,
    kind: TableKind::Static,
    id_type: "UiId",
    columns: &[
        column("has_selection", "bool"),
        column("has_owner", "bool"),
        column("is_player", "bool"),
        column("can_tax_down", "bool"),
        column("can_tax_up", "bool"),
        column("narrow", "bool"),
        column("news_mode", "bool"),
        column("tools_open", "bool"),
        column("price_mode", "bool"),
        column("population_mode", "bool"),
        column("panel", "Fx"),
        column("tick", "Fx"),
        column("text_revision", "Fx"),
    ],
    pair: None,
    histories: &[],
};

/// The tables a UI binding may read: the simulation's provinces and countries (the scopes
/// `province` and `country` are the selected province and its owner) and the client's `ui`.
///
/// # Errors
///
/// Fails if the tables do not form a valid schema (a bug in this file).
pub fn rule_schema() -> Result<Schema, String> {
    Schema::new(&[
        ProvinceTable::table_meta(),
        CountryTable::table_meta(),
        &UI_TABLE_META,
    ])
    .and_then(|schema| schema.with_scope("province", "province"))
    .and_then(|schema| schema.with_scope("country", "country"))
    .and_then(|schema| schema.with_scope("ui", parva_app::UI_TABLE))
    .map_err(|error| error.to_string())
}

/// What the bindings and the data sources read on one frame.
pub struct ClientSnapshot {
    published: Arc<Published>,
    /// The client's state.
    pub state: UiState,
    /// The country whose knowledge the expressions read the world through; with none,
    /// nothing of the world is known.
    pub player: Option<CountryId>,
    /// The table and column behind each of the UI's column numbers.
    columns: Vec<Option<ColumnRef>>,
    clock: ColumnKey,
    /// The country table's rows.
    pub countries: CountryRows,
    /// The events waiting for a choice.
    pub events: EventList,
    /// The notifications.
    pub notices: NoticeList,
    /// The speed control.
    pub speed: SpeedRow,
    /// The goods of the market panel.
    pub market: TableRows,
    /// The provinces of the population panel.
    pub population: TableRows,
    /// The lines of the budget panel.
    pub budget: TableRows,
    /// The income and expenses of the budget panel.
    pub budget_lines: TableRows,
    /// The strata of the population panel.
    pub classes: TableRows,
}

impl ClientSnapshot {
    /// A snapshot over `published`, numbering columns as `columns` does.
    pub fn new(published: Arc<Published>, columns: &ColumnMap) -> ClientSnapshot {
        let metas: [&TableMeta; 3] = [
            ProvinceTable::table_meta(),
            CountryTable::table_meta(),
            &UI_TABLE_META,
        ];
        let mut by_key = vec![None; columns.len()];
        for meta in metas {
            for column in meta.columns {
                let column = ColumnRef {
                    table: meta.name,
                    column: column.name,
                };
                if let Some(slot) = columns
                    .key(column)
                    .and_then(|key| by_key.get_mut(key.0 as usize))
                {
                    *slot = Some(column);
                }
            }
        }
        ClientSnapshot {
            published,
            state: UiState::new(),
            player: None,
            columns: by_key,
            clock: columns.clock(),
            countries: CountryRows::default(),
            events: EventList::default(),
            notices: NoticeList::default(),
            speed: SpeedRow::default(),
            market: TableRows::default(),
            population: TableRows::default(),
            budget: TableRows::default(),
            budget_lines: TableRows::default(),
            classes: TableRows::default(),
        }
    }

    /// The published world the UI shows.
    pub fn published(&self) -> &Arc<Published> {
        &self.published
    }

    /// Shows a newer world.
    pub fn publish(&mut self, published: Arc<Published>) {
        self.published = published;
    }

    /// The version of a column of the world: the Merkle root of its chunks.
    pub fn world_column(&self, table: &str, column: &str) -> u64 {
        let snapshot = &self.published.snapshot;
        let table: Option<&dyn AnyTable> = match table {
            "province" => snapshot
                .table::<ProvinceTable>()
                .map(|table| table as &dyn AnyTable),
            "country" => snapshot
                .table::<CountryTable>()
                .map(|table| table as &dyn AnyTable),
            _ => None,
        };
        table
            .and_then(|table| table.column_by_name(column))
            .map_or(0, AnyColumn::root_hash)
    }
}

impl Snapshot for ClientSnapshot {
    fn column_version(&self, column: ColumnKey) -> ColumnVersion {
        if column == self.clock {
            return self.published.tick;
        }
        match self.columns.get(column.0 as usize).copied().flatten() {
            Some(column) if column.table == parva_app::UI_TABLE => self.state.version(),
            // What is known of a column also changes as news arrives and ages.
            Some(column) => {
                let mut hasher = StableHasher::new();
                for part in [
                    self.world_column(column.table, column.column),
                    self.published.tick,
                    self.player
                        .map_or(0, |player| u64::from(player.index()) + 1),
                ] {
                    hasher.write(&part.to_le_bytes());
                }
                hasher.finish()
            }
            None => 0,
        }
    }
}

/// The world as the player's country knows it: what the rules of the definition read.
struct PlayerData<'a> {
    world: &'a World,
    player: Option<CountryId>,
}

impl PlayerData<'_> {
    fn known<R>(&self, read: impl FnOnce(&KnownData<'_, '_>) -> R) -> Option<R> {
        let truth = WorldData(self.world);
        with_country_view(self.world, self.player?.index(), |view| {
            KnownData::new(view, &truth).ok().map(|known| read(&known))
        })
        .ok()
        .flatten()
    }
}

impl DataSource for PlayerData<'_> {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        self.known(|known| known.read(column, row)).flatten()
    }

    fn moment(&self) -> Moment {
        WorldData(self.world).moment()
    }

    fn event_age(&self, id: &str, table: &'static str, row: u32) -> Option<u64> {
        self.known(|known| known.event_age(id, table, row))
            .flatten()
    }

    fn rows(&self, table: &'static str, limit: usize) -> Vec<u32> {
        self.known(|known| known.rows(table, limit))
            .unwrap_or_default()
    }
}

impl ClientSnapshot {
    fn player_data(&self) -> PlayerData<'_> {
        PlayerData {
            world: &self.published.snapshot,
            player: self.player,
        }
    }
}

impl DataSource for ClientSnapshot {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        WithUi {
            base: &self.player_data(),
            state: &self.state,
        }
        .read(column, row)
    }

    fn moment(&self) -> Moment {
        self.player_data().moment()
    }

    fn event_age(&self, id: &str, table: &'static str, row: u32) -> Option<u64> {
        self.player_data().event_age(id, table, row)
    }

    fn rows(&self, table: &'static str, limit: usize) -> Vec<u32> {
        WithUi {
            base: &self.player_data(),
            state: &self.state,
        }
        .rows(table, limit)
    }
}

impl UiSnapshot for ClientSnapshot {
    fn data(&self) -> &dyn DataSource {
        self
    }
}

/// A list of the snapshot lent to a widget.
struct Lent<'a, T>(&'a T);

impl<T: RowSource> RowSource for Lent<'_, T> {
    fn version(&self) -> u64 {
        self.0.version()
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn cell(&self, row: usize, column: usize, out: &mut String) {
        self.0.cell(row, column, out);
    }

    fn sort_key(&self, row: usize, column: usize) -> SortKey {
        self.0.sort_key(row, column)
    }
}

impl EventSource for Lent<'_, EventList> {
    fn version(&self) -> u64 {
        self.0.version()
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn event(&self, index: usize) -> Option<EventView> {
        self.0.event(index)
    }
}

impl NotificationSource for Lent<'_, NoticeList> {
    fn version(&self) -> u64 {
        self.0.version()
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn notification(&self, index: usize) -> Option<NotificationView> {
        self.0.notification(index)
    }
}

/// The named data sources a definition may ask for: `countries`, `market`, `population`,
/// `classes`, `budget`, `budget_lines`, `speed`, `events` and `notifications`.
pub struct ClientSources;

impl SourceProvider<ClientSnapshot> for ClientSources {
    fn source_kind(&self, name: &str) -> Option<SourceKind> {
        match name {
            "countries" | "market" | "population" | "classes" | "budget" | "budget_lines"
            | "speed" => Some(SourceKind::Rows),
            "events" => Some(SourceKind::Events),
            "notifications" => Some(SourceKind::Notifications),
            _ => None,
        }
    }

    fn rows<'a>(
        &'a self,
        name: &str,
        snapshot: &'a ClientSnapshot,
        _scope: &Scope,
    ) -> Option<Box<dyn RowSource + 'a>> {
        match name {
            "countries" => Some(Box::new(Lent(&snapshot.countries))),
            "speed" => Some(Box::new(Lent(&snapshot.speed))),
            "market" => Some(Box::new(Lent(&snapshot.market))),
            "population" => Some(Box::new(Lent(&snapshot.population))),
            "budget" => Some(Box::new(Lent(&snapshot.budget))),
            "budget_lines" => Some(Box::new(Lent(&snapshot.budget_lines))),
            "classes" => Some(Box::new(Lent(&snapshot.classes))),
            _ => None,
        }
    }

    fn events<'a>(
        &'a self,
        name: &str,
        snapshot: &'a ClientSnapshot,
        _scope: &Scope,
    ) -> Option<Box<dyn EventSource + 'a>> {
        (name == "events").then(|| Box::new(Lent(&snapshot.events)) as Box<dyn EventSource + 'a>)
    }

    fn notifications<'a>(
        &'a self,
        name: &str,
        snapshot: &'a ClientSnapshot,
        _scope: &Scope,
    ) -> Option<Box<dyn NotificationSource + 'a>> {
        (name == "notifications")
            .then(|| Box::new(Lent(&snapshot.notices)) as Box<dyn NotificationSource + 'a>)
    }
}

/// `value` as precisely as the panels show a number: at most one decimal.
pub fn shown_precision(value: Fx) -> Fx {
    Fx::from_raw(value.raw() / 1000 * 1000)
}

/// The engine's resolver of the definition's bindings, with the client's texts answering the
/// bindings of the same name and numbers shown with at most one decimal.
pub struct ClientResolver<'a> {
    /// The bindings of the loaded definition.
    pub inner: &'a ExprResolver<ClientSnapshot>,
    /// The texts the client composes, by binding name.
    pub texts: &'a BTreeMap<&'static str, String>,
}

impl BindingResolver<ClientSnapshot> for ClientResolver<'_> {
    fn lookup(&self, name: &str) -> Option<BindingId> {
        self.inner.lookup(name)
    }

    fn reads(&self, id: BindingId) -> &[ReadSpec] {
        self.inner.reads(id)
    }

    fn eval(&self, id: BindingId, snapshot: &ClientSnapshot, scope: &Scope) -> UiValue {
        if let Some(text) = self
            .inner
            .set()
            .name_of(id)
            .and_then(|name| self.texts.get(name))
        {
            return UiValue::Text(text.clone());
        }
        match self.inner.eval(id, snapshot, scope) {
            UiValue::Fx(value) => UiValue::Fx(shown_precision(value)),
            other => other,
        }
    }

    fn source_kind(&self, name: &str) -> Option<SourceKind> {
        self.inner.source_kind(name)
    }

    fn rows<'a>(
        &'a self,
        name: &str,
        snapshot: &'a ClientSnapshot,
        scope: &Scope,
    ) -> Option<Box<dyn RowSource + 'a>> {
        self.inner.rows(name, snapshot, scope)
    }

    fn events<'a>(
        &'a self,
        name: &str,
        snapshot: &'a ClientSnapshot,
        scope: &Scope,
    ) -> Option<Box<dyn EventSource + 'a>> {
        self.inner.events(name, snapshot, scope)
    }

    fn notifications<'a>(
        &'a self,
        name: &str,
        snapshot: &'a ClientSnapshot,
        scope: &Scope,
    ) -> Option<Box<dyn NotificationSource + 'a>> {
        self.inner.notifications(name, snapshot, scope)
    }
}
