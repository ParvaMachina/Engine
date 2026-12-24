//! The geography of a baked map: regions, terrain, typed edges, features and georeference.
//!
//! Format version 2 of the artifact adds this block next to the province graph. Everything in
//! it is baked, fixed and integer (ADR-020). A [`Geography`] is always consistent with the
//! graph it is built for: [`Geography::new`] checks every reference, so a reader that holds
//! one can look things up without further validation.
//!
//! Version 1 artifacts carry none of it; they read as [`Geography::legacy`]: one root region
//! holding every province, no terrain, no edge kinds, no features and no georeference.

use serde::{Deserialize, Serialize};

use crate::feature::{EdgeKind, EdgeKindId, EdgeKindLink, Feature, FeatureId, FeatureMember};
use crate::graph::{MapGraph, ProvinceId};
use crate::projection::{Georef, GeorefError};
use crate::region::{Region, RegionError, RegionId, check_regions, valid_key};
use crate::terrain::{Terrain, TerrainId, valid_attrs};

/// The plain data of a [`Geography`], as stored in the artifact.
///
/// Every list is sorted: the invariants (ascending ids, one entry per province, links as
/// `a < b`) make equal geographies encode to equal bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeographyData {
    /// The region tree, ascending by id.
    pub regions: Vec<Region>,
    /// The leaf region of every province: one entry per province, ascending by province.
    pub province_regions: Vec<(ProvinceId, RegionId)>,
    /// Terrain types, ascending by id.
    pub terrains: Vec<Terrain>,
    /// The terrain of the provinces that have one, ascending by province.
    pub province_terrains: Vec<(ProvinceId, TerrainId)>,
    /// Edge kinds, ascending by id.
    pub edge_kinds: Vec<EdgeKind>,
    /// The kind of each typed link, ascending by `(a, b)`.
    pub edge_kind_links: Vec<EdgeKindLink>,
    /// Features, ascending by id.
    pub features: Vec<Feature>,
    /// Where the raster sits on the globe, when the source says so.
    pub georef: Option<Georef>,
}

/// Why a [`GeographyData`] does not fit its graph.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GeographyError {
    /// The region tree is malformed.
    #[error("region tree: {0}")]
    Region(#[from] RegionError),
    /// A per-province list is not strictly ascending by province id.
    #[error("{list} is not strictly ascending by province (at position {position})")]
    ProvinceOrder {
        /// Which list.
        list: &'static str,
        /// Position of the offending entry.
        position: usize,
    },
    /// A per-province entry names a province the graph does not have.
    #[error("{list} names unknown province {province}")]
    UnknownProvince {
        /// Which list.
        list: &'static str,
        /// The province id.
        province: u16,
    },
    /// A province has no region.
    #[error("province {0} belongs to no region")]
    ProvinceWithoutRegion(u16),
    /// A province names a region that does not exist.
    #[error("province {province} names unknown region {region}")]
    UnknownRegion {
        /// The province.
        province: u16,
        /// The region id.
        region: u16,
    },
    /// A province is attached to a region that has children.
    #[error("province {province} belongs to region {region}, which is not a leaf")]
    NotLeaf {
        /// The province.
        province: u16,
        /// The region id.
        region: u16,
    },
    /// A record list (terrains, edge kinds, features) is not ascending, or an id is zero.
    #[error("{list} ids must be non-zero and strictly ascending (at position {position})")]
    IdOrder {
        /// Which list.
        list: &'static str,
        /// Position of the offending entry.
        position: usize,
    },
    /// A record key is empty, too long, or used twice in its list.
    #[error("{list} entry {id} has an invalid or duplicate key")]
    Key {
        /// Which list.
        list: &'static str,
        /// The record id.
        id: u16,
    },
    /// A record's attributes are out of bounds, badly named or not ascending.
    #[error("{list} entry {id} has invalid attributes")]
    Attrs {
        /// Which list.
        list: &'static str,
        /// The record id.
        id: u16,
    },
    /// A province names a terrain that does not exist.
    #[error("province {province} names unknown terrain {terrain}")]
    UnknownTerrain {
        /// The province.
        province: u16,
        /// The terrain id.
        terrain: u16,
    },
    /// A typed link is not `a < b`, repeats or is out of order.
    #[error("edge kind links must be strictly ascending with a < b (at position {0})")]
    LinkOrder(usize),
    /// A typed link names a pair the graph does not link.
    #[error("edge kind link {0}-{1} is not a link of the graph")]
    UnknownLink(u16, u16),
    /// A typed link names an edge kind that does not exist.
    #[error("edge kind link {a}-{b} names unknown edge kind {kind}")]
    UnknownEdgeKind {
        /// One end.
        a: u16,
        /// The other end.
        b: u16,
        /// The edge kind id.
        kind: u16,
    },
    /// A feature has no members, or its members are not strictly ascending.
    #[error("feature {0} has no members or its members are not strictly ascending")]
    FeatureMembers(u16),
    /// A feature member names a province or link the graph does not have.
    #[error("feature {feature} names a province or link that does not exist")]
    FeatureTarget {
        /// The feature.
        feature: u16,
    },
    /// The georeference is unusable.
    #[error("georeference: {0}")]
    Georef(#[from] GeorefError),
}

/// A validated geography. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Geography {
    data: GeographyData,
}

