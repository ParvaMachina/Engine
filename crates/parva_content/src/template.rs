//! Content templates (ADR-017, tasarım k).
//!
//! A template is an abstract definition: `op: "template"` defines one, it never
//! enters the [`ContentDb`](crate::ContentDb), and other definitions extend it:
//!
//! ```jsonc
//! { "op": "template", "kind": "country", "id": "coastal_realm",
//!   "data": { "start_treasury": 100, "tags": ["coastal"] } },
//! { "kind": "country", "id": "freedonia", "extends": "coastal_realm",
//!   "data": { "name": "Freedonia", "tags": { "$append": ["fortified"] } } }
//! ```
//!
//! The `data` of a definition (or of a template that extends another) is a
//! *patch* over the template's data, with the semantics of the `patch`
//! operation (ADR-017): objects merge key by key, `null` deletes a key, the
//! `$set`, `$append`, `$remove_where` and `$replace_at` directives edit a field
//! of the template. `data` may be left out when everything comes from the
//! template.
//!
//! Rules:
//!
//! - **Single inheritance.** `extends` names one template of the same kind.
//! - **No cycles** (`content.template_cycle`) and a chain of at most
//!   [`Limits::max_template_depth`](crate::Limits::max_template_depth) templates
//!   (`content.template`).
//! - Templates are collected before any other operation of the build runs, so a
//!   template may be defined after the definitions that use it, and a mod's
//!   definition may extend a template of the base. A template cannot be patched
//!   or replaced; a layer defines a new one.
//! - A template is checked only through the definitions derived from it: the
//!   data of a template alone is usually partial, so it is not validated
//!   against the kind's schema.
//!
//! Diagnostics about derived data point at the file, line and column of the
//! value that is wrong, which may be in the template; the message says which
//! template the definition extends and where it is.

use std::collections::BTreeMap;

use crate::diag::{Code, Diagnostic, Diagnostics, SourceMap, Span};
use crate::jsonc::{Node, NodeValue};
use crate::layer::{Operation, PatchFailure, apply_patch, charge};
use crate::limits::Limits;
use crate::namespace;
use crate::schema::KindRegistry;

/// One template.
#[derive(Clone, Debug)]
pub(crate) struct Template {
    pub(crate) kind: usize,
    pub(crate) id: String,
    pub(crate) id_span: Span,
    data: Node,
    /// Nodes in `data`: what copying it into a definition costs in work units.
    size: usize,
    /// Memory `data` takes (nodes, keys and strings): what copying it adds to
    /// the derived-bytes budget.
    bytes: u64,
    extends: Option<(String, Span)>,
    /// The namespace of the layer that defined it; `extends` resolves in it.
    namespace: Option<String>,
    parent: Option<usize>,
    /// Reported already; whatever extends it is skipped silently.
    pub(crate) broken: bool,
}

/// The templates of one build.
#[derive(Debug, Default)]
pub(crate) struct Templates {
    items: Vec<Template>,
    index: BTreeMap<(usize, String), usize>,
}

impl Templates {
    /// Registers the template an operation defines.
    pub(crate) fn add(
        &mut self,
        operation: Operation,
        kinds: &KindRegistry,
        sources: &SourceMap,
        diagnostics: &mut Diagnostics,
    ) {
        let key = (operation.kind, operation.id.clone());
        if let Some(&existing) = self.index.get(&key) {
            diagnostics.push(
                Diagnostic::error(
                    Code::DUPLICATE_ID,
                    format!(
                        "template `{}/{}` already exists",
                        kind_name(kinds, operation.kind),
                        operation.id
                    ),
                )
                .at(sources.location(operation.id_span))
                .with_help("give the template another id")
                .with_related(
                    "first defined here",
                    sources.location(self.items[existing].id_span),
                ),
            );
            return;
        }
        let Some(data) = operation.body else { return };
        self.index.insert(key, self.items.len());
        self.items.push(Template {
            kind: operation.kind,
            id: operation.id,
            id_span: operation.id_span,
            size: node_count(&data),
            bytes: byte_size(&data),
            data,
            extends: operation.extends,
            namespace: operation.namespace,
            parent: None,
            broken: false,
        });
    }

    /// The template `name` of kind `kind`, as written in a layer of
    /// `namespace`: a qualified name as written, a bare one first inside the
    /// namespace, then bare.
    pub(crate) fn find(&self, kind: usize, name: &str, namespace: Option<&str>) -> Option<usize> {
        if let Some(namespace) = namespace
            && !name.contains(':')
            && let Some(&found) = self.index.get(&(kind, namespace::qualify(namespace, name)))
        {
            return Some(found);
        }
        self.index.get(&(kind, name.to_string())).copied()
    }

    /// Ids of the templates of `kind`, for suggestions.
    pub(crate) fn names_of_kind(&self, kind: usize) -> impl Iterator<Item = &str> {
        self.index
            .keys()
            .filter(move |(candidate, _)| *candidate == kind)
            .map(|(_, id)| id.as_str())
    }

