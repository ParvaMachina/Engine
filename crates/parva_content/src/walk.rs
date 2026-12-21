//! Finds the annotated fields of a definition.
//!
//! The kind schema says which fields are references, expressions, effect lists
//! or text keys (the `x-parva-*` keywords of [`types`](crate::types)). This
//! module walks a schema and a *validated* instance in step and collects every
//! annotated value with its JSON pointer. It resolves local `$ref`s, follows
//! `allOf`, and for `anyOf`/`oneOf` descends only into the branches the instance
//! plausibly matches (type, `const` and `enum` checks), which is enough to pick
//! the variant of a tagged enum or the non-null side of an `Option`.
//!
//! Values that do not match their schema are skipped, never an error: validation
//! reports those.

use serde_json::{Map, Value};

use crate::limits::Limits;
use crate::types::{
    ACYCLIC_KEYWORD, EFFECTS_KEYWORD, EXPR_KEYWORD, REF_KEYWORD, TEXT_KEY_KEYWORD, TRIGGER_KEYWORD,
};

const MAX_DEPTH: usize = 256;
const MAX_REF_HOPS: usize = 32;

/// How an expression field is checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExprMode {
    /// Must be `Bool`.
    Condition,
    /// Must be a number.
    Number,
    /// Any type.
    Any,
}

/// A reference field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RefUse {
    pub(crate) pointer: String,
    pub(crate) kind: String,
    pub(crate) acyclic: bool,
    pub(crate) id: String,
}

/// An expression field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExprUse {
    pub(crate) pointer: String,
    pub(crate) mode: ExprMode,
    pub(crate) source: String,
}

/// An effect-list field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EffectsUse {
    pub(crate) pointer: String,
    pub(crate) value: Value,
}

/// A text-key field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TextKeyUse {
    pub(crate) pointer: String,
    pub(crate) key: String,
}

/// Everything annotated in one definition, ordered by pointer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Annotations {
    pub(crate) refs: Vec<RefUse>,
    pub(crate) exprs: Vec<ExprUse>,
    pub(crate) effects: Vec<EffectsUse>,
    pub(crate) text_keys: Vec<TextKeyUse>,
}

/// Collects the annotations of `instance` under `root` (a standalone schema).
///
/// Every annotation retains its pointer and value; `budget` is how many bytes of
/// those the caller still allows. When it runs out collection stops and the
/// second result is `false`, so a hostile definition cannot make this pass
/// allocate without bound.
pub(crate) fn collect(root: &Value, instance: &Value, budget: &mut u64) -> (Annotations, bool) {
    let mut walker = Walker {
        root,
        out: Annotations::default(),
        budget: *budget,
        exhausted: false,
    };
    let mut pointer = String::new();
    walker.visit(root, instance, &mut pointer, 0);
    let (walker_budget, walker_exhausted) = (walker.budget, walker.exhausted);
    let mut out = walker.out;
    out.refs.sort_by(|a, b| a.pointer.cmp(&b.pointer));
    out.refs.dedup_by(|a, b| a.pointer == b.pointer);
    out.exprs.sort_by(|a, b| a.pointer.cmp(&b.pointer));
    out.exprs.dedup_by(|a, b| a.pointer == b.pointer);
    out.effects.sort_by(|a, b| a.pointer.cmp(&b.pointer));
    out.effects.dedup_by(|a, b| a.pointer == b.pointer);
    out.text_keys.sort_by(|a, b| a.pointer.cmp(&b.pointer));
    out.text_keys.dedup_by(|a, b| a.pointer == b.pointer);
    *budget = walker_budget;
    (out, !walker_exhausted)
}

struct Walker<'a> {
    root: &'a Value,
    out: Annotations,
    /// Bytes of pointers and values annotations may still retain.
    budget: u64,
    exhausted: bool,
}