fn check_ids<T>(
    list: &'static str,
    records: &[T],
    id_of: impl Fn(&T) -> u16,
    key_of: impl Fn(&T) -> &str,
) -> Result<(), GeographyError> {
    let mut previous = 0u16;
    for (position, record) in records.iter().enumerate() {
        let id = id_of(record);
        if id <= previous {
            return Err(GeographyError::IdOrder { list, position });
        }
        previous = id;
        if !valid_key(key_of(record)) {
            return Err(GeographyError::Key { list, id });
        }
    }
    let mut keys: Vec<(&str, u16)> = records
        .iter()
        .map(|record| (key_of(record), id_of(record)))
        .collect();
    keys.sort_unstable();
    if let Some(pair) = keys.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        return Err(GeographyError::Key {
            list,
            id: pair[1].1,
        });
    }
    Ok(())
}

impl Geography {
    /// The geography of a map that declares none (every version 1 artifact): one root region
    /// `world` with every province in it, and nothing else.
    pub fn legacy(graph: &MapGraph) -> Geography {
        let root = RegionId(1);
        Geography {
            data: GeographyData {
                regions: vec![Region {
                    id: root,
                    key: "world".to_owned(),
                    parent: None,
                    level: 0,
                }],
                province_regions: graph
                    .provinces()
                    .iter()
                    .map(|province| (province.id, root))
                    .collect(),
                ..GeographyData::default()
            },
        }
    }

