//! Who knows what in the sandbox (ADR-031): the knowledge policy of a country.
//!
//! - A country reads its own row, its provinces and its armies as they are, and
//!   the books it keeps: its opinions, and the constructions, investments and
//!   cooldowns of its provinces and their workplaces.
//! - The market of a province it owns it reads as it is: every column of its
//!   goods, and the workplaces of its provinces. The price of a good of any
//!   other market is news ([`CountryKnowledge::with_economy`]).
//! - The lines of its own treasury and the cohorts of the provinces it owns it
//!   reads as they are, and no other's ([`CountryKnowledge::with_accounts`]). A
//!   province an army of its stands in does not open its cohorts. The AI asks
//!   about neither and is made without them.
//! - It sees the observed columns of what borders on its land and on its armies:
//!   the provinces there and the countries that own them.
//! - A province an army of its own stands in it reads as it reads its own: every
//!   column as it is, the siege included. An army on the march stands nowhere.
//!   Standing there opens no column of the owning country that is not observed
//!   (its tax rate, its stability); the observed ones it sees as above.
//! - Tags, capitals, truces, the kind of a province and which good of which
//!   market a price is of are known to everybody.
//! - Anything else is news: it is as old as it takes to travel to the capital.

use std::collections::BTreeSet;

use parva_sim::ledger::LedgerLineTable;
use parva_sim::{
    CooldownTable, KnowledgePolicy, Observer, ProcessTable, RawRef, RowId, Table, TableTag,
};

use super::commands::id_from_raw;
use super::econ::markets::{MarketMap, NO_MARKET};
use super::econ::tables::{
    CohortTable, MarketGoodId, MarketGoodTable, WorkplaceId, WorkplaceTable,
};
use super::map::MapRoutes;
use super::tables::{
    ArmyId, ArmyTable, CountryId, CountryTable, OpinionTable, ProvinceId, ProvinceTable,
};

/// The live row in slot `row` of `table`.
fn live_at<T: Table>(table: &T, row: u32) -> Option<T::Id> {
    let (generation, live) = table.slot_state(row)?;
    live.then(|| <T::Id as RowId>::new(row, generation))
}

/// What one country knows, on the tick's snapshot.
///
/// The borders and the armies are walked once when it is made, so that asking
/// about a cell is a lookup.
pub struct CountryKnowledge<'a> {
    country: CountryId,
    books: Books<'a>,
    /// What it knows of the economy; `None` knows nothing of it.
    economy: Option<Markets<'a>>,
    /// The accounts it may be asked about; `None` knows nothing of them.
    accounts: Option<Accounts<'a>>,
    routes: &'a MapRoutes,
    /// Province rows an army of its own stands in.
    occupied_provinces: BTreeSet<u32>,
    /// Province rows seen: the borders of its land and of its armies.
    seen_provinces: BTreeSet<u32>,
    /// Country rows seen: the owners of those provinces.
    seen_countries: BTreeSet<u32>,
    /// Country rows that own land next to its land.
    neighbours: BTreeSet<u32>,
}

/// The economy as one country knows it.
struct Markets<'a> {
    map: &'a MarketMap,
    goods: &'a MarketGoodTable,
    workplaces: &'a WorkplaceTable,
    /// Market rows its land lies in.
    own: BTreeSet<u32>,
}

impl Markets<'_> {
    /// The market row of row `row` of `market_good`.
    fn market_of_good(&self, row: u32) -> Option<u32> {
        let market = self.goods.get_market(MarketGoodId::new(row, 0))?;
        Some(market.index())
    }
}

/// The tables of what a country keeps account of.
#[derive(Clone, Copy)]
struct Accounts<'a> {
    lines: &'a LedgerLineTable,
    cohorts: &'a CohortTable,
}

/// The tables that say what is a country's own.
#[derive(Clone, Copy)]
pub struct Books<'a> {
    /// The countries.
    pub countries: &'a CountryTable,
    /// The provinces.
    pub provinces: &'a ProvinceTable,
    /// The armies.
    pub armies: &'a ArmyTable,
    /// The opinions.
    pub opinions: &'a OpinionTable,
    /// The pieces of work under way.
    pub processes: &'a ProcessTable,
    /// The cooldowns.
    pub cooldowns: &'a CooldownTable,
}

