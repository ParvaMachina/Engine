//! What the market, population and budget panels show: their rows and the words above them,
//! already in the player's language.
//!
//! Everything is read through a [`PlayerView`] (ADR-031). What the player's country does not
//! know reads as `?`, and what is news says how old it is. The one exception is the makeup of a
//! price: [`econ::derivation`] works it out from the world, so it is asked only for a good of a
//! market the country's land lies in, whose columns the country reads as they are.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use parva_content::ContentDb;
use parva_det::Fx;
use parva_l10n::{Arg, Localization};
use parva_map::BakedMap;
use parva_sim::ledger::{LedgerLineTable, Reason};
use parva_sim::{PlayerView, RowId, Snapshot};
use parva_ui::{RowSource, SortKey, TooltipContent};

use super::explain::{price_tooltip, unknown_price_tooltip};
use super::sources::digest;
use super::strings::{
    UNKNOWN_MARK, country_name, good_name, number, percent, plain_number, province_name,
    region_name, stratum_name, text,
};
use super::view::{Reported, known_owner, shown_precision};
use crate::sim::content::KIND_STRATUM;
use crate::sim::econ::markets::{MarketMap, NO_MARKET};
use crate::sim::econ::tables::{CohortTable, MarketGoodId, MarketGoodTable, WorkplaceTable};
use crate::sim::econ::{self, CONSTRUCTION, EVENT, SPENDING, TAX, UPKEEP};
use crate::sim::tables::{CountryId, CountryTable, ProvinceId, ProvinceTable};

/// One row of a panel's table: what each cell reads and how it sorts.
#[derive(Clone, Debug)]
pub struct TableRow {
    /// The cells, left to right.
    pub cells: Vec<String>,
    keys: Vec<SortKey>,
}

/// The rows of one of the panels' tables.
#[derive(Clone, Debug, Default)]
pub struct TableRows {
    rows: Vec<TableRow>,
    version: u64,
}

impl TableRows {
    /// Replaces the rows; the version changes only when one of them did.
    pub fn set(&mut self, rows: Vec<TableRow>) {
        let version = digest(&rows);
        if self.version != version {
            self.version = version;
            self.rows = rows;
        }
    }

    /// The rows, in source order.
    pub fn rows(&self) -> &[TableRow] {
        &self.rows
    }
}

impl RowSource for TableRows {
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
        self.rows
            .get(row)
            .and_then(|row| row.keys.get(column))
            .cloned()
            .unwrap_or(SortKey::Number(0))
    }
}

/// A cell and its sort key.
type Cell = (String, SortKey);

fn row(cells: impl IntoIterator<Item = Cell>) -> TableRow {
    let (cells, keys) = cells.into_iter().unzip();
    TableRow { cells, keys }
}

fn words(value: String) -> Cell {
    let key = SortKey::text(&value);
    (value, key)
}

/// A value in words; what is not known is `?` and sorts below every known value.
fn known(value: Option<Fx>, write: impl FnOnce(Fx) -> String) -> Cell {
    value.map_or_else(
        || (UNKNOWN_MARK.to_owned(), SortKey::Number(i64::MIN)),
        |value| (write(value), SortKey::Number(value.raw())),
    )
}

/// The age of news in the words of the tables; no news is the oldest news.
fn news(l10n: &Localization, age: Option<u64>) -> Cell {
    match age {
        None => (UNKNOWN_MARK.to_owned(), SortKey::Number(i64::MAX)),
        Some(0) => (text(l10n, "news-now"), SortKey::Number(0)),
        Some(age) => {
            let days = i64::try_from(age).unwrap_or(i64::MAX);
            (
                l10n.format("news-days", &[("days", Arg::Int(days))]),
                SortKey::Number(days),
            )
        }
    }
}

/// `value` without digits after the point.
fn whole(l10n: &Localization, value: Fx) -> String {
    number(l10n, value, 0)
}

/// A report read from a view: nothing when the read is refused.
fn report<T: Clone + Default, E>(read: Result<parva_sim::Known<T>, E>) -> Reported<T> {
    read.map(Reported::from).unwrap_or_default()
}

