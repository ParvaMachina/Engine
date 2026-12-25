//! Provinces and the province graph.
//!
//! The graph is stored in CSR form: provinces sorted by id, and for every
//! province its neighbours sorted by id. Every link exists in both directions
//! with identical data. Distances are [`Fx`] map pixels measured between
//! province centres across the shortest horizontal wrap.
//!
//! Structural facts about a link live in [`EdgeFlags`]. What a game calls a link
//! (a river crossing, a mountain pass) is a separate, game-defined
//! [`EdgeKind`](crate::feature::EdgeKind) kept next to the graph in the map's
//! [`Geography`](crate::geography::Geography).

use parva_det::Fx;
use serde::{Deserialize, Serialize};

/// Serde adapter storing an [`Fx`] as its raw `i64`.
pub(crate) mod fx_raw {
    use parva_det::Fx;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &Fx, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i64(value.raw())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Fx, D::Error> {
        i64::deserialize(deserializer).map(Fx::from_raw)
    }
}

/// A province id as it appears in the raster. `0` is reserved for "no province".
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProvinceId(pub u16);

/// What a province is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ProvinceKind {
    /// Land.
    Land,
    /// Sea or lake; traversed by sea movement.
    Water,
    /// Never traversed by any movement.
    Impassable,
}

/// One baked province.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Province {
    /// Id in the raster.
    pub id: ProvinceId,
    /// Stable string key from the map source.
    pub key: String,
    /// Land, water or impassable.
    pub kind: ProvinceKind,
    /// Representative point in pixels (label anchor and distance origin).
    pub center: [i32; 2],
    /// Bounding box `[min_x, min_y, max_x, max_y]` in pixels, inclusive. A province that
    /// crosses the seam is unwrapped, so `min_x`/`max_x` may leave `0..width`.
    pub aabb: [i32; 4],
    /// Number of raster pixels the province covers.
    pub pixel_count: u32,
}

/// How a mover gets from one province to the next across a link.
///
/// This is the land/sea transition rule of the map, derived from the two province kinds
/// and the link flags alone: land to land is a march, water to water a voyage, and a
/// link between land and water is an embarkation or a landing. Nothing crosses a
/// blocked link or enters an impassable province.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Traversal {
    /// Land to land.
    Land,
    /// Water to water.
    Sea,
    /// Land to water.
    Embark,
    /// Water to land.
    Disembark,
}

impl Traversal {
    /// The transition from a `from` province into a `to` province, `None` when the
    /// pair can never be traversed (an impassable end) or `blocked` is set.
    pub const fn between(from: ProvinceKind, to: ProvinceKind, blocked: bool) -> Option<Traversal> {
        if blocked {
            return None;
        }
        match (from, to) {
            (ProvinceKind::Land, ProvinceKind::Land) => Some(Traversal::Land),
            (ProvinceKind::Water, ProvinceKind::Water) => Some(Traversal::Sea),
            (ProvinceKind::Land, ProvinceKind::Water) => Some(Traversal::Embark),
            (ProvinceKind::Water, ProvinceKind::Land) => Some(Traversal::Disembark),
            _ => None,
        }
    }

    /// `true` when the transition changes between land and water.
    pub const fn changes_medium(self) -> bool {
        matches!(self, Traversal::Embark | Traversal::Disembark)
    }
}

/// Bit flags describing a graph link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeFlags(pub u16);

impl EdgeFlags {
    /// No flags.
    pub const NONE: EdgeFlags = EdgeFlags(0);
    /// The two provinces share a pixel border.
    pub const BORDER: EdgeFlags = EdgeFlags(1);
    /// Both provinces are land.
    pub const LAND: EdgeFlags = EdgeFlags(2);
    /// One land and one water province.
    pub const COAST: EdgeFlags = EdgeFlags(4);
    /// Both provinces are water.
    pub const SEA: EdgeFlags = EdgeFlags(8);
    /// A strait link from the map overrides.
    pub const STRAIT: EdgeFlags = EdgeFlags(16);
    /// A canal link from the map overrides.
    pub const CANAL: EdgeFlags = EdgeFlags(32);
    /// Movement across the link is forbidden.
    pub const BLOCKED: EdgeFlags = EdgeFlags(64);
    /// Every defined flag.
    pub const ALL: EdgeFlags = EdgeFlags(127);

