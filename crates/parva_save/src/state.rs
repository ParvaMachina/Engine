//! Saving a world to a container and loading it back.
//!
//! **What is written.** A save holds, as separate sections:
//!
//! - per table, a `meta` section (column declarations, row counts, allocator
//!   scalars; postcard) and one section per canonical column holding the
//!   column's canonical cell bytes exactly as the state hash sees them;
//! - the scheduled event queue, in its canonical form;
//! - the simulation state that is not a table: the per-issuer idempotency marks.
//!
//! - per content kind a game declared, an id table (`content_ids/<kind>`), so
//!   that a load can remap content references (see [`crate::remap`]);
//! - per content kind whose options are stored and the game gave the option ids
//!   of, an option id table (`option_ids/<kind>`), for the same reason.
//!
//! The tick, the seed, the content and map fingerprints, the game's save schema
//! and the world hash are in the header. Derived data (reverse relation
//! indexes, a pair table's pair index) is never written; it is rebuilt on load.
//!
//! **What is checked on load.** Everything the file claims is verified before
//! it is trusted: header and section checksums, layout, length ceilings, that
//! every column matches its table's declaration and has one cell per slot, that
//! relation ids point inside their target table, that the slot allocator state
//! is consistent, and finally that the restored world hashes to the header's
//! hash. Any failure rejects the whole save: there is no partial load.
//!
//! **Older saves.** A save whose save schema is older than the registry's is
//! brought up to date first (see [`crate::migrate`]): read raw, hash-checked
//! against its header, reshaped by the game's migration steps, then written as
//! an in-memory container and loaded by exactly the checks above. The same
//! route remaps content references when the content's ids changed.
//!
//! **Other content.** When the caller expects a content fingerprint and the
//! save has another, and no migration step accepts it, the save still loads if
//! it carries everything needed to follow its references: the id table of every
//! content kind the game declares, for every scope declaration of the game a
//! table for each of those ids, the option id table of every kind whose options
//! it refers to, and no reference (in a live cell or a queued event) to an id or
//! an option the content has lost. It then takes the route of a migration, so a
//! queued event
//! nobody can rewrite (opaque: no payload layout and not declared plain, the
//! engine's internal commands included) refuses it too. A game that declares no
//! content kind has nothing to prove its indices with, and its saves load only
//! into the content they were made with.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use parva_sim::{
    ByteReader, CanonWriter, ColumnParts, EventHandle, EventKind, EventQueue, Issuer, LedgerLineId,
    RawRef, RowId, Sim, Snapshot, TableParts, TableTag, World, ledger,
};
use serde::{Deserialize, Serialize};

use crate::atomic::write_atomic;
use crate::cell::CellType;
use crate::codec::Codec;
use crate::container::{
    Container, Count, SectionReader, VALUES_PER_COLUMN, VALUES_PER_MARK, encode_container,
};
use crate::doc::{DocTable, content_ids_section, count_content_ids, read_content_ids};
use crate::error::SaveError;
use crate::header::{ContainerKind, Header};
use crate::limits::Limits;
use crate::migrate::{
    Fingerprints, MigrationOp, MigrationReport, MigrationStep, accepted_fingerprints,
    migrate_container, provided_content_ids,
};
use crate::registry::{
    FREE_HEAD_SCALAR, GENERATIONS_COLUMN, LINKS_COLUMN, LIVE_SCALAR, TableEntry, TableRegistry,
    TableState, saved_type_name,
};
use crate::remap::{
    ContentRemap, check_content_cells, check_event_references, check_option_cells, doc_cells,
    option_kind_of, option_section, option_sections,
};
use crate::scope::{
    accepted_scope_changes, check_scope_tables, read_scope_columns, scope_sections,
};
use crate::section::{MIN_SECTION_SCHEMA_VERSION, SECTION_SCHEMA_VERSION, Section, names};

/// Smallest and largest accepted chunk size (rows per chunk), as in `parva_sim`.
const MIN_CHUNK_ROWS: u32 = 2;
const MAX_CHUNK_ROWS: u32 = 1 << 20;

/// Who wrote a save: what a loader checks it against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveIdentity {
    /// Identifier of the game.
    pub game_id: String,
    /// Version of the game (semver text).
    pub game_version: String,
    /// Fingerprint of the content the world was built from.
    pub content_fingerprint: [u8; 32],
    /// Fingerprint of the baked map.
    pub map_fingerprint: [u8; 32],
}

/// How a save is written.
#[derive(Clone, Debug)]
pub struct SaveOptions {
    /// Codec of the sections: zstd for hand-made saves, lz4 for autosaves.
    pub codec: Codec,
    /// Ceilings the written container must respect.
    pub limits: Limits,
}

impl Default for SaveOptions {
    fn default() -> Self {
        SaveOptions {
            codec: Codec::Zstd,
            limits: Limits::default(),
        }
    }
}

impl SaveOptions {
    /// Options for an autosave: lz4 sections, which compress much faster than
    /// zstd at a somewhat larger size. The file loads exactly like any other.
    pub fn autosave() -> SaveOptions {
        SaveOptions {
            codec: Codec::Lz4,
            ..SaveOptions::default()
        }
    }
}

/// Simulation state outside the world that a resumed run needs: the seed (not
/// part of the hash) and the idempotency marks that keep a command from being
/// applied twice across a load.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimResume {
    /// World seed of the random streams.
    pub seed: u64,
    /// Highest applied `seq` of every issuer, in issuer order.
    pub applied_seqs: Vec<(Issuer, u64)>,
}

impl SimResume {
    /// What `sim` needs to continue a run after its world was loaded.
    pub fn of(sim: &Sim) -> SimResume {
        SimResume {
            seed: sim.config().seed,
            applied_seqs: sim.applied_seqs(),
        }
    }

