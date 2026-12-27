//! Save migration: bringing an older save up to the game's current save schema.
//!
//! The game declares its current **save schema** (a number, `1` for the first)
//! and, for every change of the saved shape since, a [`MigrationStep`]: a list of
//! [`MigrationOp`]s that reshape the raw [`SaveDoc`]. Loading an
//! older save runs the chain of steps from the save's schema to the current one
//! (`SaveError::NoMigrationPath` when there is none), then loads the result the
//! ordinary strict way: a column the steps forgot, or one the table no longer
//! declares, is an error, never silently skipped (ADR-018).
//!
//! **What "migrated" proves.** Before any step runs, the loader hashes the raw
//! document and compares it with the header's world hash: the file arrived
//! intact. After the steps, [`MigrationReport`] lists what they changed by name
//! ([`ManifestEntry`]) and holds the Merkle root of every column before and
//! after, so [`MigrationReport::unlisted_changes`] can show that no column the
//! manifest does not name was touched. The migrated world's hash is a new
//! value (the state changed); a test pins it.
//!
//! Steps change cells and shape, never the content fingerprints: an old save
//! carries the fingerprints of the content it was made with, and a loader that
//! insists on the current ones refuses it unless a step says
//! [`MigrationOp::AcceptFingerprints`] for exactly those values, or, for the
//! content alone, the save carries the id tables to follow its references
//! (see [`crate::state`]). That second way runs this same route, with no step.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use parva_sim::{
    CellValue, EventKind, FieldKind, InternalEnvelope, Issuer, IssuerMapFn, OPTION_COLUMNS,
    RefMapper, RowTable, SystemKey,
};

use crate::codec::Codec;
use crate::container::{Container, encode_container};
use crate::doc::{DocColumn, DocTable, SaveDoc};
use crate::error::SaveError;
use crate::header::{ContainerKind, Header};
use crate::registry::{GENERATIONS_COLUMN, LINKS_COLUMN, TableRegistry, saved_type_name};
use crate::remap::{ContentRemap, OptionRefusal};
use crate::rowref::remap_row_refs;
use crate::state::SavedEvent;

/// A rewriting of one queued event (see [`MigrationOp::MapEvents`]).
pub type EventMapFn = fn(SavedEvent, &EventMapContext<'_>) -> Result<SavedEvent, String>;

/// Where rows and content ids went, for rewriting an event that points at them.
pub struct EventMapContext<'a> {
    rows: &'a BTreeMap<String, Vec<u32>>,
    content: &'a ContentRemap,
    registry: &'a TableRegistry,
}

impl EventMapContext<'_> {
    /// The slot index row `index` of `table` has now. A table no `RemapRows`
    /// reordered keeps its indices, and `u32::MAX` (no row) stays itself. A
    /// `table` the game does not register is an error, whatever the index: a
    /// misspelled name must not look like a table nothing moved in.
    pub fn row(&self, table: &str, index: u32) -> Result<u32, String> {
        if self.registry.entry(table).is_none() {
            return Err(format!(
                "`{table}` is not a table of the game, its rows cannot be mapped"
            ));
        }
        let Some(moved) = self.rows.get(table) else {
            return Ok(index);
        };
        if index == u32::MAX {
            return Ok(index);
        }
        usize::try_from(index)
            .ok()
            .and_then(|index| moved.get(index))
            .copied()
            .ok_or_else(|| format!("row {index} is past the rows of `{table}`"))
    }

    /// The index the content id at `index` of `kind` has now; an error when the
    /// content no longer has it. `u32::MAX` (no reference) stays itself.
    pub fn content(&self, kind: &str, index: u32) -> Result<u32, String> {
        self.content.map_index(kind, index)
    }

    /// The position the option at `option` of a definition of `kind` has now,
    /// both `definition` and `option` as the save wrote them (so pass the index
    /// the event held, not what [`content`](Self::content) gave for it).
    /// `u32::MAX` (none) stays itself. An option is stored by its position, so a
    /// mapping of an event that holds one has to ask; nothing else moves it.
    ///
    /// # Errors
    ///
    /// The definition or the option is no longer in the content, or nothing says
    /// which option the position meant (no option ids, and other content or no
    /// fingerprint expected).
    pub fn option(&self, kind: &str, definition: u32, option: u32) -> Result<u32, String> {
        // The definition's own refusal first.
        self.content.map_index(kind, definition)?;
        if definition == u32::MAX || option == u32::MAX {
            return Ok(option);
        }
        self.content
            .map_option(kind, definition, option)
            .map_err(|refusal| refusal.to_string())
    }
}

/// Lends an [`EventMapContext`] to a payload layout or a row column
/// (`parva_sim::RefMapper`).
struct ContextMapper<'c, 'a> {
    context: &'c EventMapContext<'a>,
    /// For the options named by a row (`RefMapper::row_option`).
    definitions: Option<&'c RowDefinitions>,
    /// The `(kind, id)` of a reference refused because the content lost the id:
    /// `RefMapper` can only say so in words.
    lost: Option<(String, String)>,
}

impl<'c, 'a> ContextMapper<'c, 'a> {
    fn new(context: &'c EventMapContext<'a>) -> ContextMapper<'c, 'a> {
        ContextMapper {
            context,
            definitions: None,
            lost: None,
        }
    }
}

impl RefMapper for ContextMapper<'_, '_> {
    fn content(&mut self, kind: &str, index: u32) -> Result<u32, String> {
        if let Some(id) = self.context.content.lost_id(kind, index) {
            self.lost = Some((kind.to_owned(), id.to_owned()));
        }
        self.context.content(kind, index)
    }

    fn option(&mut self, kind: &str, content: u32, option: u32) -> Result<u32, String> {
        self.context
            .content
            .map_option(kind, content, option)
            .map_err(|refusal| {
                if let OptionRefusal::Lost { kind, id } = &refusal {
                    self.lost = Some((format!("{kind} option"), id.clone()));
                }
                refusal.to_string()
            })
    }

    fn row(&mut self, table: &str, index: u32) -> Result<u32, String> {
        self.context.row(table, index)
    }

