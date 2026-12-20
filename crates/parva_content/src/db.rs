//! The compiled content database.
//!
//! A [`ContentDb`] exists only for content that loaded without a single error:
//! every definition passed its schema, every reference resolved, every
//! expression compiled. Definitions are grouped by kind and numbered densely
//! (`u32`, in the order they were first added), which is what the simulation and
//! saves use; string ids stay available for tools and for content.
//!
//! The database is immutable and `Send + Sync`; share it with an `Arc`.

use std::collections::BTreeMap;

use parva_rules::{EffectProgram, Program};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::diag::Location;
use crate::fingerprint::Fingerprint;
use crate::layer::Conflict;
use crate::resolve::DefRef;

/// A compiled field of a definition.
#[derive(Clone, Debug)]
pub enum Compiled {
    /// A condition or number expression.
    Expr(Program),
    /// An effect list with its read and write sets.
    Effects(EffectProgram),
}

/// One definition: the merged, validated data and what was resolved from it.
#[derive(Clone, Debug)]
pub struct Definition {
    pub(crate) id: String,
    pub(crate) aliases: Vec<String>,
    pub(crate) data: Value,
    pub(crate) origin: Option<Location>,
    pub(crate) refs: BTreeMap<String, DefRef>,
    pub(crate) programs: BTreeMap<String, Compiled>,
}

impl Definition {
    /// The permanent string id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Former ids that still resolve to this definition.
    pub fn aliases(&self) -> &[String] {
        &self.aliases
    }

    /// The merged data (an object).
    pub fn data(&self) -> &Value {
        &self.data
    }

    /// Where the definition was introduced (`None` for content loaded from a
    /// build cache that stored no position).
    pub fn origin(&self) -> Option<&Location> {
        self.origin.as_ref()
    }

    /// The typed value of the definition.
    ///
    /// # Errors
    ///
    /// Fails if `T` does not match the data; for a type that generated the kind's
    /// schema this cannot happen after validation.
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_value(self.data.clone())
    }

    /// What the reference field at JSON pointer `pointer` (for example
    /// `/requires`) resolved to.
    pub fn reference(&self, pointer: &str) -> Option<DefRef> {
        self.refs.get(pointer).copied()
    }

    /// Every resolved reference of this definition, by pointer.
    pub fn references(&self) -> impl Iterator<Item = (&str, DefRef)> {
        self.refs
            .iter()
            .map(|(pointer, target)| (pointer.as_str(), *target))
    }

    /// The compiled expression at `pointer`.
    pub fn expr(&self, pointer: &str) -> Option<&Program> {
        match self.programs.get(pointer)? {
            Compiled::Expr(program) => Some(program),
            Compiled::Effects(_) => None,
        }
    }

    /// The compiled effect list at `pointer`.
    pub fn effects(&self, pointer: &str) -> Option<&EffectProgram> {
        match self.programs.get(pointer)? {
            Compiled::Effects(program) => Some(program),
            Compiled::Expr(_) => None,
        }
    }

    /// Pointers of every compiled field.
    pub fn compiled_pointers(&self) -> impl Iterator<Item = &str> {
        self.programs.keys().map(String::as_str)
    }
}

/// The definitions of one kind.
#[derive(Clone, Debug)]
pub struct KindTable {
    pub(crate) name: String,
    pub(crate) defs: Vec<Definition>,
    pub(crate) lookup: BTreeMap<String, u32>,
}

impl KindTable {
    /// The kind's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Number of definitions.
    pub fn len(&self) -> usize {
        self.defs.len()
    }

    /// Whether the kind has no definitions.
    pub fn is_empty(&self) -> bool {
        self.defs.is_empty()
    }

    /// The definition with dense index `index`.
    pub fn get(&self, index: u32) -> Option<&Definition> {
        self.defs.get(index as usize)
    }

    /// The dense index of `id` (or of an alias of it).
    pub fn index_of(&self, id: &str) -> Option<u32> {
        self.lookup.get(id).copied()
    }

    /// The definition called `id` (or aliased `id`).
    pub fn by_id(&self, id: &str) -> Option<&Definition> {
        self.get(self.index_of(id)?)
    }

    /// Definitions in index order.
    pub fn iter(&self) -> impl Iterator<Item = &Definition> {
        self.defs.iter()
    }
}

/// A localisation key a definition uses.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextKeyRef {
    /// Kind of the definition.
    pub kind: String,
    /// Its id.
    pub id: String,
    /// JSON pointer of the field.
    pub pointer: String,
    /// The key.
    pub key: String,
}

/// The loaded content.
#[derive(Clone, Debug)]
pub struct ContentDb {
    pub(crate) kinds: Vec<KindTable>,
    pub(crate) fingerprint: Fingerprint,
    pub(crate) source_fingerprint: Fingerprint,
    pub(crate) layers: Vec<String>,
    pub(crate) conflicts: Vec<Conflict>,
    pub(crate) text_keys: Vec<TextKeyRef>,
}

impl ContentDb {
    /// Number of kinds (registration order).
    pub fn kind_count(&self) -> usize {
        self.kinds.len()
    }

    /// The kind at registration index `index`.
    pub fn kind_at(&self, index: usize) -> Option<&KindTable> {
        self.kinds.get(index)
    }

    /// The kind called `name`.
    pub fn kind(&self, name: &str) -> Option<&KindTable> {
        self.kinds.iter().find(|kind| kind.name == name)
    }

    /// The definition a reference points at.
    pub fn definition(&self, target: DefRef) -> Option<&Definition> {
        self.kinds.get(target.kind)?.get(target.index)
    }

    /// Resolves `id` (or an alias) of kind `kind`.
    pub fn resolve(&self, kind: &str, id: &str) -> Option<DefRef> {
        let position = self.kinds.iter().position(|table| table.name == kind)?;
        let index = self.kinds[position].index_of(id)?;
        Some(DefRef {
            kind: position,
            index,
        })
    }

    /// The content fingerprint: what a save or replay records to say "made
    /// against this content". Covers every merged definition; see
    /// [`fingerprint`](crate::fingerprint).
    pub fn fingerprint(&self) -> Fingerprint {
        self.fingerprint
    }

    /// The fingerprint of the raw source files; the build cache address.
    pub fn source_fingerprint(&self) -> Fingerprint {
        self.source_fingerprint
    }

    /// Names of the layers that were loaded, base first.
    pub fn layers(&self) -> &[String] {
        &self.layers
    }

    /// Places where a later layer overrode an earlier one.
    pub fn conflicts(&self) -> &[Conflict] {
        &self.conflicts
    }

    /// Every localisation key the content uses, sorted. The tables that define
    /// the keys arrive with localisation (M2).
    pub fn text_keys(&self) -> &[TextKeyRef] {
        &self.text_keys
    }
}
