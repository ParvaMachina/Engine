//! Scope tables: which table a content item was scoped to when a save was made.
//!
//! An event definition is scoped to a table (a country event, a province event),
//! and the references that belong to it (the `scope` of its history rows and of
//! a pending choice, a row field of its queued payloads) are rows of *that*
//! table. The game declares the table of every content index
//! (`parva_sim::RowColumn::scope_tables`, an indexed `RowTable` of a payload
//! layout), but the declaration is not state, so a save does not hold it: on its
//! own, a content update that moves a definition to another scope table would
//! have a load read the old rows against the new table, silently.
//!
//! So a save writes, for every content kind whose items pick a table, a
//! `scope_tables/<kind>` section: for each declaration (named by a stable label)
//! the table of every index, in the order of the kind's `content_ids/<kind>`.
//! A load compares them id by id with what the game declares now, **before** it
//! reads anything else, and refuses the file on the first difference
//! ([`SaveError::ScopeTableChanged`]) unless a migration step accepted that id
//! ([`MigrationOp::AcceptScopeChange`](crate::MigrationOp), after rewriting or
//! dropping what pointed into the old table).
//!
//! A save without the section (written before it existed, or by a game that
//! declared nothing then) is taken as scoped the way the game declares now: there
//! is nothing to compare it with. A declaration a save has no entry for, and an
//! entry the game no longer declares, are not compared either.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::codec::Codec;
use crate::container::{Container, Count, Lists, SectionReader};
use crate::error::SaveError;
use crate::limits::Limits;
use crate::migrate::{MigrationOp, MigrationStep};
use crate::registry::TableRegistry;
use crate::remap::ContentRemap;
use crate::section::{Section, names};
use crate::state::{check_payload_len, encode_payload};

/// One declaration's tables, by content index, as a save holds them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ScopeColumn {
    /// Which declaration (a row column or an event payload field).
    pub(crate) label: String,
    /// The table of every content index.
    pub(crate) tables: Vec<String>,
}

/// The `scope_tables/<kind>` sections a save of `registry` carries, in kind order.
pub(crate) fn scope_sections(
    registry: &TableRegistry,
    codec: Codec,
    limits: &Limits,
) -> Result<Vec<Section>, SaveError> {
    let mut by_kind: BTreeMap<String, Vec<ScopeColumn>> = BTreeMap::new();
    for declaration in registry.scope_declarations() {
        by_kind
            .entry(declaration.kind)
            .or_default()
            .push(ScopeColumn {
                label: declaration.label,
                tables: declaration.tables.iter().map(|t| (*t).to_owned()).collect(),
            });
    }
    let mut sections = Vec::new();
    let mut listed = 0;
    for (kind, columns) in by_kind {
        let name = names::scope_tables(&kind);
        if columns.len() as u64 > u64::from(limits.max_sections) {
            return Err(SaveError::limit(
                format!("scope declarations of content kind `{kind}`"),
                u64::from(limits.max_sections),
                columns.len() as u64,
            ));
        }
        count_scope_tables(&mut listed, &columns, limits)?;
        let bytes = encode_payload(&name, &columns)?;
        check_payload_len(&name, &bytes, limits.max_section_len)?;
        sections.push(Section::new(name, codec, bytes));
    }
    Ok(sections)
}

/// The tables of all `scope_tables` sections of a save together have the ceiling
/// of one: a file may carry any number of them, and a dump keeps them all.
/// `total` is the count so far, `columns` the next section's.
pub(crate) fn count_scope_tables(
    total: &mut u64,
    columns: &[ScopeColumn],
    limits: &Limits,
) -> Result<(), SaveError> {
    *total = columns.iter().fold(*total, |total, column| {
        total.saturating_add(column.tables.len() as u64)
    });
    if *total > limits.max_total_names() {
        return Err(SaveError::limit(
            "scope tables of all content kinds",
            limits.max_total_names(),
            *total,
        ));
    }
    Ok(())
}