    fn row_option(&mut self, table: &str, row: u64, option: u16) -> Result<u16, String> {
        let Some(rows) = self.definitions.and_then(|known| known.get(table)) else {
            // Options that did not move need no definition.
            if self.context.content.is_identity() {
                return Ok(option);
            }
            return Err(format!(
                "nothing says which definition the options of a row of `{table}` belong to"
            ));
        };
        let slot = u32::try_from(row & INDEX_MASK).unwrap_or(u32::MAX);
        let slot = self.context.row(table, slot)?;
        let generation = u32::try_from(row >> 32).unwrap_or(0);
        let Some(definition) = usize::try_from(slot)
            .ok()
            .and_then(|slot| rows.rows.get(slot).copied().flatten())
            .filter(|definition| definition.generation == generation)
        else {
            // The row is gone: the command is refused when it runs, whatever it
            // picks.
            return Ok(option);
        };
        let new = self.option(&rows.kind, definition.def, u32::from(option))?;
        u16::try_from(new).map_err(|_| format!("option {new} does not fit the payload"))
    }
}

/// The content definition a live row of a table with options held when the save
/// was written.
#[derive(Clone, Copy)]
struct RowDefinition {
    generation: u32,
    def: u32,
}

/// The definitions of the rows of one table, by slot.
struct TableDefinitions {
    kind: String,
    rows: Vec<Option<RowDefinition>>,
}

/// By table.
type RowDefinitions = BTreeMap<&'static str, TableDefinitions>;

/// Reads the definitions that the row option fields of the declared layouts
/// refer to. Rows are where `RemapRows` left them and content indices are still
/// the ones the save wrote, so this goes before the content columns are
/// rewritten.
fn row_definitions(doc: &SaveDoc, registry: &TableRegistry) -> Result<RowDefinitions, SaveError> {
    let mut found = RowDefinitions::new();
    for column in &OPTION_COLUMNS {
        let named = registry.queue_layouts().any(|layout| {
            layout.fields().iter().any(|field| {
                let FieldKind::RowOption { row_field } = field else {
                    return false;
                };
                matches!(
                    layout.fields().get(*row_field),
                    Some(FieldKind::RowRaw(RowTable::Fixed(table))) if *table == column.table
                )
            })
        });
        let kind = registry.content_ref_kind(column.table, column.content_column);
        let (true, Some(kind), Some(table)) = (named, kind, doc.tables.get(column.table)) else {
            continue;
        };
        let (Some(defs), Some(generations)) = (
            table.column(column.content_column),
            table.column(GENERATIONS_COLUMN),
        ) else {
            continue;
        };
        let cells = |column: &DocColumn| -> Vec<u32> {
            column
                .cells()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|cell| u32::from_le_bytes(*cell))
                .collect()
        };
        let rows = table
            .live_flags()?
            .into_iter()
            .zip(cells(generations))
            .zip(cells(defs))
            .map(|((live, generation), def)| live.then_some(RowDefinition { generation, def }))
            .collect();
        found.insert(
            column.table,
            TableDefinitions {
                kind: kind.to_owned(),
                rows,
            },
        );
    }
    Ok(found)
}

/// One change of the saved shape: the ops that turn a save of schema `from`
/// into one of schema `to`.
#[derive(Clone, Debug)]
pub struct MigrationStep {
    /// The save schema the step starts from.
    pub from: u32,
    /// The save schema it produces. Greater than `from`.
    pub to: u32,
    /// The ops, applied in order.
    pub ops: Vec<MigrationOp>,
}

/// One operation of a [`MigrationStep`] on the raw document.
#[derive(Clone, Debug)]
pub enum MigrationOp {
    /// Adds a table (build it with [`DocTable::from_table`]). The name must be new.
    AddTable {
        /// The table, with its initial rows.
        table: DocTable,
    },
    /// Drops a table and all its rows. Other tables must not point at it any more.
    DropTable {
        /// Table name.
        table: String,
    },
    /// Adds a column that the target table declares, giving every occupied
    /// slot `default` (a free slot gets the type's default, as it would in a
    /// table that always had the column). The column's type comes from that
    /// declaration. A history ring takes
    /// `CellValue::Series(vec![])`, a ring of default samples. A value written into
    /// a row reference column is in the save's numbering (see `MapColumn`).
    AddColumn {
        /// Table name.
        table: String,
        /// Column name.
        column: String,
        /// The value of every cell.
        default: CellValue,
    },
    /// Drops a column.
    DropColumn {
        /// Table name.
        table: String,
        /// Column name.
        column: String,
    },
    /// Renames a column. The cells are untouched.
    RenameColumn {
        /// Table name.
        table: String,
        /// The column's name in the save.
        from: String,
        /// Its new name.
        to: String,
    },
    /// Rewrites every cell of an occupied slot of a column with `f`, which
    /// must return a value of the same kind and type. Free slots hold the
    /// type's default and are left as they are. A history ring is passed
    /// as `Series(slots in storage order ++ [Unsigned(head)])`.
    ///
    /// **Numbering.** A value written into a row reference column the load
    /// rewrites by itself (`process.owner` and the other framework columns,
    /// `TableRegistry::declare_row_refs`) is in the numbering of the save, even
    /// after a `RemapRows`: the load moves it along with the rows once the steps
    /// have run, so a step must not write the new slot. (A relation column is the
    /// other way round: `RemapRows` rewrites it at once.) Likewise a value written
    /// into a content reference column is an index into the save's ids.
    MapColumn {
        /// Table name.
        table: String,
        /// Column name.
        column: String,
        /// The mapping.
        f: fn(CellValue) -> CellValue,
    },
    /// Reorders the rows of a table so that row `i` is the one whose
    /// `key_column` holds `keys[i]`, and rewrites **every** relation column that
    /// points at the table to follow its rows. For tables whose rows are
    /// defined by content or map data, when that data changed order since the
    /// save was made. The table must have no free slots; `keys` must name each
    /// existing key once.
    RemapRows {
        /// Table name.
        table: String,
        /// A column of unsigned, signed or id cells that identifies a row.
        key_column: String,
        /// The keys in the order the rows must have now.
        keys: Vec<u64>,
    },
    /// Rewrites every queued event of `kind`, once all other ops of the load
    /// have run (and the content ids are remapped), with `f`. `f` gets the
    /// event and an [`EventMapContext`] that says where the rows of a table
    /// that `RemapRows` reordered, the content ids that changed, and the options
    /// of a definition ([`EventMapContext::option`], for a payload that holds
    /// one: the queued answer `CHOICE_CHOSEN` does), went. It
    /// may change the event's `tick`, `order_key` and `payload`, not its `seq`
    /// or `kind`; the queue is put back in firing order afterwards.
    ///
    /// When a load reorders rows, remaps content ids or accepts content or map
    /// fingerprints that differ, a queued event that no `MapEvents` handles and
    /// whose kind the registry neither declared plain nor gave a payload layout
    /// (`TableRegistry::declare_event_payloads`, which rewrites such events by
    /// itself) refuses the load. A `MapEvents` for a kind with a layout wins.
    ///
    /// The commands waiting in the queue (`EventKind::INTERNAL_COMMAND`) are
    /// rewritten by the layouts of their types
    /// (`TableRegistry::declare_command_payloads`) unless a `MapEvents` takes
    /// that kind, which wins here too.
    MapEvents {
        /// The event kind.
        kind: u32,
        /// The rewriting.
        f: EventMapFn,
    },
    /// For a save whose queued commands (`EventKind::INTERNAL_COMMAND`) name
    /// the system that asked by its registration index: writes its key
    /// (`parva_sim::SystemKey`) there instead. The index is read only here, so a
    /// game that had such saves lists the systems of the builds that wrote them.
    ///
    /// The op runs with the other ops of its step, before any `MapEvents`, and
    /// leaves the commands to follow moved rows and content as they do without
    /// it (a `MapEvents` for their kind would take that over). An index past the
    /// list refuses the load.
    KeyQueuedCommands {
        /// The names of those systems, in their registration order.
        systems: Vec<String>,
    },
    /// Gives the ids a content kind had when the save was made, for a save
    /// that has no id table for it (it was made before the kind was declared).
    /// Required when a step accepts a different content fingerprint and the
    /// game declares the kind; the ids are then remapped like a saved table's.
    /// Values a step writes into a content reference column (`AddColumn`,
    /// `MapColumn`) are indices into these old ids.
    ProvideContentIds {
        /// The content kind.
        kind: String,
        /// The ids in index order.
        ids: Vec<String>,
    },
    /// Accepts that the content items `ids` of kind `kind` are scoped to another
    /// table than they were when the save was written (the game declares another
    /// `scope_tables` entry for them now). A load refuses such a save
    /// (`SaveError::ScopeTableChanged`) because the row references saved under
    /// those ids (the `scope` of history rows and pending choices, row fields of
    /// queued payloads) point into the old table; the step that lists the ids is
    /// the one that has rewritten or dropped them (`MapColumn`, `MapEvents`, a
    /// `DropTable`...). The ids are the ones the save holds.
    AcceptScopeChange {
        /// The content kind.
        kind: String,
        /// The ids, as the save knows them.
        ids: Vec<String>,
    },
    /// Accepts saves made with these content and map fingerprints as if they
    /// were the current ones. A save of other content that carries its id tables
    /// loads without this (see [`crate::state`]); one that does not needs it. The loader then writes the current fingerprints
    /// (the ones the caller expects) into the migrated header.
    AcceptFingerprints {
        /// Content fingerprints of the old content.
        content: Vec<[u8; 32]>,
        /// Map fingerprints of the old map.
        map: Vec<[u8; 32]>,
    },
}

