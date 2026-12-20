//! The 2D map camera: pan, zoom about the cursor, vertical bounds and horizontal wrap.
//!
//! Map space is raster pixels. `x` wraps over `0..map_width` (the world is a cylinder), `y` is
//! clamped to `0..map_height`. `scale` is physical screen pixels per map pixel; screen
//! coordinates are physical pixels with the origin at the top left. Every conversion is
//! wrap-aware: [`Camera::screen_to_map`] returns an `x` inside `0..map_width`, and
//! [`Camera::map_to_screen`] answers with the copy of the map nearest to the view centre, so the
//! two are inverse to each other as long as the view is not wider than one copy of the map.

use std::ops::RangeInclusive;

use parva_map::MapSize;

/// Largest zoom, in physical pixels per map pixel.
pub const DEFAULT_MAX_SCALE: f64 = 24.0;

/// Lowest zoom the camera ever has, in physical pixels per map pixel.
pub const MIN_SCALE_FLOOR: f64 = 1.0e-6;

/// Size of the render target in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    /// Width in physical pixels.
    pub width: f64,
    /// Height in physical pixels.
    pub height: f64,
}

impl Viewport {
    /// A viewport of `width` x `height` physical pixels.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width: f64::from(width),
            height: f64::from(height),
        }
    }
}

/// Camera state. After changing a public field by hand call [`Camera::normalize`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// View centre, map x (kept inside `0..map_width` by [`Camera::normalize`]).
    pub center_x: f64,
    /// View centre, map y.
    pub center_y: f64,
    /// Physical screen pixels per map pixel.
    pub scale: f64,
    /// Largest allowed `scale`.
    pub max_scale: f64,
    map_w: f64,
    map_h: f64,
}

impl Camera {
    /// A camera centred on the map at one screen pixel per map pixel.
    pub fn new(size: MapSize) -> Self {
        let (map_w, map_h) = (f64::from(size.width), f64::from(size.height));
        Self {
            center_x: map_w / 2.0,
            center_y: map_h / 2.0,
            scale: 1.0,
            max_scale: DEFAULT_MAX_SCALE,
            map_w,
            map_h,
        }
    }

    /// Map width in pixels (the wrap period).
    pub fn map_width(&self) -> f64 {
        self.map_w
    }

    /// Map height in pixels.
    pub fn map_height(&self) -> f64 {
        self.map_h
    }

    /// Smallest zoom: the whole map height fits the viewport. Never below [`MIN_SCALE_FLOOR`],
    /// so a collapsed (zero-height) or garbage viewport still gives a positive finite zoom.
    pub fn min_scale(&self, viewport: Viewport) -> f64 {
        (viewport.height / self.map_h)
            .min(self.max_scale)
            .max(MIN_SCALE_FLOOR)
    }

    /// Wraps `x`, clamps the zoom and `y` so the view never leaves the map vertically.
    /// Horizontally the map wraps forever, so the viewport width plays no part.
    pub fn normalize(&mut self, viewport: Viewport) {
        let lowest = self.min_scale(viewport);
        self.scale = if self.scale.is_finite() {
            self.scale.clamp(lowest, self.max_scale.max(lowest))
        } else {
            lowest
        };
        self.center_x = if self.center_x.is_finite() {
            self.center_x.rem_euclid(self.map_w)
        } else {
            self.map_w / 2.0
        };
        let half_h = viewport.height / 2.0 / self.scale;
        // A non-finite half height (NaN viewport) would make `clamp` panic.
        self.center_y =
            if !half_h.is_finite() || half_h * 2.0 >= self.map_h || !self.center_y.is_finite() {
                self.map_h / 2.0
            } else {
                self.center_y.clamp(half_h, self.map_h - half_h)
            };
    }

    /// Zooms out until the whole map height is visible and centres the view.
    pub fn fit(&mut self, viewport: Viewport) {
        self.scale = self.min_scale(viewport);
        self.center_x = self.map_w / 2.0;
        self.center_y = self.map_h / 2.0;
        self.normalize(viewport);
    }

    /// Centres the view on a map position.
    pub fn look_at(&mut self, x: f64, y: f64, viewport: Viewport) {
        self.center_x = x;
        self.center_y = y;
        self.normalize(viewport);
    }

    /// Map position under a screen position, `x` wrapped into `0..map_width`. `y` is not
    /// clamped: a point above or below the map has `y` outside `0..map_height`.
    pub fn screen_to_map(&self, sx: f64, sy: f64, viewport: Viewport) -> (f64, f64) {
        let (x, y) = self.screen_to_map_unwrapped(sx, sy, viewport);
        (x.rem_euclid(self.map_w), y)
    }

    /// Like [`Camera::screen_to_map`] but `x` is the continuous coordinate (it may leave
    /// `0..map_width`).
    pub fn screen_to_map_unwrapped(&self, sx: f64, sy: f64, viewport: Viewport) -> (f64, f64) {
        (
            self.center_x + (sx - viewport.width / 2.0) / self.scale,
            self.center_y + (sy - viewport.height / 2.0) / self.scale,
        )
    }

    /// Screen position of a map position, on the copy of the map nearest to the view centre
    /// (at most half a map width away horizontally).
    pub fn map_to_screen(&self, mx: f64, my: f64, viewport: Viewport) -> (f64, f64) {
        let mut dx = (mx - self.center_x).rem_euclid(self.map_w);
        if dx > self.map_w / 2.0 {
            dx -= self.map_w;
        }
        (
            viewport.width / 2.0 + dx * self.scale,
            viewport.height / 2.0 + (my - self.center_y) * self.scale,
        )
    }

