//! String ids to dense indices, and the checks that need the whole set.
//!
//! Every definition has a permanent string id (ADR-017). After merging, the
//! definitions of each kind get dense `u32` indices in the order they were first
//! added; simulation code and saves use the indices, content uses the ids.
//! `aliases` keep old ids working after a rename.
//!
//! Ids may carry a namespace (`ns:id`, see [`namespace`]); a
//! bare reference written in a definition of a namespace is looked up there
//! first and then among the bare ids.
//!
//! This module also resolves reference fields (a reference to nothing is
//! `content.unresolved_ref`, with a "did you mean" when an id is close) and looks
//! for cycles along references marked acyclic (`content.ref_cycle`).

use std::collections::BTreeMap;

use serde_json::Value;

use crate::diag::{Code, Diagnostic, Diagnostics, Location, Severity, SourceMap};
use crate::jsonc::Node;
use crate::namespace;
use crate::schema::KindRegistry;
use crate::walk::RefUse;

/// A definition on its way to becoming part of the [`ContentDb`](crate::ContentDb).
#[derive(Clone, Debug)]
pub(crate) struct PostDef {
    pub(crate) kind: usize,
    pub(crate) id: String,
    pub(crate) id_location: Option<Location>,
    pub(crate) aliases: Vec<(String, Option<Location>)>,
    pub(crate) data: Value,
    /// The parsed tree, for builds that parsed it; positions diagnostics.
    pub(crate) node: Option<Node>,
    /// Whether the definition passed schema validation.
    pub(crate) valid: bool,
}

impl PostDef {
    /// `file:line:column` of the value at `pointer`, falling back to the
    /// definition's id when the tree is not available (cache hits).
    pub(crate) fn locate(&self, sources: &SourceMap, pointer: &str) -> Option<Location> {
        match &self.node {
            Some(node) => sources.location(node.nearest(pointer).span),
            None => self.id_location.clone(),
        }
    }

    pub(crate) fn label(&self, kinds: &KindRegistry) -> String {
        format!(
            "{}/{}",
            kinds.kind(self.kind).map_or("?", |kind| kind.name.as_str()),
            self.id
        )
    }
}

/// Where a reference points.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DefRef {
    /// Registration index of the target's kind.
    pub kind: usize,
    /// Dense index of the target within its kind.
    pub index: u32,
}

/// Ids and aliases of one kind.
#[derive(Clone, Debug, Default)]
pub(crate) struct KindIds {
    pub(crate) ids: Vec<String>,
    pub(crate) lookup: BTreeMap<String, u32>,
}

/// Assigns dense indices (the position among the definitions of the same kind)
/// and builds the id and alias lookups. Returns the per-definition index.
pub(crate) fn build_ids(
    defs: &[PostDef],
    kinds: &KindRegistry,
    diagnostics: &mut Diagnostics,
) -> (Vec<KindIds>, Vec<u32>) {
    let mut tables: Vec<KindIds> = vec![KindIds::default(); kinds.len()];
    let mut indices = Vec::with_capacity(defs.len());
    for def in defs {
        let table = &mut tables[def.kind];
        let index = u32::try_from(table.ids.len()).unwrap_or(u32::MAX);
        table.ids.push(def.id.clone());
        table.lookup.insert(def.id.clone(), index);
        indices.push(index);
    }
    // Position in `defs` of each definition, by kind and dense index, so a
    // conflict finds the other side without scanning.
    let mut by_index: Vec<Vec<usize>> = vec![Vec::new(); kinds.len()];
    for (position, def) in defs.iter().enumerate() {
        by_index[def.kind].push(position);
    }
    // Aliases second, so an alias can never shadow an id regardless of order.
    let mut owners: BTreeMap<(usize, String), usize> = BTreeMap::new();
    for (position, def) in defs.iter().enumerate() {
        for (alias, location) in &def.aliases {
            let key = (def.kind, alias.clone());
            let table = &mut tables[def.kind];
            if let Some(&existing) = table.lookup.get(alias) {
                let is_id = table
                    .ids
                    .get(existing as usize)
                    .is_some_and(|id| id == alias);
                let other = if is_id {
                    by_index[def.kind].get(existing as usize).copied()
                } else {
                    owners.get(&key).copied()
                };
                diagnostics.push_lazy(Severity::Error, || {
                    let what = if is_id {
                        "the id of another definition"
                    } else {
                        "an alias of another definition"
                    };
                    Diagnostic::error(
                        Code::ALIAS_CONFLICT,
                        format!(
                            "alias `{}` of `{}` is already {what}",
                            clip(alias),
                            def.label(kinds)
                        ),
                    )
                    .at(location.clone())
                    .with_help(
                        "pick a different alias, or remove it once nothing refers to the old id",
                    )
                    .with_related(
                        format!("`{}` is defined here", clip(alias)),
                        other.and_then(|other| defs[other].id_location.clone()),
                    )
                });
                continue;
            }
            table.lookup.insert(alias.clone(), indices[position]);
            owners.insert(key, position);
        }
    }
    (tables, indices)
}

