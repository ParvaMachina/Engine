//! Self-describing schemas: what each field of a kind is.
//!
//! The JSON Schema of a kind already carries the doc comments of its Rust type
//! as `description`. [`KindRegistry::describe`] reads them back as a flat,
//! ordered list of fields (what it is called, what type it has, whether it is
//! required, what it means, what the loader does with it), the form a
//! reference page, an editor hover or an agent needs; [`KindDoc::to_markdown`]
//! renders it. [`KindRegistry::undocumented_fields`] lists the fields that have
//! no description, so a game can keep its content kinds fully documented in a
//! test.
//!
//! Field paths are JSON pointers in which `*` stands for any element of a list
//! or any value of a map: `/armies/*/name`.

use serde_json::Value;

use crate::schema::KindRegistry;
use crate::types::{ACYCLIC_KEYWORD, EFFECTS_KEYWORD, EXPR_KEYWORD, REF_KEYWORD, TEXT_KEY_KEYWORD};

/// What the loader does with a field beyond checking its shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldRole {
    /// Plain data.
    Plain,
    /// The id (or alias) of a definition of another kind.
    Reference {
        /// The kind referred to.
        kind: String,
        /// Whether following these references must never loop.
        acyclic: bool,
    },
    /// A `Bool` expression of the rule language.
    Condition,
    /// A number expression.
    Number,
    /// An expression of any type.
    Expression,
    /// A list of effects.
    Effects,
    /// A localisation key.
    TextKey,
}

impl FieldRole {
    /// A short name: `plain`, `reference`, `condition`, `number`, `expression`,
    /// `effects` or `text_key`.
    pub fn as_str(&self) -> &'static str {
        match self {
            FieldRole::Plain => "plain",
            FieldRole::Reference { .. } => "reference",
            FieldRole::Condition => "condition",
            FieldRole::Number => "number",
            FieldRole::Expression => "expression",
            FieldRole::Effects => "effects",
            FieldRole::TextKey => "text_key",
        }
    }
}

/// One field of a kind.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldDoc {
    /// JSON pointer to the field; `*` stands for any list element.
    pub path: String,
    /// The type in words: `string`, `integer`, `array<string>`, `object`,
    /// `string|null`, `enum`, ...
    pub ty: String,
    /// Whether the field must be present.
    pub required: bool,
    /// What the field means (the doc comment), if there is one.
    pub description: Option<String>,
    /// What the loader does with the field.
    pub role: FieldRole,
    /// The value used when the field is absent, if the schema says.
    pub default: Option<Value>,
    /// The values a field with a fixed set of values allows, in schema order.
    pub allowed: Vec<Value>,
}

/// One kind and its fields.
#[derive(Clone, Debug, PartialEq)]
pub struct KindDoc {
    /// The kind's name.
    pub kind: String,
    /// What the kind is (the doc comment of its type), if there is one.
    pub description: Option<String>,
    /// Its fields, sorted by path.
    pub fields: Vec<FieldDoc>,
}

impl KindDoc {
    /// The field at `path`.
    pub fn field(&self, path: &str) -> Option<&FieldDoc> {
        self.fields.iter().find(|field| field.path == path)
    }

    /// The paths of the fields without a description.
    pub fn undocumented(&self) -> Vec<&str> {
        self.fields
            .iter()
            .filter(|field| field.description.as_deref().is_none_or(str::is_empty))
            .map(|field| field.path.as_str())
            .collect()
    }

    /// A Markdown reference of the kind.
    pub fn to_markdown(&self) -> String {
        let mut out = format!("## `{}`\n", self.kind);
        if let Some(description) = &self.description {
            out.push('\n');
            out.push_str(description.trim());
            out.push('\n');
        }
        out.push_str("\n| Field | Type | Required | Description |\n|---|---|---|---|\n");
        for field in &self.fields {
            let mut notes = field.description.clone().unwrap_or_default();
            let notes_text = match &field.role {
                FieldRole::Plain => None,
                FieldRole::Reference { kind, acyclic } => Some(format!(
                    "reference to `{kind}`{}",
                    if *acyclic { ", must not loop" } else { "" }
                )),
                FieldRole::Condition => Some("condition expression".to_string()),
                FieldRole::Number => Some("number expression".to_string()),
                FieldRole::Expression => Some("expression".to_string()),
                FieldRole::Effects => Some("effect list".to_string()),
                FieldRole::TextKey => Some("localisation key".to_string()),
            };
            if let Some(text) = notes_text {
                if !notes.is_empty() {
                    notes.push(' ');
                }
                notes.push_str(&format!("({text})"));
            }
            if !field.allowed.is_empty() {
                let values: Vec<String> = field.allowed.iter().map(Value::to_string).collect();
                if !notes.is_empty() {
                    notes.push(' ');
                }
                notes.push_str(&format!("One of: {}.", values.join(", ")));
            }
            if let Some(default) = &field.default {
                if !notes.is_empty() {
                    notes.push(' ');
                }
                notes.push_str(&format!("Default: {default}."));
            }
            out.push_str(&format!(
                "| `{}` | {} | {} | {} |\n",
                field.path,
                field.ty.replace('|', "\\|"),
                if field.required { "yes" } else { "no" },
                notes.replace('\n', " ").replace('|', "\\|")
            ));
        }
        out
    }

