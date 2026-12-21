//! The container header, readable without loading the world.
//!
//! ```text
//! magic "PRVA"|"PRVR" | container_ver u16 | header_len u32 | header bytes | crc32 u32
//! header bytes: game_id | game_ver | content_fp [32] | map_fp [32] | tick u64
//!               | seed u64 | world_hash u64 | save_schema u32 (container_ver >= 2)
//!               | section_count u32 | section entries
//! section entry: name | schema_ver u16 | codec u8 | offset u64 | stored_len u64
//!                | raw_len u64 | crc32 u32
//! ```
//!
//! All integers are little-endian; strings are a `u16` length and UTF-8 bytes.
//! The trailing CRC covers everything before it. [`Header::read`] consumes only
//! that prefix, so a launcher can show "game, version, tick, content" for a
//! save without touching its sections.
//!
//! `save_schema` is the game's own save version (ADR-018): a loader that finds an
//! older one runs the game's migration steps over the file. Container version 1
//! had no such field; a version 1 header reads as save schema 1.

use std::io::Read;

use crate::codec::Codec;
use crate::error::SaveError;
use crate::limits::Limits;
use crate::section::{SectionEntry, validate_name};

/// Container version written by this build. Version 1 files (no `save_schema`
/// in the header) are still read.
pub const FORMAT_VERSION: u16 = 2;

/// First container version whose header carries `save_schema`.
const SAVE_SCHEMA_SINCE: u16 = 2;

/// Save schema of a file that does not say (container version 1).
pub const DEFAULT_SAVE_SCHEMA: u32 = 1;

const MAGIC_SAVE: [u8; 4] = *b"PRVA";
const MAGIC_REPLAY: [u8; 4] = *b"PRVR";
/// Magic (4), version (2) and header length (4).
const PREFIX_LEN: usize = 10;
/// Smallest section entry: empty name, no payload fields beyond the fixed ones.
const MIN_ENTRY_LEN: usize = 2 + 2 + 1 + 8 + 8 + 8 + 4;

/// What a container holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerKind {
    /// A save: the world at one tick.
    Save,
    /// A replay: a start plus the command log and tick hashes.
    Replay,
}

impl ContainerKind {
    fn magic(self) -> [u8; 4] {
        match self {
            ContainerKind::Save => MAGIC_SAVE,
            ContainerKind::Replay => MAGIC_REPLAY,
        }
    }

    fn label(self) -> &'static str {
        match self {
            ContainerKind::Save => "save",
            ContainerKind::Replay => "replay",
        }
    }
}

/// The container header. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// Save or replay.
    pub kind: ContainerKind,
    /// Container version the file declares.
    pub format_version: u16,
    /// Identifier of the game that wrote the file.
    pub game_id: String,
    /// Version of that game (semver text).
    pub game_version: String,
    /// Fingerprint of the content the world was built from.
    pub content_fingerprint: [u8; 32],
    /// Fingerprint of the baked map.
    pub map_fingerprint: [u8; 32],
    /// Tick of the saved world (for a replay: its start tick).
    pub tick: u64,
    /// World seed of the random streams.
    pub seed: u64,
    /// World hash the file describes (for a replay: the hash after its last tick).
    pub world_hash: u64,
    /// The game's save schema (`1` is the first; container version 1 files
    /// have no field and read as `1`).
    pub save_schema: u32,
    /// The section table.
    pub sections: Vec<SectionEntry>,
}

impl Header {
    /// A header without sections; the container writer fills the table in.
    pub fn new(kind: ContainerKind, game_id: &str, game_version: &str) -> Header {
        Header {
            kind,
            format_version: FORMAT_VERSION,
            game_id: game_id.to_owned(),
            game_version: game_version.to_owned(),
            content_fingerprint: [0; 32],
            map_fingerprint: [0; 32],
            tick: 0,
            seed: 0,
            world_hash: 0,
            save_schema: DEFAULT_SAVE_SCHEMA,
            sections: Vec::new(),
        }
    }

    /// The section called `name`.
    pub fn section(&self, name: &str) -> Option<&SectionEntry> {
        self.sections.iter().find(|entry| entry.name == name)
    }

