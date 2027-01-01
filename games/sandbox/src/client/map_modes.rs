//! Map modes and the facts that colour the map.
//!
//! The renderer paints from [`ProvinceFacts`]: an owner key and one scalar per province. This
//! module reads them from the snapshot, but only when the columns they come from changed (the
//! column's Merkle root is the version), and hands the renderer only the provinces whose facts
//! differ from what it has. The debug mode colours every province by one column of the province
//! table, read through the simulation's reflection. The "news age" mode and the developer tools
//! paint the map from what one country knows instead ([`knowledge_values`]), and so do the
//! price and population modes ([`economy_values`]): a distant price is the one the news brought,
//! and a province nothing is known of reads as unknown. The political and development modes show
//! the world as it is (ADR-031: the map has no fog of war yet).

use parva_devtools::{MapLayer, MapRequest, column_numbers};
use parva_map::{ProvinceId, ProvinceKind};
use parva_map_render::{MapMode, MapRenderError, MapRenderer, ProvinceFacts};
use parva_sim::{PlayerView, Snapshot};

use super::view::with_country_view;
use crate::sim::content::Runtime;
use crate::sim::econ::markets::{MarketMap, NO_MARKET};
use crate::sim::econ::tables::MarketGoodTable;
use crate::sim::tables::ProvinceTable;

/// The colour of land nothing crosses, in every mode: a dark neutral, close to the sea and the
/// unowned land around it. The only such province of the sandbox is the map's edge, a strip the
/// world wraps at, which is no feature to draw the eye.
pub const IMPASSABLE_COLOR: [u8; 4] = [46, 58, 74, 255];

/// The value that gets the high end of the development ramp: development 15, in tenths.
pub const DEVELOPMENT_RAMP_MAX: u32 = 150;

/// The age of news, in ticks, that gets the high end of the ramp of the "news age" map; news
/// older than that, and no news at all, look the same.
pub const NEWS_AGE_RAMP_MAX: u32 = 32;

/// The top of the ramp of the price and population maps.
pub const ECONOMY_RAMP_MAX: u32 = 200;

/// The ramp value of the least of what is known on the price and population maps: below it only
/// [`ECONOMY_UNKNOWN`], so that what is not known never looks like a low value.
pub const ECONOMY_KNOWN_FLOOR: u32 = 40;

/// The ramp value of a province nothing is known of.
pub const ECONOMY_UNKNOWN: u32 = 0;

/// The price, as a multiple of the base price of the good, that gets the top of the ramp.
pub const PRICE_RAMP_TOP: u32 = 2;

/// The people of a province, in thousands, that get the top of the ramp. The ramp follows the
/// square root: provinces differ by hundreds of times.
pub const POPULATION_RAMP_TOP: u32 = 40_000;

/// The columns of the province table the debug mode can colour by.
pub const DEBUG_COLUMNS: [&str; 6] = [
    "development",
    "owner",
    "kind",
    "population",
    "besieger",
    "siege_days",
];

/// The map modes of the sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeKind {
    /// Land coloured by its owner.
    Political,
    /// Land coloured by its development.
    Development,
    /// Every province coloured by one column of the province table.
    Debug,
    /// Land coloured by the age of the player's news of it.
    NewsAge,
    /// Land coloured by the price of one good in its market, as the player knows it.
    Price,
    /// Land coloured by its people, as the player knows them.
    Population,
}

impl ModeKind {
    /// The renderer's mode.
    pub fn map_mode(self) -> MapMode {
        match self {
            ModeKind::Political => MapMode::Political,
            ModeKind::Development => MapMode::Data {
                max: DEVELOPMENT_RAMP_MAX,
            },
            ModeKind::Debug => MapMode::Debug,
            ModeKind::NewsAge => MapMode::Data {
                max: NEWS_AGE_RAMP_MAX,
            },
            ModeKind::Price | ModeKind::Population => MapMode::Data {
                max: ECONOMY_RAMP_MAX,
            },
        }
    }

    /// The other of the two maps of the world as it is: what the bench alternates between.
    pub fn other(self) -> ModeKind {
        match self {
            ModeKind::Political => ModeKind::Development,
            ModeKind::Development
            | ModeKind::Debug
            | ModeKind::NewsAge
            | ModeKind::Price
            | ModeKind::Population => ModeKind::Political,
        }
    }

