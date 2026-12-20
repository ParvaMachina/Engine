//! Screen to province picking: the CPU raster answers, no GPU read-back.

use parva_det::Fx;
use parva_det::fx::SCALE;
use parva_map::{IdRaster, MapPos, ProvinceId};

use crate::camera::{Camera, Viewport};

/// A continuous map position as the [`MapPos`] the raster understands. The floor keeps a point
/// that sits just left of a pixel edge in the pixel on its left.
pub fn map_pos(x: f64, y: f64) -> MapPos {
    let raw = |v: f64| {
        let scaled = (v * SCALE as f64).floor();
        // A saturating cast: non-finite input lands on a value that picks nothing useful.
        scaled as i64
    };
    MapPos {
        x: Fx::from_raw(raw(x)),
        y: Fx::from_raw(raw(y)),
    }
}

/// The province under a screen position, `None` above, below or on "no province".
pub fn pick(
    raster: &IdRaster,
    camera: &Camera,
    viewport: Viewport,
    sx: f64,
    sy: f64,
) -> Option<ProvinceId> {
    let (x, y) = camera.screen_to_map(sx, sy, viewport);
    raster.pick(map_pos(x, y))
}
