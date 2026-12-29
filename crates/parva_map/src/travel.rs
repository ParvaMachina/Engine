//! The travel matrix: what it costs to get from one region of a map to another.
//!
//! [`TravelMatrix::build`] picks one representative province in every leaf region and
//! searches from each of them. An entry is exactly the cost
//! [`distance_field`](crate::analysis::distance_field) gives from one representative to the
//! other (the cost the pathfinder charges), in units of the caller's choice and narrowed to
//! `u16`. Looking a pair up is two binary searches and an array read; a game uses it where a
//! search per question is too expensive, for example to tell how long news takes to arrive.
//!
//! The step costs are those of the pathfinder too, but every link is priced once for the
//! whole build instead of once per search, which is several times faster than one
//! [`distance_field`](crate::analysis::distance_field) per row.
//!
//! The matrix is derived from the map and the [`NavQuery`]: build it when the map is loaded,
//! never save it. It is a pure function of its inputs (ADR-010); the number of threads it is
//! built on changes only how long that takes.
//!
//! # Rows
//!
//! A row is a leaf region that holds a province, in the order of the region ids. A map whose
//! region tree is a single node (a source without regions, or a version 1 artifact) says
//! nothing about where things are, so there every province is a row of its own, in the order
//! of the province ids. Either way a matrix has at most [`MAX_TRAVEL_ROWS`] rows.
//!
//! # Representatives
//!
//! A province can represent its region when the query's mover could enter it: its kind and
//! terrain are allowed and the overrides do not close it. Such provinces fall into pieces
//! inside which the mover can travel from every one to every other without leaving the
//! region, whatever the query closes: links, kinds of link or transitions. (A ban on only
//! embarking or only disembarking makes links one way; no round trip can use those, so they
//! join nothing.) The representative is taken from the largest piece (the one with the lowest
//! province id when two are equally large), so an islet does not speak for a mainland, and is
//! the province of that piece whose centre is nearest to the average centre of the piece; the
//! lowest id wins a tie. The average does not know about the wrap of the map: a region across
//! the seam gets an off-centre representative, still one of its own. A row without such a
//! province has no representative and no cost from or to anywhere.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::{Mutex, PoisonError};

use crate::geography::Geography;
use crate::graph::{Province, ProvinceId};
use crate::path::{NavQuery, UNREACHED};

/// The most rows a [`TravelMatrix`] has: the matrix grows with their square (32 MiB here).
pub const MAX_TRAVEL_ROWS: usize = 4096;

/// The largest cost a [`TravelMatrix`] records; a farther pair that can still be reached
/// reads as this.
pub const MAX_TRAVEL_COST: u16 = u16::MAX - 1;

/// The stored value of a pair without a cost.
const NO_COST: u16 = u16::MAX;

/// How to build a [`TravelMatrix`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TravelOptions {
    /// The search cost (as [`distance_field`](crate::analysis::distance_field) counts it)
    /// that one step of the matrix stands for. Entries are `cost / unit`, truncated.
    pub unit: NonZeroU64,
    /// Pairs that cost more than this (in search cost, not in matrix units) have no entry,
    /// and no search goes beyond it. A game that stops caring past some distance builds
    /// much faster with it.
    pub limit: Option<u64>,
    /// Threads to search on; `None` uses what the machine offers. The result does not depend
    /// on it.
    pub threads: Option<NonZeroUsize>,
}

impl TravelOptions {
    /// Entries in steps of `unit`, no limit, on every thread the machine offers.
    pub fn new(unit: NonZeroU64) -> TravelOptions {
        TravelOptions {
            unit,
            limit: None,
            threads: None,
        }
    }
}

/// Why a [`TravelMatrix`] could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TravelError {
    /// More rows than [`MAX_TRAVEL_ROWS`]: leaf regions, or provinces on a map without
    /// regions.
    #[error("the travel matrix would have {rows} rows; at most {MAX_TRAVEL_ROWS} are supported")]
    TooManyRows {
        /// The rows the map needs.
        rows: usize,
    },
    /// The geography names no region for a province of the graph of the query.
    #[error("province {} belongs to no region", .0.0)]
    ProvinceWithoutRegion(ProvinceId),
}

/// The travel cost between every two regions of a map. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TravelMatrix {
    /// Every province, ascending.
    ids: Vec<ProvinceId>,
    /// The row of every province, in the order of `ids`.
    rows: Vec<u16>,
    representatives: Vec<Option<ProvinceId>>,
    /// `costs[from * len + to]`.
    costs: Vec<u16>,
}

impl TravelMatrix {
    /// Builds the matrix of the map of `query`, with the regions of `geography`.
    ///
    /// # Errors
    ///
    /// [`TravelError::TooManyRows`] for a map with more than [`MAX_TRAVEL_ROWS`] leaf
    /// regions (provinces, without regions), and [`TravelError::ProvinceWithoutRegion`]
    /// when a `geography` with regions names none for a province of the map. No other
    /// mismatch between `geography` and the map is detected.
    pub fn build(
        query: &NavQuery<'_>,
        geography: &Geography,
        options: &TravelOptions,
    ) -> Result<TravelMatrix, TravelError> {
        let provinces = query.map().graph().provinces();
        let (rows, len) = assign_rows(provinces, geography)?;
        let ids: Vec<ProvinceId> = provinces.iter().map(|province| province.id).collect();
        let steps = Steps::new(query);
        let representatives = representatives(query, geography, &steps, &rows, len);
        let costs = search(query, &steps, &representatives, options);
        Ok(TravelMatrix {
            ids,
            rows,
            representatives,
            costs,
        })
    }

