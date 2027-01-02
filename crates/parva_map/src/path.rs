//! Shortest paths over the province graph.
//!
//! Two layers share one deterministic tie-break: among routes of equal total cost, the one
//! whose predecessor has the lowest province id wins at every node, applied from the
//! destination backwards. The result depends only on the inputs, never on heap or
//! insertion order.
//!
//! - [`shortest_path`] is the plain layer: cost is the geometric distance and the only
//!   restriction is a [`Mobility`].
//! - [`find_path`] and [`shortest_path_tree`] are the weighted layer: cost comes from a
//!   [`NavProfile`], the restriction from a [`Passability`] and the game's current closures
//!   from [`NavOverrides`]; see the [`nav`](crate::nav) module. A [`PathTree`] holds the
//!   cheapest routes from one province to every other, which is what
//!   [`PathCache`](crate::path_cache::PathCache) keeps.
//!
//! The weighted searches share one core. It keeps its working memory in a [`PathScratch`] that
//! the next search may reuse, reads the price of a step either from the inputs or from a table
//! made of them once (`EdgeCosts`), and takes provinces off a radix heap. A step never costs
//! less than one, and with a table the cheapest step is known, so provinces whose costs differ
//! by less than that may leave the heap in any order.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use parva_det::Fx;

use crate::feature::EdgeKindId;
use crate::graph::{EdgeFlags, MapGraph, ProvinceId, ProvinceKind, Traversal};
use crate::nav::{NavMap, NavOverrides, NavProfile, PERMILLE_ONE, Passability};
use crate::terrain::TerrainId;

/// Which provinces a mover may enter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mobility {
    /// Land provinces only.
    Land,
    /// Water provinces only.
    Sea,
    /// Land and water provinces.
    Any,
}

impl Mobility {
    fn admits(self, kind: ProvinceKind) -> bool {
        match kind {
            ProvinceKind::Land => matches!(self, Mobility::Land | Mobility::Any),
            ProvinceKind::Water => matches!(self, Mobility::Sea | Mobility::Any),
            ProvinceKind::Impassable => false,
        }
    }
}

/// A route through the graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Path {
    /// Provinces from the origin to the destination, both included.
    pub provinces: Vec<ProvinceId>,
    /// Sum of the link distances.
    pub distance: Fx,
}

impl Path {
    /// Travel time at `speed` map pixels per tick; see [`travel_time`].
    pub fn travel_time(&self, speed: Fx) -> Option<Fx> {
        travel_time(self.distance, speed)
    }
}

/// Time to cover `distance` at `speed` (pixels per unit time); `None` for a non-positive speed.
pub fn travel_time(distance: Fx, speed: Fx) -> Option<Fx> {
    (speed > Fx::ZERO).then(|| distance.saturating_div(speed))
}

/// The shortest route from `from` to `to`, or `None` when either end is unknown or not
/// enterable with `mobility`, or no route exists. Blocked links are never crossed.
pub fn shortest_path(
    graph: &MapGraph,
    from: ProvinceId,
    to: ProvinceId,
    mobility: Mobility,
) -> Option<Path> {
    let provinces = graph.provinces();
    let source = graph.index_of(from)?;
    let target = graph.index_of(to)?;
    if !mobility.admits(provinces[source].kind) || !mobility.admits(provinces[target].kind) {
        return None;
    }

    let count = provinces.len();
    let mut distance = vec![i64::MAX; count];
    let mut predecessor = vec![usize::MAX; count];
    let mut settled = vec![false; count];
    let mut heap = BinaryHeap::new();
    distance[source] = 0;
    heap.push(Reverse((0i64, source)));

    while let Some(Reverse((cost, node))) = heap.pop() {
        if settled[node] {
            continue;
        }
        settled[node] = true;
        if node == target {
            break;
        }
        for edge in graph.edges_of(provinces[node].id) {
            if edge.flags.contains(EdgeFlags::BLOCKED) {
                continue;
            }
            let Some(next) = graph.index_of(edge.to) else {
                continue;
            };
            if settled[next] || !mobility.admits(provinces[next].kind) {
                continue;
            }
            let candidate = cost.saturating_add(edge.distance.raw());
            // Distances are positive, so every optimal predecessor of `next` is settled
            // before `next` is: the lowest-id one always gets to claim it.
            if candidate < distance[next] {
                distance[next] = candidate;
                predecessor[next] = node;
                heap.push(Reverse((candidate, next)));
            } else if candidate == distance[next] && node < predecessor[next] {
                predecessor[next] = node;
            }
        }
    }

    if distance[target] == i64::MAX {
        return None;
    }
    let mut route = vec![provinces[target].id];
    let mut node = target;
    while node != source {
        node = predecessor[node];
        route.push(provinces[node].id);
    }
    route.reverse();
    Some(Path {
        provinces: route,
        distance: Fx::from_raw(distance[target]),
    })
}

