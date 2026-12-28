//! Who knows what in the sandbox (ADR-031): the knowledge policy of a country.
//!
//! - A country reads its own row, its provinces and its armies as they are, and
//!   the books it keeps: its opinions, and the constructions and cooldowns of
//!   its provinces.
//! - It sees the observed columns of what borders on its land and on its armies:
//!   the provinces there and the countries that own them.
//! - A province an army of its own stands in it reads as it reads its own: every
//!   column as it is, the siege included. An army on the march stands nowhere.
//!   Standing there opens no column of the owning country that is not observed
//!   (its tax rate, its stability); the observed ones it sees as above.
//! - Tags, capitals, truces and the kind of a province are known to everybody.
//! - Anything else is news: it is as old as it takes to travel to the capital.

use std::collections::BTreeSet;

use parva_sim::{
    CooldownTable, KnowledgePolicy, Observer, ProcessTable, RawRef, RowId, Table, TableTag,
};

use super::commands::id_from_raw;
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
    books: Books<'a>,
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
            books,
            routes,
            occupied_provinces,
            seen_countries: owners(&seen_provinces),
            seen_provinces,
            neighbours,
        }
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
}

impl KnowledgePolicy for CountryKnowledge<'_> {
    fn owns(&self, observer: Observer, table: &str, row: u32) -> bool {
        let me = CountryId::new(observer.row, 0);
        let province_tag = TableTag::of_table::<ProvinceTable>();
        // Armies, opinions, processes and cooldowns are recycled rows: the slot
        // names whichever row is in it now.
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
                self.books.processes.get_owner_table(process) == Some(province_tag.0)
                    && self
                        .books
                        .processes
                        .get_owner(process)
                        .is_some_and(|raw| self.owns_province(observer.row, raw))
            }),
            "cooldown" => live_at(self.books.cooldowns, row).is_some_and(|cooldown| {
                self.books
                    .cooldowns
                    .get_tagged_key(cooldown)
                    .is_some_and(|key: RawRef| key.raw() >> 32 == u64::from(province_tag.0))
                    && self
                        .books
                        .cooldowns
                        .get_owner(cooldown)
                        .is_some_and(|owner| self.owns_province(observer.row, owner.raw()))
            }),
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
            ("country", "tag" | "capital" | "truce_until") | ("province", "kind")
        )
    }

    fn delay(&self, observer: Observer, table: &str, row: u32) -> Option<u32> {
        let home = self.capital_of(observer.row)?;
        let about = match table {
            "province" => ProvinceId::new(row, 0),
            "country" => self.capital_of(row)?,
            _ => return None,
        };
        self.routes.news_days(home.index(), about.index())
    }
}
