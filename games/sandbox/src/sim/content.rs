//! Content of the sandbox: the kinds of definitions, their schemas, and the
//! compiled runtime the systems read.
//!
//! Three kinds exist (ADR-016, ADR-017):
//!
//! - `country`: a country and where it starts;
//! - `modifier`: a contribution to every country's tax efficiency, with an
//!   optional condition (the sandbox's one modifier key);
//! - `event`: a monthly chance of something happening to a country, with a
//!   trigger and effects written in the rule language.
//!
//! Systems are plain function pointers, so they cannot capture the compiled
//! content. The content is compiled into a [`Runtime`] once, kept in a
//! process-wide registry under a key derived from the content fingerprint, and
//! the world's `setup` row names the key. Two worlds built from the same content
//! share one runtime; one process can hold many.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::{Arc, Mutex, PoisonError};

use parva_content::{
    ConditionExpr, ContentCompiler, ContentDb, EffectList, KindRegistry, NumberExpr, SchemaError,
    TextKey,
};
use parva_det::Fx;
use parva_rules::{
    ColumnRef, EffectProgram, Modifier, ModifierKey, ModifierSet, ModifierSource, ModifierTarget,
    PlannedWrite, Program, Schema, SchemaError as RulesSchemaError, Value, WriteOp,
};
use parva_sim::{ApplyCtx, Reflect, SystemError};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use super::tables::{CountryId, CountryTable, ProvinceId, ProvinceTable, SetupId, SetupTable};
use super::view::View;
use super::{MAX_DEVELOPMENT, MAX_STABILITY, MAX_TAX_RATE};

/// The kind of country definitions.
pub const KIND_COUNTRY: &str = "country";
/// The kind of tax-efficiency modifier definitions.
pub const KIND_MODIFIER: &str = "modifier";
/// The kind of event definitions.
pub const KIND_EVENT: &str = "event";

/// The one modifier key of the sandbox: the share added to what a country's tax
/// base yields, `0.1` meaning ten percent more.
pub const TAX_EFFICIENCY: ModifierKey = ModifierKey(0);

/// [`ModifierSource::kind`] of a modifier defined in content; its `id` is the
/// definition's dense index.
pub const SOURCE_CONTENT_MODIFIER: u32 = 1;

/// A country definition (kind `country`).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CountryDef {
    /// Localisation key of the name.
    pub name: TextKey,
    /// Key of the capital province on the map.
    pub capital: String,
    /// Starting treasury.
    pub treasury: i64,
    /// Starting tax rate in thousandths (`200` is 0.2).
    pub tax_permille: u32,
    /// Armies the country starts with, all in the capital.
    pub armies: u32,
    /// Strength of each starting army.
    pub army_strength: u32,
    /// Whether the AI plays the country.
    pub ai: bool,
}

/// A modifier definition (kind `modifier`).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModifierDef {
    /// Localisation key of the name.
    pub name: TextKey,
    /// How much it adds to the tax efficiency of the country it applies to.
    pub amount: NumberExpr,
    /// When it applies; always, when absent.
    #[serde(default)]
    pub when: Option<ConditionExpr>,
}

/// An event definition (kind `event`).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventDef {
    /// Localisation key of the title.
    pub title: TextKey,
    /// Who it can happen to.
    pub trigger: ConditionExpr,
    /// Monthly chance in thousandths while the trigger holds.
    pub chance_permille: u32,
    /// Days between the draw and the effects.
    pub delay_days: u32,
    /// What it does.
    pub effects: EffectList,
}

/// JSON Schema of a `country` definition.
fn country_schema() -> Json {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "CountryDef",
        "description": "A country and where it starts.",
        "type": "object",
        "additionalProperties": false,
        "required": ["name", "capital", "treasury", "tax_permille", "armies", "army_strength", "ai"],
        "properties": {
            "name": { "type": "string", "x-parva-text-key": true },
            "capital": { "type": "string", "minLength": 1, "maxLength": 128,
                "description": "Key of the capital province on the map." },
            "treasury": { "type": "integer", "minimum": -1_000_000, "maximum": 1_000_000 },
            "tax_permille": { "type": "integer", "minimum": 0, "maximum": 600 },
            "armies": { "type": "integer", "minimum": 0, "maximum": 8 },
            "army_strength": { "type": "integer", "minimum": 1, "maximum": 100 },
            "ai": { "type": "boolean" }
        }
    })
}

