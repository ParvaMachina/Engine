//! Save ID remapping: content references that survive a change of content.
//!
//! Tables hold content (countries, rules, goods ...) by a dense `u32` index
//! into the content's id table, which is fast at run time but depends on the
//! order the content happened to load in: add, remove or reorder a mod and every
//! index in an old save would point at something else. So (ADR-018, R1):
//!
//! - the game declares which columns hold such an index and of which content
//!   kind ([`TableRegistry::declare_content_ref`]) and gives the kind's current
//!   ids ([`TableRegistry::set_content_ids`]);
//! - a save writes, next to the tables, one `content_ids/<kind>` section per
//!   kind: the ids in index order;
//! - a load compares them with the current ids, and when they differ rewrites
//!   every cell of the declared columns from the saved index to the index the
//!   same id has now (following `aliases` for renamed ids). An id that no live
//!   cell refers to may be gone; one a live cell refers to may not
//!   ([`SaveError::MissingContentId`]). A free slot holds a default, not a
//!   reference, and is left alone.
//!
//! `u32::MAX` is "no reference" and is never rewritten. A save without the id
//! table of a kind (written before the column existed) is taken as already
//! using the current ids only when the caller expected a content fingerprint and
//! it matched: the same content has the same ids. With no fingerprint expected
//! nothing says so, and the load is refused; it is refused too when a migration
//! step accepted that the fingerprint differs, because the content then changed
//! in a way nobody recorded, unless the step gives the old ids
//! (`MigrationOp::ProvideContentIds`).
//!
//! A save of other content than the caller expects needs no step when it
//! carries the id table of every declared kind and refers to no id that is gone
//! (see [`crate::state`]).
//!
//! **Options.** An option of an event is stored by its position in the event's
//! option list: `event_history.option`, `pending_choice.options` and
//! `.default_option` (`parva_sim::OPTION_COLUMNS`) and the option field of a
//! queued answer (`parva_sim::FieldKind::ContentOption`). A save therefore also
//! writes an `option_ids/<kind>` section ([`TableRegistry::set_option_ids`]):
//! the option ids of every definition, in the order of `content_ids/<kind>`. A
//! load rewrites those cells and fields by id and refuses a save that refers to
//! an option that is gone; options have no aliases, so a renamed one is gone.
//! The one exception is `event_history.option`, which only records what was
//! chosen: there the cell then names no option and the migration report says so
//! ([`ManifestEntry::OptionsForgotten`](crate::ManifestEntry)). Writing and
//! loading a save both hold every option, and every content index and option of
//! a queued event of a declared layout, to the ids given to the registry.
//! Without the section an option is taken by position only when the caller
//! expected a content fingerprint and it matched, as for a missing id table: a
//! save of other content, or one loaded with no fingerprint expected, is refused
//! when it refers to any option, because nothing says which one the number meant.
//!
//! **Queued events and row columns.** The table remapping does not look inside
//! an event payload. A kind that declared its payload layout
//! ([`TableRegistry::declare_event_payloads`]) is rewritten through it when ids
//! or rows move, and so are the row references that live in table columns
//! (`event_history.scope`, `pending_choice.scope`: the table a row belongs to
//! depends on the row's own content index). A kind that declared nothing is
//! opaque: when ids change (or a step accepts that content or map fingerprints
//! differ), a queued event of a kind that is neither declared plain
//! (`TableRegistry::declare_plain_events`) nor typed nor rewritten by a
//! `MigrationOp::MapEvents` (which can ask [`EventMapContext`](crate::EventMapContext)
//! for the new index of a content id) is a refused load, not a silent
//! mis-aimed event.
//!
//! **Queued commands** (`EventKind::INTERNAL_COMMAND`) follow the same moves
//! through the layout their type declared
//! ([`TableRegistry::declare_command_payloads`]) and the game's issuer mapping.
//! One that declared none refuses the load
//! ([`SaveError::UnmappableCommand`]).

use std::collections::{BTreeMap, BTreeSet};

use parva_sim::{
    EVENT_NONE_OPTION, EventKind, InternalEnvelope, MAX_CHOICE_OPTIONS, OPTION_COLUMNS,
    OptionColumn, OptionEncoding, RefMapper,
};
use serde::de::{Deserialize, DeserializeSeed, Deserializer, Error, SeqAccess, Visitor};

use crate::codec::Codec;
use crate::container::{Container, Count, Lists, SectionReader};
use crate::doc::{ALIVE_LINK, DocTable, SaveDoc, read_content_ids};
use crate::error::SaveError;
use crate::limits::Limits;
use crate::migrate::ManifestEntry;
use crate::registry::{KindIds, LINKS_COLUMN, TableRegistry};
use crate::section::{Section, names};
use crate::state::{SavedEvents, check_payload_len, encode_payload};

/// "No reference" in a content reference cell.
pub(crate) const NO_CONTENT: u32 = u32::MAX;