    /// The documentation for tools.
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "kind": self.kind,
            "description": self.description,
            "fields": self.fields.iter().map(|field| serde_json::json!({
                "path": field.path,
                "type": field.ty,
                "required": field.required,
                "description": field.description,
                "role": field.role.as_str(),
                "references": match &field.role {
                    FieldRole::Reference { kind, .. } => Value::String(kind.clone()),
                    _ => Value::Null,
                },
                "default": field.default,
                "allowed": field.allowed,
            })).collect::<Vec<_>>(),
        })
    }
}

impl KindRegistry {
    /// The documented fields of kind `name`, from its schema.
    pub fn describe(&self, name: &str) -> Option<KindDoc> {
        let root = self.schema_of(name)?;
        let mut fields = Vec::new();
        let mut walker = Walker {
            root,
            fields: &mut fields,
            trail: Vec::new(),
        };
        walker.object_fields(root, "", true, 0);
        fields.sort_by(|a, b| a.path.cmp(&b.path));
        Some(KindDoc {
            kind: name.to_string(),
            description: text_of(root, "description"),
            fields,
        })
    }

    /// The documentation of every kind, in registration order.
    pub fn describe_all(&self) -> Vec<KindDoc> {
        self.names()
            .filter_map(|name| self.describe(name))
            .collect()
    }

    /// The paths of the fields of kind `name` that have no description; empty for
    /// an unknown kind.
    pub fn undocumented_fields(&self, name: &str) -> Vec<String> {
        self.describe(name)
            .map(|doc| doc.undocumented().into_iter().map(str::to_string).collect())
            .unwrap_or_default()
    }
}

const MAX_DEPTH: usize = 12;
const MAX_HOPS: usize = 16;

struct Walker<'a> {
    root: &'a Value,
    fields: &'a mut Vec<FieldDoc>,
    /// `$ref` targets being expanded, so a recursive type stops.
    trail: Vec<String>,
}

impl<'a> Walker<'a> {
    /// The schema a local `$ref` of `schema` names.
    fn follow(&self, schema: &'a Value) -> Option<(&'a Value, String)> {
        let mut current = schema;
        let mut last = None;
        for _ in 0..MAX_HOPS {
            let reference = current.as_object()?.get("$ref")?.as_str()?;
            let path = reference.strip_prefix('#')?;
            let target = if path.is_empty() {
                self.root
            } else {
                self.root.pointer(path)?
            };
            last = Some((target, reference.to_string()));
            current = target;
            if current
                .as_object()
                .is_none_or(|object| !object.contains_key("$ref"))
            {
                break;
            }
        }
        last
    }