impl<'a> Walker<'a> {
    /// The schema a `$ref` of `object` points at, if it is a local pointer.
    fn follow(&self, object: &Map<String, Value>) -> Option<&'a Value> {
        let mut reference = object.get("$ref")?.as_str()?;
        let mut target: &'a Value;
        for _ in 0..MAX_REF_HOPS {
            let path = reference.strip_prefix('#')?;
            target = if path.is_empty() {
                self.root
            } else {
                self.root.pointer(path)?
            };
            match target.as_object().and_then(|next| next.get("$ref")) {
                // A target that is itself only a `$ref` resolves transitively.
                Some(Value::String(next)) if target.as_object().is_some_and(|o| o.len() == 1) => {
                    reference = next;
                }
                _ => return Some(target),
            }
        }
        None
    }

    /// Charges an annotation retaining `pointer` and `value_len` bytes.
    fn spend(&mut self, pointer: &str, value_len: usize) -> bool {
        let cost = (pointer.len() + value_len + 64) as u64;
        if self.budget < cost {
            self.exhausted = true;
            self.budget = 0;
            return false;
        }
        self.budget -= cost;
        true
    }

    fn annotate(&mut self, object: &Map<String, Value>, instance: &Value, pointer: &str) {
        if let (Some(Value::String(kind)), Value::String(id)) = (object.get(REF_KEYWORD), instance)
            && self.spend(pointer, id.len())
        {
            self.out.refs.push(RefUse {
                pointer: pointer.to_string(),
                kind: kind.clone(),
                acyclic: object.get(ACYCLIC_KEYWORD) == Some(&Value::Bool(true)),
                id: id.clone(),
            });
        }
        if let (Some(Value::String(mode)), Value::String(source)) =
            (object.get(EXPR_KEYWORD), instance)
            && self.spend(pointer, source.len())
        {
            let mode = match mode.as_str() {
                "condition" => ExprMode::Condition,
                "number" => ExprMode::Number,
                _ => ExprMode::Any,
            };
            self.out.exprs.push(ExprUse {
                pointer: pointer.to_string(),
                mode,
                source: source.clone(),
            });
        }
        if object.get(EFFECTS_KEYWORD) == Some(&Value::Bool(true))
            && instance.is_array()
            && self.spend(pointer, 0)
        {
            self.out.effects.push(EffectsUse {
                pointer: pointer.to_string(),
                value: instance.clone(),
            });
        }
        if let (Some(Value::Bool(true)), Value::String(key)) =
            (object.get(TEXT_KEY_KEYWORD), instance)
            && self.spend(pointer, key.len())
        {
            self.out.text_keys.push(TextKeyUse {
                pointer: pointer.to_string(),
                key: key.clone(),
            });
        }
    }

    fn visit(&mut self, schema: &'a Value, instance: &Value, pointer: &mut String, depth: usize) {
        if depth > MAX_DEPTH || self.exhausted {
            return;
        }
        let Some(object) = schema.as_object() else {
            return;
        };
        self.annotate(object, instance, pointer);
        if let Some(target) = self.follow(object) {
            self.visit(target, instance, pointer, depth + 1);
        }
        if let Some(Value::Array(branches)) = object.get("allOf") {
            for branch in branches {
                self.visit(branch, instance, pointer, depth + 1);
            }
        }
        for keyword in ["anyOf", "oneOf"] {
            if let Some(Value::Array(branches)) = object.get(keyword) {
                for branch in branches {
                    if self.matches(branch, instance, 0) {
                        self.visit(branch, instance, pointer, depth + 1);
                    }
                }
            }
        }
        match instance {
            Value::Object(map) => {
                let properties = object.get("properties").and_then(Value::as_object);
                let additional = object.get("additionalProperties").filter(|v| v.is_object());
                for (key, value) in map {
                    let child = properties.and_then(|p| p.get(key)).or(additional);
                    if let Some(child) = child {
                        let mark = pointer.len();
                        pointer.push('/');
                        pointer.push_str(&crate::jsonc::escape_pointer(key));
                        self.visit(child, value, pointer, depth + 1);
                        pointer.truncate(mark);
                    }
                }
            }
            Value::Array(items) => {
                let prefix = object.get("prefixItems").and_then(Value::as_array);
                let rest = object.get("items").filter(|v| v.is_object());
                for (index, item) in items.iter().enumerate() {
                    let child = prefix.and_then(|p| p.get(index)).or(rest);
                    if let Some(child) = child {
                        let mark = pointer.len();
                        pointer.push('/');
                        pointer.push_str(&index.to_string());
                        self.visit(child, item, pointer, depth + 1);
                        pointer.truncate(mark);
                    }
                }
            }
            _ => {}
        }
    }

    /// A cheap test of whether `instance` can be a value of `schema`: type,
    /// `const`, `enum`, and those checks on the properties it lists.
    fn matches(&self, schema: &Value, instance: &Value, depth: usize) -> bool {
        if depth > 16 {
            return true;
        }
        let Some(object) = schema.as_object() else {
            return schema.as_bool().unwrap_or(true);
        };
        if let Some(target) = self.follow(object)
            && !self.matches(target, instance, depth + 1)
        {
            return false;
        }
        if let Some(kind) = object.get("type")
            && !type_matches(kind, instance)
        {
            return false;
        }
        if let Some(expected) = object.get("const")
            && expected != instance
        {
            return false;
        }
        if let Some(Value::Array(options)) = object.get("enum")
            && !options.contains(instance)
        {
            return false;
        }
        if let (Some(Value::Object(properties)), Value::Object(map)) =
            (object.get("properties"), instance)
        {
            for (key, property) in properties {
                if let Some(value) = map.get(key)
                    && !self.matches(property, value, depth + 1)
                {
                    return false;
                }
            }
        }
        for keyword in ["anyOf", "oneOf"] {
            if let Some(Value::Array(branches)) = object.get(keyword)
                && !branches
                    .iter()
                    .any(|branch| self.matches(branch, instance, depth + 1))
            {
                return false;
            }
        }
        true
    }
}

