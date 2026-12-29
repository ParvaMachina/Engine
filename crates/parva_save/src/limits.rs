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
    /// Most names one list may hold: the ids of a content kind
    /// (`content_ids/<kind>`), which is as many as the content loader takes
    /// definitions. A name costs a few bytes of the file and far more memory, so
    /// this is much lower than the row ceiling. Names that are counted together
    /// get a multiple of it: 8 times for the tables of all `scope_tables`
    /// sections of a save and for the ids of all its content kinds, 32 times for
    /// the option ids of an `option_ids/<kind>` section.
    pub max_list_names: u64,
    /// Most queued events a save may carry: a world that queues more cannot
    /// be saved, and a file that declares more is refused before its event
    /// section is inflated. Loading this many events without payloads takes
    /// under 200 MB; payloads come on top of that and are bounded by the
    /// length of the section (`max_section_len`), not by this ceiling.
    pub max_events: u64,
    /// Most issuer marks a save may carry: one for each issuer whose commands
    /// the world has applied. A mark takes two bytes of the file and many times
    /// that in memory, so this is much lower than the row ceiling; a world with
    /// more issuers cannot be saved.
    pub max_issuer_marks: u64,
    /// Largest event sequence counter a save may carry (a sanity ceiling: the
    /// counter only grows, one per event ever scheduled).
    pub max_event_seq: u64,
    /// Most command log records a replay may carry.
    pub max_records: u64,
    /// Most content swaps a replay may carry, and so most embedded contents.
    pub max_swaps: u64,
    /// Longest single command or event payload, in bytes.
    pub max_payload_len: u64,
    /// Longest bookkeeping section (a table's column declarations, replay
    /// settings), in bytes. These are tiny in any real save.
    pub max_meta_len: u64,
    /// Most cells (values) a JSON dump may build, over all tables, ids, queued
    /// events, commands and tick hashes. An event or a command is an object and
    /// costs 64, a refused command 112, a tick hash 50.
    pub max_dump_cells: u64,
}

/// Lists of the largest size the names counted together may fill: the tables of
/// every scope declaration (the engine makes four for its events, each with a
/// table for every definition), or the ids of every content kind of a save. The
/// content loader counts definitions of all kinds together, so up to eight
/// declarations a kind stay within it.
const LISTS_COUNTED_TOGETHER: u64 = 8;

/// Option ids per definition of a full list. An option takes at least 11 bytes of
/// content (`{"id":"a"},`), of which the loader reads 64 MiB at most: 6.1 million
/// options. Templates add under half a million (they are counted at 64 bytes a
/// node, within 64 MiB of their own). So no content the loader accepts reaches
/// 32 times 262,144.
const OPTION_LISTS_COUNTED_TOGETHER: u64 = 32;

impl Limits {
    /// Most names the lists counted together may hold, options aside.
    pub(crate) fn max_total_names(&self) -> u64 {
        self.max_list_names.saturating_mul(LISTS_COUNTED_TOGETHER)
    }

    /// Most option ids one section may hold.
    pub(crate) fn max_total_option_names(&self) -> u64 {
        self.max_list_names
            .saturating_mul(OPTION_LISTS_COUNTED_TOGETHER)
    }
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
            // `parva_content::limits::MAX_DEFINITIONS`.
            max_list_names: 1 << 18,
            max_events: 1 << 20,
            max_issuer_marks: 1 << 16,
            max_event_seq: 1 << 62,
            max_records: 1 << 24,
            // A swap is a development-time content reload.
            max_swaps: 1 << 16,
            max_payload_len: 1 << 24,
            max_meta_len: 1 << 20,
            max_dump_cells: 1 << 25,
        }
    }
}