/// One change a migration made, by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestEntry {
    /// A table was added.
    TableAdded(String),
    /// A table was dropped.
    TableDropped(String),
    /// A column was added.
    ColumnAdded {
        /// Table name.
        table: String,
        /// Column name.
        column: String,
    },
    /// A column was dropped.
    ColumnDropped {
        /// Table name.
        table: String,
        /// Column name.
        column: String,
    },
    /// A column was renamed.
    ColumnRenamed {
        /// Table name.
        table: String,
        /// Old name.
        from: String,
        /// New name.
        to: String,
    },
    /// A column's cells were rewritten.
    ColumnMapped {
        /// Table name.
        table: String,
        /// Column name.
        column: String,
    },
    /// A table's rows were reordered; `relations` are the relation columns
    /// (`table`, `column`) that were rewritten to follow.
    RowsRemapped {
        /// The reordered table.
        table: String,
        /// Relation columns that pointed at it.
        relations: Vec<(String, String)>,
    },
    /// The queued commands name their systems by key now
    /// ([`MigrationOp::KeyQueuedCommands`]).
    QueuedCommandsKeyed {
        /// How many commands.
        count: u64,
    },
    /// The queued events of a kind were rewritten.
    EventsMapped {
        /// The event kind.
        kind: u32,
        /// How many events.
        count: u64,
    },
    /// Cells of the event history held an option the content no longer has. The
    /// history only records what was chosen, so each names no option now.
    OptionsForgotten {
        /// Table name.
        table: String,
        /// Column name.
        column: String,
        /// The content kind.
        kind: String,
        /// The options that are gone, as `definition/option`, ascending.
        options: Vec<String>,
        /// How many cells held one of them.
        cells: u64,
    },
    /// A content reference column was remapped to the current content ids.
    ContentRemapped {
        /// Table name.
        table: String,
        /// Column name.
        column: String,
        /// The content kind.
        kind: String,
    },
}

impl fmt::Display for ManifestEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestEntry::TableAdded(table) => write!(f, "added table `{table}`"),
            ManifestEntry::TableDropped(table) => write!(f, "dropped table `{table}`"),
            ManifestEntry::ColumnAdded { table, column } => {
                write!(f, "added column `{table}.{column}`")
            }
            ManifestEntry::ColumnDropped { table, column } => {
                write!(f, "dropped column `{table}.{column}`")
            }
            ManifestEntry::ColumnRenamed { table, from, to } => {
                write!(f, "renamed column `{table}.{from}` to `{to}`")
            }
            ManifestEntry::ColumnMapped { table, column } => {
                write!(f, "rewrote column `{table}.{column}`")
            }
            ManifestEntry::RowsRemapped { table, relations } => {
                write!(
                    f,
                    "reordered rows of `{table}` (relations rewritten: {})",
                    relations.len()
                )
            }
            ManifestEntry::QueuedCommandsKeyed { count } => {
                write!(f, "keyed the systems of {count} queued command(s)")
            }
            ManifestEntry::EventsMapped { kind, count } => {
                write!(f, "rewrote {count} queued event(s) of kind {kind}")
            }
            ManifestEntry::OptionsForgotten {
                table,
                column,
                kind,
                options,
                cells,
            } => write!(
                f,
                "forgot removed option(s) `{}` of kind `{kind}` in {cells} cell(s) of `{table}.{column}`",
                options.join("`, `")
            ),
            ManifestEntry::ContentRemapped {
                table,
                column,
                kind,
            } => write!(
                f,
                "remapped content ids of `{table}.{column}` (kind `{kind}`)"
            ),
        }
    }
}