/// The table whose option column is a record of the past and nothing more: an
/// option that is gone is forgotten there, not refused.
const HISTORY_TABLE: &str = "event_history";

/// The name of an `option_ids/<kind>` section: the option ids of every
/// definition of `kind`, by content index.
const OPTION_IDS_PREFIX: &str = "option_ids/";

/// The content kind an `option_ids/<kind>` section belongs to.
pub(crate) fn option_kind_of(section: &str) -> Option<&str> {
    section
        .strip_prefix(OPTION_IDS_PREFIX)
        .filter(|kind| !kind.is_empty())
}

pub(crate) fn option_section(kind: &str) -> String {
    format!("{OPTION_IDS_PREFIX}{kind}")
}

/// The `option_ids/<kind>` sections a save of `registry` carries: one for every
/// kind something stores options of and the game gave the option ids of.
pub(crate) fn option_sections(
    registry: &TableRegistry,
    codec: Codec,
    limits: &Limits,
) -> Result<Vec<Section>, SaveError> {
    let mut sections = Vec::new();
    for kind in registry.option_content_kinds() {
        let Some(lists) = current_options(registry, &kind)? else {
            continue;
        };
        let name = option_section(&kind);
        // The reader's ceiling on the options of all the definitions together.
        let options: u64 = lists.iter().map(|list| list.len() as u64).sum();
        if options > limits.max_total_option_names() {
            return Err(SaveError::limit(
                format!("options of content kind `{kind}`"),
                limits.max_total_option_names(),
                options,
            ));
        }
        let bytes = encode_payload(&name, &lists)?;
        check_payload_len(&name, &bytes, limits.max_section_len)?;
        sections.push(Section::new(name, codec, bytes));
    }
    Ok(sections)
}

/// The option lists the game gave for `kind`, held to its content ids: one list
/// for every id.
fn current_options<'a>(
    registry: &'a TableRegistry,
    kind: &str,
) -> Result<Option<&'a [Vec<String>]>, SaveError> {
    let Some(lists) = registry.option_ids(kind) else {
        return Ok(None);
    };
    let ids = registry.kind_ids(kind)?.ids.len();
    if lists.len() != ids {
        return Err(SaveError::Registry(format!(
            "content kind `{kind}` has {ids} ids and option lists for {}",
            lists.len()
        )));
    }
    Ok(Some(lists))
}

/// The option ids of every definition of a kind, as a save holds them. A file of
/// a few bytes can list millions, so they share one buffer: an id costs its text
/// and four bytes, not an allocation of its own.
#[derive(Default)]
struct SavedOptions {
    /// Every id, one after the other.
    text: String,
    /// Where each id ends in `text`.
    ends: Vec<u32>,
    /// Where the ids of each definition end in `ends`.
    lists: Vec<u32>,
}

impl SavedOptions {
    /// The number of definitions.
    fn len(&self) -> usize {
        self.lists.len()
    }

    /// The option ids of the definition at `def`.
    fn get(&self, def: usize) -> Option<OptionList<'_>> {
        let end = *self.lists.get(def)? as usize;
        let start = def
            .checked_sub(1)
            .and_then(|before| self.lists.get(before))
            .map_or(0, |start| *start as usize);
        Some(OptionList {
            options: self,
            start,
            end,
        })
    }

    fn id(&self, at: usize) -> &str {
        let start = at
            .checked_sub(1)
            .map_or(0, |before| self.ends[before] as usize);
        &self.text[start..self.ends[at] as usize]
    }
}

/// The option ids of one definition in [`SavedOptions`].
#[derive(Clone, Copy)]
struct OptionList<'a> {
    options: &'a SavedOptions,
    start: usize,
    end: usize,
}

impl<'a> OptionList<'a> {
    fn len(self) -> usize {
        self.end - self.start
    }

    fn get(self, at: usize) -> Option<&'a str> {
        (at < self.len()).then(|| self.options.id(self.start + at))
    }

    fn ids(self) -> impl Iterator<Item = &'a str> {
        (self.start..self.end).map(move |at| self.options.id(at))
    }
}

/// An offset into [`SavedOptions`].
fn offset<E: Error>(at: usize) -> Result<u32, E> {
    u32::try_from(at).map_err(|_| E::custom("the option ids are too long"))
}

impl<'de> Deserialize<'de> for SavedOptions {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<SavedOptions, D::Error> {
        struct Lists;
        impl<'de> Visitor<'de> for Lists {
            type Value = SavedOptions;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("the option ids of every definition")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<SavedOptions, A::Error> {
                let mut options = SavedOptions::default();
                while seq.next_element_seed(List(&mut options))?.is_some() {
                    let end = offset(options.ends.len())?;
                    options.lists.push(end);
                }
                Ok(options)
            }
        }

        // One definition's list, read no further than a choice can hold: the
        // ceiling has to stop the reading, not judge what was already read.
        struct List<'a>(&'a mut SavedOptions);
        impl<'de> DeserializeSeed<'de> for List<'_> {
            type Value = ();

            fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
                deserializer.deserialize_seq(self)
            }
        }
        impl<'de> Visitor<'de> for List<'_> {
            type Value = ();

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "at most {MAX_CHOICE_OPTIONS} option ids")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
                let mut read = 0;
                while seq.next_element_seed(Id(self.0))?.is_some() {
                    if read == MAX_CHOICE_OPTIONS {
                        return Err(Error::custom("a definition has too many options"));
                    }
                    read += 1;
                }
                Ok(())
            }
        }

        // One id, appended to the buffer without a `String` of its own.
        struct Id<'a>(&'a mut SavedOptions);
        impl<'de> DeserializeSeed<'de> for Id<'_> {
            type Value = ();

            fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
                deserializer.deserialize_str(self)
            }
        }
        impl<'de> Visitor<'de> for Id<'_> {
            type Value = ();

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an option id")
            }

            fn visit_str<E: Error>(self, id: &str) -> Result<(), E> {
                self.0.text.push_str(id);
                let end = offset(self.0.text.len())?;
                self.0.ends.push(end);
                Ok(())
            }
        }

        deserializer.deserialize_seq(Lists)
    }
}

/// Reads an `option_ids/<kind>` section through the bounded reader; `ids` is the
/// number of definitions of the kind in the save.
fn read_option_ids(
    reader: &SectionReader<'_>,
    section: &str,
    ids: usize,
    limits: &Limits,
) -> Result<SavedOptions, SaveError> {
    let lists: SavedOptions = reader.decode_lists(
        section,
        limits.max_section_len,
        Count {
            max: ids as u64,
            dump_values_each: 1,
        },
        Lists {
            strings_before: 0,
            max_total: limits.max_total_option_names(),
        },
    )?;
    if lists.len() != ids {
        return Err(SaveError::malformed(
            section,
            "it does not have one option list for every id of the kind",
        ));
    }
    for def in 0..lists.len() {
        let mut seen = BTreeSet::new();
        if lists
            .get(def)
            .is_some_and(|list| list.ids().any(|id| !seen.insert(id)))
        {
            return Err(SaveError::malformed(
                section,
                "a definition lists an option twice",
            ));
        }
    }
    Ok(lists)
}

/// The cells of the column `name` of `table`.
pub(crate) fn doc_cells<'a>(table: &'a DocTable, name: &str) -> Result<&'a [u8], SaveError> {
    table
        .column(name)
        .map(|column| column.cells())
        .ok_or_else(|| SaveError::MissingSection(names::table_column(table.name(), name)))
}

/// Every option a live cell of the engine table `table` stores must be one the
/// option lists the game gave have. The one check of the write and the load:
/// what is refused by one is refused by the other. `cells` gives the bytes of a
/// column of the table (and of the allocator's links).
///
/// A registry made for inspection reads a save as written and checks nothing.
pub(crate) fn check_option_cells<'a>(
    table: &str,
    registry: &TableRegistry,
    cells: impl Fn(&str) -> Result<&'a [u8], SaveError>,
) -> Result<(), SaveError> {
    if registry.is_for_inspection() {
        return Ok(());
    }
    for column in OPTION_COLUMNS.iter().filter(|column| column.table == table) {
        let Some(kind) = registry.content_ref_kind(column.table, column.content_column) else {
            continue;
        };
        let Some(lists) = current_options(registry, kind)? else {
            continue;
        };
        for cell in option_cells(column, &cells)? {
            let len = usize::try_from(cell.def)
                .ok()
                .and_then(|def| lists.get(def))
                .map_or(0, Vec::len);
            let past = match column.encoding {
                OptionEncoding::Index => cell.value >= len as u64,
                OptionEncoding::Mask => len < 64 && cell.value >> len != 0,
            };
            if past {
                return Err(out_of_range(column, cell.row, cell.value, kind, len));
            }
        }
    }
    Ok(())
}

/// A live cell of an option column that names at least one option.
struct OptionCell {
    row: usize,
    /// The content index of the row's definition, as the table holds it.
    def: u32,
    value: u64,
}

fn option_cells<'a>(
    column: &OptionColumn,
    column_cells: impl Fn(&str) -> Result<&'a [u8], SaveError>,
) -> Result<Vec<OptionCell>, SaveError> {
    let live = column_cells(LINKS_COLUMN)?.as_chunks::<4>().0;
    let defs = column_cells(column.content_column)?.as_chunks::<4>().0;
    let cells = column_cells(column.column)?;
    let values: Vec<Option<u64>> = match column.encoding {
        OptionEncoding::Index => cells
            .as_chunks::<4>()
            .0
            .iter()
            .map(|cell| u32::from_le_bytes(*cell))
            .map(|value| (value != EVENT_NONE_OPTION).then_some(u64::from(value)))
            .collect(),
        OptionEncoding::Mask => cells
            .as_chunks::<8>()
            .0
            .iter()
            .map(|cell| u64::from_le_bytes(*cell))
            .map(|mask| (mask != 0).then_some(mask))
            .collect(),
    };
    Ok(values
        .into_iter()
        .zip(defs)
        .zip(live)
        .enumerate()
        .filter_map(|(row, ((value, def), link))| {
            let def = u32::from_le_bytes(*def);
            let alive = u32::from_le_bytes(*link) == ALIVE_LINK;
            let value = value?;
            (alive && def != NO_CONTENT).then_some(OptionCell { row, def, value })
        })
        .collect())
}

