//! Label axes: every axis stays inside the pixels of its set, on the shapes a map produces.

use std::collections::{BTreeMap, BTreeSet};

use parva_map::{
    AnalysisError, BakedMap, Borders, IdRaster, MapGraph, MapSize, Province, ProvinceId,
    ProvinceKind, RegionAxis, region_axes,
};
use proptest::prelude::*;

/// The province every unpainted pixel belongs to.
const SEA: u16 = 1;

/// A map whose pixel `(x, y)` belongs to the province `paint` names. Bounding boxes are the
/// plain ones, unless `boxes` replaces them.
fn map_with(
    width: u32,
    height: u32,
    paint: impl Fn(i64, i64) -> u16,
    boxes: impl Fn(u16, [i32; 4]) -> [i32; 4],
) -> BakedMap {
    let size = MapSize::new(width, height).unwrap();
    let mut ids = Vec::with_capacity(size.pixel_count() as usize);
    let mut provinces: BTreeMap<u16, (u32, [i32; 4])> = BTreeMap::new();
    for y in 0..height {
        for x in 0..width {
            let id = paint(i64::from(x), i64::from(y));
            ids.push(id);
            let (x, y) = (x as i32, y as i32);
            let (count, aabb) = provinces.entry(id).or_insert((0, [x, y, x, y]));
            *count += 1;
            *aabb = [
                aabb[0].min(x),
                aabb[1].min(y),
                aabb[2].max(x),
                aabb[3].max(y),
            ];
        }
    }
    let provinces = provinces
        .into_iter()
        .map(|(id, (pixel_count, aabb))| Province {
            id: ProvinceId(id),
            key: format!("p{id}"),
            kind: if id == SEA {
                ProvinceKind::Water
            } else {
                ProvinceKind::Land
            },
            center: [aabb[0], aabb[1]],
            aabb: boxes(id, aabb),
            pixel_count,
        })
        .collect();
    BakedMap::new(
        0,
        MapGraph::from_links(provinces, &[]).unwrap(),
        Borders::new(Vec::new(), Vec::new()).unwrap(),
        IdRaster::new(size, ids).unwrap(),
    )
    .unwrap()
}

fn map(width: u32, height: u32, paint: impl Fn(i64, i64) -> u16) -> BakedMap {
    map_with(width, height, paint, |_, aabb| aabb)
}

/// Land province 2 where `inside` holds, sea elsewhere.
fn shape(width: u32, height: u32, inside: impl Fn(i64, i64) -> bool) -> BakedMap {
    map(width, height, |x, y| if inside(x, y) { 2 } else { SEA })
}

fn disc(x: i64, y: i64, (cx, cy): (i64, i64), radius: i64) -> bool {
    (x - cx).pow(2) + (y - cy).pow(2) <= radius * radius
}

fn set(ids: &[u16]) -> Vec<ProvinceId> {
    ids.iter().map(|&id| ProvinceId(id)).collect()
}

/// Whether the pixel, with `x` taken modulo the width, belongs to one of `ids`.
fn covered(map: &BakedMap, ids: &[u16], x: i64, y: i64) -> bool {
    let size = map.size();
    let Ok(y) = u32::try_from(y) else {
        return false;
    };
    map.raster()
        .id_at(size.wrap_x(x) as u32, y)
        .is_some_and(|id| ids.contains(&id))
}

/// What every axis promises.
fn check(map: &BakedMap, ids: &[u16], axis: &RegionAxis) {
    let width = i64::from(map.size().width);
    assert!(!axis.points.is_empty());
    assert!(axis.step >= 1);
    assert!(axis.area >= 1);
    let step = i64::from(axis.step);
    for point in &axis.points {
        let [x, y] = point.position.map(i64::from);
        assert!(covered(map, ids, x, y), "point {point:?} is outside");
        assert!((0..2 * width).contains(&x), "x of {point:?}");
        let room = i64::from(point.clearance);
        assert!(room >= 1);
        // Holds on every step: the clearance never reaches past the piece.
        for dy in 1 - room..room {
            for dx in 1 - room..room {
                if dx * dx + dy * dy < room * room {
                    assert!(
                        covered(map, ids, x + dx, y + dy),
                        "the clearance of {point:?} reaches outside"
                    );
                }
            }
        }
    }
    for pair in axis.points.windows(2) {
        let [x0, y0] = pair[0].position.map(i64::from);
        let [x1, y1] = pair[1].position.map(i64::from);
        let (dx, dy) = (x1 - x0, y1 - y0);
        assert!(
            [0, step].contains(&dx.abs()) && [0, step].contains(&dy.abs()) && (dx, dy) != (0, 0),
            "{pair:?} are not neighbours"
        );
        for k in 0..=step {
            let (x, y) = (x0 + k * dx.signum(), y0 + k * dy.signum());
            assert!(covered(map, ids, x, y), "the segment {pair:?} leaves");
        }
    }
    let first = axis.points[0].position;
    assert!(first <= axis.points[axis.points.len() - 1].position);
}