/// What a load changed to bring a save up to date.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationReport {
    /// The save schema the file had.
    pub from_schema: u32,
    /// The save schema it was brought to.
    pub to_schema: u32,
    /// World hash of the raw document before any step: equal to the file
    /// header's `world_hash`, which the loader checked.
    pub source_hash: u64,
    /// World hash of the migrated document: the hash of the world that was
    /// restored (the loader checked that too).
    pub migrated_hash: u64,
    /// Every change, by name, in the order made.
    pub manifest: Vec<ManifestEntry>,
    /// Merkle root of every `(table, column)` before the steps.
    pub roots_before: BTreeMap<(String, String), u64>,
    /// Merkle root of every `(table, column)` after the steps.
    pub roots_after: BTreeMap<(String, String), u64>,
    /// Whether the content fingerprint differed and was accepted: by a step, or
    /// because the save carries the id tables to follow its references.
    pub content_fingerprint_accepted: bool,
    /// Whether the map fingerprint differed and a step accepted it.
    pub map_fingerprint_accepted: bool,
}

impl MigrationReport {
    /// The `(table, column)` pairs present before and after whose Merkle root
    /// changed although the manifest does not name them. Empty when the
    /// migration touched only what it says it touched.
    pub fn unlisted_changes(&self) -> Vec<(String, String)> {
        let mut listed: BTreeSet<(&str, &str)> = BTreeSet::new();
        let mut whole_tables: BTreeSet<&str> = BTreeSet::new();
        for entry in &self.manifest {
            match entry {
                ManifestEntry::TableAdded(table) | ManifestEntry::TableDropped(table) => {
                    whole_tables.insert(table);
                }
                ManifestEntry::QueuedCommandsKeyed { .. } | ManifestEntry::EventsMapped { .. } => {}
                ManifestEntry::ColumnAdded { table, column }
                | ManifestEntry::ColumnDropped { table, column }
                | ManifestEntry::ColumnMapped { table, column }
                | ManifestEntry::OptionsForgotten { table, column, .. }
                | ManifestEntry::ContentRemapped { table, column, .. } => {
                    listed.insert((table, column));
                }
                ManifestEntry::ColumnRenamed { table, from, to } => {
                    listed.insert((table, from));
                    listed.insert((table, to));
                }
                ManifestEntry::RowsRemapped { table, relations } => {
                    whole_tables.insert(table);
                    for (table, column) in relations {
                        listed.insert((table, column));
                    }
                }
            }
        }
        self.roots_before
            .iter()
            .filter_map(|(key, before)| {
                let after = self.roots_after.get(key)?;
                let named = whole_tables.contains(key.0.as_str())
                    || listed.contains(&(key.0.as_str(), key.1.as_str()));
                (before != after && !named).then(|| key.clone())
            })
            .collect()
    }
}

/// The fingerprints the steps of `plan` accept: `(content, map)`.
pub(crate) fn accepted_fingerprints(
    plan: &[&MigrationStep],
) -> (BTreeSet<[u8; 32]>, BTreeSet<[u8; 32]>) {
    let mut content = BTreeSet::new();
    let mut map = BTreeSet::new();
    for step in plan {
        for op in &step.ops {
            if let MigrationOp::AcceptFingerprints {
                content: more_content,
                map: more_map,
            } = op
            {
                content.extend(more_content.iter().copied());
                map.extend(more_map.iter().copied());
            }
        }
    }
    (content, map)
}

/// The old content ids the steps of `plan` give (`ProvideContentIds`).
pub(crate) fn provided_content_ids(
    plan: &[&MigrationStep],
) -> Result<BTreeMap<String, Vec<String>>, SaveError> {
    let mut provided = BTreeMap::new();
    for step in plan {
        for op in &step.ops {
            if let MigrationOp::ProvideContentIds { kind, ids } = op {
                let mut seen = BTreeSet::new();
                if ids.iter().any(|id| !seen.insert(id.as_str())) {
                    return Err(SaveError::MigrationFailed {
                        step: format!("{} -> {}", step.from, step.to),
                        reason: format!("ProvideContentIds for `{kind}` lists an id twice"),
                    });
                }
                if provided.insert(kind.clone(), ids.clone()).is_some() {
                    return Err(SaveError::MigrationFailed {
                        step: format!("{} -> {}", step.from, step.to),
                        reason: format!("two ProvideContentIds for kind `{kind}`"),
                    });
                }
            }
        }
    }
    Ok(provided)
}

/// What the ops of a load leave for the event stage.
#[derive(Default)]
struct EventPlan {
    /// Per reordered table: new slot index of every old one.
    rows: BTreeMap<String, Vec<u32>>,
    /// The `MapEvents` ops by kind.
    mappers: BTreeMap<u32, EventMapFn>,
}

/// A save brought up to date, as an in-memory container the strict loader reads.
pub(crate) struct Migrated {
    pub(crate) container: Container,
    pub(crate) report: MigrationReport,
}

/// What the loader decided about the fingerprints of the file it migrates.
pub(crate) struct Fingerprints {
    pub(crate) content: [u8; 32],
    pub(crate) map: [u8; 32],
    pub(crate) content_accepted: bool,
    pub(crate) map_accepted: bool,
}