fn out_of_range(
    column: &OptionColumn,
    row: usize,
    value: u64,
    kind: &str,
    len: usize,
) -> SaveError {
    SaveError::ContentRefOutOfRange {
        table: column.table.to_owned(),
        column: column.column.to_owned(),
        row: row as u64,
        index: u32::try_from(value).unwrap_or(u32::MAX),
        kind: format!("{kind} option"),
        len: len as u64,
    }
}

/// Every content index and option a queued event or command of a declared
/// layout holds must be one the ids given to the registry have: the rule of a table cell, for
/// the write and the load alike. Only those references are judged: rows are not,
/// events of other kinds are opaque, and a payload is read as far as it follows
/// its layout (one that does not is refused by the load that has to rewrite it).
///
/// A registry made for inspection reads a save as written and checks nothing.
pub(crate) fn check_event_references(
    events: &SavedEvents,
    registry: &TableRegistry,
) -> Result<(), SaveError> {
    if registry.is_for_inspection() {
        return Ok(());
    }
    for (position, event) in events.iter().enumerate() {
        // A command that cannot be read back is left to the tick that runs it.
        let command = (event.kind == EventKind::INTERNAL_COMMAND.0)
            .then(|| InternalEnvelope::decode(event.payload).ok())
            .flatten();
        let (layout, order_key, payload) = match &command {
            Some(command) if !command.overflow => (
                registry.command_layout(&command.kind),
                0,
                command.payload.as_slice(),
            ),
            Some(_) => continue,
            None => (
                registry.typed_event(event.kind),
                event.order_key,
                event.payload,
            ),
        };
        let Some(layout) = layout else {
            continue;
        };
        let mut check = RangeCheck {
            registry,
            event: event.kind,
            position,
            refused: None,
        };
        let read = layout.remap(order_key, payload, &mut check);
        if let (Err(_), Some(refused)) = (read, check.refused) {
            return Err(refused);
        }
    }
    Ok(())
}

/// Rewrites nothing: refuses a reference of one queued event that is past what
/// the registry has.
struct RangeCheck<'a> {
    registry: &'a TableRegistry,
    event: u32,
    position: usize,
    refused: Option<SaveError>,
}

impl RangeCheck<'_> {
    fn refuse(&mut self, error: SaveError) -> String {
        let reason = error.to_string();
        self.refused = Some(error);
        reason
    }

    fn within(&mut self, kind: String, index: u32, len: usize) -> Result<u32, String> {
        if usize::try_from(index).is_ok_and(|at| at < len) {
            return Ok(index);
        }
        Err(self.refuse(SaveError::ContentRefOutOfRange {
            table: names::EVENTS.to_owned(),
            column: format!("kind {}", self.event),
            row: self.position as u64,
            index,
            kind,
            len: len as u64,
        }))
    }
}

impl RefMapper for RangeCheck<'_> {
    fn content(&mut self, kind: &str, index: u32) -> Result<u32, String> {
        let len = match self.registry.kind_ids(kind) {
            Ok(known) => known.ids.len(),
            Err(error) => return Err(self.refuse(error)),
        };
        self.within(kind.to_owned(), index, len)
    }

    fn option(&mut self, kind: &str, content: u32, option: u32) -> Result<u32, String> {
        let lists = match current_options(self.registry, kind) {
            Ok(Some(lists)) => lists,
            Ok(None) => return Ok(option),
            Err(error) => return Err(self.refuse(error)),
        };
        let len = usize::try_from(content)
            .ok()
            .and_then(|content| lists.get(content))
            .map_or(0, Vec::len);
        self.within(format!("{kind} option"), option, len)
    }

    fn row(&mut self, _table: &str, index: u32) -> Result<u32, String> {
        Ok(index)
    }
}

/// Why an option of a save cannot be carried over.
#[derive(Debug)]
pub(crate) enum OptionRefusal {
    /// The definition no longer has the option: `id` is `definition/option`.
    Lost { kind: String, id: String },
    /// The content differs and nothing says which option the index meant.
    NoTable { kind: String },
    /// The index is past the options the save lists for the definition.
    OutOfRange {
        kind: String,
        index: u32,
        len: usize,
    },
}

impl std::fmt::Display for OptionRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OptionRefusal::Lost { kind, id } => {
                write!(
                    f,
                    "option `{id}` of kind `{kind}` is not in the current content"
                )
            }
            OptionRefusal::NoTable { kind } => write!(
                f,
                "nothing says the options of kind `{kind}` are where they were (the content differs, or no fingerprint was expected), and they cannot be followed by id: the save or the game gives no option ids"
            ),
            OptionRefusal::OutOfRange { kind, index, len } => write!(
                f,
                "option index {index} is past the {len} options the save lists for a definition of kind `{kind}`"
            ),
        }
    }
}