    /// `schema` and what it pulls in by `$ref`, `allOf`, `anyOf` and `oneOf`.
    /// The flag says the schema is one alternative of a choice.
    fn expand(
        &self,
        schema: &'a Value,
        choice: bool,
        out: &mut Vec<(&'a Value, bool)>,
        depth: usize,
    ) {
        if depth > MAX_HOPS {
            return;
        }
        out.push((schema, choice));
        if let Some((target, _)) = self.follow(schema) {
            self.expand(target, choice, out, depth + 1);
        }
        if let Some(object) = schema.as_object() {
            for (keyword, alternative) in [("allOf", false), ("anyOf", true), ("oneOf", true)] {
                if let Some(Value::Array(branches)) = object.get(keyword) {
                    for branch in branches {
                        self.expand(branch, choice || alternative, out, depth + 1);
                    }
                }
            }
        }
    }

    fn describe_type(&self, schema: &'a Value, depth: usize) -> String {
        if depth > MAX_HOPS {
            return "any".to_string();
        }
        let Some(object) = schema.as_object() else {
            return "any".to_string();
        };
        if let Some((target, _)) = self.follow(schema)
            && !object.contains_key("type")
            && !object.contains_key("enum")
        {
            return self.describe_type(target, depth + 1);
        }
        if object.contains_key("enum") || object.contains_key("const") {
            return match object.get("type") {
                Some(Value::String(name)) => format!("enum ({name})"),
                _ => "enum".to_string(),
            };
        }
        for keyword in ["anyOf", "oneOf"] {
            if let Some(Value::Array(branches)) = object.get(keyword) {
                let mut names: Vec<String> = Vec::new();
                for branch in branches {
                    let name = self.describe_type(branch, depth + 1);
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                // `Option<T>` is `T|null`; put the null last.
                names.sort_by_key(|name| name == "null");
                return names.join("|");
            }
        }
        match object.get("type") {
            Some(Value::String(name)) if name == "array" => match object.get("items") {
                Some(items) if items.is_object() => {
                    format!("array<{}>", self.describe_type(items, depth + 1))
                }
                _ => "array".to_string(),
            },
            Some(Value::String(name)) => name.clone(),
            Some(Value::Array(names)) => names
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("|"),
            _ => "any".to_string(),
        }
    }

    fn role_of(&self, schemas: &[(&'a Value, bool)]) -> FieldRole {
        for (schema, _) in schemas {
            let Some(object) = schema.as_object() else {
                continue;
            };
            if let Some(Value::String(kind)) = object.get(REF_KEYWORD) {
                return FieldRole::Reference {
                    kind: kind.clone(),
                    acyclic: object.get(ACYCLIC_KEYWORD) == Some(&Value::Bool(true)),
                };
            }
            if let Some(Value::String(mode)) = object.get(EXPR_KEYWORD) {
                return match mode.as_str() {
                    "condition" => FieldRole::Condition,
                    "number" => FieldRole::Number,
                    _ => FieldRole::Expression,
                };
            }
            if object.get(EFFECTS_KEYWORD) == Some(&Value::Bool(true)) {
                return FieldRole::Effects;
            }
            if object.get(TEXT_KEY_KEYWORD) == Some(&Value::Bool(true)) {
                return FieldRole::TextKey;
            }
        }
        FieldRole::Plain
    }

    /// Adds the properties of `schema` (and of what it pulls in) as fields below
    /// `prefix`. `required_context` is false inside a choice between variants.
    fn object_fields(
        &mut self,
        schema: &'a Value,
        prefix: &str,
        required_context: bool,
        depth: usize,
    ) {
        if depth > MAX_DEPTH {
            return;
        }
        let mut expanded = Vec::new();
        self.expand(schema, false, &mut expanded, 0);
        for (node, choice) in expanded {
            let Some(object) = node.as_object() else {
                continue;
            };
            let Some(Value::Object(properties)) = object.get("properties") else {
                continue;
            };
            let required: Vec<&str> = object
                .get("required")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            for (name, property) in properties {
                let path = format!("{prefix}/{}", crate::jsonc::escape_pointer(name));
                let is_required = required.contains(&name.as_str()) && required_context && !choice;
                self.field(property, path, is_required, depth);
            }
        }
    }

    fn field(&mut self, schema: &'a Value, path: String, required: bool, depth: usize) {
        let mut expanded = Vec::new();
        self.expand(schema, false, &mut expanded, 0);
        let description = expanded
            .iter()
            .find_map(|(node, _)| text_of(node, "description"));
        let default = expanded
            .iter()
            .find_map(|(node, _)| node.as_object()?.get("default").cloned());
        let mut allowed: Vec<Value> = Vec::new();
        for (node, _) in &expanded {
            let Some(object) = node.as_object() else {
                continue;
            };
            if let Some(Value::Array(options)) = object.get("enum") {
                allowed.extend(options.iter().cloned());
            }
            if let Some(value) = object.get("const") {
                allowed.push(value.clone());
            }
        }
        let mut seen = Vec::new();
        allowed.retain(|value| {
            if seen.contains(value) {
                false
            } else {
                seen.push(value.clone());
                true
            }
        });
        let role = self.role_of(&expanded);
        let ty = self.describe_type(schema, 0);
        match self
            .fields
            .iter_mut()
            .find(|existing| existing.path == path)
        {
            Some(existing) => {
                // The same field in another variant of a tagged enum.
                for value in allowed {
                    if !existing.allowed.contains(&value) {
                        existing.allowed.push(value);
                    }
                }
                if existing.description.is_none() {
                    existing.description = description;
                }
                existing.required = existing.required && required;
            }
            None => self.fields.push(FieldDoc {
                path: path.clone(),
                ty,
                required,
                description,
                role,
                default,
                allowed,
            }),
        }
        self.descend(schema, &path, depth);
    }

    /// The fields below a field: object properties, list elements.
    fn descend(&mut self, schema: &'a Value, path: &str, depth: usize) {
        if depth + 1 > MAX_DEPTH {
            return;
        }
        // A recursive type is expanded once per path.
        let marker = self.follow(schema).map(|(_, reference)| reference);
        if let Some(marker) = &marker {
            if self.trail.contains(marker) {
                return;
            }
            self.trail.push(marker.clone());
        }
        let mut expanded = Vec::new();
        self.expand(schema, false, &mut expanded, 0);
        let has_properties = expanded.iter().any(|(node, _)| {
            node.as_object()
                .is_some_and(|object| object.contains_key("properties"))
        });
        if has_properties {
            self.object_fields(schema, path, true, depth + 1);
        }
        for (node, _) in &expanded {
            let Some(object) = node.as_object() else {
                continue;
            };
            if let Some(items) = object.get("items").filter(|items| items.is_object()) {
                let element = format!("{path}/*");
                self.element(items, element, depth + 1);
            }
            if let Some(extra) = object
                .get("additionalProperties")
                .filter(|extra| extra.is_object())
            {
                let element = format!("{path}/*");
                self.element(extra, element, depth + 1);
            }
        }
        if marker.is_some() {
            self.trail.pop();
        }
    }

    /// A list element or map value: described as a field of its own.
    fn element(&mut self, schema: &'a Value, path: String, depth: usize) {
        self.field(schema, path, false, depth);
    }
}

fn text_of(node: &Value, key: &str) -> Option<String> {
    let text = node.as_object()?.get(key)?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}
