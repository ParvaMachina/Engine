//! Row references that name their table without a string.
//!
//! The engine's process, cooldown, group, template and contribution tables
//! point at rows of *any* table of the game: a province builds something, a
//! character has a spell on cooldown, a country belongs to a group. A table cell
//! cannot hold a table name, so the reference is a pair:
//!
//! - [`TableTag`]: a stable 32-bit hash of the table's name. Two tables of one
//!   world never share a tag ([`World::insert`](crate::World::insert) refuses a
//!   table whose tag is taken), so a tag names its table exactly;
//! - [`TaggedRow`]: the tag and the packed raw id of the row ([`RowId::to_raw`]).
//!
//! A pair table is keyed by two ids, so a relation whose key is "which row of
//! which table" needs a key that holds more than a row id. [`RawRef`] is that
//! key: a packed `u64` with no table of its own. A cooldown or a template
//! origin keys on `(owner row, tag + key)`, a group member on
//! `(group, member row)`; none of those pairs can be confused with another.
//!
//! Row references that live in these engine tables move when a save is loaded
//! into rows that were renumbered. A [`RowRefColumn`] declares where such a
//! reference sits and where its tag does, and [`RowRefColumn::remap_row`] rewrites
//! it, so a save needs no knowledge of any particular table. Like every
//! declaration of this kind it is not state: the hash and the saves do not know
//! it.
//!
//! **Where a save reads the declarations.** [`framework::row_ref_columns`](crate::framework::row_ref_columns)
//! lists all of them (it is the one entry point; the tables of the framework are
//! declared nowhere else). They are *not* on
//! [`EventHandlers::row_columns`](crate::EventHandlers::row_columns): that channel
//! carries [`RowColumn`](crate::RowColumn)s, which can only name a table through a
//! content index, and these references name theirs through a tag. A save's table
//! registry reads this list by itself for every framework table the game
//! registered, and a load that renumbers rows rewrites those columns.

use parva_det::{ByteSink, CanonWriter, StableHasher};

use crate::column::Cell;
use crate::command::{ByteReader, DecodeError};
use crate::id::RowId;
use crate::notify::AnyRowId;
use crate::payload::{NO_REFERENCE, PayloadError, RefMapper};
use crate::reflect::{CellValue, Reflect};

/// A stable 32-bit name for a table: a hash of its name.
///
/// The tag is what the engine tables store where a table is named, since a
/// column holds numbers, not strings. It depends only on the name, so it is the
/// same in every build and every save.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TableTag(pub u32);

impl TableTag {
    /// The tag of the table called `name`.
    pub fn of(name: &str) -> TableTag {
        let mut writer = CanonWriter::new(StableHasher::new());
        writer.write_str(name);
        let hash = writer.into_inner().finish();
        let folded = (hash >> 32) ^ (hash & 0xFFFF_FFFF);
        TableTag(u32::try_from(folded).unwrap_or(u32::MAX))
    }

    /// The tag of the table type `T`.
    pub fn of_table<T: Reflect>() -> TableTag {
        TableTag::of(T::table_meta().name)
    }
}

/// A row of any table: its table's [`TableTag`] and its packed raw id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaggedRow {
    /// The table.
    pub table: TableTag,
    /// The raw id (`generation << 32 | index`).
    pub raw: u64,
}

impl TaggedRow {
    /// The row `raw` of the table tagged `table`.
    pub fn new(table: TableTag, raw: u64) -> TaggedRow {
        TaggedRow { table, raw }
    }

    /// The row `id` of its table.
    pub fn of<I: RowId>(id: I) -> TaggedRow {
        TaggedRow {
            table: TableTag::of(I::TABLE),
            raw: id.to_raw(),
        }
    }

    /// The row `raw` of the table called `table`.
    pub fn named(table: &str, raw: u64) -> TaggedRow {
        TaggedRow {
            table: TableTag::of(table),
            raw,
        }
    }

    /// The row a notification names.
    pub fn from_any(row: AnyRowId) -> TaggedRow {
        TaggedRow::named(row.table, row.raw)
    }

    /// Whether the reference names no row (its slot is the `NONE` index).
    pub fn is_none(self) -> bool {
        self.raw & 0xFFFF_FFFF == u64::from(NO_REFERENCE)
    }
}