    /// Encodes the whole prefix: magic, version, length, header bytes and CRC.
    pub fn encode(&self, limits: &Limits) -> Result<Vec<u8>, SaveError> {
        let mut body = Vec::new();
        put_str(&mut body, &self.game_id, limits)?;
        put_str(&mut body, &self.game_version, limits)?;
        body.extend_from_slice(&self.content_fingerprint);
        body.extend_from_slice(&self.map_fingerprint);
        body.extend_from_slice(&self.tick.to_le_bytes());
        body.extend_from_slice(&self.seed.to_le_bytes());
        body.extend_from_slice(&self.world_hash.to_le_bytes());
        if self.format_version >= SAVE_SCHEMA_SINCE {
            body.extend_from_slice(&self.save_schema.to_le_bytes());
        } else if self.save_schema != DEFAULT_SAVE_SCHEMA {
            return Err(SaveError::InvalidHeader(
                "container version 1 cannot carry a save schema".into(),
            ));
        }
        let count = u32::try_from(self.sections.len())
            .map_err(|_| SaveError::limit("section count", u64::from(u32::MAX), u64::MAX))?;
        if count > limits.max_sections {
            return Err(SaveError::limit(
                "section count",
                u64::from(limits.max_sections),
                u64::from(count),
            ));
        }
        body.extend_from_slice(&count.to_le_bytes());
        for entry in &self.sections {
            put_str(&mut body, &entry.name, limits)?;
            body.extend_from_slice(&entry.schema_version.to_le_bytes());
            body.push(entry.codec.to_byte());
            body.extend_from_slice(&entry.offset.to_le_bytes());
            body.extend_from_slice(&entry.stored_len.to_le_bytes());
            body.extend_from_slice(&entry.raw_len.to_le_bytes());
            body.extend_from_slice(&entry.crc32.to_le_bytes());
        }
        let body_len = u32::try_from(body.len())
            .ok()
            .filter(|len| *len <= limits.max_header_len)
            .ok_or_else(|| {
                SaveError::limit(
                    "header length",
                    u64::from(limits.max_header_len),
                    body.len() as u64,
                )
            })?;
        let mut out = Vec::with_capacity(PREFIX_LEN + body.len() + 4);
        out.extend_from_slice(&self.kind.magic());
        out.extend_from_slice(&self.format_version.to_le_bytes());
        out.extend_from_slice(&body_len.to_le_bytes());
        out.extend_from_slice(&body);
        let crc = crc32fast::hash(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        Ok(out)
    }

    /// Reads and verifies the header prefix of a container of `kind` from
    /// `reader`, consuming nothing past it. Returns the header and the offset
    /// at which the section bytes start.
    pub fn read<R: Read>(
        reader: &mut R,
        kind: ContainerKind,
        limits: &Limits,
    ) -> Result<(Header, u64), SaveError> {
        let mut prefix = [0u8; PREFIX_LEN];
        read_exact(reader, &mut prefix, "the header prefix")?;
        if prefix[..4] != kind.magic() {
            return Err(SaveError::BadMagic {
                expected: kind.label(),
            });
        }
        let format_version = u16::from_le_bytes([prefix[4], prefix[5]]);
        if format_version == 0 || format_version > FORMAT_VERSION {
            return Err(SaveError::UnsupportedVersion {
                what: "container".into(),
                found: u32::from(format_version),
                supported: u32::from(FORMAT_VERSION),
            });
        }
        let body_len = u32::from_le_bytes([prefix[6], prefix[7], prefix[8], prefix[9]]);
        if body_len > limits.max_header_len {
            return Err(SaveError::limit(
                "header length",
                u64::from(limits.max_header_len),
                u64::from(body_len),
            ));
        }
        let mut rest = vec![0u8; body_len as usize + 4];
        read_exact(reader, &mut rest, "the header")?;
        let (body, crc_bytes) = rest.split_at(body_len as usize);
        let mut crc = crc32fast::Hasher::new();
        crc.update(&prefix);
        crc.update(body);
        let stored_crc =
            u32::from_le_bytes([crc_bytes[0], crc_bytes[1], crc_bytes[2], crc_bytes[3]]);
        if crc.finalize() != stored_crc {
            return Err(SaveError::HeaderCrcMismatch);
        }
        let header = parse_body(body, kind, format_version, limits)?;
        let body_start = (PREFIX_LEN + rest.len()) as u64;
        Ok((header, body_start))
    }
}

fn read_exact<R: Read>(reader: &mut R, buf: &mut [u8], what: &str) -> Result<(), SaveError> {
    reader.read_exact(buf).map_err(|error| {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            SaveError::truncated(what)
        } else {
            SaveError::Io(error)
        }
    })
}

