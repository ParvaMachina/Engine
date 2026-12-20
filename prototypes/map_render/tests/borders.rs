//! Border extraction, simplification, map generation, picking and camera tests.
//!
//! The prototype is a binary crate, so the modules under test are compiled
//! straight into this test crate.

#![allow(dead_code)]

#[path = "../src/borders.rs"]
mod borders;
#[path = "../src/camera.rs"]
mod camera;
#[path = "../src/mapgen.rs"]
mod mapgen;

use borders::BorderSet;
use camera::Camera;
use mapgen::{IdRaster, MapMode, MapParams, MapState, Palette};

/// Build a raster from rows of letters: `.` is id 0 and `A..` are ids `1..`.
fn raster(rows: &[&str]) -> (Vec<u16>, u32, u32) {
    let w = rows[0].len();
    let ids = rows
        .iter()
        .flat_map(|r| {
            assert_eq!(r.len(), w);
            r.bytes().map(|b| u16::from(b - b'A') + 1)
        })
        .collect();
    (ids, w as u32, rows.len() as u32)
}

fn extract(rows: &[&str]) -> BorderSet {
    let (ids, w, h) = raster(rows);
    BorderSet::extract(&ids, w, h)
}

fn keys(set: &BorderSet) -> Vec<(u16, u16)> {
    let mut k: Vec<_> = set.polylines.iter().map(|p| (p.a, p.b)).collect();
    k.sort_unstable();
    k
}

#[test]
fn uniform_raster_has_no_borders() {
    let set = extract(&["AAAA", "AAAA"]);
    assert!(set.polylines.is_empty());
    assert_eq!(set.unit_edges, 0);
}

#[test]
fn vertical_split_gives_one_polyline_plus_the_wrap_seam() {
    // A | B at x = 4 and, because the raster wraps, B | A at x = 0.
    let set = extract(&["AAAABBBB", "AAAABBBB", "AAAABBBB", "AAAABBBB"]);
    assert_eq!(set.polylines.len(), 2);
    assert_eq!(keys(&set), vec![(1, 2), (1, 2)]);
    for i in 0..2 {
        let pts = set.points_of(i);
        assert_eq!(pts.len(), 5, "4 unit edges -> 5 points");
        let x = pts[0][0];
        assert!(x == 4 || x == 0);
        assert!(pts.iter().all(|p| p[0] == x));
        let ys: Vec<i32> = pts.iter().map(|p| p[1]).collect();
        assert!(ys == [0, 1, 2, 3, 4] || ys == [4, 3, 2, 1, 0]);
    }
}

#[test]
fn three_province_junction_splits_into_five_polylines() {
    //   A A B B
    //   A A B B
    //   A A C C
    //   A A C C
    let set = extract(&["AABB", "AABB", "AACC", "AACC"]);
    assert_eq!(set.unit_edges, 10);
    assert_eq!(set.polylines.len(), 5);
    // A|B and A|C twice each (middle seam and wrap seam), B|C once.
    assert_eq!(keys(&set), vec![(1, 2), (1, 2), (1, 3), (1, 3), (2, 3)]);
}

#[test]
fn enclave_is_one_closed_polyline() {
    let set = extract(&["AAAAAA", "AAAAAA", "AABBAA", "AABBAA", "AAAAAA", "AAAAAA"]);
    assert_eq!(set.polylines.len(), 1);
    let pts = set.points_of(0);
    assert_eq!(pts.len(), 9, "8 unit edges around a 2x2 block");
    assert_eq!(pts[0], pts[8], "closed loop");
    assert_eq!((set.polylines[0].a, set.polylines[0].b), (1, 2));
}

#[test]
fn checkerboard_corners_are_junctions() {
    // Every interior corner of a checkerboard touches four edges of one pair.
    let set = extract(&["ABAB", "BABA", "ABAB", "BABA"]);
    // Each unit edge becomes its own polyline: every node has degree 4 (or ends at the map edge).
    assert_eq!(set.polylines.len(), set.unit_edges);
    assert!(set.polylines.iter().all(|p| p.len == 2));
}

