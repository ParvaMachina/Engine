//! Resources: shared, immutable game data that systems read (ADR-009, ADR-022).
//!
//! Compiled content, a baked map, a rule table: things that are **not** simulation
//! state but that every system needs. Systems are plain `fn` pointers and cannot
//! capture them, so the game hands them to [`SimBuilder::resource`] and a system
//! asks its context for them ([`DecideCtx::resource`], [`ApplyCtx::resource`]).
//!
//! A resource lives inside the [`World`], next to the tables, so a [`Snapshot`]
//! carries the very resources that were current when it was taken: a reader of a
//! snapshot (a UI, an explain tree, an action preview) sees the content of *that*
//! moment, even after the live simulation moved on to other content.
//!
//! What a resource is **not**:
//!
//! - it is not state: it is left out of the world hash, the canonical bytes and
//!   every save. A loaded world has no resources until [`SimBuilder::build`]
//!   binds the game's. The identity of what the game bound is tracked by its
//!   [fingerprint](Resource::fingerprint), which the game writes into save and
//!   replay headers;
//! - it is not mutable. The one tolerated exception is a pure memo of a function
//!   of the resource itself (a route cache over a constant map): it may change how
//!   long an answer takes, never the answer.
//!
//! [`SimBuilder::resource`]: crate::SimBuilder::resource
//! [`SimBuilder::build`]: crate::SimBuilder::build
//! [`DecideCtx::resource`]: crate::DecideCtx::resource
//! [`ApplyCtx::resource`]: crate::ApplyCtx::resource
//! [`World`]: crate::World
//! [`Snapshot`]: crate::Snapshot

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::Arc;

/// A kind of shared, immutable game data. See the [module docs](self).
pub trait Resource: Send + Sync + 'static {
    /// Stable name of the resource, as a system declares it
    /// ([`Access::resource`](crate::Access::resource)).
    const NAME: &'static str;

    /// Identity of this value: equal fingerprints mean equal data. Games write it
    /// into save and replay headers, where the engine cannot (resources are not
    /// state).
    fn fingerprint(&self) -> [u8; 32];
}

/// Errors of a context refusing or failing a resource access.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ResourceError {
    /// The system or handler did not declare the resource.
    #[error("resource `{resource}` was not declared")]
    Undeclared {
        /// The resource.
        resource: &'static str,
    },
    /// The world carries no such resource.
    #[error("resource `{resource}` is not registered in the world")]
    Missing {
        /// The resource.
        resource: &'static str,
    },
}

/// Why a resource could not be added to a [`ResourceSet`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ResourceSetError {
    /// Another resource has this name.
    #[error("a resource named `{0}` is already registered")]
    Duplicate(&'static str),
}

#[derive(Clone)]
struct Entry {
    value: Arc<dyn Any + Send + Sync>,
    fingerprint: [u8; 32],
}

/// The resources of a world, by name.
#[derive(Clone, Default)]
pub struct ResourceSet {
    entries: BTreeMap<&'static str, Entry>,
}

impl std::fmt::Debug for ResourceSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.entries.keys()).finish()
    }
}

impl ResourceSet {
    /// No resources.
    pub fn new() -> ResourceSet {
        ResourceSet::default()
    }

    /// Adds `value` under its name.
    pub fn insert<R: Resource>(&mut self, value: Arc<R>) -> Result<(), ResourceSetError> {
        if self.entries.contains_key(R::NAME) {
            return Err(ResourceSetError::Duplicate(R::NAME));
        }
        let fingerprint = value.fingerprint();
        self.entries.insert(R::NAME, Entry { value, fingerprint });
        Ok(())
    }

    /// The resource of type `R`.
    pub fn get<R: Resource>(&self) -> Option<&R> {
        self.entries.get(R::NAME)?.value.downcast_ref::<R>()
    }

    /// Whether a resource named `name` is present.
    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    /// Names of the resources, in ascending order.
    pub fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.entries.keys().copied()
    }

    /// `(name, fingerprint)` of every resource, in name order.
    pub fn fingerprints(&self) -> Vec<(&'static str, [u8; 32])> {
        self.entries
            .iter()
            .map(|(name, entry)| (*name, entry.fingerprint))
            .collect()
    }

    /// Number of resources.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
