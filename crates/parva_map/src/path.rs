//! Shortest paths over the province graph.
//!
//! Dijkstra with a fully deterministic tie-break: among routes of equal total
//! distance, the one whose predecessor has the lowest province id wins at every
//! node, applied from the destination backwards. The result depends only on the
//! graph, never on heap or insertion order.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use parva_det::Fx;

use crate::graph::{EdgeFlags, MapGraph, ProvinceId, ProvinceKind};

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