#[test]
fn polylines_account_for_every_unit_edge_on_a_random_raster() {
    let (w, h) = (64usize, 32usize);
    let mut ids = vec![0u16; w * h];
    for y in 0..h {
        for x in 0..w {
            // Blocky random regions so borders are long but irregular.
            let block = parva_det::rng::rng_u64(11, (y / 4) as u64, (x / 4) as u64);
            let jitter = parva_det::rng::rng_u64(12, y as u64, x as u64);
            ids[y * w + x] = 1 + ((block % 6) as u16) + u16::from(jitter.is_multiple_of(17));
        }
    }
    let set = BorderSet::extract(&ids, w as u32, h as u32);

    let mut expected = 0;
    for y in 0..h {
        for x in 0..w {
            expected += usize::from(ids[y * w + x] != ids[y * w + (x + 1) % w]);
            if y + 1 < h {
                expected += usize::from(ids[y * w + x] != ids[(y + 1) * w + x]);
            }
        }
    }
    assert_eq!(set.unit_edges, expected);
    assert_eq!(
        set.segment_count(),
        expected,
        "no unit edge lost or duplicated"
    );
    for p in &set.polylines {
        assert!(p.a < p.b && p.len >= 2);
    }
}

#[test]
fn simplification_keeps_polylines_and_endpoints() {
    let set = extract(&["AAAABBBB", "AAAABBBB", "AAAABBBB", "AAAABBBB"]);
    let simple = set.simplified(0.5);
    assert_eq!(simple.polylines.len(), set.polylines.len());
    for i in 0..set.polylines.len() {
        let (raw, s) = (set.points_of(i), simple.points_of(i));
        assert_eq!(s.len(), 2, "a straight line collapses to its endpoints");
        assert_eq!(s[0], raw[0]);
        assert_eq!(s[1], raw[raw.len() - 1]);
    }
}

#[test]
fn simplification_keeps_a_closed_loop_closed() {
    let set = extract(&["AAAAAA", "AAAAAA", "AABBAA", "AABBAA", "AAAAAA", "AAAAAA"]);
    let simple = set.simplified(0.5);
    let pts = simple.points_of(0);
    assert_eq!(pts.first(), pts.last());
    assert!(
        pts.len() >= 4,
        "a closed loop needs at least three distinct points"
    );
}

#[test]
fn adjacency_lists_every_polyline_of_both_provinces() {
    let set = extract(&["AABB", "AABB", "AACC", "AACC"]);
    let adj = set.adjacency(3);
    // Provinces: A = 1, B = 2, C = 3. A touches 4 polylines, B and C 3 each.
    assert_eq!(adj.polylines_of(1).len(), 4);
    assert_eq!(adj.polylines_of(2).len(), 3);
    assert_eq!(adj.polylines_of(3).len(), 3);
    let total: usize = (1..=3).map(|p| adj.polylines_of(p).len()).sum();
    assert_eq!(total, 2 * set.polylines.len());
    for p in 1..=3u16 {
        let q = set
            .random_neighbor(&adj, p, 7)
            .expect("every province has a neighbour");
        assert_ne!(p, q);
    }
}

#[test]
fn style_marks_country_borders_only() {
    let set = extract(&["AABB", "AABB", "AACC", "AACC"]);
    // A and B belong to country 1, C to country 2.
    let owner = [0u16, 1, 1, 2];
    let styles = set.styles(&owner);
    for (i, p) in set.polylines.iter().enumerate() {
        let expect = u32::from(owner[usize::from(p.a)] != owner[usize::from(p.b)]);
        assert_eq!(styles[i], expect);
    }
    assert!(styles.contains(&0) && styles.contains(&1));
}

fn small_params(seed: u64) -> MapParams {
    MapParams {
        seed,
        width: 512,
        height: 256,
        cols: 16,
        rows: 8,
        countries: 6,
    }
}