impl<'a> CountryKnowledge<'a> {
    /// What the country at `country` knows; `adjacent` lists the provinces that
    /// border each province, by row ([`borders`](super::map::borders)).
    pub fn new(
        country: CountryId,
        adjacent: &[Vec<u32>],
        routes: &'a MapRoutes,
        books: Books<'a>,
    ) -> CountryKnowledge<'a> {
        let borders = |provinces: &[ProvinceId]| -> BTreeSet<u32> {
            provinces
                .iter()
                .filter_map(|province| adjacent.get(province.index() as usize))
                .flatten()
                .copied()
                .collect()
        };
        let owners = |rows: &BTreeSet<u32>| -> BTreeSet<u32> {
            rows.iter()
                .filter_map(|row| books.provinces.get_owner(ProvinceId::new(*row, 0)))
                .filter(|owner| !owner.is_none() && *owner != country)
                .map(RowId::index)
                .collect()
        };
        let mut seen_provinces = borders(books.provinces.by_owner(country));
        let neighbours = owners(&seen_provinces);
        // Where its armies are, a marching one still in the province it left.
        let mut located: Vec<ProvinceId> = Vec::new();
        let mut occupied_provinces = BTreeSet::new();
        for army in books.armies.by_owner(country) {
            let Some(province) = books.armies.get_location(*army) else {
                continue;
            };
            located.push(province);
            // Standing as the battles and sieges have it: not between provinces.
            if books
                .armies
                .get_next_stop(*army)
                .is_some_and(|stop| stop.is_none())
            {
                occupied_provinces.insert(province.index());
            }
        }
        seen_provinces.extend(borders(&located));
        seen_provinces.extend(located.iter().map(|province| province.index()));
        CountryKnowledge {
            country,
            books,
            economy: None,
            accounts: None,
            routes,
            occupied_provinces,
            seen_countries: owners(&seen_provinces),
            seen_provinces,
            neighbours,
        }
    }

    /// With the economy: the markets its land lies in and the workplaces of its
    /// provinces are its to read, and the price of a good of another market is
    /// news from there. Without it the country hears of no market.
    #[must_use]
    pub fn with_economy(
        mut self,
        map: &'a MarketMap,
        goods: &'a MarketGoodTable,
        workplaces: &'a WorkplaceTable,
    ) -> CountryKnowledge<'a> {
        let own = self
            .books
            .provinces
            .by_owner(self.country)
            .iter()
            .filter_map(|province| map.market_of.get(province.index() as usize).copied())
            .filter(|market| *market != NO_MARKET)
            .collect();
        self.economy = Some(Markets {
            map,
            goods,
            workplaces,
            own,
        });
        self
    }

    /// With the accounts: the lines of its treasury and the cohorts of the
    /// provinces it owns are its to read. Without them the country reads no
    /// line and no cohort.
    #[must_use]
    pub fn with_accounts(
        mut self,
        lines: &'a LedgerLineTable,
        cohorts: &'a CohortTable,
    ) -> CountryKnowledge<'a> {
        self.accounts = Some(Accounts { lines, cohorts });
        self
    }

    /// The countries that own land next to its land, by row slot, ascending.
    pub fn neighbours(&self) -> impl Iterator<Item = u32> + '_ {
        self.neighbours.iter().copied()
    }

    fn capital_of(&self, country: u32) -> Option<ProvinceId> {
        self.books
            .countries
            .get_capital(CountryId::new(country, 0))
            .filter(|capital| !capital.is_none())
    }

    fn owns_province(&self, country: u32, raw: u64) -> bool {
        let province: ProvinceId = id_from_raw(raw);
        self.books
            .provinces
            .get_owner(province)
            .is_some_and(|owner| owner.index() == country)
    }

    fn owns_workplace(&self, country: u32, raw: u64) -> bool {
        let workplace: WorkplaceId = id_from_raw(raw);
        self.economy
            .as_ref()
            .and_then(|economy| economy.workplaces.get_province(workplace))
            .is_some_and(|province| self.owns_province(country, province.to_raw()))
    }

    /// Whether row `row` of `ledger_line` is a line of an account of `country`.
    fn owns_line(&self, country: u32, row: u32) -> bool {
        let countries = TableTag::of_table::<CountryTable>().0;
        self.accounts.is_some_and(|accounts| {
            live_at(accounts.lines, row).is_some_and(|line| {
                accounts.lines.get_table(line) == Some(countries)
                    && accounts.lines.get_owner(line).is_some_and(|owner| {
                        id_from_raw::<CountryId>(owner.raw()).index() == country
                    })
            })
        })
    }

    /// Whether the cohort in row `row` lives in a province `country` owns.
    fn owns_cohort(&self, country: u32, row: u32) -> bool {
        self.accounts.is_some_and(|accounts| {
            live_at(accounts.cohorts, row)
                .and_then(|cohort| accounts.cohorts.get_home(cohort))
                .is_some_and(|home| self.owns_province(country, home.to_raw()))
        })
    }

    /// Whether the row `raw` of the table tagged `table`, a province or a
    /// workplace, is on the land of `country`.
    fn owns_site(&self, country: u32, table: u32, raw: u64) -> bool {
        if table == TableTag::of_table::<ProvinceTable>().0 {
            self.owns_province(country, raw)
        } else if table == TableTag::of_table::<WorkplaceTable>().0 {
            self.owns_workplace(country, raw)
        } else {
            false
        }
    }
}

