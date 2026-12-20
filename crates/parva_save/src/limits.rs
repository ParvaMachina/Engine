//! Ceilings applied while reading untrusted saves and replays (ADR-018).
//!
//! A save is untrusted input: a shared file or a corrupted one must be refused
//! before it can make the reader allocate without bound. Every length the file
//! claims is checked against a [`Limits`] ceiling **before** memory is reserved
//! for it. The writer applies the same ceilings, so what it produces can always
//! be read back with the same limits.

/// Ceilings for reading (and writing) containers. `Limits::default()` is sized
/// for the largest world of the scale envelope; tests shrink it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest container file, in bytes.
    pub max_file_len: u64,
    /// Largest header (the section table included), in bytes.
    pub max_header_len: u32,
    /// Most sections one container may hold.
    pub max_sections: u32,
    /// Longest section, table or column name, in bytes.
    pub max_name_len: u16,
    /// Largest stored (possibly compressed) section, in bytes.
    pub max_stored_section_len: u64,
    /// Largest inflated section, in bytes. The zip-bomb ceiling.
    pub max_section_len: u64,
    /// Largest sum of all inflated sections of one container, in bytes.
    pub max_total_len: u64,
    /// Most rows (slots) a table may hold.
    pub max_rows: u64,
    /// Most queued events a save may carry.
    pub max_events: u64,
    /// Largest event sequence counter a save may carry (a sanity ceiling: the
    /// counter only grows, one per event ever scheduled).
    pub max_event_seq: u64,
    /// Most command log records a replay may carry.
    pub max_records: u64,
    /// Longest single command or event payload, in bytes.
    pub max_payload_len: u64,
    /// Longest bookkeeping section (a table's column declarations, replay
    /// settings), in bytes. These are tiny in any real save.
    pub max_meta_len: u64,
    /// Most cells (values) a JSON dump may build, over all tables.
    pub max_dump_cells: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_file_len: 1 << 32,
            max_header_len: 1 << 20,
            max_sections: 1 << 16,
            max_name_len: 256,
            max_stored_section_len: 1 << 30,
            max_section_len: 1 << 30,
            max_total_len: 1 << 33,
            max_rows: 1 << 24,
            max_events: 1 << 24,
            max_event_seq: 1 << 62,
            max_records: 1 << 24,
            max_payload_len: 1 << 24,
            max_meta_len: 1 << 20,
            max_dump_cells: 1 << 25,
        }
    }
}
