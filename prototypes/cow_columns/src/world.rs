//! Synthetic world and the systems that write it.

use parva_det::{CanonWriter, hash_bytes, rng::mix64, rng_u64};

use crate::columns::{Column, RowSel};

/// Size of the synthetic world.
#[derive(Clone, Copy, Debug)]
pub struct WorldSpec {
    /// Rows of the static table (rarely written).
    pub static_rows: usize,
    /// Columns of the static table.
    pub static_cols: usize,
    /// Rows of the dynamic table (written every tick).
    pub dynamic_rows: usize,
    /// Columns of the dynamic table.
    pub dynamic_cols: usize,
}

impl WorldSpec {
    /// The size the plan asks for: 10k x 64 static, 200k x 24 dynamic.
    pub fn full() -> Self {
        WorldSpec {
            static_rows: 10_000,
            static_cols: 64,
            dynamic_rows: 200_000,
            dynamic_cols: 24,
        }
    }

    /// A scaled-down world for tests and quick runs. Row counts are not
    /// multiples of any chunk size on purpose.
    pub fn small() -> Self {
        WorldSpec {
            static_rows: 513,
            static_cols: 6,
            dynamic_rows: 3_001,
            dynamic_cols: 4,
        }
    }
}

/// Which rows the dynamic systems write each tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Workload {
    /// A contiguous 10% block of rows; the block moves every tick.
    P10,
    /// Every 10th row, spread over every chunk; the offset moves every tick.
    P10Scattered,
    /// Every row.
    P100,
}

impl Workload {
    /// Name used in reports.
    pub fn name(self) -> &'static str {
        match self {
            Workload::P10 => "p10",
            Workload::P10Scattered => "p10_scattered",
            Workload::P100 => "p100",
        }
    }

    /// The rows written in `tick` out of `rows`.
    pub fn select(self, rows: usize, tick: u64) -> RowSel {
        match self {
            Workload::P10 => {
                let block = (tick % 10) as usize;
                RowSel {
                    start: block * rows / 10,
                    end: (block + 1) * rows / 10,
                    stride: 1,
                }
            }
            Workload::P10Scattered => RowSel {
                start: (tick % 10) as usize,
                end: rows,
                stride: 10,
            },
            Workload::P100 => RowSel::all(rows),
        }
    }
}

const STATIC_INIT_STREAM: u64 = 0;
const DYNAMIC_INIT_STREAM: u64 = 1 << 20;
const STATIC_WRITE_STREAM: u64 = 1 << 40;
const DYNAMIC_WRITE_STREAM: u64 = (1 << 40) + (1 << 20);

/// How often (in ticks) the static table is touched, and how much of it.
const STATIC_WRITE_PERIOD: u64 = 16;
const STATIC_WRITE_STRIDE: usize = 100;
const STATIC_WRITE_COLS: usize = 4;

/// The two tables of one implementation.
pub struct World<C: Column> {
    spec: WorldSpec,
    seed: u64,
    statics: Vec<C>,
    dynamics: Vec<C>,
}

/// A point-in-time copy of the whole world.
pub struct WorldSnapshot<C: Column> {
    /// Snapshots of the static columns.
    pub statics: Vec<C::Snapshot>,
    /// Snapshots of the dynamic columns.
    pub dynamics: Vec<C::Snapshot>,
}

impl<C: Column> World<C> {
    /// Builds the world; every cell is a pure function of `(seed, column, row)`.
    pub fn new(spec: WorldSpec, chunk_rows: usize, seed: u64) -> Self {
        let build = |cols: usize, rows: usize, stream: u64| -> Vec<C> {
            (0..cols)
                .map(|col| {
                    C::new(rows, chunk_rows, |row| {
                        rng_u64(seed, stream + col as u64, row as u64)
                    })
                })
                .collect()
        };
        World {
            spec,
            seed,
            statics: build(spec.static_cols, spec.static_rows, STATIC_INIT_STREAM),
            dynamics: build(spec.dynamic_cols, spec.dynamic_rows, DYNAMIC_INIT_STREAM),
        }
    }

    /// The world's size.
    pub fn spec(&self) -> WorldSpec {
        self.spec
    }

    /// Static columns.
    pub fn statics(&self) -> &[C] {
        &self.statics
    }

    /// Dynamic columns.
    pub fn dynamics(&self) -> &[C] {
        &self.dynamics
    }

    /// Runs one tick: the dynamic systems write the rows `workload` selects in
    /// every dynamic column, the static table gets a small edit every
    /// `STATIC_WRITE_PERIOD` ticks, then all columns commit.
    pub fn tick(&mut self, tick: u64, workload: Workload) {
        let seed = self.seed;
        let sel = workload.select(self.spec.dynamic_rows, tick);
        for (col, column) in self.dynamics.iter_mut().enumerate() {
            let salt = rng_u64(seed, DYNAMIC_WRITE_STREAM + col as u64, tick);
            column.update(sel, |_, old| mix64(old ^ salt));
        }
        if tick.is_multiple_of(STATIC_WRITE_PERIOD) {
            let sel = RowSel {
                start: ((tick / STATIC_WRITE_PERIOD) as usize) % STATIC_WRITE_STRIDE,
                end: self.spec.static_rows,
                stride: STATIC_WRITE_STRIDE,
            };
            for (col, column) in self.statics.iter_mut().take(STATIC_WRITE_COLS).enumerate() {
                let salt = rng_u64(seed, STATIC_WRITE_STREAM + col as u64, tick);
                column.update(sel, |_, old| mix64(old ^ salt));
            }
        }
        for column in self.statics.iter_mut().chain(self.dynamics.iter_mut()) {
            column.end_tick();
        }
    }

    /// Snapshot of every column.
    pub fn snapshot(&self) -> WorldSnapshot<C> {
        WorldSnapshot {
            statics: self.statics.iter().map(C::snapshot).collect(),
            dynamics: self.dynamics.iter().map(C::snapshot).collect(),
        }
    }

    /// Hash of the whole world: the column roots, in order, under the table
    /// shapes. Identical across implementations that hold the same cells.
    pub fn state_hash(&mut self) -> u64 {
        let mut writer = CanonWriter::new_vec();
        writer
            .write_len(self.statics.len())
            .write_len(self.dynamics.len());
        for column in self.statics.iter_mut().chain(self.dynamics.iter_mut()) {
            writer.write_u64(column.root_hash());
        }
        hash_bytes(writer.as_bytes())
    }

    /// Leaves rehashed so far over all columns (cumulative).
    pub fn leaves_rehashed(&self) -> u64 {
        self.statics
            .iter()
            .chain(self.dynamics.iter())
            .map(C::leaves_rehashed)
            .sum()
    }

    /// Total number of hash leaves over all columns.
    pub fn leaf_count(&self) -> u64 {
        self.statics
            .iter()
            .chain(self.dynamics.iter())
            .map(|column| column.leaf_count() as u64)
            .sum()
    }
}