    /// The number of rows (and columns).
    pub fn len(&self) -> usize {
        self.representatives.len()
    }

    /// `true` for the matrix of a map without provinces.
    pub fn is_empty(&self) -> bool {
        self.representatives.is_empty()
    }

    /// The row of the region a province is in; `None` for an unknown province.
    pub fn row_of(&self, province: ProvinceId) -> Option<usize> {
        // In a map whose ids have no gaps an id stands as far from the first one as it is
        // larger: look there before searching.
        let guess = self
            .ids
            .first()
            .and_then(|first| province.0.checked_sub(first.0))
            .map(usize::from)
            .filter(|at| self.ids.get(*at) == Some(&province));
        let index = match guess {
            Some(index) => index,
            None => self.ids.binary_search(&province).ok()?,
        };
        Some(usize::from(self.rows[index]))
    }

    /// The province the costs of `row` are measured from and to; `None` when the row is out
    /// of range or the mover can enter none of its provinces.
    pub fn representative(&self, row: usize) -> Option<ProvinceId> {
        self.representatives.get(row).copied().flatten()
    }

    /// The cost of travelling from the representative of row `from` to that of row `to`, in
    /// units of [`TravelOptions::unit`] and at most [`MAX_TRAVEL_COST`]. `None` when there is
    /// no route, it costs more than the limit or a row is out of range.
    pub fn cost(&self, from: usize, to: usize) -> Option<u16> {
        let len = self.len();
        if from >= len || to >= len {
            return None;
        }
        let cost = self.costs[from * len + to];
        (cost != NO_COST).then_some(cost)
    }

    /// The [`cost`](Self::cost) between the regions of two provinces, so `0` inside one
    /// region that has a representative. `None` also for an unknown province.
    pub fn between(&self, from: ProvinceId, to: ProvinceId) -> Option<u16> {
        self.cost(self.row_of(from)?, self.row_of(to)?)
    }

    /// Bytes the matrix holds on the heap.
    pub fn memory_bytes(&self) -> usize {
        self.ids.len() * size_of::<ProvinceId>()
            + self.rows.len() * size_of::<u16>()
            + self.representatives.len() * size_of::<Option<ProvinceId>>()
            + self.costs.len() * size_of::<u16>()
    }
}

/// The row of every province (by dense index) and the number of rows.
fn assign_rows(
    provinces: &[Province],
    geography: &Geography,
) -> Result<(Vec<u16>, usize), TravelError> {
    // `keys[i]` groups province `i`; the rows are the distinct keys in ascending order.
    let keys: Vec<u16> = if geography.regions().len() == 1 {
        provinces.iter().map(|province| province.id.0).collect()
    } else {
        provinces
            .iter()
            .map(|province| {
                geography
                    .region_of(province.id)
                    .map(|region| region.0)
                    .ok_or(TravelError::ProvinceWithoutRegion(province.id))
            })
            .collect::<Result<_, _>>()?
    };
    let mut distinct = keys.clone();
    distinct.sort_unstable();
    distinct.dedup();
    if distinct.len() > MAX_TRAVEL_ROWS {
        return Err(TravelError::TooManyRows {
            rows: distinct.len(),
        });
    }
    // At most `MAX_TRAVEL_ROWS` rows, so a row fits in a `u16`.
    let rows = keys
        .iter()
        .map(|key| distinct.partition_point(|known| known < key) as u16)
        .collect();
    Ok((rows, distinct.len()))
}

/// The representative of every row. See the [module docs](self).
fn representatives(
    query: &NavQuery<'_>,
    geography: &Geography,
    steps: &Steps,
    rows: &[u16],
    len: usize,
) -> Vec<Option<ProvinceId>> {
    let provinces = query.map().graph().provinces();
    let pass = query.passability();
    let enterable = |node: usize| {
        let province = &provinces[node];
        pass.allows_province(province.kind)
            && geography
                .terrain_of(province.id)
                .is_none_or(|terrain| pass.allows_terrain(terrain.id))
            && !query.overrides().is_province_blocked(province.id)
    };

    // Pieces are found in the order of their lowest province id, so only a larger one
    // replaces.
    let mut largest: Vec<Vec<usize>> = vec![Vec::new(); len];
    let mut seen = vec![false; provinces.len()];
    for start in 0..provinces.len() {
        if seen[start] || !enterable(start) {
            continue;
        }
        seen[start] = true;
        let mut members = vec![start];
        let mut visited = 0;
        while let Some(&node) = members.get(visited) {
            visited += 1;
            for &(next, _) in steps.from(node) {
                let next = next as usize;
                // A way there and a way back; both ends of such a link are enterable.
                if !seen[next]
                    && rows[next] == rows[start]
                    && steps
                        .from(next)
                        .iter()
                        .any(|&(back, _)| back as usize == node)
                {
                    seen[next] = true;
                    members.push(next);
                }
            }
        }
        let best = &mut largest[usize::from(rows[start])];
        if members.len() > best.len() {
            *best = members;
        }
    }

    largest
        .into_iter()
        .map(|members| {
            let centres = || {
                members
                    .iter()
                    .map(|&node| (provinces[node].id, provinces[node].center))
            };
            let count = centres().count() as i128;
            let sum = centres().fold([0i128; 2], |[x, y], (_, centre)| {
                [x + i128::from(centre[0]), y + i128::from(centre[1])]
            });
            // Scaled by `count`, so the average needs no division.
            centres()
                .min_by_key(|&(id, centre)| {
                    let dx = i128::from(centre[0]) * count - sum[0];
                    let dy = i128::from(centre[1]) * count - sum[1];
                    (dx * dx + dy * dy, id)
                })
                .map(|(id, _)| id)
        })
        .collect()
}

