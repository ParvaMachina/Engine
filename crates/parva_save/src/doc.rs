//! The raw document of a save: what migration steps work on.
//!
//! A save is read into a [`SaveDoc`] **before** any table type is involved:
//! tables, columns and cells exactly as the file declares them, with no Rust
//! type behind them (ADR-018). A migration step reshapes the document (adds,
//! drops and renames columns, rewrites cells), after which it is written out
//! as an in-memory container and loaded the ordinary, strict way, so that
//! everything a migrated save must satisfy is checked by the one loader.
//!
//! Cells stay in their canonical bytes; [`DocTable::values`] reads a column as
//! [`CellValue`]s when a step needs to look at them. The document can hash
//! itself ([`SaveDoc::world_hash`]) with the very formula `World::hash`
//! uses, which is how a loader checks the file's integrity *before* migrating
//! it, with the old shape.

use std::collections::{BTreeMap, BTreeSet};

use parva_det::{CanonWriter, StableHasher};
use parva_sim::{AnyColumn, CellValue, ColumnMeta, Issuer, Table, TableMeta, TableVisitor};

use crate::cell::CellType;
use crate::codec::Codec;
use crate::container::{Container, Count, SectionReader, VALUES_PER_COLUMN};
use crate::error::SaveError;
use crate::limits::Limits;
use crate::registry::{
    FREE_HEAD_SCALAR, GENERATIONS_COLUMN, LINKS_COLUMN, LIVE_SCALAR, saved_type_name,
};
use crate::remap::option_kind_of;
use crate::section::{Section, names};
use crate::state::{
    ColumnMetaPayload, SavedEvents, SimStatePayload, TableMetaPayload, check_payload_len,
    check_shape, check_sim_state, decode_events, encode_events, encode_payload, read_sim_state,
};

/// The link value of an occupied slot in the allocator's `$links` column
/// (`ALIVE` in `parva_sim`'s `arena.rs`; a test holds the two together).
pub(crate) const ALIVE_LINK: u32 = u32::MAX - 1;

const TAG_COLUMN: u8 = 0x43;
const TAG_SCALAR: u8 = 0x53;

/// One column of a [`DocTable`]: its declaration and its cells in canonical bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocColumn {
    name: String,
    ty: String,
    relation: Option<String>,
    chunk_rows: u32,
    rows: u64,
    cells: Vec<u8>,
}

impl DocColumn {
    /// Column name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The type name the save gives the column (`u32`, `Fx`, `Ring<u32,12>` ...).
    pub fn ty(&self) -> &str {
        &self.ty
    }

    /// The table a relation column points at.
    pub fn relation(&self) -> Option<&str> {
        self.relation.as_deref()
    }

    /// Rows per chunk the column was saved with.
    pub fn chunk_rows(&self) -> u32 {
        self.chunk_rows
    }

    /// Number of cells.
    pub fn rows(&self) -> u64 {
        self.rows
    }

    pub(crate) fn cell_type(&self, table: &str) -> Result<CellType, SaveError> {
        CellType::parse(&self.ty, self.relation.is_some()).ok_or_else(|| {
            SaveError::ColumnMismatch {
                table: table.to_owned(),
                column: self.name.clone(),
                reason: format!("cell type `{}` cannot be saved", self.ty),
            }
        })
    }

    pub(crate) fn rename(&mut self, name: &str) {
        self.name = name.to_owned();
    }

    pub(crate) fn cells(&self) -> &[u8] {
        &self.cells
    }

    pub(crate) fn cells_mut(&mut self) -> &mut [u8] {
        &mut self.cells
    }

