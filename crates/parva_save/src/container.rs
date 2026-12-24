//! The sectioned, versioned container (ADR-018).
//!
//! A container is a [`Header`] followed by the stored bytes of its sections,
//! laid out back to back in the order the section table lists them. Writing
//! compresses each section and fixes the offsets; opening verifies the header,
//! the layout, every ceiling and every section checksum, and hands sections out
//! one at a time, inflated under the length ceiling.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

use crate::codec::{Codec, compress};
use crate::error::SaveError;
use crate::header::{ContainerKind, Header};
use crate::limits::Limits;
use crate::section::{Section, SectionEntry, validate_name};

/// Serialises `header` (whose section table is replaced) and `sections`.
///
/// The same ceilings the reader enforces apply here, so a container that was
/// written can be read back with the same [`Limits`].
pub fn encode_container(
    mut header: Header,
    sections: Vec<Section>,
    limits: &Limits,
) -> Result<Vec<u8>, SaveError> {
    if sections.len() as u64 > u64::from(limits.max_sections) {
        return Err(SaveError::limit(
            "section count",
            u64::from(limits.max_sections),
            sections.len() as u64,
        ));
    }
    let mut seen = BTreeSet::new();
    let mut stored = Vec::with_capacity(sections.len());
    let mut total_raw = 0u64;
    for section in &sections {
        validate_name(&section.name, limits)?;
        if !seen.insert(section.name.as_str()) {
            return Err(SaveError::DuplicateSection(section.name.clone()));
        }
        let raw_len = section.raw.len() as u64;
        if raw_len > limits.max_section_len {
            return Err(SaveError::limit(
                format!("section `{}`", section.name),
                limits.max_section_len,
                raw_len,
            ));
        }
        total_raw = total_raw.saturating_add(raw_len);
        let codec = section.codec.for_len(section.raw.len());
        let bytes = compress(codec, &section.raw)?;
        if bytes.len() as u64 > limits.max_stored_section_len {
            return Err(SaveError::limit(
                format!("stored section `{}`", section.name),
                limits.max_stored_section_len,
                bytes.len() as u64,
            ));
        }
        stored.push((codec, bytes));
    }
    if total_raw > limits.max_total_len {
        return Err(SaveError::limit(
            "total inflated length",
            limits.max_total_len,
            total_raw,
        ));
    }

    let entry_for = |section: &Section, codec: Codec, bytes: &[u8], offset: u64| SectionEntry {
        name: section.name.clone(),
        schema_version: section.schema_version,
        codec,
        offset,
        stored_len: bytes.len() as u64,
        raw_len: section.raw.len() as u64,
        crc32: crc32fast::hash(bytes),
    };
    // The header's size does not depend on the offsets, so encode once to learn
    // where the body starts, then again with the real offsets.
    header.sections = sections
        .iter()
        .zip(&stored)
        .map(|(section, (codec, bytes))| entry_for(section, *codec, bytes, 0))
        .collect();
    let body_start = header.encode(limits)?.len() as u64;
    let mut offset = body_start;
    for ((section, (codec, bytes)), entry) in
        sections.iter().zip(&stored).zip(header.sections.iter_mut())
    {
        *entry = entry_for(section, *codec, bytes, offset);
        offset += bytes.len() as u64;
    }
    if offset > limits.max_file_len {
        return Err(SaveError::limit("file length", limits.max_file_len, offset));
    }
    let mut out = header.encode(limits)?;
    out.reserve((offset - body_start) as usize);
    for (_, bytes) in &stored {
        out.extend_from_slice(bytes);
    }
    Ok(out)
}

/// An opened container: a verified header over the file bytes.
#[derive(Clone, Debug)]
pub struct Container {
    header: Header,
    bytes: Vec<u8>,
    limits: Limits,
}

impl Container {
    /// Opens a container of `kind` held in `bytes`.
    ///
    /// Verifies the header, that the section layout is contiguous and inside the
    /// file with nothing after it, every length ceiling and every section's
    /// checksum. Sections are not inflated yet.
    pub fn parse(
        bytes: Vec<u8>,
        kind: ContainerKind,
        limits: &Limits,
    ) -> Result<Container, SaveError> {
        if bytes.len() as u64 > limits.max_file_len {
            return Err(SaveError::limit(
                "file length",
                limits.max_file_len,
                bytes.len() as u64,
            ));
        }
        let (header, body_start) = Header::read(&mut bytes.as_slice(), kind, limits)?;
        verify_layout(&header, body_start, bytes.len() as u64, limits)?;
        for entry in &header.sections {
            let stored = stored_bytes(&bytes, entry)?;
            if crc32fast::hash(stored) != entry.crc32 {
                return Err(SaveError::SectionCrcMismatch {
                    name: entry.name.clone(),
                });
            }
        }
        Ok(Container {
            header,
            bytes,
            limits: limits.clone(),
        })
    }

