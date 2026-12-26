//! Synthetic map sources: any number of provinces from a seed, for stress and scale tests.
//!
//! [`synth_source`] returns an ordinary [`MapSource`], so a synthetic map goes through the
//! same [`bake()`](crate::bake()) as a hand-made one. Everything is integer and every draw
//! comes from [`parva_det::rng`], so an equal province count and seed give a bit-equal
//! artifact on every platform. The artifacts are large and are not meant to be committed:
//! they are made again from the two numbers.
//!
//! The layout is a jittered grid that wraps horizontally, about twice as wide as high. Each
//! province owns one cell of its row, draws a seed pixel in the middle of that cell and takes
//! the pixels that are nearer to its seed than to any other. Coastlines, mountains and terrain
//! follow integer value noise, the region tree follows rectangular blocks.

#![deny(clippy::float_arithmetic)]

use std::collections::BTreeMap;

use parva_det::rng::rng_u64;

use crate::source::{
    Definitions, GeographyDef, KindDef, MapSource, Overrides, ProvinceDef, ProvinceGeoDef,
    RasterMode, RecordDef, RegionDef, SourceRaster,
};

/// Fewest provinces of a synthetic map.
pub const MIN_PROVINCES: u32 = 1;
/// Most provinces of a synthetic map: the largest province id.
pub const MAX_PROVINCES: u32 = u16::MAX as u32;

/// Height of a row, and the least width of a cell, in pixels.
const CELL: u32 = 12;
/// Share of all provinces that are water.
const WATER_PERCENT: usize = 30;
/// Share of the dry provinces that are impassable.
const IMPASSABLE_PERCENT: usize = 4;
/// Share of the passable land provinces that are hills (the most rugged ones).
const HILLS_PERCENT: usize = 16;
/// Width and height of a leaf region, in cells.
const REGION_CELLS: u32 = 8;
/// Width and height of a top level region, in leaf regions.
const REGIONS_PER_CONTINENT: u32 = 4;

/// The random streams; each draw is `(seed, stream, counter)`.
const STREAM_SEED_X: u64 = 1;
const STREAM_SEED_Y: u64 = 2;
const STREAM_ELEVATION: u64 = 3;
const STREAM_RUGGEDNESS: u64 = 4;
const STREAM_MOISTURE: u64 = 5;

/// Why no synthetic source can be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SynthError {
    /// The province count is outside [`MIN_PROVINCES`] to [`MAX_PROVINCES`].
    #[error("{0} provinces asked for; a map has {MIN_PROVINCES} to {MAX_PROVINCES}")]
    ProvinceCount(u32),
}

/// Makes the source of a synthetic map with `provinces` provinces (ids `1..=provinces`).
///
/// # Errors
///
/// [`SynthError::ProvinceCount`] when the count is out of range.
pub fn synth_source(provinces: u32, seed: u64) -> Result<MapSource, SynthError> {
    if !(MIN_PROVINCES..=MAX_PROVINCES).contains(&provinces) {
        return Err(SynthError::ProvinceCount(provinces));
    }
    let grid = Grid::new(provinces);
    let seeds = grid.seeds(seed);
    let raster = SourceRaster {
        width: grid.width,
        height: grid.height,
        mode: RasterMode::Gray,
        values: grid.connect(&seeds, grid.rasterise(&seeds)),
    };
    let classes = classify(seed, &grid, &seeds);
    Ok(MapSource {
        raster,
        definitions: Definitions {
            provinces: classes
                .iter()
                .zip(1..)
                .map(|(class, id)| ProvinceDef {
                    id,
                    key: province_key(id),
                    kind: class.kind,
                    color: None,
                    center: None,
                })
                .collect(),
        },
        overrides: Overrides::default(),
        geography: geography(&grid, &seeds, &classes),
    })
}

fn province_key(id: u32) -> String {
    format!("p{id:05}")
}

/// The pixel a province grows from.
#[derive(Clone, Copy)]
struct Seed {
    x: u32,
    y: u32,
}

/// Rows of cells. Rows differ by at most one cell, so any province count fits exactly.
struct Grid {
    provinces: u32,
    rows: u32,
    /// Cells of the fullest row.
    cols: u32,
    width: u32,
    height: u32,
}

impl Grid {
    fn new(provinces: u32) -> Grid {
        let rows = (provinces / 2).isqrt().max(1);
        let cols = provinces.div_ceil(rows);
        Grid {
            provinces,
            rows,
            cols,
            width: cols * CELL,
            height: rows * CELL,
        }
    }

    /// Cells before row `row`; the difference of two neighbours is the cell count of a row.
    fn first(&self, row: u32) -> u32 {
        // At most `MAX_PROVINCES` times a few hundred rows, below `u32::MAX`.
        row * self.provinces / self.rows
    }

