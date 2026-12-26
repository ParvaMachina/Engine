//! Chunked copy-on-write columns (ADR-008).
//!
//! A [`Column`] is a growable array of cells cut into fixed-size chunks
//! (`2^shift` rows, 1,024 by default). Two levels of sharing make snapshots
//! cheap:
//!
//! 1. the whole column is one `Arc`: cloning a column (taking a snapshot of a
//!    column nobody wrote to) is a single pointer copy;
//! 2. inside, every chunk is its own `Arc`: the first write after a snapshot
//!    copies the chunk *vector* (pointers only) and then only the chunks that
//!    are actually written, via `Arc::make_mut`. There is no `unsafe`.
//!
//! Each chunk caches the hash of its cells and the column caches its Merkle
//! root, both in `OnceLock`s that a write resets. Because the caches live in the
//! shared chunk, a snapshot and the live column share them too: hashing a
//! snapshot costs nothing for chunks the simulation has not touched since.
//! [`Column::root_hash_from_scratch`] ignores every cache and exists to prove
//! the incremental hash equal to the full one.
//!
//! Change tracking is a per-chunk `dirty` flag, kept beside the chunk pointers
//! (so clearing it never unshares a chunk). Consumers read
//! [`Column::dirty_chunks`] and reset with [`Column::clear_dirty`].

use std::sync::{Arc, OnceLock};

use parva_det::{ByteSink, CanonWriter, Fx};

use crate::command::{ByteReader, DecodeError};
use crate::hash::{leaf_hash, root_of_leaves};
use crate::reflect::CellValue;
use crate::visit::DynSink;

/// Default chunk size exponent: `2^10 = 1,024` rows per chunk.
pub const DEFAULT_CHUNK_SHIFT: u32 = 10;
/// Smallest accepted chunk size exponent (2 rows), used by tests.
pub const MIN_CHUNK_SHIFT: u32 = 1;
/// Largest accepted chunk size exponent (1,048,576 rows).
pub const MAX_CHUNK_SHIFT: u32 = 20;

/// A value that can live in a column.
///
/// Implemented for the fixed-width integers, `bool` and [`Fx`], and by the
/// derive for table ids. There is deliberately no implementation for `usize`,
/// `isize`, `f32` or `f64`: their width or arithmetic is platform dependent
/// (ADR-010).
pub trait Cell: Clone + Default + PartialEq + std::fmt::Debug + Send + Sync + 'static {
    /// Type name reported by reflection.
    const TYPE_NAME: &'static str;

    /// Bytes one cell holds on the heap, beside its own size: what memory
    /// accounting adds to `size_of`. Zero for every plain value.
    const HEAP_BYTES: usize = 0;

    /// Writes the cell in its canonical byte form.
    fn write_canon<S: ByteSink>(&self, writer: &mut CanonWriter<S>);

    /// Reads a cell back from the canonical form [`Cell::write_canon`] writes.
    /// Fails, never panics, on short or invalid input (saves are untrusted).
    fn read_canon(reader: &mut ByteReader<'_>) -> Result<Self, DecodeError>;

    /// The cell as a dynamic value, for reflection (queries, diffs).
    fn to_value(&self) -> CellValue;
}

macro_rules! impl_cell {
    ($($ty:ty => $write:ident, $read:ident, $value:expr),* $(,)?) => {
        $(
            impl Cell for $ty {
                const TYPE_NAME: &'static str = stringify!($ty);

                fn write_canon<S: ByteSink>(&self, writer: &mut CanonWriter<S>) {
                    writer.$write(*self);
                }

                fn read_canon(reader: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
                    reader.$read()
                }

                fn to_value(&self) -> CellValue {
                    let to_value: fn(&$ty) -> CellValue = $value;
                    to_value(self)
                }
            }
        )*
    };
}

impl_cell! {
    u8 => write_u8, read_u8, |cell| CellValue::Unsigned(u64::from(*cell)),
    u16 => write_u16, read_u16, |cell| CellValue::Unsigned(u64::from(*cell)),
    u32 => write_u32, read_u32, |cell| CellValue::Unsigned(u64::from(*cell)),
    u64 => write_u64, read_u64, |cell| CellValue::Unsigned(*cell),
    i32 => write_i32, read_i32, |cell| CellValue::Signed(i64::from(*cell)),
    i64 => write_i64, read_i64, |cell| CellValue::Signed(*cell),
    bool => write_bool, read_bool, |cell| CellValue::Bool(*cell),
    Fx => write_fx, read_fx, |cell| CellValue::Fx(*cell),
}