    /// Reads and opens the container file at `path`.
    pub fn read_file(
        path: &Path,
        kind: ContainerKind,
        limits: &Limits,
    ) -> Result<Container, SaveError> {
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        if len > limits.max_file_len {
            return Err(SaveError::limit("file length", limits.max_file_len, len));
        }
        let mut bytes = Vec::new();
        // `take` keeps a file that grows while it is read from exceeding the ceiling.
        (&mut file)
            .take(limits.max_file_len.saturating_add(1))
            .read_to_end(&mut bytes)?;
        Container::parse(bytes, kind, limits)
    }

    /// The verified header.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The limits the container was opened with.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Whether a section called `name` exists.
    pub fn has_section(&self, name: &str) -> bool {
        self.header.section(name).is_some()
    }

    /// A reader for loading: bounded section access, no dump budget.
    pub fn reader(&self) -> SectionReader<'_> {
        SectionReader {
            container: self,
            dump_budget: None,
            spent: Cell::new(0),
        }
    }

    /// A reader for dumping to JSON: the same bounds, and in addition a
    /// budget of `Limits::max_dump_cells` JSON values, charged by every
    /// inflation and by the caller before it builds any JSON.
    pub fn dump_reader(&self) -> SectionReader<'_> {
        SectionReader {
            container: self,
            dump_budget: Some(self.limits.max_dump_cells),
            spent: Cell::new(0),
        }
    }
}

/// JSON values a dump builds per queued event (the object and its fields).
pub(crate) const VALUES_PER_EVENT: u64 = 6;
/// JSON values a dump builds per issuer mark.
pub(crate) const VALUES_PER_MARK: u64 = 3;
/// JSON values a dump builds per replay command.
pub(crate) const VALUES_PER_COMMAND: u64 = 8;
/// JSON values a dump builds per replay tick hash.
pub(crate) const VALUES_PER_HASH: u64 = 3;
/// JSON values a dump builds per column declaration of a table.
pub(crate) const VALUES_PER_COLUMN: u64 = 6;

/// How many elements a `postcard` payload may declare, and what each costs a dump.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Count {
    /// Most elements accepted.
    pub(crate) max: u64,
    /// Dump values charged per element, before the payload is deserialised.
    pub(crate) dump_values_each: u64,
}

/// The lists of strings inside the elements of a `postcard` `Vec`: the ceiling on
/// the outer list says nothing about them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Lists {
    /// Strings each element holds before its list.
    pub(crate) strings_before: u8,
    /// Most strings all the lists may declare together.
    pub(crate) max_total: u64,
}

/// Payload bytes that cost one dump value (a byte string becomes a longer
/// JSON string, a cell becomes a `Value`).
const DUMP_BYTES_PER_VALUE: u64 = 16;

/// The only way to get a section's contents out of a [`Container`].
///
/// Everything that opens a section (loading, dumping, replay) goes through
/// here, and nothing else in the crate can inflate or deserialise one: the
/// decompressor and `postcard` decoding are private to this module. Every call
/// states the largest inflated length it will accept; that is checked, with
/// the container-wide ceilings, **against the length the entry declares before
/// any buffer is reserved**. [`SectionReader::postcard`] also bounds the
/// element count a payload declares before the deserialiser sees it, and a
/// dump reader charges its budget for every byte inflated and every record
/// the caller is about to turn into JSON.
pub struct SectionReader<'a> {
    container: &'a Container,
    dump_budget: Option<u64>,
    spent: Cell<u64>,
}