    /// `true` when every flag of `other` is set.
    pub const fn contains(self, other: EdgeFlags) -> bool {
        self.0 & other.0 == other.0
    }

    /// The union of both flag sets.
    pub const fn union(self, other: EdgeFlags) -> EdgeFlags {
        EdgeFlags(self.0 | other.0)
    }
}

/// A directed half of a graph link, owned by the province it leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    /// Province at the other end.
    pub to: ProvinceId,
    /// Centre-to-centre distance, always positive.
    #[serde(with = "fx_raw")]
    pub distance: Fx,
    /// Link flags.
    pub flags: EdgeFlags,
    /// Length of the shared border in pixel edges (`0` for a link that is not a border).
    pub border_length: u32,
}

/// An undirected link used to build a [`MapGraph`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    /// One end.
    pub a: ProvinceId,
    /// The other end.
    pub b: ProvinceId,
    /// Centre-to-centre distance; must be positive.
    pub distance: Fx,
    /// Link flags.
    pub flags: EdgeFlags,
    /// Shared border length in pixel edges.
    pub border_length: u32,
}

/// Why a [`MapGraph`] is not well formed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GraphError {
    /// Province ids must be non-zero and strictly ascending.
    #[error("province ids must be non-zero and strictly ascending (at position {0})")]
    ProvinceOrder(usize),
    /// The offset table does not describe the edge list.
    #[error("edge offsets are inconsistent")]
    Offsets,
    /// A link names a province that does not exist.
    #[error("link refers to unknown province {0}")]
    UnknownProvince(u16),
    /// A link joins a province to itself.
    #[error("province {0} links to itself")]
    SelfLink(u16),
    /// Neighbours of one province must be strictly ascending (no duplicates).
    #[error("neighbours of province {0} are not strictly ascending")]
    EdgeOrder(u16),
    /// A link has no distance or a negative one.
    #[error("link {0}-{1} has a non-positive distance")]
    Distance(u16, u16),
    /// The reverse half of a link is missing or differs.
    #[error("link {0}-{1} is not symmetric")]
    Asymmetric(u16, u16),
}

/// The province graph. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapGraph {
    provinces: Vec<Province>,
    offsets: Vec<u32>,
    edges: Vec<Edge>,
}

impl MapGraph {
    /// Builds a graph from its CSR parts and verifies every invariant.
    pub fn from_parts(
        provinces: Vec<Province>,
        offsets: Vec<u32>,
        edges: Vec<Edge>,
    ) -> Result<MapGraph, GraphError> {
        let mut previous = 0u16;
        for (position, province) in provinces.iter().enumerate() {
            if province.id.0 <= previous {
                return Err(GraphError::ProvinceOrder(position));
            }
            previous = province.id.0;
        }
        if offsets.len() != provinces.len() + 1
            || offsets.first() != Some(&0)
            || offsets.last().map(|&end| end as usize) != Some(edges.len())
            || offsets.windows(2).any(|pair| pair[0] > pair[1])
        {
            return Err(GraphError::Offsets);
        }
        let graph = MapGraph {
            provinces,
            offsets,
            edges,
        };
        for (index, province) in graph.provinces.iter().enumerate() {
            let range = graph.range_of(index);
            let mut last = 0u16;
            for edge in &graph.edges[range] {
                if graph.index_of(edge.to).is_none() {
                    return Err(GraphError::UnknownProvince(edge.to.0));
                }
                if edge.to == province.id {
                    return Err(GraphError::SelfLink(province.id.0));
                }
                if edge.to.0 <= last {
                    return Err(GraphError::EdgeOrder(province.id.0));
                }
                last = edge.to.0;
                if edge.distance <= Fx::ZERO {
                    return Err(GraphError::Distance(province.id.0, edge.to.0));
                }
                let symmetric = graph.edge(edge.to, province.id).is_some_and(|reverse| {
                    reverse.distance == edge.distance
                        && reverse.flags == edge.flags
                        && reverse.border_length == edge.border_length
                });
                if !symmetric {
                    return Err(GraphError::Asymmetric(province.id.0, edge.to.0));
                }
            }
        }
        Ok(graph)
    }

