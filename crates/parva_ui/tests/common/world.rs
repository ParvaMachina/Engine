//! A small simulation stand-in for the definition tests: a snapshot with column and row
//! versions, a resolver that counts its evaluations, and the data sources widgets read.
#![allow(dead_code)]

use std::cell::Cell;
use std::collections::BTreeMap;

use parva_l10n::{Locale, Localization};
use parva_ui::{
    BindingId, BindingResolver, ColumnKey, ColumnVersion, EventSource, EventView,
    NotificationSource, NotificationView, ReadSpec, RowSource, Scope, Snapshot, SortKey,
    SourceKind, UiValue,
};

pub const COL_NAME: ColumnKey = ColumnKey(1);
pub const COL_DEV: ColumnKey = ColumnKey(2);
pub const COL_COUNT: ColumnKey = ColumnKey(3);
pub const COL_ITEM: ColumnKey = ColumnKey(4);
pub const COL_FLAG: ColumnKey = ColumnKey(5);

/// Column and row versions plus the values; a write bumps both the column and the row.
#[derive(Default)]
pub struct World {
    columns: BTreeMap<u32, u64>,
    rows: BTreeMap<(u32, u32), u64>,
    values: BTreeMap<(u32, u32), i64>,
    pub people_rows: Vec<[String; 2]>,
    pub people_version: u64,
    pub events: Vec<EventView>,
    pub events_version: u64,
    pub notifications: Vec<NotificationView>,
    pub notifications_version: u64,
}

impl World {
    pub fn write(&mut self, column: ColumnKey, row: u32, value: i64) {
        *self.columns.entry(column.0).or_default() += 1;
        *self.rows.entry((column.0, row)).or_default() += 1;
        self.values.insert((column.0, row), value);
    }

    pub fn value(&self, column: ColumnKey, row: u32) -> i64 {
        self.values.get(&(column.0, row)).copied().unwrap_or(0)
    }
}

impl Snapshot for World {
    fn column_version(&self, column: ColumnKey) -> ColumnVersion {
        self.columns.get(&column.0).copied().unwrap_or(0)
    }

    fn row_version(&self, column: ColumnKey, row: u32) -> ColumnVersion {
        self.rows.get(&(column.0, row)).copied().unwrap_or(0)
    }
}

const NAMES: [&str; 6] = [
    "province.name",
    "province.dev",
    "count.items",
    "item.value",
    "flag.on",
    "ui.always",
];

/// Names the test definitions use. Every `eval` is counted.
pub struct Resolver {
    pub evals: Cell<u32>,
    reads: Vec<Vec<ReadSpec>>,
}

impl Default for Resolver {
    fn default() -> Self {
        Self {
            evals: Cell::new(0),
            reads: vec![
                vec![ReadSpec::scoped(COL_NAME, "province")],
                vec![ReadSpec::scoped(COL_DEV, "province")],
                vec![ReadSpec::column(COL_COUNT)],
                vec![ReadSpec::scoped(COL_ITEM, "item")],
                vec![ReadSpec::column(COL_FLAG)],
                vec![],
            ],
        }
    }
}

struct PeopleRef<'a>(&'a World);

impl RowSource for PeopleRef<'_> {
    fn version(&self) -> u64 {
        self.0.people_version
    }
    fn len(&self) -> usize {
        self.0.people_rows.len()
    }
    fn cell(&self, row: usize, column: usize, out: &mut String) {
        out.push_str(&self.0.people_rows[row][column]);
    }
    fn sort_key(&self, row: usize, column: usize) -> SortKey {
        SortKey::text(&self.0.people_rows[row][column])
    }
}

struct EventsRef<'a>(&'a World);

impl EventSource for EventsRef<'_> {
    fn version(&self) -> u64 {
        self.0.events_version
    }
    fn len(&self) -> usize {
        self.0.events.len()
    }
    fn event(&self, index: usize) -> Option<EventView> {
        self.0.events.get(index).cloned()
    }
}

struct NotificationsRef<'a>(&'a World);

impl NotificationSource for NotificationsRef<'_> {
    fn version(&self) -> u64 {
        self.0.notifications_version
    }
    fn len(&self) -> usize {
        self.0.notifications.len()
    }
    fn notification(&self, index: usize) -> Option<NotificationView> {
        self.0.notifications.get(index).cloned()
    }
}

impl BindingResolver<World> for Resolver {
    fn lookup(&self, name: &str) -> Option<BindingId> {
        NAMES
            .iter()
            .position(|known| *known == name)
            .map(|index| BindingId(index as u32))
    }

    fn reads(&self, id: BindingId) -> &[ReadSpec] {
        &self.reads[id.0 as usize]
    }

    fn eval(&self, id: BindingId, world: &World, scope: &Scope) -> UiValue {
        self.evals.set(self.evals.get() + 1);
        let row = |name: &str| scope.get(name).unwrap_or(0);
        match id.0 {
            0 => UiValue::Text(format!("P{}", world.value(COL_NAME, row("province")))),
            1 => UiValue::Int(world.value(COL_DEV, row("province"))),
            2 => UiValue::Int(world.value(COL_COUNT, 0)),
            3 => UiValue::Int(world.value(COL_ITEM, row("item"))),
            4 => UiValue::Bool(world.value(COL_FLAG, 0) != 0),
            _ => UiValue::Bool(true),
        }
    }

    fn source_kind(&self, name: &str) -> Option<SourceKind> {
        match name {
            "people" => Some(SourceKind::Rows),
            "pending" => Some(SourceKind::Events),
            "history" => Some(SourceKind::Notifications),
            _ => None,
        }
    }

    fn rows<'a>(
        &'a self,
        name: &str,
        world: &'a World,
        _: &Scope,
    ) -> Option<Box<dyn RowSource + 'a>> {
        (name == "people").then(|| Box::new(PeopleRef(world)) as Box<dyn RowSource + 'a>)
    }

    fn events<'a>(
        &'a self,
        name: &str,
        world: &'a World,
        _: &Scope,
    ) -> Option<Box<dyn EventSource + 'a>> {
        (name == "pending").then(|| Box::new(EventsRef(world)) as Box<dyn EventSource + 'a>)
    }

    fn notifications<'a>(
        &'a self,
        name: &str,
        world: &'a World,
        _: &Scope,
    ) -> Option<Box<dyn NotificationSource + 'a>> {
        (name == "history")
            .then(|| Box::new(NotificationsRef(world)) as Box<dyn NotificationSource + 'a>)
    }
}

pub const EN: &str = "
province-title = Province { $name }
province-dev = Development { $dev }
greeting = Hello [b]{ $name }[/b]
hint-title = Hint
hint-body = Click to { $name }
col-name = Name
col-group = Group
";

pub const TR: &str = "
province-dev = Gelişme { $dev }
col-name = Ad
";

/// An English localization with the test messages; `tr` is requested when `turkish` is set.
pub fn l10n(turkish: bool) -> Localization {
    let en = Locale::parse("en").expect("locale");
    let tr = Locale::parse("tr").expect("locale");
    let requested = if turkish {
        vec![tr.clone()]
    } else {
        Vec::new()
    };
    let mut l10n = Localization::new(en.clone(), &requested);
    assert!(l10n.add_source(&en, "base", "en.ftl", EN).is_empty());
    assert!(l10n.add_source(&tr, "base", "tr.ftl", TR).is_empty());
    l10n
}
