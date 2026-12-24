//! Sections: the named, checksummed, separately compressed parts of a container.
//!
//! The section table in the header lists every section with its codec, where
//! its stored bytes sit, how long they are before and after compression, and
//! their CRC-32. A table is saved as one `meta` section plus one section per
//! canonical column, so a reader can inflate only what it needs and a column
//! compresses with its own kind of data beside it.

use crate::codec::Codec;
use crate::error::SaveError;
use crate::limits::Limits;

/// Schema version written for every section by this build, and the newest a
/// loader reads. A section declaring a newer one is refused
/// (`SaveError::UnsupportedVersion`).
pub const SECTION_SCHEMA_VERSION: u16 = 1;

/// The oldest section schema a loader reads. Anything older would need a
/// section-level migration, which does not exist yet: version 1 is the first
/// (game-level changes go through the save schema and its migration steps).
pub const MIN_SECTION_SCHEMA_VERSION: u16 = 1;

/// Names of the well-known sections.
pub mod names {
    /// The scheduled event queue (canonical bytes of `EventQueue`).
    pub const EVENTS: &str = "sim/events";
    /// Simulation state that is not a table (issuer sequence marks).
    pub const SIM_STATE: &str = "sim/state";
    /// Replay: settings and bookkeeping.
    pub const REPLAY_META: &str = "replay/meta";
    /// Replay: the embedded start save.
    pub const REPLAY_START: &str = "replay/start";
    /// Replay: the command log.
    pub const REPLAY_COMMANDS: &str = "replay/commands";
    /// Replay: the tick hashes.
    pub const REPLAY_HASHES: &str = "replay/hashes";

    const CONTENT_IDS_PREFIX: &str = "content_ids/";
    const SCOPE_TABLES_PREFIX: &str = "scope_tables/";
    const TABLE_PREFIX: &str = "table/";
    const META_SUFFIX: &str = "/meta";
    const COLUMN_INFIX: &str = "/col/";

    /// The section holding the id table of content kind `kind` (index -> id).
    pub fn content_ids(kind: &str) -> String {
        format!("{CONTENT_IDS_PREFIX}{kind}")
    }

    /// The content kind a `content_ids/<kind>` section belongs to.
    pub fn content_kind_of(section: &str) -> Option<&str> {
        section
            .strip_prefix(CONTENT_IDS_PREFIX)
            .filter(|kind| !kind.is_empty())
    }

    /// The section holding, for content kind `kind`, the table each content
    /// item was scoped to when the save was written (the tables an indexed row reference points
    /// into, declared with `TableRegistry::declare_event_payloads`).
    pub fn scope_tables(kind: &str) -> String {
        format!("{SCOPE_TABLES_PREFIX}{kind}")
    }

    /// The content kind a `scope_tables/<kind>` section belongs to.
    pub fn scope_kind_of(section: &str) -> Option<&str> {
        section
            .strip_prefix(SCOPE_TABLES_PREFIX)
            .filter(|kind| !kind.is_empty())
    }

    /// The `meta` section of table `table`.
    pub fn table_meta(table: &str) -> String {
        format!("{TABLE_PREFIX}{table}{META_SUFFIX}")
    }

    /// The section holding `column` of `table`.
    pub fn table_column(table: &str, column: &str) -> String {
        format!("{TABLE_PREFIX}{table}{COLUMN_INFIX}{column}")
    }

    /// The table a `meta` section name belongs to.
    pub fn table_of_meta(section: &str) -> Option<&str> {
        section
            .strip_prefix(TABLE_PREFIX)?
            .strip_suffix(META_SUFFIX)
            .filter(|table| !table.contains('/'))
    }

    /// Whether `section` is a column section (of any table).
    pub fn is_column_section(section: &str) -> bool {
        section
            .strip_prefix(TABLE_PREFIX)
            .is_some_and(|rest| rest.contains(COLUMN_INFIX))
    }
}

/// A section as the section table lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionEntry {
    /// Unique name.
    pub name: String,
    /// Schema version of the section's payload.
    pub schema_version: u16,
    /// How the stored bytes are compressed.
    pub codec: Codec,
    /// Offset of the stored bytes from the start of the file.
    pub offset: u64,
    /// Length of the stored bytes.
    pub stored_len: u64,
    /// Length of the bytes once inflated.
    pub raw_len: u64,
    /// CRC-32 of the stored bytes.
    pub crc32: u32,
}

/// A section to be written: its inflated payload and the codec asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    /// Unique name.
    pub name: String,
    /// Schema version of the payload.
    pub schema_version: u16,
    /// Codec requested (tiny payloads are stored raw regardless).
    pub codec: Codec,
    /// The payload.
    pub raw: Vec<u8>,
}

impl Section {
    /// A section at the current schema version.
    pub fn new(name: impl Into<String>, codec: Codec, raw: Vec<u8>) -> Section {
        Section {
            name: name.into(),
            schema_version: SECTION_SCHEMA_VERSION,
            codec,
            raw,
        }
    }
}

/// Checks that `name` is acceptable as a section name.
pub(crate) fn validate_name(name: &str, limits: &Limits) -> Result<(), SaveError> {
    if name.is_empty() {
        return Err(SaveError::InvalidSectionTable("empty section name".into()));
    }
    let len = name.len() as u64;
    if len > u64::from(limits.max_name_len) {
        return Err(SaveError::limit(
            "section name length",
            u64::from(limits.max_name_len),
            len,
        ));
    }
    if !name.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(SaveError::InvalidSectionTable(format!(
            "section name `{}` has characters outside printable ASCII",
            name.escape_debug()
        )));
    }
    Ok(())
}