    /// The mode the key `M` switches to.
    pub fn next(self) -> ModeKind {
        match self {
            ModeKind::Political => ModeKind::Development,
            ModeKind::Development => ModeKind::NewsAge,
            ModeKind::NewsAge => ModeKind::Price,
            ModeKind::Price => ModeKind::Population,
            ModeKind::Population | ModeKind::Debug => ModeKind::Political,
        }
    }
}

/// The owner key the map uses for a country row: its slot plus one, `0` for nobody.
pub fn owner_key(owner: crate::sim::tables::CountryId) -> u32 {
    if owner.is_none() {
        0
    } else {
        owner.index().saturating_add(1)
    }
}

/// The value the debug mode draws: that of the column, or the neutral zero for impassable land.
fn debug_value(impassable: Option<&bool>, value: u32) -> u32 {
    if impassable == Some(&true) { 0 } else { value }
}

/// Development as the ramp's value: tenths, so slow growth shows.
pub fn development_value(development: parva_det::Fx) -> u32 {
    u32::try_from((development.raw() / 1000).max(0)).unwrap_or(u32::MAX)
}

/// The value of every province on the map `request` asks for, by province row.
///
/// With [`MapLayer::KnownDiffers`] it is `1` where an observed column of the province is known to
/// the observer and is no longer so, else `0`. With [`MapLayer::NewsAge`] it is the age of the
/// news in ticks: `0` for a province seen as it is, [`NEWS_AGE_RAMP_MAX`] for one nothing is
/// known of.
///
/// # Errors
///
/// There is no such observer, or the world lacks what its knowledge is made of.
pub fn knowledge_values(snapshot: &Snapshot, request: MapRequest) -> Result<Vec<u32>, String> {
    let provinces = snapshot
        .table::<ProvinceTable>()
        .ok_or("the world has no province table")?;
    with_country_view(snapshot, request.observer, |view| {
        provinces
            .ids()
            .map(|id| match request.layer {
                MapLayer::KnownDiffers => u32::from(known_differs(view, provinces, id)),
                MapLayer::NewsAge => view
                    .known(ProvinceTable::OWNER, id)
                    .ok()
                    .and_then(|known| known.age())
                    .map_or(NEWS_AGE_RAMP_MAX, |age| {
                        u32::try_from(age).unwrap_or(u32::MAX)
                    }),
            })
            .collect()
    })
}

/// Whether something observed about province `id` is known and is not so any more. What is not
/// known is not a difference.
fn known_differs(
    view: &PlayerView<'_>,
    provinces: &ProvinceTable,
    id: crate::sim::tables::ProvinceId,
) -> bool {
    let owner = view
        .known(ProvinceTable::OWNER, id)
        .ok()
        .and_then(|known| known.value());
    let development = view
        .known(ProvinceTable::DEVELOPMENT, id)
        .ok()
        .and_then(|known| known.value());
    let garrison = view
        .known(ProvinceTable::GARRISON_STRENGTH, id)
        .ok()
        .and_then(|known| known.value());
    owner.is_some_and(|value| Some(value) != provinces.get_owner(id))
        || development.is_some_and(|value| Some(value) != provinces.get_development(id))
        || garrison.is_some_and(|value| Some(value) != provinces.get_garrison_strength(id))
}

/// What the price and population maps are painted from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EconomyLayer {
    /// The price of the good at this content index.
    Price(usize),
    /// The people of each province.
    Population,
}

/// The ramp value of `price` for a good whose base price is `base`.
pub fn price_value(price: parva_det::Fx, base: parva_det::Fx) -> u32 {
    let top = i128::from(base.raw().max(1)) * i128::from(PRICE_RAMP_TOP);
    let span = i128::from(ECONOMY_RAMP_MAX - ECONOMY_KNOWN_FLOOR);
    let share = i128::from(price.raw().max(0)).min(top) * span / top;
    ECONOMY_KNOWN_FLOOR + u32::try_from(share).unwrap_or(0)
}

/// The ramp value of `people`, in thousands.
pub fn population_value(people: parva_det::Fx) -> u32 {
    let thousands = u64::try_from(people.to_int().max(0)).unwrap_or(0);
    let root = thousands.min(u64::from(POPULATION_RAMP_TOP)).isqrt();
    let top = u64::from(POPULATION_RAMP_TOP).isqrt();
    let span = u64::from(ECONOMY_RAMP_MAX - ECONOMY_KNOWN_FLOOR);
    ECONOMY_KNOWN_FLOOR + u32::try_from(root * span / top).unwrap_or(0)
}

