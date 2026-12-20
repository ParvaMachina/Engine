//! Camera and picking: pure CPU, no adapter needed.

mod common;

use common::{ALPHA, BETA, DELTA, GAMMA, ISLET, NORTH_SEA, tiny_map};
use parva_map_render::{Camera, MapRenderer, MapTheme, Viewport, picking};

/// A tiny deterministic generator for sweeps (no proptest in this crate).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn setup() -> (Camera, Viewport) {
    let map = tiny_map();
    (Camera::new(map.size()), Viewport::new(96, 48))
}

#[test]
fn screen_and_map_round_trip_across_the_seam() {
    let (mut camera, viewport) = setup();
    let width = camera.map_width();
    let mut rng = Lcg(7);
    // Centres on both sides of the seam, on it, and just off it.
    let centres = [0.0, 1e-9, 0.25, 5.999, 6.0, 11.75, 11.999_999, width - 1e-9];
    for &centre in &centres {
        for _ in 0..500 {
            camera.center_x = centre;
            camera.center_y = 3.0;
            // Zoom 8x is the whole map; up to 24x is a close-up.
            camera.scale = 8.0 + rng.next() * 16.0;
            camera.normalize(viewport);
            // Points within half a map width of the centre: the copy `map_to_screen` picks is
            // unique there.
            let half = (width / 2.0 * camera.scale).min(viewport.width / 2.0);
            let sx = viewport.width / 2.0 + (rng.next() * 2.0 - 1.0) * half * 0.999;
            let sy = rng.next() * viewport.height;

            let (mx, my) = camera.screen_to_map(sx, sy, viewport);
            assert!((0.0..width).contains(&mx), "x {mx} is not wrapped");
            let (bx, by) = camera.map_to_screen(mx, my, viewport);
            assert!(
                (bx - sx).abs() < 1e-6 && (by - sy).abs() < 1e-6,
                "centre {centre}: ({sx}, {sy}) -> ({mx}, {my}) -> ({bx}, {by})"
            );
        }
    }
}

#[test]
fn map_points_return_to_the_same_point_modulo_the_width() {
    let (mut camera, viewport) = setup();
    let width = camera.map_width();
    let mut rng = Lcg(11);
    for _ in 0..2000 {
        camera.center_x = rng.next() * width;
        camera.scale = 8.0 + rng.next() * 16.0;
        camera.center_y = 3.0;
        camera.normalize(viewport);
        let (mx, my) = (rng.next() * width, rng.next() * 6.0);
        let (sx, sy) = camera.map_to_screen(mx, my, viewport);
        let (rx, ry) = camera.screen_to_map(sx, sy, viewport);
        let dx = (rx - mx).rem_euclid(width);
        assert!(
            dx < 1e-6 || width - dx < 1e-6,
            "x {mx} came back as {rx} (centre {})",
            camera.center_x
        );
        assert!((ry - my).abs() < 1e-6);
    }
}

#[test]
fn zoom_about_the_cursor_works_over_the_seam() {
    let (mut camera, viewport) = setup();
    camera.center_x = 0.2;
    camera.scale = 10.0;
    camera.normalize(viewport);
    let before = camera.screen_to_map(10.0, 30.0, viewport);
    camera.zoom_at(1.5, 10.0, 30.0, viewport);
    let after = camera.screen_to_map(10.0, 30.0, viewport);
    let dx = (after.0 - before.0).rem_euclid(12.0);
    assert!(dx < 1e-9 || 12.0 - dx < 1e-9);
    assert!((after.1 - before.1).abs() < 1e-9);
}

#[test]
fn the_view_stays_inside_the_map_vertically() {
    let (mut camera, viewport) = setup();
    camera.scale = 24.0;
    camera.normalize(viewport);
    camera.pan_by_pixels(0.0, 1.0e6, viewport);
    let [_, _, y_lo, y_hi] = camera.view_rect(viewport);
    assert!(y_lo >= -1e-9 && y_hi <= 6.0 + 1e-9, "[{y_lo}, {y_hi}]");
    camera.pan_by_pixels(0.0, -1.0e6, viewport);
    let [_, _, y_lo, y_hi] = camera.view_rect(viewport);
    assert!(y_lo >= -1e-9 && y_hi <= 6.0 + 1e-9, "[{y_lo}, {y_hi}]");
    // Zooming out stops at the whole map height.
    camera.zoom_at(1e-6, 48.0, 24.0, viewport);
    assert!((camera.scale - 8.0).abs() < 1e-12);
}

#[test]
fn picking_answers_with_the_province_under_every_pixel() {
    let map = tiny_map();
    let renderer =
        MapRenderer::new(map.clone(), MapTheme::default(), parva_gfx_format()).expect("renderer");
    let (mut camera, viewport) = setup();
    camera.center_x = 6.0;
    camera.center_y = 3.0;
    camera.scale = 8.0;
    camera.normalize(viewport);
    for sy in 0..48 {
        for sx in 0..96 {
            let (mx, my) = (sx / 8, sy / 8);
            let expected = map.raster().id_at(mx, my).map(parva_map::ProvinceId);
            let picked = renderer.pick(&camera, viewport, f64::from(sx) + 0.5, f64::from(sy) + 0.5);
            assert_eq!(picked, expected, "screen ({sx}, {sy})");
        }
    }
}

#[test]
fn picking_wraps_at_the_seam() {
    let map = tiny_map();
    let (mut camera, viewport) = setup();
    camera.center_x = 0.0;
    camera.center_y = 3.0;
    camera.scale = 8.0;
    camera.normalize(viewport);
    let raster = map.raster();
    // Screen x = 48 is map x = 0; one pixel to its left is map x = 11 (delta), at row 3
    // alpha's neighbour islet sits inside alpha, so look at row 2 (y = 2.5).
    let pick = |sx: f64, sy: f64| picking::pick(raster, &camera, viewport, sx, sy);
    assert_eq!(pick(47.5, 24.0 - 4.0), Some(DELTA));
    assert_eq!(pick(48.5, 24.0 - 4.0), Some(ALPHA));
    // Three pixels left of the seam: gamma at map x = 9 (screen 24..32 is x in -3..-2 = 9..10).
    assert_eq!(pick(24.5, 20.0), Some(GAMMA));
    // Three pixels right of the seam: beta starts at map x = 3.
    assert_eq!(pick(48.0 + 3.5 * 8.0, 20.0), Some(BETA));
    // The islet inside alpha: map (1.5, 3.5) -> screen (48 + 12, 24 + 4).
    assert_eq!(pick(60.0, 28.0), Some(ISLET));
}

#[test]
fn picking_outside_the_map_height_finds_nothing() {
    let map = tiny_map();
    let (mut camera, viewport) = setup();
    camera.center_x = 6.0;
    camera.center_y = 0.0;
    camera.scale = 8.0;
    let raster = map.raster();
    // The view centre is the top edge: the upper half is above the map.
    assert_eq!(picking::pick(raster, &camera, viewport, 48.0, 10.0), None);
    assert_eq!(
        picking::pick(raster, &camera, viewport, 48.0, 24.0 + 4.0),
        Some(NORTH_SEA)
    );
    camera.center_y = 6.0;
    assert_eq!(picking::pick(raster, &camera, viewport, 48.0, 40.0), None);
}

fn parva_gfx_format() -> parva_gfx::wgpu::TextureFormat {
    parva_gfx::wgpu::TextureFormat::Rgba8Unorm
}