/// JSON Schema of a `modifier` definition.
fn modifier_schema() -> Json {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "ModifierDef",
        "description": "A contribution to the tax efficiency of every country it applies to.",
        "type": "object",
        "additionalProperties": false,
        "required": ["name", "amount"],
        "properties": {
            "name": { "type": "string", "x-parva-text-key": true },
            "amount": { "type": "string", "x-parva-expr": "number" },
            "when": { "type": "string", "x-parva-expr": "condition" }
        }
    })
}

/// JSON Schema of an `event` definition.
fn event_schema() -> Json {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "EventDef",
        "description": "Something that can happen to a country each month.",
        "type": "object",
        "additionalProperties": false,
        "required": ["title", "trigger", "chance_permille", "delay_days", "effects"],
        "properties": {
            "title": { "type": "string", "x-parva-text-key": true },
            "trigger": { "type": "string", "x-parva-expr": "condition" },
            "chance_permille": { "type": "integer", "minimum": 1, "maximum": 1000 },
            "delay_days": { "type": "integer", "minimum": 0, "maximum": 365 },
            "effects": {
                "type": "array",
                "x-parva-effects": true,
                "items": { "$ref": "#/$defs/EffectDef" }
            }
        },
        "$defs": {
            "EffectDef": {
                "oneOf": [
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["op", "target", "value"],
                        "properties": {
                            "op": { "const": "set" },
                            "target": { "type": "string" },
                            "value": { "type": "string" }
                        }
                    },
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["op", "target", "value"],
                        "properties": {
                            "op": { "const": "add" },
                            "target": { "type": "string" },
                            "value": { "type": "string" }
                        }
                    },
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["op", "condition", "then"],
                        "properties": {
                            "op": { "const": "if" },
                            "condition": { "type": "string" },
                            "then": { "type": "array", "items": { "$ref": "#/$defs/EffectDef" } },
                            "otherwise": { "type": "array", "items": { "$ref": "#/$defs/EffectDef" } }
                        }
                    }
                ]
            }
        }
    })
}

/// The kinds of the sandbox, in the order their definitions are numbered.
///
/// # Errors
///
/// Fails if a schema does not compile (a bug in this file).
pub fn kinds() -> Result<KindRegistry, SchemaError> {
    KindRegistry::new()
        .register_schema(KIND_COUNTRY, country_schema())?
        .register_schema(KIND_MODIFIER, modifier_schema())?
        .register_schema(KIND_EVENT, event_schema())
}

/// The tables and scopes expressions are checked against: `actor` is a country.
///
/// # Errors
///
/// Fails if the tables do not form a valid schema (a bug in this file).
pub fn rules_schema() -> Result<Schema, RulesSchemaError> {
    Schema::new(&[ProvinceTable::table_meta(), CountryTable::table_meta()])?
        .with_scope("actor", "country")
}

/// A content compiler for the sandbox.
///
/// # Errors
///
/// Fails if the kinds or the rule schema cannot be built.
pub fn compiler() -> Result<ContentCompiler, Box<dyn std::error::Error + Send + Sync>> {
    Ok(ContentCompiler::new(kinds()?, rules_schema()?)?)
}

