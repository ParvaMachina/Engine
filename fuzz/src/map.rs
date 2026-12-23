//! Harness of the baked map reader (`parva_map`, `.pmap` versions 1 and 2).
//!
//! An input is one mode byte followed by an artifact. With bit 0 of the mode set, the body length
//! and the checksum of the artifact are recomputed first, so that mutations reach the body
//! decoder and the validation of the graph, borders, raster and geography.
//!
//! A map that decodes must encode back to a map equal to it, and every query must answer.

use parva_det::Fx;
use parva_map::{
    BakedMap, BorderPolyline, Borders, EdgeFlags, EdgeKind, EdgeKindId, EdgeKindLink, Feature,
    FeatureId, FeatureKind, FeatureMember, GeographyData, Georef, IdRaster, Link, MapGraph, MapPos,
    MapSize, Mobility, NavMap, NavOverrides, NavProfile, NavQuery, Passability, Province,
    ProvinceId, ProvinceKind, Region, RegionId, Terrain, TerrainId, find_path, shortest_path,
    shortest_path_tree,
};

const MODE_RESEAL: u8 = 1;

/// Magic (4), version (2), source hash (8) and body length (4).
const HEADER_LEN: usize = 18;
const CRC_LEN: usize = 4;
/// Most provinces a path is asked to.
const MAX_TARGETS: usize = 32;
/// Most items of any other list a query is made for.
const MAX_QUERIES: usize = 64;

fn reseal(input: &[u8]) -> Vec<u8> {
    let mut bytes = input.to_vec();
    if bytes.len() >= HEADER_LEN + CRC_LEN {
        let body_len = u32::try_from(bytes.len() - HEADER_LEN - CRC_LEN).unwrap_or(u32::MAX);
        bytes[14..HEADER_LEN].copy_from_slice(&body_len.to_le_bytes());
        let end = bytes.len() - CRC_LEN;
        let crc = crc32fast::hash(&bytes[..end]);
        bytes[end..].copy_from_slice(&crc.to_le_bytes());
    }
    bytes
}

fn query(map: &BakedMap) {
    let size = map.size();
    let width = i32::try_from(size.width).unwrap_or(i32::MAX);
    let height = i32::try_from(size.height).unwrap_or(i32::MAX);
    for (x, y) in [(0, 0), (-1, 0), (width - 1, height - 1), (width, height)] {
        let _ = map.pick(MapPos::from_pixels(x, y));
    }
    let borders = map.borders();
    for index in 0..borders.polylines().len().min(MAX_QUERIES) {
        assert!(
            borders.points_of(index).is_some(),
            "a polyline has no points"
        );
    }
    let geography = map.geography();
    for region in geography.regions().iter().take(MAX_QUERIES) {
        assert!(
            geography.region(region.id).is_some(),
            "a region is not found by its id"
        );
        let _ = geography.region_by_key(&region.key);
        let _ = geography.is_leaf(region.id);
        let _ = geography.children(region.id).count();
        let _ = geography.provinces_in(region.id);
        let depth = geography.lineage(region.id).take(1 << 10).count();
        assert!(depth < 1 << 10, "a region lineage does not end");
    }

    let provinces = map.graph().provinces();
    let Some(first) = provinces.first().map(|province| province.id) else {
        return;
    };
    let nav = NavMap::of(map);
    let profile = NavProfile::neutral();
    let passability = Passability::new();
    let overrides = NavOverrides::new();
    let search = NavQuery::new(&nav, &profile, &passability, &overrides);
    let tree = shortest_path_tree(&search, first);
    for province in provinces.iter().take(MAX_TARGETS) {
        let _ = geography.region_of(province.id);
        let _ = shortest_path(map.graph(), first, province.id, Mobility::Any);
        if let Some(tree) = &tree {
            let _ = tree.path_to(province.id);
        }
    }
    if let Some(last) = provinces.last() {
        let _ = find_path(&search, first, last.id);
    }
}

/// Reads `data` as a baked map, writes it back and queries it. Says whether it decoded.
pub fn run(data: &[u8]) -> bool {
    let Some((&mode, body)) = data.split_first() else {
        return false;
    };
    let resealed;
    let bytes = if mode & MODE_RESEAL == 0 {
        body
    } else {
        resealed = reseal(body);
        &resealed
    };
    let Ok(map) = BakedMap::decode(bytes) else {
        return false;
    };
    let written = map.encode().expect("a decoded map can be written");
    let again = BakedMap::decode(&written).expect("what was written decodes");
    assert!(again == map, "a map round trip changed it");
    query(&map);
    true
}