/// A packed `generation << 32 | index` key with no table of its own: the key
/// column of a pair table whose two sides are not rows of two fixed tables.
///
/// The index half is `u32::MAX` for "none", exactly like a row id.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct RawRef(u64);

impl RawRef {
    /// The reference to nothing.
    pub const NONE: RawRef = RawRef(NO_REFERENCE as u64);

    /// The packed value `raw` as a reference.
    pub const fn from_raw(raw: u64) -> RawRef {
        RawRef(raw)
    }

    /// The key whose index half is `index` and whose generation half is `tag`:
    /// how a pair names "`index` of the table tagged `tag`".
    pub const fn tagged(index: u32, tag: TableTag) -> RawRef {
        RawRef((tag.0 as u64) << 32 | index as u64)
    }

    /// The packed value.
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl Default for RawRef {
    fn default() -> Self {
        RawRef::NONE
    }
}

impl RowId for RawRef {
    // No table: the value is a key, not a row. Never reported as a relation.
    const TABLE: &'static str = "";
    const NONE: Self = RawRef::NONE;

    fn new(index: u32, generation: u32) -> Self {
        RawRef((u64::from(generation) << 32) | u64::from(index))
    }

    fn index(self) -> u32 {
        u32::try_from(self.0 & 0xFFFF_FFFF).unwrap_or(u32::MAX)
    }

    fn generation(self) -> u32 {
        u32::try_from(self.0 >> 32).unwrap_or(u32::MAX)
    }
}

impl Cell for RawRef {
    const TYPE_NAME: &'static str = "RawRef";

    fn write_canon<S: ByteSink>(&self, writer: &mut CanonWriter<S>) {
        writer.write_u64(self.0);
    }

    fn read_canon(reader: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(RawRef(reader.read_u64()?))
    }

    fn to_value(&self) -> CellValue {
        CellValue::Id(self.0)
    }
}

/// Where the [`TableTag`] of a row reference is, relative to the reference. In
/// every engine table the table a reference points at is picked **per row** (by
/// a tag), never fixed for the column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagSource {
    /// A `u32` column of the same row holds it.
    Column(&'static str),
    /// It is the generation half of a [`RawRef`] key column of the same row.
    KeyGeneration(&'static str),
    /// The row's `relation` column is an id of `table`, and that row's `column`
    /// (a `u32`) holds it.
    Related {
        /// The relation column of the row.
        relation: &'static str,
        /// The table the relation points at.
        table: &'static str,
        /// The column of that table that holds the tag.
        column: &'static str,
    },
}

/// Reads the cells a [`RowRefColumn`] needs to find its tag, from the row being
/// rewritten. The save implements it over the table it is loading.
pub trait TagReader {
    /// The value of `column` of the row being rewritten, as the save wrote it.
    fn own(&self, column: &str) -> Option<CellValue>;

    /// The value of `column` of the row of `table` that the row's `relation`
    /// column points at.
    ///
    /// The relation must be resolved **as it is in the world being produced**:
    /// after the save has rewritten the relation column (a typed `#[relation]`,
    /// which it rewrites like any other) and in the table as it stands once that
    /// table is loaded. The tag it reads is a hash of a table name, so it is the
    /// same before and after any move of rows.
    fn related(&self, relation: &str, table: &str, column: &str) -> Option<CellValue>;
}

/// A column of an engine table that holds a row reference of a table named by a
/// [`TableTag`]. See the [module docs](self).
///
/// `row[column]` is the packed raw id (`u64`; low 32 bits the slot, `u32::MAX`
/// none) of a row of the table whose tag [`source`](RowRefColumn::source) finds.
///
/// **Rewriting contract** (what a save does when rows moved, per live row):
///
/// 1. read the **unmapped** value of `column` as the save wrote it, and give it
///    to [`remap_row`](RowRefColumn::remap_row) with a [`TagReader`] over the row;
///    it finds the tag, finds the table among the world's tables and moves the
///    slot through [`RefMapper::row`], keeping the generation;
/// 2. write the result back. A tag is a hash of a table name and never changes,
///    so it is not itself rewritten;
/// 3. when [`pair_key`](RowRefColumn::pair_key) is set the column is a key of a
///    pair table: after all rows are rewritten the pair index is rebuilt
///    ([`Table::rebuild_indexes`](crate::Table::rebuild_indexes)), which refuses
///    two rows that now hold the same pair.
///
/// A row whose reference is none is left as it is. A reference to a row the
/// mapper refuses, or a tag no table has, is an error, never a silent keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowRefColumn {
    /// The engine table.
    pub table: &'static str,
    /// The column holding the row reference.
    pub column: &'static str,
    /// Where the tag of the referenced table is.
    pub source: TagSource,
    /// Whether the column is a key of a pair table, whose index a rewrite
    /// invalidates.
    pub pair_key: bool,
}

fn unsigned(value: Option<CellValue>) -> Option<u64> {
    match value? {
        CellValue::Unsigned(value) | CellValue::Id(value) => Some(value),
        _ => None,
    }
}

impl RowRefColumn {
    /// The [`TableTag`] of the table this row's reference points at.
    ///
    /// # Errors
    ///
    /// [`PayloadError::Mapper`] when the reader cannot give the cell.
    pub fn tag(&self, reader: &dyn TagReader) -> Result<TableTag, PayloadError> {
        let found = match self.source {
            TagSource::Column(column) => unsigned(reader.own(column)),
            TagSource::KeyGeneration(column) => unsigned(reader.own(column)).map(|key| key >> 32),
            TagSource::Related {
                relation,
                table,
                column,
            } => unsigned(reader.related(relation, table, column)),
        };
        found
            .and_then(|value| u32::try_from(value).ok())
            .map(TableTag)
            .ok_or_else(|| {
                PayloadError::Mapper(format!(
                    "{}.{}: the tag of the referenced table could not be read",
                    self.table, self.column
                ))
            })
    }

