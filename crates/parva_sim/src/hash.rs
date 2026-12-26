//! Merkle hashing of the simulation state (chunk -> column -> table -> world).
//!
//! Definitions, all over canonical bytes ([`parva_det::CanonWriter`]) and the
//! platform-independent [`parva_det::StableHasher`]:
//!
//! - **chunk leaf** = hash of the canonical bytes of the chunk's cells;
//! - **column root** = hash of `(row count, rows per chunk, leaf_0, leaf_1, ..)`;
//! - **table hash** = hash of `(table name, then per canonical column its name
//!   and root, per scalar its name and value)`, in the order the table's
//!   canonical visitor reports them;
//! - **world hash** = hash of `(table count, then per table, in name order, its
//!   name and table hash)`.
//!
//! The incremental path reuses cached leaves and roots; the `*_from_scratch`
//! path recomputes everything. Both give the same value by construction, and
//! the property tests assert it.

use parva_det::{ByteSink, CanonWriter, StableHasher};

use crate::column::{AnyColumn, Cell};
use crate::reflect::ColumnMeta;
use crate::visit::TableVisitor;

const TAG_COLUMN: u8 = 0x43;
const TAG_SCALAR: u8 = 0x53;

/// Bytes [`Gathered`] holds before it hands them to the hasher.
const GATHERED_BYTES: usize = 1024;

/// Gathers the few bytes of one cell after another and feeds the hasher in
/// blocks. The hash is the one of the same bytes fed one by one (the hasher is
/// a stream); only the cost a cell pays is smaller.
struct Gathered {
    hasher: StableHasher,
    bytes: [u8; GATHERED_BYTES],
    len: usize,
}

impl Gathered {
    fn new() -> Self {
        Gathered {
            hasher: StableHasher::new(),
            bytes: [0; GATHERED_BYTES],
            len: 0,
        }
    }

    fn flush(&mut self) {
        self.hasher.write(&self.bytes[..self.len]);
        self.len = 0;
    }

    fn finish(mut self) -> u64 {
        self.flush();
        self.hasher.finish()
    }
}

impl ByteSink for Gathered {
    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        if bytes.len() > GATHERED_BYTES - self.len {
            self.flush();
            if bytes.len() > GATHERED_BYTES {
                self.hasher.write(bytes);
                return;
            }
        }
        self.bytes[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
    }
}

/// Hash of the canonical bytes of `cells`.
pub(crate) fn leaf_hash<T: Cell>(cells: &[T]) -> u64 {
    let mut writer = CanonWriter::new(Gathered::new());
    for cell in cells {
        cell.write_canon(&mut writer);
    }
    writer.into_inner().finish()
}

/// Column root from its leaf hashes.
pub(crate) fn root_of_leaves(
    len: usize,
    rows_per_chunk: usize,
    leaves: impl Iterator<Item = u64>,
) -> u64 {
    let mut writer = CanonWriter::new(StableHasher::new());
    writer.write_len(len).write_len(rows_per_chunk);
    for leaf in leaves {
        writer.write_u64(leaf);
    }
    writer.into_inner().finish()
}

/// Visitor that folds a table's canonical state into its table hash.
pub struct HashVisitor {
    writer: CanonWriter<StableHasher>,
    from_scratch: bool,
}

impl HashVisitor {
    /// Hash accumulator for the table called `table_name`. With `from_scratch`
    /// every column root is recomputed instead of read from the caches.
    pub fn new(table_name: &str, from_scratch: bool) -> Self {
        let mut writer = CanonWriter::new(StableHasher::new());
        writer.write_str(table_name);
        HashVisitor {
            writer,
            from_scratch,
        }
    }

    /// The table hash.
    pub fn finish(self) -> u64 {
        self.writer.into_inner().finish()
    }
}

impl TableVisitor for HashVisitor {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        let root = if self.from_scratch {
            column.root_hash_from_scratch()
        } else {
            column.root_hash()
        };
        self.writer
            .write_u8(TAG_COLUMN)
            .write_str(meta.name)
            .write_u64(root);
    }

    fn scalar(&mut self, name: &'static str, value: u64) {
        self.writer
            .write_u8(TAG_SCALAR)
            .write_str(name)
            .write_u64(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{ByteReader, DecodeError};
    use crate::reflect::CellValue;
    use parva_det::Fx;

    /// The hash of the canonical bytes, collected in one buffer first.
    fn of_all_bytes<T: Cell>(cells: &[T]) -> u64 {
        let mut writer = CanonWriter::new_vec();
        for cell in cells {
            cell.write_canon(&mut writer);
        }
        parva_det::hash_bytes(writer.as_bytes())
    }

    /// A cell of `0` bytes or more, to cross the gathering buffer anywhere.
    #[derive(Clone, Debug, Default, PartialEq)]
    struct Blob(Vec<u8>);

    impl Cell for Blob {
        const TYPE_NAME: &'static str = "Blob";

        fn write_canon<S: ByteSink>(&self, writer: &mut CanonWriter<S>) {
            writer.write_raw(&self.0);
        }

        fn read_canon(_: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
            Ok(Blob::default())
        }

        fn to_value(&self) -> CellValue {
            CellValue::Unsigned(0)
        }
    }

    fn check<T: Cell>(cell: impl Fn(u32) -> T) {
        // Lengths around one and two buffers for every cell width.
        for len in [
            0u32, 1, 31, 32, 33, 127, 128, 129, 255, 256, 257, 511, 512, 513, 1023, 1024, 1025,
            2048, 2049,
        ] {
            let cells: Vec<T> = (0..len).map(&cell).collect();
            assert_eq!(leaf_hash(&cells), of_all_bytes(&cells), "{len} cells");
        }
    }

    #[test]
    fn a_leaf_is_the_hash_of_its_canonical_bytes() {
        let mix = |i: u32| u64::from(i).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        check(|i| mix(i) as u8);
        check(|i| mix(i) as u16);
        check(|i| mix(i) as u32);
        check(mix);
        check(|i| mix(i) as i64);
        check(|i| i % 3 == 0);
        check(|i| Fx::from_raw(mix(i) as i64));
    }

    #[test]
    fn bytes_that_do_not_fit_the_buffer_are_hashed_in_their_place() {
        let lengths = [
            0,
            7,
            GATHERED_BYTES - 1,
            1,
            1,
            GATHERED_BYTES,
            3,
            GATHERED_BYTES + 1,
            5000,
            9,
        ];
        let cells: Vec<Blob> = (0u8..)
            .zip(lengths)
            .map(|(mark, len)| Blob(vec![mark; len]))
            .collect();
        for end in 0..=cells.len() {
            assert_eq!(leaf_hash(&cells[..end]), of_all_bytes(&cells[..end]));
        }
    }
}