    /// Restores the idempotency marks into a simulation built around the
    /// loaded world. The seed belongs in its [`SimConfig`](parva_sim::SimConfig).
    pub fn apply_to(&self, sim: &mut Sim) {
        for (issuer, seq) in &self.applied_seqs {
            sim.restore_applied_seq(*issuer, *seq);
        }
    }
}

/// What a loader insists on before it reads any section.
#[derive(Clone, Debug, Default)]
pub struct Expect {
    /// Required game id.
    pub game_id: Option<String>,
    /// Required content fingerprint.
    pub content_fingerprint: Option<[u8; 32]>,
    /// Required map fingerprint.
    pub map_fingerprint: Option<[u8; 32]>,
}

/// A loaded save: the verified header, the world, and what to resume with.
#[derive(Debug)]
pub struct LoadedSave {
    /// The save's header.
    pub header: Header,
    /// The restored world, at the header's tick.
    pub world: World,
    /// Seed and idempotency marks.
    pub resume: SimResume,
    /// What was changed to bring the save up to date: `None` when the file
    /// already matched the game's save schema, content ids and, if the caller
    /// expected one, content fingerprint. After a migration `header` is the
    /// migrated one (current save schema, the fingerprints the caller expects,
    /// the migrated world hash).
    /// [`MigrationReport::content_fingerprint_accepted`] says that the save was
    /// made with other content than the one expected.
    pub migration: Option<MigrationReport>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ColumnMetaPayload {
    pub(crate) name: String,
    pub(crate) ty: String,
    pub(crate) relation: Option<String>,
    pub(crate) rows: u64,
    pub(crate) chunk_rows: u32,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct TableMetaPayload {
    pub(crate) columns: Vec<ColumnMetaPayload>,
    pub(crate) scalars: Vec<(String, u64)>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SimStatePayload {
    pub(crate) applied_seqs: Vec<(u32, u64)>,
}

/// Refuses a bookkeeping section being written that is longer than `limit` bytes
/// (the reader would refuse it too).
pub(crate) fn check_payload_len(section: &str, bytes: &[u8], limit: u64) -> Result<(), SaveError> {
    if bytes.len() as u64 > limit {
        return Err(SaveError::limit(
            format!("section `{section}`"),
            limit,
            bytes.len() as u64,
        ));
    }
    Ok(())
}

pub(crate) fn encode_payload<T: Serialize>(section: &str, value: &T) -> Result<Vec<u8>, SaveError> {
    postcard::to_allocvec(value).map_err(|error| SaveError::malformed(section, error))
}

// --- writing -------------------------------------------------------------------

/// Encodes `snapshot` as a save container.
///
/// `resume` carries the seed and idempotency marks that are not in the world;
/// take them from the simulation at the same tick as the snapshot
/// ([`SimResume::of`]).
pub fn encode_snapshot(
    snapshot: &Snapshot,
    resume: &SimResume,
    identity: &SaveIdentity,
    registry: &TableRegistry,
    options: &SaveOptions,
) -> Result<Vec<u8>, SaveError> {
    if registry.is_for_inspection() {
        return Err(SaveError::Registry(
            "a registry made to inspect a save writes none".into(),
        ));
    }
    let registered: BTreeSet<&str> = registry.names().collect();
    for name in snapshot.table_names() {
        if !registered.contains(name) {
            return Err(SaveError::TableMismatch(name.to_owned()));
        }
    }
    let present: BTreeSet<&str> = snapshot.table_names().collect();
    let codec = options.codec;
    let mut sections = Vec::new();
    for entry in registry.entries() {
        let name = entry.meta.name;
        if !present.contains(name) {
            return Err(SaveError::TableMismatch(name.to_owned()));
        }
        // The reader's ceilings and shape rules apply to what is written too:
        // a save that could not be loaded must never replace one that can.
        let table = DocTable::collect(entry.meta, |visitor| (entry.visit)(snapshot, visitor))?;
        check_references(&table, registry)?;
        registry.check_row_count(name, table.slots())?;
        sections.extend(table.sections(codec, &options.limits)?);
    }

    let mut events = CanonWriter::new_vec();
    snapshot.events().write_canon(&mut events);
    let events = events.into_inner();
    // Reading what was just written back through the loader's own decoder
    // enforces its ceilings (event count, sequence counter, payload length);
    // the references of the queued events are held to the loader's rule.
    let events = decode_events(events, &options.limits)?;
    check_event_references(&events, registry)?;
    sections.push(Section::new(names::EVENTS, codec, events.into_bytes()));
    let sim_state = SimStatePayload {
        applied_seqs: resume
            .applied_seqs
            .iter()
            .map(|(issuer, seq)| (issuer.0, *seq))
            .collect(),
    };
    check_sim_state(&sim_state, &options.limits)?;
    let sim_state = encode_payload(names::SIM_STATE, &sim_state)?;
    sections.push(Section::new(names::SIM_STATE, codec, sim_state));
    let mut listed = 0;
    for kind in registry.content_kinds() {
        let ids = &registry.kind_ids(kind)?.ids;
        count_content_ids(&mut listed, ids.len(), &options.limits)?;
        sections.push(content_ids_section(kind, ids, codec, &options.limits)?);
    }
    sections.extend(scope_sections(registry, codec, &options.limits)?);
    sections.extend(option_sections(registry, codec, &options.limits)?);

    let mut header = Header::new(
        ContainerKind::Save,
        &identity.game_id,
        &identity.game_version,
    );
    header.content_fingerprint = identity.content_fingerprint;
    header.map_fingerprint = identity.map_fingerprint;
    header.tick = snapshot.tick();
    header.seed = resume.seed;
    header.world_hash = snapshot.hash();
    header.save_schema = registry.save_schema();
    encode_container(header, sections, &options.limits)
}

/// The content indices and options the live cells of `table` hold must be ones
/// the ids given to the registry have: the load would refuse them, so the save
/// is not written.
fn check_references(table: &DocTable, registry: &TableRegistry) -> Result<(), SaveError> {
    for declared in registry.content_refs() {
        if declared.table != table.name() {
            continue;
        }
        let cells = |name: &str| doc_cells(table, name);
        check_content_cells(
            &declared.table,
            &declared.column,
            &declared.kind,
            registry.kind_ids(&declared.kind)?.ids.len() as u64,
            cells(&declared.column)?,
            cells(LINKS_COLUMN)?,
        )?;
    }
    check_option_cells(table.name(), registry, |name| doc_cells(table, name))
}

/// Encodes the current state of `sim`.
///
/// Commands still waiting for their tick boundary are not part of the world and
/// would be lost, so a simulation with a non-empty queue is refused: save at a
/// tick boundary after the queue has drained.
pub fn encode_sim(
    sim: &Sim,
    identity: &SaveIdentity,
    registry: &TableRegistry,
    options: &SaveOptions,
) -> Result<Vec<u8>, SaveError> {
    let pending = sim.pending_commands();
    if pending > 0 {
        return Err(SaveError::PendingCommands(pending));
    }
    encode_snapshot(
        &sim.snapshot(),
        &SimResume::of(sim),
        identity,
        registry,
        options,
    )
}

/// Writes `bytes` (a container) to `path` atomically.
pub fn write_save_file(path: &Path, bytes: &[u8]) -> Result<(), SaveError> {
    write_atomic(path, bytes)
}

/// Reads only the header of the save at `path`: no section is touched, no
/// world is built.
pub fn read_save_header(path: &Path, limits: &Limits) -> Result<Header, SaveError> {
    let mut file = std::fs::File::open(path)?;
    Header::read(&mut file, ContainerKind::Save, limits).map(|(header, _)| header)
}

// --- reading -------------------------------------------------------------------

/// Loads the save at `path`.
pub fn load_save_file(
    path: &Path,
    registry: &TableRegistry,
    expect: &Expect,
    limits: &Limits,
) -> Result<LoadedSave, SaveError> {
    let container = Container::read_file(path, ContainerKind::Save, limits)?;
    load_container(&container, registry, expect)
}

/// Loads a save held in memory.
pub fn load_save(
    bytes: Vec<u8>,
    registry: &TableRegistry,
    expect: &Expect,
    limits: &Limits,
) -> Result<LoadedSave, SaveError> {
    let container = Container::parse(bytes, ContainerKind::Save, limits)?;
    load_container(&container, registry, expect)
}

/// Loads an opened save container.
///
/// A save of the registry's save schema whose content ids are the current ones
/// is restored as it is. An older one is migrated first, and one whose content
/// ids differ has its content references remapped; both go through the same
/// strict restore afterwards, and [`LoadedSave::migration`] says what was done.
pub fn load_container(
    container: &Container,
    registry: &TableRegistry,
    expect: &Expect,
) -> Result<LoadedSave, SaveError> {
    let header = container.header();
    check_game(header, expect)?;
    check_versions(container, registry)?;
    let plan = registry.migration_plan(header.save_schema)?;
    let fingerprints = resolve_fingerprints(container, registry, expect, &plan)?;
    // After the fingerprints, so that a save of another map says that rather
    // than how many rows it has, and before the migrating route reads every
    // column of the file.
    check_row_counts(container, registry, &plan)?;
    let provided = provided_content_ids(&plan)?;
    let remap = ContentRemap::build(
        container,
        registry,
        &provided,
        fingerprints.content_accepted,
        expect.content_fingerprint.is_some(),
    )?;
    // Before anything is read or rewritten: a definition scoped to another table
    // than the save was written with would have its rows read against the wrong one.
    // A save read as written has nothing to be compared with.
    if !registry.is_for_inspection() {
        let accepted = accepted_scope_changes(&plan, registry, &remap)?;
        check_scope_tables(container, registry, &remap, &accepted)?;
    }
    // Other content takes the migrating route even when no id moved: that is
    // where a queued event nobody answers for refuses the load.
    if plan.is_empty() && remap.is_identity() && !fingerprints.content_accepted {
        // Nothing is to be rewritten, but a reference to an option nobody can
        // vouch for refuses the load, and the migrating route is what looks at
        // every one of them.
        if remap.lacks_option_tables(registry) {
            migrate_container(container, registry, &plan, &remap, &fingerprints)?;
        }
        return restore_container(container, registry, None);
    }
    let migrated = migrate_container(container, registry, &plan, &remap, &fingerprints)?;
    restore_container(&migrated.container, registry, Some(migrated.report))
}

/// Holds the tables with a rule for their rows ([`TableRegistry::set_row_count`],
/// [`TableRegistry::set_max_row_count`]) to it, by their column declarations
/// alone: nothing their rows would take is allocated
/// for a file that is refused. A table a step of `plan` adds is not the file's to
/// answer for, and one the file lacks is reported where tables are matched.
fn check_row_counts(
    container: &Container,
    registry: &TableRegistry,
    plan: &[&MigrationStep],
) -> Result<(), SaveError> {
    let reader = container.reader();
    let limits = container.limits();
    for table in registry.sized_tables() {
        let added = plan.iter().flat_map(|step| &step.ops).any(
            |op| matches!(op, MigrationOp::AddTable { table: added } if added.name() == table),
        );
        let meta = names::table_meta(table);
        if added || !container.has_section(&meta) {
            continue;
        }
        let payload: TableMetaPayload = reader.postcard(
            &meta,
            limits.max_meta_len,
            Some(Count {
                max: u64::from(limits.max_sections),
                dump_values_each: VALUES_PER_COLUMN,
            }),
        )?;
        for column in &payload.columns {
            registry.check_row_count(table, column.rows)?;
        }
    }
    Ok(())
}

/// Section schema versions and the game's save schema must be ones this build
/// reads: a newer one is refused, as is one older than every migration.
fn check_versions(container: &Container, registry: &TableRegistry) -> Result<(), SaveError> {
    let header = container.header();
    for entry in &header.sections {
        if entry.schema_version > SECTION_SCHEMA_VERSION {
            return Err(SaveError::UnsupportedVersion {
                what: format!("section `{}`", entry.name),
                found: u32::from(entry.schema_version),
                supported: u32::from(SECTION_SCHEMA_VERSION),
            });
        }
        if entry.schema_version < MIN_SECTION_SCHEMA_VERSION {
            return Err(SaveError::InvalidSectionTable(format!(
                "section `{}` declares schema version {}, the oldest this build reads is {}",
                entry.name, entry.schema_version, MIN_SECTION_SCHEMA_VERSION
            )));
        }
    }
    if header.save_schema > registry.save_schema() {
        return Err(SaveError::UnsupportedVersion {
            what: "save schema".into(),
            found: header.save_schema,
            supported: registry.save_schema(),
        });
    }
    Ok(())
}

/// Restores a container the registry's tables match exactly.
fn restore_container(
    container: &Container,
    registry: &TableRegistry,
    migration: Option<MigrationReport>,
) -> Result<LoadedSave, SaveError> {
    let header = container.header();
    let limits = container.limits();
    let reader = container.reader();

    // Again on the container being restored, which a migration may have written,
    // and before the first column of any table is read.
    check_row_counts(container, registry, &[])?;

    // The tables the file holds must be exactly the registered ones.
    let in_file: BTreeSet<&str> = header
        .sections
        .iter()
        .filter_map(|entry| names::table_of_meta(&entry.name))
        .collect();
    let registered: BTreeSet<&str> = registry.names().collect();
    if let Some(table) = in_file.symmetric_difference(&registered).next() {
        return Err(SaveError::TableMismatch((*table).to_owned()));
    }

    let mut known: BTreeSet<String> = BTreeSet::new();
    known.insert(names::EVENTS.to_owned());
    known.insert(names::SIM_STATE.to_owned());
    for kind in registry.content_kinds() {
        known.insert(names::content_ids(kind));
        known.insert(names::scope_tables(kind));
        known.insert(option_section(kind));
    }
    // A registry made for inspection declares nothing about content, and reads
    // the tables of whatever kinds the save has.
    if registry.is_for_inspection() {
        for entry in &header.sections {
            if names::content_kind_of(&entry.name).is_some()
                || names::scope_kind_of(&entry.name).is_some()
                || option_kind_of(&entry.name).is_some()
            {
                known.insert(entry.name.clone());
            }
        }
    }
    let mut states = BTreeMap::new();
    for entry in registry.entries() {
        let state = decode_table(&reader, entry, limits, &mut known)?;
        states.insert(entry.meta.name, state);
    }
    if let Some(unknown) = header
        .sections
        .iter()
        .find(|section| !known.contains(&section.name))
    {
        return Err(SaveError::UnknownSection(unknown.name.clone()));
    }
    check_relations(&states)?;
    // Looking at a save runs no tick and is how a damaged one is looked into.
    if !registry.is_for_inspection() {
        check_ledger_lines(&states)?;
    }
    check_content_refs(&states, registry, container)?;
    for (name, state) in &states {
        check_option_cells(name, registry, |column| state_cells(state, column))?;
    }

    let events = read_events(&reader, limits)?;
    check_event_references(&events, registry)?;
    let applied_seqs = read_sim_state(&reader, limits)?;

    let mut world = World::new();
    for entry in registry.entries() {
        let state = states
            .remove(entry.meta.name)
            .ok_or_else(|| SaveError::TableMismatch(entry.meta.name.to_owned()))?;
        (entry.restore)(state, &mut world)?;
    }
    world.set_tick(header.tick);
    restore_events(&mut world, events)?;
    let actual = world.hash();
    if actual != header.world_hash {
        return Err(SaveError::WorldHashMismatch {
            expected: header.world_hash,
            actual,
        });
    }
    Ok(LoadedSave {
        header: header.clone(),
        world,
        resume: SimResume {
            seed: header.seed,
            applied_seqs,
        },
        migration,
    })
}

fn check_game(header: &Header, expect: &Expect) -> Result<(), SaveError> {
    if let Some(game_id) = &expect.game_id
        && *game_id != header.game_id
    {
        return Err(SaveError::GameMismatch {
            expected: game_id.clone(),
            found: header.game_id.clone(),
        });
    }
    Ok(())
}

/// Whether `container` holds what following its content references needs: the
/// game declares at least one content kind, the save has the id table of each,
/// and for every scope declaration of the game a table for every one of those
/// ids (a list it lacks, or a short one, would leave a definition uncompared).
/// Whether the ids it refers to are still there is checked while they are
/// remapped, and so is whether its options can be followed.
fn carries_content_tables(
    container: &Container,
    registry: &TableRegistry,
) -> Result<bool, SaveError> {
    let kinds = registry.content_kinds();
    if kinds.is_empty()
        || !kinds
            .iter()
            .all(|kind| container.has_section(&names::content_ids(kind)))
    {
        return Ok(false);
    }
    let reader = container.reader();
    let limits = container.limits();
    for declared in registry.scope_declarations() {
        let section = names::scope_tables(&declared.kind);
        if !container.has_section(&section) {
            return Ok(false);
        }
        let ids = names::content_ids(&declared.kind);
        let ids = read_content_ids(&reader, &ids, limits)?.len();
        let complete = read_scope_columns(&reader, &section, limits)?
            .iter()
            .any(|column| column.label == declared.label && column.tables.len() == ids);
        if !complete {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Compares the fingerprints with the caller's expectations. A map fingerprint
/// that differs is refused unless a step of `plan` accepts exactly that one; a
/// content fingerprint also when the save carries the tables to follow its
/// references ([`carries_content_tables`]). The header of a migrated save then
/// carries the expected (current) fingerprint.
fn resolve_fingerprints(
    container: &Container,
    registry: &TableRegistry,
    expect: &Expect,
    plan: &[&MigrationStep],
) -> Result<Fingerprints, SaveError> {
    let header = container.header();
    let (accepted_content, accepted_map) = accepted_fingerprints(plan);
    let mut resolved = Fingerprints {
        content: header.content_fingerprint,
        map: header.map_fingerprint,
        content_accepted: false,
        map_accepted: false,
    };
    if let Some(current) = expect.content_fingerprint
        && current != header.content_fingerprint
    {
        if !accepted_content.contains(&header.content_fingerprint)
            && !carries_content_tables(container, registry)?
        {
            return Err(SaveError::ContentMismatch);
        }
        resolved.content = current;
        resolved.content_accepted = true;
    }
    if let Some(current) = expect.map_fingerprint
        && current != header.map_fingerprint
    {
        if !accepted_map.contains(&header.map_fingerprint) {
            return Err(SaveError::MapMismatch);
        }
        resolved.map = current;
        resolved.map_accepted = true;
    }
    Ok(resolved)
}

/// The cells of the column `name` of a decoded table.
fn state_cells<'a>(state: &'a TableState, name: &str) -> Result<&'a [u8], SaveError> {
    if name == LINKS_COLUMN {
        return Ok(&state.parts.links.cells);
    }
    state
        .parts
        .columns
        .iter()
        .find(|column| column.name == name)
        .map(|column| column.cells.as_slice())
        .ok_or_else(|| SaveError::MissingSection(names::table_column(&state.name, name)))
}

/// Every live cell of a declared content reference column must point inside
/// the current id table of its kind.
fn check_content_refs(
    states: &BTreeMap<&'static str, TableState>,
    registry: &TableRegistry,
    container: &Container,
) -> Result<(), SaveError> {
    for declared in registry.content_refs() {
        let Some(state) = states.get(declared.table.as_str()) else {
            continue;
        };
        let len = if registry.is_for_inspection() {
            // Against the save's own table; with none there is nothing to
            // hold the index against.
            let section = names::content_ids(&declared.kind);
            if !container.has_section(&section) {
                continue;
            }
            read_content_ids(&container.reader(), &section, container.limits())?.len() as u64
        } else {
            registry.kind_ids(&declared.kind)?.ids.len() as u64
        };
        let column = state
            .parts
            .columns
            .iter()
            .find(|column| column.name == declared.column)
            .ok_or_else(|| SaveError::MissingSection(declared.column.clone()))?;
        check_content_cells(
            &declared.table,
            &declared.column,
            &declared.kind,
            len,
            &column.cells,
            &state.parts.links.cells,
        )?;
    }
    Ok(())
}

fn decode_table(
    reader: &SectionReader<'_>,
    entry: &TableEntry,
    limits: &Limits,
    known: &mut BTreeSet<String>,
) -> Result<TableState, SaveError> {
    let table = entry.meta.name;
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

    // The declaration: the allocator's columns, then the canonical columns.
    let mut expected: Vec<(&str, String, Option<&str>)> = vec![
        (GENERATIONS_COLUMN, "u32".to_owned(), None),
        (LINKS_COLUMN, "u32".to_owned(), None),
    ];
    for column in entry.meta.canonical_columns() {
        expected.push((
            column.name,
            saved_type_name(entry.meta, column)?,
            column.relation,
        ));
    }
    let mismatch = |column: &str, reason: String| SaveError::ColumnMismatch {
        table: table.to_owned(),
        column: column.to_owned(),
        reason,
    };
    if payload.columns.len() != expected.len() {
        return Err(mismatch(
            "*",
            format!(
                "the save has {} columns, the table declares {}",
                payload.columns.len(),
                expected.len()
            ),
        ));
    }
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

    let mut columns = Vec::with_capacity(expected.len());
    let mut slot_count: Option<u64> = None;
    for (column, (name, ty, relation)) in payload.columns.into_iter().zip(expected) {
        if column.name != name {
            return Err(mismatch(
                name,
                format!("found `{}` in its place", column.name),
            ));
        }
        if column.ty != ty {
            return Err(mismatch(
                name,
                format!("is `{}` in the save, `{ty}` in the table", column.ty),
            ));
        }
        if column.relation.as_deref() != relation {
            return Err(mismatch(
                name,
                "relation target differs from the table".into(),
            ));
        }
        check_shape(table, &column, &mut slot_count, limits)?;
        let width = CellType::parse(&ty, relation.is_some())
            .map(CellType::width)
            .ok_or_else(|| mismatch(name, format!("cell type `{ty}` cannot be saved")))?;
        let section = names::table_column(table, name);
        known.insert(section.clone());
        let expected_len = column.rows.checked_mul(width as u64).ok_or_else(|| {
            mismatch(
                name,
                format!("{} rows of {width} bytes overflow", column.rows),
            )
        })?;
        let cells = reader
            .exact_bytes(&section, expected_len)
            .map_err(|error| match error {
                SaveError::InflatedSizeMismatch {
                    expected, actual, ..
                } => mismatch(
                    name,
                    format!(
                        "holds {actual} bytes, {} rows of {width} bytes need {expected}",
                        column.rows
                    ),
                ),
                other => other,
            })?;
        columns.push(ColumnParts {
            name: column.name,
            chunk_rows: column.chunk_rows,
            cells,
        });
    }

    let scalar = |name: &str| -> Result<u32, SaveError> {
        let value = payload
            .scalars
            .iter()
            .find(|(scalar, _)| scalar == name)
            .map(|(_, value)| *value)
            .unwrap_or_default();
        u32::try_from(value).map_err(|_| SaveError::InvalidArena {
            table: table.to_owned(),
            reason: format!("scalar `{name}` does not fit 32 bits"),
        })
    };
    let (free_head, live) = (scalar(FREE_HEAD_SCALAR)?, scalar(LIVE_SCALAR)?);
    let mut columns = columns.into_iter();
    let (Some(generations), Some(links)) = (columns.next(), columns.next()) else {
        return Err(mismatch("*", "the allocator columns are missing".into()));
    };
    let parts = TableParts {
        generations,
        links,
        free_head,
        live,
        columns: columns.collect(),
    };
    // The allocator is validated by the code that rebuilds it.
    parts.arena().map_err(|error| SaveError::InvalidArena {
        table: table.to_owned(),
        reason: error.to_string(),
    })?;
    Ok(TableState {
        name: table.to_owned(),
        slots: slot_count.unwrap_or(0),
        relations: entry
            .meta
            .relation_columns()
            .map(|column| (column.name, column.relation.unwrap_or_default()))
            .collect(),
        parts,
    })
}

/// Shape checks shared by writing, loading and dumping: the row ceiling, a
/// sane chunk size, and one row count for every column of a table.
pub(crate) fn check_shape(
    table: &str,
    column: &ColumnMetaPayload,
    slot_count: &mut Option<u64>,
    limits: &Limits,
) -> Result<(), SaveError> {
    let mismatch = |reason: String| SaveError::ColumnMismatch {
        table: table.to_owned(),
        column: column.name.clone(),
        reason,
    };
    if column.rows > limits.max_rows {
        return Err(SaveError::limit(
            format!("rows of `{table}.{}`", column.name),
            limits.max_rows,
            column.rows,
        ));
    }
    if !(MIN_CHUNK_ROWS..=MAX_CHUNK_ROWS).contains(&column.chunk_rows)
        || !column.chunk_rows.is_power_of_two()
    {
        return Err(mismatch(format!(
            "chunk size {} is not a power of two in range",
            column.chunk_rows
        )));
    }
    match *slot_count {
        None => *slot_count = Some(column.rows),
        Some(rows) if rows != column.rows => {
            return Err(mismatch(format!(
                "has {} rows, the table has {rows} slots",
                column.rows
            )));
        }
        Some(_) => {}
    }
    Ok(())
}

/// Relation ids must point inside their target table.
fn check_relations(states: &BTreeMap<&'static str, TableState>) -> Result<(), SaveError> {
    for state in states.values() {
        for (name, target) in &state.relations {
            let target_state = states
                .get(target)
                .ok_or_else(|| SaveError::TableMismatch((*target).to_owned()))?;
            let slots = target_state.slots;
            let column = state
                .parts
                .columns
                .iter()
                .find(|column| column.name == *name)
                .ok_or_else(|| SaveError::MissingSection((*name).to_owned()))?;
            for (row, chunk) in column.cells.as_chunks::<8>().0.iter().enumerate() {
                // The low half of a raw id is the slot index; `u32::MAX` is "no row".
                let index = (u64::from_le_bytes(*chunk) & 0xFFFF_FFFF) as u32;
                if index != u32::MAX && u64::from(index) >= slots {
                    return Err(SaveError::IdOutOfRange {
                        table: state.name.clone(),
                        column: (*name).to_owned(),
                        row: row as u64,
                        index,
                        target: (*target).to_owned(),
                        slots,
                    });
                }
            }
        }
    }
    Ok(())
}

/// Every line of the ledger must name an account: a table of the game (its
/// `table` tag), a slot that table has (`owner`) and one of its columns
/// (`entry`). These are packed numbers, which no relation declares, and the
/// tick sums the lines by them. Free slots are held to it too, as the sums read
/// every slot; a line of a removed row stays within the slots.
fn check_ledger_lines(states: &BTreeMap<&'static str, TableState>) -> Result<(), SaveError> {
    let name = <LedgerLineId as RowId>::TABLE;
    let Some(lines) = states.get(name) else {
        return Ok(());
    };
    let mismatch = |column: &str, reason: String| SaveError::ColumnMismatch {
        table: name.to_owned(),
        column: column.to_owned(),
        reason,
    };
    // `tag -> (table, slots, the keys of its columns)`.
    let accounts: BTreeMap<u32, (&str, u64, BTreeSet<u32>)> = states
        .iter()
        .map(|(table, state)| {
            let keys = state
                .parts
                .columns
                .iter()
                .map(|column| ledger::column_key(table, &column.name))
                .collect();
            (TableTag::of(table).0, (*table, state.slots, keys))
        })
        .collect();
    let owners = state_cells(lines, "owner")?.as_chunks::<8>().0;
    let entries = state_cells(lines, "entry")?.as_chunks::<8>().0;
    let tags = state_cells(lines, "table")?.as_chunks::<4>().0;
    for (row, ((owner, entry), tag)) in owners.iter().zip(entries).zip(tags).enumerate() {
        let owner = RawRef::from_raw(u64::from_le_bytes(*owner));
        if owner == RawRef::NONE {
            continue;
        }
        let tag = u32::from_le_bytes(*tag);
        let Some((table, slots, keys)) = accounts.get(&tag) else {
            let reason = format!("row {row}: no table of the game has the tag {tag:#010x}");
            return Err(mismatch("table", reason));
        };
        if u64::from(owner.index()) >= *slots {
            return Err(SaveError::IdOutOfRange {
                table: name.to_owned(),
                column: "owner".to_owned(),
                row: row as u64,
                index: owner.index(),
                target: (*table).to_owned(),
                slots: *slots,
            });
        }
        let key = RawRef::from_raw(u64::from_le_bytes(*entry)).generation();
        if !keys.contains(&key) {
            let reason = format!("row {row}: `{table}` has no column with the key {key:#010x}");
            return Err(mismatch("entry", reason));
        }
    }
    Ok(())
}

/// One queued event as saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedEvent {
    /// Tick the event is due at.
    pub tick: u64,
    /// Tie-break key among events due the same tick.
    pub order_key: u64,
    /// Insertion counter.
    pub seq: u64,
    /// Event kind number.
    pub kind: u32,
    /// Event payload.
    pub payload: Vec<u8>,
}

/// The saved event queue, held as its section: one buffer, read in firing
/// order ([`SavedEvents::iter`]).
#[derive(Clone, PartialEq, Eq)]
pub struct SavedEvents {
    /// The section's canonical bytes: the sequence counter, the event count
    /// (both `u64`), then the events back to back.
    bytes: Vec<u8>,
}

/// One queued event, borrowed from [`SavedEvents`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedEventRef<'a> {
    /// Tick the event is due at.
    pub tick: u64,
    /// Tie-break key among events due the same tick.
    pub order_key: u64,
    /// Insertion counter.
    pub seq: u64,
    /// Event kind number.
    pub kind: u32,
    /// Event payload.
    pub payload: &'a [u8],
}

impl SavedEventRef<'_> {
    /// The event on its own.
    pub fn to_event(self) -> SavedEvent {
        SavedEvent {
            tick: self.tick,
            order_key: self.order_key,
            seq: self.seq,
            kind: self.kind,
            payload: self.payload.to_vec(),
        }
    }

    fn order(&self) -> (u64, u64, u64) {
        (self.tick, self.order_key, self.seq)
    }
}

impl SavedEvent {
    fn borrowed(&self) -> SavedEventRef<'_> {
        SavedEventRef {
            tick: self.tick,
            order_key: self.order_key,
            seq: self.seq,
            kind: self.kind,
            payload: &self.payload,
        }
    }
}