/// Type-erased, read-only view of a column, used by visitors.
pub trait AnyColumn {
    /// Number of rows.
    fn len(&self) -> usize;
    /// Whether the column has no rows.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Rows per chunk (the last chunk may hold fewer).
    fn chunk_rows(&self) -> usize;
    /// Number of chunks.
    fn chunk_count(&self) -> usize;
    /// Writes the canonical bytes of one chunk's cells.
    fn write_chunk(&self, chunk: usize, out: &mut dyn ByteSink);
    /// Hash of one chunk, from the cache when valid.
    fn chunk_hash(&self, chunk: usize) -> u64;
    /// Merkle root of the column, from the caches when valid.
    fn root_hash(&self) -> u64;
    /// Merkle root recomputed from the cells, ignoring every cache.
    fn root_hash_from_scratch(&self) -> u64;
    /// The cell at `row` as a dynamic value; `None` past the last row.
    fn cell_value(&self, row: usize) -> Option<CellValue>;
    /// Whether chunk `chunk` was written since the dirty flags were last cleared.
    fn is_dirty(&self, chunk: usize) -> bool;
    /// Address of the column's storage: equal for two columns exactly when one is
    /// a pointer copy of the other that no write has separated. An identity to
    /// compare, never a pointer to follow.
    fn storage_addr(&self) -> usize;
    /// Address of chunk `chunk`'s allocation (`0` past the last chunk): equal
    /// for two chunks exactly when they are the same allocation, that is, when
    /// no write has separated them. Same contract as [`AnyColumn::storage_addr`].
    fn chunk_addr(&self, chunk: usize) -> usize;
    /// Bytes chunk `chunk` holds (`0` past the last chunk): the room its
    /// cells are allocated in, and what the cells keep on the heap.
    fn chunk_bytes(&self, chunk: usize) -> usize;
    /// Bytes the cells of the column take, counted from their number and not
    /// from the room set aside for them: what memory accounting reports.
    /// Unlike [`AnyColumn::chunk_bytes`] it depends on the content of the
    /// column alone, so equal columns give equal counts however they were built.
    fn data_bytes(&self) -> u64;
}

#[derive(Debug)]
struct Chunk<T: Cell> {
    cells: Vec<T>,
    hash: OnceLock<u64>,
}

impl<T: Cell> Chunk<T> {
    fn new(cells: Vec<T>) -> Self {
        Chunk {
            cells,
            hash: OnceLock::new(),
        }
    }

    fn hash(&self) -> u64 {
        *self.hash.get_or_init(|| leaf_hash(&self.cells))
    }
}

impl<T: Cell> Clone for Chunk<T> {
    /// A copy starts without a cached hash: it is about to be written.
    fn clone(&self) -> Self {
        Chunk::new(self.cells.clone())
    }
}

#[derive(Debug)]
struct Inner<T: Cell> {
    shift: u32,
    len: usize,
    chunks: Vec<Arc<Chunk<T>>>,
    dirty: Vec<bool>,
    root: OnceLock<u64>,
}

impl<T: Cell> Clone for Inner<T> {
    fn clone(&self) -> Self {
        Inner {
            shift: self.shift,
            len: self.len,
            chunks: self.chunks.clone(),
            dirty: self.dirty.clone(),
            root: OnceLock::new(),
        }
    }
}

impl<T: Cell> Inner<T> {
    fn rows_per_chunk(&self) -> usize {
        1usize << self.shift
    }

    fn root_hash(&self) -> u64 {
        *self.root.get_or_init(|| {
            root_of_leaves(
                self.len,
                self.rows_per_chunk(),
                self.chunks.iter().map(|chunk| chunk.hash()),
            )
        })
    }

    fn root_hash_from_scratch(&self) -> u64 {
        root_of_leaves(
            self.len,
            self.rows_per_chunk(),
            self.chunks.iter().map(|chunk| leaf_hash(&chunk.cells)),
        )
    }
}

/// Chunked copy-on-write column. See the [module docs](self).
///
/// `Clone` is a pointer copy and is how snapshots of a column are taken.
#[derive(Debug)]
pub struct Column<T: Cell> {
    inner: Arc<Inner<T>>,
}

impl<T: Cell> Clone for Column<T> {
    fn clone(&self) -> Self {
        Column {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T: Cell> Default for Column<T> {
    fn default() -> Self {
        Column::new()
    }
}

/// Two columns are equal when they hold the same cells in the same order,
/// whatever their chunking or sharing.
impl<T: Cell> PartialEq for Column<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl<T: Cell> FromIterator<T> for Column<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Column::from_cells(DEFAULT_CHUNK_SHIFT, iter)
    }
}

impl<T: Cell> Column<T> {
    /// Empty column with the default chunk size.
    pub fn new() -> Self {
        Column::from_cells(DEFAULT_CHUNK_SHIFT, std::iter::empty())
    }

