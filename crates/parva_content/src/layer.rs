//! Layers: definition operations and how they merge.
//!
//! A content file is `{"definitions": [ ... ]}`; each element is one *operation*
//! on one definition (ADR-017):
//!
//! ```jsonc
//! { "op": "add",     "kind": "event", "id": "famine", "aliases": ["hunger"], "data": { ... } }
//! { "op": "replace", "kind": "event", "id": "famine", "data": { ... } }
//! { "op": "patch",   "kind": "event", "id": "famine", "patch": { ... } }
//! { "op": "remove",  "kind": "event", "id": "famine" }
//! { "op": "template", "kind": "event", "id": "disaster", "data": { ... } }
//! ```
//!
//! `op` defaults to `add`. Layers apply in order, files in the order the VFS
//! lists them, operations in file order. `add` of an id that exists, and
//! `replace`, `patch` or `remove` of one that does not, are errors: a mod says
//! what it means.
//!
//! # Templates
//!
//! A `template` is an abstract definition: it never enters the database. An
//! `add` or `replace` (or another template) names one with `"extends"` and its
//! `data` is then a *patch* over the template's data (the rules below), so a
//! definition spells out only what differs. See [`template`](crate::template).
//!
//! # Namespaces
//!
//! A layer with a `namespace` in its manifest adds `ns:id` definitions; see
//! [`namespace`].
//!
//! # Patch
//!
//! A `patch` is a JSON merge patch with list operations. Objects merge key by
//! key, `null` deletes a key, any other value replaces. An object whose single
//! key starts with `$` is a *directive*:
//!
//! | Directive | Argument | Effect on the target |
//! |---|---|---|
//! | `$set` | any value | replaces the target as a whole (no merging) |
//! | `$append` | array | appends the items to a list |
//! | `$remove_where` | object | removes list elements whose fields equal the given ones; a non-object argument removes elements equal to it |
//! | `$replace_at` | `{"index": n, "value": v}` | replaces element `n` of a list |
//!
//! # Conflicts
//!
//! Layers may legitimately change the same definition, but when two *different*
//! layers touch the same thing the later one wins and the loader says so
//! ([`Conflict`], also a `content.conflict` warning): a `replace` over another
//! layer's `replace`, a `replace` that discards another layer's `patch`, and two
//! layers' patches that change the same path.

use std::collections::BTreeMap;
use std::fmt;

use crate::diag::{Code, Diagnostic, Diagnostics, Location, SourceMap, Span, suggest_small};
use crate::jsonc::{Member, Node, NodeValue, escape_pointer};
use crate::limits::Limits;
use crate::namespace::{self, is_valid_qualified};
use crate::schema::{KindRegistry, is_valid_identifier};
use crate::template::{Budget, Templates};

/// What an operation does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    /// Creates a definition.
    Add,
    /// Replaces a definition wholesale.
    Replace,
    /// Changes parts of a definition.
    Patch,
    /// Deletes a definition.
    Remove,
    /// Defines an abstract template other definitions can extend.
    Template,
}

impl OpKind {
    fn parse(text: &str) -> Option<OpKind> {
        match text {
            "add" => Some(OpKind::Add),
            "replace" => Some(OpKind::Replace),
            "patch" => Some(OpKind::Patch),
            "remove" => Some(OpKind::Remove),
            "template" => Some(OpKind::Template),
            _ => None,
        }
    }

    /// `add`, `replace`, `patch` or `remove`.
    pub fn as_str(self) -> &'static str {
        match self {
            OpKind::Add => "add",
            OpKind::Replace => "replace",
            OpKind::Patch => "patch",
            OpKind::Remove => "remove",
            OpKind::Template => "template",
        }
    }
}

const OPS: [&str; 5] = ["add", "replace", "patch", "remove", "template"];

/// One parsed operation.
#[derive(Clone, Debug)]
pub(crate) struct Operation {
    pub(crate) op: OpKind,
    pub(crate) kind: usize,
    /// The id as the merge looks it up: already qualified for `add` and
    /// `template`, as written for the other operations.
    pub(crate) id: String,
    pub(crate) id_span: Span,
    pub(crate) aliases: Option<Vec<(String, Span)>>,
    pub(crate) body: Option<Node>,
    /// The template named by `extends`, and where.
    pub(crate) extends: Option<(String, Span)>,
    pub(crate) span: Span,
    pub(crate) layer: usize,
    /// The namespace of the layer that wrote the operation.
    pub(crate) namespace: Option<String>,
}

/// How two layers collided.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictReason {
    /// A layer replaced a definition another layer had replaced.
    ReplacedTwice,
    /// A layer replaced a definition whose earlier patch by another layer is
    /// thereby discarded.
    ReplaceDiscardsPatch,
    /// Two layers patched the same path.
    PatchedTwice,
    /// A layer removed a definition another layer had replaced or patched.
    RemoveDiscardsChange,
}

impl ConflictReason {
    /// A stable short name: `replaced_twice`, `replace_discards_patch` or `patched_twice`.
    pub fn as_str(self) -> &'static str {
        match self {
            ConflictReason::ReplacedTwice => "replaced_twice",
            ConflictReason::ReplaceDiscardsPatch => "replace_discards_patch",
            ConflictReason::PatchedTwice => "patched_twice",
            ConflictReason::RemoveDiscardsChange => "remove_discards_change",
        }
    }
}

impl fmt::Display for ConflictReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A place where a later layer overrode another layer's change.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Conflict {
    /// Kind of the definition.
    pub kind: String,
    /// Its id.
    pub id: String,
    /// How the layers collided.
    pub reason: ConflictReason,
    /// JSON pointer of the contested path inside the definition (`""` for the
    /// definition as a whole).
    pub pointer: String,
    /// Name of the layer whose change won.
    pub winner_layer: String,
    /// Where the winning change is.
    pub winner: Location,
    /// Name of the layer whose change lost.
    pub loser_layer: String,
    /// Where the losing change is.
    pub loser: Location,
}

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}/{}{}: layer `{}` ({}) overrides layer `{}` ({}) [{}]",
            self.kind,
            self.id,
            if self.pointer.is_empty() {
                String::new()
            } else {
                format!(" at `{}`", self.pointer)
            },
            self.winner_layer,
            self.winner,
            self.loser_layer,
            self.loser,
            self.reason
        )
    }
}