// ---------------------------------------------------------------------------------------------
// Weighted navigation
// ---------------------------------------------------------------------------------------------

/// Marks a province no route reaches.
pub(crate) const UNREACHED: u64 = u64::MAX;
/// Marks the origin (and unreached provinces) in a predecessor array.
const NO_PREDECESSOR: u32 = u32::MAX;

/// Everything a weighted search reads, bundled: the map, the mover class, its restriction
/// and the game's current closures. Cheap to copy.
#[derive(Clone, Copy, Debug)]
pub struct NavQuery<'a> {
    map: &'a NavMap<'a>,
    profile: &'a NavProfile,
    passability: &'a Passability,
    overrides: &'a NavOverrides,
}

impl<'a> NavQuery<'a> {
    /// Bundles the four inputs of a search.
    pub fn new(
        map: &'a NavMap<'a>,
        profile: &'a NavProfile,
        passability: &'a Passability,
        overrides: &'a NavOverrides,
    ) -> NavQuery<'a> {
        NavQuery {
            map,
            profile,
            passability,
            overrides,
        }
    }

    /// The map.
    pub fn map(&self) -> &'a NavMap<'a> {
        self.map
    }

    /// The mover class.
    pub fn profile(&self) -> &'a NavProfile {
        self.profile
    }

    /// The movement restriction.
    pub fn passability(&self) -> &'a Passability {
        self.passability
    }

    /// The game's current closures and repricings.
    pub fn overrides(&self) -> &'a NavOverrides {
        self.overrides
    }

    /// Cost of stepping along directed edge `edge` (which leaves province index `from` and
    /// enters province index `to`), `None` when the step is forbidden.
    pub(crate) fn step(&self, from: usize, edge: usize, to: usize) -> Option<u64> {
        let graph = self.map.graph();
        let provinces = graph.provinces();
        let link = &graph.edges()[edge];
        let traversal = Traversal::between(
            provinces[from].kind,
            provinces[to].kind,
            link.flags.contains(EdgeFlags::BLOCKED),
        )?;
        let pass = self.passability;
        if !pass.allows_traversal(traversal) || !pass.allows_province(provinces[to].kind) {
            return None;
        }
        let terrain = self.map.terrain_at(to);
        if terrain != 0 && pass.has_terrain_denials() && !pass.allows_terrain(TerrainId(terrain)) {
            return None;
        }
        let kind = self.map.edge_kind_at(edge);
        if kind != 0 && pass.has_edge_kind_denials() && !pass.allows_edge_kind(EdgeKindId(kind)) {
            return None;
        }
        let (from_id, to_id) = (provinces[from].id, provinces[to].id);
        let overrides = self.overrides;
        if overrides.has_blocked_provinces() && overrides.is_province_blocked(to_id) {
            return None;
        }
        if overrides.has_blocked_edges() && overrides.is_edge_blocked(from_id, to_id) {
            return None;
        }
        let replaced = if overrides.has_costs() {
            overrides.edge_cost(from_id, to_id)
        } else {
            None
        };
        let scaled = replaced.unwrap_or_else(|| {
            let profile = self.profile;
            let mut cost = u64::try_from(link.distance.raw()).unwrap_or(u64::MAX);
            cost = scale(cost, profile.traversal_permille(traversal));
            if terrain != 0 {
                cost = scale(cost, profile.terrain_permille(TerrainId(terrain)));
            }
            if kind != 0 {
                cost = scale(cost, profile.edge_kind_permille(EdgeKindId(kind)));
            }
            cost
        });
        Some(scaled.max(1).saturating_add(self.profile.entry_cost(to_id)))
    }
}

/// `value * permille / 1000` in 128-bit integers, truncated, saturating at `u64::MAX`.
fn scale(value: u64, permille: u64) -> u64 {
    let scaled = u128::from(value) * u128::from(permille) / u128::from(PERMILLE_ONE);
    u64::try_from(scaled).unwrap_or(u64::MAX)
}