impl SectionReader<'_> {
    /// Whether a section called `name` exists.
    pub fn has(&self, name: &str) -> bool {
        self.container.has_section(name)
    }

    /// The inflated bytes of section `name`, which must not exceed `max_len`
    /// (nor `Limits::max_section_len`).
    pub fn bytes(&self, name: &str, max_len: u64) -> Result<Vec<u8>, SaveError> {
        let container = self.container;
        let limits = &container.limits;
        let entry = container
            .header
            .section(name)
            .ok_or_else(|| SaveError::MissingSection(name.to_owned()))?;
        if entry.stored_len > limits.max_stored_section_len {
            return Err(SaveError::limit(
                format!("stored section `{name}`"),
                limits.max_stored_section_len,
                entry.stored_len,
            ));
        }
        let ceiling = max_len.min(limits.max_section_len);
        if entry.raw_len > ceiling {
            return Err(SaveError::limit(
                format!("inflated section `{name}`"),
                ceiling,
                entry.raw_len,
            ));
        }
        self.charge(entry.raw_len.div_ceil(DUMP_BYTES_PER_VALUE))?;
        let stored = stored_bytes(&container.bytes, entry)?;
        inflate(entry, stored)
    }

    /// The inflated bytes of section `name`, which must be exactly `len` long.
    /// A section that declares another length is refused before it is inflated.
    pub fn exact_bytes(&self, name: &str, len: u64) -> Result<Vec<u8>, SaveError> {
        if let Some(entry) = self.container.header.section(name)
            && entry.raw_len != len
        {
            return Err(SaveError::InflatedSizeMismatch {
                name: name.to_owned(),
                expected: len,
                actual: entry.raw_len,
            });
        }
        self.bytes(name, len)
    }

    /// Deserialises the `postcard` payload of section `name`.
    ///
    /// The section may inflate to at most `max_len` bytes. When `count` is
    /// given, the payload's leading element count (the first field must be a
    /// `Vec`) is checked against its ceiling and charged to the dump budget
    /// before deserialising. Trailing bytes are an error.
    pub(crate) fn postcard<T: serde::de::DeserializeOwned>(
        &self,
        name: &str,
        max_len: u64,
        count: Option<Count>,
    ) -> Result<T, SaveError> {
        let bytes = self.bytes(name, max_len)?;
        self.decode(name, &bytes, count)
    }

    /// As [`SectionReader::postcard`], for a payload whose elements hold lists:
    /// what the lists declare together is held to its ceiling before anything
    /// is deserialised.
    pub(crate) fn decode_lists<T: serde::de::DeserializeOwned>(
        &self,
        name: &str,
        max_len: u64,
        count: Count,
        lists: Lists,
    ) -> Result<T, SaveError> {
        let bytes = self.bytes(name, max_len)?;
        check_lists(name, &bytes, count.max, lists)?;
        self.decode(name, &bytes, Some(count))
    }

    fn decode<T: serde::de::DeserializeOwned>(
        &self,
        name: &str,
        bytes: &[u8],
        count: Option<Count>,
    ) -> Result<T, SaveError> {
        if let Some(count) = count {
            let declared = leading_count(name, bytes)?;
            if declared > count.max {
                return Err(SaveError::limit(
                    format!("elements in section `{name}`"),
                    count.max,
                    declared,
                ));
            }
            self.charge(declared.saturating_mul(count.dump_values_each))?;
        }
        let (value, rest) =
            postcard::take_from_bytes(bytes).map_err(|error| SaveError::malformed(name, error))?;
        if !rest.is_empty() {
            return Err(SaveError::malformed(
                name,
                "trailing bytes after the payload",
            ));
        }
        Ok(value)
    }

    /// Charges `values` JSON values to the dump budget (a no-op for a loading
    /// reader). A dump calls this with a count the file declares **before** it
    /// builds the JSON for those records.
    pub fn charge(&self, values: u64) -> Result<(), SaveError> {
        let Some(limit) = self.dump_budget else {
            return Ok(());
        };
        let spent = self.spent.get().saturating_add(values);
        self.spent.set(spent);
        if spent > limit {
            return Err(SaveError::limit("values in the dump", limit, spent));
        }
        Ok(())
    }

    /// Charges `bytes` of payload that will be rendered as text.
    pub fn charge_bytes(&self, bytes: u64) -> Result<(), SaveError> {
        self.charge(bytes.div_ceil(DUMP_BYTES_PER_VALUE))
    }
}

/// Walks a `Vec` of elements that end in a `Vec<String>`, allocating nothing, and
/// refuses it when the inner lists declare more than `lists.max_total` strings
/// together. An outer count above `max_elements` is left to the caller's check.
fn check_lists(
    section: &str,
    bytes: &[u8],
    max_elements: u64,
    lists: Lists,
) -> Result<(), SaveError> {
    fn take<'a, T: serde::Deserialize<'a>>(
        section: &str,
        rest: &mut &'a [u8],
    ) -> Result<T, SaveError> {
        let (value, after) = postcard::take_from_bytes(rest)
            .map_err(|error| SaveError::malformed(section, error))?;
        *rest = after;
        Ok(value)
    }
    let mut rest = bytes;
    let elements: u64 = take(section, &mut rest)?;
    if elements > max_elements {
        return Ok(());
    }
    let mut total = 0u64;
    for _ in 0..elements {
        // Skipped as bytes (the same encoding): whether they are UTF-8 is the
        // deserialiser's to say.
        for _ in 0..lists.strings_before {
            take::<&[u8]>(section, &mut rest)?;
        }
        let declared: u64 = take(section, &mut rest)?;
        total = total.saturating_add(declared);
        if total > lists.max_total {
            return Err(SaveError::limit(
                format!("elements in the lists of section `{section}`"),
                lists.max_total,
                total,
            ));
        }
        for _ in 0..declared {
            take::<&[u8]>(section, &mut rest)?;
        }
    }
    Ok(())
}