    /// A column with `value` in every occupied slot (`live[row]`) and the
    /// type's default in every free one, as a table that had always had the
    /// column would hold.
    pub(crate) fn filled(
        table: &str,
        name: &str,
        ty: String,
        relation: Option<String>,
        chunk_rows: u32,
        live: &[bool],
        value: &CellValue,
    ) -> Result<DocColumn, SaveError> {
        let mut column = DocColumn {
            name: name.to_owned(),
            ty,
            relation,
            chunk_rows,
            rows: live.len() as u64,
            cells: Vec::new(),
        };
        let kind = column.cell_type(table)?;
        let encode = |value: &CellValue| -> Result<Vec<u8>, SaveError> {
            let mut cell = Vec::with_capacity(kind.width());
            kind.encode(value, &mut cell)
                .map_err(|reason| bad_cell(table, name, reason))?;
            Ok(cell)
        };
        let (occupied, free) = (encode(value)?, encode(&kind.default_value())?);
        column
            .cells
            .reserve(live.len().saturating_mul(occupied.len()));
        for alive in live {
            column
                .cells
                .extend_from_slice(if *alive { &occupied } else { &free });
        }
        Ok(column)
    }

    /// The Merkle root of the column, as `World::hash` folds it.
    fn root(&self, table: &str) -> Result<u64, SaveError> {
        let width = self.cell_type(table)?.width();
        let chunk_len = (self.chunk_rows as usize)
            .checked_mul(width)
            .ok_or_else(|| bad_cell(table, &self.name, "the chunk is too big".into()))?;
        let mut root = CanonWriter::new(StableHasher::new());
        root.write_len(self.rows as usize)
            .write_len(self.chunk_rows as usize);
        for chunk in self.cells.chunks(chunk_len.max(1)) {
            let mut leaf = StableHasher::new();
            leaf.write(chunk);
            root.write_u64(leaf.finish());
        }
        Ok(root.into_inner().finish())
    }

    fn payload(&self) -> ColumnMetaPayload {
        ColumnMetaPayload {
            name: self.name.clone(),
            ty: self.ty.clone(),
            relation: self.relation.clone(),
            rows: self.rows,
            chunk_rows: self.chunk_rows,
        }
    }
}

fn bad_cell(table: &str, column: &str, reason: String) -> SaveError {
    SaveError::ColumnMismatch {
        table: table.to_owned(),
        column: column.to_owned(),
        reason,
    }
}

/// One table of a [`SaveDoc`]: the slot allocator's columns and scalars, then
/// the canonical columns in the order the save lists them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocTable {
    name: String,
    /// `$generations`, `$links`, then the canonical columns.
    columns: Vec<DocColumn>,
    /// `$free_head` and `$live`, in that order.
    scalars: Vec<(String, u64)>,
}

/// Receives a table's canonical state and keeps it as raw columns.
struct Collector {
    table: &'static TableMeta,
    columns: Vec<DocColumn>,
    scalars: Vec<(String, u64)>,
    error: Option<SaveError>,
}

impl TableVisitor for Collector {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        let ty = match saved_type_name(self.table, meta) {
            Ok(ty) => ty,
            Err(error) => {
                self.error.get_or_insert(error);
                return;
            }
        };
        let mut cells = Vec::new();
        for chunk in 0..column.chunk_count() {
            column.write_chunk(chunk, &mut cells);
        }
        self.columns.push(DocColumn {
            name: meta.name.to_owned(),
            ty,
            relation: meta.relation.map(str::to_owned),
            chunk_rows: u32::try_from(column.chunk_rows()).unwrap_or(u32::MAX),
            rows: column.len() as u64,
            cells,
        });
    }

    fn scalar(&mut self, name: &'static str, value: u64) {
        self.scalars.push((name.to_owned(), value));
    }
}

impl DocTable {
    /// Reads the canonical state of `table` into a document table. This is how
    /// a migration step that adds a table builds it: create the table (empty or
    /// with its initial rows) and hand it over.
    pub fn from_table<T: Table>(table: &T) -> Result<DocTable, SaveError> {
        let meta = <T as parva_sim::Reflect>::table_meta();
        DocTable::collect(meta, |visitor| {
            table.visit(visitor);
            true
        })
    }