    /// Left edge of cell `col` in a row of `cells` cells.
    fn left(&self, col: u32, cells: u32) -> u32 {
        (u64::from(col) * u64::from(self.width) / u64::from(cells)) as u32
    }

    /// One seed per province, in id order.
    fn seeds(&self, seed: u64) -> Vec<Seed> {
        let mut seeds = Vec::with_capacity(self.provinces as usize);
        for row in 0..self.rows {
            let cells = self.first(row + 1) - self.first(row);
            for col in 0..cells {
                let left = self.left(col, cells);
                let width = self.left(col + 1, cells) - left;
                let counter = seeds.len() as u64;
                let jitter = |stream, span: u32| {
                    (rng_u64(seed, stream, counter) % u64::from(span - span / 4 * 2)) as u32
                };
                seeds.push(Seed {
                    x: left + width / 4 + jitter(STREAM_SEED_X, width),
                    y: row * CELL + CELL / 4 + jitter(STREAM_SEED_Y, CELL),
                });
            }
        }
        seeds
    }

    /// Gives every pixel the id of the nearest seed around it (ties: the lower id).
    fn rasterise(&self, seeds: &[Seed]) -> Vec<u32> {
        let width = self.width;
        let mut values = Vec::with_capacity(width as usize * self.height as usize);
        for y in 0..self.height {
            let row = y / CELL;
            let rows = row.saturating_sub(1)..(row + 2).min(self.rows);
            for x in 0..width {
                let mut best = (u64::MAX, 0u32);
                for near in rows.clone() {
                    let first = self.first(near);
                    let cells = self.first(near + 1) - first;
                    let col = (u64::from(x) * u64::from(cells) / u64::from(width)) as u32;
                    for step in [cells - 1, 0, 1] {
                        let index = first + (col + step) % cells;
                        let seed = seeds[index as usize];
                        let direct = x.abs_diff(seed.x);
                        let dx = u64::from(direct.min(width - direct));
                        let dy = u64::from(y.abs_diff(seed.y));
                        best = best.min((dx * dx + dy * dy, index + 1));
                    }
                }
                values.push(best.1);
            }
        }
        values
    }

    /// Hands the pixels a province cannot reach from its seed to a neighbour, so every
    /// province is one 4-connected region: a nearest seed raster can leave stray pixels at
    /// sharp corners.
    fn connect(&self, seeds: &[Seed], mut values: Vec<u32>) -> Vec<u32> {
        // `MapSize` caps a raster far below `u32::MAX` pixels, so indices fit.
        let (width, pixels) = (self.width, self.width * self.height);
        let neighbours = |at: u32| {
            let row = at - at % width;
            [
                Some(row + (at % width + width - 1) % width),
                Some(row + (at % width + 1) % width),
                at.checked_sub(width),
                Some(at + width).filter(|&below| below < pixels),
            ]
            .into_iter()
            .flatten()
        };
        let mut reached = vec![false; values.len()];
        let mut queue: Vec<u32> = seeds.iter().map(|seed| seed.y * width + seed.x).collect();
        for &at in &queue {
            reached[at as usize] = true;
        }
        // First what each seed reaches within its own province, then the rest from there.
        for own_province_only in [true, false] {
            let mut head = 0;
            while let Some(&at) = queue.get(head) {
                head += 1;
                let id = values[at as usize];
                for next in neighbours(at) {
                    let next_index = next as usize;
                    if !reached[next_index] && (!own_province_only || values[next_index] == id) {
                        reached[next_index] = true;
                        values[next_index] = id;
                        queue.push(next);
                    }
                }
            }
        }
        values
    }

    /// Value noise in `0..=65535` at a pixel: random values on a lattice with about `spacing`
    /// pixels between nodes, interpolated in integers. It wraps horizontally.
    fn noise(&self, seed: u64, stream: u64, spacing: u32, at: Seed) -> u64 {
        let (width, height) = (u64::from(self.width), u64::from(self.height));
        let columns = (width / u64::from(spacing)).max(1);
        let rows = (height / u64::from(spacing)).max(1);
        let (gx, gy) = (u64::from(at.x) * columns, u64::from(at.y) * rows);
        let (column, fx) = (gx / width, gx % width);
        let (row, fy) = (gy / height, gy % height);
        let node =
            |column: u64, row: u64| rng_u64(seed, stream, row * columns + column % columns) >> 48;
        let top = node(column, row) * (width - fx) + node(column + 1, row) * fx;
        let bottom = node(column, row + 1) * (width - fx) + node(column + 1, row + 1) * fx;
        (top * (height - fy) + bottom * fy) / (width * height)
    }

