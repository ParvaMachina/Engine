//! The province id raster and CPU picking.
//!
//! The same raster the GPU samples is kept on the CPU, so picking never needs a
//! GPU readback. Pixel value `0` means "no province".

use crate::coord::{MapPos, MapSize};
use crate::graph::ProvinceId;

/// Why an [`IdRaster`] could not be built.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RasterError {
    /// The pixel buffer length does not match `width * height`.
    #[error("raster has {actual} pixels, expected {expected}")]
    LengthMismatch {
        /// Pixels implied by the size.
        expected: u64,
        /// Pixels supplied.
        actual: u64,
    },
}

/// Province ids, one `u16` per pixel, row-major, row 0 at the top.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdRaster {
    size: MapSize,
    ids: Vec<u16>,
}

impl IdRaster {
    /// Wraps a pixel buffer; its length must be `width * height`.
    pub fn new(size: MapSize, ids: Vec<u16>) -> Result<IdRaster, RasterError> {
        let expected = size.pixel_count();
        if ids.len() as u64 != expected {
            return Err(RasterError::LengthMismatch {
                expected,
                actual: ids.len() as u64,
            });
        }
        Ok(IdRaster { size, ids })
    }

    /// Raster dimensions.
    pub fn size(&self) -> MapSize {
        self.size
    }

    /// Every pixel, row-major.
    pub fn ids(&self) -> &[u16] {
        &self.ids
    }

    /// The raw id at a pixel, `None` outside the raster. No wrapping.
    pub fn id_at(&self, x: u32, y: u32) -> Option<u16> {
        if x >= self.size.width || y >= self.size.height {
            return None;
        }
        let index = u64::from(y) * u64::from(self.size.width) + u64::from(x);
        self.ids.get(usize::try_from(index).ok()?).copied()
    }

    /// The province under a map-space point. `x` wraps; `y` outside the map and
    /// the "no province" value give `None`.
    pub fn pick(&self, pos: MapPos) -> Option<ProvinceId> {
        let (x, y) = pos.pixel(self.size)?;
        match self.id_at(x, y)? {
            0 => None,
            id => Some(ProvinceId(id)),
        }
    }

    /// Little-endian bytes of the pixel buffer.
    pub fn to_le_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.ids.len() * 2);
        for id in &self.ids {
            bytes.extend_from_slice(&id.to_le_bytes());
        }
        bytes
    }

    /// Rebuilds a raster from [`IdRaster::to_le_bytes`] output.
    pub fn from_le_bytes(size: MapSize, bytes: &[u8]) -> Result<IdRaster, RasterError> {
        let expected = size.pixel_count();
        if bytes.len() as u64 != expected * 2 {
            return Err(RasterError::LengthMismatch {
                expected: expected * 2,
                actual: bytes.len() as u64,
            });
        }
        let (pairs, _) = bytes.as_chunks::<2>();
        let ids = pairs.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
        Ok(IdRaster { size, ids })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raster() -> IdRaster {
        let size = MapSize::new(4, 2).unwrap();
        IdRaster::new(size, vec![1, 2, 3, 0, 4, 4, 5, 5]).unwrap()
    }

    #[test]
    fn picks_with_wrap() {
        let r = raster();
        assert_eq!(r.pick(MapPos::from_pixels(1, 0)), Some(ProvinceId(2)));
        assert_eq!(r.pick(MapPos::from_pixels(-1, 1)), Some(ProvinceId(5)));
        assert_eq!(r.pick(MapPos::from_pixels(3, 0)), None);
        assert_eq!(r.pick(MapPos::from_pixels(0, 2)), None);
    }

    #[test]
    fn byte_round_trip() {
        let r = raster();
        let back = IdRaster::from_le_bytes(r.size(), &r.to_le_bytes()).unwrap();
        assert_eq!(r, back);
        assert!(IdRaster::from_le_bytes(r.size(), &[0; 3]).is_err());
    }
}