    /// The new value of `column` for a row that holds `old_raw` (unmapped), the
    /// whole of the contract's step 1. `tables` are the names of the tables of
    /// the world being loaded.
    ///
    /// # Errors
    ///
    /// [`PayloadError::Mapper`] when the tag cannot be read, no table has it, or
    /// the mapper refuses the row.
    pub fn remap_row(
        &self,
        reader: &dyn TagReader,
        old_raw: u64,
        tables: &[&'static str],
        mapper: &mut dyn RefMapper,
    ) -> Result<u64, PayloadError> {
        let slot = u32::try_from(old_raw & 0xFFFF_FFFF).unwrap_or(NO_REFERENCE);
        if slot == NO_REFERENCE {
            return Ok(old_raw);
        }
        let tag = self.tag(reader)?;
        self.remap(tag, old_raw, tables, mapper)
    }

    /// The new value of `column` for a row that holds `old_raw`, whose table is
    /// the one tagged `tag` ([`remap_row`](RowRefColumn::remap_row) with the tag
    /// already read).
    ///
    /// `tables` are the names of the tables of the world being loaded; the one
    /// whose tag is `tag` is where the row is looked up (through
    /// [`RefMapper::row`]). The generation half is kept. A reference to no row
    /// is left as it is.
    ///
    /// # Errors
    ///
    /// [`PayloadError::Mapper`] when no table has the tag or the mapper refuses
    /// the row.
    pub fn remap(
        &self,
        tag: TableTag,
        old_raw: u64,
        tables: &[&'static str],
        mapper: &mut dyn RefMapper,
    ) -> Result<u64, PayloadError> {
        let slot = u32::try_from(old_raw & 0xFFFF_FFFF).unwrap_or(NO_REFERENCE);
        if slot == NO_REFERENCE {
            return Ok(old_raw);
        }
        let name = tables
            .iter()
            .copied()
            .find(|name| TableTag::of(name) == tag)
            .ok_or_else(|| {
                PayloadError::Mapper(format!(
                    "{}.{}: no table has the tag {}",
                    self.table, self.column, tag.0
                ))
            })?;
        let new = mapper.row(name, slot).map_err(PayloadError::Mapper)?;
        Ok((old_raw & !0xFFFF_FFFF) | u64::from(new))
    }
}
