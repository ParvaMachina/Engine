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
use std::marker::PhantomData;
use std::ops::ControlFlow;
use std::path::Path;

use serde::{Deserialize, Serialize};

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

/// What a queued event costs the budget of a dump. It is an object with a key of
/// its own for each of its five fields, which in memory takes what some fifty
/// plain cells take (measured 1.7 KB), so it is charged as much more than the
/// values it holds.
pub(crate) const VALUES_PER_EVENT: u64 = 64;
/// JSON values a dump builds per issuer mark.
pub(crate) const VALUES_PER_MARK: u64 = 3;
/// JSON values a dump builds per replay command it decodes and does not print:
/// the derived commands, the content swaps and the embedded contents.
pub(crate) const VALUES_PER_COMMAND: u64 = 8;
/// What a command the dump prints costs its budget: as a queued event, it is an
/// object with keys of its own (measured 1.8 KB).
pub(crate) const VALUES_PER_LISTED_COMMAND: u64 = 64;
/// What a printed command that was refused costs on top: its outcome is an
/// object of its own (measured 3 KB for the whole command).
pub(crate) const VALUES_PER_REFUSAL: u64 = 48;
/// What a tick hash costs a dump: it is an object too, with two keys (measured
/// 1.5 KB).
pub(crate) const VALUES_PER_HASH: u64 = 50;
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
/// any buffer is reserved**. `SectionReader::postcard` also bounds the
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
        let entry = self.entry_within(name, max_len)?;
        self.charge(entry.raw_len.div_ceil(DUMP_BYTES_PER_VALUE))?;
        let stored = stored_bytes(&self.container.bytes, entry)?;
        inflate(entry, stored)
    }

    /// The entry of section `name`, whose declared lengths are within `max_len`
    /// and the ceilings.
    fn entry_within(&self, name: &str, max_len: u64) -> Result<&SectionEntry, SaveError> {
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
        Ok(entry)
    }

    /// The first [`PREFIX_LEN`] bytes of section `name`, without inflating
    /// the rest: what a count at the head of a section is checked by before
    /// the memory for all of it is taken. `None` when the section is missing
    /// or declares fewer bytes, so that reading it in full costs next to
    /// nothing (and says what is wrong with it). A section that declares them
    /// and does not yield them is refused here: inflating it whole to find out
    /// why would take the memory the check is there to save.
    pub(crate) fn head(&self, name: &str) -> Result<Option<[u8; PREFIX_LEN]>, SaveError> {
        match self.container.header.section(name) {
            Some(entry) if entry.raw_len >= PREFIX_LEN as u64 => self
                .prefix(name)
                .map(Some)
                .ok_or_else(|| SaveError::Decompress {
                    name: name.to_owned(),
                    reason: "the head of the section does not decompress".into(),
                }),
            _ => Ok(None),
        }
    }

    fn prefix(&self, name: &str) -> Option<[u8; PREFIX_LEN]> {
        let entry = self.container.header.section(name)?;
        if entry.stored_len > self.container.limits.max_stored_section_len {
            return None;
        }
        let stored = stored_bytes(&self.container.bytes, entry).ok()?;
        match entry.codec {
            Codec::Raw => stored.first_chunk().copied(),
            Codec::Zstd => {
                let mut prefix = [0; PREFIX_LEN];
                let mut decoder = zstd::stream::read::Decoder::new(stored).ok()?;
                decoder.read_exact(&mut prefix).ok()?;
                Some(prefix)
            }
            Codec::Lz4 => lz4_prefix(stored),
        }
    }

    /// Hands the inflated bytes of section `name`, which must be exactly `len`
    /// long, to `sink` piece by piece, holding no more of them than the codec
    /// looks back at: what a list is checked by, record by record, before the
    /// memory for all of it is taken. Stops at the first error of `sink`.
    pub(crate) fn scan(
        &self,
        name: &str,
        len: u64,
        mut sink: impl FnMut(&[u8]) -> Result<(), SaveError>,
    ) -> Result<(), SaveError> {
        let entry = self.entry_within(name, u64::MAX)?;
        let wrong_length = |actual| SaveError::InflatedSizeMismatch {
            name: name.to_owned(),
            expected: len,
            actual,
        };
        if entry.raw_len != len {
            return Err(wrong_length(entry.raw_len));
        }
        let broken = |reason: String| SaveError::Decompress {
            name: name.to_owned(),
            reason,
        };
        let stored = stored_bytes(&self.container.bytes, entry)?;
        // A stream that goes on past its declared length is not followed there.
        let mut seen = 0u64;
        let mut take = |piece: &[u8]| {
            seen = seen.saturating_add(piece.len() as u64);
            if seen > len {
                return Err(wrong_length(seen));
            }
            sink(piece)
        };
        match entry.codec {
            Codec::Raw => take(stored),
            Codec::Zstd => {
                let mut decoder = zstd::stream::read::Decoder::new(stored)
                    .map_err(|error| broken(error.to_string()))?;
                let mut piece = vec![0; SCAN_PIECE];
                loop {
                    let read = decoder
                        .read(&mut piece)
                        .map_err(|error| broken(error.to_string()))?;
                    if read == 0 {
                        return Ok(());
                    }
                    take(&piece[..read])?;
                }
            }
            Codec::Lz4 => {
                let mut outcome = Ok(());
                let walked = lz4_walk(stored, |piece| match take(piece) {
                    Ok(()) => ControlFlow::Continue(()),
                    Err(error) => {
                        outcome = Err(error);
                        ControlFlow::Break(())
                    }
                });
                outcome?;
                walked.ok_or_else(|| broken("the block is broken".into()))
            }
        }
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

    /// As [`SectionReader::bytes`], for a payload that starts with the count of
    /// its elements: a count above `max` is refused before the section is
    /// inflated.
    fn counted_bytes(&self, name: &str, max_len: u64, max: u64) -> Result<Vec<u8>, SaveError> {
        self.entry_within(name, max_len)?;
        if let Some(head) = self.head(name)? {
            check_count(name, &head, max)?;
        }
        self.bytes(name, max_len)
    }

    /// Deserialises the `postcard` payload of section `name`.
    ///
    /// The section may inflate to at most `max_len` bytes. When `count` is
    /// given, the payload's leading element count (the first field must be a
    /// `Vec`) is checked against its ceiling before the section is inflated,
    /// and charged to the dump budget before deserialising. Trailing bytes are
    /// an error.
    pub(crate) fn postcard<T: serde::de::DeserializeOwned>(
        &self,
        name: &str,
        max_len: u64,
        count: Option<Count>,
    ) -> Result<T, SaveError> {
        let bytes = match count {
            Some(count) => self.counted_bytes(name, max_len, count.max)?,
            None => self.bytes(name, max_len)?,
        };
        self.decode(name, &bytes, count)
    }

    /// As [`SectionReader::postcard`] for a payload that is a `Vec` of `K`
    /// records, which are kept encoded instead of deserialised into one: every
    /// record is read once to check it, and the section's bytes become the
    /// buffer they are read from again.
    pub(crate) fn packed<K: Kind>(
        &self,
        name: &str,
        max_len: u64,
        count: Count,
    ) -> Result<Packed<K>, SaveError> {
        let mut bytes = self.counted_bytes(name, max_len, count.max)?;
        let declared = check_count(name, &bytes, count.max)?;
        self.charge(declared.saturating_mul(count.dump_values_each))?;
        let malformed = |error: postcard::Error| SaveError::malformed(name, error);
        let (_, records) = postcard::take_from_bytes::<u64>(&bytes).map_err(malformed)?;
        let prefix = bytes.len() - records.len();
        let mut rest = records;
        // A record takes at least a byte, so a count past the bytes ends early.
        let mut len = 0usize;
        for _ in 0..declared {
            rest = postcard::take_from_bytes::<K::Record<'_>>(rest)
                .map_err(malformed)?
                .1;
            len += 1;
        }
        if !rest.is_empty() {
            return Err(SaveError::malformed(
                name,
                "trailing bytes after the payload",
            ));
        }
        bytes.drain(..prefix);
        Ok(Packed {
            bytes,
            len,
            kind: PhantomData,
        })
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
        let bytes = self.counted_bytes(name, max_len, count.max)?;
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
            let declared = check_count(name, bytes, count.max)?;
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

/// What a [`Packed`] buffer holds: the borrowed form of its records.
pub(crate) trait Kind {
    /// One record, borrowing what it can from the buffer.
    type Record<'a>: Serialize + Deserialize<'a>;
}

/// Records kept in their `postcard` encoding, back to back. Filled by
/// [`Packed::push`] or, from a file, by [`SectionReader::packed`], so it only
/// ever holds records that decode.
pub(crate) struct Packed<K> {
    bytes: Vec<u8>,
    len: usize,
    kind: PhantomData<K>,
}

impl<K> Clone for Packed<K> {
    fn clone(&self) -> Self {
        Packed {
            bytes: self.bytes.clone(),
            len: self.len,
            kind: PhantomData,
        }
    }
}

impl<K> Default for Packed<K> {
    fn default() -> Self {
        Packed {
            bytes: Vec::new(),
            len: 0,
            kind: PhantomData,
        }
    }
}

/// Appends to a vector that stays borrowed.
struct Append<'a>(&'a mut Vec<u8>);

impl Extend<u8> for Append<'_> {
    fn extend<I: IntoIterator<Item = u8>>(&mut self, bytes: I) {
        self.0.extend(bytes);
    }
}