    /// Builds a graph from provinces (sorted by id) and undirected links in any order.
    pub fn from_links(provinces: Vec<Province>, links: &[Link]) -> Result<MapGraph, GraphError> {
        let mut directed: Vec<(u16, u16, Edge)> = Vec::with_capacity(links.len() * 2);
        for link in links {
            for (from, to) in [(link.a, link.b), (link.b, link.a)] {
                directed.push((
                    from.0,
                    to.0,
                    Edge {
                        to,
                        distance: link.distance,
                        flags: link.flags,
                        border_length: link.border_length,
                    },
                ));
            }
        }
        directed.sort_by_key(|&(from, to, _)| (from, to));
        let mut offsets = vec![0u32; provinces.len() + 1];
        for &(from, _, _) in &directed {
            let index = provinces
                .binary_search_by_key(&from, |province| province.id.0)
                .map_err(|_| GraphError::UnknownProvince(from))?;
            offsets[index + 1] += 1;
        }
        for index in 0..provinces.len() {
            offsets[index + 1] += offsets[index];
        }
        let edges = directed.into_iter().map(|(_, _, edge)| edge).collect();
        MapGraph::from_parts(provinces, offsets, edges)
    }

    fn range_of(&self, index: usize) -> core::ops::Range<usize> {
        self.offsets[index] as usize..self.offsets[index + 1] as usize
    }

    /// CSR offsets, one more than the number of provinces.
    pub fn offsets(&self) -> &[u32] {
        &self.offsets
    }

    /// Every directed edge, grouped by source province.
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// Provinces sorted by id.
    pub fn provinces(&self) -> &[Province] {
        &self.provinces
    }

    /// Number of provinces.
    pub fn province_count(&self) -> usize {
        self.provinces.len()
    }

    /// Number of undirected links.
    pub fn link_count(&self) -> usize {
        self.edges.len() / 2
    }

    /// Dense index of a province, `None` when the id is unknown.
    pub fn index_of(&self, id: ProvinceId) -> Option<usize> {
        self.provinces
            .binary_search_by_key(&id.0, |province| province.id.0)
            .ok()
    }

    /// A province by id.
    pub fn province(&self, id: ProvinceId) -> Option<&Province> {
        self.index_of(id).map(|index| &self.provinces[index])
    }

    /// The links leaving a province, ascending by neighbour id; empty for an unknown id.
    pub fn edges_of(&self, id: ProvinceId) -> &[Edge] {
        match self.index_of(id) {
            Some(index) => &self.edges[self.range_of(index)],
            None => &[],
        }
    }

    /// The link from `from` to `to`.
    pub fn edge(&self, from: ProvinceId, to: ProvinceId) -> Option<&Edge> {
        let edges = self.edges_of(from);
        edges
            .binary_search_by_key(&to.0, |edge| edge.to.0)
            .ok()
            .map(|position| &edges[position])
    }

    /// How a mover crosses the link `from` to `to`; `None` when there is no such link, the link
    /// is blocked, or one end is impassable. See [`Traversal`].
    pub fn traversal(&self, from: ProvinceId, to: ProvinceId) -> Option<Traversal> {
        let edge = self.edge(from, to)?;
        Traversal::between(
            self.province(from)?.kind,
            self.province(to)?.kind,
            edge.flags.contains(EdgeFlags::BLOCKED),
        )
    }

