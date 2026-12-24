//! One way to ask for a resource (ADR-009, ADR-022) from every place the game
//! reads one: a snapshot (command validation, the interface), a decide system's
//! context, an effect or event handler's context.
//!
//! The sandbox has three resources: the compiled content ([`super::content::Runtime`]),
//! the compiled events ([`parva_rules::event::EventRuntime`]) and the map's route
//! lookups ([`super::map::MapRoutes`]). All are immutable data that is not state;
//! see [`parva_sim::resource`].

use parva_sim::{ApplyCtx, DecideCtx, Resource, ResourceError, Snapshot};

/// Read access to the resources of the world.
pub trait Resources {
    /// The resource of type `R`.
    ///
    /// # Errors
    ///
    /// Fails when the world has no such resource or the caller did not declare it.
    fn resource<R: Resource>(&self) -> Result<&R, ResourceError>;
}

impl Resources for Snapshot {
    fn resource<R: Resource>(&self) -> Result<&R, ResourceError> {
        Snapshot::resource::<R>(self).ok_or(ResourceError::Missing { resource: R::NAME })
    }
}

impl Resources for DecideCtx<'_> {
    fn resource<R: Resource>(&self) -> Result<&R, ResourceError> {
        DecideCtx::resource::<R>(self)
    }
}

impl Resources for ApplyCtx<'_> {
    fn resource<R: Resource>(&self) -> Result<&R, ResourceError> {
        ApplyCtx::resource::<R>(self)
    }
}