    /// Empty column with `2^shift` rows per chunk. `shift` is clamped to
    /// [`MIN_CHUNK_SHIFT`]`..=`[`MAX_CHUNK_SHIFT`].
    pub fn with_chunk_shift(shift: u32) -> Self {
        Column::from_cells(shift, std::iter::empty())
    }

    /// Column holding `cells`, with `2^shift` rows per chunk (`shift` clamped
    /// as in [`Column::with_chunk_shift`]). Every chunk starts dirty.
    pub fn from_cells(shift: u32, cells: impl IntoIterator<Item = T>) -> Self {
        let shift = shift.clamp(MIN_CHUNK_SHIFT, MAX_CHUNK_SHIFT);
        let rows = 1usize << shift;
        let mut chunks = Vec::new();
        let mut current = Vec::with_capacity(rows);
        let mut len = 0usize;
        for cell in cells {
            current.push(cell);
            len += 1;
            if current.len() == rows {
                let full = std::mem::replace(&mut current, Vec::with_capacity(rows));
                chunks.push(Arc::new(Chunk::new(full)));
            }
        }
        if !current.is_empty() {
            chunks.push(Arc::new(Chunk::new(current)));
        }
        let dirty = vec![true; chunks.len()];
        Column {
            inner: Arc::new(Inner {
                shift,
                len,
                chunks,
                dirty,
                root: OnceLock::new(),
            }),
        }
    }

    /// Number of rows.
    pub fn len(&self) -> usize {
        self.inner.len
    }

    /// Whether the column has no rows.
    pub fn is_empty(&self) -> bool {
        self.inner.len == 0
    }

    /// Rows per chunk.
    pub fn chunk_rows(&self) -> usize {
        self.inner.rows_per_chunk()
    }

    /// Number of chunks.
    pub fn chunk_count(&self) -> usize {
        self.inner.chunks.len()
    }

    /// The cell at `row`.
    pub fn get(&self, row: usize) -> Option<&T> {
        let inner = &*self.inner;
        inner
            .chunks
            .get(row >> inner.shift)?
            .cells
            .get(row & (inner.rows_per_chunk() - 1))
    }

    /// Unshares the column and resets its root cache for a write.
    fn writable(&mut self) -> &mut Inner<T> {
        let inner = Arc::make_mut(&mut self.inner);
        inner.root = OnceLock::new();
        inner
    }

    /// Mutable access to the cell at `row`. Copies the chunk if a snapshot
    /// still shares it, marks it dirty and drops its cached hash.
    pub fn get_mut(&mut self, row: usize) -> Option<&mut T> {
        if row >= self.inner.len {
            return None;
        }
        let inner = self.writable();
        let chunk_index = row >> inner.shift;
        let offset = row & (inner.rows_per_chunk() - 1);
        inner.dirty[chunk_index] = true;
        let chunk = Arc::make_mut(&mut inner.chunks[chunk_index]);
        chunk.hash = OnceLock::new();
        chunk.cells.get_mut(offset)
    }

    /// Replaces the cell at `row`; `false` when `row` is out of range.
    pub fn set(&mut self, row: usize, value: T) -> bool {
        match self.get_mut(row) {
            Some(cell) => {
                *cell = value;
                true
            }
            None => false,
        }
    }

    /// Applies `change` to the cell at `row`; `false` when out of range.
    pub fn update(&mut self, row: usize, change: impl FnOnce(&mut T)) -> bool {
        match self.get_mut(row) {
            Some(cell) => {
                change(cell);
                true
            }
            None => false,
        }
    }

    /// Applies `change` to the cell of every row of `rows`, in the order
    /// given: the state [`Column::update`] called for each leaves, and the same
    /// chunks unshared and dirty, but a chunk is prepared once for each run of
    /// rows that fall into it instead of once a row. The write path for many
    /// cells of one column; ascending rows are the cheapest. A row past the
    /// last one is skipped.
    pub fn update_rows(&mut self, rows: &[usize], mut change: impl FnMut(usize, &mut T)) {
        let len = self.inner.len;
        if !rows.iter().any(|row| *row < len) {
            return;
        }
        let inner = self.writable();
        let shift = inner.shift;
        let mask = inner.rows_per_chunk() - 1;
        for run in rows.chunk_by(|a, b| a >> shift == b >> shift) {
            if !run.iter().any(|row| *row < len) {
                continue;
            }
            let index = run[0] >> shift;
            inner.dirty[index] = true;
            let chunk = Arc::make_mut(&mut inner.chunks[index]);
            chunk.hash = OnceLock::new();
            for &row in run {
                if let Some(cell) = chunk.cells.get_mut(row & mask) {
                    change(row, cell);
                }
            }
        }
    }

