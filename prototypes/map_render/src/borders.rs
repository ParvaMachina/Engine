//! Border baking: turn the province-id raster into one polyline per province pair
//! run, in map space (raster pixels).
//!
//! Every boundary between two different ids is a unit edge on the pixel-corner
//! lattice. Unit edges are chained into polylines that break wherever the
//! boundary stops being a simple path: at a junction of three or more provinces,
//! at a degree-4 corner, or at a dead end (the map's top and bottom edge).
//! Closed boundaries (an enclave) become one closed polyline. The raster wraps
//! horizontally, so the lattice is a cylinder; a polyline that crosses the seam
//! keeps continuous *unwrapped* x coordinates, which may leave `0..width`.

/// One border run between two provinces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Polyline {
    /// Smaller province id of the pair.
    pub a: u16,
    /// Larger province id of the pair.
    pub b: u16,
    /// Index of the first point in [`BorderSet::points`].
    pub start: u32,
    /// Number of points (at least 2).
    pub len: u32,
}

/// All baked borders of a map at one level of detail.
#[derive(Clone, Debug, Default)]
pub struct BorderSet {
    /// Polylines; the same index means the same border at every level of detail.
    pub polylines: Vec<Polyline>,
    /// Points of every polyline, unwrapped map-space pixel-corner coordinates.
    pub points: Vec<[i32; 2]>,
    /// Number of unit edges found in the raster (before chaining).
    pub unit_edges: usize,
}

struct Edge {
    a: u32,
    b: u32,
    key: u32,
    dx: i8,
    dy: i8,
}

fn pair_key(p: u16, q: u16) -> u32 {
    (u32::from(p.min(q)) << 16) | u32::from(p.max(q))
}