/// Bytes before the first event: the sequence counter and the count.
const EVENTS_PREFIX_LEN: usize = 8 + 8;

/// Smallest encoded event: three `u64`, a `u32` and an empty payload's length.
const MIN_EVENT_LEN: usize = 8 * 3 + 4 + 8;

/// Appends the canonical form of `event`.
fn push_event(bytes: &mut Vec<u8>, event: SavedEventRef<'_>) {
    bytes.extend_from_slice(&event.tick.to_le_bytes());
    bytes.extend_from_slice(&event.order_key.to_le_bytes());
    bytes.extend_from_slice(&event.seq.to_le_bytes());
    bytes.extend_from_slice(&event.kind.to_le_bytes());
    bytes.extend_from_slice(&(event.payload.len() as u64).to_le_bytes());
    bytes.extend_from_slice(event.payload);
}

/// Reads one event from the front of `reader`.
fn read_event<'a>(reader: &mut ByteReader<'a>) -> Option<SavedEventRef<'a>> {
    Some(SavedEventRef {
        tick: reader.read_u64().ok()?,
        order_key: reader.read_u64().ok()?,
        seq: reader.read_u64().ok()?,
        kind: reader.read_u32().ok()?,
        payload: reader.read_bytes_prefixed().ok()?,
    })
}