/// Reads `container` raw, checks its integrity, runs `plan`, remaps content
/// ids and writes the result as a container of the current save schema.
pub(crate) fn migrate_container(
    container: &Container,
    registry: &TableRegistry,
    plan: &[&MigrationStep],
    remap: &ContentRemap,
    fingerprints: &Fingerprints,
) -> Result<Migrated, SaveError> {
    let old = container.header();
    let mut doc = SaveDoc::read(container)?;
    let source_hash = doc.world_hash()?;
    if source_hash != old.world_hash {
        return Err(SaveError::WorldHashMismatch {
            expected: old.world_hash,
            actual: source_hash,
        });
    }
    let roots_before = doc.column_roots()?;
    let mut manifest = Vec::new();
    let mut events = EventPlan::default();
    for step in plan {
        let stage = format!("{} -> {}", step.from, step.to);
        for op in &step.ops {
            apply_op(&mut doc, op, registry, &mut manifest, &mut events)
                .map_err(|error| failed(&stage, error))?;
        }
    }
    // The row columns read the content indices as the save wrote them, so they
    // go before the content columns are rewritten.
    remap_row_columns(&mut doc, registry, remap, &events, &mut manifest)
        .map_err(|error| failed("row columns", error))?;
    // The engine's tag-named references (process owners, cooldowns, group
    // members, template origins) follow the rows that moved.
    if !events.rows.is_empty() {
        let context = EventMapContext {
            rows: &events.rows,
            content: remap,
            registry,
        };
        remap_row_refs(
            &mut doc,
            registry,
            &mut ContextMapper::new(&context),
            &mut manifest,
        )
        .map_err(|error| failed("row references", error))?;
        if let Some(issuers) = registry.issuer_map() {
            remap_issuers(
                &mut doc,
                issuers,
                &mut ContextMapper::new(&context),
                &mut manifest,
            )
            .map_err(|error| failed("issuers", error))?;
        }
    }
    // A content index the engine tables hold that the game did not declare would
    // stay at its old value. Other content is reason enough: an undeclared
    // column does not show in the id tables that would say whether it moved.
    if (!remap.is_identity() || fingerprints.content_accepted)
        && let Some((table, column)) = registry.undeclared_engine_content_refs().first()
    {
        return Err(SaveError::MigrationFailed {
            step: "content ids".to_owned(),
            reason: format!(
                "`{table}.{column}` holds a content index and the content changed: declare it with declare_content_ref"
            ),
        });
    }
    let definitions =
        row_definitions(&doc, registry).map_err(|error| failed("queued commands", error))?;
    // By the content indices as the save wrote them, so before they are
    // rewritten.
    remap
        .apply_options(&mut doc, registry, &mut manifest)
        .map_err(|error| failed("option ids", error))?;
    remap
        .apply(&mut doc, registry, &mut manifest)
        .map_err(|error| failed("content ids", error))?;
    map_events(
        &mut doc,
        registry,
        remap,
        fingerprints,
        &events,
        &definitions,
        &mut manifest,
    )
    .map_err(|error| failed("events", error))?;
    arrange_columns(&mut doc, registry).map_err(|error| failed("result", error))?;
    let roots_after = doc.column_roots()?;
    let migrated_hash = doc.world_hash()?;

    let mut header = Header::new(ContainerKind::Save, &old.game_id, &old.game_version);
    header.content_fingerprint = fingerprints.content;
    header.map_fingerprint = fingerprints.map;
    header.tick = old.tick;
    header.seed = old.seed;
    header.world_hash = migrated_hash;
    header.save_schema = registry.save_schema();
    let limits = container.limits();
    let sections = doc.sections(Codec::Raw, limits)?;
    let bytes = encode_container(header, sections, limits)?;
    Ok(Migrated {
        container: Container::parse(bytes, ContainerKind::Save, limits)?,
        report: MigrationReport {
            from_schema: old.save_schema,
            to_schema: registry.save_schema(),
            source_hash,
            migrated_hash,
            manifest,
            roots_before,
            roots_after,
            content_fingerprint_accepted: fingerprints.content_accepted,
            map_fingerprint_accepted: fingerprints.map_accepted,
        },
    })
}

/// The issuer numbers the engine keeps outside the queue follow the rows they
/// stand for, as those of the queued commands do: who may answer an open choice,
/// and the highest applied `seq` of every issuer.
fn remap_issuers(
    doc: &mut SaveDoc,
    issuers: IssuerMapFn,
    mapper: &mut dyn RefMapper,
    manifest: &mut Vec<ManifestEntry>,
) -> Result<(), SaveError> {
    const TABLE: &str = "pending_choice";
    const COLUMN: &str = "owner";
    if let Some(table) = doc.tables.get_mut(TABLE) {
        let live = table.live_flags()?;
        if let Some(column) = table.column_mut(COLUMN) {
            let mut rewritten = false;
            let cells = column.cells_mut().as_chunks_mut::<4>().0;
            for (cell, live) in cells.iter_mut().zip(live) {
                if !live {
                    continue;
                }
                let old = Issuer(u32::from_le_bytes(*cell));
                let new = issuers(old, mapper).map_err(|reason| {
                    fail(format!(
                        "`{TABLE}.{COLUMN}` holds issuer {}: {reason}",
                        old.0
                    ))
                })?;
                if new != old {
                    *cell = new.0.to_le_bytes();
                    rewritten = true;
                }
            }
            if rewritten {
                manifest.push(ManifestEntry::ColumnMapped {
                    table: TABLE.to_owned(),
                    column: COLUMN.to_owned(),
                });
            }
        }
    }
    let mut marks = BTreeMap::new();
    for &(issuer, seq) in &doc.applied_seqs {
        // Anybody may have sent a command once: a number the game cannot map
        // names no row, so nothing moved under it.
        let now = issuers(issuer, mapper).unwrap_or(issuer);
        let mark = marks.entry(now).or_insert(seq);
        *mark = (*mark).max(seq);
    }
    doc.applied_seqs = marks.into_iter().collect();
    Ok(())
}

/// Names the stage in a failure raised without one; every other error already
/// says what it is about.
fn failed(stage: &str, error: SaveError) -> SaveError {
    match error {
        SaveError::MigrationFailed { step, reason } if step.is_empty() => {
            SaveError::MigrationFailed {
                step: stage.to_owned(),
                reason,
            }
        }
        other => other,
    }
}

fn fail(reason: impl Into<String>) -> SaveError {
    SaveError::MigrationFailed {
        step: String::new(),
        reason: reason.into(),
    }
}

fn table_mut<'a>(doc: &'a mut SaveDoc, table: &str) -> Result<&'a mut DocTable, SaveError> {
    doc.tables
        .get_mut(table)
        .ok_or_else(|| fail(format!("table `{table}` is not in the save")))
}

fn is_allocator(column: &str) -> bool {
    column == GENERATIONS_COLUMN || column == LINKS_COLUMN
}