/// The value of every province on the price or population map of the country in row `observer`,
/// by province row, read through its [`PlayerView`].
///
/// # Errors
///
/// There is no such observer, or the world lacks what its knowledge is made of.
pub fn economy_values(
    snapshot: &Snapshot,
    observer: u32,
    layer: EconomyLayer,
) -> Result<Vec<u32>, String> {
    let provinces = snapshot
        .table::<ProvinceTable>()
        .ok_or("the world has no province table")?;
    let values = with_country_view(snapshot, observer, |view| {
        let good = match layer {
            EconomyLayer::Price(good) => good,
            EconomyLayer::Population => {
                return provinces
                    .ids()
                    .map(|id| {
                        view.known(ProvinceTable::POPULATION, id)
                            .ok()
                            .and_then(|known| known.value())
                            .map_or(ECONOMY_UNKNOWN, population_value)
                    })
                    .collect::<Vec<_>>();
            }
        };
        let mut values = vec![ECONOMY_UNKNOWN; provinces.ids().count()];
        let (Ok(map), Ok(runtime), Ok(goods)) = (
            view.resource::<MarketMap>(),
            view.resource::<Runtime>(),
            view.subjects::<MarketGoodTable>(),
        ) else {
            return values;
        };
        let Some(&base) = runtime.economy.base_prices.get(good) else {
            return values;
        };
        // One value per market: every province of it shows the same price.
        let mut by_market = vec![ECONOMY_UNKNOWN; map.provinces.len()];
        for id in goods {
            let of_good = view.read(MarketGoodTable::GOOD, id).ok().flatten();
            if of_good.and_then(|found| usize::try_from(found).ok()) != Some(good) {
                continue;
            }
            let market = view.read(MarketGoodTable::MARKET, id).ok().flatten();
            let price = view
                .known(MarketGoodTable::PRICE, id)
                .ok()
                .and_then(|known| known.value());
            if let (Some(market), Some(price)) = (market, price)
                && let Some(slot) = by_market.get_mut(market.index() as usize)
            {
                *slot = price_value(price, base);
            }
        }
        for (row, value) in values.iter_mut().enumerate() {
            if let Some(&market) = map.market_of.get(row)
                && market != NO_MARKET
            {
                *value = by_market
                    .get(market as usize)
                    .copied()
                    .unwrap_or(ECONOMY_UNKNOWN);
            }
        }
        values
    })?;
    Ok(values)
}

/// What the renderer was last told, and the column versions that produced it.
pub struct FactsCache {
    ids: Vec<ProvinceId>,
    /// By row: land nothing crosses, which the debug mode leaves neutral too.
    impassable: Vec<bool>,
    facts: Vec<Option<ProvinceFacts>>,
    seen: Option<(u64, u64)>,
    /// The publication and the request the map was last painted from knowledge for.
    painted: Option<(u64, MapRequest)>,
    /// The publication, observer and layer the price or population map was last painted for.
    economy: Option<(u64, Option<u32>, EconomyLayer)>,
}

impl FactsCache {
    /// A cache for the provinces of `renderer`'s map, in graph order (the order of the province
    /// table's rows).
    pub fn new(renderer: &MapRenderer) -> FactsCache {
        let ids: Vec<ProvinceId> = renderer
            .map()
            .graph()
            .provinces()
            .iter()
            .map(|province| province.id)
            .collect();
        let impassable = renderer
            .map()
            .graph()
            .provinces()
            .iter()
            .map(|province| province.kind == ProvinceKind::Impassable)
            .collect();
        FactsCache {
            facts: vec![None; ids.len()],
            ids,
            impassable,
            seen: None,
            painted: None,
            economy: None,
        }
    }

    /// Forgets what the renderer was told (another mode, a new world): every province is told
    /// again.
    pub fn invalidate(&mut self) {
        self.facts.fill(None);
        self.seen = None;
        self.painted = None;
        self.economy = None;
    }