#[test]
fn generator_is_deterministic_and_covers_the_map() {
    let a = MapState::generate(&small_params(7));
    let b = MapState::generate(&small_params(7));
    let c = MapState::generate(&small_params(8));
    assert_eq!(a.raster.ids, b.raster.ids);
    assert_eq!(a.owner, b.owner);
    assert_ne!(a.raster.ids, c.raster.ids);

    assert_eq!(a.province_count, 128);
    assert!(a.raster.ids.iter().all(|&id| (1..=128).contains(&id)));
    assert!(
        a.present_province_count() >= 120,
        "almost every province keeps pixels, got {}",
        a.present_province_count()
    );
    assert!(a.owner[1..].iter().all(|&o| (1..=6).contains(&o)));
}

#[test]
fn generated_map_borders_are_consistent() {
    let m = MapState::generate(&small_params(3));
    let set = BorderSet::extract(&m.raster.ids, m.raster.width, m.raster.height);
    assert!(set.polylines.len() > 128, "more borders than provinces");
    assert_eq!(set.segment_count(), set.unit_edges);
    let simple = set.simplified(1.0);
    assert!(simple.segment_count() < set.segment_count());
    // Every polyline separates two provinces that really touch somewhere.
    let h = i64::from(m.raster.height);
    for (i, p) in set.polylines.iter().enumerate() {
        let pts = set.points_of(i);
        let [x, y] = pts[0];
        // The first unit edge is adjacent to pixels of both provinces.
        let around: Vec<u16> = [(-1, -1), (0, -1), (-1, 0), (0, 0)]
            .iter()
            .filter_map(|&(dx, dy)| {
                let py = i64::from(y) + dy;
                (0..h)
                    .contains(&py)
                    .then(|| m.raster.id_at(i64::from(x) + dx, py))
            })
            .collect();
        assert!(
            around.contains(&p.a) && around.contains(&p.b),
            "polyline {i}"
        );
    }
}

#[test]
fn picking_wraps_horizontally_and_rejects_outside() {
    let ids = vec![1u16, 2, 3, 4, 5, 6, 7, 8];
    let r = IdRaster {
        width: 4,
        height: 2,
        ids,
    };
    assert_eq!(r.pick(0.5, 0.5), Some(1));
    assert_eq!(r.pick(3.99, 1.5), Some(8));
    assert_eq!(r.pick(4.2, 0.5), Some(1), "x wraps past the right edge");
    assert_eq!(r.pick(-0.5, 0.5), Some(4), "x wraps past the left edge");
    assert_eq!(r.pick(1.5, -0.1), None, "above the map");
    assert_eq!(r.pick(1.5, 2.0), None, "below the map");
    assert_eq!(r.pick(f64::NAN, 0.5), None);
}

#[test]
fn picking_agrees_with_the_camera_transform() {
    let m = MapState::generate(&small_params(5));
    let mut cam = Camera::new(512.0, 256.0);
    cam.scale = 2.0;
    cam.center_x = 100.0;
    cam.center_y = 100.0;
    let (vw, vh) = (400.0, 300.0);
    cam.normalize(vh);
    // The viewport centre shows the camera centre.
    let (mx, my) = cam.screen_to_map(vw / 2.0, vh / 2.0, vw, vh);
    assert!((mx - 100.0).abs() < 1e-9 && (my - 100.0).abs() < 1e-9);
    assert_eq!(
        m.raster.pick(mx, my),
        Some(m.raster.id_at(100, 100)),
        "picking the view centre returns the raster id there"
    );
    // One screen pixel right of centre is half a map pixel at scale 2.
    let (mx2, _) = cam.screen_to_map(vw / 2.0 + 2.0, vh / 2.0, vw, vh);
    assert!((mx2 - 101.0).abs() < 1e-9);
}

