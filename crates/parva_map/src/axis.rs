//! Label axes: the line a name can be written along, for any set of provinces.
//!
//! [`region_axes`] takes the provinces of one thing (the territory of a country, a region of
//! the map) and returns one [`RegionAxis`] for each connected piece of the raster they cover.
//! An axis is a polyline through the thick part of the piece, with the free room around
//! every point, so a renderer can fit a curve to it and choose a text size.
//!
//! The function is a pure function of the map and the set (ADR-010): integer arithmetic only,
//! nothing is kept between calls and nothing of it belongs to simulation state.
//!
//! # Method
//!
//! 1. The pixels of the set are split into pieces. Pixels connect through their sides, also
//!    across the horizontal seam; the province graph is not read, so a strait or a sea link
//!    joins nothing.
//! 2. Each piece is sampled on a grid of at most 256 cells per side.
//! 3. A distance transform gives every sample its distance to the nearest grid cell that holds
//!    a pixel outside the piece.
//! 4. The axis joins two samples that are (approximately) farthest apart inside the piece,
//!    along the path that keeps away from the edge.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::analysis::AnalysisError;
use crate::format::BakedMap;
use crate::graph::{Province, ProvinceId};

/// Most samples along one side of the grid a piece is reduced to.
const GRID_SIDE: u32 = 256;

/// Grid directions; `d + 4` is the opposite of `d`, odd ones are diagonal.
const DIRECTIONS: [(i64, i64); 8] = [
    (1, 0),
    (1, 1),
    (0, 1),
    (-1, 1),
    (-1, 0),
    (-1, -1),
    (0, -1),
    (1, -1),
];

/// One point of a [`RegionAxis`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AxisPoint {
    /// The pixel `[x, y]`, in the convention of [`Province::center`]: add one half on both
    /// axes for the middle of the pixel.
    ///
    /// `x` is unwrapped along the axis: a piece that crosses the seam continues past the map
    /// width instead of jumping back to 0, so take `x` modulo the width to read the raster.
    /// The first column of the piece is in `0..width`, so `x` is below twice the width.
    ///
    /// The exception is a piece with pixels in every column of the map, whether or not it
    /// goes around the world: there is no column to unwrap it at, so it stays cut at column 0
    /// and `x` is in `0..width`. No axis crosses that cut, so it may run along one part of the
    /// piece only.
    pub position: [i32; 2],
    /// Room around the point in pixels, at least 1: every pixel closer than this to the point
    /// belongs to the piece, whatever the [step](RegionAxis::step).
    ///
    /// When the step is 1 it is the distance to the nearest outside pixel, rounded down. With
    /// a larger step it is a lower bound of that distance, low by less than three steps: a
    /// hole or an inlet counts as the whole grid cell it lies in, so a point whose own cell
    /// has one gets 1.
    ///
    /// Neither holds near the cut of a piece that stays cut at column 0 (see
    /// [`position`](Self::position)): the cut counts as an edge of the piece, so a point near
    /// it can get a clearance far below its distance to the nearest outside pixel.
    pub clearance: u32,
}

/// The label axis of one connected piece of a set of provinces. Built by [`region_axes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegionAxis {
    /// The polyline, never empty.
    ///
    /// Consecutive points are one [`step`](Self::step) apart, horizontally, vertically or both,
    /// and every pixel on the straight segment between them belongs to the piece. The first
    /// point is the one of the two ends with the smaller `(x, y)`, so the axis runs from left
    /// to right where it has a horizontal extent.
    ///
    /// The ends reach into the tips and corners of the piece, where the clearance is small:
    /// drop end points whose clearance does not hold the text before fitting a curve.
    ///
    /// A compact piece (a disc, a square) has no direction of its own, and its two farthest
    /// samples give a diagonal or an arbitrary one. A renderer tells it apart by comparing the
    /// distance between the ends with twice the largest clearance, and draws a straight label
    /// when the first is not clearly the larger.
    ///
    /// A single point means the piece has no usable direction (it is one sample large, or too
    /// thin for the grid); draw a straight label there, or none.
    pub points: Vec<AxisPoint>,
    /// Raster pixels the whole piece covers.
    pub area: u32,
    /// Pixels between two samples of the grid the axis was found on.
    pub step: u32,
}

