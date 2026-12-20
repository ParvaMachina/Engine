//! The palette: one RGBA texel per province id, laid out as a 256 x 256 texture.
//!
//! A map mode paints nothing itself; it rewrites palette texels and the fill pass looks the
//! colour up by province id. The CPU copy tracks which rows changed since the last upload, so a
//! burst of ownership changes costs one `write_texture` over the dirty rows and a mode switch
//! costs one over (at most) the whole texture. The id raster is never touched.

/// Side of the square palette texture; `side * side` covers every `u16` province id.
pub const PALETTE_SIDE: u32 = 256;

const TEXELS: usize = (PALETTE_SIDE as usize) * (PALETTE_SIDE as usize);

/// CPU copy of the palette texture with dirty-row tracking.
#[derive(Clone, Debug)]
pub struct Palette {
    texels: Vec<[u8; 4]>,
    /// Inclusive range of rows changed since the last [`Palette::take_dirty_rows`].
    dirty: Option<(u32, u32)>,
}

impl Palette {
    /// A palette with every texel set to `fill`, entirely dirty.
    pub fn new(fill: [u8; 4]) -> Self {
        Self {
            texels: vec![fill; TEXELS],
            dirty: Some((0, PALETTE_SIDE - 1)),
        }
    }

    /// The colour of province `id`.
    pub fn get(&self, id: u16) -> [u8; 4] {
        self.texels[usize::from(id)]
    }

    /// Sets the colour of province `id`; returns whether it changed.
    pub fn set(&mut self, id: u16, rgba: [u8; 4]) -> bool {
        let texel = &mut self.texels[usize::from(id)];
        if *texel == rgba {
            return false;
        }
        *texel = rgba;
        let row = u32::from(id) / PALETTE_SIDE;
        self.dirty = Some(match self.dirty {
            Some((lo, hi)) => (lo.min(row), hi.max(row)),
            None => (row, row),
        });
        true
    }

    /// Marks every row dirty (after the GPU texture was recreated).
    pub fn mark_all_dirty(&mut self) {
        self.dirty = Some((0, PALETTE_SIDE - 1));
    }

    /// The inclusive row range changed since the last call, and clears it.
    pub fn take_dirty_rows(&mut self) -> Option<(u32, u32)> {
        self.dirty.take()
    }

    /// Whether any row is waiting for an upload.
    pub fn is_dirty(&self) -> bool {
        self.dirty.is_some()
    }

    /// The bytes of rows `lo..=hi`, tightly packed RGBA.
    pub fn rows(&self, lo: u32, hi: u32) -> &[u8] {
        let side = PALETTE_SIDE as usize;
        let hi = (hi as usize).min(side - 1);
        let lo = (lo as usize).min(hi);
        bytemuck::cast_slice(&self.texels[lo * side..(hi + 1) * side])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_the_span_of_dirty_rows() {
        let mut palette = Palette::new([0; 4]);
        assert_eq!(palette.take_dirty_rows(), Some((0, 255)));
        assert_eq!(palette.take_dirty_rows(), None);
        assert!(palette.set(5, [1, 2, 3, 255]));
        assert!(!palette.set(5, [1, 2, 3, 255]));
        assert!(palette.set(256 * 7 + 1, [9, 9, 9, 255]));
        assert_eq!(palette.take_dirty_rows(), Some((0, 7)));
        assert_eq!(palette.get(5), [1, 2, 3, 255]);
    }

    #[test]
    fn rows_are_tightly_packed_rgba() {
        let mut palette = Palette::new([0; 4]);
        palette.set(256, [7, 8, 9, 10]);
        let rows = palette.rows(1, 2);
        assert_eq!(rows.len(), 2 * 256 * 4);
        assert_eq!(&rows[..4], &[7, 8, 9, 10]);
    }
}