/// A definition after all layers are merged.
#[derive(Clone, Debug)]
pub(crate) struct MergedDef {
    pub(crate) kind: usize,
    pub(crate) id: String,
    pub(crate) id_span: Span,
    pub(crate) aliases: Vec<(String, Span)>,
    pub(crate) data: Node,
    /// A patch failed half way; skip validation (the error is already reported).
    pub(crate) broken: bool,
    /// The template the data was derived from, and where its id is.
    pub(crate) template: Option<(String, Span)>,
}

/// The result of merging.
#[derive(Debug, Default)]
pub(crate) struct Merged {
    pub(crate) defs: Vec<MergedDef>,
    pub(crate) conflicts: Vec<Conflict>,
}

fn here(sources: &SourceMap, span: Span) -> Option<Location> {
    sources.location(span)
}

fn place(sources: &SourceMap, span: Span) -> Location {
    here(sources, span).unwrap_or(Location {
        file: "<unknown>".to_string(),
        line: 0,
        column: 0,
    })
}

/// Parses the operations of one file.
pub(crate) fn parse_file(
    root: &Node,
    layer: usize,
    namespace: Option<&str>,
    kinds: &KindRegistry,
    limits: &Limits,
    sources: &SourceMap,
    diagnostics: &mut Diagnostics,
) -> Vec<Operation> {
    let envelope =
        |diagnostics: &mut Diagnostics, span: Span, message: String, help: Option<String>| {
            let mut diagnostic = Diagnostic::error(Code::ENVELOPE, message).at(here(sources, span));
            if let Some(help) = help {
                diagnostic = diagnostic.with_help(help);
            }
            diagnostics.push(diagnostic);
        };
    let Some(members) = root.members() else {
        envelope(
            diagnostics,
            root.span,
            format!(
                "a content file is an object with a `definitions` array, found {}",
                root.type_name()
            ),
            Some("start the file with `{ \"definitions\": [ ... ] }`".to_string()),
        );
        return Vec::new();
    };
    for member in members {
        if member.key != "definitions" {
            envelope(
                diagnostics,
                member.key_span,
                format!("unknown top-level key `{}`", member.key),
                Some("a content file has one key, `definitions`".to_string()),
            );
        }
    }
    let Some(list) = root.get("definitions") else {
        envelope(
            diagnostics,
            root.span,
            "missing the `definitions` array".to_string(),
            Some("add `\"definitions\": [ ... ]`".to_string()),
        );
        return Vec::new();
    };
    let Some(items) = list.items() else {
        envelope(
            diagnostics,
            list.span,
            format!("`definitions` must be an array, found {}", list.type_name()),
            None,
        );
        return Vec::new();
    };
    let mut operations = Vec::new();
    for item in items {
        if let Some(operation) =
            parse_operation(item, layer, namespace, kinds, limits, sources, diagnostics)
        {
            operations.push(operation);
        }
    }
    operations
}