// --- seeds -----------------------------------------------------------------------------------

/// Four provinces in a strip, two columns of an 8 x 2 raster each, chained 1-2-3-4.
fn parts() -> (MapGraph, Borders, IdRaster) {
    let size = MapSize::new(8, 2).unwrap();
    let ids: Vec<u16> = (0..2).flat_map(|_| [1, 1, 2, 2, 3, 3, 4, 4]).collect();
    let provinces = (1..=4u16)
        .map(|id| {
            let min_x = i32::from(id - 1) * 2;
            Province {
                id: ProvinceId(id),
                key: format!("p{id}"),
                kind: if id == 3 {
                    ProvinceKind::Water
                } else {
                    ProvinceKind::Land
                },
                center: [min_x, 0],
                aabb: [min_x, 0, min_x + 1, 1],
                pixel_count: 4,
            }
        })
        .collect();
    let link = |a, b, flags| Link {
        a: ProvinceId(a),
        b: ProvinceId(b),
        distance: Fx::from_int(2),
        flags,
        border_length: 2,
    };
    let graph = MapGraph::from_links(
        provinces,
        &[
            link(1, 2, EdgeFlags::BORDER.union(EdgeFlags::LAND)),
            link(2, 3, EdgeFlags::BORDER.union(EdgeFlags::COAST)),
            link(3, 4, EdgeFlags::BORDER.union(EdgeFlags::COAST)),
        ],
    )
    .unwrap();
    let polyline = BorderPolyline {
        a: ProvinceId(1),
        b: ProvinceId(2),
        start: 0,
        len: 3,
    };
    let borders = Borders::new(vec![polyline], vec![[2, 0], [2, 1], [2, 2]]).unwrap();
    (graph, borders, IdRaster::new(size, ids).unwrap())
}

fn geography() -> GeographyData {
    let region = |id, key: &str, parent: Option<u16>, level| Region {
        id: RegionId(id),
        key: key.to_owned(),
        parent: parent.map(RegionId),
        level,
    };
    GeographyData {
        regions: vec![
            region(1, "continent", None, 0),
            region(2, "north", Some(1), 1),
            region(3, "south", Some(1), 1),
        ],
        province_regions: [(1, 2), (2, 2), (3, 3), (4, 3)]
            .map(|(province, region)| (ProvinceId(province), RegionId(region)))
            .to_vec(),
        terrains: vec![Terrain {
            id: TerrainId(1),
            key: "plains".to_owned(),
            attrs: vec![("cost".to_owned(), 1200)],
        }],
        province_terrains: vec![(ProvinceId(1), TerrainId(1))],
        edge_kinds: vec![EdgeKind {
            id: EdgeKindId(1),
            key: "river".to_owned(),
            attrs: vec![("cost".to_owned(), 2000)],
        }],
        edge_kind_links: vec![EdgeKindLink {
            a: ProvinceId(1),
            b: ProvinceId(2),
            kind: EdgeKindId(1),
        }],
        features: vec![Feature {
            id: FeatureId(1),
            key: "long_river".to_owned(),
            kind: FeatureKind::River,
            members: vec![FeatureMember::Edge(ProvinceId(1), ProvinceId(2))],
        }],
        georef: Some(Georef::new([10_000_000, 20_000_000], [1000, -1000], "plate").unwrap()),
    }
}

/// The version 1 artifact of a map without geography: the version 2 one less the geography block
/// at the end of its body.
fn version_one(map: &BakedMap) -> Vec<u8> {
    let mut bytes = map.encode().unwrap();
    let suffix = postcard::to_stdvec(map.geography().data()).unwrap().len();
    bytes.truncate(bytes.len() - CRC_LEN - suffix);
    bytes.extend_from_slice(&[0; CRC_LEN]);
    bytes[4..6].copy_from_slice(&1u16.to_le_bytes());
    reseal(&bytes)
}

/// Valid inputs: a version 1 map, a version 2 one without geography and one with all of it.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let (graph, borders, raster) = parts();
    let plain = BakedMap::new(0xABCD, graph, borders, raster).unwrap();
    let (graph, borders, raster) = parts();
    let full = BakedMap::with_geography(0xABCD, graph, borders, raster, geography()).unwrap();
    let input = |mode, bytes: Vec<u8>| [vec![mode], bytes].concat();
    vec![
        ("seed-v1", input(MODE_RESEAL, version_one(&plain))),
        ("seed-v2", input(0, plain.encode().unwrap())),
        (
            "seed-v2-geography",
            input(MODE_RESEAL, full.encode().unwrap()),
        ),
    ]
}