/// The options of one content kind, in the save and now.
struct OptionRemap {
    /// The option ids of each saved content index.
    saved: SavedOptions,
    /// Current position of each saved option, per saved content index; `None`
    /// for a definition that is gone (its own reference is refused).
    mapping: Vec<Option<Vec<Option<u32>>>>,
    /// Whether every definition that is still there lists its options as before.
    identity: bool,
}

/// How the indices of one content kind change between a save and now.
struct KindRemap {
    /// Id of each index in the save.
    saved: Vec<String>,
    /// Current index of each saved index, `None` when its id is gone.
    mapping: Vec<Option<u32>>,
    /// Whether the save's ids are exactly the current ones.
    identity: bool,
    /// The option ids, when both the save and the game have them.
    options: Option<OptionRemap>,
    /// Whether, without them, an option index may not be kept: nothing says the
    /// content is the save's.
    needs_options: bool,
}

/// The remapping of every content kind a save holds ids for.
pub(crate) struct ContentRemap {
    /// Every kind the game declares.
    declared: Vec<String>,
    /// The kinds the save (or a step) gave ids for.
    kinds: BTreeMap<String, KindRemap>,
}

fn failed(reason: String) -> SaveError {
    SaveError::MigrationFailed {
        step: "content ids".to_owned(),
        reason,
    }
}

impl ContentRemap {
    /// Compares the id tables of `container` (or, for a kind it lacks, the ones
    /// a step `provided`) with the registry's current ones. `content_accepted`
    /// says a step accepted a content fingerprint that differs;
    /// `content_verified` says the caller gave the fingerprint it expects (it
    /// matched, or a step accepted the difference), which is what makes a save
    /// without an id table safe to read with the current ids.
    pub(crate) fn build(
        container: &Container,
        registry: &TableRegistry,
        provided: &BTreeMap<String, Vec<String>>,
        content_accepted: bool,
        content_verified: bool,
    ) -> Result<ContentRemap, SaveError> {
        let reader = container.reader();
        let limits = container.limits();
        // A save read for inspection is taken as written: its indices are not
        // held against any content.
        if registry.is_for_inspection() {
            return Ok(ContentRemap {
                declared: registry.declared_content_kinds(),
                kinds: BTreeMap::new(),
            });
        }
        let declared = registry.content_kinds();
        if let Some(kind) = provided
            .keys()
            .find(|kind| !declared.contains(kind.as_str()))
        {
            return Err(failed(format!(
                "a step gives ids for content kind `{kind}`, which the game does not declare"
            )));
        }
        // The same refusal an id table of an undeclared kind would get on the
        // strict restore, which a migrating load writes these sections out of.
        if let Some(unknown) =
            container.header().sections.iter().find(|entry| {
                option_kind_of(&entry.name).is_some_and(|kind| !declared.contains(kind))
            })
        {
            return Err(SaveError::UnknownSection(unknown.name.clone()));
        }
        let mut kinds = BTreeMap::new();
        for kind in declared {
            let current = registry.kind_ids(kind)?;
            let section = names::content_ids(kind);
            let saved = match (container.has_section(&section), provided.get(kind)) {
                (true, Some(_)) => {
                    return Err(failed(format!(
                        "the save already has the ids of content kind `{kind}`; a step may only give missing ones"
                    )));
                }
                (true, None) => read_content_ids(&reader, &section, limits)?,
                (false, Some(ids)) => ids.clone(),
                (false, None) if content_accepted => {
                    return Err(failed(format!(
                        "the save has no id table for content kind `{kind}` and its content fingerprint was accepted as different: give the old ids with ProvideContentIds"
                    )));
                }
                (false, None)
                    if content_verified && !container.has_section(&option_section(kind)) =>
                {
                    continue;
                }
                (false, None) if content_verified => {
                    return Err(SaveError::malformed(
                        option_section(kind),
                        "the save has option ids and no ids for this content kind",
                    ));
                }
                (false, None) => {
                    return Err(failed(format!(
                        "the save has no id table for content kind `{kind}` and no content fingerprint was expected (Expect::content_fingerprint), so nothing says its indices still mean what they did: expect the fingerprint, or give the old ids with ProvideContentIds"
                    )));
                }
            };
            let mapping = saved
                .iter()
                .map(|id| current_index(current, id))
                .collect::<Vec<_>>();
            let identity = saved == current.ids;
            let options = option_remap(container, registry, kind, &mapping)?;
            // The rule of a missing id table: only the fingerprint the caller
            // expected, matched, says the options are where they were.
            let needs_options = content_accepted || !content_verified || !identity;
            kinds.insert(
                kind.to_owned(),
                KindRemap {
                    saved,
                    mapping,
                    identity,
                    options,
                    needs_options,
                },
            );
        }
        Ok(ContentRemap {
            declared: registry
                .content_kinds()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            kinds,
        })
    }