impl SavedEvents {
    /// The queue's next sequence number.
    pub fn next_seq(&self) -> u64 {
        self.word(0)
    }

    /// Number of queued events.
    pub fn len(&self) -> usize {
        usize::try_from(self.word(8)).unwrap_or(usize::MAX)
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The queued events in firing order.
    pub fn iter(&self) -> impl Iterator<Item = SavedEventRef<'_>> + '_ {
        let mut reader = ByteReader::new(self.bytes.get(EVENTS_PREFIX_LEN..).unwrap_or_default());
        (0..self.len()).map_while(move |_| read_event(&mut reader))
    }

    /// The canonical bytes of the queue: what `EventQueue::write_canon` writes
    /// for the queue it was read from.
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Gives every event to `change`, which returns what replaces it (`None`:
    /// it stays as it is). The events keep their places:
    /// [`SavedEvents::sort`] puts them back in firing order.
    pub(crate) fn rewrite<E>(
        &mut self,
        mut change: impl FnMut(SavedEventRef<'_>) -> Result<Option<SavedEvent>, E>,
    ) -> Result<(), E> {
        let mut bytes = Vec::with_capacity(self.bytes.len());
        bytes.extend_from_slice(&self.bytes[..EVENTS_PREFIX_LEN]);
        for event in self.iter() {
            match change(event)? {
                Some(changed) => push_event(&mut bytes, changed.borrowed()),
                None => push_event(&mut bytes, event),
            }
        }
        self.bytes = bytes;
        Ok(())
    }

    /// Puts the events in firing order (events of equal order keep theirs).
    pub(crate) fn sort(&mut self) {
        if self.iter().map(|event| event.order()).is_sorted() {
            return;
        }
        let mut events: Vec<SavedEventRef<'_>> = self.iter().collect();
        events.sort_by_key(SavedEventRef::order);
        let mut bytes = Vec::with_capacity(self.bytes.len());
        bytes.extend_from_slice(&self.bytes[..EVENTS_PREFIX_LEN]);
        for event in events {
            push_event(&mut bytes, event);
        }
        self.bytes = bytes;
    }

    fn word(&self, at: usize) -> u64 {
        self.bytes
            .get(at..at + 8)
            .and_then(|word| word.try_into().ok())
            .map_or(0, u64::from_le_bytes)
    }
}

impl std::fmt::Debug for SavedEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        struct List<'a>(&'a SavedEvents);
        impl std::fmt::Debug for List<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_list().entries(self.0.iter()).finish()
            }
        }
        f.debug_struct("SavedEvents")
            .field("next_seq", &self.next_seq())
            .field("events", &List(self))
            .finish()
    }
}