    pub(crate) fn collect(
        meta: &'static TableMeta,
        visit: impl FnOnce(&mut dyn TableVisitor) -> bool,
    ) -> Result<DocTable, SaveError> {
        let mut collector = Collector {
            table: meta,
            columns: Vec::new(),
            scalars: Vec::new(),
            error: None,
        };
        if !visit(&mut collector) {
            return Err(SaveError::TableMismatch(meta.name.to_owned()));
        }
        if let Some(error) = collector.error {
            return Err(error);
        }
        Ok(DocTable {
            name: meta.name.to_owned(),
            columns: collector.columns,
            scalars: collector.scalars,
        })
    }

    /// Table name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Number of slots (rows, free ones included) the table has.
    pub fn slots(&self) -> u64 {
        self.columns.first().map_or(0, |column| column.rows)
    }

    /// Number of live rows (the allocator's `$live` scalar).
    pub fn live(&self) -> u64 {
        self.scalar(LIVE_SCALAR).unwrap_or(0)
    }

    /// Every column in file order: the allocator's `$generations` and
    /// `$links`, then the table's own.
    pub fn columns(&self) -> &[DocColumn] {
        &self.columns
    }

    /// The column called `name`.
    pub fn column(&self, name: &str) -> Option<&DocColumn> {
        self.columns.iter().find(|column| column.name == name)
    }

    pub(crate) fn column_mut(&mut self, name: &str) -> Option<&mut DocColumn> {
        self.columns.iter_mut().find(|column| column.name == name)
    }

    pub(crate) fn columns_mut(&mut self) -> &mut Vec<DocColumn> {
        &mut self.columns
    }

    /// Which slots hold a row (the allocator's `$links` says `ALIVE`).
    pub(crate) fn live_flags(&self) -> Result<Vec<bool>, SaveError> {
        let links = self.column(LINKS_COLUMN).ok_or_else(|| {
            SaveError::MissingSection(names::table_column(&self.name, LINKS_COLUMN))
        })?;
        Ok(links
            .cells
            .as_chunks::<4>()
            .0
            .iter()
            .map(|link| u32::from_le_bytes(*link) == ALIVE_LINK)
            .collect())
    }

    fn scalar(&self, name: &str) -> Option<u64> {
        self.scalars
            .iter()
            .find(|(scalar, _)| scalar == name)
            .map(|(_, value)| *value)
    }

    /// The cells of `column` as dynamic values (a ring is its slots in storage
    /// order followed by its head, see [`MigrationOp::MapColumn`](crate::MigrationOp)).
    pub fn values(&self, column: &str) -> Result<Vec<CellValue>, SaveError> {
        let column = self
            .column(column)
            .ok_or_else(|| SaveError::MissingSection(names::table_column(&self.name, column)))?;
        let kind = column.cell_type(&self.name)?;
        column
            .cells
            .chunks_exact(kind.width())
            .map(|cell| {
                kind.decode(cell)
                    .map_err(|reason| bad_cell(&self.name, &column.name, reason))
            })
            .collect()
    }

    /// Replaces the cells of `column` with `values`, which must be as many as
    /// the table has slots.
    pub(crate) fn set_values(
        &mut self,
        column: &str,
        values: &[CellValue],
    ) -> Result<(), SaveError> {
        let name = self.name.clone();
        let slots = self.slots();
        let target = self
            .column_mut(column)
            .ok_or_else(|| SaveError::MissingSection(names::table_column(&name, column)))?;
        if values.len() as u64 != slots {
            return Err(bad_cell(
                &name,
                column,
                format!("{} values for {slots} slots", values.len()),
            ));
        }
        let kind = target.cell_type(&name)?;
        let mut cells = Vec::with_capacity(values.len() * kind.width());
        for value in values {
            kind.encode(value, &mut cells)
                .map_err(|reason| bad_cell(&name, column, reason))?;
        }
        target.cells = cells;
        Ok(())
    }