    /// The ids of `kind` as the save held them (index -> id); `None` for a kind
    /// the save gave no ids for.
    pub(crate) fn saved_ids(&self, kind: &str) -> Option<&[String]> {
        self.kinds.get(kind).map(|remap| remap.saved.as_slice())
    }

    /// The current index of the id the save held at `saved_index` of `kind`;
    /// `None` when the content no longer has it (or the save has no ids for the kind).
    pub(crate) fn current_index(&self, kind: &str, saved_index: usize) -> Option<u32> {
        self.kinds
            .get(kind)?
            .mapping
            .get(saved_index)
            .copied()
            .flatten()
    }

    /// The id the save held at `saved_index` of `kind` when the current content
    /// no longer has it; `None` otherwise (an index past the saved ids too).
    pub(crate) fn lost_id(&self, kind: &str, saved_index: u32) -> Option<&str> {
        let remap = self.kinds.get(kind)?;
        let at = usize::try_from(saved_index).ok()?;
        match remap.mapping.get(at)? {
            Some(_) => None,
            None => remap.saved.get(at).map(String::as_str),
        }
    }

    /// Whether no cell has to change.
    pub(crate) fn is_identity(&self) -> bool {
        self.kinds.values().all(|kind| {
            kind.identity && kind.options.as_ref().is_none_or(|options| options.identity)
        })
    }

    /// Whether the save has options the load can neither follow by id nor take
    /// as they are, so every reference to one has to be found and refused, also
    /// when nothing else makes the load look.
    pub(crate) fn lacks_option_tables(&self, registry: &TableRegistry) -> bool {
        registry.option_content_kinds().iter().any(|kind| {
            self.kinds
                .get(kind)
                .is_some_and(|kind| kind.needs_options && kind.options.is_none())
        })
    }

    /// The position the option at `option` of the definition the save held at
    /// `saved_def` of `kind` has now. An index of a definition that is gone, or
    /// past the saved ids, is left to the refusal of the definition itself.
    pub(crate) fn map_option(
        &self,
        kind: &str,
        saved_def: u32,
        option: u32,
    ) -> Result<u32, OptionRefusal> {
        // A kind the save has no ids for is read as using the current ones,
        // which only a matching fingerprint allows.
        let Some(remap) = self.kinds.get(kind) else {
            return Ok(option);
        };
        let Some(options) = remap.options.as_ref() else {
            if remap.needs_options {
                return Err(OptionRefusal::NoTable {
                    kind: kind.to_owned(),
                });
            }
            return Ok(option);
        };
        let Some(def) = usize::try_from(saved_def).ok() else {
            return Ok(option);
        };
        let (Some(Some(mapping)), Some(saved)) = (options.mapping.get(def), options.saved.get(def))
        else {
            return Ok(option);
        };
        let at = usize::try_from(option).unwrap_or(usize::MAX);
        match (mapping.get(at), saved.get(at)) {
            (Some(Some(new)), _) => Ok(*new),
            (Some(None), Some(id)) => Err(OptionRefusal::Lost {
                kind: kind.to_owned(),
                id: format!(
                    "{}/{id}",
                    remap.saved.get(def).map(String::as_str).unwrap_or_default()
                ),
            }),
            _ => Err(OptionRefusal::OutOfRange {
                kind: kind.to_owned(),
                index: option,
                len: saved.len(),
            }),
        }
    }