/// The element count a postcard `Vec` payload starts with (a LEB128 varint),
/// read without deserialising anything.
fn leading_count(section: &str, bytes: &[u8]) -> Result<u64, SaveError> {
    let mut value = 0u64;
    for (index, byte) in bytes.iter().take(10).enumerate() {
        value |= u64::from(byte & 0x7F) << (7 * index);
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(SaveError::malformed(
        section,
        "the element count is not a valid varint",
    ))
}

/// Inflates `stored` into exactly the `raw_len` the (already ceiling-checked)
/// entry declares. The decompressor is handed exactly that much room; a
/// stream that wants more is an error, never a bigger allocation.
fn inflate(entry: &SectionEntry, stored: &[u8]) -> Result<Vec<u8>, SaveError> {
    let expected = usize::try_from(entry.raw_len).map_err(|_| {
        SaveError::limit(
            format!("inflated section `{}`", entry.name),
            u64::from(u32::MAX),
            entry.raw_len,
        )
    })?;
    let decompress_error = |reason: String| SaveError::Decompress {
        name: entry.name.clone(),
        reason,
    };
    let inflated = match entry.codec {
        Codec::Raw => stored.to_vec(),
        Codec::Zstd => zstd::bulk::decompress(stored, expected)
            .map_err(|error| decompress_error(error.to_string()))?,
        Codec::Lz4 => lz4_flex::block::decompress(stored, expected)
            .map_err(|error| decompress_error(error.to_string()))?,
    };
    if inflated.len() != expected {
        return Err(SaveError::InflatedSizeMismatch {
            name: entry.name.clone(),
            expected: entry.raw_len,
            actual: inflated.len() as u64,
        });
    }
    Ok(inflated)
}

fn stored_bytes<'a>(bytes: &'a [u8], entry: &SectionEntry) -> Result<&'a [u8], SaveError> {
    let end = entry.offset.checked_add(entry.stored_len).ok_or_else(|| {
        SaveError::InvalidSectionTable(format!("section `{}` overflows", entry.name))
    })?;
    let range = usize::try_from(entry.offset)
        .ok()
        .zip(usize::try_from(end).ok())
        .filter(|(_, end)| *end <= bytes.len())
        .ok_or_else(|| SaveError::truncated(format!("section `{}`", entry.name)))?;
    Ok(&bytes[range.0..range.1])
}

fn verify_layout(
    header: &Header,
    body_start: u64,
    file_len: u64,
    limits: &Limits,
) -> Result<(), SaveError> {
    let mut seen = BTreeSet::new();
    let mut expected_offset = body_start;
    let mut total_raw = 0u64;
    for entry in &header.sections {
        if !seen.insert(entry.name.as_str()) {
            return Err(SaveError::DuplicateSection(entry.name.clone()));
        }
        if entry.stored_len > limits.max_stored_section_len {
            return Err(SaveError::limit(
                format!("stored section `{}`", entry.name),
                limits.max_stored_section_len,
                entry.stored_len,
            ));
        }
        if entry.raw_len > limits.max_section_len {
            return Err(SaveError::limit(
                format!("section `{}`", entry.name),
                limits.max_section_len,
                entry.raw_len,
            ));
        }
        total_raw = total_raw.saturating_add(entry.raw_len);
        if total_raw > limits.max_total_len {
            return Err(SaveError::limit(
                "total inflated length",
                limits.max_total_len,
                total_raw,
            ));
        }
        if entry.offset != expected_offset {
            return Err(SaveError::InvalidSectionTable(format!(
                "section `{}` starts at {}, expected {}",
                entry.name, entry.offset, expected_offset
            )));
        }
        expected_offset = entry.offset.checked_add(entry.stored_len).ok_or_else(|| {
            SaveError::InvalidSectionTable(format!("section `{}` overflows", entry.name))
        })?;
        if entry.codec == Codec::Raw && entry.stored_len != entry.raw_len {
            return Err(SaveError::InvalidSectionTable(format!(
                "raw section `{}` stores {} bytes but declares {}",
                entry.name, entry.stored_len, entry.raw_len
            )));
        }
        if expected_offset > file_len {
            return Err(SaveError::truncated(format!("section `{}`", entry.name)));
        }
    }
    if expected_offset < file_len {
        return Err(SaveError::TrailingBytes {
            extra: file_len - expected_offset,
        });
    }
    Ok(())
}