impl KnowledgePolicy for CountryKnowledge<'_> {
    fn owns(&self, observer: Observer, table: &str, row: u32) -> bool {
        let me = CountryId::new(observer.row, 0);
        // Armies, opinions, processes, cooldowns and workplaces are recycled
        // rows: the slot names whichever row is in it now.
        match table {
            // Owning is how the engine hands out a column that is not observed,
            // the besieger among them: the province an army stands in counts as
            // the country's own to read. Its constructions and cooldowns stay
            // with whoever owns the land.
            "province" => {
                self.occupied_provinces.contains(&row)
                    || self
                        .books
                        .provinces
                        .get_owner(ProvinceId::new(row, 0))
                        .is_some_and(|owner| owner.index() == observer.row)
            }
            "army" => self
                .books
                .armies
                .by_owner(me)
                .iter()
                .any(|army: &ArmyId| army.index() == row),
            "opinion" => self
                .books
                .opinions
                .iter_from(me)
                .any(|opinion| opinion.index() == row),
            "process" => live_at(self.books.processes, row).is_some_and(|process| {
                let processes = self.books.processes;
                processes
                    .get_owner_table(process)
                    .zip(processes.get_owner(process))
                    .is_some_and(|(table, raw)| self.owns_site(observer.row, table, raw))
            }),
            "cooldown" => live_at(self.books.cooldowns, row).is_some_and(|cooldown| {
                let cooldowns = self.books.cooldowns;
                let table = cooldowns
                    .get_tagged_key(cooldown)
                    .and_then(|key: RawRef| u32::try_from(key.raw() >> 32).ok());
                table
                    .zip(cooldowns.get_owner(cooldown))
                    .is_some_and(|(table, owner)| self.owns_site(observer.row, table, owner.raw()))
            }),
            // Every column of the goods of a market its land lies in: what is on
            // offer and asked for there is not observed, so this is how it is
            // handed out.
            "market_good" => self.economy.as_ref().is_some_and(|economy| {
                economy
                    .market_of_good(row)
                    .is_some_and(|market| economy.own.contains(&market))
            }),
            "workplace" => self.economy.as_ref().is_some_and(|economy| {
                live_at(economy.workplaces, row)
                    .is_some_and(|workplace| self.owns_workplace(observer.row, workplace.to_raw()))
            }),
            "ledger_line" => self.owns_line(observer.row, row),
            "cohort" => self.owns_cohort(observer.row, row),
            _ => false,
        }
    }

    fn sees(&self, _: Observer, table: &str, row: u32) -> bool {
        match table {
            "province" => self.seen_provinces.contains(&row),
            "country" => self.seen_countries.contains(&row),
            _ => false,
        }
    }

    fn public(&self, table: &str, column: &str) -> bool {
        matches!(
            (table, column),
            ("country", "tag" | "capital" | "truce_until")
                | ("province", "kind")
                | ("market_good", "market" | "good")
        )
    }

    fn delay(&self, observer: Observer, table: &str, row: u32) -> Option<u32> {
        let home = self.capital_of(observer.row)?;
        let about = match table {
            "province" => ProvinceId::new(row, 0),
            "country" => self.capital_of(row)?,
            // News is told between regions and a market is one: any of its
            // provinces speaks for it.
            "market_good" => {
                let economy = self.economy.as_ref()?;
                let market = usize::try_from(economy.market_of_good(row)?).ok()?;
                ProvinceId::new(*economy.map.provinces.get(market)?.first()?, 0)
            }
            _ => return None,
        };
        self.routes.news_days(home.index(), about.index())
    }
}
