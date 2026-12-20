//! The synthetic simulation: three systems, a Decide phase and an Apply phase.
//!
//! The world is P1's: `CowColumn` tables (a static one and a dynamic one) and
//! P1's state-hash definition. One tick is
//!
//! 1. **Decide** (parallel, read-only): every system reads the world as it was
//!    when the tick began and emits [`Effect`]s. Tasks push their batches into a
//!    shared list in whatever order the scheduler finishes them, so the arrival
//!    order differs from run to run and from thread count to thread count.
//! 2. **Canonicalise**: the effects are sorted by [`Effect`]'s derived `Ord`
//!    (table, column, row, system, sequence, value). That key is a total order, so
//!    the sorted list is a pure function of the world and the tick. When two
//!    systems write the same cell, the higher system number wins.
//! 3. **Apply** (sequential): the surviving effects are written in canonical
//!    order and the columns commit.
//!
//! Random numbers come from `rng_u64(seed, stream, counter)`: every draw is keyed
//! by `(tick, system, column, row)`, never by a generator that threads share.
//!
//! This file is included by `main.rs` and by `tests/golden.rs`.

use std::ops::Range;
use std::sync::Mutex;

use cow_columns::{Column, CowColumn, CowSnapshot, RowSel, WorldSpec};
use parva_det::{CanonWriter, hash_bytes, rng::mix64, rng_u64};
use rayon::prelude::*;

/// Seed of the golden run.
pub const GOLDEN_SEED: u64 = 0x5041_5256_414D_4143;
/// Ticks of the golden run.
pub const GOLDEN_TICKS: u64 = 10_000;
/// State hash after `GOLDEN_TICKS` ticks from `GOLDEN_SEED`, for any thread count
/// on any OS. Changing it breaks replay and save compatibility; do not edit it
/// to make a test pass.
pub const GOLDEN_HASH: u64 = 0xab69_3af2_b327_8773;

/// Rows per chunk (and per Decide task).
const CHUNK_ROWS: usize = 256;
/// How often (in ticks) a snapshot is taken, to keep copy-on-write busy.
const SNAPSHOT_PERIOD: u64 = 64;
/// How often (in ticks) the census system runs.
const CENSUS_PERIOD: u64 = 16;

const INIT_STATIC_STREAM: u64 = 1 << 56;
const INIT_DYNAMIC_STREAM: u64 = 2 << 56;

/// Size of the world: P1's shape, scaled so 10,000 ticks stay quick.
pub fn world_spec() -> WorldSpec {
    WorldSpec {
        static_rows: 1_000,
        static_cols: 8,
        dynamic_rows: 4_099,
        dynamic_cols: 6,
    }
}

/// Which table an effect writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Table {
    /// The rarely written table.
    Static,
    /// The table most systems write.
    Dynamic,
}

/// One requested cell write. The derived `Ord` is the canonical Apply order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Effect {
    /// Target table.
    pub table: Table,
    /// Target column.
    pub col: u32,
    /// Target row.
    pub row: u32,
    /// System that emitted the effect (higher wins a conflict).
    pub system: u8,
    /// Position among the effects of one system on one cell.
    pub seq: u8,
    /// New cell value.
    pub value: u64,
}

/// Read-only view of the world during Decide.
struct View<'a> {
    seed: u64,
    tick: u64,
    statics: &'a [CowColumn],
    dynamics: &'a [CowColumn],
}

impl View<'_> {
    fn dyn_rows(&self) -> usize {
        self.dynamics[0].len()
    }

    /// Draw keyed by `(tick, system, column)` and `counter`.
    fn draw(&self, system: u64, col: usize, counter: u64) -> u64 {
        rng_u64(
            self.seed,
            (self.tick << 24) | (system << 16) | col as u64,
            counter,
        )
    }
}

fn effect(system: u8, seq: u8, table: Table, col: usize, row: usize, value: u64) -> Effect {
    Effect {
        table,
        col: col as u32,
        row: row as u32,
        system,
        seq,
        value,
    }
}