fn name_of(l10n: &Localization, db: &ContentDb, view: &PlayerView<'_>, id: CountryId) -> String {
    view.read(CountryTable::TAG, id)
        .ok()
        .flatten()
        .map_or_else(String::new, |tag| country_name(l10n, db, tag))
}

/// What the three panels are read from.
pub struct PanelQuery<'a> {
    /// The messages.
    pub l10n: &'a Localization,
    /// The content.
    pub db: &'a ContentDb,
    /// The map.
    pub map: &'a BakedMap,
    /// What the player's country knows.
    pub view: &'a PlayerView<'a>,
}

/// The market panel: the goods of one market.
#[derive(Clone, Debug, Default)]
pub struct MarketPanel {
    /// Which market.
    pub title: String,
    /// How old the prices are.
    pub news: String,
    /// What the columns and the tooltips of the market can tell.
    pub note: String,
    /// One row per good, in the order of the content: good, price, supply and demand.
    pub rows: Vec<TableRow>,
    /// The makeup of the price of each row, in the same order.
    pub tooltips: Vec<Arc<TooltipContent>>,
    /// The rows of `market_good` behind the rows, in the same order.
    pub goods: Vec<u32>,
}

/// The market of the province in row `province`, when it is in one.
pub fn market_of(view: &PlayerView<'_>, province: u32) -> Option<u32> {
    let map = view.resource::<MarketMap>().ok()?;
    let market = *map.market_of.get(usize::try_from(province).ok()?)?;
    (market != NO_MARKET).then_some(market)
}

/// What the panel shows of the market in row `market`. The makeup of the prices is worked out
/// from `world`, for the player's own markets only.
pub fn market_panel(query: &PanelQuery<'_>, world: &Snapshot, market: Option<u32>) -> MarketPanel {
    let PanelQuery {
        l10n,
        db,
        map,
        view,
    } = *query;
    let none = || MarketPanel {
        title: text(l10n, "market-none"),
        ..MarketPanel::default()
    };
    let (Some(market), Ok(markets), Ok(ids)) = (
        market,
        view.resource::<MarketMap>(),
        view.subjects::<MarketGoodTable>(),
    ) else {
        return none();
    };
    let Some(region) = usize::try_from(market)
        .ok()
        .and_then(|market| markets.regions.get(market))
    else {
        return none();
    };
    let region = map
        .geography()
        .regions()
        .iter()
        .find(|candidate| candidate.id.0 == *region)
        .map_or_else(String::new, |region| region_name(l10n, &region.key));
    let mut panel = MarketPanel {
        title: l10n.format("market-title", &[("region", Arg::Text(region))]),
        ..MarketPanel::default()
    };
    let mut goods: Vec<(u32, MarketGoodId)> = ids
        .into_iter()
        .filter(|id| {
            view.read(MarketGoodTable::MARKET, *id)
                .ok()
                .flatten()
                .is_some_and(|of| of.index() == market)
        })
        .filter_map(|id| {
            let good = view.read(MarketGoodTable::GOOD, id).ok().flatten()?;
            Some((good, id))
        })
        .collect();
    goods.sort_unstable_by_key(|(good, _)| *good);
    // A market is the player's own or not as a whole: what only its own tell, and what the
    // rows explain, is said accordingly.
    let own = goods
        .iter()
        .any(|(_, id)| view.owns::<MarketGoodTable>(*id));
    panel.note = text(
        l10n,
        if own {
            "market-note"
        } else {
            "market-note-abroad"
        },
    );
    let mut oldest = None;
    for (good, id) in goods {
        let name = good_name(l10n, db, good);
        let price: Reported<Fx> = report(view.known(MarketGoodTable::PRICE, id));
        if price.value.is_some() {
            oldest = oldest.max(Some(price.age));
        }
        // Not observed: read only in a market the country's land lies in.
        let amount = |column| view.read(column, id).ok().flatten();
        panel.rows.push(row([
            words(name.clone()),
            known(price.value, |price| number(l10n, price, 2)),
            known(amount(MarketGoodTable::SUPPLY), |value| {
                number(l10n, value, 1)
            }),
            known(amount(MarketGoodTable::DEMAND), |value| {
                number(l10n, value, 1)
            }),
        ]));
        let makeup = view
            .owns::<MarketGoodTable>(id)
            .then(|| econ::derivation(world, "market_good", "price", id.index()))
            .flatten();
        panel.tooltips.push(Arc::new(makeup.map_or_else(
            || unknown_price_tooltip(l10n, &name),
            |tree| price_tooltip(l10n, db, &name, &tree),
        )));
        panel.goods.push(id.index());
    }
    panel.news = match oldest {
        None => text(l10n, "market-news-unknown"),
        Some(0) => text(l10n, "market-news-now"),
        Some(age) => l10n.format(
            "market-news-old",
            &[("days", Arg::Int(i64::try_from(age).unwrap_or(i64::MAX)))],
        ),
    };
    panel
}

