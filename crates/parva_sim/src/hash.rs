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

use parva_det::{CanonWriter, StableHasher};

use crate::column::{AnyColumn, Cell};
use crate::reflect::ColumnMeta;
use crate::visit::TableVisitor;

const TAG_COLUMN: u8 = 0x43;
const TAG_SCALAR: u8 = 0x53;

/// Hash of the canonical bytes of `cells`.
pub(crate) fn leaf_hash<T: Cell>(cells: &[T]) -> u64 {
    let mut writer = CanonWriter::new(StableHasher::new());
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