    pub(crate) fn get(&self, template: usize) -> &Template {
        &self.items[template]
    }

    /// Resolves every `extends` and reports unknown targets, cycles and chains
    /// that are too deep.
    pub(crate) fn link(
        &mut self,
        kinds: &KindRegistry,
        limits: &Limits,
        sources: &SourceMap,
        diagnostics: &mut Diagnostics,
    ) {
        let count = self.items.len();
        // Parents.
        for position in 0..count {
            let Some((name, span)) = self.items[position].extends.clone() else {
                continue;
            };
            let (kind, namespace) = (
                self.items[position].kind,
                self.items[position].namespace.clone(),
            );
            match self.find(kind, &name, namespace.as_deref()) {
                Some(parent) => self.items[position].parent = Some(parent),
                None => {
                    let help = diagnostics
                        .suggest(&name, self.names_of_kind(kind))
                        .map(|near| format!("did you mean `{near}`?"))
                        .unwrap_or_else(|| {
                            "a template extends a template of the same kind".to_string()
                        });
                    diagnostics.push(
                        Diagnostic::error(
                            Code::TEMPLATE,
                            format!(
                                "template `{}/{}` extends `{name}`, but there is no such template",
                                kind_name(kinds, kind),
                                self.items[position].id
                            ),
                        )
                        .at(sources.location(span))
                        .with_help(help),
                    );
                    self.items[position].broken = true;
                }
            }
        }

        // Cycles. Each template has at most one parent, so every walk up the
        // chain either ends or closes on a node of its own path.
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            Fresh,
            OnPath,
            Done,
        }
        let mut marks = vec![Mark::Fresh; count];
        for start in 0..count {
            if marks[start] != Mark::Fresh {
                continue;
            }
            let mut path = Vec::new();
            let mut current = start;
            loop {
                marks[current] = Mark::OnPath;
                path.push(current);
                let Some(parent) = self.items[current].parent else {
                    break;
                };
                match marks[parent] {
                    Mark::Fresh => current = parent,
                    Mark::OnPath => {
                        let begin = path.iter().position(|&node| node == parent).unwrap_or(0);
                        let members = path[begin..].to_vec();
                        self.report_cycle(&members, kinds, sources, diagnostics);
                        for member in members {
                            self.items[member].broken = true;
                        }
                        break;
                    }
                    Mark::Done => break,
                }
            }
            for node in path {
                marks[node] = Mark::Done;
            }
        }

