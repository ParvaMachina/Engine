//! The map of a stress world, read once from a baked artifact, and the route search over it.

use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use parva_content::Fingerprint;
use parva_map::{
    BakedMap, FormatError, Geography, Lookup, MapGraph, Mobility, NavMap, NavOverrides, NavProfile,
    NavQuery, Passability, PathCache, PathScratch, ProvinceKind, TravelMatrix, TravelOptions,
    Traversal, solve,
};
use parva_sim::Resource;

/// The terrain attribute that scales the cost of a march, in thousandths.
const MARCH_COST_ATTR: &str = "march_permille";

/// The search cost news covers in a day: 40 map pixels, at 10,000 a pixel on neutral ground.
const NEWS_COST_PER_DAY: NonZeroU64 = NonZeroU64::new(400_000).unwrap();

/// A decoded map and what the world looks up in it.
#[derive(Debug)]
pub struct StressMap {
    graph: &'static MapGraph,
    nav: NavMap<'static>,
    profile: NavProfile,
    passability: Passability,
    overrides: NavOverrides,
    fingerprint: [u8; 32],
    /// Rows of the passable land provinces, ascending.
    land: Vec<u32>,
    /// `neighbours[offsets[row]..offsets[row + 1]]` are the rows an army can march to.
    offsets: Vec<usize>,
    neighbours: Vec<u32>,
    geography: Geography,
    /// Built on first use; see [`StressMap::news`].
    news: OnceLock<Option<TravelMatrix>>,
}

impl StressMap {
    /// Decodes a baked map.
    ///
    /// The province graph lives as long as the process: the route search borrows from it,
    /// and a run has one map. Do not call this in a loop. The rest of the artifact (raster,
    /// borders) is dropped.
    ///
    /// # Errors
    ///
    /// The bytes are not a map this engine reads.
    pub fn decode(bytes: &[u8]) -> Result<Arc<StressMap>, FormatError> {
        let baked = BakedMap::decode(bytes)?;
        let graph: &'static MapGraph = Box::leak(Box::new(baked.graph().clone()));
        let mut profile = NavProfile::builder();
        profile.terrains_from_attr(baked.geography(), MARCH_COST_ATTR);
        let mut land = Vec::new();
        let mut offsets = vec![0];
        let mut neighbours = Vec::new();
        for (row, province) in (0u32..).zip(graph.provinces()) {
            if province.kind == ProvinceKind::Land {
                land.push(row);
                for edge in graph.edges_of(province.id) {
                    let walks = graph.traversal(province.id, edge.to) == Some(Traversal::Land);
                    if let Some(to) = graph.index_of(edge.to).filter(|_| walks)
                        && let Ok(to) = u32::try_from(to)
                    {
                        neighbours.push(to);
                    }
                }
            }
            offsets.push(neighbours.len());
        }
        Ok(Arc::new(StressMap {
            graph,
            nav: NavMap::new(graph, baked.geography()),
            profile: profile.build(),
            passability: Passability::from_mobility(Mobility::Land),
            overrides: NavOverrides::new(),
            fingerprint: *Fingerprint::of_bytes(bytes).as_bytes(),
            land,
            offsets,
            neighbours,
            geography: baked.geography().clone(),
            news: OnceLock::new(),
        }))
    }

    /// The province graph.
    pub fn graph(&self) -> &MapGraph {
        self.graph
    }

    /// Fingerprint of the artifact's bytes.
    pub fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }

    /// The leaf region of the province in `row`, when the map has one for it.
    pub(crate) fn region_of(&self, row: u32) -> Option<u16> {
        let province = self.graph.provinces().get(usize::try_from(row).ok()?)?;
        self.geography.region_of(province.id).map(|region| region.0)
    }

    /// Rows of the passable land provinces, ascending.
    pub fn land(&self) -> &[u32] {
        &self.land
    }

    /// The days news takes between the regions of the map, over land and water, built on
    /// first use and kept. `None` when the map is too large to have a matrix.
    pub fn news(&self) -> Option<&TravelMatrix> {
        self.news
            .get_or_init(|| {
                let profile = NavProfile::builder().build();
                let anywhere = Passability::new();
                let query = NavQuery::new(&self.nav, &profile, &anywhere, &self.overrides);
                let options = TravelOptions::new(NEWS_COST_PER_DAY);
                TravelMatrix::build(&query, &self.geography, &options).ok()
            })
            .as_ref()
    }

    /// Rows an army standing in `row` can march to; none for water and impassable rows.
    pub fn neighbours(&self, row: u32) -> &[u32] {
        let range = usize::try_from(row).ok().and_then(|row| {
            let start = *self.offsets.get(row)?;
            let end = *self.offsets.get(row.checked_add(1)?)?;
            self.neighbours.get(start..end)
        });
        range.unwrap_or(&[])
    }
}

/// The map as a resource of the simulation, with the memo of its route searches.
///
/// A search is a pure function of the constant map, so the memo can change how long an
/// answer takes, never the answer. Searches run outside the lock of the memo, so two threads
/// can search at once.
#[derive(Debug)]
pub struct Atlas {
    map: Arc<StressMap>,
    cache: Mutex<PathCache>,
    /// Working memory of searches that are not running.
    spare: Mutex<Vec<PathScratch>>,
}

impl Resource for Atlas {
    const NAME: &'static str = "stress.map";

    fn fingerprint(&self) -> [u8; 32] {
        self.map.fingerprint
    }
}

impl Atlas {
    /// The atlas of `map`, remembering at most `budget` bytes of search trees.
    pub fn new(map: Arc<StressMap>, budget: usize) -> Atlas {
        Atlas {
            map,
            cache: Mutex::new(PathCache::with_budget(budget)),
            spare: Mutex::new(Vec::new()),
        }
    }

    /// The map.
    pub fn map(&self) -> &StressMap {
        &self.map
    }

    /// Provinces the route searches have settled so far: their work, which no clock enters
    /// into. It depends on the order of the questions, never does an answer.
    pub fn settled(&self) -> u64 {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .settled()
    }

    /// The cost of the cheapest march from province row `from` to row `to`; `None` when water
    /// or impassable land keeps them apart.
    pub fn route_cost(&self, from: u32, to: u32) -> Option<u64> {
        let provinces = self.map.graph.provinces();
        let from = provinces.get(usize::try_from(from).ok()?)?.id;
        let to = provinces.get(usize::try_from(to).ok()?)?.id;
        let query = NavQuery::new(
            &self.map.nav,
            &self.map.profile,
            &self.map.passability,
            &self.map.overrides,
        );
        let cache = || self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let spare = || self.spare.lock().unwrap_or_else(PoisonError::into_inner);
        // A statement of its own: the guard must be gone before the search starts.
        let found = cache().lookup(&query, from, to);
        let job = match found {
            Lookup::Cost(cost) => return cost,
            Lookup::Search(job) => job,
        };
        let mut scratch = spare().pop().unwrap_or_default();
        let answer = solve(&job, &mut scratch);
        spare().push(scratch);
        cache().absorb(answer)
    }
}
