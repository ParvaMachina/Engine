//! Typed event payloads: which bytes of a queued event are references.
//!
//! A queued event is plain data: a numeric kind, an order key and a byte
//! payload. When a save is loaded into content whose order changed, or into
//! tables whose rows moved, the references inside that payload (an index into
//! the content, a row of a table) must follow, or the event fires on the wrong
//! target. Only the code that wrote the payload knows where its references are,
//! so the event kind **declares** the layout ([`EventHandler::with_payload`]):
//!
//! - [`PayloadLayout`]: the fields of the payload in order (plain numbers,
//!   content references of a named kind, option indices of a definition, row
//!   references of a named table) and what the two halves of the order key hold;
//! - [`PayloadSchema`]: a kind's declaration, [`Opaque`](PayloadSchema::Opaque)
//!   when it declared none. A save refuses to rewrite an opaque payload, because
//!   it cannot tell whether it holds a reference;
//! - [`PayloadLayout::remap`]: reads a payload with the layout and rewrites every
//!   reference through a [`RefMapper`], so the save side needs no knowledge of
//!   any particular payload.
//!
//! A layout is **not state**: it is in neither the world hash nor a save. It is
//! part of what the game registers, like a handler.
//!
//! **Commands** declare the same layouts
//! ([`Command::PAYLOAD`](crate::Command::PAYLOAD)), so that a command waiting in
//! the queue ([`InternalEnvelope`](crate::InternalEnvelope)) follows the same
//! changes. A command has no order key of its own, so its layout declares none.
//!
//! References use the same conventions as table columns: a content reference is
//! a `u32` index into the ids of its kind, a row reference is the slot index
//! (`RowSlot`, a `u32`) or the packed raw id (`RowRaw`, a `u64`, whose low 32
//! bits are the slot), and `u32::MAX` means "no reference" and is never mapped.
//!
//! **Table columns.** A row reference that lives in a *table* (the `scope` of
//! `event_history` and `pending_choice`) cannot be a typed relation, because the
//! table it points at depends on another column of the row. [`RowColumn`]
//! declares that, in the same shape as the payload's [`RowTable::Indexed`], so a
//! save can rewrite the column when rows move.
//!
//! **Scope changes.** A layout names the table of a row reference as the
//! *loading* game knows it (`tables[content index]`). A save carries the table
//! each definition was scoped to when it was written (`scope_tables/<kind>`),
//! and a load refuses a definition that is scoped to another table now, unless a
//! migration step has rewritten or dropped the references and says so with
//! `MigrationOp::AcceptScopeChange`. A save without that section is read the way
//! the game declares now.
//!
//! [`EventHandler::with_payload`]: crate::EventHandler::with_payload

use std::borrow::Cow;

use parva_det::CanonWriter;

use crate::command::{ByteReader, DecodeError};

/// The slot index (or content index) that stands for "no reference".
pub const NO_REFERENCE: u32 = u32::MAX;

/// Which table a row reference points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowTable {
    /// Always this table.
    Fixed(&'static str),
    /// The table depends on a content reference earlier in the payload: field
    /// `content_field` is a [`FieldKind::Content`], and the row belongs to
    /// `tables[index]` (the table the content item at that index scopes to).
    Indexed {
        /// Position of the content field in the payload's field list.
        content_field: usize,
        /// The table of every content index.
        tables: Vec<&'static str>,
    },
}

/// One field of a payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// A `u8`.
    U8,
    /// A little-endian `u16`.
    U16,
    /// A little-endian `u32`.
    U32,
    /// A little-endian `u64`.
    U64,
    /// A little-endian `i32`.
    I32,
    /// A little-endian `i64`.
    I64,
    /// A `bool` (one byte, `0` or `1`).
    Bool,
    /// An `Fx` (its raw `i64`).
    Fx,
    /// A `u64` length followed by that many bytes. Nothing inside is mapped.
    Bytes,
    /// A `u32` index into the content ids of this kind (`u32::MAX`: none).
    Content(&'static str),
    /// A `u32` index into the options of the content definition an earlier
    /// field names (`u32::MAX`: none).
    ContentOption {
        /// Position of the [`FieldKind::Content`] field in the payload's field
        /// list.
        content_field: usize,
    },
    /// A `u32` slot index of a row (`u32::MAX`: none).
    RowSlot(RowTable),
    /// A `u64` packed row id; its low 32 bits are the slot (`u32::MAX`: none).
    /// The generation in the high bits is kept as it is.
    RowRaw(RowTable),
    /// A `u16` index into the options of the content definition that the row an
    /// earlier field names holds (`u16::MAX`: none), as the `option` of
    /// [`ChooseOption`](crate::ChooseOption) does. The definition is not in the
    /// payload: whoever remaps it reads it from the row
    /// ([`RefMapper::row_option`]).
    RowOption {
        /// Position of the [`FieldKind::RowRaw`] field, of a
        /// [`RowTable::Fixed`] table, in the payload's field list.
        row_field: usize,
    },
}

