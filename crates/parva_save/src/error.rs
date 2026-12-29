//! The single error type of the crate.
//!
//! Every way a save, a replay or a file write can fail is its own variant, so a
//! caller (and a test) can tell a truncated file from a corrupted one from a
//! hostile one. Reading never panics: malformed input is always an error.

use std::io;

/// Why a save or replay could not be written, read or restored.
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    /// An I/O operation failed.
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    /// The file does not start with the expected magic.
    #[error("not a ParvaMachina {expected} file (bad magic)")]
    BadMagic {
        /// What was expected: `save` or `replay`.
        expected: &'static str,
    },
    /// A version number is newer than this build reads: the container format,
    /// a section's schema or the game's save schema.
    #[error("unsupported {what} version {found} (this build reads up to {supported})")]
    UnsupportedVersion {
        /// What carries the version: `container`, a section or `save schema`.
        what: String,
        /// Version the file declares.
        found: u32,
        /// Newest version this build reads.
        supported: u32,
    },
    /// The save is older than this build's save schema and no chain of
    /// migration steps leads from one to the other.
    #[error("no migration path from save schema {from} to {to}")]
    NoMigrationPath {
        /// Save schema the file declares.
        from: u32,
        /// Save schema this build needs.
        to: u32,
    },
    /// A migration step or the content id remapping could not be applied.
    #[error("migration {step} failed: {reason}")]
    MigrationFailed {
        /// The step or stage that failed.
        step: String,
        /// Why.
        reason: String,
    },
    /// A command waiting in the queue for its tick cannot be carried over to
    /// changed content or moved rows: its type declared no payload layout
    /// (`TableRegistry::declare_command_payloads`), or a reference in it or its
    /// issuer cannot be mapped. It is never dropped. A lost content id or option
    /// is [`SaveError::MissingContentId`], as for any other reference.
    #[error("the queued command `{command}` (due at tick {tick}) cannot be carried over: {reason}")]
    UnmappableCommand {
        /// The tick it was to run at.
        tick: u64,
        /// The command kind.
        command: String,
        /// Why.
        reason: String,
    },
    /// A content reference points at an id the current content no longer has.
    #[error("content.missing_id: `{id}` of kind `{kind}` is not in the current content")]
    MissingContentId {
        /// The content kind.
        kind: String,
        /// The id the save refers to.
        id: String,
    },
    /// A content reference cell points past its kind's id table.
    #[error(
        "table `{table}`, column `{column}`, row {row}: content index {index} is out of range (kind `{kind}` has {len} ids)"
    )]
    ContentRefOutOfRange {
        /// The table.
        table: String,
        /// The content reference column.
        column: String,
        /// The row holding the reference.
        row: u64,
        /// The index in the cell.
        index: u32,
        /// The content kind.
        kind: String,
        /// How many ids the kind has.
        len: u64,
    },
    /// A content item is scoped to another table than it was when the save was
    /// written: the row references saved under it point into the old table.
    #[error(
        "`{id}` of kind `{kind}` was scoped to table `{saved}` when the save was written and is scoped to `{current}` now (`{label}`); rewrite or drop the rows and events that refer to it in a migration step, then accept the change with MigrationOp::AcceptScopeChange"
    )]
    ScopeTableChanged {
        /// The content kind.
        kind: String,
        /// The content id.
        id: String,
        /// Which declaration names the table (a row column or an event payload field).
        label: String,
        /// The table the save was written with.
        saved: String,
        /// The table the game declares now.
        current: String,
    },
    /// The registry is configured inconsistently (a migration step, a content
    /// reference declaration or the id tables).
    #[error("table registry: {0}")]
    Registry(String),
    /// The file ends before a structure does.
    #[error("the file is truncated while reading {what}")]
    Truncated {
        /// The structure being read.
        what: String,
    },
    /// Bytes follow the last section.
    #[error("{extra} unexpected bytes follow the last section")]
    TrailingBytes {
        /// How many.
        extra: u64,
    },
    /// The header checksum does not match.
    #[error("the header checksum does not match")]
    HeaderCrcMismatch,
    /// A section checksum does not match its stored bytes.
    #[error("section `{name}` is corrupted (checksum mismatch)")]
    SectionCrcMismatch {
        /// The section.
        name: String,
    },
    /// The header is structurally invalid.
    #[error("invalid header: {0}")]
    InvalidHeader(String),
    /// A section table entry is invalid or does not fit the file.
    #[error("invalid section table: {0}")]
    InvalidSectionTable(String),
    /// A length or count exceeds a configured ceiling.
    #[error("{what} is {actual}, above the limit of {limit}")]
    LimitExceeded {
        /// What was measured.
        what: String,
        /// The ceiling.
        limit: u64,
        /// What the file (or the writer) asked for.
        actual: u64,
    },
    /// The section's codec byte is unknown.
    #[error("section `{name}` uses unknown codec {codec}")]
    UnknownCodec {
        /// The section.
        name: String,
        /// The codec byte.
        codec: u8,
    },
    /// Decompression failed.
    #[error("section `{name}` does not decompress: {reason}")]
    Decompress {
        /// The section.
        name: String,
        /// Why.
        reason: String,
    },
    /// A section inflated to a different length than its entry declares.
    #[error("section `{name}` inflates to {actual} bytes, its entry declares {expected}")]
    InflatedSizeMismatch {
        /// The section.
        name: String,
        /// Declared length.
        expected: u64,
        /// Actual length.
        actual: u64,
    },
    /// A section the loader needs is absent.
    #[error("section `{0}` is missing")]
    MissingSection(String),
    /// Two sections share a name.
    #[error("section `{0}` appears twice")]
    DuplicateSection(String),
    /// A section the loader does not know.
    #[error("unknown section `{0}`")]
    UnknownSection(String),
    /// A section payload does not decode.
    #[error("section `{section}` is malformed: {reason}")]
    MalformedSection {
        /// The section.
        section: String,
        /// Why.
        reason: String,
    },
    /// A table whose size the game fixes ([`TableRegistry::set_row_count`]) has
    /// another number of rows (slots).
    ///
    /// [`TableRegistry::set_row_count`]: crate::TableRegistry::set_row_count
    #[error("table `{table}` has {actual} rows where the game has {expected}")]
    RowCount {
        /// The table.
        table: String,
        /// Rows the game has.
        expected: u64,
        /// Rows the file (or the world being written) has.
        actual: u64,
    },
    /// The save holds a table the registry does not know, or the registry
    /// knows a table the save lacks.
    #[error("table `{0}` does not match the registered tables")]
    TableMismatch(String),
    /// A column was read as a type it does not hold.
    #[error("column `{column}` holds `{found}` cells, not `{wanted}`")]
    CellType {
        /// The column.
        column: String,
        /// Its declared type.
        found: String,
        /// The type asked for.
        wanted: String,
    },
    /// A column does not match the table's declaration.
    #[error("table `{table}`, column `{column}`: {reason}")]
    ColumnMismatch {
        /// The table.
        table: String,
        /// The column.
        column: String,
        /// What is wrong.
        reason: String,
    },
    /// A relation cell points past the target table's slots.
    #[error(
        "table `{table}`, column `{column}`, row {row}: id index {index} is out of range (`{target}` has {slots} slots)"
    )]
    IdOutOfRange {
        /// The table.
        table: String,
        /// The relation column.
        column: String,
        /// The row holding the id.
        row: u64,
        /// The id's slot index.
        index: u32,
        /// The table the id points into.
        target: String,
        /// That table's slot count.
        slots: u64,
    },
    /// The slot allocator state is inconsistent.
    #[error("table `{table}`: invalid slot allocator state: {reason}")]
    InvalidArena {
        /// The table.
        table: String,
        /// What is wrong.
        reason: String,
    },
    /// The save was written by another game.
    #[error("the save belongs to game `{found}`, expected `{expected}`")]
    GameMismatch {
        /// Expected game id.
        expected: String,
        /// The save's game id.
        found: String,
    },
    /// The save was made with different content.
    #[error("the save was made with different content (fingerprint mismatch)")]
    ContentMismatch,
    /// The save was made with a different map.
    #[error("the save was made with a different map (fingerprint mismatch)")]
    MapMismatch,
    /// Restoring a table failed.
    #[error("restoring table `{table}` failed: {reason}")]
    Restore {
        /// The table.
        table: String,
        /// Why.
        reason: String,
    },
    /// The restored world does not hash to what the header recorded.
    #[error("restored world hash {actual:#018x} differs from the recorded {expected:#018x}")]
    WorldHashMismatch {
        /// Hash in the header.
        expected: u64,
        /// Hash of the restored world.
        actual: u64,
    },
    /// Commands are waiting for their tick boundary; a save would lose them.
    #[error("{0} commands are still queued; save at a tick boundary with an empty queue")]
    PendingCommands(usize),
    /// A table was registered twice.
    #[error("table `{0}` is registered twice")]
    DuplicateTable(String),
    /// A replay is inconsistent or cannot be replayed.
    #[error("replay: {0}")]
    Replay(String),
    /// A replay was recorded from a command log that had dropped records
    /// (`SimConfig::command_log_limit`): it is not the whole run, so it is not
    /// written.
    #[error(
        "replay: the command log had dropped {dropped} record(s), so it is not the whole run; record from a simulation without `command_log_limit`"
    )]
    IncompleteCommandLog {
        /// Records the log had dropped.
        dropped: u64,
    },
}

impl SaveError {
    pub(crate) fn truncated(what: impl Into<String>) -> SaveError {
        SaveError::Truncated { what: what.into() }
    }

    pub(crate) fn malformed(section: impl Into<String>, reason: impl ToString) -> SaveError {
        SaveError::MalformedSection {
            section: section.into(),
            reason: reason.to_string(),
        }
    }

    pub(crate) fn limit(what: impl Into<String>, limit: u64, actual: u64) -> SaveError {
        SaveError::LimitExceeded {
            what: what.into(),
            limit,
            actual,
        }
    }
}
