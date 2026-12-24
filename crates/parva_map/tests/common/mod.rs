//! Shared fixtures: a four-province strip map and an artifact forger.
//!
//! The forger writes artifact bytes straight from public data, bypassing the validation of
//! [`BakedMap::with_geography`], so tests can hand the reader a hostile or an old artifact.
#![allow(dead_code)]

use parva_det::Fx;
use parva_map::{
    BakedMap, BorderPolyline, Borders, Edge, EdgeFlags, GeographyData, IdRaster, Link, MapGraph,
    MapSize, Province, ProvinceId, ProvinceKind,
};
use serde::Serialize;

/// Provinces 1 and 2 are land, 3 is water, 4 is land; each covers two columns of an 8 x 2 raster
/// and the chain 1-2, 2-3, 3-4 links them.
pub fn map_parts() -> (MapGraph, Borders, IdRaster) {
    let size = MapSize::new(8, 2).unwrap();
    let ids: Vec<u16> = (0..2).flat_map(|_| [1, 1, 2, 2, 3, 3, 4, 4]).collect();
    let province = |id: u16, kind: ProvinceKind| {
        let min_x = i32::from(id - 1) * 2;
        Province {
            id: ProvinceId(id),
            key: format!("p{id}"),
            kind,
            center: [min_x, 0],
            aabb: [min_x, 0, min_x + 1, 1],
            pixel_count: 4,
        }
    };
    let provinces = vec![
        province(1, ProvinceKind::Land),
        province(2, ProvinceKind::Land),
        province(3, ProvinceKind::Water),
        province(4, ProvinceKind::Land),
    ];
    let link = |a: u16, b: u16, flags: EdgeFlags| Link {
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
    let borders = Borders::new(Vec::new(), Vec::new()).unwrap();
    (graph, borders, IdRaster::new(size, ids).unwrap())
}

/// The strip map with the legacy geography.
pub fn plain_map() -> BakedMap {
    let (graph, borders, raster) = map_parts();
    BakedMap::new(0xABCD, graph, borders, raster).unwrap()
}

#[derive(Serialize)]
struct Body {
    width: u32,
    height: u32,
    provinces: Vec<Province>,
    offsets: Vec<u32>,
    edges: Vec<Edge>,
    polylines: Vec<BorderPolyline>,
    points: Vec<[i32; 2]>,
    raster_lz4: Vec<u8>,
}

#[derive(Serialize)]
struct BodyV2<'a> {
    base: Body,
    geography: &'a GeographyData,
}

/// Artifact bytes for `map`'s graph, borders and raster. `geography` `None` writes a
/// version 1 artifact; `Some` writes version 2 with exactly that data, valid or not.
pub fn forge(map: &BakedMap, geography: Option<&GeographyData>) -> Vec<u8> {
    let parts = (map.graph(), map.borders(), map.raster());
    forge_from(parts, map.source_hash(), geography)
}

/// A version 1 artifact of parts no [`BakedMap`] would accept.
pub fn forge_parts(graph: &MapGraph, borders: &Borders, raster: &IdRaster) -> Vec<u8> {
    forge_from((graph, borders, raster), 0, None)
}

fn forge_from(
    (graph, borders, raster): (&MapGraph, &Borders, &IdRaster),
    source_hash: u64,
    geography: Option<&GeographyData>,
) -> Vec<u8> {
    let size = raster.size();
    let base = Body {
        width: size.width,
        height: size.height,
        provinces: graph.provinces().to_vec(),
        offsets: graph.offsets().to_vec(),
        edges: graph.edges().to_vec(),
        polylines: borders.polylines().to_vec(),
        points: borders.points().to_vec(),
        raster_lz4: lz4_flex::block::compress(&raster.to_le_bytes()),
    };
    let (version, body) = match geography {
        None => (1u16, postcard::to_stdvec(&base).unwrap()),
        Some(geography) => (
            2u16,
            postcard::to_stdvec(&BodyV2 { base, geography }).unwrap(),
        ),
    };
    let mut out = Vec::new();
    out.extend_from_slice(b"PMAP");
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&source_hash.to_le_bytes());
    out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&body);
    let crc = crc32fast::hash(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}