/// What one half (32 bits) of an event's order key holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyHalf {
    /// Nothing that refers to content or rows.
    Plain,
    /// A content index of this kind.
    Content(&'static str),
    /// A slot index of this table.
    Row(&'static str),
}

/// Why a [`PayloadLayout`] is not well formed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    /// An indexed row table, or an option field, points at a field that is not
    /// an earlier content field.
    #[error(
        "field {field}: it follows field {content_field}, which is not an earlier content field"
    )]
    BadContentField {
        /// The row field.
        field: usize,
        /// The field it names.
        content_field: usize,
    },
    /// A row option field points at a field that is not an earlier row id of a
    /// fixed table.
    #[error(
        "field {field}: it follows field {row_field}, which is not an earlier row id of a fixed table"
    )]
    BadRowField {
        /// The option field.
        field: usize,
        /// The field it names.
        row_field: usize,
    },
    /// A content kind or table name is empty (the position past the last field
    /// is the order key).
    #[error("field {0}: a content kind or table name is empty")]
    EmptyName(usize),
}

/// Why a payload could not be remapped.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PayloadError {
    /// The payload does not follow its layout.
    #[error("the payload does not follow its layout: {0}")]
    Decode(#[from] DecodeError),
    /// The mapper refused a reference.
    #[error("{0}")]
    Mapper(String),
    /// A content index has no table in an indexed row reference.
    #[error("field {field}: content index {index} has no table")]
    NoTable {
        /// The row field.
        field: usize,
        /// The content index.
        index: u32,
    },
}

/// Turns the references a payload holds into the ones the loaded world uses.
pub trait RefMapper {
    /// The index the content id at `index` of `kind` has now.
    ///
    /// # Errors
    ///
    /// Refuses (with the reason) when the content no longer has it.
    fn content(&mut self, kind: &str, index: u32) -> Result<u32, String>;

    /// The index the option at `option` of the definition at `content` of
    /// `kind` has now; `content` and `option` are the indices the payload was
    /// written with. The default keeps it, for a mapper that knows nothing about
    /// option lists.
    ///
    /// # Errors
    ///
    /// Refuses (with the reason) when the definition no longer has the option.
    fn option(&mut self, kind: &str, content: u32, option: u32) -> Result<u32, String> {
        let _ = (kind, content);
        Ok(option)
    }

    /// The slot the row `index` of `table` has now.
    ///
    /// # Errors
    ///
    /// Refuses (with the reason) when the row no longer exists.
    fn row(&mut self, table: &str, index: u32) -> Result<u32, String>;

    /// The index the option at `option` has now, of the definition held by the
    /// row of `table` whose packed id is `row`; `row` is as the payload was
    /// written ([`FieldKind::RowOption`]). The default keeps it, for a mapper
    /// that knows nothing about option lists.
    ///
    /// # Errors
    ///
    /// Refuses (with the reason) when the definition no longer has the option.
    fn row_option(&mut self, table: &str, row: u64, option: u16) -> Result<u16, String> {
        let _ = (table, row);
        Ok(option)
    }
}

/// The declared layout of an event payload and order key. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayloadLayout {
    fields: Cow<'static, [FieldKind]>,
    key_high: KeyHalf,
    key_low: KeyHalf,
}

impl PayloadLayout {
    /// A layout of `fields`, whose order key holds no reference.
    ///
    /// # Errors
    ///
    /// [`LayoutError`] for an indexed row or option field that does not follow a
    /// content field, or an empty name.
    pub fn new(fields: Vec<FieldKind>) -> Result<PayloadLayout, LayoutError> {
        let layout = PayloadLayout::plain(fields);
        layout.validate()?;
        Ok(layout)
    }

