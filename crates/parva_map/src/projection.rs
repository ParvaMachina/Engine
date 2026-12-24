//! Map projection: an integer affine georeference plus a projection label.
//!
//! The artifact records where the raster sits on the globe as an affine transform in
//! micro-degrees (`10^-6` degree): the position of pixel `(0, 0)` and the size of one pixel
//! on each axis. The transform is exact integer arithmetic, so every platform computes the
//! same bits (ADR-010). The `projection` label (`"equirectangular"`, `"mercator"`, ...)
//! tells tools which projection the raster was drawn in; the layer-1 code never evaluates a
//! non-linear projection. A presentation layer that needs one converts with the label and
//! may use floating point there.

use parva_det::Fx;
use parva_det::fx::SCALE;
use serde::{Deserialize, Serialize};

use crate::coord::MapPos;

/// Largest magnitude of an origin or per-pixel value (about `10^12` micro-degrees).
pub const MAX_GEOREF_VALUE: i64 = 1 << 40;
/// Longest projection label, in bytes.
pub const MAX_PROJECTION_LEN: usize = 64;

/// Why a [`Georef`] is not usable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GeorefError {
    /// A pixel size is zero, so the transform cannot be inverted.
    #[error("a georeference pixel size is zero")]
    ZeroScale,
    /// An origin or pixel size is outside [`MAX_GEOREF_VALUE`].
    #[error("a georeference value is out of range")]
    OutOfRange,
    /// The projection label is empty, too long or has characters outside `[a-z0-9_.:-]`.
    #[error("the projection label is invalid")]
    Label,
}

/// A raster-to-globe placement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Georef {
    /// Longitude and latitude of pixel `(0, 0)`'s top-left corner, in micro-degrees.
    pub origin_microdeg: [i64; 2],
    /// Micro-degrees covered by one pixel along `x` and `y`. `y` is usually negative
    /// because row 0 is the top.
    pub microdeg_per_px: [i64; 2],
    /// Projection label, `[a-z0-9_.:-]+`.
    pub projection: String,
}

impl Georef {
    /// A validated georeference.
    pub fn new(
        origin_microdeg: [i64; 2],
        microdeg_per_px: [i64; 2],
        projection: &str,
    ) -> Result<Georef, GeorefError> {
        let georef = Georef {
            origin_microdeg,
            microdeg_per_px,
            projection: projection.to_owned(),
        };
        georef.validate()?;
        Ok(georef)
    }

