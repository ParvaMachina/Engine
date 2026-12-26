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
        self.ids.len() * size_of::<ProvinceId>()
            + self.cost.len() * size_of::<u64>()
            + self.distance.len() * size_of::<i64>()
            + self.predecessor.len() * size_of::<u32>()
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

/// Runs the search; stops as soon as `stop_at` is settled (the tree is then complete only
/// for the provinces on the route to it). `None` when `from` is not a province.
fn search(query: &NavQuery<'_>, from: ProvinceId, stop_at: Option<usize>) -> Option<PathTree> {
    let graph = query.map.graph();
    let provinces = graph.provinces();
    let offsets = graph.offsets();
    let edges = graph.edges();
    let count = provinces.len();
    let source = graph.index_of(from)?;

    let mut cost = vec![UNREACHED; count];
    let mut distance = vec![0i64; count];
    let mut predecessor = vec![NO_PREDECESSOR; count];
    let mut settled = vec![false; count];
    if query.passability.allows_province(provinces[source].kind) {
        let mut heap = BinaryHeap::new();
        cost[source] = 0;
        heap.push(Reverse((0u64, source)));
        while let Some(Reverse((spent, node))) = heap.pop() {
            if settled[node] {
                continue;
            }
            settled[node] = true;
            if stop_at == Some(node) {
                break;
            }
            let node_id = u32::try_from(node).unwrap_or(NO_PREDECESSOR);
            let first = offsets[node] as usize;
            for (offset, link) in edges[first..offsets[node + 1] as usize].iter().enumerate() {
                let edge = first + offset;
                let next = query.map.target_at(edge);
                if settled[next] {
                    continue;
                }
                let Some(step) = query.step(node, edge, next) else {
                    continue;
                };
                let candidate = spent.saturating_add(step);
                if candidate == UNREACHED {
                    continue;
                }
                let travelled = distance[node].saturating_add(link.distance.raw());
                // Every step costs at least 1, so every optimal predecessor of `next` is settled
                // before `next` is: the lowest-id one always gets to claim it.
                if candidate < cost[next] {
                    cost[next] = candidate;
                    distance[next] = travelled;
                    predecessor[next] = node_id;
                    heap.push(Reverse((candidate, next)));
                } else if candidate == cost[next] && node_id < predecessor[next] {
                    distance[next] = travelled;
                    predecessor[next] = node_id;
                }
            }
        }
    }
    Some(PathTree {
        source: from,
        ids: provinces.iter().map(|province| province.id).collect(),
        cost,
        distance,
        predecessor,
    })
}

/// The cheapest routes from `from` to every province it can reach; `None` when `from` is
/// not a province. When `from` itself may not be entered nothing is reachable.
pub fn shortest_path_tree(query: &NavQuery<'_>, from: ProvinceId) -> Option<PathTree> {
    search(query, from, None)
}

/// The cheapest route from `from` to `to`, or `None` when either end is unknown or may not
/// be entered, or no route exists. The route equals the one [`shortest_path_tree`] gives.
pub fn find_path(query: &NavQuery<'_>, from: ProvinceId, to: ProvinceId) -> Option<WeightedPath> {
    let target = query.map.graph().index_of(to)?;
    search(query, from, Some(target))?.path_to(to)
}