/// Why content that passed validation cannot drive the simulation.
#[derive(Debug, thiserror::Error)]
pub enum ContentSetupError {
    /// A definition does not parse as its type (the schema and the type disagree).
    #[error("{kind} `{id}` does not parse: {source}")]
    Parse {
        /// Kind of the definition.
        kind: &'static str,
        /// Its id.
        id: String,
        /// The parse error.
        source: serde_json::Error,
    },
    /// A compiled program the definition must have is missing.
    #[error("{kind} `{id}` has no compiled `{pointer}`")]
    MissingProgram {
        /// Kind of the definition.
        kind: &'static str,
        /// Its id.
        id: String,
        /// Where the program should be.
        pointer: &'static str,
    },
    /// An event writes a column the simulation does not let content write.
    #[error("event `{id}` writes `{column}`, which content cannot write")]
    UnwritableColumn {
        /// The event.
        id: String,
        /// The column.
        column: ColumnRef,
    },
    /// A modifier could not be built.
    #[error("modifier `{id}`: {source}")]
    Modifier {
        /// The modifier.
        id: String,
        /// Why.
        source: parva_rules::ModifierError,
    },
    /// The content has no kind the simulation needs (the content is not the sandbox's).
    #[error("the content has no `{0}` kind")]
    MissingKind(&'static str),
    /// The rule schema could not be built (a bug in this module).
    #[error("the rule schema is invalid: {0}")]
    Schema(#[from] RulesSchemaError),
}

/// An event, compiled.
#[derive(Clone, Debug)]
pub struct EventRule {
    /// The definition's id.
    pub id: String,
    /// Monthly chance in thousandths.
    pub chance_permille: u32,
    /// Days between the draw and the effects.
    pub delay_days: u32,
    /// Who it can happen to.
    pub trigger: Program,
    /// What it does.
    pub effects: EffectProgram,
}

/// What the systems need of the content, ready to use.
#[derive(Debug)]
pub struct Runtime {
    /// Events, in definition order.
    pub events: Vec<EventRule>,
    /// Tax-efficiency modifiers of every country.
    pub modifiers: ModifierSet,
    /// Index of the `actor` scope in the rule schema.
    pub actor_scope: usize,
}

/// Columns content may write.
pub fn is_writable(column: ColumnRef) -> bool {
    matches!(
        (column.table, column.column),
        ("country", "treasury" | "tax_rate" | "stability")
            | ("province", "development" | "population")
    )
}

impl Runtime {
    /// Compiles what the systems need out of `db`.
    ///
    /// # Errors
    ///
    /// Fails when a definition does not parse, a program is missing, or an
    /// event writes a column content may not write.
    pub fn build(db: &ContentDb) -> Result<Runtime, ContentSetupError> {
        let schema = rules_schema()?;
        let actor_scope = schema
            .scope_index("actor")
            .ok_or(ContentSetupError::MissingKind(KIND_COUNTRY))?;
        let countries = db
            .kind(KIND_COUNTRY)
            .ok_or(ContentSetupError::MissingKind(KIND_COUNTRY))?;
        let country_count = u32::try_from(countries.len()).unwrap_or(u32::MAX);

        let mut modifiers = ModifierSet::new();
        if let Some(kind) = db.kind(KIND_MODIFIER) {
            for (index, definition) in kind.iter().enumerate() {
                let id = definition.id().to_owned();
                let parsed: ModifierDef =
                    definition
                        .parse()
                        .map_err(|source| ContentSetupError::Parse {
                            kind: KIND_MODIFIER,
                            id: id.clone(),
                            source,
                        })?;
                let amount = definition.expr("/amount").cloned().ok_or_else(|| {
                    ContentSetupError::MissingProgram {
                        kind: KIND_MODIFIER,
                        id: id.clone(),
                        pointer: "/amount",
                    }
                })?;
                let source = ModifierSource {
                    kind: SOURCE_CONTENT_MODIFIER,
                    id: u32::try_from(index).unwrap_or(u32::MAX),
                };
                let mut modifier = Modifier::computed(source, amount).map_err(|source| {
                    ContentSetupError::Modifier {
                        id: id.clone(),
                        source,
                    }
                })?;
                if parsed.when.is_some() {
                    let condition = definition.expr("/when").cloned().ok_or_else(|| {
                        ContentSetupError::MissingProgram {
                            kind: KIND_MODIFIER,
                            id: id.clone(),
                            pointer: "/when",
                        }
                    })?;
                    modifier =
                        modifier
                            .when(condition)
                            .map_err(|source| ContentSetupError::Modifier {
                                id: id.clone(),
                                source,
                            })?;
                }
                for row in 0..country_count {
                    modifiers.add(
                        ModifierTarget {
                            table: "country",
                            row,
                        },
                        TAX_EFFICIENCY,
                        modifier.clone(),
                    );
                }
            }
        }

        let mut events = Vec::new();
        if let Some(kind) = db.kind(KIND_EVENT) {
            for definition in kind.iter() {
                let id = definition.id().to_owned();
                let parsed: EventDef =
                    definition
                        .parse()
                        .map_err(|source| ContentSetupError::Parse {
                            kind: KIND_EVENT,
                            id: id.clone(),
                            source,
                        })?;
                let trigger = definition.expr("/trigger").cloned().ok_or_else(|| {
                    ContentSetupError::MissingProgram {
                        kind: KIND_EVENT,
                        id: id.clone(),
                        pointer: "/trigger",
                    }
                })?;
                let effects = definition.effects("/effects").cloned().ok_or_else(|| {
                    ContentSetupError::MissingProgram {
                        kind: KIND_EVENT,
                        id: id.clone(),
                        pointer: "/effects",
                    }
                })?;
                if let Some(column) = effects
                    .write_set()
                    .iter()
                    .find(|column| !is_writable(**column))
                {
                    return Err(ContentSetupError::UnwritableColumn {
                        id,
                        column: *column,
                    });
                }
                events.push(EventRule {
                    id,
                    chance_permille: parsed.chance_permille,
                    delay_days: parsed.delay_days,
                    trigger,
                    effects,
                });
            }
        }
        Ok(Runtime {
            events,
            modifiers,
            actor_scope,
        })
    }
}

/// The registry key of `db`: the first eight bytes of its fingerprint.
pub fn content_key(db: &ContentDb) -> u64 {
    let fingerprint = db.fingerprint();
    let bytes = fingerprint.as_bytes();
    let mut head = [0u8; 8];
    head.copy_from_slice(&bytes[..8]);
    u64::from_le_bytes(head)
}

/// Process-wide registry of compiled runtimes, one per content fingerprint. It is
/// never emptied: fine for the CLI and the tests, but a client that hot-reloads
/// content would leak one runtime per edit and needs eviction first.
static RUNTIMES: Mutex<BTreeMap<u64, Arc<Runtime>>> = Mutex::new(BTreeMap::new());

/// Compiles the runtime of `db` (once per fingerprint) and returns its key.
///
/// # Errors
///
/// As [`Runtime::build`].
pub fn register(db: &ContentDb) -> Result<u64, ContentSetupError> {
    let key = content_key(db);
    let mut runtimes = RUNTIMES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Entry::Vacant(slot) = runtimes.entry(key) {
        slot.insert(Arc::new(Runtime::build(db)?));
    }
    Ok(key)
}

/// The runtime registered under `key`.
pub fn runtime(key: u64) -> Option<Arc<Runtime>> {
    RUNTIMES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .cloned()
}

/// Applies the writes an effect list planned, clamping what a rule could push out
/// of its range.
///
/// # Errors
///
/// Fails when a write names a column content may not write (the runtime refuses
/// such content when it is built, so this signals a bug).
pub fn apply_writes(ctx: &mut ApplyCtx<'_>, writes: &[PlannedWrite]) -> Result<(), SystemError> {
    for write in writes {
        apply_write(ctx, write)?;
    }
    Ok(())
}

fn combine(op: WriteOp, current: Fx, value: Value) -> Fx {
    let value = value.fx();
    match op {
        WriteOp::Set => value,
        WriteOp::Add => current + value,
    }
}

fn apply_write(ctx: &mut ApplyCtx<'_>, write: &PlannedWrite) -> Result<(), SystemError> {
    match (write.column.table, write.column.column) {
        ("country", column @ ("treasury" | "tax_rate" | "stability")) => {
            let id = CountryId::new(write.row, 0);
            let countries = ctx.table_mut::<CountryTable>()?;
            match column {
                "treasury" => {
                    if let Some(current) = countries.get_treasury(id) {
                        countries.set_treasury(id, combine(write.op, current, write.value));
                    }
                }
                "tax_rate" => {
                    if let Some(current) = countries.get_tax_rate(id) {
                        let next = combine(write.op, current, write.value)
                            .max(Fx::ZERO)
                            .min(MAX_TAX_RATE);
                        countries.set_tax_rate(id, next);
                    }
                }
                _ => {
                    if let Some(current) = countries.get_stability(id) {
                        let next = combine(write.op, current, write.value)
                            .max(Fx::ZERO)
                            .min(MAX_STABILITY);
                        countries.set_stability(id, next);
                    }
                }
            }
            Ok(())
        }
        ("province", column @ ("development" | "population")) => {
            let id = ProvinceId::new(write.row, 0);
            let provinces = ctx.table_mut::<ProvinceTable>()?;
            if column == "development" {
                if let Some(current) = provinces.get_development(id) {
                    let next = combine(write.op, current, write.value)
                        .max(Fx::ZERO)
                        .min(MAX_DEVELOPMENT);
                    provinces.set_development(id, next);
                }
            } else if let Some(current) = provinces.get_population(id) {
                let next = combine(write.op, current, write.value).max(Fx::ZERO);
                provinces.set_population(id, next);
            }
            Ok(())
        }
        _ => Err(SystemError::Failed(format!(
            "content cannot write `{}`",
            write.column
        ))),
    }
}

/// The compiled content of the world `view` looks at.
///
/// # Errors
///
/// Fails when the world has no `setup` row or no runtime was registered for its
/// key (the world was built or loaded without registering its content).
pub fn runtime_of<V: View + ?Sized>(view: &V) -> Result<Arc<Runtime>, SystemError> {
    let setup = view.table::<SetupTable>()?;
    let key = setup
        .get_content_key(SetupId::new(0, 0))
        .ok_or_else(|| SystemError::Failed("the world has no setup row".to_owned()))?;
    runtime(key).ok_or_else(|| {
        SystemError::Failed(format!("no content is registered under key {key:#018x}"))
    })
}