fn parse_operation(
    item: &Node,
    layer: usize,
    namespace: Option<&str>,
    kinds: &KindRegistry,
    limits: &Limits,
    sources: &SourceMap,
    diagnostics: &mut Diagnostics,
) -> Option<Operation> {
    let error = |diagnostics: &mut Diagnostics,
                 code: Code,
                 span: Span,
                 message: String,
                 help: Option<String>| {
        let mut diagnostic = Diagnostic::error(code, message).at(here(sources, span));
        if let Some(help) = help {
            diagnostic = diagnostic.with_help(help);
        }
        diagnostics.push(diagnostic);
    };
    let Some(members) = item.members() else {
        error(
            diagnostics,
            Code::ENVELOPE,
            item.span,
            format!(
                "a definition operation is an object, found {}",
                item.type_name()
            ),
            None,
        );
        return None;
    };
    let mut ok = true;

    let op = match item.get("op") {
        None => OpKind::Add,
        Some(node) => match node.as_str().and_then(OpKind::parse) {
            Some(op) => op,
            None => {
                let help = node
                    .as_str()
                    .and_then(|text| diagnostics.suggest(text, OPS))
                    .map(|name| format!("did you mean `{name}`?"))
                    .unwrap_or_else(|| {
                        "`op` is one of `add`, `replace`, `patch`, `remove`".to_string()
                    });
                error(
                    diagnostics,
                    Code::ENVELOPE,
                    node.span,
                    "unknown operation".to_string(),
                    Some(help),
                );
                return None;
            }
        },
    };

    let allowed: &[&str] = match op {
        OpKind::Add | OpKind::Replace => &["op", "kind", "id", "aliases", "data", "extends"],
        OpKind::Template => &["op", "kind", "id", "data", "extends"],
        OpKind::Patch => &["op", "kind", "id", "patch"],
        OpKind::Remove => &["op", "kind", "id"],
    };
    for member in members {
        if !allowed.contains(&member.key.as_str()) {
            let help = diagnostics
                .suggest(&member.key, allowed.iter().copied())
                .map(|name| format!("did you mean `{name}`?"))
                .unwrap_or_else(|| {
                    format!(
                        "a `{}` operation takes: {}",
                        op.as_str(),
                        allowed.join(", ")
                    )
                });
            error(
                diagnostics,
                Code::ENVELOPE,
                member.key_span,
                format!(
                    "`{}` is not a key of a `{}` operation",
                    member.key,
                    op.as_str()
                ),
                Some(help),
            );
            ok = false;
        }
    }

    let kind_name = match item.get("kind") {
        Some(node) => match node.as_str() {
            Some(name) => Some((name, node.span)),
            None => {
                error(
                    diagnostics,
                    Code::ENVELOPE,
                    node.span,
                    "`kind` must be a string".to_string(),
                    None,
                );
                ok = false;
                None
            }
        },
        None => {
            error(
                diagnostics,
                Code::ENVELOPE,
                item.span,
                "the operation has no `kind`".to_string(),
                Some(format!(
                    "add `\"kind\": \"{}\"`",
                    kinds.names().next().unwrap_or("<kind>")
                )),
            );
            ok = false;
            None
        }
    };
    let kind = kind_name.and_then(|(name, span)| match kinds.index_of(name) {
        Some(index) => Some(index),
        None => {
            let help = diagnostics
                .suggest(name, kinds.names())
                .map(|near| format!("did you mean `{near}`?"))
                .unwrap_or_else(|| {
                    format!(
                        "registered kinds: {}",
                        kinds.names().collect::<Vec<_>>().join(", ")
                    )
                });
            error(
                diagnostics,
                Code::UNKNOWN_KIND,
                span,
                format!("unknown kind `{name}`"),
                Some(help),
            );
            ok = false;
            None
        }
    });

    let defines = matches!(op, OpKind::Add | OpKind::Template);
    let id = match item.get("id") {
        Some(node) => match node.as_str() {
            Some(id) if is_valid_qualified(id, limits.max_id_len) => id_for(
                op,
                id,
                node.span,
                namespace,
                limits,
                diagnostics,
                sources,
                &mut ok,
            )
            .map(|full| (full, node.span)),
            Some(id) => {
                error(
                    diagnostics,
                    Code::BAD_ID,
                    node.span,
                    format!("`{id}` is not a valid id"),
                    Some(format!(
                        "ids are lowercase letters, digits and `_`, start with a letter and have at most {} characters; `namespace:id` names a definition of another namespace",
                        limits.max_id_len
                    )),
                );
                ok = false;
                None
            }
            None => {
                error(
                    diagnostics,
                    Code::ENVELOPE,
                    node.span,
                    "`id` must be a string".to_string(),
                    None,
                );
                ok = false;
                None
            }
        },
        None => {
            error(
                diagnostics,
                Code::ENVELOPE,
                item.span,
                "the operation has no `id`".to_string(),
                None,
            );
            ok = false;
            None
        }
    };

    let mut aliases = None;
    if let Some(node) = item.get("aliases") {
        match node.items() {
            Some(entries) => {
                let mut list = Vec::new();
                for entry in entries {
                    match entry.as_str() {
                        Some(alias) if is_valid_identifier(alias, limits.max_id_len) => {
                            if id
                                .as_ref()
                                .is_some_and(|(id, _)| namespace::local_id(id) == alias)
                            {
                                error(
                                    diagnostics,
                                    Code::ALIAS_CONFLICT,
                                    entry.span,
                                    format!("`{alias}` is the id itself, not an alias"),
                                    None,
                                );
                                ok = false;
                            } else {
                                list.push((alias.to_string(), entry.span));
                            }
                        }
                        Some(alias) => {
                            error(
                                diagnostics,
                                Code::BAD_ID,
                                entry.span,
                                format!("`{alias}` is not a valid alias"),
                                Some("aliases follow the same rules as ids".to_string()),
                            );
                            ok = false;
                        }
                        None => {
                            error(
                                diagnostics,
                                Code::ENVELOPE,
                                entry.span,
                                "an alias must be a string".to_string(),
                                None,
                            );
                            ok = false;
                        }
                    }
                }
                aliases = Some(list);
            }
            None => {
                error(
                    diagnostics,
                    Code::ENVELOPE,
                    node.span,
                    "`aliases` must be an array of strings".to_string(),
                    None,
                );
                ok = false;
            }
        }
    }

    let extends = match item.get("extends") {
        Some(node) if defines || op == OpKind::Replace => match node.as_str() {
            Some(name) if is_valid_qualified(name, limits.max_id_len) => {
                Some((name.to_string(), node.span))
            }
            Some(name) => {
                error(
                    diagnostics,
                    Code::BAD_ID,
                    node.span,
                    format!("`{name}` is not a valid template id"),
                    Some("name a template by its id, or `namespace:id`".to_string()),
                );
                ok = false;
                None
            }
            None => {
                error(
                    diagnostics,
                    Code::ENVELOPE,
                    node.span,
                    format!("`extends` must be a string, found {}", node.type_name()),
                    None,
                );
                ok = false;
                None
            }
        },
        _ => None,
    };

    let body = match op {
        OpKind::Add | OpKind::Replace | OpKind::Template => {
            let body = if extends.is_some() && item.get("data").is_none() {
                // Everything comes from the template.
                Some(Node {
                    span: item.span,
                    value: NodeValue::Object(Vec::new()),
                })
            } else {
                body_of(item, "data", op, diagnostics, sources, &mut ok)
            };
            if extends.is_some()
                && let Some(data) = &body
                && directive_of(data).is_some()
            {
                error(
                    diagnostics,
                    Code::PATCH,
                    data.span,
                    "the top level of `data` over a template is merged key by key; directives apply to fields"
                        .to_string(),
                    Some("write the directive on a field, such as `\"tags\": { \"$append\": [...] }`".to_string()),
                );
                ok = false;
            }
            body
        }
        OpKind::Patch => {
            let body = body_of(item, "patch", op, diagnostics, sources, &mut ok);
            if let Some(patch) = &body
                && directive_of(patch).is_some()
            {
                error(
                    diagnostics,
                    Code::PATCH,
                    patch.span,
                    "the top level of a patch is merged key by key; directives apply to fields"
                        .to_string(),
                    Some("use a `replace` operation to swap the whole definition".to_string()),
                );
                ok = false;
            }
            body
        }
        OpKind::Remove => None,
    };

    if !ok {
        return None;
    }
    let (kind, (id, id_span)) = (kind?, id?);
    Some(Operation {
        op,
        kind,
        id,
        id_span,
        aliases,
        body,
        extends,
        span: item.span,
        layer,
        namespace: namespace.map(str::to_string),
    })
}

/// The id an operation works on. `add` and `template` define: the id is
/// qualified with the layer's namespace, and a layer can define nothing outside
/// it. The other operations name an existing definition and keep the id as
/// written; the merge resolves it.
#[allow(clippy::too_many_arguments)]
fn id_for(
    op: OpKind,
    id: &str,
    span: Span,
    namespace: Option<&str>,
    limits: &Limits,
    diagnostics: &mut Diagnostics,
    sources: &SourceMap,
    ok: &mut bool,
) -> Option<String> {
    if !matches!(op, OpKind::Add | OpKind::Template) {
        return Some(id.to_string());
    }
    let reject = |diagnostics: &mut Diagnostics, code: Code, message: String, help: String| {
        diagnostics.push(
            Diagnostic::error(code, message)
                .at(here(sources, span))
                .with_help(help),
        );
    };
    match (namespace, namespace::namespace_of(id)) {
        (None, None) => Some(id.to_string()),
        (None, Some(_)) => {
            reject(
                diagnostics,
                Code::NAMESPACE_CONFLICT,
                format!("`{id}` is qualified, but this layer has no namespace"),
                "declare one in the layer's `layer.jsonc`, or write the bare id".to_string(),
            );
            *ok = false;
            None
        }
        (Some(own), Some(given)) if own != given => {
            reject(
                diagnostics,
                Code::NAMESPACE_CONFLICT,
                format!("this layer's namespace is `{own}`; it cannot define `{id}`"),
                "a layer defines only ids of its own namespace; use `patch` or `replace` to change another one"
                    .to_string(),
            );
            *ok = false;
            None
        }
        (Some(own), _) => {
            let full = namespace::qualify(own, namespace::local_id(id));
            if full.len() > limits.max_id_len {
                reject(
                    diagnostics,
                    Code::BAD_ID,
                    format!("`{full}` is longer than {} characters", limits.max_id_len),
                    "shorten the id or the namespace".to_string(),
                );
                *ok = false;
                return None;
            }
            Some(full)
        }
    }
}