/// The axes of `ids`, each of them checked.
fn axes(map: &BakedMap, ids: &[u16]) -> Vec<RegionAxis> {
    let axes = region_axes(map, &set(ids)).unwrap();
    for axis in &axes {
        check(map, ids, axis);
    }
    assert!(axes.windows(2).all(|pair| pair[0].area >= pair[1].area));
    axes
}

fn x_extent(axis: &RegionAxis) -> (i32, i32) {
    let xs = axis.points.iter().map(|point| point.position[0]);
    (xs.clone().min().unwrap(), xs.max().unwrap())
}

#[test]
fn a_crescent_axis_follows_the_bend() {
    // A disc with a disc cut out of its right side: thick on the left, two tips on the right.
    let map = shape(200, 140, |x, y| {
        disc(x, y, (80, 70), 60) && !disc(x, y, (110, 70), 50)
    });
    let found = axes(&map, &[2]);
    assert_eq!(found.len(), 1);
    let axis = &found[0];
    assert_eq!(axis.step, 1);
    // From one tip through the thick left side to the other one.
    let [ax, ay] = axis.points[0].position;
    let [bx, by] = axis.points[axis.points.len() - 1].position;
    assert!((ay - by).abs() > 80, "ends {ax},{ay} and {bx},{by}");
    let (left, right) = x_extent(axis);
    assert!(left < 45 && right > 85, "{left}..{right}");
    let widest = axis.points.iter().max_by_key(|p| p.clearance).unwrap();
    assert!(widest.clearance >= 17, "{widest:?}");
}

#[test]
fn a_long_shape_gets_a_long_central_axis() {
    let map = shape(900, 120, |x, y| {
        (50..750).contains(&x) && (40..61).contains(&y)
    });
    let found = axes(&map, &[2]);
    assert_eq!(found.len(), 1);
    let axis = &found[0];
    assert_eq!(axis.step, 3);
    assert_eq!(axis.area, 700 * 21);
    let (left, right) = x_extent(axis);
    assert!(left < 60 && right > 740, "{left}..{right}");
    // Away from the ends it runs down the middle row.
    let middle: Vec<_> = axis
        .points
        .iter()
        .filter(|point| (80..720).contains(&point.position[0]))
        .collect();
    assert!(!middle.is_empty());
    assert!(
        middle
            .iter()
            .all(|p| (49..=52).contains(&p.position[1]) && p.clearance >= 6),
        "{middle:?}"
    );
}

#[test]
fn a_single_province_has_an_axis() {
    let map = shape(64, 32, |x, y| (10..30).contains(&x) && (8..16).contains(&y));
    let found = axes(&map, &[2]);
    assert_eq!(found.len(), 1);
    assert!(found[0].points.len() > 4);
    assert_eq!(found[0].area, 20 * 8);

    let dot = shape(9, 9, |x, y| x == 4 && y == 4);
    let found = axes(&dot, &[2]);
    assert_eq!(found[0].points.len(), 1);
    assert_eq!(found[0].points[0].position, [4, 4]);
    assert_eq!(found[0].points[0].clearance, 1);
}

#[test]
fn a_piece_across_the_seam_is_unwrapped() {
    // Columns 170..200 and 0..40 of a map 200 wide, split between two provinces at the seam.
    let paint = |x: i64, y: i64| {
        let row = (10..30).contains(&y);
        match x {
            170..200 if row => 2,
            0..40 if row => 3,
            _ => SEA,
        }
    };
    let map = map(200, 40, paint);
    let found = axes(&map, &[3, 2]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].area, 70 * 20);
    let (left, right) = x_extent(&found[0]);
    assert!((170..180).contains(&left) && right > 225, "{left}..{right}");
}