/// The label axis of every connected piece of `provinces`, the largest area first.
///
/// The order of `provinces` (and a repeated id) changes nothing. Pieces of equal area come in
/// the order of their first pixel, row by row. Every piece has an axis; an empty set gives an
/// empty list. Provinces of any kind count.
///
/// The work grows with the pixels of the set, not with the map.
///
/// # Errors
///
/// [`AnalysisError::UnknownProvince`] with the lowest id that is not in the map.
pub fn region_axes(
    map: &BakedMap,
    provinces: &[ProvinceId],
) -> Result<Vec<RegionAxis>, AnalysisError> {
    let mut ids = provinces.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let graph = map.graph();
    let set = ids
        .iter()
        .map(|&id| graph.province(id).ok_or(AnalysisError::UnknownProvince(id)))
        .collect::<Result<Vec<_>, _>>()?;

    let width = map.size().width;
    let runs = runs_of(map, &set);
    let mut axes: Vec<RegionAxis> = pieces(&runs, width)
        .into_iter()
        .map(|piece| axis_of(piece, width))
        .collect();
    // Stable: equal areas keep the order of their first pixel.
    axes.sort_by_key(|axis| Reverse(axis.area));
    Ok(axes)
}

// ---------------------------------------------------------------------------------------------
// Pixels of the set, as horizontal runs
// ---------------------------------------------------------------------------------------------

/// The pixels `x0..=x1` of row `y`; the derived order is row by row, then left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Run {
    y: u32,
    x0: u32,
    x1: u32,
}

impl Run {
    fn len(self) -> u32 {
        self.x1 - self.x0 + 1
    }
}

/// Appends the runs of the pixels of `row[from..to]` that `inside` accepts.
fn scan_row(
    row: &[u16],
    y: u32,
    (from, to): (u32, u32),
    inside: impl Fn(u16) -> bool,
    runs: &mut Vec<Run>,
) {
    let mut start = None;
    for x in from..to {
        match (inside(row[x as usize]), start) {
            (true, None) => start = Some(x),
            (false, Some(x0)) => {
                runs.push(Run { y, x0, x1: x - 1 });
                start = None;
            }
            _ => {}
        }
    }
    if let Some(x0) = start {
        runs.push(Run { y, x0, x1: to - 1 });
    }
}

/// The maximal runs of the pixels of `set` (ascending by id), in order.
fn runs_of(map: &BakedMap, set: &[&Province]) -> Vec<Run> {
    let size = map.size();
    let width = size.width;
    let pixels = map.raster().ids();
    let row = |y: u32| &pixels[y as usize * width as usize..][..width as usize];
    // The columns a bounding box covers, at most all of them.
    let columns = |province: &Province| {
        let span = i64::from(province.aabb[2]) - i64::from(province.aabb[0]) + 1;
        span.clamp(0, i64::from(width)) as u32
    };

    let boxed: u64 = set
        .iter()
        .map(|province| {
            let rows = i64::from(province.aabb[3]) - i64::from(province.aabb[1]) + 1;
            u64::from(columns(province)) * rows.max(0) as u64
        })
        .fold(0, u64::saturating_add);
    // Reading the bounding boxes is cheaper than the whole raster for anything but most of
    // the world.
    if boxed < size.pixel_count() {
        let mut runs = Vec::new();
        for province in set {
            let id = province.id.0;
            let from = size.wrap_x(i64::from(province.aabb[0])) as u32;
            let to = from + columns(province);
            for y in province.aabb[1]..=province.aabb[3] {
                let y = y as u32;
                scan_row(row(y), y, (from, to.min(width)), |at| at == id, &mut runs);
                if to > width {
                    scan_row(row(y), y, (0, to - width), |at| at == id, &mut runs);
                }
            }
        }
        // The reader does not check that a bounding box holds its province, so count.
        let found: u64 = runs.iter().map(|run| u64::from(run.len())).sum();
        let expected: u64 = set
            .iter()
            .map(|province| u64::from(province.pixel_count))
            .sum();
        if found == expected {
            runs.sort_unstable();
            // Runs of neighbouring provinces that touch become one.
            runs.dedup_by(|next, run| {
                let joins = next.y == run.y && next.x0 == run.x1 + 1;
                if joins {
                    run.x1 = next.x1;
                }
                joins
            });
            return runs;
        }
    }

    let mut member = vec![false; usize::from(u16::MAX) + 1];
    for province in set {
        member[usize::from(province.id.0)] = true;
    }
    let mut runs = Vec::new();
    for y in 0..size.height {
        scan_row(
            row(y),
            y,
            (0, width),
            |at| member[usize::from(at)],
            &mut runs,
        );
    }
    runs
}