/// Reads a `scope_tables/<kind>` section through the bounded reader.
pub(crate) fn read_scope_columns(
    reader: &SectionReader<'_>,
    section: &str,
    limits: &Limits,
) -> Result<Vec<ScopeColumn>, SaveError> {
    let columns: Vec<ScopeColumn> = reader.decode_lists(
        section,
        limits.max_section_len,
        Count {
            max: u64::from(limits.max_sections),
            dump_values_each: 2,
        },
        Lists {
            strings_before: 1,
            max_total: limits.max_total_names(),
        },
    )?;
    let mut seen = BTreeSet::new();
    if columns
        .iter()
        .any(|column| !seen.insert(column.label.as_str()))
    {
        return Err(SaveError::malformed(
            section,
            "a declaration is listed twice",
        ));
    }
    Ok(columns)
}

/// The `(kind, id)` pairs the steps of `plan` accept a scope change for
/// (`MigrationOp::AcceptScopeChange`), each checked against the game and the save.
pub(crate) fn accepted_scope_changes(
    plan: &[&MigrationStep],
    registry: &TableRegistry,
    remap: &ContentRemap,
) -> Result<BTreeSet<(String, String)>, SaveError> {
    let mut accepted = BTreeSet::new();
    let kinds = registry.content_kinds();
    for step in plan {
        for op in &step.ops {
            let MigrationOp::AcceptScopeChange { kind, ids } = op else {
                continue;
            };
            let failed = |reason: String| SaveError::MigrationFailed {
                step: format!("{} -> {}", step.from, step.to),
                reason,
            };
            if !kinds.contains(kind.as_str()) {
                return Err(failed(format!(
                    "AcceptScopeChange names content kind `{kind}`, which the game does not declare"
                )));
            }
            let saved = remap.saved_ids(kind).ok_or_else(|| {
                failed(format!(
                    "AcceptScopeChange names content kind `{kind}`, but the save has no ids for it"
                ))
            })?;
            for id in ids {
                if !saved.contains(id) {
                    return Err(failed(format!(
                        "AcceptScopeChange names `{id}`, which is not an id of kind `{kind}` in the save"
                    )));
                }
                accepted.insert((kind.clone(), id.clone()));
            }
        }
    }
    Ok(accepted)
}

/// Refuses a save whose content items are scoped to other tables than the game
/// declares now, except the ids a step accepted. See the [module docs](self).
pub(crate) fn check_scope_tables(
    container: &Container,
    registry: &TableRegistry,
    remap: &ContentRemap,
    accepted: &BTreeSet<(String, String)>,
) -> Result<(), SaveError> {
    let reader = container.reader();
    let limits = container.limits();
    // A section of a kind the game does not declare is unknown, on the way that
    // migrates as on the one that does not (the document reader has no registry
    // to tell, so the loader says it here, before either runs).
    let kinds = registry.content_kinds();
    if let Some(unknown) =
        container.header().sections.iter().find(|entry| {
            names::scope_kind_of(&entry.name).is_some_and(|kind| !kinds.contains(kind))
        })
    {
        return Err(SaveError::UnknownSection(unknown.name.clone()));
    }
    let mut declared: BTreeMap<String, Vec<_>> = BTreeMap::new();
    for declaration in registry.scope_declarations() {
        declared
            .entry(declaration.kind.clone())
            .or_default()
            .push(declaration);
    }
    for (kind, declarations) in declared {
        let section = names::scope_tables(&kind);
        if !container.has_section(&section) {
            continue;
        }
        let saved = read_scope_columns(&reader, &section, limits)?;
        let ids = remap.saved_ids(&kind).ok_or_else(|| {
            SaveError::malformed(&section, "the save has no id table for this content kind")
        })?;
        for declaration in declarations {
            let Some(column) = saved
                .iter()
                .find(|column| column.label == declaration.label)
            else {
                continue;
            };
            for (index, id) in ids.iter().enumerate() {
                let Some(old) = column.tables.get(index) else {
                    break;
                };
                // An id the content lost has no table to compare; the tables that
                // still use it are refused for it (`MissingContentId`).
                let Some(new_index) = remap.current_index(&kind, index) else {
                    continue;
                };
                let Some(new) = usize::try_from(new_index)
                    .ok()
                    .and_then(|at| declaration.tables.get(at))
                else {
                    continue;
                };
                if old != new && !accepted.contains(&(kind.clone(), id.clone())) {
                    return Err(SaveError::ScopeTableChanged {
                        kind,
                        id: id.clone(),
                        label: declaration.label,
                        saved: old.clone(),
                        current: (*new).to_owned(),
                    });
                }
            }
        }
    }
    Ok(())
}