    /// Drags the map by a screen-space delta (the point under the cursor follows it).
    pub fn pan_by_pixels(&mut self, dx: f64, dy: f64, viewport: Viewport) {
        self.center_x -= dx / self.scale;
        self.center_y -= dy / self.scale;
        self.normalize(viewport);
    }

    /// Zooms by `factor` keeping the map point under the screen position fixed.
    pub fn zoom_at(&mut self, factor: f64, sx: f64, sy: f64, viewport: Viewport) {
        let (mx, my) = self.screen_to_map_unwrapped(sx, sy, viewport);
        let lowest = self.min_scale(viewport);
        self.scale = (self.scale * factor).clamp(lowest, self.max_scale.max(lowest));
        self.center_x = mx - (sx - viewport.width / 2.0) / self.scale;
        self.center_y = my - (sy - viewport.height / 2.0) / self.scale;
        self.normalize(viewport);
    }

    /// Zooms by `factor` about the view centre (keyboard zoom).
    pub fn zoom_center(&mut self, factor: f64, viewport: Viewport) {
        self.zoom_at(
            factor,
            viewport.width / 2.0,
            viewport.height / 2.0,
            viewport,
        );
    }

    /// The visible rectangle `[x_lo, x_hi, y_lo, y_hi]` in continuous map coordinates (`x` is
    /// not wrapped, so `x_lo` can be negative).
    pub fn view_rect(&self, viewport: Viewport) -> [f64; 4] {
        let half_w = viewport.width / 2.0 / self.scale;
        let half_h = viewport.height / 2.0 / self.scale;
        [
            self.center_x - half_w,
            self.center_x + half_w,
            self.center_y - half_h,
            self.center_y + half_h,
        ]
    }

    /// Which copies of the map (shifted by `k * map_width`) can show geometry whose continuous
    /// `x` lies in `x_extent`. Polylines that cross the wrap seam keep continuous coordinates and
    /// so leave `0..map_width`. The range is empty when nothing is visible.
    pub fn visible_copies(&self, viewport: Viewport, x_extent: (f64, f64)) -> RangeInclusive<i32> {
        let [view_lo, view_hi, ..] = self.view_rect(viewport);
        // A copy `k` is visible when `k * w + extent.1 > view_lo` and `k * w + extent.0 < view_hi`.
        let first = ((view_lo - x_extent.1) / self.map_w).floor() + 1.0;
        let last = ((view_hi - x_extent.0) / self.map_w).ceil() - 1.0;
        // Both are far inside `i32` for any map and zoom the camera allows.
        (first as i32)..=(last as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera() -> (Camera, Viewport) {
        let size = MapSize::new(1000, 500).unwrap();
        (Camera::new(size), Viewport::new(800, 400))
    }

    #[test]
    fn normalize_wraps_x_and_clamps_the_rest() {
        let (mut camera, viewport) = camera();
        camera.center_x = -50.0;
        camera.center_y = -1.0e9;
        camera.scale = 1000.0;
        camera.normalize(viewport);
        assert_eq!(camera.center_x, 950.0);
        assert_eq!(camera.scale, DEFAULT_MAX_SCALE);
        let half_h = viewport.height / 2.0 / camera.scale;
        assert_eq!(camera.center_y, half_h);
        camera.scale = 0.0001;
        camera.normalize(viewport);
        assert!((camera.scale - 0.8).abs() < 1e-12);
        assert!((camera.center_y - 250.0).abs() < 1e-9);
    }

    #[test]
    fn a_collapsed_viewport_never_panics() {
        let (mut camera, _) = camera();
        for height in [0.0, -5.0, f64::NAN, f64::INFINITY] {
            for scale in [0.0, -1.0, f64::NAN, f64::INFINITY, 2.0] {
                let viewport = Viewport { width: 0.0, height };
                camera.scale = scale;
                camera.center_y = f64::NAN;
                camera.normalize(viewport);
                assert!(camera.scale.is_finite() && camera.scale > 0.0);
                assert!(camera.center_y.is_finite() && camera.center_x.is_finite());
                camera.zoom_at(f64::NAN, 0.0, 0.0, viewport);
                camera.pan_by_pixels(f64::NAN, 3.0, viewport);
                assert!(camera.scale.is_finite() && camera.center_y.is_finite());
            }
        }
    }

    #[test]
    fn zoom_keeps_the_point_under_the_cursor() {
        let (mut camera, viewport) = camera();
        camera.scale = 2.0;
        camera.normalize(viewport);
        let before = camera.screen_to_map(123.0, 321.0, viewport);
        camera.zoom_at(1.7, 123.0, 321.0, viewport);
        let after = camera.screen_to_map(123.0, 321.0, viewport);
        assert!((before.0 - after.0).abs() < 1e-9 && (before.1 - after.1).abs() < 1e-9);
    }

    #[test]
    fn copies_cover_the_view() {
        let (mut camera, viewport) = camera();
        camera.fit(viewport);
        // 800 px at 0.8 px per map pixel is exactly one map width.
        assert_eq!(camera.visible_copies(viewport, (0.0, 1000.0)), 0..=0);
        camera.center_x = 10.0;
        assert_eq!(camera.visible_copies(viewport, (0.0, 1000.0)), -1..=0);
        // A seam-crossing polyline reaching 30 px left of the map shows in copy 1 as well.
        camera.center_x = 990.0;
        assert_eq!(camera.visible_copies(viewport, (-30.0, 1000.0)), 0..=1);
    }
}