    /// Checks the layout is well formed: names are not empty, and an indexed row
    /// or option field follows the content field it names. [`PayloadLayout::new`] checks
    /// it, and so does registering the layout ([`EventHandlers::subscribe`]), so
    /// a layout built with [`plain`](PayloadLayout::plain) or
    /// [`with_order_key`](PayloadLayout::with_order_key) is checked too.
    ///
    /// # Errors
    ///
    /// [`LayoutError`].
    ///
    /// [`EventHandlers::subscribe`]: crate::EventHandlers::subscribe
    pub fn validate(&self) -> Result<(), LayoutError> {
        for (position, field) in self.fields.iter().enumerate() {
            let table = match field {
                FieldKind::RowOption { row_field } => {
                    let fixed = matches!(
                        self.fields.get(*row_field),
                        Some(FieldKind::RowRaw(RowTable::Fixed(_)))
                    );
                    if *row_field >= position || !fixed {
                        return Err(LayoutError::BadRowField {
                            field: position,
                            row_field: *row_field,
                        });
                    }
                    None
                }
                FieldKind::Content("") => return Err(LayoutError::EmptyName(position)),
                FieldKind::ContentOption { content_field } => {
                    self.check_content_field(position, *content_field)?;
                    None
                }
                FieldKind::RowSlot(table) | FieldKind::RowRaw(table) => Some(table),
                _ => None,
            };
            match table {
                Some(RowTable::Fixed("")) => return Err(LayoutError::EmptyName(position)),
                Some(RowTable::Indexed { content_field, .. }) => {
                    self.check_content_field(position, *content_field)?;
                }
                _ => {}
            }
        }
        for half in [&self.key_high, &self.key_low] {
            if matches!(half, KeyHalf::Content("") | KeyHalf::Row("")) {
                return Err(LayoutError::EmptyName(self.fields.len()));
            }
        }
        Ok(())
    }

    fn check_content_field(&self, field: usize, content_field: usize) -> Result<(), LayoutError> {
        let is_content = matches!(self.fields.get(content_field), Some(FieldKind::Content(_)));
        if content_field < field && is_content {
            Ok(())
        } else {
            Err(LayoutError::BadContentField {
                field,
                content_field,
            })
        }
    }

    /// A payload of plain values: no reference anywhere.
    pub fn plain(fields: Vec<FieldKind>) -> PayloadLayout {
        PayloadLayout {
            fields: Cow::Owned(fields),
            key_high: KeyHalf::Plain,
            key_low: KeyHalf::Plain,
        }
    }

    /// A layout of fixed `fields` whose order key holds no reference, usable in a
    /// constant, as [`Command::PAYLOAD`](crate::Command::PAYLOAD) is. It is
    /// checked where it is registered.
    #[must_use]
    pub const fn from_static(fields: &'static [FieldKind]) -> PayloadLayout {
        PayloadLayout {
            fields: Cow::Borrowed(fields),
            key_high: KeyHalf::Plain,
            key_low: KeyHalf::Plain,
        }
    }

    /// The same layout with the order key's halves declared: the high 32 bits
    /// and the low 32 bits.
    #[must_use]
    pub fn with_order_key(mut self, high: KeyHalf, low: KeyHalf) -> PayloadLayout {
        self.key_high = high;
        self.key_low = low;
        self
    }

    /// The fields, in payload order.
    pub fn fields(&self) -> &[FieldKind] {
        &self.fields
    }

    /// The high half of the order key.
    pub fn key_high(&self) -> &KeyHalf {
        &self.key_high
    }

    /// The low half of the order key.
    pub fn key_low(&self) -> &KeyHalf {
        &self.key_low
    }

    /// Whether any field or key half is a reference. A layout that has none is
    /// the declaration "this kind's payload is plain".
    pub fn has_references(&self) -> bool {
        self.key_high != KeyHalf::Plain
            || self.key_low != KeyHalf::Plain
            || self.fields.iter().any(|field| {
                matches!(
                    field,
                    FieldKind::Content(_)
                        | FieldKind::ContentOption { .. }
                        | FieldKind::RowSlot(_)
                        | FieldKind::RowRaw(_)
                        | FieldKind::RowOption { .. }
                )
            })
    }

