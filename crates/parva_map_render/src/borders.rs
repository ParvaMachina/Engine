//! Border geometry on the CPU side: the baked polylines cut into line segments, grouped by map
//! tile for view culling, plus the per-polyline style words.
//!
//! The baked polylines (`parva_map::Borders`) are used as they are: no geometry is rebuilt when
//! a province changes hands. Only the style word of a polyline (province border or country
//! border) changes, and the polylines of one province are found through a province -> polyline
//! index built once.
//!
//! # Levels of detail
//!
//! The baked polylines follow the pixel lattice, so most of their segments are one map pixel
//! long; zoomed out, a quarter of a million of them are sub-pixel quads that cost far more than
//! they show. The layout therefore also keeps simplified copies of every polyline
//! ([`simplify`], Douglas-Peucker with edge midpoints as extra candidate vertices), one *level* per tolerance in [`LOD_TOLERANCES`] (map pixels).
//! A level's tolerance bounds how far its line is from the baked one, so a level is only used
//! while that distance on the screen stays within [`LOD_MAX_ERROR_PX`] ([`choose_level`]).
//!
//! Every polyline keeps its end points at every level. Two polylines that meet at a junction
//! share that point, so simplified borders still meet and no crack opens between them. The
//! simplified polylines keep their polyline index, so the style words (province or country
//! border) apply to every level unchanged.

use std::ops::Range;

use bytemuck::{Pod, Zeroable};
use parva_map::{Borders, MapSize};

use crate::MapRenderError;

/// Edge of a culling tile in map pixels.
///
/// The view draws whole tile rows, so a coarse tile draws many segments the vertex shader then
/// throws away: with 256 the scenario of `sandbox --bench` drew 1.5 (at 2x the fit) to 5 (at 10x)
/// times the segments that can show; with 64 it is 1.15 to 1.7 times, at most a few dozen draws
/// a frame.
pub const TILE: i32 = 64;

/// Style word: the border between two provinces of the same owner (or no owner).
pub const STYLE_PROVINCE: u32 = 0;
/// Style word: the border between land provinces of different owners.
pub const STYLE_COUNTRY: u32 = 1;

/// Tolerances, in map pixels, of the simplified levels: ascending, a factor of about the square
/// root of two apart. Level `0` of a layout is the baked geometry (tolerance zero); a level whose
/// simplification is not smaller than the level before it is left out (a tolerance below a third
/// of a pixel only adds the midpoints).
pub const LOD_TOLERANCES: [f32; 13] = [
    0.25, 0.36, 0.5, 0.71, 1.0, 1.41, 2.0, 2.83, 4.0, 5.66, 8.0, 11.31, 16.0,
];

/// The most a simplified border may be off the baked one, in physical screen pixels, at the zoom
/// it is drawn at.
pub const LOD_MAX_ERROR_PX: f64 = 0.5;

/// Hysteresis: a coarser level is taken only when it stays within this share of
/// [`LOD_MAX_ERROR_PX`], so a zoom hovering at a threshold does not flip between two levels.
const LOD_COARSEN_SHARE: f64 = 0.9;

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

/// One level of detail: where its segments start in the layout's segment list, and how to cull
/// them.
#[derive(Clone, Debug)]
pub struct LodLevel {
    tolerance: f32,
    base: u32,
    count: u32,
    tiles: SegmentTiles,
}

impl LodLevel {
    /// How far, in map pixels, this level may be from the baked polylines (`0`: it is them).
    pub fn tolerance(&self) -> f32 {
        self.tolerance
    }

    /// Index of the level's first segment in [`BorderLayout::segments`]; the ranges
    /// [`SegmentTiles::ranges`] returns are relative to it.
    pub fn base(&self) -> u32 {
        self.base
    }

    /// Number of segments in the level.
    pub fn segment_count(&self) -> usize {
        self.count as usize
    }

    /// The tile index of the level.
    pub fn tiles(&self) -> &SegmentTiles {
        &self.tiles
    }
}

/// Border geometry and style state of one map.
#[derive(Clone, Debug)]
pub struct BorderLayout {
    /// The segments of every level, one level after the other.
    segments: Vec<GpuSegment>,
    levels: Vec<LodLevel>,
    /// The tolerance of every level, in level order (what [`choose_level`] reads each frame).
    tolerances: Vec<f32>,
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

