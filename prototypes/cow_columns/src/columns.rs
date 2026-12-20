//! Three interchangeable column storages behind one trait.
//!
//! All columns hold `u64` cells and share the same state-hash definition, so
//! the three implementations can be compared cell by cell and hash by hash.
//!
//! Hash definition (identical for every implementation):
//! - the column is cut into leaves of `chunk_rows` rows (the last one may be
//!   shorter);
//! - `leaf = hash_bytes(little-endian bytes of the leaf's cells)`;
//! - `root = hash_bytes(canonical(len, chunk_rows, leaf_0, leaf_1, ...))`.
//!
//! [`VecColumn`] and [`DoubleBufferColumn`] are the baselines: they rehash every
//! leaf on every call. [`CowColumn`] keeps a leaf-hash cache and invalidates a
//! leaf only when its chunk is written, which is the incremental part.

use std::sync::Arc;

use parva_det::{CanonWriter, hash_bytes};

/// Rows selected by an `update`: `start`, `start + stride`, ... below `end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowSel {
    /// First selected row.
    pub start: usize,
    /// Exclusive upper bound.
    pub end: usize,
    /// Distance between selected rows, at least 1.
    pub stride: usize,
}

impl RowSel {
    /// Every row of a column with `len` rows.
    pub fn all(len: usize) -> Self {
        RowSel {
            start: 0,
            end: len,
            stride: 1,
        }
    }

    /// Number of selected rows.
    pub fn count(&self) -> usize {
        if self.start >= self.end {
            0
        } else {
            (self.end - self.start).div_ceil(self.stride)
        }
    }
}

/// A single column of `u64` cells.
///
/// Contract shared by all implementations: within one tick every cell is
/// updated at most once, `update` reads the value the cell had when the tick
/// began, and `get`/`snapshot`/`root_hash` are called between ticks (after
/// `end_tick`).
pub trait Column: Sized {
    /// Immutable point-in-time copy of the column.
    type Snapshot;

    /// Short name used in reports.
    const NAME: &'static str;

    /// Builds a column of `len` rows; cell `i` starts as `init(i)`.
    fn new(len: usize, chunk_rows: usize, init: impl FnMut(usize) -> u64) -> Self;

    /// Number of rows.
    fn len(&self) -> usize;

    /// Whether the column has no rows.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Value of `row`.
    fn get(&self, row: usize) -> u64;

    /// Replaces the selected cells with `f(row, old_value)`.
    fn update(&mut self, sel: RowSel, f: impl FnMut(usize, u64) -> u64);

    /// Commits the tick's writes.
    fn end_tick(&mut self);

    /// Takes a snapshot that later writes do not affect.
    fn snapshot(&self) -> Self::Snapshot;

    /// Value of `row` in `snapshot`.
    fn snapshot_get(snapshot: &Self::Snapshot, row: usize) -> u64;

    /// Merkle root of the column (see the module docs).
    fn root_hash(&mut self) -> u64;

    /// How many leaves were rehashed so far (cumulative).
    fn leaves_rehashed(&self) -> u64;

    /// Number of hash leaves of the column.
    fn leaf_count(&self) -> usize;
}

fn leaf_count_for(len: usize, chunk_rows: usize) -> usize {
    len.div_ceil(chunk_rows)
}

fn hash_leaf(cells: &[u64], buf: &mut Vec<u8>) -> u64 {
    buf.clear();
    for cell in cells {
        buf.extend_from_slice(&cell.to_le_bytes());
    }
    hash_bytes(buf)
}

fn merkle_root(len: usize, chunk_rows: usize, leaves: &[u64]) -> u64 {
    let mut writer = CanonWriter::new_vec();
    writer.write_len(len).write_len(chunk_rows);
    for leaf in leaves {
        writer.write_u64(*leaf);
    }
    hash_bytes(writer.as_bytes())
}