/// System 0: sparse diffusion. Reads the left neighbour and a static cell (both
/// as of the start of the tick) and rewrites about a quarter of the cells.
fn diffuse(view: &View<'_>, rows: Range<usize>, out: &mut Vec<Effect>) {
    let total = view.dyn_rows();
    let static_rows = view.statics[0].len();
    for (col, column) in view.dynamics.iter().enumerate() {
        let tuning = view.statics[col % view.statics.len()].get(rows.start % static_rows);
        for row in rows.clone() {
            let draw = view.draw(0, col, row as u64);
            if draw & 3 != 0 {
                continue;
            }
            let left = column.get((row + total - 1) % total);
            let value = mix64(column.get(row) ^ left.rotate_left(17) ^ draw ^ tuning);
            out.push(effect(0, 0, Table::Dynamic, col, row, value));
        }
    }
}

/// System 1: coupling between columns. Writes columns 1 and 3 on every eighth
/// row (the phase moves with the tick), so it collides with `diffuse` on column 1.
fn couple(view: &View<'_>, rows: Range<usize>, out: &mut Vec<Effect>) {
    for row in rows {
        if !(row as u64 + view.tick).is_multiple_of(8) {
            continue;
        }
        let a = view.dynamics[0].get(row);
        let b = view.dynamics[2].get(row);
        let draw = view.draw(1, 1, row as u64);
        out.push(effect(
            1,
            0,
            Table::Dynamic,
            1,
            row,
            mix64(a.wrapping_add(b) ^ draw),
        ));
        out.push(effect(
            1,
            1,
            Table::Dynamic,
            3,
            row,
            mix64(a ^ b.rotate_left(9) ^ draw),
        ));
    }
}

/// System 2: every `CENSUS_PERIOD` ticks, reduces a whole dynamic column in
/// parallel and stores the result in the static table. The reduction operator
/// (`wrapping_add`) is associative and commutative, so the tree shape rayon
/// picks does not change the result.
fn census(view: &View<'_>, out: &mut Vec<Effect>) {
    if !view.tick.is_multiple_of(CENSUS_PERIOD) {
        return;
    }
    let column = &view.dynamics[0];
    let sum = (0..column.len())
        .into_par_iter()
        .map(|row| mix64(column.get(row) ^ row as u64))
        .reduce(|| 0u64, u64::wrapping_add);
    let slot = view.tick / CENSUS_PERIOD;
    let static_cols = view.statics.len() as u64;
    let static_rows = view.statics[0].len() as u64;
    let col = (slot % static_cols) as usize;
    let row = (mix64(sum) % static_rows) as usize;
    out.push(effect(2, 0, Table::Static, col, row, sum));
}

/// The synthetic world plus the tick loop.
pub struct Sim {
    seed: u64,
    statics: Vec<CowColumn>,
    dynamics: Vec<CowColumn>,
}

impl Sim {
    /// Builds the world; every cell is a pure function of `(seed, table, column, row)`.
    pub fn new(seed: u64) -> Self {
        let spec = world_spec();
        let build = |cols: usize, rows: usize, stream: u64| -> Vec<CowColumn> {
            (0..cols)
                .map(|col| {
                    CowColumn::new(rows, CHUNK_ROWS, |row| {
                        rng_u64(seed, stream + col as u64, row as u64)
                    })
                })
                .collect()
        };
        Sim {
            seed,
            statics: build(spec.static_cols, spec.static_rows, INIT_STATIC_STREAM),
            dynamics: build(spec.dynamic_cols, spec.dynamic_rows, INIT_DYNAMIC_STREAM),
        }
    }