    /// Rewrites the references of an event: returns the new order key and the
    /// new payload.
    ///
    /// # Errors
    ///
    /// [`PayloadError`] when the payload does not follow the layout (short, long
    /// or malformed), when the mapper refuses a reference, or when an indexed
    /// row reference has no table.
    pub fn remap(
        &self,
        order_key: u64,
        payload: &[u8],
        mapper: &mut dyn RefMapper,
    ) -> Result<(u64, Vec<u8>), PayloadError> {
        let high = map_half(
            &self.key_high,
            u32::try_from(order_key >> 32).unwrap_or(0),
            mapper,
        )?;
        let low = map_half(
            &self.key_low,
            u32::try_from(order_key & 0xFFFF_FFFF).unwrap_or(0),
            mapper,
        )?;
        let new_key = (u64::from(high) << 32) | u64::from(low);

        let mut reader = ByteReader::new(payload);
        let mut out = CanonWriter::new_vec();
        // The index of every content field read so far: as written, and now.
        let mut contents: Vec<Option<(u32, u32)>> = vec![None; self.fields.len()];
        // Every row id read so far, as written.
        let mut rows: Vec<Option<u64>> = vec![None; self.fields.len()];
        for (position, field) in self.fields.iter().enumerate() {
            match field {
                FieldKind::U8 => {
                    out.write_u8(reader.read_u8()?);
                }
                FieldKind::U16 => {
                    out.write_u16(reader.read_u16()?);
                }
                FieldKind::U32 => {
                    out.write_u32(reader.read_u32()?);
                }
                FieldKind::U64 => {
                    out.write_u64(reader.read_u64()?);
                }
                FieldKind::I32 => {
                    out.write_i32(reader.read_i32()?);
                }
                FieldKind::I64 => {
                    out.write_i64(reader.read_i64()?);
                }
                FieldKind::Bool => {
                    out.write_bool(reader.read_bool()?);
                }
                FieldKind::Fx => {
                    out.write_fx(reader.read_fx()?);
                }
                FieldKind::Bytes => {
                    out.write_bytes_prefixed(reader.read_bytes_prefixed()?);
                }
                FieldKind::Content(kind) => {
                    let old = reader.read_u32()?;
                    let new = map_content(kind, old, mapper)?;
                    contents[position] = Some((old, new));
                    out.write_u32(new);
                }
                FieldKind::ContentOption { content_field } => {
                    let old = reader.read_u32()?;
                    let new = map_option(&self.fields, *content_field, old, &contents, mapper)?;
                    out.write_u32(new);
                }
                FieldKind::RowSlot(table) => {
                    let old = reader.read_u32()?;
                    let new = map_row(position, table, old, &contents, mapper)?;
                    out.write_u32(new);
                }
                FieldKind::RowRaw(table) => {
                    let old = reader.read_u64()?;
                    let slot = u32::try_from(old & 0xFFFF_FFFF).unwrap_or(NO_REFERENCE);
                    let new = map_row(position, table, slot, &contents, mapper)?;
                    rows[position] = Some(old);
                    out.write_u64((old & !0xFFFF_FFFF) | u64::from(new));
                }
                FieldKind::RowOption { row_field } => {
                    let old = reader.read_u16()?;
                    let new = map_row_option(&self.fields, *row_field, old, &rows, mapper)?;
                    out.write_u16(new);
                }
            }
        }
        if !reader.is_empty() {
            return Err(DecodeError::TrailingBytes.into());
        }
        Ok((new_key, out.into_inner()))
    }
}

fn map_content(kind: &str, index: u32, mapper: &mut dyn RefMapper) -> Result<u32, PayloadError> {
    if index == NO_REFERENCE {
        return Ok(index);
    }
    mapper.content(kind, index).map_err(PayloadError::Mapper)
}

fn map_option(
    fields: &[FieldKind],
    content_field: usize,
    option: u32,
    contents: &[Option<(u32, u32)>],
    mapper: &mut dyn RefMapper,
) -> Result<u32, PayloadError> {
    let definition = contents.get(content_field).copied().flatten();
    match (fields.get(content_field), definition) {
        (Some(FieldKind::Content(kind)), Some((content, _)))
            if option != NO_REFERENCE && content != NO_REFERENCE =>
        {
            mapper
                .option(kind, content, option)
                .map_err(PayloadError::Mapper)
        }
        _ => Ok(option),
    }
}

fn map_row_option(
    fields: &[FieldKind],
    row_field: usize,
    option: u16,
    rows: &[Option<u64>],
    mapper: &mut dyn RefMapper,
) -> Result<u16, PayloadError> {
    let row = rows.get(row_field).copied().flatten();
    match (fields.get(row_field), row) {
        (Some(FieldKind::RowRaw(RowTable::Fixed(table))), Some(row))
            if option != u16::MAX && row & 0xFFFF_FFFF != u64::from(NO_REFERENCE) =>
        {
            mapper
                .row_option(table, row, option)
                .map_err(PayloadError::Mapper)
        }
        _ => Ok(option),
    }
}

