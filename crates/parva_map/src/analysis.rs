//! Map analysis: questions about many provinces at once.
//!
//! Every function here is a pure function of its arguments (ADR-010): it keeps no state, the
//! result belongs to the caller, and equal inputs give equal results on every platform.
//!
//! - [`distance_field`]: the cost to every province from the nearest of several sources. A
//!   province without a value in a field built without a limit is unreachable.
//! - [`components`]: the connected areas of equal key, for every key in one pass (the
//!   territories of every owner, or the land masses and seas).
//! - [`within_hops`]: the provinces at most a number of links away.
//! - [`within_box`]: the provinces whose centre lies in a rectangle of the map.
//!
//! [`distance_field`] moves like the pathfinder: it reads a [`NavQuery`]. [`components`] and
//! [`within_hops`] read the graph alone, so they follow the rule of the map itself,
//! [`MapGraph::traversal`]: a link that is blocked, or has an impassable end, connects
//! nothing.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};

use crate::graph::{EdgeFlags, MapGraph, ProvinceId, Traversal};
use crate::path::{NavQuery, UNREACHED};

/// Marks a province of a [`DistanceField`] without a source; id `0` is never a province.
const NO_SOURCE: ProvinceId = ProvinceId(0);
/// Marks a province of [`Components`] that belongs to none.
const NO_COMPONENT: u32 = u32::MAX;

/// Why an analysis could not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AnalysisError {
    /// A province id that is not in the map.
    #[error("unknown province {}", .0.0)]
    UnknownProvince(ProvinceId),
}

// ---------------------------------------------------------------------------------------------
// Distance field
// ---------------------------------------------------------------------------------------------

/// The cheapest cost from any source to every province, and the source it comes from.
///
/// Built by [`distance_field`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DistanceField {
    ids: Vec<ProvinceId>,
    cost: Vec<u64>,
    source: Vec<ProvinceId>,
}

impl DistanceField {
    /// The dense index of `id` when it has a value.
    fn reached(&self, id: ProvinceId) -> Option<usize> {
        let index = self.ids.binary_search(&id).ok()?;
        (self.cost[index] != UNREACHED).then_some(index)
    }

    /// Cheapest cost from the nearest source to `id`; `None` when the province is unknown,
    /// unreachable or farther than the limit.
    pub fn cost_to(&self, id: ProvinceId) -> Option<u64> {
        self.reached(id).map(|index| self.cost[index])
    }

    /// The source that reaches `id` at that cost; among equally near sources, the one with
    /// the lowest id. `None` exactly when [`cost_to`](Self::cost_to) is.
    pub fn source_of(&self, id: ProvinceId) -> Option<ProvinceId> {
        self.reached(id).map(|index| self.source[index])
    }

    /// Every province with a value, as `(province, cost, nearest source)`, ascending by id.
    pub fn reachable(&self) -> impl Iterator<Item = (ProvinceId, u64, ProvinceId)> + '_ {
        self.ids
            .iter()
            .zip(&self.cost)
            .zip(&self.source)
            .filter(|&((_, &cost), _)| cost != UNREACHED)
            .map(|((&id, &cost), &source)| (id, cost, source))
    }

    /// Bytes the field holds on the heap.
    pub fn memory_bytes(&self) -> usize {
        self.ids.len() * size_of::<ProvinceId>()
            + self.cost.len() * size_of::<u64>()
            + self.source.len() * size_of::<ProvinceId>()
    }
}