fn body_of(
    item: &Node,
    key: &str,
    op: OpKind,
    diagnostics: &mut Diagnostics,
    sources: &SourceMap,
    ok: &mut bool,
) -> Option<Node> {
    match item.get(key) {
        Some(node) if node.members().is_some() => Some(node.clone()),
        Some(node) => {
            diagnostics.push(
                Diagnostic::error(
                    Code::ENVELOPE,
                    format!("`{key}` must be an object, found {}", node.type_name()),
                )
                .at(here(sources, node.span)),
            );
            *ok = false;
            None
        }
        None => {
            diagnostics.push(
                Diagnostic::error(
                    Code::ENVELOPE,
                    format!("a `{}` operation needs `{key}`", op.as_str()),
                )
                .at(here(sources, item.span))
                .with_help(format!("add `\"{key}\": {{ ... }}`")),
            );
            *ok = false;
            None
        }
    }
}

/// Where, by which layer, a path of a definition was last changed by a patch.
#[derive(Clone, Copy, Debug)]
struct Touch {
    layer: usize,
    span: Span,
}

/// Conflicts recorded per build; further ones are not kept (a pathological pack
/// would otherwise turn every patched path into a conflict).
pub(crate) const MAX_CONFLICTS: usize = 4096;

struct Entry {
    kind: usize,
    id: String,
    id_span: Span,
    aliases: Vec<(String, Span)>,
    data: Node,
    last_replace: Option<(usize, Span)>,
    /// Paths changed by patches since the last replace, by JSON pointer.
    touched: BTreeMap<String, Touch>,
    /// A patch failed half way; the data is not meaningful and is not validated.
    broken: bool,
    /// The template the data was derived from.
    template: Option<(String, Span)>,
}