    /// Two octaves of [`Grid::noise`]: large shapes with ragged edges.
    fn relief(&self, seed: u64, stream: u64, at: Seed) -> u64 {
        let coarse = self.noise(seed, stream, 16 * CELL, at);
        let fine = self.noise(seed, stream + 0x100, 4 * CELL, at);
        (3 * coarse + fine) / 4
    }
}

/// What a province is.
#[derive(Clone, Copy)]
struct Class {
    kind: KindDef,
    terrain: Option<&'static str>,
}

/// Sorts `indices` by the noise value at their seed, lowest first.
fn rank(indices: &mut [usize], mut value: impl FnMut(usize) -> u64) {
    indices.sort_by_cached_key(|&index| (value(index), index));
}

/// Fixed shares of the provinces by noise rank, so every seed gives the same mix.
fn classify(seed: u64, grid: &Grid, seeds: &[Seed]) -> Vec<Class> {
    let mut classes = vec![
        Class {
            kind: KindDef::Land,
            terrain: Some("plains"),
        };
        seeds.len()
    ];
    let relief = |stream| move |index: usize| grid.relief(seed, stream, seeds[index]);

    let mut order: Vec<usize> = (0..seeds.len()).collect();
    rank(&mut order, relief(STREAM_ELEVATION));
    let (water, dry) = order.split_at_mut(seeds.len() * WATER_PERCENT / 100);
    for &index in water.iter() {
        classes[index] = Class {
            kind: KindDef::Water,
            terrain: None,
        };
    }

    rank(dry, relief(STREAM_RUGGEDNESS));
    let impassable = dry.len() * IMPASSABLE_PERCENT / 100;
    let (land, peaks) = dry.split_at_mut(dry.len() - impassable);
    for &index in peaks.iter() {
        classes[index] = Class {
            kind: KindDef::Impassable,
            terrain: Some("mountains"),
        };
    }
    let hills = land.len() * HILLS_PERCENT / 100;
    let (low, high) = land.split_at_mut(land.len() - hills);
    for &index in high.iter() {
        classes[index].terrain = Some("hills");
    }

    rank(low, relief(STREAM_MOISTURE));
    let (desert, forest) = (low.len() / 5, low.len() / 3);
    for &index in &low[..desert] {
        classes[index].terrain = Some("desert");
    }
    for &index in &low[low.len() - forest..] {
        classes[index].terrain = Some("forest");
    }
    classes
}

fn terrain(key: &str, march_permille: i64) -> RecordDef {
    RecordDef {
        key: key.to_owned(),
        attrs: BTreeMap::from([("march_permille".to_owned(), march_permille)]),
    }
}

/// A two level region tree of rectangular blocks, and the terrain of every province.
/// Only blocks that hold a province are declared.
fn geography(grid: &Grid, seeds: &[Seed], classes: &[Class]) -> GeographyDef {
    let columns = (grid.cols / REGION_CELLS).max(1);
    let rows = (grid.rows / REGION_CELLS).max(1);
    let continent_columns = (columns / REGIONS_PER_CONTINENT).max(1);
    let continent_rows = (rows / REGIONS_PER_CONTINENT).max(1);

    // Leaf region number to continent number, for the blocks in use.
    let mut leaves: BTreeMap<u32, u32> = BTreeMap::new();
    let provinces = seeds
        .iter()
        .zip(classes)
        .zip(1..)
        .map(|((seed, class), id)| {
            let column = seed.x * columns / grid.width;
            let row = seed.y * rows / grid.height;
            let leaf = row * columns + column;
            let continent = row * continent_rows / rows * continent_columns
                + column * continent_columns / columns;
            leaves.insert(leaf, continent);
            ProvinceGeoDef {
                province: province_key(id),
                region: Some(format!("region_{leaf:04}")),
                terrain: class.terrain.map(str::to_owned),
            }
        })
        .collect();

    let continent_key = |continent: u32| format!("continent_{continent:03}");
    let continents: std::collections::BTreeSet<u32> = leaves.values().copied().collect();
    let regions = continents
        .into_iter()
        .map(|continent| RegionDef {
            key: continent_key(continent),
            parent: None,
        })
        .chain(leaves.iter().map(|(&leaf, &continent)| RegionDef {
            key: format!("region_{leaf:04}"),
            parent: Some(continent_key(continent)),
        }))
        .collect();

    GeographyDef {
        regions,
        provinces,
        terrains: vec![
            terrain("desert", 1200),
            terrain("forest", 1300),
            terrain("hills", 1250),
            terrain("mountains", 1800),
            terrain("plains", 1000),
        ],
        ..GeographyDef::default()
    }
}