#[test]
fn a_province_with_an_unwrapped_bounding_box_reads_the_same() {
    let paint = |x: i64, y: i64| {
        if (2..8).contains(&y) && !(20..90).contains(&x) {
            2
        } else {
            SEA
        }
    };
    let baked = map_with(
        100,
        10,
        paint,
        |id, aabb| {
            if id == 2 { [-10, 2, 19, 7] } else { aabb }
        },
    );
    let plain = map(100, 10, paint);
    let found = axes(&baked, &[2]);
    assert_eq!(found, axes(&plain, &[2]));
    assert_eq!(found.len(), 1);
    assert!(x_extent(&found[0]).1 > 100);
}

#[test]
fn a_wrong_bounding_box_loses_no_pixels() {
    let paint = |x: i64, y: i64| {
        if (10..40).contains(&x) && (10..20).contains(&y) {
            2
        } else {
            SEA
        }
    };
    // The reader accepts a box that does not hold its province.
    let map = map_with(
        64,
        32,
        paint,
        |id, aabb| {
            if id == 2 { [0, 0, 1, 1] } else { aabb }
        },
    );
    let found = axes(&map, &[2]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].area, 30 * 10);
}

#[test]
fn a_piece_around_the_world_stays_cut_at_the_seam() {
    let map = shape(120, 30, |_, y| (10..20).contains(&y));
    let found = axes(&map, &[2]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].area, 120 * 10);
    let (left, right) = x_extent(&found[0]);
    assert!(left < 10 && (110..120).contains(&right), "{left}..{right}");
}

#[test]
fn every_piece_has_an_axis_and_the_largest_comes_first() {
    let paint = |x: i64, y: i64| {
        if disc(x, y, (20, 20), 6) {
            2
        } else if (50..110).contains(&x) && (10..40).contains(&y) {
            // Two provinces that make one piece.
            if x < 80 { 3 } else { 4 }
        } else if disc(x, y, (140, 30), 10) {
            2
        } else if (x, y) == (5, 45) || (x, y) == (6, 46) {
            // Pixels that touch at a corner only are two pieces.
            2
        } else {
            SEA
        }
    };
    let map = map(160, 50, paint);
    let found = axes(&map, &[2, 3, 4]);
    assert_eq!(found.len(), 5);
    assert_eq!(found[0].area, 60 * 30);
    let firsts: Vec<_> = found[3..]
        .iter()
        .map(|axis| (axis.area, axis.points[0].position))
        .collect();
    assert_eq!(firsts, [(1, [5, 45]), (1, [6, 46])]);

    // Neither the order of the set nor a repeated id matters.
    assert_eq!(found, axes(&map, &[4, 2, 3, 2]));
}

#[test]
fn thin_and_large_pieces_keep_a_point_inside() {
    // One pixel high: the samples follow the line.
    let line = shape(1200, 9, |x, y| (100..1100).contains(&x) && y == 4);
    let found = axes(&line, &[2]);
    assert!(found[0].step > 1);
    assert!(found[0].points.len() > 100);

    // A frame one pixel thick in a large box: the samples miss most of it.
    let frame = shape(1100, 1100, |x, y| {
        let range = 3..1090;
        range.contains(&x) && range.contains(&y) && (x == 3 || x == 1089 || y == 3 || y == 1089)
    });
    let found = axes(&frame, &[2]);
    assert_eq!(found.len(), 1);
    assert!(found[0].points.iter().all(|point| point.clearance == 1));
}

#[test]
fn clearance_sees_what_falls_between_two_samples() {
    // Inlets from the top edge and a hole, all narrower than the grid step, at different
    // places within a cell.
    let inlets = [(201, 1), (322, 2), (447, 3), (560, 3)];
    let map = shape(800, 130, |x, y| {
        let body = (10..790).contains(&x) && (10..120).contains(&y);
        let inlet = inlets
            .iter()
            .any(|&(left, width)| (left..left + width).contains(&x) && y < 80);
        body && !inlet && (x, y) != (663, 65)
    });
    let found = axes(&map, &[2]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].step, 4);
    // The body below the inlets still has its room.
    let widest = found[0].points.iter().map(|p| p.clearance).max().unwrap();
    assert!(widest >= 30, "{widest}");
}