    /// Brings the renderer up to date with `snapshot`; returns how many provinces changed.
    ///
    /// # Errors
    ///
    /// Fails when the renderer does not know a province of the table (the map and the world do
    /// not match).
    pub fn refresh(
        &mut self,
        snapshot: &Snapshot,
        renderer: &mut MapRenderer,
    ) -> Result<usize, MapRenderError> {
        self.painted = None;
        self.economy = None;
        let Some(provinces) = snapshot.table::<ProvinceTable>() else {
            return Ok(0);
        };
        let owners = provinces.owner_column();
        let developments = provinces.development_column();
        let versions = (owners.root_hash(), developments.root_hash());
        if self.seen == Some(versions) {
            return Ok(0);
        }
        let mut updates = Vec::new();
        for (row, (&id, known)) in self.ids.iter().zip(self.facts.iter_mut()).enumerate() {
            let facts = ProvinceFacts {
                owner: owners.get(row).map_or(0, |owner| owner_key(*owner)),
                value: developments
                    .get(row)
                    .map_or(0, |development| development_value(*development)),
            };
            if *known != Some(facts) {
                *known = Some(facts);
                updates.push((id, facts));
            }
        }
        let changed = renderer.update_provinces(updates)?;
        self.seen = Some(versions);
        Ok(changed)
    }

    /// Colours every province by `column` of the province table, when the column changed
    /// (`version` is its Merkle root).
    ///
    /// # Errors
    ///
    /// Fails when the renderer does not know a province of the table.
    pub fn refresh_debug(
        &mut self,
        snapshot: &Snapshot,
        renderer: &mut MapRenderer,
        column: usize,
        version: u64,
    ) -> Result<usize, MapRenderError> {
        self.painted = None;
        self.economy = None;
        let seen = (version, column as u64);
        if self.seen == Some(seen) {
            return Ok(0);
        }
        let Some(provinces) = snapshot.table::<ProvinceTable>() else {
            return Ok(0);
        };
        let name = DEBUG_COLUMNS[column % DEBUG_COLUMNS.len()];
        let numbers = match column_numbers(provinces, name) {
            Ok(numbers) => numbers,
            Err(error) => {
                tracing::warn!(%error, "the column cannot be shown on the map");
                Vec::new()
            }
        };
        let updates = numbers.into_iter().filter_map(|(slot, value)| {
            let row = usize::try_from(slot).ok()?;
            let id = *self.ids.get(row)?;
            Some((id, debug_value(self.impassable.get(row), value)))
        });
        let changed = renderer.update_values(updates)?;
        self.seen = Some(seen);
        Ok(changed)
    }

    /// Paints the map from one country's knowledge ([`knowledge_values`]), when the request or
    /// the publication (`version`) changed. It sets the renderer's mode; the next refresh of a
    /// map mode tells every province again, and its caller sets the mode back.
    ///
    /// A request that cannot be read (the observer is gone) leaves the map neutral.
    ///
    /// # Errors
    ///
    /// Fails when the renderer does not know a province of the table.
    pub fn refresh_knowledge(
        &mut self,
        snapshot: &Snapshot,
        renderer: &mut MapRenderer,
        request: MapRequest,
        version: u64,
    ) -> Result<usize, MapRenderError> {
        self.economy = None;
        renderer.set_mode(match request.layer {
            MapLayer::KnownDiffers => MapMode::Debug,
            MapLayer::NewsAge => MapMode::Data {
                max: NEWS_AGE_RAMP_MAX,
            },
        });
        if self.painted == Some((version, request)) {
            return Ok(0);
        }
        let values = knowledge_values(snapshot, request).unwrap_or_else(|error| {
            tracing::warn!(%error, "the knowledge map cannot be painted");
            vec![0; self.ids.len()]
        });
        // What the map modes told the renderer no longer holds.
        self.facts.fill(None);
        self.seen = None;
        let changed = renderer.update_values(self.ids.iter().copied().zip(values))?;
        self.painted = Some((version, request));
        Ok(changed)
    }