/// A route found by the weighted layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WeightedPath {
    /// Provinces from the origin to the destination, both included.
    pub provinces: Vec<ProvinceId>,
    /// Total cost under the profile and overrides, summed saturating.
    pub cost: u64,
    /// Sum of the geometric link distances, whatever they cost.
    pub distance: Fx,
}

impl WeightedPath {
    /// Travel time at `speed` map pixels per tick; see [`travel_time`].
    pub fn travel_time(&self, speed: Fx) -> Option<Fx> {
        travel_time(self.distance, speed)
    }
}

/// The cheapest routes from one province to every other.
///
/// Built by [`shortest_path_tree`]; a route to any destination is read off in time
/// proportional to its length. Equal-cost routes resolve by the rule in the
/// [module docs](self), so a tree is a pure function of its [`NavQuery`] and origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathTree {
    source: ProvinceId,
    ids: Vec<ProvinceId>,
    cost: Vec<u64>,
    distance: Vec<i64>,
    predecessor: Vec<u32>,
}

impl PathTree {
    /// The origin.
    pub fn source(&self) -> ProvinceId {
        self.source
    }

    /// Bytes the tree holds on the heap, about 22 per province of its map.
    pub fn memory_bytes(&self) -> usize {
        PathTree::bytes_for(self.ids.len())
    }

    /// The [`memory_bytes`](Self::memory_bytes) of a tree of a map with `provinces` provinces.
    pub(crate) fn bytes_for(provinces: usize) -> usize {
        provinces
            * (size_of::<ProvinceId>() + size_of::<u64>() + size_of::<i64>() + size_of::<u32>())
    }

    /// Cheapest cost from the origin to `to`; `None` when unknown or unreachable.
    pub fn cost_to(&self, to: ProvinceId) -> Option<u64> {
        let index = self.ids.binary_search(&to).ok()?;
        (self.cost[index] != UNREACHED).then_some(self.cost[index])
    }

    /// The cheapest route from the origin to `to`; `None` when unknown or unreachable.
    pub fn path_to(&self, to: ProvinceId) -> Option<WeightedPath> {
        let mut index = self.ids.binary_search(&to).ok()?;
        if self.cost[index] == UNREACHED {
            return None;
        }
        let (cost, distance) = (self.cost[index], self.distance[index]);
        let mut route = vec![self.ids[index]];
        while self.predecessor[index] != NO_PREDECESSOR {
            index = self.predecessor[index] as usize;
            route.push(self.ids[index]);
        }
        route.reverse();
        Some(WeightedPath {
            provinces: route,
            cost,
            distance: Fx::from_raw(distance),
        })
    }

    /// Every reachable province (the origin included) with its cheapest cost, ascending by
    /// id. Empty when the origin itself may not be entered.
    pub fn reachable(&self) -> impl Iterator<Item = (ProvinceId, u64)> + '_ {
        self.ids
            .iter()
            .zip(&self.cost)
            .filter(|&(_, &cost)| cost != UNREACHED)
            .map(|(&id, &cost)| (id, cost))
    }
}

// ---------------------------------------------------------------------------------------------
// The search
// ---------------------------------------------------------------------------------------------

/// The price of every directed edge for one map, mover class, restriction and set of
/// closures: [`NavQuery::step`] worked out once, [`UNREACHED`] where the step is forbidden.
#[derive(Debug)]
pub(crate) struct EdgeCosts {
    prices: Vec<u64>,
    /// The base 2 logarithm, rounded down, of the cheapest price.
    shift: u32,
}

impl EdgeCosts {
    /// The prices `query` asks for, by edge index; 8 bytes per directed edge.
    pub(crate) fn new(query: &NavQuery<'_>) -> EdgeCosts {
        let graph = query.map.graph();
        let offsets = graph.offsets();
        let mut costs = Vec::with_capacity(graph.edges().len());
        for (node, ends) in offsets.windows(2).enumerate() {
            for edge in ends[0] as usize..ends[1] as usize {
                let step = query.step(node, edge, query.map.target_at(edge));
                costs.push(step.unwrap_or(UNREACHED));
            }
        }
        let cheapest = costs.iter().copied().min().unwrap_or(1);
        EdgeCosts {
            prices: costs,
            shift: cheapest.max(1).ilog2(),
        }
    }
}