/// Rehashes every leaf of a flat cell slice. Used by the two baselines.
fn full_root(cells: &[u64], chunk_rows: usize, rehashed: &mut u64) -> u64 {
    let mut buf = Vec::with_capacity(chunk_rows * 8);
    let leaves: Vec<u64> = cells
        .chunks(chunk_rows)
        .map(|chunk| hash_leaf(chunk, &mut buf))
        .collect();
    *rehashed += leaves.len() as u64;
    merkle_root(cells.len(), chunk_rows, &leaves)
}

fn update_flat(read: &[u64], write: &mut [u64], sel: RowSel, mut f: impl FnMut(usize, u64) -> u64) {
    let mut row = sel.start;
    while row < sel.end {
        write[row] = f(row, read[row]);
        row += sel.stride;
    }
}

/// Baseline: one contiguous `Vec`. Snapshot is a full clone.
pub struct VecColumn {
    cells: Vec<u64>,
    chunk_rows: usize,
    rehashed: u64,
}

impl Column for VecColumn {
    type Snapshot = Vec<u64>;
    const NAME: &'static str = "vec";

    fn new(len: usize, chunk_rows: usize, init: impl FnMut(usize) -> u64) -> Self {
        VecColumn {
            cells: (0..len).map(init).collect(),
            chunk_rows,
            rehashed: 0,
        }
    }

    fn len(&self) -> usize {
        self.cells.len()
    }

    fn get(&self, row: usize) -> u64 {
        self.cells[row]
    }

    fn update(&mut self, sel: RowSel, mut f: impl FnMut(usize, u64) -> u64) {
        let mut row = sel.start;
        while row < sel.end {
            self.cells[row] = f(row, self.cells[row]);
            row += sel.stride;
        }
    }

    fn end_tick(&mut self) {}

    fn snapshot(&self) -> Vec<u64> {
        self.cells.clone()
    }

    fn snapshot_get(snapshot: &Vec<u64>, row: usize) -> u64 {
        snapshot[row]
    }

    fn root_hash(&mut self) -> u64 {
        full_root(&self.cells, self.chunk_rows, &mut self.rehashed)
    }

    fn leaves_rehashed(&self) -> u64 {
        self.rehashed
    }

    fn leaf_count(&self) -> usize {
        leaf_count_for(self.cells.len(), self.chunk_rows)
    }
}

/// Double buffer: reads come from `front`, writes go to `back`; `end_tick`
/// swaps them and copies only the written selections into the new `back`
/// (sparse sync), so unwritten rows cost nothing. Snapshot clones `front`.
pub struct DoubleBufferColumn {
    front: Vec<u64>,
    back: Vec<u64>,
    written: Vec<RowSel>,
    chunk_rows: usize,
    rehashed: u64,
}

impl Column for DoubleBufferColumn {
    type Snapshot = Vec<u64>;
    const NAME: &'static str = "double_buffer";

    fn new(len: usize, chunk_rows: usize, init: impl FnMut(usize) -> u64) -> Self {
        let front: Vec<u64> = (0..len).map(init).collect();
        DoubleBufferColumn {
            back: front.clone(),
            front,
            written: Vec::new(),
            chunk_rows,
            rehashed: 0,
        }
    }

    fn len(&self) -> usize {
        self.front.len()
    }

    fn get(&self, row: usize) -> u64 {
        self.front[row]
    }

    fn update(&mut self, sel: RowSel, f: impl FnMut(usize, u64) -> u64) {
        update_flat(&self.front, &mut self.back, sel, f);
        self.written.push(sel);
    }

    fn end_tick(&mut self) {
        std::mem::swap(&mut self.front, &mut self.back);
        for sel in self.written.drain(..) {
            if sel.stride == 1 {
                self.back[sel.start..sel.end].copy_from_slice(&self.front[sel.start..sel.end]);
            } else {
                let mut row = sel.start;
                while row < sel.end {
                    self.back[row] = self.front[row];
                    row += sel.stride;
                }
            }
        }
    }

    fn snapshot(&self) -> Vec<u64> {
        self.front.clone()
    }

