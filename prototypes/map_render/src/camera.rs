//! 2D orthographic map camera with horizontal wrap.
//!
//! Map space is raster pixels: `x` wraps over `0..map_w`, `y` is clamped to
//! `0..map_h`. `scale` is physical screen pixels per map pixel. Screen
//! coordinates are physical pixels with the origin at the top left.

/// Largest zoom, in physical pixels per map pixel.
pub const MAX_SCALE: f64 = 24.0;

/// Camera state.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    /// View centre, map x (wrapped into `0..map_w`).
    pub center_x: f64,
    /// View centre, map y.
    pub center_y: f64,
    /// Physical screen pixels per map pixel.
    pub scale: f64,
    /// Map width in pixels.
    pub map_w: f64,
    /// Map height in pixels.
    pub map_h: f64,
}

impl Camera {
    /// Camera centred on the map at one screen pixel per map pixel.
    pub fn new(map_w: f64, map_h: f64) -> Self {
        Self {
            center_x: map_w / 2.0,
            center_y: map_h / 2.0,
            scale: 1.0,
            map_w,
            map_h,
        }
    }

    /// Smallest zoom: the whole map height fits the viewport.
    pub fn min_scale(&self, viewport_h: f64) -> f64 {
        viewport_h / self.map_h
    }

    /// Wrap x, clamp zoom and y so the view never leaves the map vertically.
    /// Horizontally the map wraps forever, so the viewport width plays no part.
    pub fn normalize(&mut self, viewport_h: f64) {
        self.scale = self.scale.clamp(self.min_scale(viewport_h), MAX_SCALE);
        self.center_x = self.center_x.rem_euclid(self.map_w);
        let half_h = viewport_h / 2.0 / self.scale;
        self.center_y = if half_h * 2.0 >= self.map_h {
            self.map_h / 2.0
        } else {
            self.center_y.clamp(half_h, self.map_h - half_h)
        };
    }

    /// Map position under a screen position.
    pub fn screen_to_map(&self, sx: f64, sy: f64, viewport_w: f64, viewport_h: f64) -> (f64, f64) {
        (
            self.center_x + (sx - viewport_w / 2.0) / self.scale,
            self.center_y + (sy - viewport_h / 2.0) / self.scale,
        )
    }

    /// Drag the map by a screen-space delta.
    pub fn pan_by_pixels(&mut self, dx: f64, dy: f64, viewport_h: f64) {
        self.center_x -= dx / self.scale;
        self.center_y -= dy / self.scale;
        self.normalize(viewport_h);
    }

    /// Zoom by `factor`, keeping the map point under the screen position fixed.
    pub fn zoom_at(&mut self, factor: f64, sx: f64, sy: f64, viewport_w: f64, viewport_h: f64) {
        let (mx, my) = self.screen_to_map(sx, sy, viewport_w, viewport_h);
        self.scale = (self.scale * factor).clamp(self.min_scale(viewport_h), MAX_SCALE);
        self.center_x = mx - (sx - viewport_w / 2.0) / self.scale;
        self.center_y = my - (sy - viewport_h / 2.0) / self.scale;
        self.normalize(viewport_h);
    }

    /// Whether the map copy shifted by `k * map_w` (`k` in -1..=1) can show geometry in the view.
    ///
    /// `x_extent` is the `(min, max)` unwrapped x of the geometry: polylines that
    /// cross the wrap seam keep continuous coordinates and so leave `0..map_w`.
    pub fn copy_visible(&self, k: i32, viewport_w: f64, x_extent: (i32, i32)) -> bool {
        let half_w = viewport_w / 2.0 / self.scale;
        let (view_lo, view_hi) = (self.center_x - half_w, self.center_x + half_w);
        let shift = f64::from(k) * self.map_w;
        let (copy_lo, copy_hi) = (shift + f64::from(x_extent.0), shift + f64::from(x_extent.1));
        view_hi > copy_lo && view_lo < copy_hi
    }
}