    fn hash(&self) -> Result<u64, SaveError> {
        // The canonical visit: the allocator's columns, its scalars, then the
        // table's columns. `parity` in the tests holds this to `World::hash`.
        let mut writer = CanonWriter::new(StableHasher::new());
        writer.write_str(&self.name);
        let column = |writer: &mut CanonWriter<StableHasher>, column: &DocColumn| {
            let root = column.root(&self.name)?;
            writer
                .write_u8(TAG_COLUMN)
                .write_str(&column.name)
                .write_u64(root);
            Ok::<(), SaveError>(())
        };
        let (allocator, own) = self.columns.split_at(self.columns.len().min(2));
        for entry in allocator {
            column(&mut writer, entry)?;
        }
        for (name, value) in &self.scalars {
            writer
                .write_u8(TAG_SCALAR)
                .write_str(name)
                .write_u64(*value);
        }
        for entry in own {
            column(&mut writer, entry)?;
        }
        Ok(writer.into_inner().finish())
    }

    /// The sections that hold this table: its `meta` and one per column.
    pub(crate) fn sections(
        &self,
        codec: Codec,
        limits: &Limits,
    ) -> Result<Vec<Section>, SaveError> {
        let mut slot_count = None;
        for column in &self.columns {
            check_shape(&self.name, &column.payload(), &mut slot_count, limits)?;
        }
        let meta_section = names::table_meta(&self.name);
        let payload = TableMetaPayload {
            columns: self.columns.iter().map(DocColumn::payload).collect(),
            scalars: self.scalars.clone(),
        };
        let meta_bytes = encode_payload(&meta_section, &payload)?;
        check_payload_len(&meta_section, &meta_bytes, limits.max_meta_len)?;
        let mut sections = vec![Section::new(meta_section, codec, meta_bytes)];
        for column in &self.columns {
            sections.push(Section::new(
                names::table_column(&self.name, &column.name),
                codec,
                column.cells.clone(),
            ));
        }
        Ok(sections)
    }

    /// Reads the table called `table` from the file, whatever its shape.
    fn read(
        reader: &SectionReader<'_>,
        table: &str,
        limits: &Limits,
        known: &mut BTreeSet<String>,
    ) -> Result<DocTable, SaveError> {
        let meta_name = names::table_meta(table);
        known.insert(meta_name.clone());
        let payload: TableMetaPayload = reader.postcard(
            &meta_name,
            limits.max_meta_len,
            Some(Count {
                max: u64::from(limits.max_sections),
                dump_values_each: VALUES_PER_COLUMN,
            }),
        )?;
        let mismatch = |column: &str, reason: String| SaveError::ColumnMismatch {
            table: table.to_owned(),
            column: column.to_owned(),
            reason,
        };
        let scalar_names: Vec<&str> = payload
            .scalars
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        if scalar_names != [FREE_HEAD_SCALAR, LIVE_SCALAR] {
            return Err(mismatch(
                "*",
                format!("unexpected scalars {scalar_names:?}"),
            ));
        }
        let allocator = [(GENERATIONS_COLUMN, "u32"), (LINKS_COLUMN, "u32")];
        let leading_ok = payload.columns.len() >= allocator.len()
            && payload
                .columns
                .iter()
                .zip(allocator)
                .all(|(column, (name, ty))| column.name == name && column.ty == ty);
        if !leading_ok {
            return Err(mismatch("*", "the allocator columns are missing".into()));
        }
        let mut seen = BTreeSet::new();
        let mut slot_count: Option<u64> = None;
        let mut columns = Vec::with_capacity(payload.columns.len());
        for column in payload.columns {
            if !seen.insert(column.name.clone()) {
                return Err(mismatch(&column.name, "is declared twice".into()));
            }
            check_shape(table, &column, &mut slot_count, limits)?;
            let kind = CellType::parse(&column.ty, column.relation.is_some()).ok_or_else(|| {
                mismatch(
                    &column.name,
                    format!("cell type `{}` cannot be saved", column.ty),
                )
            })?;
            let width = kind.width();
            let section = names::table_column(table, &column.name);
            known.insert(section.clone());
            let expected_len = column.rows.checked_mul(width as u64).ok_or_else(|| {
                mismatch(
                    &column.name,
                    format!("{} rows of {width} bytes overflow", column.rows),
                )
            })?;
            let cells = reader.exact_bytes(&section, expected_len)?;
            columns.push(DocColumn {
                name: column.name,
                ty: column.ty,
                relation: column.relation,
                chunk_rows: column.chunk_rows,
                rows: column.rows,
                cells,
            });
        }
        Ok(DocTable {
            name: table.to_owned(),
            columns,
            scalars: payload.scalars,
        })
    }
}

