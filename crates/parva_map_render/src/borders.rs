//! Border geometry on the CPU side: the baked polylines cut into line segments, grouped by map
//! tile for view culling, plus the per-polyline style words.
//!
//! The baked polylines (`parva_map::Borders`) are used as they are: no geometry is rebuilt when
//! a province changes hands. Only the style word of a polyline (province border or country
//! border) changes, and the polylines of one province are found through a province -> polyline
//! index built once.

use std::ops::Range;

use bytemuck::{Pod, Zeroable};
use parva_map::{Borders, MapSize};

use crate::MapRenderError;

/// Edge of a culling tile in map pixels.
pub const TILE: i32 = 256;

/// Style word: the border between two provinces of the same owner (or no owner).
pub const STYLE_PROVINCE: u32 = 0;
/// Style word: the border between land provinces of different owners.
pub const STYLE_COUNTRY: u32 = 1;

/// One border segment as the vertex shader reads it (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct GpuSegment {
    /// Start point, continuous map coordinates.
    pub p0: [f32; 2],
    /// End point.
    pub p1: [f32; 2],
    /// Index of the polyline, which selects the style word.
    pub poly: u32,
    /// Padding to 24 bytes.
    pub pad: u32,
}

/// Segment ranges per tile; a view draws only the ranges it can see.
///
/// A segment lives in the tile that holds its midpoint. Tiles are row-major, so the tiles of one
/// tile row inside a column interval are one contiguous range.
#[derive(Clone, Debug)]
pub struct SegmentTiles {
    tile: i32,
    col0: i32,
    cols: i32,
    rows: i32,
    /// First segment of each tile plus the total at the end (`cols * rows + 1` entries).
    starts: Vec<u32>,
    /// Longest segment extent (max of |dx|, |dy|) in map pixels.
    max_len: i32,
    /// Smallest and largest continuous `x` of any border point.
    x_bounds: (i32, i32),
}

impl SegmentTiles {
    /// Smallest and largest continuous `x` any border point has; it leaves `0..width` when a
    /// polyline crosses the seam.
    pub fn x_extent(&self) -> (f64, f64) {
        (f64::from(self.x_bounds.0), f64::from(self.x_bounds.1))
    }

    /// Ranges of segments whose bounding box can meet the rectangle `[x_lo, x_hi, y_lo, y_hi]`
    /// grown by `margin` map pixels (all in segment space). Ranges ascend and adjacent ones are
    /// merged; `out` is cleared first.
    pub fn ranges(&self, rect: [f64; 4], margin: f64, out: &mut Vec<Range<u32>>) {
        out.clear();
        // +1: midpoints are rounded down when a segment is assigned to its tile.
        let grow = margin + f64::from(self.max_len) / 2.0 + 1.0;
        let tile = f64::from(self.tile);
        let col_lo = (((rect[0] - grow) / tile).floor() as i64 - i64::from(self.col0)).max(0);
        let col_hi = (((rect[1] + grow) / tile).floor() as i64 - i64::from(self.col0))
            .min(i64::from(self.cols) - 1);
        let row_lo = (((rect[2] - grow) / tile).floor() as i64).max(0);
        let row_hi = (((rect[3] + grow) / tile).floor() as i64).min(i64::from(self.rows) - 1);
        if col_lo > col_hi || row_lo > row_hi {
            return;
        }
        for row in row_lo..=row_hi {
            let base = (row * i64::from(self.cols)) as usize;
            let range =
                self.starts[base + col_lo as usize]..self.starts[base + col_hi as usize + 1];
            if range.is_empty() {
                continue;
            }
            match out.last_mut() {
                Some(last) if last.end == range.start => last.end = range.end,
                _ => out.push(range),
            }
        }
    }
}

/// Border geometry and style state of one map.
#[derive(Clone, Debug)]
pub struct BorderLayout {
    segments: Vec<GpuSegment>,
    tiles: SegmentTiles,
    /// Province pair of every polyline.
    pairs: Vec<(u16, u16)>,
    /// CSR index: `items[offsets[id]..offsets[id + 1]]` are the polylines touching province `id`.
    offsets: Vec<u32>,
    items: Vec<u32>,
    styles: Vec<u32>,
    /// Inclusive span of polylines whose style changed since the last upload.
    dirty: Option<(usize, usize)>,
}

