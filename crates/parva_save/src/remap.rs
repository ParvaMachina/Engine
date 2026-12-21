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

use std::collections::BTreeMap;

use crate::container::Container;
use crate::doc::{ALIVE_LINK, DocTable, SaveDoc, read_content_ids};
use crate::error::SaveError;
use crate::migrate::ManifestEntry;
use crate::registry::{KindIds, TableRegistry};
use crate::section::names;

/// "No reference" in a content reference cell.
pub(crate) const NO_CONTENT: u32 = u32::MAX;

/// How the indices of one content kind change between a save and now.
struct KindRemap {
    /// Id of each index in the save.
    saved: Vec<String>,
    /// Current index of each saved index, `None` when its id is gone.
    mapping: Vec<Option<u32>>,
    /// Whether the save's ids are exactly the current ones.
    identity: bool,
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
        let declared = registry.content_kinds();
        if let Some(kind) = provided
            .keys()
            .find(|kind| !declared.contains(kind.as_str()))
        {
            return Err(failed(format!(
                "a step gives ids for content kind `{kind}`, which the game does not declare"
            )));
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
                (false, None) if content_verified => continue,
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
            kinds.insert(
                kind.to_owned(),
                KindRemap {
                    saved,
                    mapping,
                    identity,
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

    /// Whether no cell has to change.
    pub(crate) fn is_identity(&self) -> bool {
        self.kinds.values().all(|kind| kind.identity)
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
        let Some(remap) = self.kinds.get(kind).filter(|kind| !kind.identity) else {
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
        for kind in registry.content_kinds() {
            doc.content_ids
                .insert(kind.to_owned(), registry.kind_ids(kind)?.ids.clone());
        }
        Ok(())
    }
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