fn apply_op(
    doc: &mut SaveDoc,
    op: &MigrationOp,
    registry: &TableRegistry,
    manifest: &mut Vec<ManifestEntry>,
    events: &mut EventPlan,
) -> Result<(), SaveError> {
    match op {
        MigrationOp::AddTable { table } => {
            if doc.tables.contains_key(table.name()) {
                return Err(fail(format!("table `{}` already exists", table.name())));
            }
            manifest.push(ManifestEntry::TableAdded(table.name().to_owned()));
            doc.tables.insert(table.name().to_owned(), table.clone());
        }
        MigrationOp::DropTable { table } => {
            if doc.tables.remove(table).is_none() {
                return Err(fail(format!("table `{table}` is not in the save")));
            }
            manifest.push(ManifestEntry::TableDropped(table.clone()));
        }
        MigrationOp::AddColumn {
            table,
            column,
            default,
        } => {
            let entry = registry.entry(table).ok_or_else(|| {
                fail(format!(
                    "cannot add `{table}.{column}`: the game has no table `{table}`"
                ))
            })?;
            let meta = entry
                .meta
                .column(column)
                .filter(|meta| meta.canonical)
                .ok_or_else(|| {
                    fail(format!(
                        "cannot add `{table}.{column}`: the table does not declare it"
                    ))
                })?;
            let ty = saved_type_name(entry.meta, meta)?;
            let target = table_mut(doc, table)?;
            if target.column(column).is_some() {
                return Err(fail(format!("column `{table}.{column}` already exists")));
            }
            let chunk_rows = target.columns().first().map_or(0, DocColumn::chunk_rows);
            let live = target.live_flags()?;
            let added = DocColumn::filled(
                table,
                column,
                ty,
                meta.relation.map(str::to_owned),
                chunk_rows,
                &live,
                default,
            )?;
            target.columns_mut().push(added);
            manifest.push(ManifestEntry::ColumnAdded {
                table: table.clone(),
                column: column.clone(),
            });
        }
        MigrationOp::DropColumn { table, column } => {
            if is_allocator(column) {
                return Err(fail(format!("`{column}` belongs to the slot allocator")));
            }
            let target = table_mut(doc, table)?;
            let before = target.columns().len();
            target
                .columns_mut()
                .retain(|existing| existing.name() != column);
            if target.columns().len() == before {
                return Err(fail(format!(
                    "column `{table}.{column}` is not in the save"
                )));
            }
            manifest.push(ManifestEntry::ColumnDropped {
                table: table.clone(),
                column: column.clone(),
            });
        }
        MigrationOp::RenameColumn { table, from, to } => {
            if is_allocator(from) || is_allocator(to) {
                return Err(fail("the slot allocator's columns cannot be renamed"));
            }
            let target = table_mut(doc, table)?;
            if target.column(to).is_some() {
                return Err(fail(format!("column `{table}.{to}` already exists")));
            }
            let column = target
                .column_mut(from)
                .ok_or_else(|| fail(format!("column `{table}.{from}` is not in the save")))?;
            column.rename(to);
            manifest.push(ManifestEntry::ColumnRenamed {
                table: table.clone(),
                from: from.clone(),
                to: to.clone(),
            });
        }
        MigrationOp::MapColumn { table, column, f } => {
            if is_allocator(column) {
                return Err(fail(format!("`{column}` belongs to the slot allocator")));
            }
            let target = table_mut(doc, table)?;
            // Free slots hold defaults, whatever the column's values mean: they
            // are left alone, as a table that had always had the mapped values
            // would have them.
            let live = target.live_flags()?;
            let mapped: Vec<CellValue> = target
                .values(column)?
                .into_iter()
                .zip(live)
                .map(|(value, alive)| if alive { f(value) } else { value })
                .collect();
            target.set_values(column, &mapped)?;
            manifest.push(ManifestEntry::ColumnMapped {
                table: table.clone(),
                column: column.clone(),
            });
        }
        MigrationOp::RemapRows {
            table,
            key_column,
            keys,
        } => remap_rows(doc, table, key_column, keys, manifest, events)?,
        MigrationOp::MapEvents { kind, f } => {
            if events.mappers.insert(*kind, *f).is_some() {
                return Err(fail(format!("two MapEvents for event kind {kind}")));
            }
        }
        MigrationOp::KeyQueuedCommands { systems } => key_queued_commands(doc, systems, manifest)?,
        MigrationOp::ProvideContentIds { .. }
        | MigrationOp::AcceptFingerprints { .. }
        | MigrationOp::AcceptScopeChange { .. } => {}
    }
    Ok(())
}

/// [`MigrationOp::KeyQueuedCommands`].
fn key_queued_commands(
    doc: &mut SaveDoc,
    systems: &[String],
    manifest: &mut Vec<ManifestEntry>,
) -> Result<(), SaveError> {
    let mut count = 0u64;
    doc.events.rewrite(|event| {
        if event.kind != EventKind::INTERNAL_COMMAND.0 {
            return Ok(None);
        }
        let unreadable = |reason: String| {
            fail(format!(
                "queued command due at tick {}: {reason}",
                event.tick
            ))
        };
        let mut envelope = InternalEnvelope::decode(event.payload)
            .map_err(|error| unreadable(format!("it cannot be read back: {error}")))?;
        let name = usize::try_from(envelope.system)
            .ok()
            .and_then(|index| systems.get(index))
            .ok_or_else(|| {
                unreadable(format!(
                    "it names system {}, and the step lists {}",
                    envelope.system,
                    systems.len()
                ))
            })?;
        envelope.system = SystemKey::of(name).0;
        count += 1;
        Ok::<_, SaveError>(Some(SavedEvent {
            payload: envelope.encode(),
            ..event.to_event()
        }))
    })?;
    if count > 0 {
        manifest.push(ManifestEntry::QueuedCommandsKeyed { count });
    }
    Ok(())
}

fn key_of(value: &CellValue) -> Option<u64> {
    match value {
        CellValue::Unsigned(n) | CellValue::Id(n) => Some(*n),
        CellValue::Signed(n) => Some(*n as u64),
        _ => None,
    }
}

/// Index half of a raw id; `u32::MAX` is "no row".
const INDEX_MASK: u64 = 0xFFFF_FFFF;
const NO_ROW: u64 = INDEX_MASK;