fn type_matches(kind: &Value, instance: &Value) -> bool {
    match kind {
        Value::String(name) => single_type(name, instance),
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .any(|name| single_type(name, instance)),
        _ => true,
    }
}

fn single_type(name: &str, instance: &Value) -> bool {
    match name {
        "null" => instance.is_null(),
        "boolean" => instance.is_boolean(),
        "string" => instance.is_string(),
        "array" => instance.is_array(),
        "object" => instance.is_object(),
        "number" => instance.is_number(),
        "integer" => instance
            .as_number()
            .is_some_and(|number| number.is_i64() || number.is_u64()),
        _ => true,
    }
}

/// The property names the schema allows at `pointer` of `instance`, for
/// "did you mean" suggestions. Empty if the schema there has no `properties`.
pub(crate) fn properties_at(root: &Value, instance: &Value, pointer: &str) -> Vec<String> {
    let walker = Walker {
        root,
        out: Annotations::default(),
        budget: 0,
        exhausted: false,
    };
    let mut current: Vec<&Value> = Vec::new();
    walker.expand(root, instance, 0, &mut current);
    let mut value = instance;
    if let Some(rest) = pointer.strip_prefix('/') {
        for segment in rest.split('/') {
            let segment = segment.replace("~1", "/").replace("~0", "~");
            let child_value = match value {
                Value::Object(map) => map.get(&segment),
                Value::Array(items) => segment.parse::<usize>().ok().and_then(|i| items.get(i)),
                _ => None,
            };
            let Some(child_value) = child_value else {
                return Vec::new();
            };
            let mut next = Vec::new();
            for node in &current {
                let Some(object) = node.as_object() else {
                    continue;
                };
                let child = match value {
                    Value::Object(_) => object
                        .get("properties")
                        .and_then(Value::as_object)
                        .and_then(|p| p.get(&segment))
                        .or_else(|| object.get("additionalProperties").filter(|v| v.is_object())),
                    _ => segment
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| {
                            object
                                .get("prefixItems")
                                .and_then(Value::as_array)
                                .and_then(|p| p.get(i))
                        })
                        .or_else(|| object.get("items").filter(|v| v.is_object())),
                };
                if let Some(child) = child {
                    walker.expand(child, child_value, 0, &mut next);
                }
            }
            current = next;
            value = child_value;
        }
    }
    let mut names: Vec<String> = current
        .iter()
        .filter_map(|node| node.as_object()?.get("properties")?.as_object())
        .flat_map(|properties| properties.keys().cloned())
        .collect();
    names.sort();
    names.dedup();
    names
}