    /// Checks the invariants of [`Georef::new`].
    pub fn validate(&self) -> Result<(), GeorefError> {
        if self.microdeg_per_px.contains(&0) {
            return Err(GeorefError::ZeroScale);
        }
        let in_range = |value: &i64| value.unsigned_abs() <= MAX_GEOREF_VALUE.unsigned_abs();
        if !self.origin_microdeg.iter().all(in_range) || !self.microdeg_per_px.iter().all(in_range)
        {
            return Err(GeorefError::OutOfRange);
        }
        let label_ok = !self.projection.is_empty()
            && self.projection.len() <= MAX_PROJECTION_LEN
            && self
                .projection
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b':' | b'-'));
        if !label_ok {
            return Err(GeorefError::Label);
        }
        Ok(())
    }

    /// The `[longitude, latitude]` in micro-degrees of a map point, rounded down.
    ///
    /// The point is taken as it is; wrap `x` first ([`MapPos::wrapped`]) to stay in one world copy.
    pub fn to_microdeg(&self, pos: MapPos) -> [i64; 2] {
        let one = |origin: i64, per_px: i64, pixel: Fx| {
            let offset = i128::from(pixel.raw()) * i128::from(per_px);
            let value = i128::from(origin) + offset.div_euclid(i128::from(SCALE));
            i64::try_from(value).unwrap_or(if value < 0 { i64::MIN } else { i64::MAX })
        };
        [
            one(self.origin_microdeg[0], self.microdeg_per_px[0], pos.x),
            one(self.origin_microdeg[1], self.microdeg_per_px[1], pos.y),
        ]
    }

    /// The map point of a `[longitude, latitude]` in micro-degrees, rounded down to the raw
    /// `Fx` unit; `None` when the result does not fit.
    pub fn from_microdeg(&self, microdeg: [i64; 2]) -> Option<MapPos> {
        let one = |origin: i64, per_px: i64, value: i64| {
            let delta = (i128::from(value) - i128::from(origin)) * i128::from(SCALE);
            // True floor division: `div_euclid` rounds up when the divisor is negative.
            let raw = if per_px < 0 {
                (-delta).div_euclid(-i128::from(per_px))
            } else {
                delta.div_euclid(i128::from(per_px))
            };
            i64::try_from(raw).ok().map(Fx::from_raw)
        };
        Some(MapPos {
            x: one(
                self.origin_microdeg[0],
                self.microdeg_per_px[0],
                microdeg[0],
            )?,
            y: one(
                self.origin_microdeg[1],
                self.microdeg_per_px[1],
                microdeg[1],
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world() -> Georef {
        // A 360 x 180 degree raster of 3600 x 1800 pixels: 0.1 degree per pixel.
        Georef::new(
            [-180_000_000, 90_000_000],
            [100_000, -100_000],
            "equirectangular",
        )
        .unwrap()
    }

    #[test]
    fn transforms_whole_pixels_exactly() {
        let georef = world();
        assert_eq!(
            georef.to_microdeg(MapPos::from_pixels(0, 0)),
            [-180_000_000, 90_000_000]
        );
        assert_eq!(georef.to_microdeg(MapPos::from_pixels(1800, 900)), [0, 0]);
        let back = georef.from_microdeg([0, 0]).unwrap();
        assert_eq!(back, MapPos::from_pixels(1800, 900));
    }

    #[test]
    fn fractions_round_down() {
        let georef = world();
        // Half a pixel along x is 50_000 micro-degrees.
        let half = MapPos {
            x: Fx::from_raw(5_000),
            y: Fx::ZERO,
        };
        assert_eq!(georef.to_microdeg(half)[0], -180_000_000 + 50_000);
        // One micro-degree east of the origin is a hundred-thousandth of a pixel: 0.1 raw unit, rounded down.
        let east = georef.from_microdeg([-179_999_999, 90_000_000]).unwrap();
        assert_eq!(east.x, Fx::ZERO);
    }

    #[test]
    fn rounds_down_on_a_negative_pixel_size_too() {
        let georef = world();
        // y runs south: one micro-degree below the origin latitude is 1e-5 pixel, 0.1 raw unit.
        let just_below = georef.from_microdeg([-180_000_000, 89_999_999]).unwrap();
        assert_eq!(just_below.y, Fx::ZERO);
        // A micro-degree past one whole pixel (100_000 micro-degrees) stays at the whole pixel.
        let past = georef.from_microdeg([-180_000_000, 89_899_999]).unwrap();
        assert_eq!(past.y, Fx::from_int(1));
        // Above the origin the value is negative and rounds toward minus infinity.
        let above = georef.from_microdeg([-180_000_000, 90_000_001]).unwrap();
        assert_eq!(above.y, Fx::from_raw(-1));
    }

    #[test]
    fn rejects_unusable_values() {
        assert_eq!(
            Georef::new([0, 0], [0, 1], "x").unwrap_err(),
            GeorefError::ZeroScale
        );
        assert_eq!(
            Georef::new([i64::MAX, 0], [1, 1], "x").unwrap_err(),
            GeorefError::OutOfRange
        );
        assert_eq!(
            Georef::new([0, 0], [1, 1], "Mercator").unwrap_err(),
            GeorefError::Label
        );
        assert_eq!(
            Georef::new([0, 0], [1, 1], "").unwrap_err(),
            GeorefError::Label
        );
        assert!(Georef::new([0, 0], [1, 1], "epsg:3857").is_ok());
    }
}
