//! The data sources of the data-driven panels: the country table, the events that wait for a
//! choice, the notifications and the state of the speed control.
//!
//! Each holds the texts it shows, already in the player's language, and a version that changes
//! when one of them does.

use parva_content::ContentDb;
use parva_det::{Fx, StableHasher};
use parva_l10n::Localization;
use parva_sim::Snapshot;
use parva_ui::{EventSource, EventView, NotificationSource, NotificationView, RowSource, SortKey};

use super::strings::{country_name, number, percent, text};
use crate::sim::tables::{CountryId, CountryTable, ProvinceTable};

/// One row of the country table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountryRow {
    /// The country.
    pub id: CountryId,
    /// Its name.
    pub name: String,
    /// Gold in the treasury.
    pub treasury: Fx,
    /// Tax rate.
    pub tax_rate: Fx,
    /// Stability.
    pub stability: Fx,
    /// Provinces owned.
    pub provinces: u32,
    /// Whether it is at war.
    pub at_war: bool,
    /// Row of its capital province.
    pub capital: u32,
    tag: u32,
    cells: [String; 6],
}

/// The rows of the country table and what they were read from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CountryRows {
    rows: Vec<CountryRow>,
    version: u64,
    seen: Option<(u64, u64)>,
}

impl CountryRows {
    /// The row at `index` in the source.
    pub fn row(&self, index: usize) -> Option<&CountryRow> {
        self.rows.get(index)
    }

    /// Reads the rows again when `inputs` (a digest of the columns they come from) or `labels`
    /// (one of the language and the content) changed. A row whose country reads as before keeps
    /// its texts, and the version changes only when a row did.
    pub fn refresh(
        &mut self,
        snapshot: &Snapshot,
        l10n: &Localization,
        db: &ContentDb,
        labels: u64,
        inputs: u64,
    ) {
        if self.seen == Some((labels, inputs)) {
            return;
        }
        let same_labels = self.seen.is_some_and(|(seen, _)| seen == labels);
        self.seen = Some((labels, inputs));
        let (Some(countries), Some(provinces)) = (
            snapshot.table::<CountryTable>(),
            snapshot.table::<ProvinceTable>(),
        ) else {
            self.rows.clear();
            self.version += 1;
            return;
        };
        let yes = text(l10n, "war-yes");
        let no = text(l10n, "war-no");
        let mut previous = std::mem::take(&mut self.rows).into_iter();
        let mut changed = !same_labels;
        self.rows = countries
            .ids()
            .filter_map(|id| countries.get(id).map(|country| (id, country)))
            .map(|(id, country)| {
                let owned = u32::try_from(provinces.by_owner(id).len()).unwrap_or(u32::MAX);
                if let Some(row) = previous.next()
                    && same_labels
                    && row.id == id
                    && row.tag == country.tag
                    && row.treasury == country.treasury
                    && row.tax_rate == country.tax_rate
                    && row.stability == country.stability
                    && row.provinces == owned
                    && row.at_war == country.at_war
                    && row.capital == country.capital.index()
                {
                    return row;
                }
                changed = true;
                let name = country_name(l10n, db, country.tag);
                CountryRow {
                    id,
                    cells: [
                        name.clone(),
                        number(l10n, country.treasury, 1),
                        percent(l10n, country.tax_rate),
                        number(l10n, country.stability, 1),
                        l10n.format_int(i64::from(owned)),
                        if country.at_war { &yes } else { &no }.clone(),
                    ],
                    name,
                    treasury: country.treasury,
                    tax_rate: country.tax_rate,
                    stability: country.stability,
                    provinces: owned,
                    at_war: country.at_war,
                    capital: country.capital.index(),
                    tag: country.tag,
                }
            })
            .collect();
        if changed || previous.next().is_some() {
            self.version += 1;
        }
    }
}

impl RowSource for CountryRows {
    fn version(&self) -> u64 {
        self.version
    }

    fn len(&self) -> usize {
        self.rows.len()
    }

    fn cell(&self, row: usize, column: usize, out: &mut String) {
        if let Some(cell) = self.rows.get(row).and_then(|row| row.cells.get(column)) {
            out.push_str(cell);
        }
    }

    fn sort_key(&self, row: usize, column: usize) -> SortKey {
        let Some(country) = self.rows.get(row) else {
            return SortKey::Number(0);
        };
        match column {
            0 => SortKey::text(&country.name),
            1 => SortKey::Number(country.treasury.raw()),
            2 => SortKey::Number(country.tax_rate.raw()),
            3 => SortKey::Number(country.stability.raw()),
            4 => SortKey::Number(i64::from(country.provinces)),
            _ => SortKey::Number(i64::from(country.at_war)),
        }
    }
}

/// A digest of anything that prints, used as the version of a list built from scratch.
pub fn digest(value: &impl std::fmt::Debug) -> u64 {
    let mut hasher = StableHasher::new();
    hasher.write(format!("{value:?}").as_bytes());
    hasher.finish()
}

/// The events that wait for the player's choice, oldest first.
#[derive(Clone, Debug, Default)]
pub struct EventList {
    events: Vec<EventView>,
    version: u64,
}

impl EventList {
    /// Replaces the events; the version changes only when one of them did.
    pub fn set(&mut self, events: Vec<EventView>) {
        if self.events != events {
            self.version = digest(&events);
            self.events = events;
        }
    }

    /// The events shown.
    pub fn events(&self) -> &[EventView] {
        &self.events
    }
}

impl EventSource for EventList {
    fn version(&self) -> u64 {
        self.version
    }

    fn len(&self) -> usize {
        self.events.len()
    }

    fn event(&self, index: usize) -> Option<EventView> {
        self.events.get(index).cloned()
    }
}

/// The notification history, oldest first.
#[derive(Clone, Debug, Default)]
pub struct NoticeList {
    notices: Vec<NotificationView>,
    version: u64,
}

impl NoticeList {
    /// Replaces the notifications; the version changes only when one of them did.
    pub fn set(&mut self, notices: Vec<NotificationView>) {
        if self.notices != notices {
            self.version = digest(&notices);
            self.notices = notices;
        }
    }

    /// The notifications shown, oldest first.
    pub fn notices(&self) -> &[NotificationView] {
        &self.notices
    }
}

impl NotificationSource for NoticeList {
    fn version(&self) -> u64 {
        self.version
    }

    fn len(&self) -> usize {
        self.notices.len()
    }

    fn notification(&self, index: usize) -> Option<NotificationView> {
        self.notices.get(index).cloned()
    }
}

/// The speed control's state as one row: whether the game is paused (`1`) and the level.
#[derive(Clone, Copy, Debug, Default)]
pub struct SpeedRow {
    /// Whether the game is paused.
    pub paused: bool,
    /// The level shown as chosen.
    pub level: u8,
}

impl RowSource for SpeedRow {
    fn version(&self) -> u64 {
        u64::from(self.level) * 2 + u64::from(self.paused)
    }

    fn len(&self) -> usize {
        1
    }

    fn cell(&self, _row: usize, column: usize, out: &mut String) {
        match column {
            0 => out.push(if self.paused { '1' } else { '0' }),
            1 => out.push_str(&self.level.to_string()),
            _ => {}
        }
    }

    fn sort_key(&self, _row: usize, _column: usize) -> SortKey {
        SortKey::Number(0)
    }
}