    /// Paints the price or population map of the country in row `observer`
    /// ([`economy_values`]), when the layer, the observer or the publication (`version`)
    /// changed. Like [`FactsCache::refresh_knowledge`] it sets the renderer's mode. With no
    /// observer, or one that cannot be read, nothing is known anywhere.
    ///
    /// # Errors
    ///
    /// Fails when the renderer does not know a province of the table.
    pub fn refresh_economy(
        &mut self,
        snapshot: &Snapshot,
        renderer: &mut MapRenderer,
        observer: Option<u32>,
        layer: EconomyLayer,
        version: u64,
    ) -> Result<usize, MapRenderError> {
        self.painted = None;
        renderer.set_mode(MapMode::Data {
            max: ECONOMY_RAMP_MAX,
        });
        let request = (version, observer, layer);
        if self.economy == Some(request) {
            return Ok(0);
        }
        let values = observer
            .map(|observer| economy_values(snapshot, observer, layer))
            .transpose()
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "the economy map cannot be painted");
                None
            })
            .unwrap_or_else(|| vec![ECONOMY_UNKNOWN; self.ids.len()]);
        // What the map modes told the renderer no longer holds.
        self.facts.fill(None);
        self.seen = None;
        let changed = renderer.update_values(self.ids.iter().copied().zip(values))?;
        self.economy = Some(request);
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use parva_det::Fx;
    use parva_map_render::{ModeColors, province_color};

    use super::*;

    #[test]
    fn impassable_land_is_neutral_in_every_mode() {
        let colors = ModeColors {
            impassable: IMPASSABLE_COLOR,
            ..ModeColors::default()
        };
        let facts = |value| ProvinceFacts { owner: 0, value };
        for mode in [
            ModeKind::Political,
            ModeKind::Development,
            ModeKind::NewsAge,
            ModeKind::Price,
            ModeKind::Population,
        ] {
            let color = province_color(
                mode.map_mode(),
                ProvinceKind::Impassable,
                facts(9),
                &colors,
                &BTreeMap::new(),
            );
            assert_eq!(color, IMPASSABLE_COLOR);
        }
        // Darker than the unowned land beside it and close to the sea.
        assert!(IMPASSABLE_COLOR[..3].iter().all(|channel| *channel < 100));
        assert_eq!(debug_value(Some(&true), 2), 0);
        assert_eq!(debug_value(Some(&false), 2), 2);
    }

    #[test]
    fn development_is_shown_in_tenths() {
        assert_eq!(development_value(Fx::from_int(2)), 20);
        assert_eq!(development_value(Fx::from_ratio(25, 10)), 25);
        assert_eq!(development_value(Fx::from_int(15)), DEVELOPMENT_RAMP_MAX);
        assert_eq!(development_value(Fx::from_int(-3)), 0);
    }

    #[test]
    fn known_values_stay_above_the_unknown_one_and_within_the_ramp() {
        let base = Fx::from_ratio(1, 2);
        assert_eq!(price_value(Fx::ZERO, base), ECONOMY_KNOWN_FLOOR);
        assert_eq!(price_value(base, base), 120);
        assert_eq!(price_value(Fx::from_int(1), base), ECONOMY_RAMP_MAX);
        assert_eq!(price_value(Fx::from_int(50), base), ECONOMY_RAMP_MAX);
        assert_eq!(population_value(Fx::ZERO), ECONOMY_KNOWN_FLOOR);
        assert_eq!(population_value(Fx::from_int(10_000)), 120);
        assert_eq!(population_value(Fx::from_int(240_000)), ECONOMY_RAMP_MAX);
    }

    #[test]
    fn owners_are_keyed_by_slot_plus_one() {
        use crate::sim::tables::CountryId;
        assert_eq!(owner_key(CountryId::NONE), 0);
        assert_eq!(owner_key(CountryId::new(0, 0)), 1);
        assert_eq!(owner_key(CountryId::new(18, 0)), 19);
    }

    #[test]
    fn the_modes_alternate() {
        assert_eq!(ModeKind::Political.other(), ModeKind::Development);
        assert_eq!(ModeKind::Development.other(), ModeKind::Political);
        assert_eq!(ModeKind::Debug.other(), ModeKind::Political);
        assert_eq!(ModeKind::NewsAge.other(), ModeKind::Political);
        assert_eq!(ModeKind::Political.next(), ModeKind::Development);
        assert_eq!(ModeKind::Development.next(), ModeKind::NewsAge);
        assert_eq!(ModeKind::NewsAge.next(), ModeKind::Price);
        assert_eq!(ModeKind::Price.next(), ModeKind::Population);
        assert_eq!(ModeKind::Population.next(), ModeKind::Political);
        assert_eq!(ModeKind::Debug.next(), ModeKind::Political);
        assert_eq!(
            ModeKind::NewsAge.map_mode(),
            MapMode::Data {
                max: NEWS_AGE_RAMP_MAX
            }
        );
        assert_eq!(ModeKind::Political.map_mode(), MapMode::Political);
        assert_eq!(ModeKind::Debug.map_mode(), MapMode::Debug);
    }
}