fn remap_rows(
    doc: &mut SaveDoc,
    table: &str,
    key_column: &str,
    keys: &[u64],
    manifest: &mut Vec<ManifestEntry>,
    events: &mut EventPlan,
) -> Result<(), SaveError> {
    let target = table_mut(doc, table)?;
    let slots = target.slots();
    if target.live() != slots {
        return Err(fail(format!(
            "`{table}` has free slots; its rows cannot be reordered"
        )));
    }
    if keys.len() as u64 != slots {
        return Err(fail(format!(
            "{} keys for the {slots} rows of `{table}`",
            keys.len()
        )));
    }
    let mut old_row_of_key = BTreeMap::new();
    for (row, value) in target.values(key_column)?.iter().enumerate() {
        let key = key_of(value)
            .ok_or_else(|| fail(format!("`{table}.{key_column}` does not hold integer keys")))?;
        if old_row_of_key.insert(key, row).is_some() {
            return Err(fail(format!(
                "`{table}.{key_column}` holds key {key} twice"
            )));
        }
    }
    // `order[new] = old`, and the inverse to rewrite the ids that point here.
    let mut order = Vec::with_capacity(keys.len());
    let mut new_row_of_old = vec![u32::MAX; keys.len()];
    for (new_row, key) in keys.iter().enumerate() {
        let old_row = old_row_of_key.remove(key).ok_or_else(|| {
            fail(format!(
                "key {key} is not in `{table}.{key_column}` (or is listed twice)"
            ))
        })?;
        order.push(old_row);
        new_row_of_old[old_row] =
            u32::try_from(new_row).map_err(|_| fail("too many rows to reorder"))?;
    }
    for column in target.columns_mut() {
        let width = column.cell_type(table)?.width();
        let old = column.cells().to_vec();
        let cells = column.cells_mut();
        for (new_row, old_row) in order.iter().enumerate() {
            cells[new_row * width..(new_row + 1) * width]
                .copy_from_slice(&old[old_row * width..(old_row + 1) * width]);
        }
    }
    let mut relations = Vec::new();
    for (name, other) in doc.tables.iter_mut() {
        let pointing: Vec<String> = other
            .columns()
            .iter()
            .filter(|column| column.relation() == Some(table))
            .map(|column| column.name().to_owned())
            .collect();
        for column_name in pointing {
            let Some(column) = other.column_mut(&column_name) else {
                continue;
            };
            for (row, cell) in column
                .cells_mut()
                .as_chunks_mut::<8>()
                .0
                .iter_mut()
                .enumerate()
            {
                let raw = u64::from_le_bytes(*cell);
                let index = raw & INDEX_MASK;
                if index == NO_ROW {
                    continue;
                }
                let new_index = usize::try_from(index)
                    .ok()
                    .and_then(|index| new_row_of_old.get(index))
                    .ok_or_else(|| {
                        fail(format!(
                            "`{name}.{column_name}` row {row} points past the rows of `{table}`"
                        ))
                    })?;
                let rewritten = (raw & !INDEX_MASK) | u64::from(*new_index);
                *cell = rewritten.to_le_bytes();
            }
            relations.push((name.clone(), column_name));
        }
    }
    manifest.push(ManifestEntry::RowsRemapped {
        table: table.to_owned(),
        relations,
    });
    // Two reorderings of one table compose.
    let composed = match events.rows.remove(table) {
        Some(earlier) => earlier
            .iter()
            .map(|mid| {
                usize::try_from(*mid)
                    .ok()
                    .and_then(|mid| new_row_of_old.get(mid))
                    .copied()
                    .unwrap_or(u32::MAX)
            })
            .collect(),
        None => new_row_of_old,
    };
    events.rows.insert(table.to_owned(), composed);
    Ok(())
}

/// Rewrites the row references that live in table columns (the `scope` of
/// `event_history` and `pending_choice`, ...) when rows or content ids moved.
///
/// Each live cell is rewritten from the content index **as the save wrote it**
/// (`RowColumn::remap` maps it itself, and looks the row up in the table of the
/// new content index), so this must run before the content columns are.
fn remap_row_columns(
    doc: &mut SaveDoc,
    registry: &TableRegistry,
    remap: &ContentRemap,
    plan: &EventPlan,
    manifest: &mut Vec<ManifestEntry>,
) -> Result<(), SaveError> {
    if plan.rows.is_empty() && remap.is_identity() {
        return Ok(());
    }
    let context = EventMapContext {
        rows: &plan.rows,
        content: remap,
        registry,
    };
    let mut mapper = ContextMapper::new(&context);
    for declared in registry.row_columns() {
        let Some(table) = doc.tables.get_mut(declared.table) else {
            continue;
        };
        let live = table.live_flags()?;
        let Some(contents) = table.column(declared.content_column) else {
            continue;
        };
        let contents: Vec<u32> = contents
            .cells()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|cell| u32::from_le_bytes(*cell))
            .collect();
        let Some(target) = table.column_mut(declared.column) else {
            continue;
        };
        let mut changed = false;
        for (row, cell) in target
            .cells_mut()
            .as_chunks_mut::<8>()
            .0
            .iter_mut()
            .enumerate()
        {
            // A free slot holds defaults, not a reference.
            if !live.get(row).copied().unwrap_or(false) {
                continue;
            }
            let content = contents.get(row).copied().unwrap_or(u32::MAX);
            // The same refusal the content column itself gets, whether or not
            // this row's scope is set.
            remap.check_index(
                declared.table,
                declared.content_column,
                row,
                declared.content_kind,
                content,
            )?;
            let old = u64::from_le_bytes(*cell);
            let new = declared.remap(content, old, &mut mapper).map_err(|error| {
                fail(format!(
                    "`{}.{}` row {row}: {error}",
                    declared.table, declared.column
                ))
            })?;
            if new != old {
                *cell = new.to_le_bytes();
                changed = true;
            }
        }
        if changed {
            manifest.push(ManifestEntry::ColumnMapped {
                table: declared.table.to_owned(),
                column: declared.column.to_owned(),
            });
        }
    }
    Ok(())
}

