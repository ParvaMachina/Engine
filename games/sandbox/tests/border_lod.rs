//! The border levels of detail on the real sandbox map (no GPU).
//!
//! Every simplified level stays within its tolerance of the baked polylines, keeps the end points
//! of every polyline (so borders that meet at a junction still meet), shrinks, and is only chosen
//! while its error on the screen stays within the budget.

#![cfg(feature = "client")]
#![allow(
    clippy::disallowed_types,
    reason = "geometry of the presentation layer: floats are legitimate outside the simulation"
)]

use std::collections::BTreeMap;

use parva_map_render::{BorderLayout, GpuSegment, LOD_MAX_ERROR_PX, LodLevel};
use sandbox::sim::map::baked_map;

fn distance(point: [f64; 2], a: [f32; 2], b: [f32; 2]) -> f64 {
    let (ax, ay) = (f64::from(a[0]), f64::from(a[1]));
    let (dx, dy) = (f64::from(b[0]) - ax, f64::from(b[1]) - ay);
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared > 0.0 {
        (((point[0] - ax) * dx + (point[1] - ay) * dy) / length_squared).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ((ax + t * dx - point[0]).powi(2) + (ay + t * dy - point[1]).powi(2)).sqrt()
}

fn level_segments<'a>(layout: &'a BorderLayout, level: &LodLevel) -> &'a [GpuSegment] {
    &layout.segments()[level.base() as usize..][..level.segment_count()]
}

#[test]
fn every_level_stays_within_its_tolerance_and_keeps_every_junction() {
    let map = baked_map().expect("the map");
    let borders = map.borders();
    let layout = BorderLayout::new(borders, map.size()).expect("the layout");
    let levels = layout.levels();
    assert!(levels.len() >= 8, "{} levels", levels.len());
    assert_eq!(levels[0].tolerance(), 0.0);
    assert!(levels[0].segment_count() >= borders.segment_count());

    let counts: Vec<usize> = levels.iter().map(LodLevel::segment_count).collect();
    eprintln!(
        "levels: {:?}",
        levels
            .iter()
            .map(|l| (l.tolerance(), l.segment_count()))
            .collect::<Vec<_>>()
    );
    assert!(
        counts.windows(2).all(|pair| pair[0] > pair[1]),
        "{counts:?}"
    );
    // The first simplified level already removes a good part of the lattice steps, and the one
    // that reaches a third of a pixel collapses most of the staircases.
    assert!(counts[1] * 100 < counts[0] * 85, "{counts:?}");
    assert!(counts[2] * 100 < counts[0] * 40, "{counts:?}");

    for level in &levels[1..] {
        let segments = level_segments(&layout, level);
        let mut by_polyline: Vec<Vec<&GpuSegment>> = vec![Vec::new(); borders.polylines().len()];
        for segment in segments {
            by_polyline[segment.poly as usize].push(segment);
        }
        for (index, own) in by_polyline.iter().enumerate() {
            let original = borders.points_of(index).expect("a polyline");
            let first = original[0].map(|v| v as f32);
            let last = original[original.len() - 1].map(|v| v as f32);
            assert!(
                !own.is_empty(),
                "polyline {index} vanished at {}",
                level.tolerance()
            );
            // The end points are the same at every level: junctions stay closed.
            assert!(own.iter().any(|s| s.p0 == first), "start of {index}");
            assert!(own.iter().any(|s| s.p1 == last), "end of {index}");
            // The pieces form one connected line from the first point to the last: every point
            // is as often the start of a piece as the end of one, except the two end points.
            let mut balance: BTreeMap<[u32; 2], i32> = BTreeMap::new();
            for s in own {
                *balance.entry(s.p0.map(f32::to_bits)).or_default() += 1;
                *balance.entry(s.p1.map(f32::to_bits)).or_default() -= 1;
            }
            balance.retain(|_, count| *count != 0);
            let mut expected: BTreeMap<[u32; 2], i32> = BTreeMap::new();
            *expected.entry(first.map(f32::to_bits)).or_default() += 1;
            *expected.entry(last.map(f32::to_bits)).or_default() -= 1;
            expected.retain(|_, count| *count != 0);
            assert_eq!(balance, expected, "polyline {index} is one connected line");
            // Every original point is within the tolerance of the simplified line.
            let stride = if original.len() > 1500 {
                10
            } else if index % 5 == 0 {
                1
            } else {
                25
            };
            for point in original.iter().step_by(stride) {
                let p = [f64::from(point[0]), f64::from(point[1])];
                let nearest = own
                    .iter()
                    .map(|s| distance(p, s.p0, s.p1))
                    .fold(f64::MAX, f64::min);
                assert!(
                    nearest <= f64::from(level.tolerance()) + 1.0e-3,
                    "polyline {index}, level {}: {point:?} is {nearest} away",
                    level.tolerance()
                );
            }
            // The middles of the baked edges too (the simplified line may leave the lattice).
            for pair in original.windows(2).step_by(stride) {
                let mid = [
                    (f64::from(pair[0][0]) + f64::from(pair[1][0])) / 2.0,
                    (f64::from(pair[0][1]) + f64::from(pair[1][1])) / 2.0,
                ];
                let nearest = own
                    .iter()
                    .map(|s| distance(mid, s.p0, s.p1))
                    .fold(f64::MAX, f64::min);
                assert!(
                    nearest <= f64::from(level.tolerance()) + 1.0e-3,
                    "polyline {index}, level {}: edge middle {mid:?} is {nearest} away",
                    level.tolerance()
                );
            }
        }
    }
}