impl BorderLayout {
    /// Cuts the baked polylines into segments and indexes them. Every style starts at
    /// [`STYLE_PROVINCE`] and the whole style buffer is dirty.
    ///
    /// Fails when a point lies outside `-2 * width ..= 3 * width` horizontally or outside
    /// `0..=height` vertically: a polyline that crosses the seam keeps continuous coordinates,
    /// but nothing legitimate goes that far, and the tile index must stay bounded.
    pub fn new(borders: &Borders, size: MapSize) -> Result<Self, MapRenderError> {
        let (width, height) = (i64::from(size.width), i64::from(size.height));
        for &[x, y] in borders.points() {
            let (x, y) = (i64::from(x), i64::from(y));
            if x < -2 * width || x > 3 * width || y < 0 || y > height {
                return Err(MapRenderError::BorderOutOfRange { x, y });
            }
        }
        let polylines = borders.polylines();
        let pairs: Vec<(u16, u16)> = polylines.iter().map(|p| (p.a.0, p.b.0)).collect();

        // Province -> polyline index.
        let slots = usize::from(u16::MAX) + 2;
        let mut offsets = vec![0u32; slots + 1];
        for &(a, b) in &pairs {
            offsets[usize::from(a) + 1] += 1;
            offsets[usize::from(b) + 1] += 1;
        }
        for i in 0..slots {
            offsets[i + 1] += offsets[i];
        }
        let mut cursor = offsets.clone();
        let mut items = vec![0u32; offsets[slots] as usize];
        for (index, &(a, b)) in pairs.iter().enumerate() {
            for province in [a, b] {
                let slot = &mut cursor[usize::from(province)];
                items[*slot as usize] = index as u32;
                *slot += 1;
            }
        }

        let (segments, tiles) = tile_segments(borders);
        Ok(Self {
            segments,
            tiles,
            styles: vec![STYLE_PROVINCE; pairs.len()],
            dirty: (!pairs.is_empty()).then_some((0, pairs.len() - 1)),
            pairs,
            offsets,
            items,
        })
    }

    /// Segments grouped by tile (the instance order of the draw).
    pub fn segments(&self) -> &[GpuSegment] {
        &self.segments
    }

    /// The tile index.
    pub fn tiles(&self) -> &SegmentTiles {
        &self.tiles
    }

    /// Number of polylines.
    pub fn polyline_count(&self) -> usize {
        self.pairs.len()
    }

    /// The province pair of a polyline.
    pub fn pair(&self, polyline: usize) -> (u16, u16) {
        self.pairs[polyline]
    }

    /// Polylines touching province `id`.
    pub fn polylines_of(&self, id: u16) -> &[u32] {
        let id = usize::from(id);
        &self.items[self.offsets[id] as usize..self.offsets[id + 1] as usize]
    }

    /// The style words, one per polyline.
    pub fn styles(&self) -> &[u32] {
        &self.styles
    }

    /// Sets a polyline's style and widens the dirty span; returns whether it changed.
    pub fn set_style(&mut self, polyline: usize, style: u32) -> bool {
        if self.styles[polyline] == style {
            return false;
        }
        self.styles[polyline] = style;
        self.dirty = Some(match self.dirty {
            Some((lo, hi)) => (lo.min(polyline), hi.max(polyline)),
            None => (polyline, polyline),
        });
        true
    }

    /// Marks every style dirty (after the GPU buffer was recreated).
    pub fn mark_all_dirty(&mut self) {
        self.dirty = (!self.pairs.is_empty()).then_some((0, self.pairs.len() - 1));
    }

    /// The inclusive span of changed polylines since the last call, and clears it.
    pub fn take_dirty(&mut self) -> Option<(usize, usize)> {
        self.dirty.take()
    }
}