/// The population panel: the provinces of one country.
#[derive(Clone, Debug, Default)]
pub struct PopulationPanel {
    /// The country and its people.
    pub title: String,
    /// Those at work, and what share of the people they are.
    pub work: String,
    /// One row per province the player knows the country to hold: province, people in
    /// thousands, age of the news and the share of its people at work.
    pub rows: Vec<TableRow>,
    /// One row per stratum of the content: stratum, people in thousands, share of their needs
    /// met in the last turn of their markets and gold they hold. Known of the player's own
    /// country only.
    pub classes: Vec<TableRow>,
}

/// The provinces the player's country knows `subject` to hold.
fn provinces_of(view: &PlayerView<'_>, subject: CountryId) -> Vec<ProvinceId> {
    view.subjects::<ProvinceTable>()
        .unwrap_or_default()
        .into_iter()
        .filter(|id| known_owner(view, *id) == Some(subject))
        .collect()
}

/// Those at work in the workplaces of `province`, in thousands; `None` where the player's
/// country does not read them, which is on land that is not its own.
fn workers(view: &PlayerView<'_>, province: ProvinceId) -> Option<Fx> {
    if !view.owns::<ProvinceTable>(province) {
        return None;
    }
    let workplaces = view.owned_by(WorkplaceTable::BY_PROVINCE, province).ok()?;
    Some(
        workplaces
            .iter()
            .filter_map(|id| view.read(WorkplaceTable::WORKERS, *id).ok().flatten())
            .sum(),
    )
}

/// The cohorts of one stratum in all of a country's provinces.
#[derive(Clone, Copy, Default)]
struct Stratum {
    people: Fx,
    /// The sum of each cohort's size times the share of its needs met.
    met: Fx,
    wealth: Fx,
}

/// What the panel shows of the strata of the provinces `own`; with `None`, of a country whose
/// strata the player's does not know.
fn classes(query: &PanelQuery<'_>, own: Option<&[ProvinceId]>) -> Vec<TableRow> {
    let PanelQuery { l10n, db, view, .. } = *query;
    let sums = own.map(|provinces| {
        let mut sums: BTreeMap<u32, Stratum> = BTreeMap::new();
        for province in provinces {
            let cohorts = view
                .owned_by(CohortTable::BY_HOME, *province)
                .unwrap_or_default();
            for id in cohorts {
                let (Ok(Some(stratum)), Ok(Some(size)), Ok(Some(met)), Ok(Some(wealth))) = (
                    view.read(CohortTable::STRATUM, id),
                    view.read(CohortTable::SIZE, id),
                    view.read(CohortTable::NEEDS_MET, id),
                    view.read(CohortTable::WEALTH, id),
                ) else {
                    continue;
                };
                let sum = sums.entry(stratum).or_default();
                sum.people += size;
                sum.met += size * met;
                sum.wealth += wealth;
            }
        }
        sums
    });
    let strata = db.kind(KIND_STRATUM).map_or(0, |strata| strata.len());
    (0..u32::try_from(strata).unwrap_or(0))
        .map(|index| {
            let sum = sums
                .as_ref()
                .map(|sums| sums.get(&index).copied().unwrap_or_default());
            let met = sum
                .filter(|sum| sum.people > Fx::ZERO)
                .map(|sum| sum.met / sum.people);
            row([
                words(stratum_name(l10n, db, index)),
                known(sum.map(|sum| sum.people), |value| whole(l10n, value)),
                known(met, |share| percent(l10n, share)),
                known(sum.map(|sum| sum.wealth), |value| number(l10n, value, 1)),
            ])
        })
        .collect()
}