/// Applies `operations` in order.
pub(crate) fn merge(
    operations: Vec<Operation>,
    kinds: &KindRegistry,
    layer_names: &[String],
    limits: &Limits,
    sources: &SourceMap,
    diagnostics: &mut Diagnostics,
) -> Merged {
    let mut templates = Templates::default();
    let mut definitions = Vec::with_capacity(operations.len());
    for operation in operations {
        if operation.op == OpKind::Template {
            templates.add(operation, kinds, sources, diagnostics);
        } else {
            definitions.push(operation);
        }
    }
    templates.link(kinds, limits, sources, diagnostics);
    let operations = definitions;
    let mut entries: Vec<Option<Entry>> = Vec::new();
    let mut index: BTreeMap<(usize, String), usize> = BTreeMap::new();
    let mut conflicts = Vec::new();
    let mut patch_work = limits.max_patch_work;
    let mut template_budget = Budget::new(limits);
    let kind_name = |kind: usize| {
        kinds
            .kind(kind)
            .map_or("?", |kind| kind.name.as_str())
            .to_string()
    };
    let layer_name = |layer: usize| layer_names.get(layer).cloned().unwrap_or_default();

    for operation in operations {
        let id = match operation.op {
            OpKind::Add | OpKind::Template => operation.id.clone(),
            _ => resolve_target(
                &index,
                operation.kind,
                &operation.id,
                operation.namespace.as_deref(),
            ),
        };
        let key = (operation.kind, id.clone());
        let label = format!("{}/{}", kind_name(operation.kind), id);
        let at = here(sources, operation.span);
        match operation.op {
            OpKind::Add => {
                if let Some(&slot) = index.get(&key) {
                    let existing = entries[slot].as_ref().map(|entry| entry.id_span);
                    diagnostics.push(
                        Diagnostic::error(
                            Code::DUPLICATE_ID,
                            format!("definition `{label}` already exists"),
                        )
                        .at(here(sources, operation.id_span))
                        .with_help("use `replace` to swap it or `patch` to change parts of it")
                        .with_related(
                            "first defined here",
                            existing.and_then(|span| here(sources, span)),
                        ),
                    );
                    continue;
                }
                if entries.len() >= limits.max_definitions {
                    diagnostics.push(
                        Diagnostic::error(
                            Code::LIMIT,
                            format!("more than {} definitions", limits.max_definitions),
                        )
                        .at(at),
                    );
                    break;
                }
                let Some(data) = operation.body else { continue };
                let derived = derive(
                    &templates,
                    operation.extends.as_ref(),
                    operation.namespace.as_deref(),
                    operation.kind,
                    &label,
                    data,
                    &mut template_budget,
                    kinds,
                    sources,
                    diagnostics,
                );
                index.insert(key, entries.len());
                entries.push(Some(Entry {
                    kind: operation.kind,
                    aliases: qualify_aliases(&id, operation.aliases.unwrap_or_default()),
                    id,
                    id_span: operation.id_span,
                    data: derived.data,
                    last_replace: None,
                    touched: BTreeMap::new(),
                    broken: derived.broken,
                    template: derived.template,
                }));
            }
            OpKind::Template => {}
            OpKind::Replace | OpKind::Patch | OpKind::Remove => {
                let Some(&slot) = index.get(&key) else {
                    let help = diagnostics
                        .suggest(
                            &id,
                            index
                                .keys()
                                .filter(|(kind, _)| *kind == operation.kind)
                                .map(|(_, id)| id.as_str()),
                        )
                        .map(|near| format!("did you mean `{near}`?"))
                        .unwrap_or_else(|| match operation.namespace.as_deref() {
                            Some(namespace) if !operation.id.contains(':') => format!(
                                "looked for `{namespace}:{}` and `{}`; add it first with an `add` operation in this or an earlier layer, or qualify the id",
                                operation.id, operation.id
                            ),
                            _ => "add it first with an `add` operation in this or an earlier layer"
                                .to_string(),
                        });
                    diagnostics.push(
                        Diagnostic::error(
                            Code::UNKNOWN_TARGET,
                            format!(
                                "cannot {} `{label}`: no such definition",
                                operation.op.as_str()
                            ),
                        )
                        .at(here(sources, operation.id_span))
                        .with_help(help),
                    );
                    continue;
                };
                let Some(entry) = entries[slot].as_mut() else {
                    continue;
                };
                let make = |reason: ConflictReason,
                            pointer: &str,
                            loser_layer: usize,
                            loser: Span| Conflict {
                    kind: kind_name(operation.kind),
                    id: id.clone(),
                    reason,
                    pointer: pointer.to_string(),
                    winner_layer: layer_name(operation.layer),
                    winner: place(sources, operation.span),
                    loser_layer: layer_name(loser_layer),
                    loser: place(sources, loser),
                };
                // Past the cap nothing more is kept, so nothing is built.
                macro_rules! note {
                    ($reason:expr, $pointer:expr, $layer:expr, $span:expr $(,)?) => {
                        if conflicts.len() < MAX_CONFLICTS {
                            conflicts.push(make($reason, $pointer, $layer, $span));
                        }
                    };
                }
                if operation.op == OpKind::Remove {
                    // Removing throws away whatever other layers did to the
                    // definition; say so, like a replace would.
                    if let Some((layer, span)) = entry.last_replace
                        && layer != operation.layer
                    {
                        note!(ConflictReason::RemoveDiscardsChange, "", layer, span);
                    }
                    for (pointer, touch) in &entry.touched {
                        if touch.layer != operation.layer {
                            note!(
                                ConflictReason::RemoveDiscardsChange,
                                pointer,
                                touch.layer,
                                touch.span,
                            );
                        }
                    }
                    entries[slot] = None;
                    index.remove(&key);
                    continue;
                }
                let Some(body) = operation.body else { continue };
                if operation.op == OpKind::Replace {
                    if let Some((layer, span)) = entry.last_replace
                        && layer != operation.layer
                    {
                        note!(ConflictReason::ReplacedTwice, "", layer, span);
                    }
                    for (pointer, touch) in &entry.touched {
                        if touch.layer != operation.layer {
                            note!(
                                ConflictReason::ReplaceDiscardsPatch,
                                pointer,
                                touch.layer,
                                touch.span,
                            );
                        }
                    }
                    let derived = derive(
                        &templates,
                        operation.extends.as_ref(),
                        operation.namespace.as_deref(),
                        operation.kind,
                        &label,
                        body,
                        &mut template_budget,
                        kinds,
                        sources,
                        diagnostics,
                    );
                    entry.data = derived.data;
                    entry.broken = derived.broken;
                    entry.template = derived.template;
                    if let Some(aliases) = operation.aliases {
                        entry.aliases = qualify_aliases(&id, aliases);
                    }
                    entry.touched.clear();
                    entry.last_replace = Some((operation.layer, operation.span));
                } else {
                    // Patched in place: cloning the definition per patch would
                    // make a pack with many patches quadratic. A failed patch
                    // leaves the definition `broken` instead.
                    let mut touched = Vec::new();
                    let mut pointer = String::new();
                    match apply_patch(
                        &mut entry.data,
                        &body,
                        &mut pointer,
                        &mut touched,
                        &mut patch_work,
                    ) {
                        Ok(()) => {
                            let mut overlap_failure = None;
                            // Once the conflict list is full nothing more is
                            // recorded, so the search for overlaps is skipped.
                            if conflicts.len() < MAX_CONFLICTS {
                                'paths: for (path, _, _) in &touched {
                                    let found =
                                        match overlapping(&entry.touched, path, &mut patch_work) {
                                            Ok(found) => found,
                                            Err(error) => {
                                                overlap_failure = Some(error);
                                                break 'paths;
                                            }
                                        };
                                    for (_, earlier) in found {
                                        if earlier.layer != operation.layer {
                                            note!(
                                                ConflictReason::PatchedTwice,
                                                path,
                                                earlier.layer,
                                                earlier.span
                                            );
                                        }
                                    }
                                }
                            }
                            for (path, span, replaces) in touched {
                                if replaces {
                                    // The whole subtree was replaced or removed: its
                                    // earlier descendants no longer exist, and keeping
                                    // them would make every later patch of this path
                                    // walk them again.
                                    forget_descendants(&mut entry.touched, &path);
                                }
                                entry.touched.insert(
                                    path,
                                    Touch {
                                        layer: operation.layer,
                                        span,
                                    },
                                );
                            }
                            if let Some(error) = overlap_failure {
                                entry.broken = true;
                                diagnostics.push(
                                    Diagnostic::error(
                                        Code::LIMIT,
                                        format!("cannot patch `{label}`: {}", error.message),
                                    )
                                    .at(here(sources, operation.span))
                                    .with_help(error.help),
                                );
                            }
                        }
                        Err(failure) => {
                            entry.broken = true;
                            diagnostics.push(
                                Diagnostic::error(
                                    if failure.limit {
                                        Code::LIMIT
                                    } else {
                                        Code::PATCH
                                    },
                                    format!("cannot patch `{label}`: {}", failure.message),
                                )
                                .at(here(sources, failure.span))
                                .with_help(failure.help),
                            );
                        }
                    }
                }
            }
        }
    }

    for diagnostic in conflict_warnings(&conflicts) {
        diagnostics.push(diagnostic);
    }

    Merged {
        defs: entries
            .into_iter()
            .flatten()
            .map(|entry| MergedDef {
                kind: entry.kind,
                id: entry.id,
                id_span: entry.id_span,
                aliases: entry.aliases,
                data: entry.data,
                broken: entry.broken,
                template: entry.template,
            })
            .collect(),
        conflicts,
    }
}

/// The definition an operation that names an existing one works on: a qualified
/// id as written; a bare id in a layer with a namespace first in that
/// namespace, then bare.
fn resolve_target(
    index: &BTreeMap<(usize, String), usize>,
    kind: usize,
    id: &str,
    namespace: Option<&str>,
) -> String {
    if let Some(namespace) = namespace
        && !id.contains(':')
    {
        let qualified = namespace::qualify(namespace, id);
        if index.contains_key(&(kind, qualified.clone())) {
            return qualified;
        }
    }
    id.to_string()
}