impl<'a> Walker<'a> {
    /// `schema` and everything it pulls in for `instance` (`$ref` targets,
    /// `allOf` members, matching `anyOf`/`oneOf` branches).
    fn expand(&self, schema: &'a Value, instance: &Value, depth: usize, out: &mut Vec<&'a Value>) {
        if depth > 32 {
            return;
        }
        out.push(schema);
        let Some(object) = schema.as_object() else {
            return;
        };
        if let Some(target) = self.follow(object) {
            self.expand(target, instance, depth + 1, out);
        }
        if let Some(Value::Array(branches)) = object.get("allOf") {
            for branch in branches {
                self.expand(branch, instance, depth + 1, out);
            }
        }
        for keyword in ["anyOf", "oneOf"] {
            if let Some(Value::Array(branches)) = object.get(keyword) {
                for branch in branches {
                    if self.matches(branch, instance, 0) {
                        self.expand(branch, instance, depth + 1, out);
                    }
                }
            }
        }
    }
}

// --- ceilings before the schema ---------------------------------------------------------

/// Most oversize trees reported for one definition.
const MAX_OVERSIZE_REPORTED: usize = 4;

/// Most schema nodes one definition's pre-check visits.
const MAX_GUARD_VISITS: usize = 4_000_000;

/// A trigger or effect list over a ceiling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Oversize {
    /// JSON pointer of the tree.
    pub(crate) pointer: String,
    /// What is wrong with it.
    pub(crate) message: String,
}

/// Which ceiling a tree broke.
enum Excess {
    Values,
    Depth,
}

/// Counts the JSON values of `root` (without keys), giving up as soon as there
/// are more than `cap`, or the nesting passes `max_depth`. Runs in time and memory
/// bounded by `cap`, however large `root` is.
fn measure(root: &Value, cap: usize, max_depth: usize) -> Result<usize, Excess> {
    let mut count = 0usize;
    let mut stack: Vec<(&Value, usize)> = vec![(root, 1)];
    while let Some((value, depth)) = stack.pop() {
        count += 1;
        if count > cap {
            return Err(Excess::Values);
        }
        if depth > max_depth {
            return Err(Excess::Depth);
        }
        let children = match value {
            Value::Array(items) => items.len(),
            Value::Object(map) => map.len(),
            _ => 0,
        };
        if count + stack.len() + children > cap {
            return Err(Excess::Values);
        }
        match value {
            Value::Array(items) => stack.extend(items.iter().map(|item| (item, depth + 1))),
            Value::Object(map) => stack.extend(map.values().map(|item| (item, depth + 1))),
            _ => {}
        }
    }
    Ok(count)
}

struct Guard<'a> {
    walker: Walker<'a>,
    limits: &'a Limits,
    /// Values all the trees of the definition may still hold together.
    left: usize,
    found: Vec<Oversize>,
    visits: usize,
}