/// What the panel shows of the people of `subject`.
pub fn population_panel(query: &PanelQuery<'_>, subject: CountryId) -> PopulationPanel {
    let PanelQuery {
        l10n,
        db,
        map,
        view,
    } = *query;
    let mut people = Some(Fx::ZERO);
    let mut oldest = 0;
    let mut work = Some(Fx::ZERO);
    let mut listed: Vec<(Fx, TableRow)> = Vec::new();
    // An army abroad reads its province as its own; the work of a country is counted only
    // for the player's.
    let player = view.observer().row == subject.index();
    let provinces = provinces_of(view, subject);
    let classes = classes(query, player.then_some(provinces.as_slice()));
    for province in provinces {
        let population: Reported<Fx> = report(view.known(ProvinceTable::POPULATION, province));
        let age = population.value.map(|_| population.age);
        oldest = oldest.max(age.unwrap_or(0));
        people = people.zip(population.value).map(|(sum, value)| sum + value);
        let here = player.then(|| workers(view, province)).flatten();
        work = work.zip(here).map(|(sum, here)| sum + here);
        let share = here
            .zip(population.value)
            .filter(|(_, people)| *people > Fx::ZERO)
            .map(|(here, people)| here / people);
        let name = map
            .graph()
            .provinces()
            .get(province.index() as usize)
            .map_or_else(String::new, |info| province_name(l10n, &info.key));
        listed.push((
            population.value.unwrap_or(Fx::ZERO),
            row([
                words(name),
                known(population.value, |value| whole(l10n, value)),
                news(l10n, age),
                known(share, |share| percent(l10n, share)),
            ]),
        ));
    }
    // The most people first, until the player sorts otherwise.
    listed.sort_by_key(|(people, _)| std::cmp::Reverse(*people));
    let work = work
        .zip(people)
        .filter(|(_, people)| *people > Fx::ZERO)
        .map_or_else(
            || text(l10n, "population-work-unknown"),
            |(workers, people)| {
                l10n.format(
                    "population-work",
                    &[
                        ("work", Arg::Text(whole(l10n, workers))),
                        ("share", Arg::Text(percent(l10n, workers / people))),
                    ],
                )
            },
        );
    let people = people.map_or_else(
        || UNKNOWN_MARK.to_owned(),
        |value| {
            let written = l10n.format(
                "population-thousands",
                &[("value", Arg::Text(whole(l10n, value)))],
            );
            super::strings::aged(l10n, written, oldest)
        },
    );
    let title = l10n.format(
        "population-title",
        &[
            ("country", Arg::Text(name_of(l10n, db, view, subject))),
            ("people", Arg::Text(people)),
        ],
    );
    PopulationPanel {
        title,
        work,
        rows: listed.into_iter().map(|(_, row)| row).collect(),
        classes,
    }
}

/// The budget panel of one country.
#[derive(Clone, Debug, Default)]
pub struct BudgetPanel {
    /// The country.
    pub title: String,
    /// One row per line: what, its value and the age of the news.
    pub rows: Vec<TableRow>,
    /// The income and expenses of the treasury: what, this month and last month. Known of the
    /// player's own country only.
    pub lines: Vec<TableRow>,
}

/// The lines of a treasury the panel lists: the balance each month began with and every
/// reason the sandbox posts to a treasury under.
const TREASURY_LINES: [(&str, Reason); 6] = [
    ("budget-line-opening", Reason::OPENING),
    ("budget-line-tax", TAX),
    ("budget-line-upkeep", UPKEEP),
    ("budget-line-spending", SPENDING),
    ("budget-line-construction", CONSTRUCTION),
    ("budget-line-event", EVENT),
];

