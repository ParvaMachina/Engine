//! Resources (ADR-009, ADR-022): shared, immutable game data that systems declare
//! and read, that a snapshot carries, and that is never part of the state.

mod common;

use std::sync::Arc;

use parva_sim::{
    Access, AccessError, ApplyCtx, ByteReader, CanonWriter, Command, DayCalendar, DecideCtx,
    DecodeError, Denial, Effect, EffectSink, Fx, Issuer, Resource, ResourceError, ResourceSet,
    ResourceSetError, Schedule, Sim, SimBuilder, SimError, Snapshot, SystemError, SystemSpec,
    TickError,
};

use common::{AddWealth, RegionId, RegionTable};

/// A rate table: the sort of thing compiled content is.
#[derive(Debug)]
struct Rates {
    bonus: i64,
}

impl Resource for Rates {
    const NAME: &'static str = "test.rates";

    fn fingerprint(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out[..8].copy_from_slice(&self.bonus.to_le_bytes());
        out
    }
}

#[derive(Debug)]
struct Other;

impl Resource for Other {
    const NAME: &'static str = "test.other";

    fn fingerprint(&self) -> [u8; 32] {
        [7; 32]
    }
}

/// Every tick: adds the bonus of the rate table to region 0.
fn pay_bonus(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let rates = ctx.resource::<Rates>()?;
    out.emit(
        0,
        AddWealth {
            region: RegionId::new(0, 0),
            amount: Fx::from_int(rates.bonus),
        },
    );
    Ok(())
}

/// Reads a resource it never declared.
fn reads_undeclared(ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    ctx.resource::<Other>()?;
    Ok(())
}

/// An effect that reads the resource while it writes a table.
struct BonusNow;

impl Effect for BonusNow {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let bonus = ctx.resource::<Rates>()?.bonus;
        let regions = ctx.table_mut::<RegionTable>()?;
        let wealth = regions.get_wealth(RegionId::new(1, 0)).unwrap_or_default();
        regions.set_wealth(RegionId::new(1, 0), wealth + Fx::from_int(bonus));
        Ok(())
    }
}

fn emit_bonus_now(_: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(1, BonusNow);
    Ok(())
}

fn builder(bonus: i64) -> SimBuilder {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .resource(Arc::new(Rates { bonus }))
        .unwrap()
        .add_system(SystemSpec::decide(
            "pay_bonus",
            Schedule::daily(),
            Access::new().resource::<Rates>().write::<RegionTable>(),
            pay_bonus,
        ))
        .unwrap()
        .add_system(SystemSpec::decide(
            "bonus_now",
            Schedule::daily(),
            Access::new().resource::<Rates>().write::<RegionTable>(),
            emit_bonus_now,
        ))
        .unwrap();
    builder
}

fn wealth(sim: &Sim, region: u32) -> Fx {
    sim.world()
        .table::<RegionTable>()
        .unwrap()
        .get_wealth(RegionId::new(region, 0))
        .unwrap()
}

#[test]
fn a_decide_system_and_an_effect_read_the_resources_they_declared() {
    let mut sim = builder(3).build(common::test_world()).unwrap();
    sim.run(4).unwrap();
    assert_eq!(wealth(&sim, 0), Fx::from_int(12));
    assert_eq!(wealth(&sim, 1), Fx::from_int(12));
}

#[test]
fn a_resource_that_was_not_declared_is_refused_and_halts_the_simulation() {
    let mut builder = builder(1);
    builder
        .add_system(SystemSpec::decide(
            "nosy",
            Schedule::daily(),
            Access::new(),
            reads_undeclared,
        ))
        .unwrap()
        .resource(Arc::new(Other))
        .unwrap();
    let mut sim = builder.build(common::test_world()).unwrap();
    assert_eq!(
        sim.step().unwrap_err(),
        TickError::System {
            name: "nosy",
            source: SystemError::Resource(ResourceError::Undeclared {
                resource: "test.other"
            }),
        }
    );
    assert!(sim.is_halted());
}

#[test]
fn a_declared_resource_nobody_registered_fails_the_build() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::decide(
            "pay_bonus",
            Schedule::daily(),
            Access::new().resource::<Rates>(),
            pay_bonus,
        ))
        .unwrap();
    assert_eq!(
        builder.build(common::test_world()).unwrap_err(),
        SimError::UnknownResource {
            owner: "pay_bonus",
            resource: "test.rates"
        }
    );
}