    /// Appends a row.
    pub fn push(&mut self, value: T) {
        let inner = self.writable();
        let rows = inner.rows_per_chunk();
        let last = inner.chunks.len().checked_sub(1);
        match last {
            Some(index) if inner.chunks[index].cells.len() < rows => {
                inner.dirty[index] = true;
                let chunk = Arc::make_mut(&mut inner.chunks[index]);
                chunk.hash = OnceLock::new();
                chunk.cells.push(value);
            }
            _ => {
                let mut cells = Vec::with_capacity(rows);
                cells.push(value);
                inner.chunks.push(Arc::new(Chunk::new(cells)));
                inner.dirty.push(true);
            }
        }
        inner.len += 1;
    }

    /// All cells in row order.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.inner
            .chunks
            .iter()
            .flat_map(|chunk| chunk.cells.iter())
    }

    /// The cells of chunk `index`.
    pub fn chunk(&self, index: usize) -> Option<&[T]> {
        self.inner.chunks.get(index).map(|chunk| &chunk.cells[..])
    }

    /// Every chunk as a slice, in order. The hot-loop read path.
    pub fn chunks(&self) -> impl Iterator<Item = &[T]> {
        self.inner.chunks.iter().map(|chunk| &chunk.cells[..])
    }

    /// Every chunk as a mutable slice, in order. The hot-loop write path.
    ///
    /// The dirty flags of every chunk and the column's root hash cache are
    /// reset up front, whether or not the caller writes. Each chunk itself is
    /// unshared and loses its cached hash lazily, when the iterator reaches it,
    /// so chunks that are never visited stay shared with snapshots. Use
    /// [`Column::chunk_mut`] when only some chunks change.
    pub fn chunks_mut(&mut self) -> impl Iterator<Item = &mut [T]> {
        let inner = self.writable();
        inner.dirty.fill(true);
        inner.chunks.iter_mut().map(|chunk| {
            let chunk = Arc::make_mut(chunk);
            chunk.hash = OnceLock::new();
            &mut chunk.cells[..]
        })
    }

    /// One chunk as a mutable slice (unshared, dirty, hash dropped).
    pub fn chunk_mut(&mut self, index: usize) -> Option<&mut [T]> {
        if index >= self.inner.chunks.len() {
            return None;
        }
        let inner = self.writable();
        inner.dirty[index] = true;
        let chunk = Arc::make_mut(&mut inner.chunks[index]);
        chunk.hash = OnceLock::new();
        Some(&mut chunk.cells[..])
    }

    /// Copies the cells into a `Vec`.
    pub fn to_vec(&self) -> Vec<T> {
        self.iter().cloned().collect()
    }

    /// Whether chunk `index` was written since the last [`Column::clear_dirty`].
    pub fn is_dirty(&self, index: usize) -> bool {
        self.inner.dirty.get(index).copied().unwrap_or(false)
    }

    /// Indexes of the chunks written since the last [`Column::clear_dirty`].
    pub fn dirty_chunks(&self) -> impl Iterator<Item = usize> {
        self.inner
            .dirty
            .iter()
            .enumerate()
            .filter_map(|(index, dirty)| dirty.then_some(index))
    }

    /// Resets every dirty flag. Does not copy any chunk.
    pub fn clear_dirty(&mut self) {
        if self.inner.dirty.iter().any(|dirty| *dirty) {
            // The root cache is still valid: flags are not part of the state.
            let root = self.inner.root.get().copied();
            let inner = Arc::make_mut(&mut self.inner);
            inner.dirty.fill(false);
            if let Some(root) = root {
                inner.root = OnceLock::from(root);
            }
        }
    }