#[test]
fn camera_wraps_clamps_and_zooms_about_the_cursor() {
    let (vw, vh) = (800.0, 400.0);
    let mut cam = Camera::new(1024.0, 512.0);
    cam.scale = 1.0;
    cam.center_x = 10.0;
    cam.center_y = 256.0;
    cam.normalize(vh);

    cam.pan_by_pixels(50.0, 0.0, vh); // drag right: the view moves left, past the seam
    assert!(
        (cam.center_x - (1024.0 - 40.0)).abs() < 1e-9,
        "x wraps, got {}",
        cam.center_x
    );

    // Zoom about the cursor keeps the map point under it fixed.
    let (sx, sy) = (600.0, 120.0);
    let before = cam.screen_to_map(sx, sy, vw, vh);
    cam.zoom_at(2.0, sx, sy, vw, vh);
    let after = cam.screen_to_map(sx, sy, vw, vh);
    let dx = (before.0 - after.0).rem_euclid(1024.0);
    assert!(
        dx.min(1024.0 - dx) < 1e-6 && (before.1 - after.1).abs() < 1e-6,
        "anchor moved: {before:?} -> {after:?}"
    );
    assert!((cam.scale - 2.0).abs() < 1e-9);

    // Zooming far out stops at the whole-height fit, far in at the maximum.
    cam.zoom_at(1e-6, sx, sy, vw, vh);
    assert!((cam.scale - vh / 512.0).abs() < 1e-9);
    assert!(
        (cam.center_y - 256.0).abs() < 1e-9,
        "centred when the map fits vertically"
    );
    cam.zoom_at(1e9, sx, sy, vw, vh);
    assert!((cam.scale - camera::MAX_SCALE).abs() < 1e-9);
    let half_h = vh / 2.0 / cam.scale;
    assert!(cam.center_y >= half_h - 1e-9 && cam.center_y <= 512.0 - half_h + 1e-9);
}

#[test]
fn wrap_copies_follow_the_view() {
    let mut cam = Camera::new(1000.0, 500.0);
    cam.scale = 1.0;
    let extent = (0, 1000);
    cam.center_x = 10.0;
    assert!(
        cam.copy_visible(-1, 100.0, extent),
        "left copy shows near the seam"
    );
    assert!(cam.copy_visible(0, 100.0, extent));
    assert!(!cam.copy_visible(1, 100.0, extent));
    cam.center_x = 500.0;
    assert!(!cam.copy_visible(-1, 100.0, extent) && !cam.copy_visible(1, 100.0, extent));
    assert!(cam.copy_visible(0, 100.0, extent));
}

#[test]
fn seam_crossing_polylines_stay_visible_near_the_seam() {
    // B occupies x = 6..8 and 0..2 in rows 1..3, so its outline crosses the seam
    // and keeps continuous (unwrapped) coordinates outside 0..=8.
    let set = extract(&["AAAAAAAA", "BBAAAABB", "BBAAAABB", "AAAAAAAA"]);
    // Pass 2 starts the closed outline at (0, 1) and walks right then around, so it
    // reaches x = -2 (the part left of the seam, stored as the copy that is shifted +8).
    assert_eq!(set.x_extent(), (-2, 2));

    // A view over x in [4.5, 7.5] sits just left of the seam. The part of the outline
    // stored at x in [-2, 0) shows there as the copy shifted by +1 map width ([6, 10]).
    let mut cam = Camera::new(8.0, 4.0);
    cam.scale = 10.0;
    cam.center_x = 6.0;
    assert!(
        !cam.copy_visible(1, 30.0, (0, 8)),
        "a whole-copy test would drop it"
    );
    assert!(cam.copy_visible(1, 30.0, set.x_extent()));
}

#[test]
fn palette_switch_rewrites_colors_and_tracks_dirty_rows() {
    let m = MapState::generate(&small_params(9));
    let mut p = Palette::new();
    assert_eq!(
        p.take_dirty_rows(),
        Some((0, 255)),
        "fresh palette is fully dirty"
    );
    assert_eq!(p.take_dirty_rows(), None);

    m.fill_palette(MapMode::Political, &mut p);
    let political = p.texels[1..=128].to_vec();
    p.take_dirty_rows();
    m.fill_palette(MapMode::Development, &mut p);
    assert_eq!(
        p.take_dirty_rows(),
        Some((0, 0)),
        "128 provinces live in row 0"
    );
    assert_ne!(
        political,
        p.texels[1..=128].to_vec(),
        "the mode changes colours"
    );

    p.set(300, [1, 2, 3, 255]);
    p.set(700, [1, 2, 3, 255]);
    assert_eq!(p.take_dirty_rows(), Some((1, 2)));
}