    /// Validates `data` against `graph`: the region tree is a forest, every province sits in
    /// exactly one leaf region, terrains and edge kinds are well-formed and every reference
    /// resolves, features point at real provinces and links, and the georeference is usable.
    pub fn new(data: GeographyData, graph: &MapGraph) -> Result<Geography, GeographyError> {
        check_regions(&data.regions)?;
        let region_known = |id: RegionId| {
            data.regions
                .binary_search_by_key(&id.0, |region| region.id.0)
                .ok()
        };
        let mut parents: Vec<u16> = data
            .regions
            .iter()
            .filter_map(|region| region.parent.map(|parent| parent.0))
            .collect();
        parents.sort_unstable();
        let has_children = |id: RegionId| parents.binary_search(&id.0).is_ok();

        // Provinces and their regions: exactly the graph's provinces, in order.
        let mut previous = 0u16;
        for (position, &(province, region)) in data.province_regions.iter().enumerate() {
            if province.0 <= previous {
                return Err(GeographyError::ProvinceOrder {
                    list: "province_regions",
                    position,
                });
            }
            previous = province.0;
            if graph.index_of(province).is_none() {
                return Err(GeographyError::UnknownProvince {
                    list: "province_regions",
                    province: province.0,
                });
            }
            if region_known(region).is_none() {
                return Err(GeographyError::UnknownRegion {
                    province: province.0,
                    region: region.0,
                });
            }
            if has_children(region) {
                return Err(GeographyError::NotLeaf {
                    province: province.0,
                    region: region.0,
                });
            }
        }
        if let Some(missing) = graph.provinces().iter().find(|province| {
            data.province_regions
                .binary_search_by_key(&province.id.0, |&(id, _)| id.0)
                .is_err()
        }) {
            return Err(GeographyError::ProvinceWithoutRegion(missing.id.0));
        }

        // Terrains.
        check_ids("terrains", &data.terrains, |t| t.id.0, |t| &t.key)?;
        if let Some(terrain) = data.terrains.iter().find(|t| !valid_attrs(&t.attrs)) {
            return Err(GeographyError::Attrs {
                list: "terrains",
                id: terrain.id.0,
            });
        }
        let mut previous = 0u16;
        for (position, &(province, terrain)) in data.province_terrains.iter().enumerate() {
            if province.0 <= previous {
                return Err(GeographyError::ProvinceOrder {
                    list: "province_terrains",
                    position,
                });
            }
            previous = province.0;
            if graph.index_of(province).is_none() {
                return Err(GeographyError::UnknownProvince {
                    list: "province_terrains",
                    province: province.0,
                });
            }
            if data
                .terrains
                .binary_search_by_key(&terrain.0, |t| t.id.0)
                .is_err()
            {
                return Err(GeographyError::UnknownTerrain {
                    province: province.0,
                    terrain: terrain.0,
                });
            }
        }

        // Edge kinds and the links that carry one.
        check_ids("edge_kinds", &data.edge_kinds, |k| k.id.0, |k| &k.key)?;
        if let Some(kind) = data.edge_kinds.iter().find(|k| !valid_attrs(&k.attrs)) {
            return Err(GeographyError::Attrs {
                list: "edge_kinds",
                id: kind.id.0,
            });
        }
        let mut last: Option<(u16, u16)> = None;
        for (position, link) in data.edge_kind_links.iter().enumerate() {
            let pair = (link.a.0, link.b.0);
            if link.a.0 >= link.b.0 || last.is_some_and(|last| pair <= last) {
                return Err(GeographyError::LinkOrder(position));
            }
            last = Some(pair);
            if graph.edge(link.a, link.b).is_none() {
                return Err(GeographyError::UnknownLink(pair.0, pair.1));
            }
            if data
                .edge_kinds
                .binary_search_by_key(&link.kind.0, |k| k.id.0)
                .is_err()
            {
                return Err(GeographyError::UnknownEdgeKind {
                    a: pair.0,
                    b: pair.1,
                    kind: link.kind.0,
                });
            }
        }

        // Features.
        check_ids("features", &data.features, |f| f.id.0, |f| &f.key)?;
        for feature in &data.features {
            let ascending = feature.members.windows(2).all(|pair| pair[0] < pair[1]);
            if feature.members.is_empty() || !ascending {
                return Err(GeographyError::FeatureMembers(feature.id.0));
            }
            let real = feature.members.iter().all(|member| match *member {
                FeatureMember::Province(province) => graph.index_of(province).is_some(),
                FeatureMember::Edge(a, b) => a < b && graph.edge(a, b).is_some(),
            });
            if !real {
                return Err(GeographyError::FeatureTarget {
                    feature: feature.id.0,
                });
            }
        }

        if let Some(georef) = &data.georef {
            georef.validate()?;
        }
        Ok(Geography { data })
    }

    /// The stored data.
    pub fn data(&self) -> &GeographyData {
        &self.data
    }

    /// Every region, ascending by id.
    pub fn regions(&self) -> &[Region] {
        &self.data.regions
    }

    /// A region by id.
    pub fn region(&self, id: RegionId) -> Option<&Region> {
        self.data
            .regions
            .binary_search_by_key(&id.0, |region| region.id.0)
            .ok()
            .map(|index| &self.data.regions[index])
    }