    /// Rewrites the option columns of the engine tables from the options the
    /// save lists to the ones the definitions have now. It reads the content
    /// indices as the save wrote them, so it must run before
    /// [`apply`](Self::apply).
    pub(crate) fn apply_options(
        &self,
        doc: &mut SaveDoc,
        registry: &TableRegistry,
        manifest: &mut Vec<ManifestEntry>,
    ) -> Result<(), SaveError> {
        for column in &OPTION_COLUMNS {
            let Some(kind) = registry.content_ref_kind(column.table, column.content_column) else {
                continue;
            };
            let Some(table) = doc.tables.get_mut(column.table) else {
                continue;
            };
            let mut changes: Vec<(usize, u64)> = Vec::new();
            let mut forgotten: BTreeSet<String> = BTreeSet::new();
            let mut forgotten_cells = 0u64;
            for cell in option_cells(column, |name| doc_cells(table, name))? {
                let new = match self.map_option_cell(column, kind, &cell) {
                    Ok(new) => new,
                    // A record of the past: nothing will be applied from it.
                    Err(OptionRefusal::Lost { id, .. }) if column.table == HISTORY_TABLE => {
                        forgotten.insert(id);
                        forgotten_cells += 1;
                        u64::from(EVENT_NONE_OPTION)
                    }
                    Err(OptionRefusal::Lost { kind, id }) => {
                        return Err(SaveError::MissingContentId {
                            kind: format!("{kind} option"),
                            id,
                        });
                    }
                    Err(OptionRefusal::OutOfRange { kind, index, len }) => {
                        return Err(out_of_range(column, cell.row, u64::from(index), &kind, len));
                    }
                    Err(refusal) => {
                        return Err(failed(format!(
                            "`{}.{}` row {}: {refusal}",
                            column.table, column.column, cell.row
                        )));
                    }
                };
                if new != cell.value {
                    changes.push((cell.row, new));
                }
            }
            if changes.is_empty() {
                continue;
            }
            let Some(target) = table.column_mut(column.column) else {
                continue;
            };
            let cells = target.cells_mut();
            for (row, value) in changes {
                let bytes = value.to_le_bytes();
                let width = match column.encoding {
                    OptionEncoding::Index => 4,
                    OptionEncoding::Mask => 8,
                };
                if let (Some(cell), Some(new)) = (
                    cells.get_mut(row * width..(row + 1) * width),
                    bytes.get(..width),
                ) {
                    cell.copy_from_slice(new);
                }
            }
            manifest.push(ManifestEntry::ColumnMapped {
                table: column.table.to_owned(),
                column: column.column.to_owned(),
            });
            if forgotten_cells > 0 {
                manifest.push(ManifestEntry::OptionsForgotten {
                    table: column.table.to_owned(),
                    column: column.column.to_owned(),
                    kind: kind.to_owned(),
                    options: forgotten.into_iter().collect(),
                    cells: forgotten_cells,
                });
            }
        }
        Ok(())
    }

    fn map_option_cell(
        &self,
        column: &OptionColumn,
        kind: &str,
        cell: &OptionCell,
    ) -> Result<u64, OptionRefusal> {
        match column.encoding {
            OptionEncoding::Index => {
                // Read from a 4-byte cell.
                let option = u32::try_from(cell.value).unwrap_or(u32::MAX);
                self.map_option(kind, cell.def, option).map(u64::from)
            }
            OptionEncoding::Mask => {
                let mut mask = 0u64;
                for bit in (0..64u32).filter(|bit| cell.value >> bit & 1 == 1) {
                    let new = self.map_option(kind, cell.def, bit)?;
                    // A list has at most 64 options, read and given alike.
                    mask |= 1u64.checked_shl(new).unwrap_or(0);
                }
                Ok(mask)
            }
        }
    }

    /// The current index of the content `kind` index `old` the save held. A
    /// declared kind the save has no ids for, or whose ids did not change,
    /// keeps it; a kind the game never declared is an error, never a guess.
    pub(crate) fn map_index(&self, kind: &str, old: u32) -> Result<u32, String> {
        if !self.declared.iter().any(|declared| declared == kind) {
            return Err(format!(
                "content kind `{kind}` is not declared (declare_content_ref or declare_content_kind), its indices cannot be mapped"
            ));
        }
        // A kind with unchanged ids is still held to its id table: an index past
        // it names nothing and must not pass through.
        let Some(remap) = self.kinds.get(kind) else {
            return Ok(old);
        };
        if old == NO_CONTENT {
            return Ok(old);
        }
        match usize::try_from(old)
            .ok()
            .and_then(|old| remap.mapping.get(old))
        {
            Some(Some(new)) => Ok(*new),
            Some(None) => Err(format!(
                "content id `{}` of kind `{kind}` is not in the current content",
                remap.saved[old as usize]
            )),
            None => Err(format!(
                "content index {old} is past the {} ids of kind `{kind}` in the save",
                remap.saved.len()
            )),
        }
    }

    /// Checks that the content index `old`, read from `row` of `table.column`
    /// (a live cell the caller rewrites itself), has an id in the save and in the
    /// current content, with the errors [`remap_column`] gives for the same cell:
    /// the id is gone ([`SaveError::MissingContentId`]) or the index is past the
    /// saved ids ([`SaveError::ContentRefOutOfRange`]). A kind with no id change
    /// and `u32::MAX` pass.
    pub(crate) fn check_index(
        &self,
        table: &str,
        column: &str,
        row: usize,
        kind: &str,
        old: u32,
    ) -> Result<(), SaveError> {
        let Some(remap) = self.kinds.get(kind).filter(|kind| !kind.identity) else {
            return Ok(());
        };
        if old == NO_CONTENT {
            return Ok(());
        }
        match usize::try_from(old)
            .ok()
            .and_then(|old| remap.mapping.get(old))
        {
            Some(Some(_)) => Ok(()),
            Some(None) => Err(SaveError::MissingContentId {
                kind: kind.to_owned(),
                id: remap.saved[old as usize].clone(),
            }),
            None => Err(SaveError::ContentRefOutOfRange {
                table: table.to_owned(),
                column: column.to_owned(),
                row: row as u64,
                index: old,
                kind: kind.to_owned(),
                len: remap.saved.len() as u64,
            }),
        }
    }

