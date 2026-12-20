//! The `tiny` map (12 x 6, see `parva_mapbake/tests/fixtures/tiny/README.md`), built by hand.
//!
//! `parva_map_render` has no dependency on the baker, so the raster is written out here and the
//! borders are one two-point polyline per unit pixel edge (the baker chains them into longer
//! runs; the renderer does not care).

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::Arc;

use parva_map::{
    BakedMap, BorderPolyline, Borders, IdRaster, MapGraph, MapSize, Province, ProvinceId,
    ProvinceKind,
};

pub const WIDTH: u32 = 12;
pub const HEIGHT: u32 = 6;

/// Province ids of the tiny map by name.
pub const ALPHA: ProvinceId = ProvinceId(1);
pub const BETA: ProvinceId = ProvinceId(2);
pub const GAMMA: ProvinceId = ProvinceId(3);
pub const DELTA: ProvinceId = ProvinceId(4);
pub const NORTH_SEA: ProvinceId = ProvinceId(5);
pub const ISLET: ProvinceId = ProvinceId(6);
pub const ICE: ProvinceId = ProvinceId(7);
pub const CHANNEL: ProvinceId = ProvinceId(8);

fn raster_ids() -> Vec<u16> {
    let mut ids = Vec::new();
    ids.extend([5; 12]);
    for y in 1..5 {
        let mut row = [1u16, 1, 1, 2, 2, 2, 8, 8, 3, 3, 4, 4];
        if y == 3 {
            row[1] = 6;
        }
        ids.extend(row);
    }
    ids.extend([7; 12]);
    ids
}

pub fn tiny_map() -> Arc<BakedMap> {
    let size = MapSize::new(WIDTH, HEIGHT).expect("size");
    let ids = raster_ids();

    let kinds = [
        (1u16, "alpha", ProvinceKind::Land),
        (2, "beta", ProvinceKind::Land),
        (3, "gamma", ProvinceKind::Land),
        (4, "delta", ProvinceKind::Land),
        (5, "north_sea", ProvinceKind::Water),
        (6, "islet", ProvinceKind::Land),
        (7, "ice", ProvinceKind::Impassable),
        (8, "channel", ProvinceKind::Water),
    ];
    let provinces = kinds
        .iter()
        .map(|&(id, key, kind)| {
            let mut aabb = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
            let mut count = 0;
            for (i, &value) in ids.iter().enumerate() {
                if value == id {
                    let (x, y) = ((i % 12) as i32, (i / 12) as i32);
                    aabb = [
                        aabb[0].min(x),
                        aabb[1].min(y),
                        aabb[2].max(x),
                        aabb[3].max(y),
                    ];
                    count += 1;
                }
            }
            Province {
                id: ProvinceId(id),
                key: key.to_owned(),
                kind,
                center: [(aabb[0] + aabb[2]) / 2, (aabb[1] + aabb[3]) / 2],
                aabb,
                pixel_count: count,
            }
        })
        .collect();
    let graph = MapGraph::from_links(provinces, &[]).expect("graph");

    // One polyline per unit pixel edge, in corner-lattice coordinates; the seam edge (between
    // x = 11 and x = 0) sits at the unwrapped x = 12.
    let at = |x: usize, y: usize| ids[y * 12 + x % 12];
    let mut edges: BTreeMap<(u16, u16), Vec<[[i32; 2]; 2]>> = BTreeMap::new();
    for y in 0..6usize {
        for x in 0..12usize {
            let (id, right) = (at(x, y), at(x + 1, y));
            if id != right {
                edges
                    .entry((id.min(right), id.max(right)))
                    .or_default()
                    .push([[x as i32 + 1, y as i32], [x as i32 + 1, y as i32 + 1]]);
            }
            if y + 1 < 6 {
                let below = at(x, y + 1);
                if id != below {
                    edges
                        .entry((id.min(below), id.max(below)))
                        .or_default()
                        .push([[x as i32, y as i32 + 1], [x as i32 + 1, y as i32 + 1]]);
                }
            }
        }
    }
    let mut polylines = Vec::new();
    let mut points = Vec::new();
    for ((a, b), list) in edges {
        for edge in list {
            polylines.push(BorderPolyline {
                a: ProvinceId(a),
                b: ProvinceId(b),
                start: points.len() as u32,
                len: 2,
            });
            points.extend(edge);
        }
    }
    let borders = Borders::new(polylines, points).expect("borders");
    let raster = IdRaster::new(size, ids).expect("raster");
    Arc::new(BakedMap::new(0x7157, graph, borders, raster).expect("map"))
}