/// What a search knows about one province.
#[derive(Clone, Copy, Debug)]
struct Label {
    cost: u64,
    distance: i64,
    predecessor: u32,
    settled: bool,
}

const UNSEEN: Label = Label {
    cost: UNREACHED,
    distance: 0,
    predecessor: NO_PREDECESSOR,
    settled: false,
};

/// A priority queue for keys that never fall below the last one taken: bucket `i` holds the
/// keys whose highest bit differing from that last key is bit `i - 1`. Provinces of equal
/// key leave it in no particular order, which no result depends on.
#[derive(Clone, Debug, Default)]
struct RadixHeap {
    last: u64,
    buckets: Vec<Vec<(u64, u32)>>,
    /// Bit `i - 1` is set while bucket `i` holds anything.
    occupied: u64,
}

impl RadixHeap {
    const BUCKETS: usize = u64::BITS as usize + 1;

    fn bucket(key: u64, last: u64) -> usize {
        (u64::BITS - (key ^ last).leading_zeros()) as usize
    }

    fn clear(&mut self) {
        self.last = 0;
        self.occupied = 0;
        self.buckets.resize_with(RadixHeap::BUCKETS, Vec::new);
        self.buckets.iter_mut().for_each(Vec::clear);
    }

    /// `key` must not be below the key of the last [`pop`](Self::pop).
    fn push(&mut self, key: u64, node: u32) {
        let bucket = RadixHeap::bucket(key, self.last);
        if bucket > 0 {
            self.occupied |= 1 << (bucket - 1);
        }
        self.buckets[bucket].push((key, node));
    }

    fn pop(&mut self) -> Option<(u64, u32)> {
        if self.buckets[0].is_empty() {
            if self.occupied == 0 {
                return None;
            }
            let first = self.occupied.trailing_zeros() as usize + 1;
            self.occupied &= self.occupied - 1;
            // Its keys all move down, so the storage can be taken out and put back.
            let mut bucket = std::mem::take(&mut self.buckets[first]);
            self.last = bucket.iter().map(|&(key, _)| key).min()?;
            for &(key, node) in &bucket {
                self.push(key, node);
            }
            bucket.clear();
            self.buckets[first] = bucket;
        }
        self.buckets[0].pop()
    }
}

/// The working memory of weighted searches. It only saves allocations: a search answers the
/// same with a new scratch and with one any number of earlier searches used, on this map or
/// another.
#[derive(Clone, Debug, Default)]
pub struct PathScratch {
    labels: Vec<Label>,
    /// The provinces whose label is not [`UNSEEN`], so that a short search costs as little
    /// to clean up as it did to run.
    touched: Vec<u32>,
    queue: RadixHeap,
}

impl PathScratch {
    /// An empty scratch; it grows to the map it is used on.
    pub fn new() -> PathScratch {
        PathScratch::default()
    }

    fn reset(&mut self, provinces: usize) {
        for &node in &self.touched {
            self.labels[node as usize] = UNSEEN;
        }
        self.touched.clear();
        self.labels.resize(provinces, UNSEEN);
        self.queue.clear();
    }

    /// The Dijkstra loop; `price` gives the cost of the step along an edge, and no step costs
    /// less than `1 << shift`. Returns how many provinces it settled.
    fn run(
        &mut self,
        map: &NavMap<'_>,
        source: usize,
        stop_at: Option<usize>,
        shift: u32,
        price: impl Fn(usize, usize, usize) -> u64,
    ) -> usize {
        let offsets = map.graph().offsets();
        let edges = map.graph().edges();
        let first_node = u32::try_from(source).unwrap_or(NO_PREDECESSOR);
        self.labels[source].cost = 0;
        self.touched.push(first_node);
        self.queue.push(0, first_node);
        let mut settled = 0;
        // The queue orders provinces by `cost >> shift`. A step from a province that is still
        // queued reaches at least the next such key, so a province is final when it leaves.
        while let Some((_, node_id)) = self.queue.pop() {
            let node = node_id as usize;
            if self.labels[node].settled {
                continue;
            }
            self.labels[node].settled = true;
            settled += 1;
            if stop_at == Some(node) {
                break;
            }
            let spent = self.labels[node].cost;
            let travelled_so_far = self.labels[node].distance;
            let first = offsets[node] as usize;
            let links = &edges[first..offsets[node + 1] as usize];
            for (edge, link) in (first..).zip(links) {
                let next = map.target_at(edge);
                let label = &mut self.labels[next];
                if label.settled {
                    continue;
                }
                let candidate = spent.saturating_add(price(node, edge, next));
                if candidate == UNREACHED {
                    continue;
                }
                // Every optimal predecessor of `next` is cheaper by a whole step, so it is
                // settled before `next` is: the lowest-id one always gets to claim it.
                if candidate < label.cost {
                    let next_id = u32::try_from(next).unwrap_or(NO_PREDECESSOR);
                    if label.cost == UNREACHED {
                        self.touched.push(next_id);
                    }
                    label.cost = candidate;
                    label.distance = travelled_so_far.saturating_add(link.distance.raw());
                    label.predecessor = node_id;
                    self.queue.push(candidate >> shift, next_id);
                } else if candidate == label.cost && node_id < label.predecessor {
                    label.distance = travelled_so_far.saturating_add(link.distance.raw());
                    label.predecessor = node_id;
                }
            }
        }
        settled
    }