impl BorderSet {
    /// Extract every province-pair border polyline from an id raster.
    ///
    /// `ids` is row-major, `width >= 3`; the raster wraps horizontally only.
    pub fn extract(ids: &[u16], width: u32, height: u32) -> Self {
        let (w, h) = (width as usize, height as usize);
        assert!(w >= 3 && h >= 1 && ids.len() == w * h);
        let node = |x: usize, y: usize| (y * w + x % w) as u32;

        let mut edges: Vec<Edge> = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let id = ids[y * w + x];
                let right = ids[y * w + (x + 1) % w];
                if id != right {
                    edges.push(Edge {
                        a: node(x + 1, y),
                        b: node(x + 1, y + 1),
                        key: pair_key(id, right),
                        dx: 0,
                        dy: 1,
                    });
                }
                if y + 1 < h {
                    let below = ids[(y + 1) * w + x];
                    if id != below {
                        edges.push(Edge {
                            a: node(x, y + 1),
                            b: node(x + 1, y + 1),
                            key: pair_key(id, below),
                            dx: 1,
                            dy: 0,
                        });
                    }
                }
            }
        }

        let mut incidence: Vec<(u32, u32)> = Vec::with_capacity(edges.len() * 2);
        for (i, e) in edges.iter().enumerate() {
            incidence.push((e.a, i as u32));
            incidence.push((e.b, i as u32));
        }
        incidence.sort_unstable();

        let at_node = |n: u32| {
            let lo = incidence.partition_point(|&(m, _)| m < n);
            let hi = incidence.partition_point(|&(m, _)| m <= n);
            &incidence[lo..hi]
        };
        // A node continues a polyline only when exactly two unit edges of the
        // same province pair meet there.
        let is_through = |n: u32| {
            let inc = at_node(n);
            inc.len() == 2 && edges[inc[0].1 as usize].key == edges[inc[1].1 as usize].key
        };

        let mut set = BorderSet {
            unit_edges: edges.len(),
            ..Self::default()
        };
        let mut visited = vec![false; edges.len()];

        let mut walk = |start: u32, first: usize, visited: &mut Vec<bool>| {
            let key = edges[first].key;
            let begin = set.points.len() as u32;
            let (mut x, mut y) = ((start as usize % w) as i32, (start as usize / w) as i32);
            set.points.push([x, y]);
            let (mut cur, mut e) = (start, first);
            loop {
                visited[e] = true;
                let ed = &edges[e];
                let (next, sign) = if ed.a == cur { (ed.b, 1) } else { (ed.a, -1) };
                x += sign * i32::from(ed.dx);
                y += sign * i32::from(ed.dy);
                set.points.push([x, y]);
                cur = next;
                if cur == start || !is_through(cur) {
                    break;
                }
                let inc = at_node(cur);
                let next_edge = if inc[0].1 as usize == e {
                    inc[1].1
                } else {
                    inc[0].1
                } as usize;
                if visited[next_edge] {
                    break;
                }
                e = next_edge;
            }
            set.polylines.push(Polyline {
                a: (key >> 16) as u16,
                b: (key & 0xffff) as u16,
                start: begin,
                len: set.points.len() as u32 - begin,
            });
        };

        // Open chains first: they start at a node where the boundary is not a simple path.
        for i in 0..edges.len() {
            if visited[i] {
                continue;
            }
            if !is_through(edges[i].a) {
                walk(edges[i].a, i, &mut visited);
            } else if !is_through(edges[i].b) {
                walk(edges[i].b, i, &mut visited);
            }
        }
        // What is left only consists of closed loops.
        for i in 0..edges.len() {
            if !visited[i] {
                walk(edges[i].a, i, &mut visited);
            }
        }
        set
    }

    /// Points of polyline `index`.
    pub fn points_of(&self, index: usize) -> &[[i32; 2]] {
        let p = &self.polylines[index];
        &self.points[p.start as usize..(p.start + p.len) as usize]
    }

    /// `(min, max)` unwrapped x over all points (beyond `0..=width` when polylines cross the seam).
    pub fn x_extent(&self) -> (i32, i32) {
        self.points
            .iter()
            .fold((i32::MAX, i32::MIN), |(lo, hi), p| {
                (lo.min(p[0]), hi.max(p[0]))
            })
    }

    /// Total number of line segments over all polylines.
    pub fn segment_count(&self) -> usize {
        self.polylines.iter().map(|p| p.len as usize - 1).sum()
    }

    /// A simplified copy (Douglas-Peucker, `epsilon` in map pixels).
    ///
    /// Polyline indices and province pairs are preserved, so per-polyline state
    /// (border style) is shared between levels of detail.
    pub fn simplified(&self, epsilon: f64) -> Self {
        let mut out = BorderSet {
            unit_edges: self.unit_edges,
            ..Self::default()
        };
        let mut keep: Vec<bool> = Vec::new();
        let mut stack: Vec<(usize, usize)> = Vec::new();
        for (i, p) in self.polylines.iter().enumerate() {
            let pts = self.points_of(i);
            keep.clear();
            keep.resize(pts.len(), false);
            let last = pts.len() - 1;
            keep[0] = true;
            keep[last] = true;
            stack.clear();
            if pts[0] == pts[last] {
                // Closed loop: split at the point farthest from the start so it
                // cannot collapse to a single point.
                let far = (1..last)
                    .max_by_key(|&k| dist2(pts[k], pts[0]))
                    .unwrap_or(last);
                keep[far] = true;
                stack.push((0, far));
                stack.push((far, last));
            } else {
                stack.push((0, last));
            }
            while let Some((lo, hi)) = stack.pop() {
                if hi <= lo + 1 {
                    continue;
                }
                let (mut worst, mut worst_d) = (lo, -1.0f64);
                for k in lo + 1..hi {
                    let d = point_segment_dist(pts[k], pts[lo], pts[hi]);
                    if d > worst_d {
                        (worst, worst_d) = (k, d);
                    }
                }
                if worst_d > epsilon {
                    keep[worst] = true;
                    stack.push((lo, worst));
                    stack.push((worst, hi));
                }
            }
            let start = out.points.len() as u32;
            out.points
                .extend(pts.iter().zip(&keep).filter(|(_, k)| **k).map(|(p, _)| *p));
            out.polylines.push(Polyline {
                a: p.a,
                b: p.b,
                start,
                len: out.points.len() as u32 - start,
            });
        }
        out
    }

    /// Province -> incident polylines lookup.
    pub fn adjacency(&self, province_count: u32) -> Adjacency {
        let n = province_count as usize + 1;
        let mut offsets = vec![0u32; n + 1];
        for p in &self.polylines {
            offsets[usize::from(p.a) + 1] += 1;
            offsets[usize::from(p.b) + 1] += 1;
        }
        for i in 0..n {
            offsets[i + 1] += offsets[i];
        }
        let mut cursor = offsets.clone();
        let mut items = vec![0u32; offsets[n] as usize];
        for (i, p) in self.polylines.iter().enumerate() {
            for province in [p.a, p.b] {
                let slot = &mut cursor[usize::from(province)];
                items[*slot as usize] = i as u32;
                *slot += 1;
            }
        }
        Adjacency { offsets, items }
    }

    /// Style of a polyline: 1 = country border (owners differ), 0 = province border.
    pub fn style_of(&self, polyline: usize, owner: &[u16]) -> u32 {
        let p = &self.polylines[polyline];
        u32::from(owner[usize::from(p.a)] != owner[usize::from(p.b)])
    }

    /// Initial style of every polyline.
    pub fn styles(&self, owner: &[u16]) -> Vec<u32> {
        (0..self.polylines.len())
            .map(|i| self.style_of(i, owner))
            .collect()
    }

    /// A province adjacent to `province`, picked by the random word `r`.
    pub fn random_neighbor(&self, adjacency: &Adjacency, province: u16, r: u64) -> Option<u16> {
        let list = adjacency.polylines_of(province);
        if list.is_empty() {
            return None;
        }
        let poly = &self.polylines[list[(r % list.len() as u64) as usize] as usize];
        Some(if poly.a == province { poly.b } else { poly.a })
    }
}