        // Depth, and breakage that propagates down the chain.
        #[derive(Clone, Copy)]
        enum Depth {
            Broken,
            Known(usize),
        }
        let mut depths: Vec<Option<Depth>> = vec![None; count];
        for start in 0..count {
            let mut path = Vec::new();
            let mut current = start;
            let mut known = loop {
                if let Some(depth) = depths[current] {
                    break depth;
                }
                if self.items[current].broken {
                    depths[current] = Some(Depth::Broken);
                    break Depth::Broken;
                }
                path.push(current);
                match self.items[current].parent {
                    Some(parent) => current = parent,
                    None => break Depth::Known(0),
                }
            };
            for &node in path.iter().rev() {
                known = match known {
                    Depth::Broken => Depth::Broken,
                    Depth::Known(parent_depth) => {
                        let depth = parent_depth + 1;
                        if depth > limits.max_template_depth {
                            self.report_depth(node, limits, kinds, sources, diagnostics);
                            Depth::Broken
                        } else {
                            Depth::Known(depth)
                        }
                    }
                };
                if matches!(known, Depth::Broken) {
                    self.items[node].broken = true;
                }
                depths[node] = Some(known);
            }
        }
    }

    fn report_cycle(
        &self,
        members: &[usize],
        kinds: &KindRegistry,
        sources: &SourceMap,
        diagnostics: &mut Diagnostics,
    ) {
        let first = &self.items[members[0]];
        let mut names: Vec<&str> = members
            .iter()
            .map(|&member| self.items[member].id.as_str())
            .collect();
        names.push(first.id.as_str());
        // The template whose `extends` closes the loop is the last one on the path.
        let closing = &self.items[members[members.len() - 1]];
        let mut diagnostic = Diagnostic::error(
            Code::TEMPLATE_CYCLE,
            format!(
                "templates of kind `{}` extend each other in a cycle: {}",
                kind_name(kinds, first.kind),
                names.join(" -> ")
            ),
        )
        .at(closing
            .extends
            .as_ref()
            .and_then(|(_, span)| sources.location(*span)))
        .with_help("remove one of these `extends`");
        for &member in members {
            let template = &self.items[member];
            diagnostic = diagnostic.with_related(
                format!("`{}` extends `{}`", template.id, template.extends_name()),
                template
                    .extends
                    .as_ref()
                    .and_then(|(_, span)| sources.location(*span)),
            );
        }
        diagnostics.push(diagnostic);
    }

    fn report_depth(
        &self,
        node: usize,
        limits: &Limits,
        kinds: &KindRegistry,
        sources: &SourceMap,
        diagnostics: &mut Diagnostics,
    ) {
        let template = &self.items[node];
        diagnostics.push(
            Diagnostic::error(
                Code::TEMPLATE,
                format!(
                    "the template chain of `{}/{}` is deeper than {} templates",
                    kind_name(kinds, template.kind),
                    template.id,
                    limits.max_template_depth
                ),
            )
            .at(template
                .extends
                .as_ref()
                .and_then(|(_, span)| sources.location(*span))
                .or_else(|| sources.location(template.id_span)))
            .with_help("flatten the chain: let more definitions extend one common template"),
        );
    }

    /// The data of a definition that extends `template` and says `data`: the
    /// chain applied from the root down, then `data`.
    pub(crate) fn expand(
        &self,
        template: usize,
        data: &Node,
        budget: &mut Budget,
    ) -> Result<Node, PatchFailure> {
        let mut chain = vec![template];
        let mut current = template;
        while let Some(parent) = self.items[current].parent {
            // A broken chain is never expanded; the bound is only a guard.
            if chain.len() > self.items.len() {
                break;
            }
            chain.push(parent);
            current = parent;
        }
        chain.reverse();
        // Every definition gets its own copy of the root's data; a pack of many
        // definitions extending one large template must not copy it without
        // bound, so the copy is charged to the work budget.
        let root = &self.items[chain[0]];
        charge(
            &mut budget.work,
            root.size.saturating_mul(COPY_COST),
            root.id_span,
        )?;
        // The data a definition ends up with is at most the sum of the data of
        // every template of its chain and its own, and each of those may be
        // copied while merging. The sum is charged before anything is copied, so
        // many definitions extending large templates (long strings, deep chains)
        // are refused instead of exhausting memory.
        let wanted = chain
            .iter()
            .map(|&member| self.items[member].bytes)
            .fold(byte_size(data), u64::saturating_add);
        if budget.bytes < wanted {
            budget.bytes = 0;
            return Err(PatchFailure {
                message: "the definitions derived from templates take more memory than the limit allows"
                    .to_string(),
                help: "give the templates less data, or derive fewer definitions from them (`max_derived_bytes`)"
                    .to_string(),
                span: root.id_span,
                limit: true,
            });
        }
        budget.bytes -= wanted;
        let mut merged = self.items[chain[0]].data.clone();
        let mut pointer = String::new();
        let mut touched = Vec::new();
        for &member in &chain[1..] {
            apply_patch(
                &mut merged,
                &self.items[member].data,
                &mut pointer,
                &mut touched,
                &mut budget.work,
            )?;
            touched.clear();
        }
        apply_patch(
            &mut merged,
            data,
            &mut pointer,
            &mut touched,
            &mut budget.work,
        )?;
        Ok(merged)
    }
}

impl Template {
    fn extends_name(&self) -> &str {
        self.extends.as_ref().map_or("?", |(name, _)| name.as_str())
    }
}

/// What template expansion may still spend in one build.
#[derive(Debug)]
pub(crate) struct Budget {
    /// Work units, as for patches.
    pub(crate) work: u64,
    /// Bytes of derived data that may still be produced.
    pub(crate) bytes: u64,
}

impl Budget {
    pub(crate) fn new(limits: &Limits) -> Budget {
        Budget {
            work: limits.max_patch_work,
            bytes: limits.max_derived_bytes,
        }
    }
}

/// Bytes one node, or one object member, is counted to take besides its text.
const NODE_BYTES: u64 = 64;

/// The memory a node and everything under it takes, as the budget counts it.
fn byte_size(node: &Node) -> u64 {
    NODE_BYTES
        + match &node.value {
            NodeValue::String(text) => text.len() as u64,
            NodeValue::Array(items) => items.iter().map(byte_size).fold(0, u64::saturating_add),
            NodeValue::Object(members) => members
                .iter()
                .map(|member| NODE_BYTES + member.key.len() as u64 + byte_size(&member.value))
                .fold(0, u64::saturating_add),
            _ => 0,
        }
}

/// Work units one copied node costs (patching charges a unit per member
/// compared; a copy allocates).
const COPY_COST: usize = 8;

fn node_count(node: &Node) -> usize {
    1 + match &node.value {
        NodeValue::Array(items) => items.iter().map(node_count).sum(),
        NodeValue::Object(members) => members.iter().map(|member| node_count(&member.value)).sum(),
        _ => 0,
    }
}

fn kind_name(kinds: &KindRegistry, kind: usize) -> &str {
    kinds.kind(kind).map_or("?", |kind| kind.name.as_str())
}