/// The cheapest cost from the nearest of `sources` to every province, under the costs and
/// restrictions of `query`.
///
/// Costs are those of the pathfinder ([`find_path`](crate::path::find_path)), measured in the
/// direction of travel away from a source. Among equally near sources the lowest id wins, so
/// the order of `sources` (and a repeated id) changes nothing. A source of a province kind
/// the mover may not enter reaches nothing, not even itself. As for the pathfinder, only the
/// kind is checked at a source: one that the overrides close, or whose terrain is denied, can
/// still be left. With a `limit`, only provinces whose cost is at most that have a value, and
/// the search does not go beyond it. No sources give an empty field.
///
/// # Errors
///
/// [`AnalysisError::UnknownProvince`] with the lowest source that is not in the map.
pub fn distance_field(
    query: &NavQuery<'_>,
    sources: &[ProvinceId],
    limit: Option<u64>,
) -> Result<DistanceField, AnalysisError> {
    let map = query.map();
    let graph = map.graph();
    let provinces = graph.provinces();
    let offsets = graph.offsets();
    if let Some(&unknown) = sources
        .iter()
        .filter(|&&id| graph.index_of(id).is_none())
        .min()
    {
        return Err(AnalysisError::UnknownProvince(unknown));
    }

    let mut cost = vec![UNREACHED; provinces.len()];
    let mut source = vec![NO_SOURCE; provinces.len()];
    let mut heap = BinaryHeap::new();
    for &id in sources {
        let Some(node) = graph.index_of(id) else {
            continue;
        };
        if cost[node] != 0 && query.passability().allows_province(provinces[node].kind) {
            cost[node] = 0;
            source[node] = id;
            heap.push(Reverse((0u64, node)));
        }
    }

    while let Some(Reverse((spent, node))) = heap.pop() {
        if spent != cost[node] {
            continue;
        }
        for edge in offsets[node] as usize..offsets[node + 1] as usize {
            let next = map.target_at(edge);
            let Some(step) = query.step(node, edge, next) else {
                continue;
            };
            let candidate = spent.saturating_add(step);
            if candidate == UNREACHED || limit.is_some_and(|limit| candidate > limit) {
                continue;
            }
            // Every step costs at least 1, so every optimal predecessor of `next` is popped
            // before `next` is: the lowest source among them has claimed it by then.
            if candidate < cost[next] {
                cost[next] = candidate;
                source[next] = source[node];
                heap.push(Reverse((candidate, next)));
            } else if candidate == cost[next] && source[node] < source[next] {
                source[next] = source[node];
            }
        }
    }

    Ok(DistanceField {
        ids: provinces.iter().map(|province| province.id).collect(),
        cost,
        source,
    })
}

// ---------------------------------------------------------------------------------------------
// Connectivity
// ---------------------------------------------------------------------------------------------

/// The dense indices of the provinces the province at `node` is connected to.
fn neighbours(graph: &MapGraph, node: usize) -> impl Iterator<Item = usize> + '_ {
    let provinces = graph.provinces();
    let from = &provinces[node];
    graph.edges_of(from.id).iter().filter_map(move |edge| {
        let next = graph.index_of(edge.to)?;
        let blocked = edge.flags.contains(EdgeFlags::BLOCKED);
        Traversal::between(from.kind, provinces[next].kind, blocked).map(|_| next)
    })
}

/// The connected areas of a map by key. Built by [`components`].
///
/// Components are numbered from 0 in the order of their lowest province id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Components<K> {
    ids: Vec<ProvinceId>,
    /// Component of every province, by dense index.
    component: Vec<u32>,
    keys: Vec<K>,
    /// `members[offsets[c]..offsets[c + 1]]` are the provinces of component `c`.
    offsets: Vec<u32>,
    members: Vec<ProvinceId>,
}

impl<K: Copy> Components<K> {
    /// The number of components.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// `true` when no province has a key.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The component of a province; `None` when the province is unknown or has no key.
    pub fn component_of(&self, id: ProvinceId) -> Option<usize> {
        let index = self.ids.binary_search(&id).ok()?;
        let component = self.component[index];
        (component != NO_COMPONENT).then_some(component as usize)
    }

    /// The key every province of `component` has; `None` for a number out of range.
    pub fn key(&self, component: usize) -> Option<K> {
        self.keys.get(component).copied()
    }

    /// The provinces of `component`, ascending by id; empty for a number out of range.
    pub fn members(&self, component: usize) -> &[ProvinceId] {
        if component >= self.keys.len() {
            return &[];
        }
        &self.members[self.offsets[component] as usize..self.offsets[component + 1] as usize]
    }

    /// Every component as `(key, provinces)`, in number order.
    pub fn iter(&self) -> impl Iterator<Item = (K, &[ProvinceId])> {
        self.keys
            .iter()
            .enumerate()
            .map(|(component, &key)| (key, self.members(component)))
    }
}