fn put_str(out: &mut Vec<u8>, value: &str, limits: &Limits) -> Result<(), SaveError> {
    let len = value.len() as u64;
    if len > u64::from(limits.max_name_len) {
        return Err(SaveError::limit(
            "string length",
            u64::from(limits.max_name_len),
            len,
        ));
    }
    out.extend_from_slice(&(value.len() as u16).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

/// Bounded cursor over the header bytes.
struct Cursor<'a> {
    bytes: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], SaveError> {
        if self.bytes.len() < len {
            return Err(SaveError::InvalidHeader(
                "the header ends before its fields do".into(),
            ));
        }
        let (head, tail) = self.bytes.split_at(len);
        self.bytes = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], SaveError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, SaveError> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16, SaveError> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    fn u32(&mut self) -> Result<u32, SaveError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, SaveError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn string(&mut self, limits: &Limits) -> Result<String, SaveError> {
        let len = self.u16()?;
        if len > limits.max_name_len {
            return Err(SaveError::limit(
                "string length",
                u64::from(limits.max_name_len),
                u64::from(len),
            ));
        }
        let bytes = self.take(usize::from(len))?;
        String::from_utf8(bytes.to_vec())
            .map_err(|_| SaveError::InvalidHeader("a string is not valid UTF-8".into()))
    }
}

fn parse_body(
    body: &[u8],
    kind: ContainerKind,
    format_version: u16,
    limits: &Limits,
) -> Result<Header, SaveError> {
    let mut cursor = Cursor { bytes: body };
    let game_id = cursor.string(limits)?;
    let game_version = cursor.string(limits)?;
    let content_fingerprint = cursor.array::<32>()?;
    let map_fingerprint = cursor.array::<32>()?;
    let tick = cursor.u64()?;
    let seed = cursor.u64()?;
    let world_hash = cursor.u64()?;
    let save_schema = if format_version >= SAVE_SCHEMA_SINCE {
        let schema = cursor.u32()?;
        if schema == 0 {
            return Err(SaveError::InvalidHeader(
                "save schema 0 does not exist".into(),
            ));
        }
        schema
    } else {
        DEFAULT_SAVE_SCHEMA
    };
    let count = cursor.u32()?;
    if count > limits.max_sections {
        return Err(SaveError::limit(
            "section count",
            u64::from(limits.max_sections),
            u64::from(count),
        ));
    }
    // The entries must fit in what is left, which also bounds the allocation.
    if (count as usize).saturating_mul(MIN_ENTRY_LEN) > cursor.bytes.len() {
        return Err(SaveError::InvalidHeader(
            "the section count does not fit the header".into(),
        ));
    }
    let mut sections = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let name = cursor.string(limits)?;
        validate_name(&name, limits)?;
        let schema_version = cursor.u16()?;
        let codec = Codec::from_byte(cursor.u8()?, &name)?;
        sections.push(SectionEntry {
            offset: cursor.u64()?,
            stored_len: cursor.u64()?,
            raw_len: cursor.u64()?,
            crc32: cursor.u32()?,
            name,
            schema_version,
            codec,
        });
    }
    if !cursor.bytes.is_empty() {
        return Err(SaveError::InvalidHeader(
            "bytes remain after the section table".into(),
        ));
    }
    Ok(Header {
        kind,
        format_version,
        game_id,
        game_version,
        content_fingerprint,
        map_fingerprint,
        tick,
        seed,
        world_hash,
        save_schema,
        sections,
    })
}