/// Rewrites the queued events the steps map or whose kind declared a payload
/// layout, and the queued commands whose type declared one, and refuses a queue
/// that holds an event or command nobody answers for when rows or content ids
/// moved. A `MapEvents` for a kind goes before the layouts.
fn map_events(
    doc: &mut SaveDoc,
    registry: &TableRegistry,
    remap: &ContentRemap,
    fingerprints: &Fingerprints,
    plan: &EventPlan,
    definitions: &RowDefinitions,
    manifest: &mut Vec<ManifestEntry>,
) -> Result<(), SaveError> {
    // Content or a map the save was not made with (a step accepted the
    // difference) can have moved whatever an event points at, declared or not.
    let moved = !plan.rows.is_empty()
        || !remap.is_identity()
        || fingerprints.content_accepted
        || fingerprints.map_accepted;
    // Options nobody can vouch for: the queued answers and commands are read to
    // be refused, as one may name an option.
    let unvouched = remap.lacks_option_tables(registry);
    if moved
        && let Some(event) = doc.events.iter().find(|event| {
            event.kind != EventKind::INTERNAL_COMMAND.0
                && !plan.mappers.contains_key(&event.kind)
                && registry.typed_event(event.kind).is_none()
                && !registry.is_plain_event(event.kind)
        })
    {
        return Err(fail(format!(
            "the queued event of kind {} (due at tick {}) may point at rows or content ids that moved (or at content a step accepted as different); rewrite it with MapEvents, declare its payload layout (declare_event_payloads) or declare its kind plain",
            event.kind, event.tick
        )));
    }
    let context = EventMapContext {
        rows: &plan.rows,
        content: remap,
        registry,
    };
    for (kind, f) in &plan.mappers {
        let mut count = 0u64;
        if doc.events.iter().any(|event| event.kind == *kind) {
            doc.events.rewrite(|event| {
                if event.kind != *kind {
                    return Ok(None);
                }
                let mapped = f(event.to_event(), &context).map_err(|reason| {
                    fail(format!(
                        "event of kind {kind} due at tick {}: {reason}",
                        event.tick
                    ))
                })?;
                if mapped.seq != event.seq || mapped.kind != event.kind {
                    return Err(fail(format!(
                        "the mapping of event kind {kind} changed the event's seq or kind"
                    )));
                }
                count += 1;
                Ok(Some(mapped))
            })?;
        }
        if count > 0 {
            manifest.push(ManifestEntry::EventsMapped { kind: *kind, count });
        }
    }
    if moved || unvouched {
        let mut mapper = ContextMapper::new(&context);
        mapper.definitions = Some(definitions);
        let mut counts: BTreeMap<u32, u64> = BTreeMap::new();
        doc.events.rewrite(|event| {
            if plan.mappers.contains_key(&event.kind) {
                return Ok(None);
            }
            if event.kind == EventKind::INTERNAL_COMMAND.0 {
                let payload = remap_command(event.tick, event.payload, registry, &mut mapper)?;
                if payload == event.payload {
                    return Ok(None);
                }
                *counts.entry(event.kind).or_default() += 1;
                return Ok(Some(SavedEvent {
                    payload,
                    ..event.to_event()
                }));
            }
            let Some(layout) = registry.typed_event(event.kind) else {
                return Ok(None);
            };
            let (order_key, payload) = layout
                .remap(event.order_key, event.payload, &mut mapper)
                .map_err(|error| match mapper.lost.take() {
                    Some((kind, id)) => SaveError::MissingContentId { kind, id },
                    None => fail(format!(
                        "event of kind {} due at tick {}: {error}",
                        event.kind, event.tick
                    )),
                })?;
            if order_key == event.order_key && payload == event.payload {
                return Ok(None);
            }
            *counts.entry(event.kind).or_default() += 1;
            Ok::<_, SaveError>(Some(SavedEvent {
                order_key,
                payload,
                ..event.to_event()
            }))
        })?;
        for (kind, count) in counts {
            manifest.push(ManifestEntry::EventsMapped { kind, count });
        }
    }
    doc.events.sort();
    Ok(())
}

/// Carries one queued command over: the references of its payload, through the
/// layout its type declared, and its issuer. `bytes` is the event's payload; the
/// result is the new one. An excess command of a system (`overflow`) only keeps
/// its issuer: it has no payload and is refused when it runs.
fn remap_command(
    tick: u64,
    bytes: &[u8],
    registry: &TableRegistry,
    mapper: &mut ContextMapper<'_, '_>,
) -> Result<Vec<u8>, SaveError> {
    let unmappable = |command: &str, reason: String| SaveError::UnmappableCommand {
        tick,
        command: command.to_owned(),
        reason,
    };
    let mut envelope = InternalEnvelope::decode(bytes)
        .map_err(|error| unmappable("?", format!("it cannot be read back: {error}")))?;
    let kind = envelope.kind.clone();
    let Some(issuers) = registry.issuer_map() else {
        return Err(unmappable(
            &kind,
            "the game declares no command payloads (declare_command_payloads)".to_owned(),
        ));
    };
    if !envelope.overflow {
        let Some(layout) = registry.command_layout(&kind) else {
            return Err(unmappable(
                &kind,
                "its type declares no payload layout (Command::PAYLOAD)".to_owned(),
            ));
        };
        let (_, payload) =
            layout
                .remap(0, &envelope.payload, mapper)
                .map_err(|error| match mapper.lost.take() {
                    Some((kind, id)) => SaveError::MissingContentId { kind, id },
                    None => unmappable(&kind, error.to_string()),
                })?;
        envelope.payload = payload;
    }
    envelope.issuer = issuers(envelope.issuer, mapper)
        .map_err(|reason| unmappable(&kind, format!("its issuer: {reason}")))?;
    Ok(envelope.encode())
}

/// Puts the columns of every table the game declares in the order it declares
/// them, and names the first column that is missing or does not belong, so a
/// migration that forgot one fails with the column's name.
fn arrange_columns(doc: &mut SaveDoc, registry: &TableRegistry) -> Result<(), SaveError> {
    for entry in registry.entries() {
        let name = entry.meta.name;
        let Some(table) = doc.tables.get_mut(name) else {
            continue;
        };
        let mut wanted: Vec<&str> = vec![GENERATIONS_COLUMN, LINKS_COLUMN];
        wanted.extend(entry.meta.canonical_columns().map(|column| column.name));
        let mismatch = |column: &str, reason: &str| SaveError::ColumnMismatch {
            table: name.to_owned(),
            column: column.to_owned(),
            reason: reason.to_owned(),
        };
        if let Some(missing) = wanted.iter().find(|wanted| table.column(wanted).is_none()) {
            return Err(mismatch(
                missing,
                "is missing after the migration (add it with AddColumn)",
            ));
        }
        if let Some(extra) = table
            .columns()
            .iter()
            .find(|column| !wanted.contains(&column.name()))
        {
            return Err(mismatch(
                extra.name(),
                "is not declared by the table (drop it or rename it in a migration step)",
            ));
        }
        table
            .columns_mut()
            .sort_by_key(|column| wanted.iter().position(|wanted| *wanted == column.name()));
    }
    Ok(())
}