        let mut segments = Vec::new();
        let mut levels: Vec<LodLevel> = Vec::new();
        for tolerance in std::iter::once(0.0).chain(LOD_TOLERANCES) {
            let raw = raw_segments(borders, f64::from(tolerance));
            if tolerance > 0.0
                && levels
                    .last()
                    .is_some_and(|last| raw.len() >= last.count as usize)
            {
                // Not smaller than the level before (a tolerance too small for the midpoints to
                // pay off, or one that removed nothing more): it would only cost memory.
                continue;
            }
            let (level_segments, tiles) = tile_segments(raw);
            levels.push(LodLevel {
                tolerance,
                base: u32::try_from(segments.len()).unwrap_or(u32::MAX),
                count: u32::try_from(level_segments.len()).unwrap_or(u32::MAX),
                tiles,
            });
            segments.extend(level_segments);
        }
        let tolerances = levels.iter().map(LodLevel::tolerance).collect();
        Ok(Self {
            segments,
            levels,
            tolerances,
            styles: vec![STYLE_PROVINCE; pairs.len()],
            dirty: (!pairs.is_empty()).then_some((0, pairs.len() - 1)),
            pairs,
            offsets,
            items,
        })
    }

    /// The segments of every level, level `0` first, each grouped by tile (the instance order of
    /// the draw).
    pub fn segments(&self) -> &[GpuSegment] {
        &self.segments
    }

    /// The levels of detail, finest (the baked geometry) first.
    pub fn levels(&self) -> &[LodLevel] {
        &self.levels
    }

    /// The tile index of the baked geometry.
    pub fn tiles(&self) -> &SegmentTiles {
        &self.levels[0].tiles
    }

    /// The level to draw at `scale` (physical pixels per map pixel), given the one drawn before.
    pub fn choose_level(&self, scale: f64, current: usize) -> usize {
        choose_level(&self.tolerances, scale, current, LOD_MAX_ERROR_PX)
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

/// Longest piece, in map pixels, a segment of a simplified line is cut into. A tile holds the
/// segments whose midpoint is in it, and the view culling has to look as far around the view as
/// the longest segment reaches, so one long straight stretch would make every frame draw a ring
/// of extra tiles. Cutting a long segment into collinear pieces keeps that margin small and
/// draws the same line.
const MAX_PIECE: f32 = 64.0;

/// A segment of the lattice (or a collinear piece of one), before it is tiled.
struct Raw {
    p0: [f32; 2],
    p1: [f32; 2],
    poly: u32,
}

/// The segments of every polyline simplified to `tolerance` map pixels (`0`: as baked).
fn raw_segments(borders: &Borders, tolerance: f64) -> Vec<Raw> {
    let mut all = Vec::with_capacity(borders.segment_count());
    for index in 0..borders.polylines().len() {
        let Some(line) = borders.points_of(index) else {
            continue;
        };
        let line: Vec<[f32; 2]> = if tolerance > 0.0 {
            simplify(line, tolerance)
        } else {
            line.iter().map(|p| p.map(|v| v as f32)).collect()
        };
        for pair in line.windows(2) {
            let (p0, p1) = (pair[0], pair[1]);
            let longest = (p1[0] - p0[0]).abs().max((p1[1] - p0[1]).abs());
            let pieces = (longest / MAX_PIECE).ceil().max(1.0) as u32;
            let at = |i: u32| {
                if i == 0 {
                    p0
                } else if i == pieces {
                    p1
                } else {
                    let t = i as f32 / pieces as f32;
                    [p0[0] + (p1[0] - p0[0]) * t, p0[1] + (p1[1] - p0[1]) * t]
                }
            };
            for i in 0..pieces {
                all.push(Raw {
                    p0: at(i),
                    p1: at(i + 1),
                    poly: index as u32,
                });
            }
        }
    }
    all
}

fn tile_segments(all: Vec<Raw>) -> (Vec<GpuSegment>, SegmentTiles) {
    if all.is_empty() {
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
    let (min_x, max_x) = all.iter().fold((f32::MAX, f32::MIN), |(lo, hi), s| {
        (lo.min(s.p0[0]).min(s.p1[0]), hi.max(s.p0[0]).max(s.p1[0]))
    });
    let (min_x, max_x) = (min_x.floor() as i32, max_x.ceil() as i32);
    let max_y = all
        .iter()
        .map(|s| s.p0[1].max(s.p1[1]))
        .fold(0.0_f32, f32::max)
        .ceil() as i32;
    let max_len = all
        .iter()
        .map(|s| (s.p1[0] - s.p0[0]).abs().max((s.p1[1] - s.p0[1]).abs()))
        .fold(0.0_f32, f32::max)
        .ceil() as i32;
    let col0 = min_x.div_euclid(TILE);
    let cols = max_x.div_euclid(TILE) - col0 + 1;
    let rows = max_y.div_euclid(TILE) + 1;

    let tile_of = |s: &Raw| {
        let mx = ((s.p0[0] + s.p1[0]) / 2.0).floor() as i32;
        let my = ((s.p0[1] + s.p1[1]) / 2.0).floor() as i32;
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
            p0: s.p0,
            p1: s.p1,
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

/// Squared distance from `p` to the segment `a`-`b` (to the point `a` when they coincide).
fn distance_squared(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f64 {
    let (px, py) = (f64::from(p[0]), f64::from(p[1]));
    let (ax, ay) = (f64::from(a[0]), f64::from(a[1]));
    let (dx, dy) = (f64::from(b[0]) - ax, f64::from(b[1]) - ay);
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared > 0.0 {
        (((px - ax) * dx + (py - ay) * dy) / length_squared).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (cx, cy) = (ax + t * dx - px, ay + t * dy - py);
    cx * cx + cy * cy
}

/// Simplifies `line` (a polyline on the pixel lattice) so that every one of its points, and the
/// middle of every one of its edges, stays within `tolerance` of the result: Douglas-Peucker
/// with one change.
///
/// A lattice line is a staircase, and the corners of a staircase are as far as `0.71` pixels from
/// the straight line it stands for, so keeping *corners* only would let nothing coarser than that
/// collapse. The result may therefore also use the midpoints of the edges as vertices: the
/// midpoints of a staircase's steps lie on the straight line, and the corners are only `0.35`
/// from it. The candidate vertices are all points and all edge midpoints, in order; where the
/// farthest candidate is a corner the piece is split at a midpoint next to it, and only a corner
/// the neighbouring midpoints cannot fit within the tolerance becomes a vertex itself.
///
/// The first and the last point always stay, which is what keeps polylines that meet at a
/// junction meeting. The result has at least two points; with a `tolerance` that is not a
/// positive number it is the line as it was.
pub fn simplify(line: &[[i32; 2]], tolerance: f64) -> Vec<[f32; 2]> {
    let points: Vec<[f32; 2]> = line.iter().map(|p| p.map(|v| v as f32)).collect();
    let n = points.len();
    if n <= 2 || tolerance.is_nan() || tolerance <= 0.0 {
        return points;
    }
    // `c[2k]` is the point `k`, `c[2k + 1]` the middle of the edge from point `k` to `k + 1`.
    let mut c = Vec::with_capacity(2 * n - 1);
    for (k, point) in points.iter().enumerate() {
        c.push(*point);
        if let Some(next) = points.get(k + 1) {
            c.push([(point[0] + next[0]) / 2.0, (point[1] + next[1]) / 2.0]);
        }
    }
    let last = c.len() - 1;
    let limit = tolerance * tolerance;
    let mut keep = vec![false; c.len()];
    keep[0] = true;
    keep[last] = true;
    // An explicit stack: a coastline can have thousands of points and recursion would be as deep.
    let mut stack = vec![(0usize, last)];
    while let Some((lo, hi)) = stack.pop() {
        if hi <= lo + 1 {
            continue;
        }
        let (a, b) = (c[lo], c[hi]);
        let mut farthest = (0.0, lo + 1);
        for (offset, &candidate) in c[lo + 1..hi].iter().enumerate() {
            let d = distance_squared(candidate, a, b);
            if d > farthest.0 {
                farthest = (d, lo + 1 + offset);
            }
        }
        if farthest.0 <= limit {
            continue;
        }
        let f = farthest.1;
        // A middle is split at; a corner is split next to, at a middle strictly inside the piece.
        let split = if f % 2 == 1 {
            f
        } else {
            let before = (f > lo + 1).then_some(f - 1);
            let after = (f + 1 < hi).then_some(f + 1);
            match (before, after) {
                (Some(x), Some(y)) => {
                    if distance_squared(c[f], c[x], c[x]) <= distance_squared(c[f], c[y], c[y]) {
                        x
                    } else {
                        y
                    }
                }
                (Some(x), None) | (None, Some(x)) => x,
                (None, None) => f,
            }
        };
        keep[split] = true;
        stack.push((lo, split));
        stack.push((split, hi));
    }
    c.into_iter()
        .zip(keep)
        .filter(|(_, keep)| *keep)
        .map(|(point, _)| point)
        .collect()
}

/// The level of detail to draw at `scale` (physical pixels per map pixel). `tolerances` are the
/// levels' tolerances in map pixels, ascending, the first being `0`; `current` is the level drawn
/// last. A level is usable while `tolerance * scale` (its largest error on the screen, in pixels)
/// is within `max_error_px`; the coarsest usable level is chosen, but a level coarser than
/// `current` is only taken when it stays within a share of the budget, so a zoom that rests on a
/// threshold keeps one level instead of flipping between two.
pub fn choose_level(tolerances: &[f32], scale: f64, current: usize, max_error_px: f64) -> usize {
    if tolerances.is_empty() {
        return 0;
    }
    let error = |level: usize| f64::from(tolerances[level]) * scale;
    let usable = |budget: f64| {
        tolerances
            .iter()
            .rposition(|&t| f64::from(t) * scale <= budget)
            .unwrap_or(0)
    };
    // A NaN or non-positive scale has no meaningful budget: draw the baked geometry.
    if scale.is_nan() || scale <= 0.0 || scale.is_infinite() {
        return 0;
    }
    let current = current.min(tolerances.len() - 1);
    if error(current) > max_error_px {
        return usable(max_error_px);
    }
    usable(max_error_px * LOD_COARSEN_SHARE).max(current)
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
        // The baked geometry is level 0; the simplified levels come after it.
        assert_eq!(layout.levels()[0].segment_count(), 3);
        assert!(layout.segments().len() >= 3);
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

    fn staircase(steps: i32) -> Vec<[i32; 2]> {
        // A diagonal line drawn on the pixel lattice: right, down, right, down, ...
        let mut line = vec![[0, 0]];
        for i in 0..steps {
            line.push([i + 1, i]);
            line.push([i + 1, i + 1]);
        }
        line
    }

    fn to_f32(line: &[[i32; 2]]) -> Vec<[f32; 2]> {
        line.iter().map(|p| p.map(|v| v as f32)).collect()
    }

    fn farthest_from(simple: &[[f32; 2]], point: [f32; 2]) -> f64 {
        simple
            .windows(2)
            .map(|pair| distance_squared(point, pair[0], pair[1]))
            .fold(f64::MAX, f64::min)
            .sqrt()
    }

    #[test]
    fn simplifying_keeps_the_end_points_and_stays_within_the_tolerance() {
        let line = staircase(200);
        let originals = to_f32(&line);
        for tolerance in [0.25, 0.36, 0.5, 1.0, 2.0, 8.0] {
            let simple = simplify(&line, tolerance);
            assert_eq!(simple.first(), originals.first());
            assert_eq!(simple.last(), originals.last());
            assert!(simple.len() >= 2 && simple.len() < 2 * line.len());
            // Every original point, and every edge midpoint, is within the tolerance of the
            // simplified line.
            for (i, &point) in originals.iter().enumerate() {
                let away = farthest_from(&simple, point);
                assert!(
                    away <= tolerance + 1.0e-6,
                    "tolerance {tolerance}: {point:?} is {away} away"
                );
                if let Some(next) = originals.get(i + 1) {
                    let mid = [(point[0] + next[0]) / 2.0, (point[1] + next[1]) / 2.0];
                    let away = farthest_from(&simple, mid);
                    assert!(
                        away <= tolerance + 1.0e-6,
                        "tolerance {tolerance}: mid {mid:?} is {away} away"
                    );
                }
            }
        }
        // A tolerance that is no positive number leaves the line as it is.
        assert_eq!(simplify(&line, 0.0), originals);
    }

    #[test]
    fn a_lattice_staircase_collapses_from_a_third_of_a_pixel_not_before() {
        let line = staircase(200);
        // The corners of the steps are 0.35 from the straight line through their midpoints
        // (0.71 from the line through the end points, which is all that corners alone allow).
        let coarse = simplify(&line, 0.36);
        assert!(coarse.len() <= 6, "{} points", coarse.len());
        let fine = simplify(&line, 0.25);
        assert!(fine.len() > 100, "{} points", fine.len());
    }

    #[test]
    fn simplifying_handles_short_and_closed_lines() {
        assert_eq!(
            simplify(&[[0, 0], [5, 5]], 3.0),
            vec![[0.0, 0.0], [5.0, 5.0]]
        );
        assert_eq!(simplify(&[], 3.0), Vec::<[f32; 2]>::new());
        // A two-point line is never reduced below its two points, even with a huge tolerance.
        assert_eq!(simplify(&[[0, 0], [5, 5]], 1.0e6).len(), 2);
        // A closed loop keeps its end point and stays within the tolerance.
        let square = [[0, 0], [10, 0], [10, 10], [0, 10], [0, 0]];
        let simple = simplify(&square, 1.0);
        assert_eq!(simple.first(), Some(&[0.0, 0.0]));
        assert_eq!(simple.last(), Some(&[0.0, 0.0]));
        for point in to_f32(&square) {
            assert!(farthest_from(&simple, point) <= 1.0 + 1.0e-6, "{point:?}");
        }
        // A tolerance that is NaN or negative changes nothing.
        assert_eq!(simplify(&square, f64::NAN), to_f32(&square));
        assert_eq!(simplify(&square, -1.0), to_f32(&square));
    }

    #[test]
    fn polylines_that_meet_still_meet_at_every_level() {
        // Two polylines sharing the junction (6, 6); both are simplified from there.
        let polylines = vec![
            BorderPolyline {
                a: ProvinceId(1),
                b: ProvinceId(2),
                start: 0,
                len: 5,
            },
            BorderPolyline {
                a: ProvinceId(1),
                b: ProvinceId(3),
                start: 5,
                len: 5,
            },
        ];
        let points = vec![
            [0, 0],
            [1, 0],
            [1, 1],
            [2, 1],
            [6, 6],
            [6, 6],
            [7, 6],
            [7, 7],
            [8, 7],
            [12, 12],
        ];
        let borders = Borders::new(polylines, points).unwrap();
        let layout = BorderLayout::new(&borders, MapSize::new(100, 100).unwrap()).unwrap();
        assert!(layout.levels().len() >= 2, "the staircases simplify");
        for level in layout.levels() {
            let segments = &layout.segments()[level.base() as usize..][..level.segment_count()];
            let ends = |poly: u32| {
                let own: Vec<&GpuSegment> = segments.iter().filter(|s| s.poly == poly).collect();
                (
                    own.iter().map(|s| s.p0).collect::<Vec<_>>(),
                    own.iter().map(|s| s.p1).collect::<Vec<_>>(),
                )
            };
            let (_, first_ends) = ends(0);
            let (second_starts, _) = ends(1);
            assert!(
                first_ends.contains(&[6.0, 6.0]),
                "level {}",
                level.tolerance()
            );
            assert!(
                second_starts.contains(&[6.0, 6.0]),
                "level {}",
                level.tolerance()
            );
        }
    }

    #[test]
    fn a_level_that_removes_nothing_is_left_out_and_levels_shrink() {
        let layout = BorderLayout::new(&borders(), MapSize::new(1000, 700).unwrap()).unwrap();
        // The three baked segments are all corners or long: no tolerance below 2.4 removes any.
        let counts: Vec<usize> = layout
            .levels()
            .iter()
            .map(LodLevel::segment_count)
            .collect();
        assert!(
            counts.windows(2).all(|pair| pair[0] > pair[1]),
            "{counts:?}"
        );
        assert_eq!(layout.levels()[0].tolerance(), 0.0);
        assert_eq!(layout.levels()[0].base(), 0);
        let total: usize = counts.iter().sum();
        assert_eq!(layout.segments().len(), total);
    }

    const TOLERANCES: [f32; 5] = [0.0, 0.25, 0.5, 1.0, 2.0];

    #[test]
    fn the_level_follows_the_zoom_within_the_error_budget() {
        let at = |scale: f64| choose_level(&TOLERANCES, scale, 0, 0.5);
        // A fresh choice takes a coarser level only with 10% of the budget to spare, so the
        // usable error is 0.45 px here.
        // Zoomed in far enough that even the finest simplification shows: the baked geometry.
        assert_eq!(at(4.0), 0);
        assert_eq!(
            at(2.0),
            0,
            "0.25 px map error is 0.5 px at this zoom: over 0.45"
        );
        assert_eq!(at(1.7), 1);
        assert_eq!(at(0.5), 2);
        assert_eq!(at(0.25), 3);
        assert_eq!(at(0.01), 4);
        // Error in screen pixels never exceeds the budget.
        for scale in [0.1, 0.3, 0.628, 1.0, 1.26, 1.9, 2.5, 7.5] {
            let level = at(scale);
            assert!(f64::from(TOLERANCES[level]) * scale <= 0.5, "scale {scale}");
        }
        // Degenerate scales fall back to the baked geometry.
        assert_eq!(at(0.0), 0);
        assert_eq!(at(f64::NAN), 0);
        assert_eq!(choose_level(&[], 1.0, 3, 0.5), 0);
    }

    #[test]
    fn the_layout_chooses_the_level_its_tolerances_give() {
        // The layout keeps its tolerances instead of collecting them every frame; the choice
        // must be the one the levels' tolerances give, along a zoom in and out with hysteresis.
        let line: Vec<[i32; 2]> = (0..400).map(|i| [i / 2 + i % 2, i / 2]).collect();
        let len = u32::try_from(line.len()).unwrap();
        let polylines = vec![BorderPolyline {
            a: ProvinceId(1),
            b: ProvinceId(2),
            start: 0,
            len,
        }];
        let borders = Borders::new(polylines, line).unwrap();
        let layout = BorderLayout::new(&borders, MapSize::new(1000, 700).unwrap()).unwrap();
        let from_levels: Vec<f32> = layout.levels().iter().map(LodLevel::tolerance).collect();
        assert!(from_levels.len() > 3, "{from_levels:?}");
        assert_eq!(layout.tolerances, from_levels);
        let (mut a, mut b) = (0, 0);
        let zooms = (0..200)
            .chain((0..200).rev())
            .map(|i| 0.01 * 1.03_f64.powi(i));
        for scale in zooms.chain([0.0, -1.0, f64::NAN, f64::INFINITY]) {
            a = layout.choose_level(scale, a);
            b = choose_level(&from_levels, scale, b, LOD_MAX_ERROR_PX);
            assert_eq!(a, b, "scale {scale}");
        }
    }

    #[test]
    fn the_level_does_not_flip_at_a_threshold() {
        // Level 2 (0.5) is usable up to a scale of exactly 1.0.
        // Coming from a coarser level, the zoom goes in past the threshold: refine at once.
        assert_eq!(choose_level(&TOLERANCES, 1.05, 3, 0.5), 1);
        // Coming from a finer level, the coarser one is only taken with 10% to spare ...
        assert_eq!(choose_level(&TOLERANCES, 0.98, 1, 0.5), 1);
        assert_eq!(choose_level(&TOLERANCES, 0.89, 1, 0.5), 2);
        // ... and once taken it is kept until it no longer fits.
        assert_eq!(choose_level(&TOLERANCES, 0.98, 2, 0.5), 2);
        assert_eq!(choose_level(&TOLERANCES, 1.0, 2, 0.5), 2);
        assert_eq!(choose_level(&TOLERANCES, 1.01, 2, 0.5), 1);
        // A zoom that wobbles around the threshold settles on one level.
        let mut level = 1;
        let mut flips = 0;
        for scale in [0.95, 0.99, 0.97, 1.0, 0.96, 0.99, 0.98] {
            let next = choose_level(&TOLERANCES, scale, level, 0.5);
            flips += usize::from(next != level);
            level = next;
        }
        assert_eq!(flips, 0, "stayed at level {level}");
    }

    #[test]
    fn a_long_segment_is_cut_into_collinear_pieces_so_culling_stays_tight() {
        let polylines = vec![BorderPolyline {
            a: ProvinceId(1),
            b: ProvinceId(2),
            start: 0,
            len: 2,
        }];
        let borders = Borders::new(polylines, vec![[10, 20], [310, 20]]).unwrap();
        let layout = BorderLayout::new(&borders, MapSize::new(1000, 700).unwrap()).unwrap();
        let level = &layout.levels()[0];
        // 300 map pixels in pieces of at most 64: five of them, end to end on the same line.
        assert_eq!(level.segment_count(), 5);
        let pieces = &layout.segments()[..5];
        assert_eq!(pieces[0].p0, [10.0, 20.0]);
        assert_eq!(pieces[4].p1, [310.0, 20.0]);
        for pair in pieces.windows(2) {
            assert_eq!(pair[0].p1, pair[1].p0, "pieces meet");
        }
        assert!(pieces.iter().all(|p| p.p0[1] == 20.0 && p.p1[1] == 20.0));
        // The culling margin follows the pieces, not the whole segment.
        let mut out = Vec::new();
        level.tiles().ranges([0.0, 5.0, 0.0, 5.0], 0.0, &mut out);
        let near: u32 = out.iter().map(|r| r.end - r.start).sum();
        // The 60-pixel pieces lie in five tiles of 64 one after the other; only the first is in
        // the margin (a single 300-pixel segment would have pulled in the three nearest tiles).
        assert_eq!(TILE, 64);
        assert_eq!(near, 1);
    }
}