#[test]
fn a_resource_is_registered_once_and_declared_once() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder.resource(Arc::new(Rates { bonus: 1 })).unwrap();
    assert_eq!(
        builder
            .resource(Arc::new(Rates { bonus: 2 }))
            .map(|_| ())
            .unwrap_err(),
        SimError::Resource(ResourceSetError::Duplicate("test.rates"))
    );
    let twice = Access::new().resource::<Rates>().resource::<Rates>();
    assert_eq!(
        twice.validate(),
        Err(AccessError::DuplicateResource("test.rates"))
    );
}

#[test]
fn resources_are_not_state() {
    let with = builder(5).build(common::test_world()).unwrap();
    let without = SimBuilder::new(Arc::new(DayCalendar))
        .build(common::test_world())
        .unwrap();
    assert_eq!(with.world().hash(), without.world().hash());
    assert_eq!(
        with.world().canonical_bytes(),
        without.world().canonical_bytes()
    );
    // Another content, same state: the hash of the world never sees the table.
    let other = builder(99).build(common::test_world()).unwrap();
    assert_eq!(with.world().hash(), other.world().hash());
    assert_ne!(
        with.world().resource_fingerprints(),
        other.world().resource_fingerprints()
    );
}

#[test]
fn a_snapshot_carries_the_resources_of_its_moment() {
    let mut sim = builder(2).build(common::test_world()).unwrap();
    sim.step().unwrap();
    let snapshot = sim.snapshot();
    assert_eq!(snapshot.resource::<Rates>().unwrap().bonus, 2);
    assert_eq!(
        snapshot.resource_fingerprints(),
        vec![("test.rates", Rates { bonus: 2 }.fingerprint())]
    );

    // The same world, rebuilt around other content: the old snapshot still sees
    // the content it was taken with.
    let world = sim.into_world();
    assert_eq!(world.resource::<Rates>().unwrap().bonus, 2);
    let mut next = builder(10).build(world).unwrap();
    next.step().unwrap();
    assert_eq!(snapshot.resource::<Rates>().unwrap().bonus, 2);
    assert_eq!(next.snapshot().resource::<Rates>().unwrap().bonus, 10);
}

#[test]
fn building_replaces_the_resources_a_world_came_with() {
    let world = builder(2).build(common::test_world()).unwrap().into_world();
    assert!(world.resource::<Rates>().is_some());
    let bare = SimBuilder::new(Arc::new(DayCalendar)).build(world).unwrap();
    assert!(bare.snapshot().resource::<Rates>().is_none());
    assert!(bare.world().resource_fingerprints().is_empty());
}

/// A command that reads a resource: its context is not restricted, but a
/// resource nobody registered is still `Missing`.
struct NeedsRates;

impl Command for NeedsRates {
    const KIND: &'static str = "test.needs_rates";

    fn encode(&self, _out: &mut CanonWriter<Vec<u8>>) {}

    fn decode(_input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(NeedsRates)
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        ctx.resource::<Rates>()
            .map(|_| ())
            .map_err(|error| Denial::new(format!("test.{error}")))
    }
}

#[test]
fn a_command_may_use_any_resource_and_a_missing_one_is_a_refusal_not_a_halt() {
    let mut registered = SimBuilder::new(Arc::new(DayCalendar));
    registered
        .register_command::<NeedsRates>()
        .unwrap()
        .resource(Arc::new(Rates { bonus: 1 }))
        .unwrap();
    let mut sim = registered.build(common::test_world()).unwrap();
    sim.submit(Issuer(1), 1, NeedsRates).unwrap();
    sim.step().unwrap();
    assert_eq!(
        sim.command_log().records()[0].outcome,
        parva_sim::CommandOutcome::Applied
    );

    let mut bare = SimBuilder::new(Arc::new(DayCalendar));
    bare.register_command::<NeedsRates>().unwrap();
    let mut sim = bare.build(common::test_world()).unwrap();
    sim.submit(Issuer(1), 1, NeedsRates).unwrap();
    sim.step().unwrap();
    assert!(!sim.is_halted());
    assert!(matches!(
        sim.command_log().records()[0].outcome,
        parva_sim::CommandOutcome::Rejected { .. }
    ));
}

#[test]
fn a_resource_set_lists_what_it_holds() {
    let mut set = ResourceSet::new();
    assert!(set.is_empty());
    set.insert(Arc::new(Rates { bonus: 1 })).unwrap();
    set.insert(Arc::new(Other)).unwrap();
    assert_eq!(set.len(), 2);
    assert_eq!(
        set.names().collect::<Vec<_>>(),
        ["test.other", "test.rates"]
    );
    assert!(set.contains("test.rates"));
    assert_eq!(set.get::<Other>().map(|_| ()), Some(()));
    assert_eq!(set.fingerprints()[0], ("test.other", [7; 32]));
}