fn map_half(half: &KeyHalf, value: u32, mapper: &mut dyn RefMapper) -> Result<u32, PayloadError> {
    match half {
        KeyHalf::Plain => Ok(value),
        KeyHalf::Content(kind) => map_content(kind, value, mapper),
        KeyHalf::Row(table) => {
            if value == NO_REFERENCE {
                return Ok(value);
            }
            mapper.row(table, value).map_err(PayloadError::Mapper)
        }
    }
}

fn map_row(
    field: usize,
    table: &RowTable,
    slot: u32,
    contents: &[Option<(u32, u32)>],
    mapper: &mut dyn RefMapper,
) -> Result<u32, PayloadError> {
    if slot == NO_REFERENCE {
        return Ok(slot);
    }
    let name = match table {
        RowTable::Fixed(name) => *name,
        RowTable::Indexed {
            content_field,
            tables,
        } => {
            let index = contents
                .get(*content_field)
                .copied()
                .flatten()
                .map_or(NO_REFERENCE, |(_, now)| now);
            let found = usize::try_from(index).ok().and_then(|at| tables.get(at));
            let Some(name) = found else {
                return Err(PayloadError::NoTable { field, index });
            };
            *name
        }
    };
    mapper.row(name, slot).map_err(PayloadError::Mapper)
}

/// A column of an engine table that holds a row reference whose table depends
/// on another column of the same row: `row[column]` is the packed raw id (`u64`,
/// low 32 bits the slot, `u32::MAX` none) of a row of
/// `scope_tables[row[content_column]]`, where `row[content_column]` is a `u32`
/// content index of `content_kind`.
///
/// Like a layout, it is a declaration, not state: the hash and the saves do not
/// know it. A save reads it ([`EventHandlers::row_columns`]), declares
/// `content_column` as a content reference of `content_kind`, and for every live
/// row rewrites `column` with [`RowColumn::remap`].
///
/// [`EventHandlers::row_columns`]: crate::EventHandlers::row_columns
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowColumn {
    /// The engine table the column belongs to.
    pub table: &'static str,
    /// The column holding the row reference (`u64`).
    pub column: &'static str,
    /// The column holding the content index (`u32`) that picks the table.
    pub content_column: &'static str,
    /// The content kind of `content_column`.
    pub content_kind: &'static str,
    /// The table of every content index.
    pub scope_tables: Vec<&'static str>,
}

impl RowColumn {
    /// The new value of `column` for a row whose `content_column` holds
    /// `old_content` and whose `column` holds `old_scope`.
    ///
    /// **`old_content` is the value as the save wrote it, before any mapping.**
    /// This method maps it itself (through [`RefMapper::content`]) and looks the
    /// row up in the table of the **new** index. Passing the already-mapped
    /// value maps the index twice and picks the wrong table. A caller that
    /// rewrites `content_column` as an ordinary content reference must therefore
    /// read the old values first (or call this before writing them back); the new
    /// value of `content_column` is the same `RefMapper::content` result.
    ///
    /// A row with no content or no scope is left as it is.
    ///
    /// # Errors
    ///
    /// [`PayloadError`] when the mapper refuses a reference, or when the new
    /// content index has no table.
    pub fn remap(
        &self,
        old_content: u32,
        old_scope: u64,
        mapper: &mut dyn RefMapper,
    ) -> Result<u64, PayloadError> {
        let slot = u32::try_from(old_scope & 0xFFFF_FFFF).unwrap_or(NO_REFERENCE);
        if old_content == NO_REFERENCE || slot == NO_REFERENCE {
            return Ok(old_scope);
        }
        let content = map_content(self.content_kind, old_content, mapper)?;
        let table = usize::try_from(content)
            .ok()
            .and_then(|at| self.scope_tables.get(at))
            .ok_or(PayloadError::NoTable {
                field: 0,
                index: content,
            })?;
        let new = mapper.row(table, slot).map_err(PayloadError::Mapper)?;
        Ok((old_scope & !0xFFFF_FFFF) | u64::from(new))
    }
}

/// What an event kind declared about its payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PayloadSchema {
    /// Nothing was declared: the payload may hold references the engine cannot
    /// find. A save refuses to rewrite it.
    #[default]
    Opaque,
    /// The payload follows this layout.
    Declared(PayloadLayout),
}

impl PayloadSchema {
    /// Whether the payload (and order key) are declared to hold no reference.
    pub fn is_plain(&self) -> bool {
        matches!(self, PayloadSchema::Declared(layout) if !layout.has_references())
    }

    /// The layout, when one was declared.
    pub fn layout(&self) -> Option<&PayloadLayout> {
        match self {
            PayloadSchema::Opaque => None,
            PayloadSchema::Declared(layout) => Some(layout),
        }
    }
}
