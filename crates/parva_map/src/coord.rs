//! Wrap-aware map coordinates.
//!
//! Map space is measured in raster pixels. The map wraps horizontally (the
//! world is a cylinder) and does not wrap vertically. All arithmetic is integer
//! or [`Fx`]; distances use an exact integer square root, so every platform
//! computes the same bits (ADR-010).

use parva_det::Fx;
use parva_det::fx::SCALE;

/// Largest raster, in pixels (`16384 x 8192`). Bounds every allocation made from untrusted sizes.
pub const MAX_PIXELS: u64 = 1 << 27;

/// Raster dimensions in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapSize {
    /// Width in pixels; the horizontal wrap period.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl MapSize {
    /// A size with `width >= 1`, `height >= 1` and at most [`MAX_PIXELS`] pixels.
    pub fn new(width: u32, height: u32) -> Option<MapSize> {
        let pixels = u64::from(width) * u64::from(height);
        (width >= 1 && height >= 1 && pixels <= MAX_PIXELS).then_some(MapSize { width, height })
    }

    /// Number of pixels.
    pub fn pixel_count(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    /// `x` wrapped into `0..width`.
    pub fn wrap_x(self, x: i64) -> i64 {
        x.rem_euclid(i64::from(self.width))
    }

    /// Signed horizontal offset from `from` to `to` along the shorter way around.
    ///
    /// The result lies in `-width/2 .. width/2` (for an odd width) or
    /// `-width/2 + 1 ..= width/2` (for an even width); a tie goes to the positive direction.
    pub fn shortest_dx(self, from: i64, to: i64) -> i64 {
        let width = i64::from(self.width);
        let half = width / 2;
        // Shift so the tie lands on +width/2, then fold into one period.
        (to - from + (width - 1 - half)).rem_euclid(width) - (width - 1 - half)
    }
}

/// A point in map space. Both axes are pixels as [`Fx`]; `x` is only meaningful modulo the map width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MapPos {
    /// Horizontal position in pixels.
    pub x: Fx,
    /// Vertical position in pixels.
    pub y: Fx,
}

impl MapPos {
    /// A point on whole-pixel coordinates.
    pub const fn from_pixels(x: i32, y: i32) -> MapPos {
        MapPos {
            x: Fx::from_int(x as i64),
            y: Fx::from_int(y as i64),
        }
    }

    /// The same point with `x` wrapped into `0 .. width`.
    pub fn wrapped(self, size: MapSize) -> MapPos {
        let period = i128::from(size.width) * i128::from(SCALE);
        let x = i128::from(self.x.raw()).rem_euclid(period);
        MapPos {
            x: Fx::from_raw(x as i64),
            y: self.y,
        }
    }

    /// Offset `(dx, dy)` from `self` to `other`, taking the shorter way around horizontally.
    pub fn delta(self, other: MapPos, size: MapSize) -> (Fx, Fx) {
        let period = i128::from(size.width) * i128::from(SCALE);
        let half = period / 2;
        let shift = period - 1 - half;
        let raw = i128::from(other.x.raw()) - i128::from(self.x.raw());
        let dx = (raw + shift).rem_euclid(period) - shift;
        (Fx::from_raw(dx as i64), other.y.saturating_sub(self.y))
    }

    /// Euclidean distance to `other` across the shortest horizontal path, rounded down to the raw unit.
    pub fn distance(self, other: MapPos, size: MapSize) -> Fx {
        let (dx, dy) = self.delta(other, size);
        let (dx, dy) = (i128::from(dx.raw()), i128::from(dy.raw()));
        let squared = (dx * dx + dy * dy) as u128;
        let root = squared.isqrt();
        Fx::from_raw(i64::try_from(root).unwrap_or(i64::MAX))
    }

    /// The pixel containing this point: `x` wraps, `y` outside the map gives `None`.
    pub fn pixel(self, size: MapSize) -> Option<(u32, u32)> {
        let wrapped = self.wrapped(size);
        let x = wrapped.x.raw().div_euclid(SCALE);
        let y = self.y.raw().div_euclid(SCALE);
        if y < 0 || y >= i64::from(size.height) {
            return None;
        }
        Some((u32::try_from(x).ok()?, u32::try_from(y).ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortest_dx_takes_the_short_way() {
        let size = MapSize::new(100, 10).unwrap();
        assert_eq!(size.shortest_dx(5, 95), -10);
        assert_eq!(size.shortest_dx(95, 5), 10);
        assert_eq!(size.shortest_dx(10, 20), 10);
        // Tie goes positive.
        assert_eq!(size.shortest_dx(0, 50), 50);
        assert_eq!(size.shortest_dx(50, 0), 50);
    }

    #[test]
    fn distance_wraps() {
        let size = MapSize::new(100, 10).unwrap();
        let a = MapPos::from_pixels(5, 3);
        let b = MapPos::from_pixels(95, 3);
        assert_eq!(a.distance(b, size), Fx::from_int(10));
        // dx = -3 across the seam, dy = 4: a 3-4-5 triangle.
        let d = MapPos::from_pixels(1, 3);
        let c = MapPos::from_pixels(98, 7);
        assert_eq!(d.distance(c, size), Fx::from_int(5));
        assert_eq!(c.distance(d, size), Fx::from_int(5));
    }

    #[test]
    fn pixel_wraps_x_and_rejects_y() {
        let size = MapSize::new(10, 4).unwrap();
        assert_eq!(MapPos::from_pixels(-1, 2).pixel(size), Some((9, 2)));
        assert_eq!(MapPos::from_pixels(23, 0).pixel(size), Some((3, 0)));
        assert_eq!(MapPos::from_pixels(1, 4).pixel(size), None);
        assert_eq!(MapPos::from_pixels(1, -1).pixel(size), None);
    }

    #[test]
    fn size_is_bounded() {
        assert!(MapSize::new(0, 5).is_none());
        assert!(MapSize::new(u32::MAX, u32::MAX).is_none());
        assert!(MapSize::new(16384, 8192).is_some());
    }
}