/// Aliases follow the id: a definition of a namespace has aliases of the namespace.
fn qualify_aliases(id: &str, aliases: Vec<(String, Span)>) -> Vec<(String, Span)> {
    match namespace::namespace_of(id) {
        Some(namespace) => aliases
            .into_iter()
            .map(|(alias, span)| (namespace::qualify(namespace, &alias), span))
            .collect(),
        None => aliases,
    }
}

/// What a definition's data is once its template is applied.
struct Derived {
    data: Node,
    broken: bool,
    template: Option<(String, Span)>,
}

/// Applies the template `extends` names (if any) under `data`.
#[allow(clippy::too_many_arguments)]
fn derive(
    templates: &Templates,
    extends: Option<&(String, Span)>,
    namespace: Option<&str>,
    kind: usize,
    label: &str,
    data: Node,
    budget: &mut Budget,
    kinds: &KindRegistry,
    sources: &SourceMap,
    diagnostics: &mut Diagnostics,
) -> Derived {
    let Some((name, span)) = extends else {
        return Derived {
            data,
            broken: false,
            template: None,
        };
    };
    let kind_label = kinds.kind(kind).map_or("?", |kind| kind.name.as_str());
    let Some(template) = templates.find(kind, name, namespace) else {
        let help = diagnostics
            .suggest(name, templates.names_of_kind(kind))
            .map(|near| format!("did you mean `{near}`?"))
            .unwrap_or_else(|| {
                format!("define it first with a `template` operation of kind `{kind_label}`")
            });
        diagnostics.push(
            Diagnostic::error(
                Code::TEMPLATE,
                format!("`{label}` extends `{name}`, but there is no such template of kind `{kind_label}`"),
            )
            .at(here(sources, *span))
            .with_help(help),
        );
        return Derived {
            data,
            broken: true,
            template: None,
        };
    };
    let source = templates.get(template);
    if source.broken {
        // Reported where the template is.
        return Derived {
            data,
            broken: true,
            template: None,
        };
    }
    match templates.expand(template, &data, budget) {
        Ok(merged) => Derived {
            data: merged,
            broken: false,
            template: Some((source.id.clone(), source.id_span)),
        },
        Err(failure) => {
            diagnostics.push(
                Diagnostic::error(
                    if failure.limit {
                        Code::LIMIT
                    } else {
                        Code::PATCH
                    },
                    format!(
                        "cannot apply `{label}` over its template `{name}`: {}",
                        failure.message
                    ),
                )
                .at(here(
                    sources,
                    if failure.span.is_none() {
                        *span
                    } else {
                        failure.span
                    },
                ))
                .with_help(failure.help),
            );
            Derived {
                data,
                broken: true,
                template: None,
            }
        }
    }
}

/// The `content.conflict` warnings of `conflicts`; a fresh build and a build
/// served from the cache report the same ones.
pub(crate) fn conflict_warnings(conflicts: &[Conflict]) -> Vec<Diagnostic> {
    conflicts
        .iter()
        .map(|conflict| {
            Diagnostic::warning(
                Code::CONFLICT,
                format!(
                    "layer `{}` overrides layer `{}` on `{}/{}`{} ({})",
                    conflict.winner_layer,
                    conflict.loser_layer,
                    conflict.kind,
                    conflict.id,
                    if conflict.pointer.is_empty() {
                        String::new()
                    } else {
                        format!(" at `{}`", conflict.pointer)
                    },
                    conflict.reason
                ),
            )
            .at(Some(conflict.winner.clone()))
            .with_related("overridden change", Some(conflict.loser.clone()))
            .with_help("the later layer wins; if that is intended, nothing to do")
        })
        .collect()
}

/// The entries of `touched` whose path equals, contains or lies inside `path`.
/// Ancestors are found by prefix lookups and descendants by a range scan; every
/// entry looked at is charged to `work`, so a patch flood aimed at one path with
/// many recorded descendants ends in a `content.limit` error, not in a stall.
fn overlapping<'a>(
    touched: &'a BTreeMap<String, Touch>,
    path: &str,
    work: &mut u64,
) -> Result<Vec<(&'a str, &'a Touch)>, PatchFailure> {
    let depth = path.matches('/').count() + 1;
    charge(work, depth, Span::NONE)?;
    let mut found = Vec::new();
    let mut end = 0;
    while let Some(next) = path[end..].find('/') {
        end += next;
        if end > 0
            && let Some((key, touch)) = touched.get_key_value(&path[..end])
        {
            found.push((key.as_str(), touch));
        }
        end += 1;
    }
    if let Some((key, touch)) = touched.get_key_value(path) {
        found.push((key.as_str(), touch));
    }
    let prefix = format!("{path}/");
    for (key, touch) in touched.range(prefix.clone()..) {
        if !key.starts_with(&prefix) {
            break;
        }
        charge(work, 1, Span::NONE)?;
        found.push((key.as_str(), touch));
    }
    Ok(found)
}

/// Drops the entries of `touched` that lie strictly inside `path`.
fn forget_descendants(touched: &mut BTreeMap<String, Touch>, path: &str) {
    let prefix = format!("{path}/");
    let doomed: Vec<String> = touched
        .range(prefix.clone()..)
        .take_while(|(key, _)| key.starts_with(&prefix))
        .map(|(key, _)| key.clone())
        .collect();
    for key in doomed {
        touched.remove(&key);
    }
}

#[derive(Debug)]
pub(crate) struct PatchFailure {
    pub(crate) message: String,
    pub(crate) help: String,
    pub(crate) span: Span,
    /// The failure is the work ceiling, not a malformed patch.
    pub(crate) limit: bool,
}

fn failure(message: impl Into<String>, help: impl Into<String>, span: Span) -> PatchFailure {
    PatchFailure {
        message: message.into(),
        help: help.into(),
        span,
        limit: false,
    }
}

/// Spends `cost` units of the patch work budget (member comparisons and list
/// elements visited). Patching is linear in what it touches, but a pack with
/// thousands of patches on one huge object would still be quadratic overall;
/// the budget turns that into a `content.limit` error.
pub(crate) fn charge(work: &mut u64, cost: usize, span: Span) -> Result<(), PatchFailure> {
    let cost = cost as u64;
    if *work < cost {
        *work = 0;
        return Err(PatchFailure {
            message: "the patches of this pack do more work than the limit allows".to_string(),
            help: "split the content, or patch smaller objects (`max_patch_work`)".to_string(),
            span,
            limit: true,
        });
    }
    *work -= cost;
    Ok(())
}