    /// Whether `self` and `other` are the very same storage (no write has
    /// separated them since one was cloned from the other).
    pub fn shares_storage(&self, other: &Column<T>) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Whether chunk `index` is the same allocation in both columns.
    pub fn shares_chunk(&self, other: &Column<T>, index: usize) -> bool {
        match (self.inner.chunks.get(index), other.inner.chunks.get(index)) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Merkle root of the column, reusing cached chunk hashes.
    pub fn root_hash(&self) -> u64 {
        self.inner.root_hash()
    }

    /// Merkle root recomputed from the cells, ignoring every cache.
    pub fn root_hash_from_scratch(&self) -> u64 {
        self.inner.root_hash_from_scratch()
    }

    /// Hash of chunk `index`, reusing its cache.
    pub fn chunk_hash(&self, index: usize) -> Option<u64> {
        self.inner.chunks.get(index).map(|chunk| chunk.hash())
    }
}

impl<T: Cell> AnyColumn for Column<T> {
    fn len(&self) -> usize {
        Column::len(self)
    }

    fn chunk_rows(&self) -> usize {
        Column::chunk_rows(self)
    }

    fn chunk_count(&self) -> usize {
        Column::chunk_count(self)
    }

    fn write_chunk(&self, chunk: usize, out: &mut dyn ByteSink) {
        if let Some(cells) = self.chunk(chunk) {
            let mut writer = CanonWriter::new(DynSink(out));
            for cell in cells {
                cell.write_canon(&mut writer);
            }
        }
    }

    fn chunk_hash(&self, chunk: usize) -> u64 {
        Column::chunk_hash(self, chunk).unwrap_or(0)
    }

    fn root_hash(&self) -> u64 {
        Column::root_hash(self)
    }

    fn root_hash_from_scratch(&self) -> u64 {
        Column::root_hash_from_scratch(self)
    }

    fn cell_value(&self, row: usize) -> Option<CellValue> {
        self.get(row).map(Cell::to_value)
    }

    fn is_dirty(&self, chunk: usize) -> bool {
        Column::is_dirty(self, chunk)
    }

    fn storage_addr(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    fn chunk_addr(&self, chunk: usize) -> usize {
        self.inner
            .chunks
            .get(chunk)
            .map_or(0, |chunk| Arc::as_ptr(chunk) as usize)
    }

    fn chunk_bytes(&self, chunk: usize) -> usize {
        self.inner.chunks.get(chunk).map_or(0, |chunk| {
            chunk.cells.capacity() * std::mem::size_of::<T>() + chunk.cells.len() * T::HEAP_BYTES
        })
    }

    fn data_bytes(&self) -> u64 {
        (Column::len(self) * (std::mem::size_of::<T>() + T::HEAP_BYTES)) as u64
    }
}

/// Write access to the cells of a table column that cannot change its length.
///
/// A table keeps every column the same length as its arena's slot count, and
/// only its generated `insert` may grow them. Handing out `&mut Column` would
/// expose [`Column::push`] and break that invariant, so the generated
/// `<field>_column_mut` returns this view instead: reads, cell writes and
/// chunk-wise writes, no `push`.
#[derive(Debug)]
pub struct ColumnWriter<'a, T: Cell> {
    column: &'a mut Column<T>,
}

impl<'a, T: Cell> ColumnWriter<'a, T> {
    /// Wraps `column` for length-preserving writes.
    pub fn new(column: &'a mut Column<T>) -> Self {
        ColumnWriter { column }
    }

    /// Number of rows.
    pub fn len(&self) -> usize {
        self.column.len()
    }

    /// Whether the column has no rows.
    pub fn is_empty(&self) -> bool {
        self.column.is_empty()
    }

    /// Number of chunks.
    pub fn chunk_count(&self) -> usize {
        self.column.chunk_count()
    }

    /// The cell at `row`.
    pub fn get(&self, row: usize) -> Option<&T> {
        self.column.get(row)
    }

    /// See [`Column::get_mut`].
    pub fn get_mut(&mut self, row: usize) -> Option<&mut T> {
        self.column.get_mut(row)
    }

    /// See [`Column::set`].
    pub fn set(&mut self, row: usize, value: T) -> bool {
        self.column.set(row, value)
    }

    /// See [`Column::update`].
    pub fn update(&mut self, row: usize, change: impl FnOnce(&mut T)) -> bool {
        self.column.update(row, change)
    }

    /// See [`Column::update_rows`].
    pub fn update_rows(&mut self, rows: &[usize], change: impl FnMut(usize, &mut T)) {
        self.column.update_rows(rows, change);
    }

    /// See [`Column::chunk_mut`].
    pub fn chunk_mut(&mut self, index: usize) -> Option<&mut [T]> {
        self.column.chunk_mut(index)
    }

    /// See [`Column::chunks_mut`].
    pub fn chunks_mut(&mut self) -> impl Iterator<Item = &mut [T]> {
        self.column.chunks_mut()
    }
}