    fn snapshot_get(snapshot: &Vec<u64>, row: usize) -> u64 {
        snapshot[row]
    }

    fn root_hash(&mut self) -> u64 {
        full_root(&self.front, self.chunk_rows, &mut self.rehashed)
    }

    fn leaves_rehashed(&self) -> u64 {
        self.rehashed
    }

    fn leaf_count(&self) -> usize {
        leaf_count_for(self.front.len(), self.chunk_rows)
    }
}

/// Snapshot of a [`CowColumn`]: shared chunk pointers, no cell copied.
pub struct CowSnapshot {
    chunks: Vec<Arc<[u64]>>,
    chunk_rows: usize,
}

/// Chunked copy-on-write column. Each chunk is an `Arc<[u64]>`; a snapshot
/// clones the pointers, and the first write to a chunk that a snapshot still
/// shares copies that chunk. Leaf hashes are cached and invalidated per chunk.
pub struct CowColumn {
    chunks: Vec<Arc<[u64]>>,
    leaf_hashes: Vec<u64>,
    leaf_dirty: Vec<bool>,
    len: usize,
    chunk_rows: usize,
    rehashed: u64,
}

impl Column for CowColumn {
    type Snapshot = CowSnapshot;
    const NAME: &'static str = "cow";

    fn new(len: usize, chunk_rows: usize, mut init: impl FnMut(usize) -> u64) -> Self {
        let leaves = leaf_count_for(len, chunk_rows);
        let chunks = (0..leaves)
            .map(|index| {
                let start = index * chunk_rows;
                let end = (start + chunk_rows).min(len);
                (start..end).map(&mut init).collect::<Arc<[u64]>>()
            })
            .collect();
        CowColumn {
            chunks,
            leaf_hashes: vec![0; leaves],
            leaf_dirty: vec![true; leaves],
            len,
            chunk_rows,
            rehashed: 0,
        }
    }

    fn len(&self) -> usize {
        self.len
    }

    fn get(&self, row: usize) -> u64 {
        self.chunks[row / self.chunk_rows][row % self.chunk_rows]
    }

    fn update(&mut self, sel: RowSel, mut f: impl FnMut(usize, u64) -> u64) {
        let mut row = sel.start;
        while row < sel.end {
            let index = row / self.chunk_rows;
            let base = index * self.chunk_rows;
            let stop = (base + self.chunk_rows).min(sel.end);
            let chunk = &mut self.chunks[index];
            // Copy-on-write: unshare the chunk if a snapshot still holds it.
            if Arc::get_mut(chunk).is_none() {
                *chunk = Arc::from(&chunk[..]);
            }
            let cells = Arc::get_mut(chunk).expect("chunk was just unshared");
            self.leaf_dirty[index] = true;
            while row < stop {
                let slot = &mut cells[row - base];
                *slot = f(row, *slot);
                row += sel.stride;
            }
        }
    }

    fn end_tick(&mut self) {}

    fn snapshot(&self) -> CowSnapshot {
        CowSnapshot {
            chunks: self.chunks.clone(),
            chunk_rows: self.chunk_rows,
        }
    }

    fn snapshot_get(snapshot: &CowSnapshot, row: usize) -> u64 {
        snapshot.chunks[row / snapshot.chunk_rows][row % snapshot.chunk_rows]
    }

    fn root_hash(&mut self) -> u64 {
        let mut buf = Vec::with_capacity(self.chunk_rows * 8);
        for index in 0..self.chunks.len() {
            if self.leaf_dirty[index] {
                self.leaf_hashes[index] = hash_leaf(&self.chunks[index], &mut buf);
                self.leaf_dirty[index] = false;
                self.rehashed += 1;
            }
        }
        merkle_root(self.len, self.chunk_rows, &self.leaf_hashes)
    }

    fn leaves_rehashed(&self) -> u64 {
        self.rehashed
    }

    fn leaf_count(&self) -> usize {
        self.chunks.len()
    }
}
