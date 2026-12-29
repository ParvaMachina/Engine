//! The baked map as the simulation uses it: decoded once, read-only, and the
//! deterministic route lookups the armies need.
//!
//! The map is a constant of the game, like the code: it is compiled in, never
//! changes while the process runs, and its fingerprint is written into every save
//! and replay. The decoded graph is a plain read-only value, shared by anything
//! that wants to look at the map (the interface, the setup of a new world). The
//! route lookups are a [resource](MapRoutes) the systems declare: their memo
//! belongs to one simulation, not to the process.
//!
//! Armies march on the cheapest route, not the shortest: the terrain of the
//! province entered and the kind of the link crossed scale the distance by their
//! `march_permille` attribute, and no army crosses a `ridge` link.

use std::num::NonZeroU64;
use std::sync::{Mutex, OnceLock, PoisonError};

use parva_det::{Fx, StableHasher};
use parva_map::{
    BakedMap, FormatError, MapGraph, Mobility, NavMap, NavOverrides, NavProfile, NavQuery,
    Passability, PathCache, TravelMatrix, TravelOptions,
};
use parva_sim::Resource;

/// The committed baked map (`games/sandbox/map/baked/sandbox.pmap`).
const MAP_BYTES: &[u8] = include_bytes!("../../map/baked/sandbox.pmap");

static MAP: OnceLock<Result<BakedMap, FormatError>> = OnceLock::new();

/// The map could not be decoded: the committed artifact is damaged.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the baked sandbox map is unreadable: {0}")]
pub struct MapError(String);

/// The baked map, decoded on first use.
///
/// # Errors
///
/// Fails if the compiled-in artifact does not decode.
pub fn baked_map() -> Result<&'static BakedMap, MapError> {
    MAP.get_or_init(|| BakedMap::decode(MAP_BYTES))
        .as_ref()
        .map_err(|error| MapError(error.to_string()))
}

/// The map's province graph.
///
/// # Errors
///
/// As [`baked_map`].
pub fn graph() -> Result<&'static MapGraph, MapError> {
    baked_map().map(BakedMap::graph)
}

/// Fingerprint of the baked map: four independent XXH64 lanes over the artifact
/// bytes. A compatibility identity, not a security primitive.
pub fn map_fingerprint() -> [u8; 32] {
    let mut out = [0u8; 32];
    for lane in 0..4usize {
        let mut hasher = StableHasher::with_seed(0x5afe_0000 + lane as u64);
        hasher.write(MAP_BYTES);
        out[lane * 8..(lane + 1) * 8].copy_from_slice(&hasher.finish().to_le_bytes());
    }
    out
}

/// Map pixels a marching army covers in a day on neutral ground.
pub const MARCH_SPEED: Fx = Fx::from_int(8);

/// The attribute of a terrain or link kind that scales the cost of a march, in
/// thousandths.
pub const MARCH_COST_ATTR: &str = "march_permille";

/// The key of the link kind no army crosses.
pub const RIDGE_KIND: &str = "ridge";

/// Map pixels news covers in a day. It travels by land and sea, far faster than
/// an army.
pub const NEWS_SPEED: Fx = Fx::from_int(40);

/// Bytes of route trees remembered: room for a tree from every province of this map, so
/// none is evicted.
const ROUTE_CACHE_BUDGET: usize = 32 * 1024 * 1024;

/// Everything a route search reads of the map: the costs and the restrictions
/// that follow from its geography.
struct Navigation {
    map: NavMap<'static>,
    profile: NavProfile,
    passability: Passability,
    overrides: NavOverrides,
}

impl Navigation {
    fn build() -> Result<Navigation, MapError> {
        let baked = baked_map()?;
        let geography = baked.geography();
        let mut profile = NavProfile::builder();
        profile
            .terrains_from_attr(geography, MARCH_COST_ATTR)
            .edge_kinds_from_attr(geography, MARCH_COST_ATTR);
        let ridge = geography
            .edge_kinds()
            .iter()
            .find(|kind| kind.key == RIDGE_KIND)
            .ok_or_else(|| MapError(format!("the map has no `{RIDGE_KIND}` link kind")))?;
        Ok(Navigation {
            map: NavMap::of(baked),
            profile: profile.build(),
            passability: Passability::from_mobility(Mobility::Land).deny_edge_kind(ridge.id),
            overrides: NavOverrides::new(),
        })
    }

    fn query(&self) -> NavQuery<'_> {
        NavQuery::new(&self.map, &self.profile, &self.passability, &self.overrides)
    }
}

static NAVIGATION: OnceLock<Result<Navigation, MapError>> = OnceLock::new();

fn navigation() -> Result<&'static Navigation, MapError> {
    NAVIGATION
        .get_or_init(Navigation::build)
        .as_ref()
        .map_err(Clone::clone)
}

/// The days news takes between the regions of the map, derived from the map
/// alone: news goes over land and water, and no terrain or link is closed to it.
fn news_matrix() -> Option<&'static TravelMatrix> {
    static NEWS: OnceLock<Option<TravelMatrix>> = OnceLock::new();
    NEWS.get_or_init(|| {
        let navigation = navigation().ok()?;
        let anywhere = Passability::new();
        let query = NavQuery::new(
            &navigation.map,
            &navigation.profile,
            &anywhere,
            &navigation.overrides,
        );
        let day = NonZeroU64::new(u64::try_from(NEWS_SPEED.raw()).ok()?)?;
        TravelMatrix::build(
            &query,
            baked_map().ok()?.geography(),
            &TravelOptions::new(day),
        )
        .ok()
    })
    .as_ref()
}