impl<K: Kind> Packed<K> {
    /// Number of records.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Appends `record`.
    pub(crate) fn push(&mut self, record: &K::Record<'_>) {
        let before = self.bytes.len();
        // Writing integers, strings and byte strings into memory cannot fail;
        // should it ever, the buffer keeps what it had.
        match postcard::to_extend(record, Append(&mut self.bytes)) {
            Ok(_) => self.len += 1,
            Err(_) => self.bytes.truncate(before),
        }
    }

    /// The record that starts at byte `offset`, and where the next one starts.
    pub(crate) fn read(&self, offset: usize) -> Option<(K::Record<'_>, usize)> {
        let rest = self.bytes.get(offset..).filter(|rest| !rest.is_empty())?;
        let (record, after) = postcard::take_from_bytes(rest).ok()?;
        Some((record, self.bytes.len() - after.len()))
    }

    /// The `postcard` payload of a `Vec` of these records: the count, then them.
    pub(crate) fn to_section(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.bytes.len() + 10);
        // The count is a `u64`; writing it into memory cannot fail.
        let _ = postcard::to_extend(&(self.len as u64), Append(&mut out));
        out.extend_from_slice(&self.bytes);
        out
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

/// The element count `bytes` starts with, refused when it is above `max`.
fn check_count(section: &str, bytes: &[u8], max: u64) -> Result<u64, SaveError> {
    let declared = leading_count(section, bytes)?;
    if declared > max {
        return Err(SaveError::limit(
            format!("elements in section `{section}`"),
            max,
            declared,
        ));
    }
    Ok(declared)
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

/// How much of a section [`SectionReader::prefix`] gives.
pub(crate) const PREFIX_LEN: usize = 16;

/// How much of a zstd section [`SectionReader::scan`] reads at a time.
const SCAN_PIECE: usize = 1 << 16;

/// The first bytes an lz4 block decodes to; nothing past them is read.
fn lz4_prefix(block: &[u8]) -> Option<[u8; PREFIX_LEN]> {
    let mut prefix = [0; PREFIX_LEN];
    let mut filled = 0;
    lz4_walk(block, |piece| {
        let take = piece.len().min(PREFIX_LEN - filled);
        prefix[filled..filled + take].copy_from_slice(&piece[..take]);
        filled += take;
        if filled == PREFIX_LEN {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })?;
    (filled == PREFIX_LEN).then_some(prefix)
}

/// The farthest back a match of an lz4 block reaches.
const LZ4_REACH: usize = 1 << 16;

/// Follows the sequences of an lz4 block and hands what they decode to `sink`,
/// piece by piece, until the block ends or `sink` has had enough. The block
/// decoder of `lz4_flex` only fills a buffer that holds everything; this keeps
/// no more than a match can reach back to. `None` for a block that is broken.
fn lz4_walk(mut block: &[u8], mut sink: impl FnMut(&[u8]) -> ControlFlow<()>) -> Option<()> {
    fn byte(block: &mut &[u8]) -> Option<u8> {
        let (first, rest) = block.split_first()?;
        *block = rest;
        Some(*first)
    }
    /// A length of the token, continued by further bytes while they are full.
    fn length(block: &mut &[u8], nibble: u8) -> Option<usize> {
        let mut length = usize::from(nibble);
        if nibble == 15 {
            loop {
                let more = byte(block)?;
                length = length.saturating_add(usize::from(more));
                if more != u8::MAX {
                    break;
                }
            }
        }
        Some(length)
    }
    /// Gives the bytes from `from` on, then drops what no match can reach.
    fn give(
        window: &mut Vec<u8>,
        from: usize,
        sink: &mut impl FnMut(&[u8]) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let flow = sink(&window[from..]);
        if window.len() > 2 * LZ4_REACH {
            window.drain(..window.len() - LZ4_REACH);
        }
        flow
    }

    let mut window = Vec::new();
    loop {
        let token = byte(&mut block)?;
        let literals = length(&mut block, token >> 4)?;
        // A block cut short still gives the literals it has.
        for piece in block[..literals.min(block.len())].chunks(LZ4_REACH) {
            let from = window.len();
            window.extend_from_slice(piece);
            if give(&mut window, from, &mut sink).is_break() {
                return Some(());
            }
        }
        block = block.get(literals..)?;
        // The last sequence is literals alone.
        if block.is_empty() {
            return Some(());
        }
        let offset = usize::from(u16::from_le_bytes([byte(&mut block)?, byte(&mut block)?]));
        if offset == 0 || offset > window.len() {
            return None;
        }
        // A match is at least four bytes and may run into its own output.
        let mut left = length(&mut block, token & 15)?.saturating_add(4);
        // What it writes repeats every `offset` bytes, so a copy may start any
        // whole number of periods back, and grows as there are more of them.
        let mut repeated = offset;
        while left > 0 {
            let back = repeated.min(LZ4_REACH) / offset * offset;
            let count = left.min(back);
            let from = window.len();
            window.extend_from_within(from - back..from - back + count);
            left -= count;
            repeated = repeated.saturating_add(count);
            if give(&mut window, from, &mut sink).is_break() {
                return Some(());
            }
        }
    }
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

#[cfg(test)]
mod tests {
    use std::ops::ControlFlow;

    use super::{Container, PREFIX_LEN, lz4_prefix, lz4_walk};
    use crate::codec::Codec;
    use crate::error::SaveError;
    use crate::header::{ContainerKind, Header};
    use crate::limits::Limits;
    use crate::section::SectionEntry;

    /// A frame that asks the streaming decoder for a larger window than it
    /// gives, and that the one-shot decoder inflates all the same. Its head
    /// cannot be read, so it must not be inflated to count what it holds.
    #[test]
    fn a_section_whose_head_does_not_decompress_is_not_inflated_to_be_counted() {
        const LEN: u8 = 64;
        // Magic; a frame with a window descriptor and a 4-byte content size; a
        // window of 2^28 bytes; the size; one last raw block holding it all.
        let mut frame = vec![0x28, 0xB5, 0x2F, 0xFD, 0x80, 18 << 3, LEN, 0, 0, 0];
        frame.extend_from_slice(&[(LEN << 3) | 1, LEN >> 5, 0]);
        frame.extend_from_slice(&[0; LEN as usize]);
        assert_eq!(
            zstd::bulk::decompress(&frame, usize::from(LEN)).unwrap(),
            [0; LEN as usize]
        );

        let limits = Limits::default();
        let mut header = Header::new(ContainerKind::Save, "g", "1");
        header.sections = vec![SectionEntry {
            name: "sim/state".to_owned(),
            schema_version: 1,
            codec: Codec::Zstd,
            offset: 0,
            stored_len: frame.len() as u64,
            raw_len: u64::from(LEN),
            crc32: crc32fast::hash(&frame),
        }];
        let container = Container {
            header,
            bytes: frame,
            limits,
        };
        let error = container.reader().head("sim/state").unwrap_err();
        assert!(matches!(error, SaveError::Decompress { .. }), "{error}");
    }

    /// The prefix of a block is the first bytes it was compressed from, through
    /// literals of any length and matches that run into their own output.
    #[test]
    fn the_prefix_of_an_lz4_block_is_the_head_of_what_it_holds() {
        let mut state = 1u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            state >> 33
        };
        for round in 0..2_000u64 {
            let alphabet = 1 + round % 7;
            let period = 1 + next() % 20;
            let random = next() % 40;
            let data: Vec<u8> = (0..16 + next() % 600)
                .map(|at| {
                    if at < random {
                        next() as u8
                    } else if round % 2 == 0 {
                        (at % period) as u8
                    } else {
                        (next() % alphabet) as u8
                    }
                })
                .collect();
            let block = lz4_flex::block::compress(&data);
            assert_eq!(
                lz4_prefix(&block).as_ref(),
                data.first_chunk::<PREFIX_LEN>(),
                "{data:?}"
            );
        }
    }

    /// Data far longer than what the walk keeps, with matches near and far.
    #[test]
    fn the_walk_of_an_lz4_block_gives_all_it_holds() {
        let mut state = 1u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            state >> 33
        };
        let mut data = Vec::new();
        while data.len() < 700_000 {
            match next() % 4 {
                // A long run, a short period, a far repeat, noise.
                0 => data.resize(data.len() + (next() % 200_000) as usize, 7),
                1 => {
                    let period = 1 + next() % 300;
                    data.extend((0..next() % 5_000).map(|at| (at % period) as u8));
                }
                2 => {
                    let back = data.len().min(1 + (next() % 70_000) as usize);
                    let from = data.len() - back;
                    data.extend_from_within(from..from + back.min(1_000));
                }
                _ => data.extend((0..next() % 3_000).map(|_| next() as u8)),
            }
        }
        let block = lz4_flex::block::compress(&data);
        let mut walked = Vec::new();
        let done = lz4_walk(&block, |piece| {
            walked.extend_from_slice(piece);
            ControlFlow::Continue(())
        });
        assert_eq!(done, Some(()));
        assert!(walked == data, "{} of {} bytes", walked.len(), data.len());
    }

    /// A block is untrusted: whatever a damaged one says, the walk ends.
    #[test]
    fn the_walk_of_a_damaged_lz4_block_ends() {
        let mut state = 1u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            state >> 33
        };
        let data: Vec<u8> = (0..100_000u32).map(|at| (at / 7 % 251) as u8).collect();
        let sound = lz4_flex::block::compress(&data);
        for round in 0..3_000 {
            let block: Vec<u8> = if round % 2 == 0 {
                (0..next() % 200).map(|_| next() as u8).collect()
            } else {
                let mut damaged = sound.clone();
                for _ in 0..1 + next() % 4 {
                    let at = next() as usize % damaged.len();
                    damaged[at] = next() as u8;
                }
                damaged.truncate(1 + next() as usize % damaged.len());
                damaged
            };
            let mut walked = 0;
            lz4_walk(&block, |piece| {
                walked += piece.len();
                if walked > 1 << 20 {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            });
        }
    }

    #[test]
    fn a_short_or_broken_lz4_block_has_no_prefix() {
        assert_eq!(lz4_prefix(&lz4_flex::block::compress(b"short")), None);
        let block = lz4_flex::block::compress(&[7; 100]);
        for end in 0..4 {
            assert_eq!(lz4_prefix(&block[..end]), None);
        }
        // A match before anything was written.
        assert_eq!(lz4_prefix(&[0x00, 1, 0]), None);
        // A length that never ends.
        assert_eq!(lz4_prefix(&[0xF0, 255, 255, 255]), None);
    }
}
