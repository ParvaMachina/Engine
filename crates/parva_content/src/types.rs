//! Field types that give a content definition meaning beyond plain JSON.
//!
//! A game declares the shape of each kind of definition as a Rust type that
//! derives `serde::Deserialize` and `schemars::JsonSchema` (ADR-016); the JSON
//! Schema is generated from it. A few fields carry more than data and must be
//! checked or compiled by the loader. They are marked in the generated schema
//! with `x-parva-*` keywords, which the types below emit:
//!
//! | Rust type | Keyword | What the loader does |
//! |---|---|---|
//! | [`Ref<K>`] | `x-parva-ref` | the string must be the id (or alias) of a definition of kind `K`; resolved to a dense index |
//! | [`AcyclicRef<K>`] | `x-parva-ref` + `x-parva-acyclic` | as `Ref`, and following these links must never loop (`requires`, `parent`) |
//! | [`ConditionExpr`] | `x-parva-expr: condition` | compiled by `parva_rules` as a `Bool` expression |
//! | [`NumberExpr`] | `x-parva-expr: number` | compiled as a number expression |
//! | [`EffectList`] | `x-parva-effects` | compiled to an effect program with read and write sets |
//! | [`TextKey`] | `x-parva-text-key` | checked for shape; collected for the localisation tables (M2) |
//!
//! The same keywords can be put on any plain `String` field with
//! `#[schemars(extend("x-parva-ref" = "country"))]`; the types are a convenience
//! that also document the field in the Rust type.

use std::borrow::Cow;
use std::marker::PhantomData;

use parva_rules::EffectSpec;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

/// Schema keyword: the value is a reference to a definition of the named kind.
pub const REF_KEYWORD: &str = "x-parva-ref";
/// Schema keyword: references through this field must not form a cycle.
pub const ACYCLIC_KEYWORD: &str = "x-parva-acyclic";
/// Schema keyword: the value is an expression (`condition`, `number` or `any`).
pub const EXPR_KEYWORD: &str = "x-parva-expr";
/// Schema keyword: the value is an effect list.
pub const EFFECTS_KEYWORD: &str = "x-parva-effects";
/// Schema keyword: the value is a localisation key.
pub const TEXT_KEY_KEYWORD: &str = "x-parva-text-key";

/// Names a kind of definition at the type level, for [`RefTo`].
pub trait KindName {
    /// The kind's registered name.
    const NAME: &'static str;
}

/// A reference to a definition of kind `K` by id or alias.
///
/// `ACYCLIC` marks fields along which a cycle is an error; use the aliases
/// [`Ref`] and [`AcyclicRef`].
#[derive(Serialize, Deserialize)]
#[serde(transparent, bound = "")]
pub struct RefTo<K, const ACYCLIC: bool = false>(String, #[serde(skip)] PhantomData<fn() -> K>);

/// A reference to a definition of kind `K`.
pub type Ref<K> = RefTo<K, false>;
/// A reference that must not form a cycle.
pub type AcyclicRef<K> = RefTo<K, true>;

impl<K, const ACYCLIC: bool> RefTo<K, ACYCLIC> {
    /// A reference to `id`.
    pub fn new(id: impl Into<String>) -> Self {
        RefTo(id.into(), PhantomData)
    }

    /// The referenced id (or alias) as written in the content.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<K, const ACYCLIC: bool> Clone for RefTo<K, ACYCLIC> {
    fn clone(&self) -> Self {
        RefTo(self.0.clone(), PhantomData)
    }
}

impl<K, const ACYCLIC: bool> std::fmt::Debug for RefTo<K, ACYCLIC> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Ref").field(&self.0).finish()
    }
}

impl<K, const ACYCLIC: bool> PartialEq for RefTo<K, ACYCLIC> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<K, const ACYCLIC: bool> Eq for RefTo<K, ACYCLIC> {}

impl<K: KindName, const ACYCLIC: bool> JsonSchema for RefTo<K, ACYCLIC> {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Owned(format!("Ref_{}", K::NAME))
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Owned(format!("parva_content::RefTo<{}, {ACYCLIC}>", K::NAME))
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        let mut schema = json_schema!({
            "type": "string",
            "maxLength": crate::limits::MAX_ID_LEN,
            "x-parva-ref": K::NAME,
        });
        if ACYCLIC {
            schema.insert(ACYCLIC_KEYWORD.to_string(), true.into());
        }
        schema
    }
}

macro_rules! string_newtype {
    ($(#[$doc:meta])* $name:ident, $keyword:literal, $value:expr) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            /// The text as written in the content.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl JsonSchema for $name {
            fn inline_schema() -> bool {
                true
            }

            fn schema_name() -> Cow<'static, str> {
                Cow::Borrowed(stringify!($name))
            }

            fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type": "string",
                    $keyword: $value,
                })
            }
        }
    };
}

string_newtype!(
    /// A `Bool` expression of the rule language (a trigger or `limit`).
    ConditionExpr,
    "x-parva-expr",
    "condition"
);
string_newtype!(
    /// A number expression of the rule language.
    NumberExpr,
    "x-parva-expr",
    "number"
);
string_newtype!(
    /// A localisation key such as `event.famine.title`: dot-separated segments
    /// of lowercase letters, digits and `_`.
    TextKey,
    "x-parva-text-key",
    true
);

/// One effect, in content form. Mirrors [`EffectSpec`]; all expressions are
/// source text of the rule language.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum EffectDef {
    /// `target := value`.
    Set {
        /// Path of the column written, e.g. `province.owner.treasury`.
        target: String,
        /// Expression for the new value.
        value: String,
    },
    /// `target += value` for a number column.
    Add {
        /// Path of the column written.
        target: String,
        /// Number expression.
        value: String,
    },
    /// Conditional block.
    If {
        /// `Bool` expression.
        condition: String,
        /// Effects run when it holds.
        then: Vec<EffectDef>,
        /// Effects run when it does not.
        #[serde(default)]
        otherwise: Vec<EffectDef>,
    },
}

impl EffectDef {
    /// The rule-language form.
    pub fn to_spec(&self) -> EffectSpec {
        match self {
            EffectDef::Set { target, value } => EffectSpec::Set {
                target: target.clone(),
                value: value.clone(),
            },
            EffectDef::Add { target, value } => EffectSpec::Add {
                target: target.clone(),
                value: value.clone(),
            },
            EffectDef::If {
                condition,
                then,
                otherwise,
            } => EffectSpec::If {
                condition: condition.clone(),
                then: then.iter().map(EffectDef::to_spec).collect(),
                otherwise: otherwise.iter().map(EffectDef::to_spec).collect(),
            },
        }
    }
}

/// A list of effects; compiled by the loader into an `EffectProgram`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EffectList(pub Vec<EffectDef>);

impl JsonSchema for EffectList {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("EffectList")
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let item = generator.subschema_for::<EffectDef>();
        json_schema!({
            "type": "array",
            "items": item,
            "x-parva-effects": true,
        })
    }
}

impl EffectList {
    /// The rule-language form of the whole list.
    pub fn to_specs(&self) -> Vec<EffectSpec> {
        self.0.iter().map(EffectDef::to_spec).collect()
    }
}

/// Whether `key` is a well-formed localisation key.
pub fn is_valid_text_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key.split('.').all(|segment| {
            let mut chars = segment.chars();
            chars.next().is_some_and(|c| c.is_ascii_lowercase())
                && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_keys() {
        assert!(is_valid_text_key("event.famine.title"));
        assert!(!is_valid_text_key("Event.title"));
        assert!(!is_valid_text_key("event..title"));
        assert!(!is_valid_text_key(""));
    }
}