/// One line segment of a [`BorderSet`] with the polyline it belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TiledSegment {
    /// Start point.
    pub p0: [i32; 2],
    /// End point.
    pub p1: [i32; 2],
    /// Index of the polyline.
    pub poly: u32,
}

/// Segments grouped by map tile, so a view can draw only the instance ranges it needs.
///
/// A segment lives in the tile that holds its midpoint. Tiles are row-major, so
/// the tiles of one tile row inside a column interval are one contiguous range.
#[derive(Clone, Debug)]
pub struct SegmentTiles {
    /// Tile edge in map pixels.
    pub tile: i32,
    /// Tile column of the leftmost tile (negative when polylines cross the seam).
    pub col0: i32,
    /// Number of tile columns.
    pub cols: i32,
    /// Number of tile rows.
    pub rows: i32,
    /// First segment of each tile, plus the total at the end (`cols * rows + 1` entries).
    pub starts: Vec<u32>,
    /// Longest segment extent (max of |dx|, |dy|) in map pixels.
    pub max_len: i32,
}

impl SegmentTiles {
    /// Instance ranges that cover every segment whose bounding box meets the rectangle
    /// `[x_lo, x_hi] x [y_lo, y_hi]` grown by `margin` map pixels (all in segment space).
    /// Ranges are ascending and adjacent ones are merged.
    pub fn ranges(&self, rect: [f64; 4], margin: f64, out: &mut Vec<std::ops::Range<u32>>) {
        out.clear();
        let grow = margin + f64::from(self.max_len) / 2.0 + 1.0; // +1: midpoints are rounded down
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

impl BorderSet {
    /// All segments grouped by tile (stable inside a tile, so the original order is kept
    /// within it), plus the tile index.
    pub fn tiled_segments(&self, tile: i32) -> (Vec<TiledSegment>, SegmentTiles) {
        if self.polylines.is_empty() {
            let tiles = SegmentTiles {
                tile,
                col0: 0,
                cols: 1,
                rows: 1,
                starts: vec![0, 0],
                max_len: 0,
            };
            return (Vec::new(), tiles);
        }
        let (min_x, max_x) = self.x_extent();
        let max_y = self.points.iter().map(|p| p[1]).max().unwrap_or(0);
        let col0 = min_x.div_euclid(tile);
        let cols = max_x.div_euclid(tile) - col0 + 1;
        let rows = max_y.div_euclid(tile) + 1;

        let mut all = Vec::with_capacity(self.segment_count());
        let mut max_len = 0;
        for i in 0..self.polylines.len() {
            for pair in self.points_of(i).windows(2) {
                max_len = max_len
                    .max((pair[1][0] - pair[0][0]).abs())
                    .max((pair[1][1] - pair[0][1]).abs());
                all.push(TiledSegment {
                    p0: pair[0],
                    p1: pair[1],
                    poly: i as u32,
                });
            }
        }
        let tile_of = |s: &TiledSegment| {
            let mx = (s.p0[0] + s.p1[0]).div_euclid(2);
            let my = (s.p0[1] + s.p1[1]).div_euclid(2);
            (my.div_euclid(tile) * cols + (mx.div_euclid(tile) - col0)) as usize
        };
        let mut starts = vec![0u32; (cols * rows) as usize + 1];
        for s in &all {
            starts[tile_of(s) + 1] += 1;
        }
        for i in 0..starts.len() - 1 {
            starts[i + 1] += starts[i];
        }
        let mut cursor = starts.clone();
        let mut sorted = vec![all[0]; all.len()];
        for s in &all {
            let slot = &mut cursor[tile_of(s)];
            sorted[*slot as usize] = *s;
            *slot += 1;
        }
        (
            sorted,
            SegmentTiles {
                tile,
                col0,
                cols,
                rows,
                starts,
                max_len,
            },
        )
    }
}

/// Province -> incident polyline indices (CSR layout).
pub struct Adjacency {
    offsets: Vec<u32>,
    items: Vec<u32>,
}

impl Adjacency {
    /// Polyline indices touching `province`.
    pub fn polylines_of(&self, province: u16) -> &[u32] {
        let p = usize::from(province);
        &self.items[self.offsets[p] as usize..self.offsets[p + 1] as usize]
    }
}

fn dist2(a: [i32; 2], b: [i32; 2]) -> i64 {
    let (dx, dy) = (i64::from(a[0] - b[0]), i64::from(a[1] - b[1]));
    dx * dx + dy * dy
}

fn point_segment_dist(p: [i32; 2], a: [i32; 2], b: [i32; 2]) -> f64 {
    let (px, py) = (f64::from(p[0]), f64::from(p[1]));
    let (ax, ay) = (f64::from(a[0]), f64::from(a[1]));
    let (dx, dy) = (f64::from(b[0]) - ax, f64::from(b[1]) - ay);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 {
        0.0
    } else {
        (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0)
    };
    let (cx, cy) = (ax + t * dx, ay + t * dy);
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}