#[test]
fn a_level_is_only_chosen_while_its_error_on_the_screen_fits_the_budget() {
    let map = baked_map().expect("the map");
    let layout = BorderLayout::new(map.borders(), map.size()).expect("the layout");
    let tolerances: Vec<f32> = layout.levels().iter().map(LodLevel::tolerance).collect();
    let mut level = 0;
    // Zoom out slowly from 24 pixels per map pixel to 0.05 and back in: never over the budget,
    // never coarser than needed by more than the hysteresis, and few changes of level.
    let mut scales: Vec<f64> = (0..400)
        .map(|i| 24.0 * (0.05_f64 / 24.0).powf(f64::from(i) / 399.0))
        .collect();
    let back: Vec<f64> = scales.iter().rev().copied().collect();
    scales.extend(back);
    let mut changes = 0;
    for scale in scales {
        let next = layout.choose_level(scale, level);
        assert!(
            f64::from(tolerances[next]) * scale <= LOD_MAX_ERROR_PX,
            "scale {scale}: level {next} is {} px off",
            f64::from(tolerances[next]) * scale
        );
        changes += usize::from(next != level);
        level = next;
    }
    // Out through every level and back: about two changes per level, no flipping.
    assert!(changes <= 2 * layout.levels().len(), "{changes} changes");
    assert!(changes >= layout.levels().len() - 1);
}

fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

/// The same frame with and without the simplified levels (lavapipe in the container; without a
/// usable adapter the test skips, `PARVA_REQUIRE_GPU=1` makes that a failure): far fewer segments
/// are drawn, and the picture is the same to within the sub-pixel shift the tolerance allows.
#[test]
fn the_simplified_borders_draw_the_same_picture_with_far_fewer_segments() {
    use std::sync::Arc;

    use parva_gfx::{Gpu, GpuConfig, OffscreenTarget, PassTarget, wgpu};
    use parva_map_render::{Camera, MapFrame, MapRenderer, MapTheme, ProvinceFacts, Viewport};

    let gpu = match Gpu::new(GpuConfig::default()) {
        Ok(gpu) => gpu,
        Err(error) => {
            assert!(
                !env_is_one("PARVA_REQUIRE_GPU"),
                "PARVA_REQUIRE_GPU=1 but no adapter is available: {error}"
            );
            eprintln!("SKIP: no GPU adapter ({error})");
            return;
        }
    };
    let map = Arc::new(baked_map().expect("the map").clone());
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer =
        MapRenderer::new(Arc::clone(&map), MapTheme::default(), format).expect("a renderer");
    // Owners, so that country borders (the wide ones) exist next to province borders.
    let ids: Vec<_> = map.graph().provinces().iter().map(|p| p.id).collect();
    renderer
        .update_provinces(ids.iter().enumerate().map(|(i, id)| {
            (
                *id,
                ProvinceFacts {
                    owner: (i % 7) as u32 + 1,
                    value: 0,
                },
            )
        }))
        .expect("facts");
    let target = OffscreenTarget::new(&gpu, "border lod", 1920, 1080, format).expect("a target");
    let viewport = Viewport::new(1920, 1080);
    let mut camera = Camera::new(map.size());
    camera.fit(viewport);
    let fit = camera.scale;

    // (zoom as a multiple of the fit, the least the segments must shrink by)
    for (zoom, shrink) in [(1.0, 3.5), (1.25, 2.5), (1.5, 1.4)] {
        camera.scale = fit * zoom;
        camera.normalize(viewport);
        let frame = MapFrame {
            camera,
            viewport: (1920, 1080),
            dpi: 1.0,
            draw_borders: true,
        };
        let mut drawn = Vec::new();
        for lod in [false, true] {
            renderer.set_lod_enabled(lod);
            let (stats, _) = renderer
                .render(&gpu, PassTarget::Offscreen(&target), &frame, None)
                .expect("a frame");
            drawn.push((stats, target.read_pixels(&gpu).expect("pixels")));
        }
        let ((baked, before), (simplified, after)) = (&drawn[0], &drawn[1]);
        assert_eq!(baked.lod_level, 0);
        assert!(
            simplified.lod_level >= 1,
            "zoom {zoom}: a simplified level is used"
        );
        let (segments_before, segments_after) = (
            f64::from(baked.segments_drawn),
            f64::from(simplified.segments_drawn),
        );
        assert!(
            segments_before / segments_after >= shrink,
            "zoom {zoom}: {segments_before} segments became {segments_after}"
        );
        let mut far = 0usize;
        let mut total = 0u64;
        for (p, q) in before
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after.as_chunks::<4>().0)
        {
            let d = (0..3).map(|i| p[i].abs_diff(q[i])).max().unwrap_or(0);
            total += u64::from(d);
            far += usize::from(d > 96);
        }
        let pixels = before.len() / 4;
        let (far_share, mean) = (
            far as f64 * 100.0 / pixels as f64,
            total as f64 / pixels as f64,
        );
        eprintln!(
            "zoom {zoom}: {segments_before} -> {segments_after} segments, {far_share:.3}% of the pixels differ by more than 96, mean difference {mean:.2}"
        );
        // Only pixels on a border can differ, and by the sub-pixel shift of an anti-aliased line.
        assert!(
            far_share < 1.5,
            "zoom {zoom}: {far_share}% of the pixels differ"
        );
        assert!(mean < 8.0, "zoom {zoom}: mean difference {mean}");
    }
}