/// One step of a route: the next province and the days the step takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hop {
    /// Row index of the province the step ends in.
    pub next: u32,
    /// Whole days the step takes (at least one).
    pub days: u32,
}

/// The route lookups of the map, as a resource of the simulation.
///
/// A route is a pure function of the constant map, so the search trees are
/// remembered: a memo can change how long an answer takes, never the answer. It
/// is the one interior state a resource may have (see [`parva_sim::resource`])
/// and it is never part of the world state.
#[derive(Debug)]
pub struct MapRoutes {
    cache: Mutex<PathCache>,
}

impl Default for MapRoutes {
    fn default() -> Self {
        MapRoutes {
            cache: Mutex::new(PathCache::with_budget(ROUTE_CACHE_BUDGET)),
        }
    }
}

impl Resource for MapRoutes {
    const NAME: &'static str = "sandbox.map";

    fn fingerprint(&self) -> [u8; 32] {
        map_fingerprint()
    }
}

impl MapRoutes {
    /// Route lookups with nothing remembered yet.
    pub fn new() -> MapRoutes {
        MapRoutes::default()
    }

    /// The whole days news of province row `to` takes to reach province row
    /// `from`; `None` when it never does.
    pub fn news_days(&self, from: u32, to: u32) -> Option<u32> {
        let graph = graph().ok()?;
        let provinces = graph.provinces();
        let from = provinces.get(usize::try_from(from).ok()?)?.id;
        let to = provinces.get(usize::try_from(to).ok()?)?.id;
        news_matrix()?.between(to, from).map(u32::from)
    }

    /// The first step of the cheapest land route from province row `from` to row `to`.
    ///
    /// `None` when no route an army can walk exists, or either end is not a land
    /// province.
    pub fn next_hop(&self, from: u32, to: u32) -> Option<Hop> {
        if from == to {
            return None;
        }
        let navigation = navigation().ok()?;
        let graph = navigation.map.graph();
        let provinces = graph.provinces();
        let source = provinces.get(usize::try_from(from).ok()?)?.id;
        let target = provinces.get(usize::try_from(to).ok()?)?.id;
        let query = navigation.query();
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let tree = cache.tree(&query, source)?;
        let next = *tree.path_to(target)?.provinces.get(1)?;
        let cost = i64::try_from(tree.cost_to(next)?).unwrap_or(i64::MAX);
        Some(Hop {
            next: u32::try_from(graph.index_of(next)?).ok()?,
            days: days_for(Fx::from_raw(cost)),
        })
    }
}

/// Whole days a march of `distance` pixels of neutral ground takes, rounded up, at
/// least one.
pub fn days_for(distance: Fx) -> u32 {
    let speed = MARCH_SPEED.raw();
    let days = distance.raw().saturating_add(speed - 1) / speed;
    u32::try_from(days.max(1)).unwrap_or(u32::MAX)
}

/// The rows of the provinces that border each province, by row. `None` for a
/// map that does not decode. Worked out once: the AI asks for them every turn.
pub fn borders() -> Option<&'static [Vec<u32>]> {
    static BORDERS: OnceLock<Option<Vec<Vec<u32>>>> = OnceLock::new();
    BORDERS
        .get_or_init(|| {
            let graph = graph().ok()?;
            let rows = graph.provinces().iter().map(|province| {
                graph
                    .edges_of(province.id)
                    .iter()
                    .filter_map(|edge| graph.index_of(edge.to))
                    .filter_map(|row| u32::try_from(row).ok())
                    .collect()
            });
            Some(rows.collect())
        })
        .as_deref()
}

/// Squared distance between the label anchors of two province rows, in pixels
/// squared: a cheap way to order candidates by closeness.
pub fn center_distance_squared(graph: &MapGraph, a: u32, b: u32) -> Option<i64> {
    let provinces = graph.provinces();
    let a = provinces.get(usize::try_from(a).ok()?)?;
    let b = provinces.get(usize::try_from(b).ok()?)?;
    let dx = i64::from(a.center[0]) - i64::from(b.center[0]);
    let dy = i64::from(a.center[1]) - i64::from(b.center[1]);
    Some(dx * dx + dy * dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn news_reaches_every_province_within_the_frames_that_are_kept() {
        let routes = MapRoutes::new();
        let provinces = graph().unwrap().provinces();
        let rows = u32::try_from(provinces.len()).unwrap();
        let mut longest = 0;
        for from in (0..rows).step_by(37) {
            assert_eq!(routes.news_days(from, from), Some(0));
            for to in (0..rows).step_by(11) {
                let land = |row: u32| provinces[row as usize].kind == parva_map::ProvinceKind::Land;
                if land(from) && land(to) {
                    let days = routes.news_days(from, to).expect("news arrives");
                    longest = longest.max(days);
                }
            }
        }
        let kept = u64::from(parva_sim::FRAME_COUNT) * parva_sim::FRAME_INTERVAL;
        assert!(u64::from(longest) < kept, "{longest} days");
        assert!(longest > 0);
    }

    #[test]
    fn the_route_cache_holds_a_tree_from_every_province() {
        let navigation = navigation().unwrap();
        let query = navigation.query();
        let mut cache = PathCache::with_budget(ROUTE_CACHE_BUDGET);
        let provinces = navigation.map.graph().provinces();
        for province in provinces {
            assert!(cache.tree(&query, province.id).is_some());
        }
        assert_eq!(cache.len(), provinces.len());
        assert_eq!(cache.stats().evictions, 0);
    }
}