fn tile_segments(borders: &Borders) -> (Vec<GpuSegment>, SegmentTiles) {
    let points = borders.points();
    if borders.polylines().is_empty() || points.is_empty() {
        let tiles = SegmentTiles {
            tile: TILE,
            col0: 0,
            cols: 1,
            rows: 1,
            starts: vec![0, 0],
            max_len: 0,
            x_bounds: (0, 0),
        };
        return (Vec::new(), tiles);
    }
    let (min_x, max_x) = points.iter().fold((i32::MAX, i32::MIN), |(lo, hi), p| {
        (lo.min(p[0]), hi.max(p[0]))
    });
    let max_y = points.iter().map(|p| p[1]).max().unwrap_or(0);
    let col0 = min_x.div_euclid(TILE);
    let cols = max_x.div_euclid(TILE) - col0 + 1;
    let rows = max_y.div_euclid(TILE) + 1;

    struct Raw {
        p0: [i32; 2],
        p1: [i32; 2],
        poly: u32,
    }
    let mut all = Vec::with_capacity(borders.segment_count());
    let mut max_len = 0;
    for index in 0..borders.polylines().len() {
        let Some(line) = borders.points_of(index) else {
            continue;
        };
        for pair in line.windows(2) {
            max_len = max_len
                .max((pair[1][0] - pair[0][0]).abs())
                .max((pair[1][1] - pair[0][1]).abs());
            all.push(Raw {
                p0: pair[0],
                p1: pair[1],
                poly: index as u32,
            });
        }
    }
    let tile_of = |s: &Raw| {
        let mx = (s.p0[0] + s.p1[0]).div_euclid(2);
        let my = (s.p0[1] + s.p1[1]).div_euclid(2);
        (my.div_euclid(TILE) * cols + (mx.div_euclid(TILE) - col0)) as usize
    };
    let mut starts = vec![0u32; (cols * rows) as usize + 1];
    for s in &all {
        starts[tile_of(s) + 1] += 1;
    }
    for i in 0..starts.len() - 1 {
        starts[i + 1] += starts[i];
    }
    let mut cursor = starts.clone();
    let mut sorted = vec![GpuSegment::zeroed(); all.len()];
    for s in &all {
        let slot = &mut cursor[tile_of(s)];
        sorted[*slot as usize] = GpuSegment {
            p0: [s.p0[0] as f32, s.p0[1] as f32],
            p1: [s.p1[0] as f32, s.p1[1] as f32],
            poly: s.poly,
            pad: 0,
        };
        *slot += 1;
    }
    (
        sorted,
        SegmentTiles {
            tile: TILE,
            col0,
            cols,
            rows,
            starts,
            max_len,
            x_bounds: (min_x, max_x),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use parva_map::{BorderPolyline, ProvinceId};

    fn borders() -> Borders {
        // Two polylines: a short one near the origin and a long one far right and below.
        let polylines = vec![
            BorderPolyline {
                a: ProvinceId(1),
                b: ProvinceId(2),
                start: 0,
                len: 3,
            },
            BorderPolyline {
                a: ProvinceId(2),
                b: ProvinceId(3),
                start: 3,
                len: 2,
            },
        ];
        let points = vec![[0, 0], [0, 4], [3, 4], [700, 600], [700, 640]];
        Borders::new(polylines, points).unwrap()
    }

    #[test]
    fn points_far_outside_the_map_are_rejected() {
        let polylines = vec![BorderPolyline {
            a: ProvinceId(1),
            b: ProvinceId(2),
            start: 0,
            len: 2,
        }];
        let borders = Borders::new(polylines, vec![[0, 0], [i32::MAX, 5]]).unwrap();
        let size = MapSize::new(100, 50).unwrap();
        assert!(matches!(
            BorderLayout::new(&borders, size),
            Err(MapRenderError::BorderOutOfRange { .. })
        ));
    }

    #[test]
    fn index_finds_the_polylines_of_a_province() {
        let layout = BorderLayout::new(&borders(), MapSize::new(1000, 700).unwrap()).unwrap();
        assert_eq!(layout.polylines_of(1), &[0]);
        assert_eq!(layout.polylines_of(2), &[0, 1]);
        assert_eq!(layout.polylines_of(3), &[1]);
        assert!(layout.polylines_of(9).is_empty());
        assert_eq!(layout.segments().len(), 3);
    }

    #[test]
    fn view_culling_keeps_only_visible_tiles() {
        let layout = BorderLayout::new(&borders(), MapSize::new(1000, 700).unwrap()).unwrap();
        let mut out = Vec::new();
        layout.tiles().ranges([0.0, 20.0, 0.0, 20.0], 2.0, &mut out);
        let seen: u32 = out.iter().map(|r| r.end - r.start).sum();
        // The far segment is a long one, so its tile is only excluded by the tile test.
        assert!(seen >= 2, "near segments are drawn");
        layout
            .tiles()
            .ranges([0.0, 1000.0, 0.0, 1000.0], 2.0, &mut out);
        assert_eq!(out.iter().map(|r| r.end - r.start).sum::<u32>(), 3);
        layout
            .tiles()
            .ranges([5000.0, 5100.0, 5000.0, 5100.0], 2.0, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn style_changes_widen_the_dirty_span() {
        let mut layout = BorderLayout::new(&borders(), MapSize::new(1000, 700).unwrap()).unwrap();
        assert_eq!(layout.take_dirty(), Some((0, 1)));
        assert!(layout.set_style(1, STYLE_COUNTRY));
        assert!(!layout.set_style(1, STYLE_COUNTRY));
        assert_eq!(layout.take_dirty(), Some((1, 1)));
        assert_eq!(layout.take_dirty(), None);
    }
}