impl<'a> Guard<'a> {
    fn visit(&mut self, schema: &'a Value, instance: &Value, pointer: &mut String, depth: usize) {
        if depth > MAX_DEPTH
            || self.found.len() >= MAX_OVERSIZE_REPORTED
            || self.visits >= MAX_GUARD_VISITS
        {
            return;
        }
        self.visits += 1;
        let Some(object) = schema.as_object() else {
            return;
        };
        let tree = if object.get(TRIGGER_KEYWORD) == Some(&Value::Bool(true)) {
            Some(("trigger", self.limits.max_trigger_values))
        } else if object.get(EFFECTS_KEYWORD) == Some(&Value::Bool(true)) && instance.is_array() {
            Some(("effect list", self.limits.max_effect_values))
        } else {
            None
        };
        if let Some((what, ceiling)) = tree {
            let cap = ceiling.min(self.left);
            match measure(instance, cap, self.limits.max_rule_depth) {
                Ok(count) => self.left -= count,
                Err(Excess::Depth) => self.found.push(Oversize {
                    pointer: pointer.clone(),
                    message: format!(
                        "this {what} is nested deeper than {} levels",
                        self.limits.max_rule_depth
                    ),
                }),
                Err(Excess::Values) => {
                    let together = cap < ceiling;
                    self.found.push(Oversize {
                        pointer: pointer.clone(),
                        message: if together {
                            format!(
                                "the triggers and effect lists of this definition together have more than {} values",
                                self.limits.max_rule_values
                            )
                        } else {
                            format!("this {what} has more than {ceiling} values")
                        },
                    });
                    if together {
                        // One diagnostic says it; the rest only add to the pile.
                        self.visits = MAX_GUARD_VISITS;
                    }
                }
            }
            return;
        }
        if let Some(target) = self.walker.follow(object) {
            self.visit(target, instance, pointer, depth + 1);
        }
        if let Some(Value::Array(branches)) = object.get("allOf") {
            for branch in branches {
                self.visit(branch, instance, pointer, depth + 1);
            }
        }
        for keyword in ["anyOf", "oneOf"] {
            if let Some(Value::Array(branches)) = object.get(keyword) {
                for branch in branches {
                    if self.walker.matches(branch, instance, 0) {
                        self.visit(branch, instance, pointer, depth + 1);
                    }
                }
            }
        }
        match instance {
            Value::Object(map) => {
                let properties = object.get("properties").and_then(Value::as_object);
                let additional = object.get("additionalProperties").filter(|v| v.is_object());
                for (key, value) in map {
                    let child = properties.and_then(|p| p.get(key)).or(additional);
                    if let Some(child) = child {
                        let mark = pointer.len();
                        pointer.push('/');
                        pointer.push_str(&crate::jsonc::escape_pointer(key));
                        self.visit(child, value, pointer, depth + 1);
                        pointer.truncate(mark);
                    }
                }
            }
            Value::Array(items) => {
                let prefix = object.get("prefixItems").and_then(Value::as_array);
                let rest = object.get("items").filter(|v| v.is_object());
                for (index, item) in items.iter().enumerate() {
                    let child = prefix.and_then(|p| p.get(index)).or(rest);
                    if let Some(child) = child {
                        let mark = pointer.len();
                        pointer.push('/');
                        pointer.push_str(&index.to_string());
                        self.visit(child, item, pointer, depth + 1);
                        pointer.truncate(mark);
                    }
                }
            }
            _ => {}
        }
    }
}

/// The triggers and effect lists of `instance` (found through the standalone
/// schema `root`, as [`collect`] finds them) that pass a ceiling of `limits`:
/// their size, their depth, or the size of all of them together.
///
/// Meant to run **before** the schema validation of the definition: the schema
/// check of a wrong tree keeps a copy of the offending subtree for every level of
/// nesting, so what it costs grows with size times depth, and a tree of a few
/// hundred kilobytes exhausted memory. The trees are never descended into here;
/// each is measured with a bounded count, so this costs time and memory in
/// proportion to the part of the definition outside them, and at most the
/// ceilings for each tree.
pub(crate) fn oversize(root: &Value, instance: &Value, limits: &Limits) -> Vec<Oversize> {
    let mut guard = Guard {
        walker: Walker {
            root,
            out: Annotations::default(),
            budget: 0,
            exhausted: false,
        },
        limits,
        left: limits.max_rule_values,
        found: Vec::new(),
        visits: 0,
    };
    let mut pointer = String::new();
    guard.visit(root, instance, &mut pointer, 0);
    guard.found
}
