//! Kinds of definitions and their JSON Schemas.
//!
//! A *kind* (`event`, `technology`, `province`, ...) is registered with a Rust
//! type; the type's JSON Schema is generated with `schemars` (ADR-016) and every
//! definition of that kind is validated against it. [`KindRegistry::export`]
//! bundles all kinds into one schema of a whole content file, for editors and for
//! `parva schema`.
//!
//! The schema is the contract: the loader never looks at the Rust type again
//! after generating it, except to hand typed values back to the game
//! ([`Definition::parse`](crate::Definition::parse)). Field types in
//! [`types`](crate::types) mark references, expressions, effects and text keys.
//!
//! Kind types should use `#[serde(deny_unknown_fields)]`: schemars then emits
//! `additionalProperties: false` and a misspelt field becomes a
//! `content.unknown_field` diagnostic with a suggestion instead of being ignored.

use std::collections::BTreeMap;

use jsonschema::Validator;
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde_json::{Map, Value, json};

/// Why a kind could not be registered.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    /// Kind names are lowercase identifiers: `[a-z][a-z0-9_]*`, at most 64 bytes.
    #[error("`{0}` is not a valid kind name (use lowercase letters, digits and `_`)")]
    InvalidName(String),
    /// Two kinds share a name.
    #[error("kind `{0}` is registered twice")]
    DuplicateKind(String),
    /// The JSON Schema does not compile.
    #[error("the schema of kind `{kind}` is invalid: {message}")]
    InvalidSchema {
        /// The kind.
        kind: String,
        /// The compiler's message.
        message: String,
    },
    /// The schema does not describe objects; definitions are always objects.
    #[error("the schema of kind `{0}` must describe an object")]
    NotAnObject(String),
    /// A kind cannot hold events or recurring actions
    /// ([`ContentCompiler::with_events`](crate::ContentCompiler::with_events)).
    #[error("kind `{kind}` cannot hold events: {reason}")]
    EventKind {
        /// The kind named for events or recurring actions.
        kind: String,
        /// Why it cannot.
        reason: &'static str,
    },
    /// A reference field names a kind that is not registered.
    #[error("kind `{kind}` has a reference to kind `{target}`, which is not registered")]
    UnknownRefKind {
        /// The kind whose schema holds the reference.
        kind: String,
        /// The unregistered target.
        target: String,
    },
}

/// Whether `text` is a valid kind name, definition id or alias.
pub fn is_valid_identifier(text: &str, max_len: usize) -> bool {
    let mut chars = text.chars();
    text.len() <= max_len
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub(crate) struct Kind {
    pub(crate) name: String,
    pub(crate) schema: Value,
    pub(crate) validator: Validator,
}

/// The kinds of definitions a game declares, in registration order.
///
/// The order is part of the content identity: dense indices and the content
/// fingerprint follow it.
#[derive(Default)]
pub struct KindRegistry {
    kinds: Vec<Kind>,
}

impl std::fmt::Debug for KindRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.kinds.iter().map(|kind| kind.name.as_str()))
            .finish()
    }
}

impl KindRegistry {
    /// An empty registry.
    pub fn new() -> KindRegistry {
        KindRegistry::default()
    }

    /// Registers kind `name`, described by type `T`.
    ///
    /// # Errors
    ///
    /// Fails on an invalid or duplicate name or a schema that cannot be compiled.
    pub fn register<T: JsonSchema>(self, name: &str) -> Result<KindRegistry, SchemaError> {
        let generator = SchemaSettings::draft2020_12().into_generator();
        let schema = generator.into_root_schema_for::<T>();
        self.register_schema(name, schema.to_value())
    }

    /// Registers kind `name` with an explicit JSON Schema document.
    ///
    /// # Errors
    ///
    /// As [`register`](KindRegistry::register).
    pub fn register_schema(
        mut self,
        name: &str,
        schema: Value,
    ) -> Result<KindRegistry, SchemaError> {
        if !is_valid_identifier(name, crate::limits::MAX_ID_LEN) {
            return Err(SchemaError::InvalidName(name.to_string()));
        }
        if self.kinds.iter().any(|kind| kind.name == name) {
            return Err(SchemaError::DuplicateKind(name.to_string()));
        }
        if !describes_object(&schema) {
            return Err(SchemaError::NotAnObject(name.to_string()));
        }
        let validator =
            jsonschema::validator_for(&schema).map_err(|error| SchemaError::InvalidSchema {
                kind: name.to_string(),
                message: error.to_string(),
            })?;
        self.kinds.push(Kind {
            name: name.to_string(),
            schema,
            validator,
        });
        Ok(self)
    }

    /// Number of kinds.
    pub fn len(&self) -> usize {
        self.kinds.len()
    }