    /// The region with the given key.
    pub fn region_by_key(&self, key: &str) -> Option<&Region> {
        self.data.regions.iter().find(|region| region.key == key)
    }

    /// The regions directly inside `id`, ascending by id.
    pub fn children(&self, id: RegionId) -> impl Iterator<Item = &Region> {
        self.data
            .regions
            .iter()
            .filter(move |region| region.parent == Some(id))
    }

    /// `true` for a region that holds no other region; `false` for an unknown id.
    pub fn is_leaf(&self, id: RegionId) -> bool {
        self.region(id).is_some() && self.children(id).next().is_none()
    }

    /// `id` followed by its parent, grandparent and so on up to the root; empty for an
    /// unknown id.
    pub fn lineage(&self, id: RegionId) -> impl Iterator<Item = &Region> {
        let mut next = self.region(id);
        std::iter::from_fn(move || {
            let current = next?;
            next = current.parent.and_then(|parent| self.region(parent));
            Some(current)
        })
    }

    /// The leaf region a province belongs to.
    pub fn region_of(&self, province: ProvinceId) -> Option<RegionId> {
        self.data
            .province_regions
            .binary_search_by_key(&province.0, |&(id, _)| id.0)
            .ok()
            .map(|index| self.data.province_regions[index].1)
    }

    /// The provinces inside `region`, itself or any descendant, ascending by id.
    pub fn provinces_in(&self, region: RegionId) -> Vec<ProvinceId> {
        self.data
            .province_regions
            .iter()
            .filter(|&&(_, leaf)| self.lineage(leaf).any(|r| r.id == region))
            .map(|&(province, _)| province)
            .collect()
    }

    /// Every terrain type, ascending by id.
    pub fn terrains(&self) -> &[Terrain] {
        &self.data.terrains
    }

    /// A terrain type by id.
    pub fn terrain(&self, id: TerrainId) -> Option<&Terrain> {
        self.data
            .terrains
            .binary_search_by_key(&id.0, |terrain| terrain.id.0)
            .ok()
            .map(|index| &self.data.terrains[index])
    }

    /// The terrain of a province, `None` when it has none.
    pub fn terrain_of(&self, province: ProvinceId) -> Option<&Terrain> {
        let index = self
            .data
            .province_terrains
            .binary_search_by_key(&province.0, |&(id, _)| id.0)
            .ok()?;
        self.terrain(self.data.province_terrains[index].1)
    }

    /// Every edge kind, ascending by id.
    pub fn edge_kinds(&self) -> &[EdgeKind] {
        &self.data.edge_kinds
    }

    /// An edge kind by id.
    pub fn edge_kind(&self, id: EdgeKindId) -> Option<&EdgeKind> {
        self.data
            .edge_kinds
            .binary_search_by_key(&id.0, |kind| kind.id.0)
            .ok()
            .map(|index| &self.data.edge_kinds[index])
    }

    /// The kind of the link between two provinces, in either order; `None` for an untyped
    /// link or no link.
    pub fn edge_kind_between(&self, a: ProvinceId, b: ProvinceId) -> Option<&EdgeKind> {
        let (low, high) = if a <= b { (a, b) } else { (b, a) };
        let index = self
            .data
            .edge_kind_links
            .binary_search_by_key(&(low.0, high.0), |link| (link.a.0, link.b.0))
            .ok()?;
        self.edge_kind(self.data.edge_kind_links[index].kind)
    }

    /// Every feature, ascending by id.
    pub fn features(&self) -> &[Feature] {
        &self.data.features
    }

    /// A feature by id.
    pub fn feature(&self, id: FeatureId) -> Option<&Feature> {
        self.data
            .features
            .binary_search_by_key(&id.0, |feature| feature.id.0)
            .ok()
            .map(|index| &self.data.features[index])
    }

    /// The georeference, when the map has one.
    pub fn georef(&self) -> Option<&Georef> {
        self.data.georef.as_ref()
    }
}
