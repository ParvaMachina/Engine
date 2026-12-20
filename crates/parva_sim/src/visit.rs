//! The canonical visitor.
//!
//! A table exposes its canonical state exactly once, through
//! [`Table::visit`](crate::Table::visit): every canonical column, then the
//! scalars that complete the state. Saves and hashes are both built on that
//! single traversal, so a column can never be saved but not hashed or the other
//! way round:
//!
//! - [`HashVisitor`](crate::hash::HashVisitor) folds it into a Merkle hash;
//! - [`CanonDump`] writes it as canonical bytes (what the save format uses).

use parva_det::{ByteSink, CanonWriter};

use crate::column::AnyColumn;
use crate::reflect::ColumnMeta;
use crate::table::Table;

/// Receives the canonical state of one table.
pub trait TableVisitor {
    /// A canonical column.
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn);

    /// A scalar that is part of the state (for example the arena's free-list head).
    fn scalar(&mut self, name: &'static str, value: u64);
}

/// Adapter that lets a `CanonWriter` write into a `&mut dyn ByteSink`.
pub struct DynSink<'a>(pub &'a mut dyn ByteSink);

impl ByteSink for DynSink<'_> {
    fn write_bytes(&mut self, bytes: &[u8]) {
        self.0.write_bytes(bytes);
    }
}

const TAG_TABLE: u8 = 0x54;
const TAG_COLUMN: u8 = 0x43;
const TAG_SCALAR: u8 = 0x53;

/// Visitor that writes the canonical state as bytes.
///
/// Layout: for a table, `'T'`, its name, then the column and scalar records in
/// visiting order. A column record is `'C'`, name, row count, chunk row count,
/// then the raw cell bytes chunk by chunk (the same bytes a chunk's leaf hash
/// is computed from). A scalar record is `'S'`, name, `u64` value.
pub struct CanonDump {
    writer: CanonWriter<Vec<u8>>,
}

impl CanonDump {
    /// Starts a dump of the table called `table_name`.
    pub fn new(table_name: &str) -> Self {
        let mut writer = CanonWriter::new_vec();
        writer.write_u8(TAG_TABLE).write_str(table_name);
        CanonDump { writer }
    }

    /// The bytes written so far.
    pub fn into_bytes(self) -> Vec<u8> {
        self.writer.into_inner()
    }
}

impl TableVisitor for CanonDump {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        self.writer
            .write_u8(TAG_COLUMN)
            .write_str(meta.name)
            .write_len(column.len())
            .write_len(column.chunk_rows());
        let mut chunk_bytes = Vec::new();
        for chunk in 0..column.chunk_count() {
            chunk_bytes.clear();
            column.write_chunk(chunk, &mut chunk_bytes);
            self.writer.write_raw(&chunk_bytes);
        }
    }

    fn scalar(&mut self, name: &'static str, value: u64) {
        self.writer
            .write_u8(TAG_SCALAR)
            .write_str(name)
            .write_u64(value);
    }
}

/// Canonical bytes of the whole table.
pub fn canonical_bytes<T: Table>(table: &T) -> Vec<u8> {
    let mut dump = CanonDump::new(<T as crate::Reflect>::table_meta().name);
    table.visit(&mut dump);
    dump.into_bytes()
}