    /// Whether no kind is registered.
    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    /// Kind names in registration order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.kinds.iter().map(|kind| kind.name.as_str())
    }

    /// Registration index of kind `name`.
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.kinds.iter().position(|kind| kind.name == name)
    }

    /// The standalone JSON Schema of kind `name`.
    pub fn schema_of(&self, name: &str) -> Option<&Value> {
        self.kinds
            .iter()
            .find(|kind| kind.name == name)
            .map(|kind| &kind.schema)
    }

    /// Checks that every reference field of every kind names a registered kind.
    ///
    /// # Errors
    ///
    /// Reports the first dangling reference.
    pub fn check_refs(&self) -> Result<(), SchemaError> {
        for kind in &self.kinds {
            let mut targets = Vec::new();
            collect_ref_targets(&kind.schema, &mut targets);
            for target in targets {
                if self.index_of(&target).is_none() {
                    return Err(SchemaError::UnknownRefKind {
                        kind: kind.name.clone(),
                        target,
                    });
                }
            }
        }
        Ok(())
    }

    pub(crate) fn kind(&self, index: usize) -> Option<&Kind> {
        self.kinds.get(index)
    }

    /// One JSON Schema for a whole content file: `{"definitions": [...]}` where
    /// every operation is checked against the schema of its kind.
    ///
    /// The kind schemas are embedded under `$defs`; their type definitions are
    /// renamed `<kind>.<Type>` so kinds cannot clash.
    pub fn export(&self) -> Value {
        let mut defs = Map::new();
        let mut operations: Vec<Value> = Vec::new();
        for kind in &self.kinds {
            let (inner, root) = embed(&kind.name, &kind.schema);
            defs.insert(kind.name.clone(), root);
            defs.extend(inner);
            let data = json!({"$ref": format!("#/$defs/{}", escape_pointer(&kind.name))});
            let ids = json!({
                "kind": {"const": kind.name},
                "id": {"type": "string"},
            });
            let with = |extra: Value, required: &[&str]| {
                let mut properties = ids.as_object().cloned().unwrap_or_default();
                if let Value::Object(extra) = extra {
                    properties.extend(extra);
                }
                json!({
                    "type": "object",
                    "properties": properties,
                    "required": required,
                    "additionalProperties": false,
                })
            };
            let aliases = json!({"type": "array", "items": {"type": "string"}});
            operations.push(with(
                json!({"op": {"const": "add"}, "aliases": aliases, "data": data}),
                &["kind", "id", "data"],
            ));
            operations.push(with(
                json!({"op": {"const": "replace"}, "aliases": aliases, "data": data}),
                &["op", "kind", "id", "data"],
            ));
            operations.push(with(
                json!({"op": {"const": "patch"}, "patch": {"type": "object"}}),
                &["op", "kind", "id", "patch"],
            ));
            operations.push(with(
                json!({"op": {"const": "remove"}}),
                &["op", "kind", "id"],
            ));
        }
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "ParvaMachina content file",
            "type": "object",
            "properties": {
                "definitions": {
                    "type": "array",
                    "items": {"oneOf": operations},
                },
            },
            "required": ["definitions"],
            "additionalProperties": false,
            "$defs": Value::Object(defs),
        })
    }
}

fn collect_ref_targets(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            if let Some(Value::String(target)) = object.get(crate::types::REF_KEYWORD) {
                out.push(target.clone());
            }
            for child in object.values() {
                collect_ref_targets(child, out);
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_ref_targets(child, out);
            }
        }
        _ => {}
    }
}

fn describes_object(schema: &Value) -> bool {
    let Some(object) = schema.as_object() else {
        return false;
    };
    match object.get("type") {
        Some(Value::String(kind)) => kind == "object",
        Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind == "object"),
        // `oneOf`/`anyOf` roots (tagged enums) and `$ref` roots carry no `type`.
        _ => {
            object.contains_key("oneOf")
                || object.contains_key("anyOf")
                || object.contains_key("allOf")
                || object.contains_key("$ref")
                || object.contains_key("properties")
        }
    }
}

fn escape_pointer(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

/// Splits a standalone schema into its root and its `$defs` (renamed
/// `<kind>.<Type>`), rewriting every local `$ref` to match.
fn embed(kind: &str, schema: &Value) -> (Vec<(String, Value)>, Value) {
    let mut root = schema.clone();
    let mut inner = Vec::new();
    if let Value::Object(object) = &mut root {
        object.remove("$schema");
        if let Some(Value::Object(defs)) = object.remove("$defs") {
            for (name, value) in defs {
                inner.push((format!("{kind}.{name}"), value));
            }
        }
    }
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    for (name, _) in &inner {
        if let Some(short) = name.strip_prefix(&format!("{kind}.")) {
            names.insert(short.to_string(), name.clone());
        }
    }
    rewrite_refs(&mut root, kind, &names);
    for (_, value) in &mut inner {
        rewrite_refs(value, kind, &names);
    }
    (inner, root)
}

fn rewrite_refs(value: &mut Value, kind: &str, names: &BTreeMap<String, String>) {
    match value {
        Value::Object(object) => {
            if let Some(Value::String(reference)) = object.get_mut("$ref") {
                if let Some(short) = reference.strip_prefix("#/$defs/") {
                    if let Some(full) = names.get(short) {
                        *reference = format!("#/$defs/{}", escape_pointer(full));
                    }
                } else if reference == "#" {
                    *reference = format!("#/$defs/{}", escape_pointer(kind));
                }
            }
            for child in object.values_mut() {
                rewrite_refs(child, kind, names);
            }
        }
        Value::Array(items) => {
            for child in items {
                rewrite_refs(child, kind, names);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers() {
        assert!(is_valid_identifier("event", 64));
        assert!(is_valid_identifier("a_1", 64));
        assert!(!is_valid_identifier("1a", 64));
        assert!(!is_valid_identifier("A", 64));
        assert!(!is_valid_identifier("", 64));
        assert!(!is_valid_identifier("a-b", 64));
        assert!(!is_valid_identifier(&"a".repeat(65), 64));
    }
}