/// A save read raw: its tables, queued events, idempotency marks and content
/// id tables, with the tick it was taken at. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveDoc {
    /// The tick the save was taken at.
    pub tick: u64,
    /// The tables, by name.
    pub tables: BTreeMap<String, DocTable>,
    /// The scheduled event queue. Events of every kind are kept, the
    /// engine's internal-command kind (`EventKind::INTERNAL_COMMAND`) included.
    pub events: SavedEvents,
    /// Highest applied `seq` of every issuer, in issuer order.
    pub applied_seqs: Vec<(Issuer, u64)>,
    /// The id table of every content kind the save holds (index -> id).
    pub content_ids: BTreeMap<String, Vec<String>>,
}

impl SaveDoc {
    /// Reads every section of `container` into a document.
    ///
    /// The same ceilings and shape checks as the loader apply. Sections the
    /// document has no place for are an error, never skipped.
    pub fn read(container: &Container) -> Result<SaveDoc, SaveError> {
        let header = container.header();
        let limits = container.limits();
        let reader = container.reader();
        let mut known: BTreeSet<String> = BTreeSet::new();
        known.insert(names::EVENTS.to_owned());
        known.insert(names::SIM_STATE.to_owned());

        let mut tables = BTreeMap::new();
        for entry in &header.sections {
            if let Some(table) = names::table_of_meta(&entry.name) {
                let read = DocTable::read(&reader, table, limits, &mut known)?;
                tables.insert(table.to_owned(), read);
            }
        }
        let mut content_ids = BTreeMap::new();
        let mut listed = 0;
        for entry in &header.sections {
            // The scope tables a save carries are checked against the game's by
            // the loader before it reads a document (which also refuses the
            // section of a kind the game does not declare); the document has no
            // place for them (a migrated save is written without them). The
            // option tables are read by the loader the same way.
            if names::scope_kind_of(&entry.name).is_some() || option_kind_of(&entry.name).is_some()
            {
                known.insert(entry.name.clone());
            }
            if let Some(kind) = names::content_kind_of(&entry.name) {
                known.insert(entry.name.clone());
                let ids = read_content_ids(&reader, &entry.name, limits)?;
                count_content_ids(&mut listed, ids.len(), limits)?;
                content_ids.insert(kind.to_owned(), ids);
            }
        }
        if let Some(unknown) = header
            .sections
            .iter()
            .find(|section| !known.contains(&section.name))
        {
            return Err(SaveError::UnknownSection(unknown.name.clone()));
        }
        let events = decode_events(
            &reader.bytes(names::EVENTS, limits.max_section_len)?,
            limits,
        )?;
        let applied_seqs = read_sim_state(&reader, limits)?;
        Ok(SaveDoc {
            tick: header.tick,
            tables,
            events,
            applied_seqs,
            content_ids,
        })
    }

    /// The world hash of the document: what `World::hash` gives the world these
    /// tables, events and tick restore to. A save's header holds the hash of the
    /// state it was taken from, so on a document read from a file this is the
    /// integrity check that does not need the tables' Rust types.
    pub fn world_hash(&self) -> Result<u64, SaveError> {
        let mut writer = CanonWriter::new(StableHasher::new());
        writer.write_len(self.tables.len());
        for (name, table) in &self.tables {
            writer.write_str(name).write_u64(table.hash()?);
        }
        let mut events = StableHasher::new();
        events.write(&encode_events(&self.events));
        writer.write_u64(self.tick).write_u64(events.finish());
        Ok(writer.into_inner().finish())
    }

