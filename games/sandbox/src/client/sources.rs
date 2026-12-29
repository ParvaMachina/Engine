//! The data sources of the data-driven panels: the country table, the events that wait for a
//! choice, the notifications and the state of the speed control.
//!
//! Each holds the texts it shows, already in the player's language, and a version that changes
//! when one of them does.

use std::collections::BTreeMap;

use parva_content::ContentDb;
use parva_det::{Fx, StableHasher};
use parva_l10n::{Arg, Localization};
use parva_sim::PlayerView;
use parva_ui::{EventSource, EventView, NotificationSource, NotificationView, RowSource, SortKey};

use super::strings::{UNKNOWN_MARK, country_name, number, percent, text};
use super::view::{Reported, known_owner};
use crate::sim::tables::{CountryId, CountryTable, ProvinceTable};

/// The columns of the country table: country, age of the news, treasury, tax, stability,
/// provinces and war. The narrow table shows the first three.
pub const COUNTRY_COLUMNS: usize = 7;

/// One row of the country table: what the player's country knows of a country.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountryRow {
    /// The country.
    pub id: CountryId,
    /// Its name.
    pub name: String,
    /// Gold in the treasury, with the age of the news.
    pub treasury: Reported<Fx>,
    /// Tax rate; `None` when it is not known.
    pub tax_rate: Option<Fx>,
    /// Stability; `None` when it is not known.
    pub stability: Option<Fx>,
    /// Provinces it owns, as far as the news of each goes.
    pub provinces: u32,
    /// Whether it is at war, with the age of the news.
    pub at_war: Reported<bool>,
    /// Row of its capital province.
    pub capital: u32,
    tag: u32,
    cells: [String; COUNTRY_COLUMNS],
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

    /// Reads the rows again when `inputs` (a digest of what they come from: the columns, the
    /// day and whose knowledge it is) or `labels` (one of the language and the content)
    /// changed. A row whose country reads as before keeps its texts, and the version changes
    /// only when a row did.
    pub fn refresh(
        &mut self,
        view: &PlayerView<'_>,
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
        let (Ok(countries), Ok(provinces)) = (
            view.subjects::<CountryTable>(),
            view.subjects::<ProvinceTable>(),
        ) else {
            self.clear();
            return;
        };
        let mut owned = BTreeMap::new();
        for owner in provinces.iter().filter_map(|id| known_owner(view, *id)) {
            *owned.entry(owner.index()).or_insert(0u32) += 1;
        }
        let words = Words {
            yes: text(l10n, "war-yes"),
            no: text(l10n, "war-no"),
            now: text(l10n, "news-now"),
        };
        let mut previous = std::mem::take(&mut self.rows).into_iter();
        let mut changed = !same_labels;
        self.rows = countries
            .into_iter()
            .map(|id| {
                let read = CountryRead::new(view, id, owned.get(&id.index()).copied());
                if let Some(row) = previous.next()
                    && same_labels
                    && read.is_shown_by(&row)
                {
                    return row;
                }
                changed = true;
                read.write(l10n, db, &words)
            })
            .collect();
        if changed || previous.next().is_some() {
            self.version += 1;
        }
    }

    /// Takes every row out (no country's knowledge to read them from).
    pub fn clear(&mut self) {
        if !self.rows.is_empty() {
            self.rows.clear();
            self.version += 1;
        }
        self.seen = None;
    }
}

/// The words every row is written with.
struct Words {
    yes: String,
    no: String,
    now: String,
}

/// What the view answers about one country.
struct CountryRead {
    id: CountryId,
    tag: u32,
    capital: u32,
    treasury: Reported<Fx>,
    tax_rate: Option<Fx>,
    stability: Option<Fx>,
    provinces: u32,
    at_war: Reported<bool>,
}

impl CountryRead {
    fn new(view: &PlayerView<'_>, id: CountryId, provinces: Option<u32>) -> CountryRead {
        CountryRead {
            id,
            tag: view
                .read(CountryTable::TAG, id)
                .ok()
                .flatten()
                .unwrap_or_default(),
            capital: view
                .read(CountryTable::CAPITAL, id)
                .ok()
                .flatten()
                .map_or(u32::MAX, |capital| capital.index()),
            treasury: view
                .known(CountryTable::TREASURY, id)
                .map(Reported::from)
                .unwrap_or_default(),
            tax_rate: view.read(CountryTable::TAX_RATE, id).ok().flatten(),
            stability: view.read(CountryTable::STABILITY, id).ok().flatten(),
            provinces: provinces.unwrap_or(0),
            at_war: view
                .known(CountryTable::AT_WAR, id)
                .map(Reported::from)
                .unwrap_or_default(),
        }
    }

    /// The age of the news of the country; `None` when there is none.
    fn news_age(&self) -> Option<u64> {
        self.treasury.value.map(|_| self.treasury.age)
    }

    fn is_shown_by(&self, row: &CountryRow) -> bool {
        row.id == self.id
            && row.tag == self.tag
            && row.capital == self.capital
            && row.treasury == self.treasury
            && row.tax_rate == self.tax_rate
            && row.stability == self.stability
            && row.provinces == self.provinces
            && row.at_war == self.at_war
    }

    fn write(self, l10n: &Localization, db: &ContentDb, words: &Words) -> CountryRow {
        let name = country_name(l10n, db, self.tag);
        let unknown = || UNKNOWN_MARK.to_owned();
        let news = match self.news_age() {
            None => unknown(),
            Some(0) => words.now.clone(),
            Some(age) => {
                let days = i64::try_from(age).unwrap_or(i64::MAX);
                l10n.format("news-days", &[("days", Arg::Int(days))])
            }
        };
        // The column of the news age says how old the values of the row are.
        let treasury = self
            .treasury
            .value
            .map_or_else(unknown, |value| number(l10n, value, 1));
        let war = self.at_war.value.map_or_else(unknown, |at_war| {
            if at_war { &words.yes } else { &words.no }.clone()
        });
        CountryRow {
            id: self.id,
            cells: [
                name.clone(),
                news,
                treasury,
                self.tax_rate
                    .map_or_else(unknown, |rate| percent(l10n, rate)),
                self.stability
                    .map_or_else(unknown, |value| number(l10n, value, 1)),
                l10n.format_int(i64::from(self.provinces)),
                war,
            ],
            name,
            treasury: self.treasury,
            tax_rate: self.tax_rate,
            stability: self.stability,
            provinces: self.provinces,
            at_war: self.at_war,
            capital: self.capital,
            tag: self.tag,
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
        // What is not known sorts below every known value, and no news is the oldest news.
        let value = |value: Option<Fx>| SortKey::Number(value.map_or(i64::MIN, Fx::raw));
        match column {
            0 => SortKey::text(&country.name),
            1 => SortKey::Number(country.treasury.value.map_or(i64::MAX, |_| {
                i64::try_from(country.treasury.age).unwrap_or(i64::MAX)
            })),
            2 => value(country.treasury.value),
            3 => value(country.tax_rate),
            4 => value(country.stability),
            5 => SortKey::Number(i64::from(country.provinces)),
            _ => SortKey::Number(country.at_war.value.map_or(-1, i64::from)),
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