    /// Rewrites the declared columns of `doc` and puts the current id tables in it.
    pub(crate) fn apply(
        &self,
        doc: &mut SaveDoc,
        registry: &TableRegistry,
        manifest: &mut Vec<ManifestEntry>,
    ) -> Result<(), SaveError> {
        for declared in registry.content_refs() {
            let Some(remap) = self.kinds.get(&declared.kind).filter(|kind| !kind.identity) else {
                continue;
            };
            let Some(table) = doc.tables.get_mut(&declared.table) else {
                continue;
            };
            if table.column(&declared.column).is_none() {
                continue;
            }
            remap_column(table, &declared.column, &declared.kind, remap)?;
            manifest.push(ManifestEntry::ContentRemapped {
                table: declared.table.clone(),
                column: declared.column.clone(),
                kind: declared.kind.clone(),
            });
        }
        // The tables of a save read for inspection stay the ones it came with.
        if !registry.is_for_inspection() {
            for kind in registry.content_kinds() {
                doc.content_ids
                    .insert(kind.to_owned(), registry.kind_ids(kind)?.ids.clone());
            }
        }
        Ok(())
    }
}

/// The option tables of `kind`, when both the save and the game have them;
/// `mapping` is the current content index of every saved one.
fn option_remap(
    container: &Container,
    registry: &TableRegistry,
    kind: &str,
    mapping: &[Option<u32>],
) -> Result<Option<OptionRemap>, SaveError> {
    let section = option_section(kind);
    if !container.has_section(&section) {
        return Ok(None);
    }
    // Read even when the game gives no option ids: a damaged table is refused.
    let saved = read_option_ids(
        &container.reader(),
        &section,
        mapping.len(),
        container.limits(),
    )?;
    let Some(current) = current_options(registry, kind)? else {
        return Ok(None);
    };
    let mut identity = true;
    let mapped = (0..saved.len())
        .zip(mapping)
        .map(|(at, def)| {
            let options = saved.get(at)?;
            let now = current.get(usize::try_from((*def)?).ok()?)?;
            identity &= now.iter().map(String::as_str).eq(options.ids());
            Some(
                options
                    .ids()
                    .map(|option| {
                        let at = now.iter().position(|other| other == option)?;
                        u32::try_from(at).ok()
                    })
                    .collect(),
            )
        })
        .collect();
    Ok(Some(OptionRemap {
        saved,
        mapping: mapped,
        identity,
    }))
}

/// The index `id` has in the current content, directly or through an alias.
fn current_index(current: &KindIds, id: &str) -> Option<u32> {
    current
        .index
        .get(id)
        .or_else(|| {
            current
                .aliases
                .get(id)
                .and_then(|new| current.index.get(new))
        })
        .copied()
}

fn remap_column(
    table: &mut DocTable,
    column: &str,
    kind: &str,
    remap: &KindRemap,
) -> Result<(), SaveError> {
    let live = table.live_flags()?;
    let table_name = table.name().to_owned();
    let target = table
        .column_mut(column)
        .ok_or_else(|| SaveError::MissingSection(names::table_column(&table_name, column)))?;
    for (row, cell) in target
        .cells_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .enumerate()
    {
        // A free slot holds the type's default, whatever the ids mean: it is
        // not a reference and is left as it is.
        if !live.get(row).copied().unwrap_or(false) {
            continue;
        }
        let old = u32::from_le_bytes(*cell);
        if old == NO_CONTENT {
            continue;
        }
        let new = match usize::try_from(old)
            .ok()
            .and_then(|old| remap.mapping.get(old))
        {
            Some(Some(new)) => *new,
            Some(None) => {
                return Err(SaveError::MissingContentId {
                    kind: kind.to_owned(),
                    id: remap.saved[old as usize].clone(),
                });
            }
            None => {
                return Err(SaveError::ContentRefOutOfRange {
                    table: table_name,
                    column: column.to_owned(),
                    row: row as u64,
                    index: old,
                    kind: kind.to_owned(),
                    len: remap.saved.len() as u64,
                });
            }
        };
        *cell = new.to_le_bytes();
    }
    Ok(())
}

/// Checks that every live cell of a declared content reference column points
/// inside the current id table of its kind. `cells` and `links` are the
/// column's and the allocator's canonical bytes.
pub(crate) fn check_content_cells(
    table: &str,
    column: &str,
    kind: &str,
    len: u64,
    cells: &[u8],
    links: &[u8],
) -> Result<(), SaveError> {
    let (cells, links) = (cells.as_chunks::<4>().0, links.as_chunks::<4>().0);
    for (row, (cell, link)) in cells.iter().zip(links).enumerate() {
        let index = u32::from_le_bytes(*cell);
        let alive = u32::from_le_bytes(*link) == ALIVE_LINK;
        if alive && index != NO_CONTENT && u64::from(index) >= len {
            return Err(SaveError::ContentRefOutOfRange {
                table: table.to_owned(),
                column: column.to_owned(),
                row: row as u64,
                index,
                kind: kind.to_owned(),
                len,
            });
        }
    }
    Ok(())
}