#[test]
fn ownership_change_moves_provinces_to_a_neighbour_owner() {
    let mut m = MapState::generate(&small_params(2));
    let set = BorderSet::extract(&m.raster.ids, m.raster.width, m.raster.height);
    let adj = set.adjacency(m.province_count);
    let before = m.owner.clone();
    let changed = m.change_owners(10, 1, |p, r| set.random_neighbor(&adj, p, r));
    assert!(!changed.is_empty() && changed.len() <= 10);
    for &p in &changed {
        assert_ne!(before[usize::from(p)], m.owner[usize::from(p)]);
    }
    let untouched = (1..=128u16).filter(|p| !changed.contains(p));
    assert!(
        untouched
            .into_iter()
            .all(|p| before[usize::from(p)] == m.owner[usize::from(p)])
    );
}

#[test]
fn tiled_ranges_cover_every_segment_the_view_can_see() {
    let m = MapState::generate(&small_params(4));
    let set = BorderSet::extract(&m.raster.ids, m.raster.width, m.raster.height).simplified(0.6);
    let (segments, tiles) = set.tiled_segments(64);
    assert_eq!(segments.len(), set.segment_count(), "no segment lost");
    assert_eq!(*tiles.starts.last().expect("starts"), segments.len() as u32);
    assert!(
        tiles.col0 <= 0,
        "seam-crossing geometry reaches left of x = 0"
    );

    let mut ranges = Vec::new();
    // Deterministic pseudo-random view rectangles, including ones past both seams.
    for i in 0..200u64 {
        let r = |s: u64| parva_det::rng::rng_u64(77, s, i) as f64 / u64::MAX as f64;
        let (w, h) = (20.0 + r(1) * 300.0, 10.0 + r(2) * 150.0);
        let (x0, y0) = (-80.0 + r(3) * 680.0, -20.0 + r(4) * 280.0);
        let rect = [x0, x0 + w, y0, y0 + h];
        tiles.ranges(rect, 0.0, &mut ranges);
        for pair in ranges.windows(2) {
            assert!(pair[0].end < pair[1].start, "ascending, merged, disjoint");
        }
        for (idx, s) in segments.iter().enumerate() {
            let (lo_x, hi_x) = (
                f64::from(s.p0[0].min(s.p1[0])),
                f64::from(s.p0[0].max(s.p1[0])),
            );
            let (lo_y, hi_y) = (
                f64::from(s.p0[1].min(s.p1[1])),
                f64::from(s.p0[1].max(s.p1[1])),
            );
            let visible = hi_x >= rect[0] && lo_x <= rect[1] && hi_y >= rect[2] && lo_y <= rect[3];
            let covered = ranges.iter().any(|r| r.contains(&(idx as u32)));
            assert!(
                !visible || covered,
                "view {rect:?} misses segment {idx}: {s:?}"
            );
        }
    }
    // A small view draws far fewer instances than the whole set.
    tiles.ranges([100.0, 130.0, 100.0, 120.0], 0.0, &mut ranges);
    let drawn: u32 = ranges.iter().map(|r| r.end - r.start).sum();
    assert!(
        u64::from(drawn) * 4 < segments.len() as u64,
        "drew {drawn} of {}",
        segments.len()
    );
}

#[test]
fn tiled_segments_of_an_empty_set_are_empty() {
    let set = extract(&["AAAA", "AAAA"]);
    let (segments, tiles) = set.tiled_segments(64);
    assert!(segments.is_empty());
    let mut out = Vec::new();
    tiles.ranges([0.0, 100.0, 0.0, 100.0], 0.0, &mut out);
    assert!(out.is_empty());
}