    /// `true` for a land province that touches water.
    pub fn is_coastal(&self, id: ProvinceId) -> bool {
        self.province(id)
            .is_some_and(|province| province.kind == ProvinceKind::Land)
            && self
                .edges_of(id)
                .iter()
                .any(|edge| edge.flags.contains(EdgeFlags::COAST))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn province(id: u16, kind: ProvinceKind) -> Province {
        Province {
            id: ProvinceId(id),
            key: format!("p{id}"),
            kind,
            center: [0, 0],
            aabb: [0, 0, 0, 0],
            pixel_count: 1,
        }
    }

    fn link(a: u16, b: u16, distance: i64, flags: EdgeFlags) -> Link {
        Link {
            a: ProvinceId(a),
            b: ProvinceId(b),
            distance: Fx::from_int(distance),
            flags,
            border_length: 1,
        }
    }

    #[test]
    fn builds_symmetric_csr() {
        let provinces = vec![
            province(1, ProvinceKind::Land),
            province(2, ProvinceKind::Land),
            province(5, ProvinceKind::Water),
        ];
        let links = [
            link(5, 1, 7, EdgeFlags::COAST),
            link(1, 2, 3, EdgeFlags::LAND),
        ];
        let graph = MapGraph::from_links(provinces, &links).unwrap();
        assert_eq!(graph.link_count(), 2);
        assert_eq!(graph.edges_of(ProvinceId(1)).len(), 2);
        assert_eq!(
            graph.edge(ProvinceId(2), ProvinceId(1)).unwrap().distance,
            Fx::from_int(3)
        );
        assert!(graph.is_coastal(ProvinceId(1)));
        assert!(!graph.is_coastal(ProvinceId(2)));
        assert!(!graph.is_coastal(ProvinceId(5)));
    }

    #[test]
    fn traversal_follows_province_kinds_and_blocking() {
        let provinces = vec![
            province(1, ProvinceKind::Land),
            province(2, ProvinceKind::Land),
            province(3, ProvinceKind::Water),
            province(4, ProvinceKind::Impassable),
        ];
        let links = [
            link(1, 2, 3, EdgeFlags::LAND.union(EdgeFlags::BLOCKED)),
            link(1, 3, 3, EdgeFlags::COAST),
            link(1, 4, 3, EdgeFlags::BORDER),
        ];
        let graph = MapGraph::from_links(provinces, &links).unwrap();
        let t = |a: u16, b: u16| graph.traversal(ProvinceId(a), ProvinceId(b));
        assert_eq!(t(1, 2), None, "blocked");
        assert_eq!(t(1, 3), Some(Traversal::Embark));
        assert_eq!(t(3, 1), Some(Traversal::Disembark));
        assert_eq!(t(1, 4), None, "impassable");
        assert_eq!(t(2, 3), None, "no link");
        assert_eq!(
            Traversal::between(ProvinceKind::Water, ProvinceKind::Water, false),
            Some(Traversal::Sea)
        );
        assert!(Traversal::Embark.changes_medium());
        assert!(!Traversal::Land.changes_medium());
    }

    #[test]
    fn rejects_malformed_input() {
        let two = || {
            vec![
                province(1, ProvinceKind::Land),
                province(2, ProvinceKind::Land),
            ]
        };
        assert_eq!(
            MapGraph::from_links(two(), &[link(1, 1, 1, EdgeFlags::NONE)]),
            Err(GraphError::SelfLink(1))
        );
        assert_eq!(
            MapGraph::from_links(two(), &[link(1, 9, 1, EdgeFlags::NONE)]),
            Err(GraphError::UnknownProvince(9))
        );
        assert_eq!(
            MapGraph::from_links(two(), &[link(1, 2, 0, EdgeFlags::NONE)]),
            Err(GraphError::Distance(1, 2))
        );
        assert_eq!(
            MapGraph::from_links(
                two(),
                &[
                    link(1, 2, 1, EdgeFlags::NONE),
                    link(2, 1, 1, EdgeFlags::NONE)
                ]
            ),
            Err(GraphError::EdgeOrder(1))
        );
        let unsorted = vec![
            province(2, ProvinceKind::Land),
            province(1, ProvinceKind::Land),
        ];
        assert_eq!(
            MapGraph::from_links(unsorted, &[]),
            Err(GraphError::ProvinceOrder(1))
        );
    }
}