/// Records that a patch changed `pointer`, charging the bytes the record keeps.
/// `replaces` says the whole subtree under it was replaced or removed.
fn record(
    touched: &mut Vec<(String, Span, bool)>,
    work: &mut u64,
    pointer: &str,
    span: Span,
    replaces: bool,
) -> Result<(), PatchFailure> {
    charge(work, 1 + pointer.len(), span)?;
    touched.push((pointer.to_string(), span, replaces));
    Ok(())
}

/// Patches with at most this many changes find members by scanning; larger
/// ones build a key index first.
const SMALL_PATCH: usize = 8;

/// Most fields a `$remove_where` may compare.
const MAX_REMOVE_CRITERIA: usize = 64;

const DIRECTIVES: [&str; 4] = ["$set", "$append", "$remove_where", "$replace_at"];

/// `Some((name, argument))` when `node` is a directive object.
pub(crate) fn directive_of(node: &Node) -> Option<(&Member, &Node)> {
    let members = node.members()?;
    if members.iter().any(|member| member.key.starts_with('$')) {
        let first = members.first()?;
        return Some((first, &first.value));
    }
    None
}

pub(crate) fn apply_patch(
    target: &mut Node,
    patch: &Node,
    pointer: &mut String,
    touched: &mut Vec<(String, Span, bool)>,
    work: &mut u64,
) -> Result<(), PatchFailure> {
    if let Some((member, argument)) = directive_of(patch) {
        let members = patch.members().map_or(0, <[Member]>::len);
        if members != 1 {
            return Err(failure(
                "a directive must be the only key of its object",
                "move the other keys into a separate object",
                patch.span,
            ));
        }
        return apply_directive(
            target,
            &member.key,
            member.key_span,
            argument,
            pointer,
            touched,
            work,
        );
    }
    match (&mut target.value, &patch.value) {
        (NodeValue::Object(members), NodeValue::Object(changes)) => {
            // Few changes: scan for each key. Many: build a key index once. Either
            // way the cost is charged, so repeated patches of a huge object hit
            // the work ceiling instead of running quadratically.
            let indexed = changes.len() > SMALL_PATCH;
            charge(
                work,
                if indexed {
                    members.len() + changes.len()
                } else {
                    members.len() * changes.len().max(1)
                },
                patch.span,
            )?;
            let mut positions: BTreeMap<String, usize> = if indexed {
                members
                    .iter()
                    .enumerate()
                    .map(|(position, member)| (member.key.clone(), position))
                    .collect()
            } else {
                BTreeMap::new()
            };
            let mut removed: Vec<usize> = Vec::new();
            for change in changes {
                let mark = pointer.len();
                pointer.push('/');
                pointer.push_str(&escape_pointer(&change.key));
                let found = if indexed {
                    positions.get(&change.key).copied()
                } else {
                    members.iter().position(|member| member.key == change.key)
                };
                if matches!(change.value.value, NodeValue::Null) {
                    if let Some(position) = found {
                        if indexed {
                            positions.remove(&change.key);
                        }
                        removed.push(position);
                    }
                    record(touched, work, pointer, change.value.span, true)?;
                } else if let Some(position) = found {
                    apply_patch(
                        &mut members[position].value,
                        &change.value,
                        pointer,
                        touched,
                        work,
                    )?;
                } else {
                    ensure_plain(&change.value)?;
                    if indexed {
                        positions.insert(change.key.clone(), members.len());
                    }
                    members.push(Member {
                        key: change.key.clone(),
                        key_span: change.key_span,
                        value: change.value.clone(),
                    });
                    record(touched, work, pointer, change.value.span, false)?;
                }
                pointer.truncate(mark);
            }
            if !removed.is_empty() {
                removed.sort_unstable();
                let mut next = 0;
                let mut position = 0;
                members.retain(|_| {
                    let keep = removed.get(next) != Some(&position);
                    if !keep {
                        next += 1;
                    }
                    position += 1;
                    keep
                });
            }
            Ok(())
        }
        _ => {
            ensure_plain(patch)?;
            *target = patch.clone();
            record(touched, work, pointer, patch.span, true)?;
            Ok(())
        }
    }
}

