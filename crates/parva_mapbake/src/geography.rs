//! Turns the validated `geography.jsonc` into the artifact's geography block.
//!
//! Ids are assigned by sorting keys, so the block does not depend on the order of the source
//! file. A source without any region gets the single root region `world` that holds every
//! province, exactly what a format version 1 artifact reads as.

use std::collections::BTreeMap;

use parva_map::{
    EdgeKind, EdgeKindId, EdgeKindLink, Feature, FeatureId, FeatureKind, FeatureMember,
    GeographyData, Georef, Province, ProvinceId, Region, RegionId, Terrain, TerrainId,
};

use crate::source::{FeatureKindDef, GeographyDef, RecordDef};

/// Ids by key, assigned `1..` in ascending key order.
fn ids_by_key<'a>(keys: impl Iterator<Item = &'a str>) -> BTreeMap<&'a str, u16> {
    let mut sorted: Vec<&str> = keys.collect();
    sorted.sort_unstable();
    sorted
        .into_iter()
        .enumerate()
        .map(|(index, key)| (key, u16::try_from(index + 1).unwrap_or(u16::MAX)))
        .collect()
}

fn attrs(record: &RecordDef) -> Vec<(String, i64)> {
    record
        .attrs
        .iter()
        .map(|(name, &value)| (name.clone(), value))
        .collect()
}

/// Builds the geography block.
///
/// `provinces` are the baked provinces in ascending id order and `ids` maps province keys to
/// ids. The source must have passed [`crate::validate::geography`] and
/// [`crate::validate::geography_edges`].
pub fn build(
    def: &GeographyDef,
    provinces: &[Province],
    ids: &BTreeMap<&str, u16>,
) -> GeographyData {
    let by_province: BTreeMap<&str, (Option<&str>, Option<&str>)> = def
        .provinces
        .iter()
        .map(|entry| {
            (
                entry.province.as_str(),
                (entry.region.as_deref(), entry.terrain.as_deref()),
            )
        })
        .collect();

    // Regions.
    let (regions, province_regions) = if def.regions.is_empty() {
        let root = RegionId(1);
        (
            vec![Region {
                id: root,
                key: "world".to_owned(),
                parent: None,
                level: 0,
            }],
            provinces.iter().map(|p| (p.id, root)).collect(),
        )
    } else {
        let region_ids = ids_by_key(def.regions.iter().map(|r| r.key.as_str()));
        let parent_of: BTreeMap<&str, &str> = def
            .regions
            .iter()
            .filter_map(|r| r.parent.as_deref().map(|parent| (r.key.as_str(), parent)))
            .collect();
        let regions = region_ids
            .iter()
            .map(|(&key, &id)| {
                let mut level = 0u8;
                let mut node = key;
                while let Some(&parent) = parent_of.get(node) {
                    level = level.saturating_add(1);
                    node = parent;
                }
                Region {
                    id: RegionId(id),
                    key: key.to_owned(),
                    parent: parent_of
                        .get(key)
                        .map(|parent| RegionId(region_ids[parent])),
                    level,
                }
            })
            .collect();
        let province_regions = provinces
            .iter()
            .map(|province| {
                let region = by_province
                    .get(province.key.as_str())
                    .and_then(|(region, _)| *region)
                    .expect("every province names a region once validated");
                (province.id, RegionId(region_ids[region]))
            })
            .collect();
        (regions, province_regions)
    };

    // Terrains.
    let terrain_ids = ids_by_key(def.terrains.iter().map(|t| t.key.as_str()));
    let mut terrains: Vec<Terrain> = def
        .terrains
        .iter()
        .map(|t| Terrain {
            id: TerrainId(terrain_ids[t.key.as_str()]),
            key: t.key.clone(),
            attrs: attrs(t),
        })
        .collect();
    terrains.sort_by_key(|t| t.id);
    let province_terrains = provinces
        .iter()
        .filter_map(|province| {
            let terrain = by_province.get(province.key.as_str())?.1?;
            Some((province.id, TerrainId(terrain_ids[terrain])))
        })
        .collect();

    // Edge kinds and the links that carry one.
    let kind_ids = ids_by_key(def.edge_kinds.iter().map(|k| k.key.as_str()));
    let mut edge_kinds: Vec<EdgeKind> = def
        .edge_kinds
        .iter()
        .map(|k| EdgeKind {
            id: EdgeKindId(kind_ids[k.key.as_str()]),
            key: k.key.clone(),
            attrs: attrs(k),
        })
        .collect();
    edge_kinds.sort_by_key(|k| k.id);
    let mut edge_kind_links: Vec<EdgeKindLink> = def
        .edges
        .iter()
        .map(|edge| {
            let (a, b) = (ids[edge.a.as_str()], ids[edge.b.as_str()]);
            EdgeKindLink {
                a: ProvinceId(a.min(b)),
                b: ProvinceId(a.max(b)),
                kind: EdgeKindId(kind_ids[edge.kind.as_str()]),
            }
        })
        .collect();
    edge_kind_links.sort_by_key(|link| (link.a, link.b));

    // Features.
    let feature_ids = ids_by_key(def.features.iter().map(|f| f.key.as_str()));
    let mut features: Vec<Feature> = def
        .features
        .iter()
        .map(|feature| {
            let mut members: Vec<FeatureMember> = feature
                .provinces
                .iter()
                .map(|key| FeatureMember::Province(ProvinceId(ids[key.as_str()])))
                .collect();
            members.extend(feature.edges.iter().map(|[a, b]| {
                let (a, b) = (ids[a.as_str()], ids[b.as_str()]);
                FeatureMember::Edge(ProvinceId(a.min(b)), ProvinceId(a.max(b)))
            }));
            members.sort_unstable();
            Feature {
                id: FeatureId(feature_ids[feature.key.as_str()]),
                key: feature.key.clone(),
                kind: match feature.kind {
                    FeatureKindDef::River => FeatureKind::River,
                    FeatureKindDef::Strait => FeatureKind::Strait,
                    FeatureKindDef::Pass => FeatureKind::Pass,
                },
                members,
            }
        })
        .collect();
    features.sort_by_key(|f| f.id);

    GeographyData {
        regions,
        province_regions,
        terrains,
        province_terrains,
        edge_kinds,
        edge_kind_links,
        features,
        georef: def.georef.as_ref().map(|g| Georef {
            origin_microdeg: g.origin_microdeg,
            microdeg_per_px: g.microdeg_per_px,
            projection: g.projection.clone(),
        }),
    }
}