/// The links a mover may take, with what each costs, in the layout of the graph.
struct Steps {
    /// The arcs of the province at dense index `i` are `arcs[offsets[i]..offsets[i + 1]]`.
    offsets: Vec<usize>,
    /// `(far province by dense index, cost of the step)`.
    arcs: Vec<(u32, u64)>,
}

impl Steps {
    fn new(query: &NavQuery<'_>) -> Steps {
        let map = query.map();
        let graph = map.graph();
        let edges = graph.offsets();
        let mut offsets = Vec::with_capacity(edges.len());
        let mut arcs = Vec::with_capacity(graph.edges().len());
        offsets.push(0);
        for node in 0..graph.province_count() {
            for edge in edges[node] as usize..edges[node + 1] as usize {
                let next = map.target_at(edge);
                if let Some(cost) = query.step(node, edge, next) {
                    // Province ids are `u16`, so a dense index fits.
                    arcs.push((next as u32, cost));
                }
            }
            offsets.push(arcs.len());
        }
        Steps { offsets, arcs }
    }

    /// The arcs that leave the province at dense index `node`.
    fn from(&self, node: usize) -> &[(u32, u64)] {
        &self.arcs[self.offsets[node]..self.offsets[node + 1]]
    }

    /// Writes the cheapest cost from `source` to every province into `cost`, [`UNREACHED`]
    /// where there is no route within `limit`. `heap` is a scratch buffer, empty before and
    /// after.
    fn search(
        &self,
        source: usize,
        limit: Option<u64>,
        cost: &mut [u64],
        heap: &mut BinaryHeap<Reverse<(u64, u32)>>,
    ) {
        let limit = limit.unwrap_or(UNREACHED);
        cost.fill(UNREACHED);
        cost[source] = 0;
        heap.push(Reverse((0, source as u32)));
        while let Some(Reverse((spent, node))) = heap.pop() {
            let node = node as usize;
            if spent != cost[node] {
                continue;
            }
            for &(next, step) in self.from(node) {
                // A sum that saturates is `UNREACHED` and never below what is there.
                let candidate = spent.saturating_add(step);
                if candidate <= limit && candidate < cost[next as usize] {
                    cost[next as usize] = candidate;
                    heap.push(Reverse((candidate, next)));
                }
            }
        }
    }
}

/// The costs between the representatives, row by row.
fn search(
    query: &NavQuery<'_>,
    steps: &Steps,
    representatives: &[Option<ProvinceId>],
    options: &TravelOptions,
) -> Vec<u16> {
    let len = representatives.len();
    let mut costs = vec![NO_COST; len * len];
    if len == 0 {
        return costs;
    }
    let graph = query.map().graph();
    // The dense index of every representative.
    let targets: Vec<Option<usize>> = representatives
        .iter()
        .map(|&province| province.and_then(|province| graph.index_of(province)))
        .collect();
    let threads = options
        .threads
        .or_else(|| std::thread::available_parallelism().ok())
        .map_or(1, NonZeroUsize::get)
        .min(len);
    // Every row is written by exactly one thread and depends on nothing another one does.
    let open = Mutex::new(costs.chunks_mut(len).zip(&targets));
    let work = || {
        let mut cost = vec![UNREACHED; graph.province_count()];
        let mut heap = BinaryHeap::new();
        loop {
            let next = open.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((row, &source)) = next else {
                break;
            };
            let Some(source) = source else {
                continue;
            };
            steps.search(source, options.limit, &mut cost, &mut heap);
            for (entry, &target) in row.iter_mut().zip(&targets) {
                let found = target.map(|target| cost[target]);
                if let Some(found) = found.filter(|&found| found != UNREACHED) {
                    *entry = u16::try_from(found / options.unit)
                        .map_or(MAX_TRAVEL_COST, |units| units.min(MAX_TRAVEL_COST));
                }
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..threads {
            // Where no further thread can start, those there are still write every row.
            if std::thread::Builder::new()
                .spawn_scoped(scope, work)
                .is_err()
            {
                break;
            }
        }
        work();
    });
    costs
}