    /// Searches from the province at index `source`, stopping as soon as `stop_at` is
    /// settled (only the routes to settled provinces are final then). `costs`, when given,
    /// must be the prices of `query`. Returns how many provinces it settled; none when the
    /// source may not be entered.
    pub(crate) fn search(
        &mut self,
        query: &NavQuery<'_>,
        source: usize,
        stop_at: Option<usize>,
        costs: Option<&EdgeCosts>,
    ) -> usize {
        let provinces = query.map.graph().provinces();
        self.reset(provinces.len());
        if !query.passability.allows_province(provinces[source].kind) {
            return 0;
        }
        match costs {
            Some(costs) => self.run(query.map, source, stop_at, costs.shift, |_, edge, _| {
                costs.prices[edge]
            }),
            // Without a table the cheapest step is not known; a step costs at least 1.
            None => self.run(query.map, source, stop_at, 0, |from, edge, to| {
                query.step(from, edge, to).unwrap_or(UNREACHED)
            }),
        }
    }

    /// The cost the last search found for the province at index `target`.
    pub(crate) fn cost_of(&self, target: usize) -> Option<u64> {
        let cost = self.labels[target].cost;
        (cost != UNREACHED).then_some(cost)
    }

    /// The route the last search found to the province at index `target`.
    fn path_to(&self, graph: &MapGraph, target: usize) -> Option<WeightedPath> {
        let cost = self.cost_of(target)?;
        let provinces = graph.provinces();
        let mut index = target;
        let mut route = vec![provinces[index].id];
        while self.labels[index].predecessor != NO_PREDECESSOR {
            index = self.labels[index].predecessor as usize;
            route.push(provinces[index].id);
        }
        route.reverse();
        Some(WeightedPath {
            provinces: route,
            cost,
            distance: Fx::from_raw(self.labels[target].distance),
        })
    }

    /// The tree of the last search, which must have run to its end from `source`.
    pub(crate) fn tree(&self, graph: &MapGraph, source: ProvinceId) -> PathTree {
        let labels = self.labels.iter();
        PathTree {
            source,
            ids: graph
                .provinces()
                .iter()
                .map(|province| province.id)
                .collect(),
            cost: labels.clone().map(|label| label.cost).collect(),
            distance: labels.clone().map(|label| label.distance).collect(),
            predecessor: labels.map(|label| label.predecessor).collect(),
        }
    }
}

/// The cheapest routes from `from` to every province it can reach; `None` when `from` is
/// not a province. When `from` itself may not be entered nothing is reachable.
pub fn shortest_path_tree(query: &NavQuery<'_>, from: ProvinceId) -> Option<PathTree> {
    let graph = query.map.graph();
    let source = graph.index_of(from)?;
    let mut scratch = PathScratch::new();
    scratch.search(query, source, None, None);
    Some(scratch.tree(graph, from))
}

/// The cheapest route from `from` to `to`, or `None` when either end is unknown or may not
/// be entered, or no route exists. The route equals the one [`shortest_path_tree`] gives.
pub fn find_path(query: &NavQuery<'_>, from: ProvinceId, to: ProvinceId) -> Option<WeightedPath> {
    let graph = query.map.graph();
    let (source, target) = (graph.index_of(from)?, graph.index_of(to)?);
    let mut scratch = PathScratch::new();
    scratch.search(query, source, Some(target), None);
    scratch.path_to(graph, target)
}
