//! The mod conflict report.
//!
//! Layers may change the same definition legitimately; the later layer wins.
//! The loader records every place where that discards another layer's change
//! ([`Conflict`], also a `content.conflict` warning). A [`ConflictReport`]
//! arranges those records for a person or a tool deciding load order or asking a
//! mod author to change something:
//!
//! - per definition: which layers fought over it, and where;
//! - per pair of layers: how many times one overrode the other;
//! - per reason, with the same wording the warnings use.
//!
//! The report is as complete as the records are: the loader keeps at most
//! (4096) of them, and [`ConflictReport::is_truncated`] says when
//! that ceiling was reached.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde_json::{Value, json};

use crate::layer::{Conflict, ConflictReason, MAX_CONFLICTS};

/// The conflicts of one definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefinitionConflicts {
    /// Kind of the definition.
    pub kind: String,
    /// Its (qualified) id.
    pub id: String,
    /// Every layer that took part, sorted.
    pub layers: Vec<String>,
    /// The conflicts, in the order the layers were applied.
    pub conflicts: Vec<Conflict>,
}

/// How often one layer overrode another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerPairConflicts {
    /// The layer whose change won.
    pub winner: String,
    /// The layer whose change was discarded.
    pub loser: String,
    /// Number of conflicts between the two.
    pub count: usize,
}

/// The layer conflicts of a build, arranged for reading.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConflictReport {
    conflicts: Vec<Conflict>,
    truncated: bool,
}

impl ConflictReport {
    /// A report of `conflicts` (the loader's records, in application order).
    pub fn new(conflicts: &[Conflict]) -> ConflictReport {
        ConflictReport {
            conflicts: conflicts.to_vec(),
            truncated: conflicts.len() >= MAX_CONFLICTS,
        }
    }

    /// Whether no layer overrode another.
    pub fn is_empty(&self) -> bool {
        self.conflicts.is_empty()
    }

    /// Number of conflicts.
    pub fn len(&self) -> usize {
        self.conflicts.len()
    }

    /// Whether the loader's ceiling on recorded conflicts was reached, so the
    /// report may be missing some.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Every conflict, in the order the layers were applied.
    pub fn conflicts(&self) -> &[Conflict] {
        &self.conflicts
    }

    /// The conflicts a layer took part in, as winner or as loser.
    pub fn involving<'a>(&'a self, layer: &'a str) -> impl Iterator<Item = &'a Conflict> {
        self.conflicts
            .iter()
            .filter(move |conflict| conflict.winner_layer == layer || conflict.loser_layer == layer)
    }

    /// How many conflicts there are of each reason (reasons that never
    /// happened are absent).
    pub fn by_reason(&self) -> BTreeMap<&'static str, usize> {
        let mut counts = BTreeMap::new();
        for conflict in &self.conflicts {
            *counts.entry(conflict.reason.as_str()).or_insert(0) += 1;
        }
        counts
    }

    /// How many conflicts there are of `reason`.
    pub fn count_of(&self, reason: ConflictReason) -> usize {
        self.conflicts
            .iter()
            .filter(|conflict| conflict.reason == reason)
            .count()
    }

    /// The conflicts grouped by definition, sorted by kind and id.
    pub fn definitions(&self) -> Vec<DefinitionConflicts> {
        let mut groups: BTreeMap<(&str, &str), Vec<&Conflict>> = BTreeMap::new();
        for conflict in &self.conflicts {
            groups
                .entry((conflict.kind.as_str(), conflict.id.as_str()))
                .or_default()
                .push(conflict);
        }
        groups
            .into_iter()
            .map(|((kind, id), members)| {
                let layers: BTreeSet<&str> = members
                    .iter()
                    .flat_map(|conflict| {
                        [
                            conflict.winner_layer.as_str(),
                            conflict.loser_layer.as_str(),
                        ]
                    })
                    .collect();
                DefinitionConflicts {
                    kind: kind.to_string(),
                    id: id.to_string(),
                    layers: layers.into_iter().map(str::to_string).collect(),
                    conflicts: members.into_iter().cloned().collect(),
                }
            })
            .collect()
    }

    /// The conflicts counted per (winner, loser) pair of layers, most
    /// frequent first.
    pub fn layer_pairs(&self) -> Vec<LayerPairConflicts> {
        let mut counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        for conflict in &self.conflicts {
            *counts
                .entry((
                    conflict.winner_layer.as_str(),
                    conflict.loser_layer.as_str(),
                ))
                .or_insert(0) += 1;
        }
        let mut pairs: Vec<LayerPairConflicts> = counts
            .into_iter()
            .map(|((winner, loser), count)| LayerPairConflicts {
                winner: winner.to_string(),
                loser: loser.to_string(),
                count,
            })
            .collect();
        pairs.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.winner.cmp(&b.winner))
                .then_with(|| a.loser.cmp(&b.loser))
        });
        pairs
    }

    /// The report for tools: `count`, `truncated`, `by_reason`, `layer_pairs`
    /// and `definitions` (each with its conflicts and their `file`, `line` and
    /// `column`).
    pub fn to_json(&self) -> Value {
        json!({
            "count": self.conflicts.len(),
            "truncated": self.truncated,
            "by_reason": self.by_reason(),
            "layer_pairs": self.layer_pairs().iter().map(|pair| json!({
                "winner": pair.winner,
                "loser": pair.loser,
                "count": pair.count,
            })).collect::<Vec<_>>(),
            "definitions": self.definitions().iter().map(|definition| json!({
                "kind": definition.kind,
                "id": definition.id,
                "layers": definition.layers,
                "conflicts": definition.conflicts.iter()
                    .map(|conflict| serde_json::to_value(conflict).unwrap_or(Value::Null))
                    .collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })
    }
}

impl fmt::Display for ConflictReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.conflicts.is_empty() {
            return write!(f, "no layer conflicts");
        }
        write!(f, "{} layer conflict(s)", self.conflicts.len())?;
        if self.truncated {
            write!(f, " (list truncated)")?;
        }
        for definition in self.definitions() {
            write!(
                f,
                "\n{}/{} (layers: {})",
                definition.kind,
                definition.id,
                definition.layers.join(", ")
            )?;
            for conflict in &definition.conflicts {
                write!(
                    f,
                    "\n  {}{}: `{}` at {} over `{}` at {}",
                    conflict.reason,
                    if conflict.pointer.is_empty() {
                        String::new()
                    } else {
                        format!(" at `{}`", conflict.pointer)
                    },
                    conflict.winner_layer,
                    conflict.winner,
                    conflict.loser_layer,
                    conflict.loser
                )?;
            }
        }
        Ok(())
    }
}