// ---------------------------------------------------------------------------------------------
// Connected pieces
// ---------------------------------------------------------------------------------------------

fn root(parent: &mut [u32], mut node: usize) -> usize {
    while parent[node] as usize != node {
        parent[node] = parent[parent[node] as usize];
        node = parent[node] as usize;
    }
    node
}

/// Joins two trees; the lower index stays the root, so a root is the first run of its piece.
fn join(parent: &mut [u32], a: usize, b: usize) {
    let (a, b) = (root(parent, a), root(parent, b));
    parent[a.max(b)] = a.min(b) as u32;
}

/// The runs of every connected piece, in the order of their first run.
fn pieces(runs: &[Run], width: u32) -> Vec<Vec<Run>> {
    // There is at most one run per pixel, and a map has fewer than `u32::MAX` pixels.
    let mut parent: Vec<u32> = (0..runs.len() as u32).collect();
    let mut above = 0..0;
    let mut start = 0;
    while start < runs.len() {
        let y = runs[start].y;
        let end = start + runs[start..].partition_point(|run| run.y == y);
        if runs[start].x0 == 0 && runs[end - 1].x1 == width - 1 {
            join(&mut parent, start, end - 1);
        }
        if !above.is_empty() && runs[above.start].y + 1 == y {
            let (mut up, mut down) = (above.start, start);
            while up < above.end && down < end {
                if runs[up].x0 <= runs[down].x1 && runs[down].x0 <= runs[up].x1 {
                    join(&mut parent, up, down);
                }
                if runs[up].x1 < runs[down].x1 {
                    up += 1;
                } else {
                    down += 1;
                }
            }
        }
        above = start..end;
        start = end;
    }

    let mut number = vec![0usize; runs.len()];
    let mut pieces: Vec<Vec<Run>> = Vec::new();
    for (index, &run) in runs.iter().enumerate() {
        let first = root(&mut parent, index);
        if first == index {
            number[index] = pieces.len();
            pieces.push(Vec::new());
        }
        pieces[number[first]].push(run);
    }
    pieces
}