    /// The Merkle root of every column, by `(table, column)`.
    pub fn column_roots(&self) -> Result<BTreeMap<(String, String), u64>, SaveError> {
        let mut roots = BTreeMap::new();
        for (name, table) in &self.tables {
            for column in &table.columns {
                roots.insert((name.clone(), column.name.clone()), column.root(name)?);
            }
        }
        Ok(roots)
    }

    /// Writes the document as container sections.
    pub(crate) fn sections(
        &self,
        codec: Codec,
        limits: &Limits,
    ) -> Result<Vec<Section>, SaveError> {
        let mut sections = Vec::new();
        for table in self.tables.values() {
            sections.extend(table.sections(codec, limits)?);
        }
        let events = encode_events(&self.events);
        decode_events(&events, limits)?;
        sections.push(Section::new(names::EVENTS, codec, events));
        let sim_state = SimStatePayload {
            applied_seqs: self
                .applied_seqs
                .iter()
                .map(|(issuer, seq)| (issuer.0, *seq))
                .collect(),
        };
        check_sim_state(&sim_state, limits)?;
        sections.push(Section::new(
            names::SIM_STATE,
            codec,
            encode_payload(names::SIM_STATE, &sim_state)?,
        ));
        let mut listed = 0;
        for (kind, ids) in &self.content_ids {
            count_content_ids(&mut listed, ids.len(), limits)?;
            sections.push(content_ids_section(kind, ids, codec, limits)?);
        }
        Ok(sections)
    }
}

/// The `content_ids/<kind>` section for `ids`.
pub(crate) fn content_ids_section(
    kind: &str,
    ids: &[String],
    codec: Codec,
    limits: &Limits,
) -> Result<Section, SaveError> {
    if ids.len() as u64 > limits.max_list_names {
        return Err(SaveError::limit(
            format!("ids of content kind `{kind}`"),
            limits.max_list_names,
            ids.len() as u64,
        ));
    }
    let name = names::content_ids(kind);
    let bytes = encode_payload(&name, &ids)?;
    check_payload_len(&name, &bytes, limits.max_section_len)?;
    Ok(Section::new(name, codec, bytes))
}

/// The ids of all content kinds of a save together have a ceiling of their own:
/// a file may carry any number of `content_ids` sections, and a document and a
/// dump keep them all. `total` is the count so far, `ids` the next section's.
pub(crate) fn count_content_ids(
    total: &mut u64,
    ids: usize,
    limits: &Limits,
) -> Result<(), SaveError> {
    *total = total.saturating_add(ids as u64);
    if *total > limits.max_total_names() {
        return Err(SaveError::limit(
            "ids of all content kinds",
            limits.max_total_names(),
            *total,
        ));
    }
    Ok(())
}

/// Reads a `content_ids/<kind>` section through the bounded reader.
pub(crate) fn read_content_ids(
    reader: &SectionReader<'_>,
    section: &str,
    limits: &Limits,
) -> Result<Vec<String>, SaveError> {
    let ids: Vec<String> = reader.postcard(
        section,
        limits.max_section_len,
        Some(Count {
            max: limits.max_list_names,
            dump_values_each: 1,
        }),
    )?;
    let mut seen = BTreeSet::new();
    if ids.iter().any(|id| !seen.insert(id.as_str())) {
        return Err(SaveError::malformed(section, "an id is listed twice"));
    }
    Ok(ids)
}

/// Reads a save into a document without a table registry: tables, columns and
/// cells as the file declares them. For tools and tests; loading a save for a
/// game goes through [`load_save`](crate::load_save).
pub fn read_doc(bytes: Vec<u8>, limits: &Limits) -> Result<SaveDoc, SaveError> {
    let container = Container::parse(bytes, crate::header::ContainerKind::Save, limits)?;
    SaveDoc::read(&container)
}