/// The connected areas of provinces with equal keys.
///
/// Two neighbours are in one component when their keys are equal and the link between them
/// can be crossed (see the [module docs](self)). A province whose key is `None` is in no
/// component. With the owner as the key this gives the territories of every owner; with the
/// province kind as the key, the land masses and seas. `key` is called once per province.
pub fn components<K: Ord + Copy>(
    graph: &MapGraph,
    key: impl Fn(ProvinceId) -> Option<K>,
) -> Components<K> {
    let provinces = graph.provinces();
    let ids: Vec<ProvinceId> = provinces.iter().map(|province| province.id).collect();
    let key_of: Vec<Option<K>> = ids.iter().map(|&id| key(id)).collect();

    let mut component = vec![NO_COMPONENT; ids.len()];
    let mut keys = Vec::new();
    let mut sizes: Vec<u32> = Vec::new();
    let mut open = Vec::new();
    for start in 0..ids.len() {
        let Some(wanted) = key_of[start] else {
            continue;
        };
        if component[start] != NO_COMPONENT {
            continue;
        }
        // Province ids are non-zero `u16` values, so there are fewer than `NO_COMPONENT`.
        let number = keys.len() as u32;
        let mut size = 1;
        component[start] = number;
        open.push(start);
        while let Some(node) = open.pop() {
            for next in neighbours(graph, node) {
                if component[next] == NO_COMPONENT && key_of[next] == Some(wanted) {
                    component[next] = number;
                    size += 1;
                    open.push(next);
                }
            }
        }
        keys.push(wanted);
        sizes.push(size);
    }

    let mut offsets = Vec::with_capacity(sizes.len() + 1);
    let mut total = 0u32;
    offsets.push(total);
    for size in sizes {
        total += size;
        offsets.push(total);
    }
    // Filling in province order leaves the members of every component ascending.
    let mut cursor = offsets.clone();
    let mut members = vec![NO_SOURCE; total as usize];
    for (&id, &number) in ids.iter().zip(&component) {
        if number != NO_COMPONENT {
            let slot = &mut cursor[number as usize];
            members[*slot as usize] = id;
            *slot += 1;
        }
    }

    Components {
        ids,
        component,
        keys,
        offsets,
        members,
    }
}

// ---------------------------------------------------------------------------------------------
// Area queries
// ---------------------------------------------------------------------------------------------

/// The provinces at most `hops` links from `from`, `from` included, ascending by id.
///
/// Only links that can be crossed count (see the [module docs](self)).
///
/// # Errors
///
/// [`AnalysisError::UnknownProvince`] when `from` is not in the map.
pub fn within_hops(
    graph: &MapGraph,
    from: ProvinceId,
    hops: u32,
) -> Result<Vec<ProvinceId>, AnalysisError> {
    let start = graph
        .index_of(from)
        .ok_or(AnalysisError::UnknownProvince(from))?;
    let provinces = graph.provinces();
    let mut seen = vec![false; provinces.len()];
    seen[start] = true;
    let mut open = VecDeque::from([(start, 0u32)]);
    while let Some((node, depth)) = open.pop_front() {
        if depth == hops {
            continue;
        }
        for next in neighbours(graph, node) {
            if !seen[next] {
                seen[next] = true;
                open.push_back((next, depth + 1));
            }
        }
    }
    Ok(provinces
        .iter()
        .zip(seen)
        .filter_map(|(province, seen)| seen.then_some(province.id))
        .collect())
}

/// A rectangle of map pixels, bounds included.
///
/// The map wraps horizontally: a box with `min_x > max_x` crosses the seam and covers
/// `x >= min_x` and `x <= max_x`. The map does not wrap vertically: a box with
/// `min_y > max_y` is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelBox {
    /// Leftmost column.
    pub min_x: i32,
    /// Topmost row.
    pub min_y: i32,
    /// Rightmost column.
    pub max_x: i32,
    /// Bottom row.
    pub max_y: i32,
}

impl PixelBox {
    /// `true` when the pixel `[x, y]` lies in the box.
    pub fn contains(self, [x, y]: [i32; 2]) -> bool {
        let across = if self.min_x <= self.max_x {
            self.min_x <= x && x <= self.max_x
        } else {
            x >= self.min_x || x <= self.max_x
        };
        across && self.min_y <= y && y <= self.max_y
    }
}

/// The provinces whose [centre](crate::graph::Province::center) lies in `area`, ascending by
/// id, whatever their kind.
pub fn within_box(graph: &MapGraph, area: PixelBox) -> Vec<ProvinceId> {
    graph
        .provinces()
        .iter()
        .filter(|province| area.contains(province.center))
        .map(|province| province.id)
        .collect()
}
