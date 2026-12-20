//! Baked border polylines.
//!
//! One polyline per run of border between a pair of provinces, in map space on
//! the pixel-corner lattice. A polyline that crosses the seam keeps continuous
//! *unwrapped* `x` coordinates, which may leave `0..width`.

use crate::graph::ProvinceId;
use serde::{Deserialize, Serialize};

/// One border run between two provinces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorderPolyline {
    /// The smaller province id of the pair.
    pub a: ProvinceId,
    /// The larger province id of the pair.
    pub b: ProvinceId,
    /// Index of the first point in [`Borders::points`].
    pub start: u32,
    /// Number of points; at least 2. A closed loop ends on its starting point: the last point equals the first one
    /// modulo the map width (a loop that winds around the whole cylinder ends one width away).
    pub len: u32,
}

/// Why a [`Borders`] set is not well formed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BorderError {
    /// A polyline's province pair is not ordered `a < b`.
    #[error("polyline {0} does not have a < b")]
    PairOrder(usize),
    /// A polyline has fewer than two points or reaches past the point list.
    #[error("polyline {0} has an invalid point range")]
    Range(usize),
}

/// All baked borders of a map.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Borders {
    polylines: Vec<BorderPolyline>,
    points: Vec<[i32; 2]>,
}

impl Borders {
    /// Builds a border set and checks every polyline range.
    pub fn new(
        polylines: Vec<BorderPolyline>,
        points: Vec<[i32; 2]>,
    ) -> Result<Borders, BorderError> {
        for (index, polyline) in polylines.iter().enumerate() {
            if polyline.a >= polyline.b {
                return Err(BorderError::PairOrder(index));
            }
            let end = u64::from(polyline.start) + u64::from(polyline.len);
            if polyline.len < 2 || end > points.len() as u64 {
                return Err(BorderError::Range(index));
            }
        }
        Ok(Borders { polylines, points })
    }

    /// Every polyline.
    pub fn polylines(&self) -> &[BorderPolyline] {
        &self.polylines
    }

    /// Every point of every polyline.
    pub fn points(&self) -> &[[i32; 2]] {
        &self.points
    }

    /// Points of one polyline.
    pub fn points_of(&self, index: usize) -> Option<&[[i32; 2]]> {
        let polyline = self.polylines.get(index)?;
        self.points
            .get(polyline.start as usize..(polyline.start + polyline.len) as usize)
    }

    /// Total number of line segments over all polylines.
    pub fn segment_count(&self) -> usize {
        self.polylines
            .iter()
            .map(|polyline| polyline.len as usize - 1)
            .sum()
    }
}