#[test]
fn a_piece_over_every_column_is_cut_even_when_it_does_not_circle() {
    // A slanted band from column 300 eastwards over 700 columns of a map 600 wide: its two
    // ends share columns but not rows.
    let map = shape(600, 400, |x, y| {
        [x, x + 600].into_iter().any(|unwrapped| {
            let along = unwrapped - 300;
            (0..700).contains(&along) && (along / 3..along / 3 + 40).contains(&y)
        })
    });
    let found = axes(&map, &[2]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].area, 700 * 40);
    assert!(x_extent(&found[0]).1 < 600);
}

#[test]
fn the_empty_set_and_unknown_ids() {
    let map = shape(8, 8, |x, _| x < 4);
    assert_eq!(region_axes(&map, &[]), Ok(Vec::new()));
    assert_eq!(
        region_axes(&map, &set(&[2, 9, 7])),
        Err(AnalysisError::UnknownProvince(ProvinceId(7)))
    );
}

/// The number of side-connected pieces of `ids`, by flood fill.
fn count_pieces(map: &BakedMap, ids: &[u16]) -> (usize, u32) {
    let size = map.size();
    let (width, height) = (i64::from(size.width), i64::from(size.height));
    let mut seen = BTreeSet::new();
    let (mut pieces, mut pixels) = (0, 0);
    for y in 0..height {
        for x in 0..width {
            if !covered(map, ids, x, y) || !seen.insert((x, y)) {
                continue;
            }
            pieces += 1;
            let mut open = vec![(x, y)];
            while let Some((x, y)) = open.pop() {
                pixels += 1;
                for (nx, ny) in [(x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1)] {
                    let nx = nx.rem_euclid(width);
                    if covered(map, ids, nx, ny) && seen.insert((nx, ny)) {
                        open.push((nx, ny));
                    }
                }
            }
        }
    }
    (pieces, pixels)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn any_raster_gives_one_checked_axis_per_piece(
        cells in prop::collection::vec(0u16..4, 12 * 8),
        scale in 1i64..5,
    ) {
        // Blocks of `scale` pixels, so shapes have both thin and thick parts.
        let map = map(12 * scale as u32, 8 * scale as u32, |x, y| {
            cells[(y / scale * 12 + x / scale) as usize] + 1
        });
        let ids: Vec<u16> = [2, 3]
            .into_iter()
            .filter(|&id| map.graph().province(ProvinceId(id)).is_some())
            .collect();
        let found = axes(&map, &ids);
        let (pieces, pixels) = count_pieces(&map, &ids);
        prop_assert_eq!(found.len(), pieces);
        prop_assert_eq!(found.iter().map(|axis| axis.area).sum::<u32>(), pixels);
    }
}

/// 30,000 provinces of 16 x 16 pixels, 200 columns by 150 rows.
///
/// `cargo test --release -p parva_map --test axis -- --ignored --nocapture`
#[test]
#[ignore = "timing; run with --release"]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
fn timing_of_thirty_thousand_provinces() {
    use std::time::Instant;

    let map = map(3200, 2400, |x, y| (y / 16 * 200 + x / 16 + 1) as u16);
    let all: Vec<ProvinceId> = (1..=30_000).map(ProvinceId).collect();

    let time = |name: &str, sets: &[Vec<ProvinceId>]| {
        let start = Instant::now();
        let found: usize = sets
            .iter()
            .map(|set| region_axes(&map, set).unwrap().len())
            .sum();
        println!(
            "{name}: {} sets, {found} axes, {} us",
            sets.len(),
            start.elapsed().as_micros()
        );
    };
    time("whole world", std::slice::from_ref(&all));
    // Countries of 10 x 15 provinces.
    let country = |id: &ProvinceId| {
        let at = usize::from(id.0 - 1);
        at / 200 / 15 * 20 + at % 200 / 10
    };
    let mut countries = vec![Vec::new(); 200];
    for id in &all {
        countries[country(id)].push(*id);
    }
    time("200 countries", &countries);
    time("one country", &countries[..1]);
    // Every province on its own, the worst case for the number of pieces.
    let checkerboard: Vec<ProvinceId> = all
        .iter()
        .copied()
        .filter(|id| {
            let at = usize::from(id.0 - 1);
            (at / 200 + at % 200) % 2 == 0
        })
        .collect();
    time("15000 pieces", &[checkerboard]);
}