/// Resolves one reference.
pub(crate) fn resolve_ref(
    reference: &RefUse,
    def: &PostDef,
    kinds: &KindRegistry,
    ids: &[KindIds],
    sources: &SourceMap,
    diagnostics: &mut Diagnostics,
) -> Option<DefRef> {
    let target = kinds.index_of(&reference.kind)?;
    let table = &ids[target];
    let found = match namespace::namespace_of(&def.id) {
        Some(own) if !reference.id.contains(':') => table
            .lookup
            .get(&namespace::qualify(own, &reference.id))
            .or_else(|| table.lookup.get(&reference.id)),
        _ => table.lookup.get(&reference.id),
    };
    if let Some(&index) = found {
        return Some(DefRef {
            kind: target,
            index,
        });
    }
    // A flood of dangling references costs a counter each once the diagnostic
    // list is full: no location lookup, no suggestion, no message.
    if !diagnostics.would_keep(Severity::Error) {
        diagnostics.count_dropped(Severity::Error);
        return None;
    }
    let help = diagnostics
        .suggest(&reference.id, table.lookup.keys().map(String::as_str))
        .map(|near| format!("did you mean `{near}`?"))
        .unwrap_or_else(|| {
            format!(
                "define it with an `add` operation of kind `{}`, in this or an earlier layer",
                reference.kind
            )
        });
    diagnostics.push(
        Diagnostic::error(
            Code::UNRESOLVED_REF,
            format!(
                "{}: no {} with id `{}`",
                def.label(kinds),
                reference.kind,
                clip(&reference.id)
            ),
        )
        .at(def.locate(sources, &reference.pointer))
        .with_help(help),
    );
    None
}

/// At most 64 characters of `text`, for messages.
pub(crate) fn clip(text: &str) -> String {
    if text.chars().count() > 64 {
        format!("{}...", text.chars().take(64).collect::<String>())
    } else {
        text.to_string()
    }
}

/// One acyclic reference edge.
#[derive(Clone, Debug)]
pub(crate) struct Edge {
    pub(crate) from: usize,
    pub(crate) to: usize,
    pub(crate) pointer: String,
}

/// Reports every cycle along `edges` (indices are positions in `defs`).
pub(crate) fn find_cycles(
    defs: &[PostDef],
    edges: &[Edge],
    kinds: &KindRegistry,
    sources: &SourceMap,
    diagnostics: &mut Diagnostics,
) {
    let mut outgoing: Vec<Vec<&Edge>> = vec![Vec::new(); defs.len()];
    for edge in edges {
        outgoing[edge.from].push(edge);
    }
    for list in &mut outgoing {
        list.sort_by(|a, b| (a.pointer.as_str(), a.to).cmp(&(b.pointer.as_str(), b.to)));
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Fresh,
        OnPath,
        Done,
    }
    let mut marks = vec![Mark::Fresh; defs.len()];
    for start in 0..defs.len() {
        if marks[start] != Mark::Fresh {
            continue;
        }
        // Iterative depth-first search: `path` holds (node, next edge to try)
        // and the edge that entered the node.
        let mut path: Vec<(usize, usize, Option<&Edge>)> = vec![(start, 0, None)];
        marks[start] = Mark::OnPath;
        while let Some(top) = path.last_mut() {
            let node = top.0;
            let Some(edge) = outgoing[node].get(top.1).copied() else {
                marks[node] = Mark::Done;
                path.pop();
                continue;
            };
            top.1 += 1;
            match marks[edge.to] {
                Mark::Fresh => {
                    marks[edge.to] = Mark::OnPath;
                    path.push((edge.to, 0, Some(edge)));
                }
                Mark::OnPath => {
                    // Built only if the diagnostic is kept: a graph with a back
                    // edge per node would otherwise copy a long cycle per edge.
                    diagnostics.push_lazy(Severity::Error, || {
                        let begin = path.iter().position(|(n, _, _)| *n == edge.to).unwrap_or(0);
                        let mut members: Vec<&Edge> = path[begin + 1..]
                            .iter()
                            .filter_map(|(_, _, entered)| *entered)
                            .collect();
                        members.push(edge);
                        cycle_diagnostic(defs, edge.to, &members, kinds, sources)
                    });
                }
                Mark::Done => {}
            }
        }
    }
}

/// Cycles longer than this are summarised in the message.
const SHOWN_IN_MESSAGE: usize = 8;

fn cycle_diagnostic(
    defs: &[PostDef],
    start: usize,
    members: &[&Edge],
    kinds: &KindRegistry,
    sources: &SourceMap,
) -> Diagnostic {
    let mut names = vec![defs[start].label(kinds)];
    names.extend(members.iter().map(|edge| defs[edge.to].label(kinds)));
    let text = if names.len() > SHOWN_IN_MESSAGE {
        format!(
            "{} -> ... -> {} ({} references)",
            names[..SHOWN_IN_MESSAGE / 2].join(" -> "),
            names[names.len() - SHOWN_IN_MESSAGE / 2..].join(" -> "),
            members.len()
        )
    } else {
        names.join(" -> ")
    };
    let closing = members.last().copied();
    let mut diagnostic = Diagnostic::error(Code::REF_CYCLE, format!("reference cycle: {text}"))
        .at(closing.and_then(|edge| defs[edge.from].locate(sources, &edge.pointer)))
        .with_help("remove one of these references");
    for edge in members.iter().rev().skip(1).take(SHOWN_IN_MESSAGE) {
        diagnostic = diagnostic.with_related(
            format!(
                "{} refers to {}",
                defs[edge.from].label(kinds),
                defs[edge.to].label(kinds)
            ),
            defs[edge.from].locate(sources, &edge.pointer),
        );
    }
    diagnostic
}