/// This month and last month of each line of the treasury of `subject`, by the key of its
/// reason; `None` when `subject` is not the player's country, whose view reads no other's.
fn treasury_lines(view: &PlayerView<'_>, subject: CountryId) -> Option<BTreeMap<u32, (Fx, Fx)>> {
    if view.observer().row != subject.index() {
        return None;
    }
    let mut lines = BTreeMap::new();
    for id in view.owned::<LedgerLineTable>().ok()? {
        let entry = view.read(LedgerLineTable::ENTRY, id).ok().flatten()?;
        let current = view.read(LedgerLineTable::CURRENT, id).ok().flatten()?;
        let previous = view.read(LedgerLineTable::PREVIOUS, id).ok().flatten()?;
        // The index half of the entry of a line is the key of its reason.
        lines.insert(entry.index(), (current, previous));
    }
    Some(lines)
}

/// What the panel shows of the money of `subject`. `efficiency` is the tax efficiency of the
/// player's own country; of another it is not known.
pub fn budget_panel(
    query: &PanelQuery<'_>,
    subject: CountryId,
    efficiency: Option<Fx>,
) -> BudgetPanel {
    let PanelQuery { l10n, db, view, .. } = *query;
    let live = |value: Option<Fx>| value.map(|_| 0);
    let tax_rate = view.read(CountryTable::TAX_RATE, subject).ok().flatten();
    let stability = view.read(CountryTable::STABILITY, subject).ok().flatten();
    let treasury: Reported<Fx> = report(view.known(CountryTable::TREASURY, subject));
    let army: Reported<Fx> = report(view.known(CountryTable::ARMY_STRENGTH, subject));
    let at_war: Reported<bool> = report(view.known(CountryTable::AT_WAR, subject));
    let mut owners = BTreeSet::new();
    let mut oldest = 0;
    for province in view.subjects::<ProvinceTable>().unwrap_or_default() {
        let owner: Reported<CountryId> = report(view.known(ProvinceTable::OWNER, province));
        if owner.value == Some(subject) {
            owners.insert(province.index());
            oldest = oldest.max(owner.age);
        }
    }
    let provinces = i64::try_from(owners.len()).unwrap_or(i64::MAX);
    let line = |key: &str, value: Cell, age: Option<u64>| {
        row([words(text(l10n, key)), value, news(l10n, age)])
    };
    let war = at_war.value.map_or_else(
        || (UNKNOWN_MARK.to_owned(), SortKey::Number(-1)),
        |war| {
            let word = text(l10n, if war { "war-yes" } else { "war-no" });
            (word, SortKey::Number(i64::from(war)))
        },
    );
    let money = |value| plain_number(l10n, shown_precision(value));
    let rows = vec![
        line(
            "budget-treasury",
            known(treasury.value, money),
            treasury.value.map(|_| treasury.age),
        ),
        line(
            "budget-tax-rate",
            known(tax_rate, |rate| percent(l10n, rate)),
            live(tax_rate),
        ),
        line(
            "budget-efficiency",
            known(efficiency, |share| {
                super::strings::signed_percent(l10n, share)
            }),
            live(efficiency),
        ),
        line(
            "budget-stability",
            known(stability, |value| number(l10n, value, 1)),
            live(stability),
        ),
        line(
            "budget-army",
            known(army.value, |value| number(l10n, value, 1)),
            army.value.map(|_| army.age),
        ),
        line("budget-war", war, at_war.value.map(|_| at_war.age)),
        line(
            "budget-provinces",
            (l10n.format_int(provinces), SortKey::Number(provinces)),
            Some(oldest),
        ),
    ];
    let posted = treasury_lines(view, subject);
    let lines = TREASURY_LINES
        .iter()
        .map(|(key, reason)| {
            // Nothing was ever posted under a reason that has no line: that is zero.
            let line = posted
                .as_ref()
                .map(|posted| posted.get(&reason.key()).copied().unwrap_or_default());
            let amount = |value| number(l10n, value, 1);
            row([
                words(text(l10n, key)),
                known(line.map(|(current, _)| current), amount),
                known(line.map(|(_, previous)| previous), amount),
            ])
        })
        .collect();
    BudgetPanel {
        lines,
        title: l10n.format(
            "budget-title",
            &[("country", Arg::Text(name_of(l10n, db, view, subject)))],
        ),
        rows,
    }
}