/// The event section of an opened save, checked. A queue above the ceiling is
/// refused on the count it declares, before the section is inflated.
pub(crate) fn read_events(
    reader: &SectionReader<'_>,
    limits: &Limits,
) -> Result<SavedEvents, SaveError> {
    declared_events(reader, limits)?;
    decode_events(reader.bytes(names::EVENTS, limits.max_section_len)?, limits)
}

/// The number of events the section declares, held to the ceiling before the
/// section is inflated; `None` when it is too short to say.
pub(crate) fn declared_events(
    reader: &SectionReader<'_>,
    limits: &Limits,
) -> Result<Option<u64>, SaveError> {
    // The count is the second word of the section.
    let Some(head) = reader.head(names::EVENTS)? else {
        return Ok(None);
    };
    let Some(word) = head.last_chunk() else {
        return Ok(None);
    };
    let count = u64::from_le_bytes(*word);
    check_event_count(count, limits)?;
    Ok(Some(count))
}

fn check_event_count(count: u64, limits: &Limits) -> Result<(), SaveError> {
    if count > limits.max_events {
        return Err(SaveError::limit("queued events", limits.max_events, count));
    }
    Ok(())
}

/// Checks the bytes of an event section and keeps them as the queue.
pub(crate) fn decode_events(bytes: Vec<u8>, limits: &Limits) -> Result<SavedEvents, SaveError> {
    let bad = |reason: &str| SaveError::malformed(names::EVENTS, reason);
    let ends = || SaveError::malformed(names::EVENTS, "the section ends before the queue does");
    let mut reader = ByteReader::new(&bytes);
    let next_seq = reader.read_u64().map_err(|_| ends())?;
    let count = reader.read_u64().map_err(|_| ends())?;
    check_event_count(count, limits)?;
    if next_seq > limits.max_event_seq {
        return Err(SaveError::limit(
            "event sequence counter",
            limits.max_event_seq,
            next_seq,
        ));
    }
    if usize::try_from(count)
        .ok()
        .and_then(|count| count.checked_mul(MIN_EVENT_LEN))
        .is_none_or(|needed| needed > bytes.len())
    {
        return Err(bad("the event count does not fit the section"));
    }
    let mut previous: Option<(u64, u64, u64)> = None;
    // Sequence numbers that rise in firing order are unique as they stand.
    let mut rising = true;
    for _ in 0..count {
        let event = read_event(&mut reader).ok_or_else(ends)?;
        if event.payload.len() as u64 > limits.max_payload_len {
            return Err(SaveError::limit(
                "event payload length",
                limits.max_payload_len,
                event.payload.len() as u64,
            ));
        }
        if event.seq >= next_seq {
            return Err(bad("an event's sequence number is not below the counter"));
        }
        if previous.is_some_and(|previous| previous >= event.order()) {
            return Err(bad("events are not in firing order"));
        }
        rising &= previous.is_none_or(|(_, _, seq)| seq < event.seq);
        previous = Some(event.order());
    }
    if !reader.is_empty() {
        return Err(bad("bytes remain after the queue"));
    }
    let events = SavedEvents { bytes };
    if !rising {
        let mut seqs: Vec<u64> = events.iter().map(|event| event.seq).collect();
        seqs.sort_unstable();
        if seqs.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(bad("two events share a sequence number"));
        }
    }
    Ok(events)
}