fn apply_directive(
    target: &mut Node,
    name: &str,
    name_span: Span,
    argument: &Node,
    pointer: &str,
    touched: &mut Vec<(String, Span, bool)>,
    work: &mut u64,
) -> Result<(), PatchFailure> {
    let target_type = target.type_name();
    let need_list = |target: &mut Node| -> Result<(), PatchFailure> {
        if target.items().is_some() {
            Ok(())
        } else {
            Err(failure(
                format!("`{name}` needs a list, but the target is {target_type}"),
                "patch a list field, or use `$set` to replace the value",
                name_span,
            ))
        }
    };
    match name {
        "$set" => {
            ensure_plain(argument)?;
            *target = argument.clone();
        }
        "$append" => {
            need_list(target)?;
            let Some(items) = argument.items() else {
                return Err(failure(
                    "`$append` takes an array",
                    "write `{\"$append\": [ ... ]}`",
                    argument.span,
                ));
            };
            charge(work, items.len(), argument.span)?;
            for item in items {
                ensure_plain(item)?;
            }
            if let NodeValue::Array(list) = &mut target.value {
                list.extend(items.iter().cloned());
            }
        }
        "$remove_where" => {
            need_list(target)?;
            let criteria = argument.members();
            if criteria.is_some_and(|criteria| criteria.len() > MAX_REMOVE_CRITERIA) {
                return Err(failure(
                    format!("`$remove_where` matches on at most {MAX_REMOVE_CRITERIA} fields"),
                    "narrow the criteria",
                    argument.span,
                ));
            }
            let list_len = target.items().map_or(0, <[Node]>::len);
            charge(
                work,
                list_len * criteria.map_or(1, <[Member]>::len).max(1),
                argument.span,
            )?;
            // Criterion values become plain JSON once, here; elements are compared
            // against them in place, node by node, and every node looked at is
            // charged. Copying element and criterion for each comparison made the
            // cost depend on the size of the criterion, not on the list.
            let fields: Option<Vec<(&str, serde_json::Value)>> = criteria.map(|criteria| {
                criteria
                    .iter()
                    .map(|criterion| (criterion.key.as_str(), criterion.value.to_json()))
                    .collect()
            });
            let whole = if fields.is_none() {
                Some(argument.to_json())
            } else {
                None
            };
            if let NodeValue::Array(list) = &mut target.value {
                let old = std::mem::take(list);
                let mut kept = Vec::with_capacity(old.len());
                for element in old {
                    let matched = match (&fields, &whole) {
                        (Some(fields), _) => match element.members() {
                            Some(members) => {
                                let mut all = true;
                                for (key, wanted) in fields {
                                    // Finding a field scans the element's members.
                                    charge(work, members.len(), argument.span)?;
                                    let equal = match element.get(key) {
                                        Some(value) => node_eq_value(value, wanted, work)?,
                                        None => false,
                                    };
                                    if !equal {
                                        all = false;
                                        break;
                                    }
                                }
                                all
                            }
                            None => false,
                        },
                        (None, Some(wanted)) => node_eq_value(&element, wanted, work)?,
                        (None, None) => false,
                    };
                    if !matched {
                        kept.push(element);
                    }
                }
                *list = kept;
            }
        }
        "$replace_at" => {
            need_list(target)?;
            let valid_keys = argument.members().is_some_and(|members| {
                members.len() == 2
                    && argument.get("index").is_some()
                    && argument.get("value").is_some()
            });
            if !valid_keys {
                return Err(failure(
                    "`$replace_at` takes an object with `index` and `value`",
                    "write `{\"$replace_at\": {\"index\": 0, \"value\": ...}}`",
                    argument.span,
                ));
            }
            let index = argument
                .get("index")
                .and_then(|node| match &node.value {
                    NodeValue::Number(number) => number.as_u64(),
                    _ => None,
                })
                .ok_or_else(|| {
                    failure(
                        "`index` must be a non-negative integer",
                        "use a whole number such as 0",
                        argument.span,
                    )
                })?;
            let value = argument
                .get("value")
                .ok_or_else(|| failure("missing `value`", "add a `value`", argument.span))?;
            ensure_plain(value)?;
            if let NodeValue::Array(list) = &mut target.value {
                let len = list.len();
                let slot = usize::try_from(index)
                    .ok()
                    .and_then(|index| list.get_mut(index));
                match slot {
                    Some(slot) => *slot = value.clone(),
                    None => {
                        return Err(failure(
                            format!(
                                "`$replace_at` index {index} is out of range for a list of {len}"
                            ),
                            "the index counts from 0",
                            argument.span,
                        ));
                    }
                }
            }
        }
        other => {
            let help = suggest_small(other, DIRECTIVES)
                .map(|near| format!("did you mean `{near}`?"))
                .unwrap_or_else(|| format!("directives: {}", DIRECTIVES.join(", ")));
            return Err(failure(
                format!("unknown directive `{other}`"),
                help,
                name_span,
            ));
        }
    }
    record(touched, work, pointer, name_span, name == "$set")?;
    Ok(())
}

/// Structural equality of a node and a plain JSON value, without copying either
/// (object key order does not matter). Every node visited is charged to `work`,
/// strings in proportion to their length.
fn node_eq_value(
    node: &Node,
    value: &serde_json::Value,
    work: &mut u64,
) -> Result<bool, PatchFailure> {
    use serde_json::Value;
    charge(work, 1, node.span)?;
    Ok(match (&node.value, value) {
        (NodeValue::Null, Value::Null) => true,
        (NodeValue::Bool(a), Value::Bool(b)) => a == b,
        (NodeValue::Number(a), Value::Number(b)) => a == b,
        (NodeValue::String(a), Value::String(b)) => {
            charge(work, a.len().min(b.len()) / 32, node.span)?;
            a == b
        }
        (NodeValue::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                return Ok(false);
            }
            for (left, right) in a.iter().zip(b) {
                if !node_eq_value(left, right, work)? {
                    return Ok(false);
                }
            }
            true
        }
        (NodeValue::Object(a), Value::Object(b)) => {
            if a.len() != b.len() {
                return Ok(false);
            }
            for member in a {
                let Some(right) = b.get(&member.key) else {
                    return Ok(false);
                };
                if !node_eq_value(&member.value, right, work)? {
                    return Ok(false);
                }
            }
            true
        }
        _ => false,
    })
}

/// Plain data may not contain directive keys: `$` keys only mean something at
/// the top of a patch value.
fn ensure_plain(node: &Node) -> Result<(), PatchFailure> {
    match &node.value {
        NodeValue::Object(members) => {
            for member in members {
                if member.key.starts_with('$') {
                    return Err(failure(
                        format!(
                            "`{}` cannot appear inside a value being inserted",
                            member.key
                        ),
                        "directives only work on fields that already exist in the target",
                        member.key_span,
                    ));
                }
                ensure_plain(&member.value)?;
            }
            Ok(())
        }
        NodeValue::Array(items) => items.iter().try_for_each(ensure_plain),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_finds_ancestors_equals_and_descendants_only() {
        let touch = Touch {
            layer: 0,
            span: Span::NONE,
        };
        let touched: BTreeMap<String, Touch> = ["/a", "/a/b", "/a/b/c", "/ab", "/a/c", "/x"]
            .into_iter()
            .map(|path| (path.to_string(), touch))
            .collect();
        let keys = |path: &str| -> Vec<&str> {
            let mut work = 1_000_000;
            let mut keys: Vec<&str> = overlapping(&touched, path, &mut work)
                .unwrap()
                .into_iter()
                .map(|(k, _)| k)
                .collect();
            keys.sort_unstable();
            keys
        };
        assert_eq!(keys("/a/b"), ["/a", "/a/b", "/a/b/c"]);
        assert_eq!(keys("/a"), ["/a", "/a/b", "/a/b/c", "/a/c"]);
        assert_eq!(keys("/a/b/c/d"), ["/a", "/a/b", "/a/b/c"]);
        assert_eq!(keys("/y"), Vec::<&str>::new());

        // Looking at descendants costs work, and the work runs out.
        let mut work = 3;
        assert!(overlapping(&touched, "/a", &mut work).is_err());

        // Replacing a subtree forgets what was recorded inside it, not its
        // siblings or the path itself.
        let mut forgetful = touched.clone();
        forget_descendants(&mut forgetful, "/a");
        let left: Vec<&str> = forgetful.keys().map(String::as_str).collect();
        assert_eq!(left, ["/a", "/ab", "/x"]);
    }
}