    /// Decide: runs every system over the world as it is now and returns the
    /// effects **in arrival order** (scheduling dependent). Call it inside the
    /// thread pool that should run it.
    pub fn decide(&self, tick: u64) -> Vec<Effect> {
        let view = View {
            seed: self.seed,
            tick,
            statics: &self.statics,
            dynamics: &self.dynamics,
        };
        let rows = view.dyn_rows();
        let tasks = rows.div_ceil(CHUNK_ROWS);
        let arrivals: Mutex<Vec<Vec<Effect>>> = Mutex::new(Vec::new());
        (0..tasks).into_par_iter().for_each(|task| {
            let range = task * CHUNK_ROWS..((task + 1) * CHUNK_ROWS).min(rows);
            let mut local = Vec::new();
            diffuse(&view, range.clone(), &mut local);
            couple(&view, range, &mut local);
            arrivals.lock().expect("a Decide task panicked").push(local);
        });
        let mut effects: Vec<Effect> = arrivals
            .into_inner()
            .expect("a Decide task panicked")
            .into_iter()
            .flatten()
            .collect();
        census(&view, &mut effects);
        effects
    }

    /// Decide plus the canonical sort: a pure function of the world and the tick.
    pub fn decide_canonical(&self, tick: u64) -> Vec<Effect> {
        let mut effects = self.decide(tick);
        effects.sort_unstable();
        effects
    }

    /// Apply: writes canonical effects one by one and commits the columns. When
    /// several effects hit one cell the last one (highest system) is kept.
    pub fn apply(&mut self, effects: &[Effect]) {
        for (index, eff) in effects.iter().enumerate() {
            if let Some(next) = effects.get(index + 1)
                && (next.table, next.col, next.row) == (eff.table, eff.col, eff.row)
            {
                continue;
            }
            let columns = match eff.table {
                Table::Static => &mut self.statics,
                Table::Dynamic => &mut self.dynamics,
            };
            let row = eff.row as usize;
            columns[eff.col as usize].update(
                RowSel {
                    start: row,
                    end: row + 1,
                    stride: 1,
                },
                |_, _| eff.value,
            );
        }
        for column in self.statics.iter_mut().chain(self.dynamics.iter_mut()) {
            column.end_tick();
        }
    }

    /// One whole tick.
    pub fn tick(&mut self, tick: u64) {
        let effects = self.decide_canonical(tick);
        self.apply(&effects);
    }

    /// Snapshot of every column.
    pub fn snapshot(&self) -> Vec<CowSnapshot> {
        self.statics
            .iter()
            .chain(self.dynamics.iter())
            .map(CowColumn::snapshot)
            .collect()
    }

    /// Hash of the whole world, defined exactly like P1's `World::state_hash`:
    /// the column roots, in order, under the table shapes.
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
}

/// Outcome of one run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// Worker threads the pool really had.
    pub threads: usize,
    /// State hash after the last tick.
    pub final_hash: u64,
    /// `(ticks done, state hash)` every `checkpoint_every` ticks.
    pub checkpoints: Vec<(u64, u64)>,
}

/// Runs `ticks` ticks from `seed` inside a rayon pool of `threads` workers.
/// `checkpoint_every == 0` records no checkpoints.
pub fn simulate(seed: u64, ticks: u64, threads: usize, checkpoint_every: u64) -> Run {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .expect("thread pool");
    let used = pool.current_num_threads();
    pool.install(|| {
        let mut sim = Sim::new(seed);
        let mut checkpoints = Vec::new();
        // A snapshot that stays alive across ticks forces copy-on-write copies.
        let mut held: Vec<CowSnapshot> = Vec::new();
        for tick in 0..ticks {
            sim.tick(tick);
            if tick.is_multiple_of(SNAPSHOT_PERIOD) {
                held = sim.snapshot();
            }
            let done = tick + 1;
            if checkpoint_every != 0 && done.is_multiple_of(checkpoint_every) {
                checkpoints.push((done, sim.state_hash()));
            }
        }
        drop(held);
        Run {
            threads: used,
            final_hash: sim.state_hash(),
            checkpoints,
        }
    })
}