/// Moves the part of a piece that lies past the seam to the right of the rest.
///
/// A piece with pixels in every column (one that goes around the world, or one whose two ends
/// share columns) has no column to unwrap at and stays cut at column 0.
fn unwrap_seam(runs: &mut [Run], width: u32) {
    let crosses = runs.iter().any(|run| run.x0 == 0) && runs.iter().any(|run| run.x1 == width - 1);
    if !crosses {
        return;
    }
    let mut spans: Vec<(u32, u32)> = runs.iter().map(|run| (run.x0, run.x1)).collect();
    spans.sort_unstable();
    // The first column no run covers.
    let mut free = 0;
    for (x0, x1) in spans {
        if x0 > free {
            break;
        }
        free = free.max(x1 + 1);
    }
    if free >= width {
        return;
    }
    for run in runs {
        if run.x1 < free {
            run.x0 += width;
            run.x1 += width;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// One axis
// ---------------------------------------------------------------------------------------------

/// The pixels of one piece, as bits over its bounding box.
struct Mask {
    width: u32,
    height: u32,
    stride: usize,
    bits: Vec<u64>,
}

impl Mask {
    /// The mask of `runs`, shifted so that the bounding box `(min_x, min_y)` is the origin.
    fn new(runs: &[Run], (min_x, min_y): (u32, u32), (width, height): (u32, u32)) -> Mask {
        let stride = width.div_ceil(64) as usize;
        let mut bits = vec![0u64; stride * height as usize];
        for run in runs {
            let row = &mut bits[(run.y - min_y) as usize * stride..][..stride];
            for x in run.x0 - min_x..=run.x1 - min_x {
                row[x as usize / 64] |= 1 << (x % 64);
            }
        }
        Mask {
            width,
            height,
            stride,
            bits,
        }
    }

    fn contains(&self, x: i64, y: i64) -> bool {
        if x < 0 || y < 0 || x >= i64::from(self.width) || y >= i64::from(self.height) {
            return false;
        }
        let word = self.bits[y as usize * self.stride + x as usize / 64];
        word & (1 << (x % 64)) != 0
    }
}

/// The samples of a piece: one pixel every `step` pixels in both directions.
struct Grid {
    columns: usize,
    rows: usize,
    step: u32,
    /// Pixel of sample `(0, 0)` in the mask.
    origin: (u32, u32),
    inside: Vec<bool>,
    /// Whether every pixel of the cell of a sample belongs to the piece.
    solid: Vec<bool>,
    /// Bit `d` is set when the segment to the neighbour in direction `d` stays in the piece.
    links: Vec<u8>,
}

impl Grid {
    /// The grid over `mask`; `runs` and `corner` are what the mask was made from.
    fn new(mask: &Mask, runs: &[Run], (min_x, min_y): (u32, u32)) -> Grid {
        let step = mask.width.max(mask.height).div_ceil(GRID_SIDE).max(1);
        // The middle of a cell, but not beyond the middle of a thinner piece.
        let origin = (
            (step / 2).min((mask.width - 1) / 2),
            (step / 2).min((mask.height - 1) / 2),
        );
        let columns = mask.width.div_ceil(step) as usize;
        let rows = mask.height.div_ceil(step) as usize;
        let mut grid = Grid {
            columns,
            rows,
            step,
            origin,
            inside: Vec::with_capacity(columns * rows),
            solid: Vec::new(),
            links: vec![0; columns * rows],
        };
        for node in 0..columns * rows {
            let [x, y] = grid.pixel(node);
            grid.inside.push(mask.contains(x, y));
        }
        // The pixels of the piece in every cell; a cell is `step` pixels wide and high.
        let mut covered = vec![0u64; columns * rows];
        for run in runs {
            let row = ((run.y - min_y) / step) as usize * columns;
            let (mut x, end) = (run.x0 - min_x, run.x1 - min_x + 1);
            while x < end {
                let next = end.min((x / step + 1) * step);
                covered[row + (x / step) as usize] += u64::from(next - x);
                x = next;
            }
        }
        let full = u64::from(step) * u64::from(step);
        grid.solid = covered.into_iter().map(|pixels| pixels == full).collect();
        for node in 0..columns * rows {
            if !grid.inside[node] {
                continue;
            }
            let [x, y] = grid.pixel(node);
            for (direction, &(dx, dy)) in DIRECTIONS.iter().enumerate().take(4) {
                let Some(next) = grid.neighbour(node, direction) else {
                    continue;
                };
                let clear = grid.inside[next]
                    && (1..i64::from(step)).all(|k| mask.contains(x + k * dx, y + k * dy));
                if clear {
                    grid.links[node] |= 1 << direction;
                    grid.links[next] |= 1 << (direction + 4);
                }
            }
        }
        grid
    }

    /// The mask pixel of a sample.
    fn pixel(&self, node: usize) -> [i64; 2] {
        let step = i64::from(self.step);
        [
            i64::from(self.origin.0) + (node % self.columns) as i64 * step,
            i64::from(self.origin.1) + (node / self.columns) as i64 * step,
        ]
    }

    fn neighbour(&self, node: usize, direction: usize) -> Option<usize> {
        let (dx, dy) = DIRECTIONS[direction];
        let x = (node % self.columns) as i64 + dx;
        let y = (node / self.columns) as i64 + dy;
        let fits = x >= 0 && y >= 0 && x < self.columns as i64 && y < self.rows as i64;
        fits.then(|| y as usize * self.columns + x as usize)
    }

    /// The samples `node` links to, each with its direction.
    fn linked(&self, node: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
        let links = self.links[node];
        DIRECTIONS
            .iter()
            .enumerate()
            .filter(move |&(direction, _)| links & (1 << direction) != 0)
            .map(move |(direction, &(dx, dy))| {
                // A link is only set towards a sample inside the grid.
                let next = node as i64 + dy * self.columns as i64 + dx;
                (direction, next as usize)
            })
    }

    /// The samples of the largest linked group; the first one among equals.
    fn largest_group(&self) -> Vec<usize> {
        let mut seen = vec![false; self.inside.len()];
        let mut best = Vec::new();
        for start in 0..self.inside.len() {
            if seen[start] || !self.inside[start] {
                continue;
            }
            seen[start] = true;
            let mut group = vec![start];
            let mut read = 0;
            while let Some(&node) = group.get(read) {
                read += 1;
                for (_, next) in self.linked(node) {
                    if !seen[next] {
                        seen[next] = true;
                        group.push(next);
                    }
                }
            }
            if group.len() > best.len() {
                best = group;
            }
        }
        best
    }

    /// For every sample, a lower bound of the squared distance in pixels to the nearest pixel
    /// outside the piece: the Euclidean distance to the nearest cell that is not solid (the
    /// ring around the grid included). Exact when the step is 1.
    fn distances(&self) -> Vec<u64> {
        let (columns, rows) = (self.columns, self.rows);
        let step = u64::from(self.step);
        // The least distance along one axis from a sample to a pixel `cells` cells away. A
        // sample lies `origin` pixels into its cell, which is at most half of it.
        let apart = |cells: usize, origin: u32| {
            let nearest = u64::from(origin + 1).min(step - u64::from(origin));
            (cells as u64)
                .checked_sub(1)
                .map_or(0, |between| between * step + nearest)
        };
        // First the nearest cell within each column, from above and from below.
        let mut cells = vec![0usize; columns * rows];
        for x in 0..columns {
            let mut run = 0;
            for y in 0..rows {
                let node = y * columns + x;
                run = if self.solid[node] { run + 1 } else { 0 };
                cells[node] = run;
            }
            run = 0;
            for y in (0..rows).rev() {
                let node = y * columns + x;
                run = if self.solid[node] { run + 1 } else { 0 };
                cells[node] = cells[node].min(run);
            }
        }
        let vertical: Vec<u64> = cells.iter().map(|&n| apart(n, self.origin.1)).collect();
        // Then the best column of the row, looking outwards while a nearer one can exist.
        let mut squared = vec![0u64; columns * rows];
        for y in 0..rows {
            let row = &vertical[y * columns..][..columns];
            // Columns outside the grid are outside the piece.
            let at = |x: Option<usize>| x.and_then(|x| row.get(x)).map_or(0, |&value| value);
            for x in 0..columns {
                let mut best = row[x] * row[x];
                let mut reach = 1usize;
                loop {
                    let across = apart(reach, self.origin.0);
                    if across * across >= best {
                        break;
                    }
                    let near = at(x.checked_sub(reach)).min(at(Some(x + reach)));
                    best = best.min(across * across + near * near);
                    reach += 1;
                }
                squared[y * columns + x] = best;
            }
        }
        squared
    }

    /// Shortest paths from `from` over the links; `cost` prices a link from its two ends and
    /// its length (10 straight, 14 diagonal). Returns every cost and predecessor.
    fn search(
        &self,
        from: usize,
        cost: impl Fn(usize, usize, u64) -> u64,
    ) -> (Vec<u64>, Vec<usize>) {
        let mut total = vec![u64::MAX; self.inside.len()];
        let mut previous = vec![from; self.inside.len()];
        total[from] = 0;
        let mut open = BinaryHeap::from([Reverse((0u64, from))]);
        while let Some(Reverse((spent, node))) = open.pop() {
            if spent != total[node] {
                continue;
            }
            for (direction, next) in self.linked(node) {
                let length = if direction % 2 == 0 { 10 } else { 14 };
                let candidate = spent.saturating_add(cost(node, next, length));
                if candidate < total[next] {
                    total[next] = candidate;
                    previous[next] = node;
                    open.push(Reverse((candidate, next)));
                }
            }
        }
        (total, previous)
    }

    /// The sample farthest from `from` along the links; the first one among equals.
    fn farthest(&self, from: usize) -> usize {
        let (total, _) = self.search(from, |_, _, length| length);
        let mut best = (0, from);
        for (node, &cost) in total.iter().enumerate() {
            if cost != u64::MAX && cost > best.0 {
                best = (cost, node);
            }
        }
        best.1
    }

    /// The path between two far ends of `group` that keeps to the middle of the piece.
    fn axis_path(&self, group: &[usize], squared: &[u64]) -> Vec<usize> {
        // The distance in sixteenths of a pixel, at least one pixel: a sample whose cell is
        // not solid is still on the path.
        let room: Vec<u64> = squared
            .iter()
            .map(|&value| (value * 256).isqrt().max(16))
            .collect();
        let mut middle = group[0];
        for &node in group {
            if (room[node], Reverse(node)) > (room[middle], Reverse(middle)) {
                middle = node;
            }
        }
        // Two sweeps: the farthest sample from anywhere is one end of a longest path.
        let first = self.farthest(middle);
        let last = self.farthest(first);

        // A link costs its length, weighted by the inverse square of the room at its ends.
        let widest = room[middle] * room[middle] * 16;
        let weight = |node: usize| widest / (room[node] * room[node]);
        let (_, previous) = self.search(first, |a, b, length| length * (weight(a) + weight(b)));

        let mut path = vec![last];
        let mut node = last;
        while node != first {
            node = previous[node];
            path.push(node);
        }
        path
    }
}

/// The axis of one connected piece; `runs` is not empty.
fn axis_of(mut runs: Vec<Run>, width: u32) -> RegionAxis {
    let area = runs.iter().map(|run| run.len()).sum();
    unwrap_seam(&mut runs, width);
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (u32::MAX, 0, u32::MAX, 0);
    for run in &runs {
        min_x = min_x.min(run.x0);
        max_x = max_x.max(run.x1);
        min_y = min_y.min(run.y);
        max_y = max_y.max(run.y);
    }
    let mask = Mask::new(
        &runs,
        (min_x, min_y),
        (max_x - min_x + 1, max_y - min_y + 1),
    );
    let grid = Grid::new(&mask, &runs, (min_x, min_y));
    let step = grid.step;

    let group = grid.largest_group();
    if group.is_empty() {
        // Every sample missed the piece: give the middle of its longest run.
        let mut longest = runs[0];
        for &run in &runs {
            if run.len() > longest.len() {
                longest = run;
            }
        }
        // Map coordinates stay far below `i32::MAX`: a map has at most `2^27` pixels.
        let position = [(longest.x0 + longest.len() / 2) as i32, longest.y as i32];
        return RegionAxis {
            points: vec![AxisPoint {
                position,
                clearance: 1,
            }],
            area,
            step,
        };
    }

    let squared = grid.distances();
    let mut points: Vec<AxisPoint> = grid
        .axis_path(&group, &squared)
        .into_iter()
        .map(|node| {
            let [x, y] = grid.pixel(node);
            AxisPoint {
                position: [(i64::from(min_x) + x) as i32, (i64::from(min_y) + y) as i32],
                // At least 1: the sample itself belongs to the piece.
                clearance: squared[node].isqrt().max(1) as u32,
            }
        })
        .collect();
    if points[0].position > points[points.len() - 1].position {
        points.reverse();
    }
    RegionAxis { points, area, step }
}