/// The issuer marks of a save, read through the bounded reader.
pub(crate) fn read_sim_state(
    reader: &SectionReader<'_>,
    limits: &Limits,
) -> Result<Vec<(Issuer, u64)>, SaveError> {
    // An issuer mark is at most a 5-byte and a 10-byte varint.
    let max_len = limits
        .max_issuer_marks
        .saturating_mul(15)
        .saturating_add(16);
    let payload: SimStatePayload = reader.postcard(
        names::SIM_STATE,
        max_len,
        Some(Count {
            max: limits.max_issuer_marks,
            dump_values_each: VALUES_PER_MARK,
        }),
    )?;
    check_sim_state(&payload, limits)
}

/// Checks issuer marks (read or about to be written) and converts them.
pub(crate) fn check_sim_state(
    payload: &SimStatePayload,
    limits: &Limits,
) -> Result<Vec<(Issuer, u64)>, SaveError> {
    if payload.applied_seqs.len() as u64 > limits.max_issuer_marks {
        return Err(SaveError::limit(
            "issuer marks",
            limits.max_issuer_marks,
            payload.applied_seqs.len() as u64,
        ));
    }
    if payload
        .applied_seqs
        .windows(2)
        .any(|pair| pair[0].0 >= pair[1].0)
    {
        return Err(SaveError::malformed(
            names::SIM_STATE,
            "issuer marks are not in ascending issuer order",
        ));
    }
    Ok(payload
        .applied_seqs
        .iter()
        .map(|(issuer, seq)| (Issuer(*issuer), *seq))
        .collect())
}

/// Rebuilds the event queue so that its canonical form (counter and sequence
/// numbers included) equals the saved one.
fn restore_events(world: &mut World, saved: SavedEvents) -> Result<(), SaveError> {
    let parts = saved.iter().map(|event| {
        (
            EventHandle {
                tick: event.tick,
                order_key: event.order_key,
                seq: event.seq,
            },
            EventKind(event.kind),
            event.payload.to_vec(),
        )
    });
    let queue =
        EventQueue::from_parts(saved.next_seq(), parts).map_err(|error| SaveError::Restore {
            table: names::EVENTS.to_owned(),
            reason: error.to_string(),
        })?;
    world.set_events(queue);
    Ok(())
}
