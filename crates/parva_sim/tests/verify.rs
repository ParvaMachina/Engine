//! Cache verification: the incremental hash and every registered cache are
//! recomputed from scratch on a schedule, and a cache that lies halts the run.

mod common;

use parva_sim::{SimError, TickError, Verifiable, World};

use common::*;

/// A cache that goes wrong at tick 7.
fn goes_wrong(world: &World) -> Result<(), String> {
    if world.tick() >= 7 {
        Err(format!("holds the value of tick {}", world.tick()))
    } else {
        Ok(())
    }
}

fn always_right(_world: &World) -> Result<(), String> {
    Ok(())
}

fn builder_with(cache: Verifiable) -> parva_sim::SimBuilder {
    let mut builder = full_builder(3);
    builder.add_verifiable(cache).unwrap();
    builder
}

#[test]
fn a_healthy_run_passes_every_tick_and_the_state_is_the_same() {
    let mut plain = full_sim(0xCAFE);
    let mut checked = full_builder(0xCAFE).build(world_with_plague()).unwrap();
    checked.set_cache_verification(1);
    assert_eq!(checked.cache_verification(), 1);
    plain.run(600).unwrap();
    checked.run(600).unwrap();
    assert_eq!(checked.world().hash(), plain.world().hash());
    assert_eq!(checked.hash_log().entries(), plain.hash_log().entries());
    checked.verify_caches().unwrap();
}

#[test]
fn a_registered_cache_that_lies_halts_the_run_at_the_next_check() {
    let mut sim = builder_with(Verifiable::new("test.broken", goes_wrong))
        .build(world_with_plague())
        .unwrap();
    // Checked after every fifth tick: ticks 5 (world tick 5) is fine, 10 is not.
    sim.set_cache_verification(5);
    let error = sim.run(20).unwrap_err();
    assert_eq!(
        error,
        TickError::CacheMismatch {
            tick: 9,
            cache: "test.broken".to_owned(),
            detail: "holds the value of tick 10".to_owned(),
        }
    );
    assert!(sim.is_halted());
    assert_eq!(sim.tick(), 10);
    assert_eq!(sim.step().unwrap_err(), TickError::Halted);
    let message = error.to_string();
    assert!(message.contains("test.broken"), "{message}");
}

#[test]
fn it_is_off_by_default_and_can_be_asked_for_on_demand() {
    let mut sim = builder_with(Verifiable::new("test.broken", goes_wrong))
        .build(world_with_plague())
        .unwrap();
    assert_eq!(sim.cache_verification(), 0);
    // Nothing checks: the broken cache goes unnoticed while the run is quiet.
    sim.run(12).unwrap();
    let mismatch = sim.verify_caches().unwrap_err();
    assert_eq!(mismatch.cache, "test.broken");
    assert_eq!(mismatch.detail, "holds the value of tick 12");
}

#[test]
fn the_interval_is_in_completed_ticks() {
    let mut sim = builder_with(Verifiable::new("test.broken", goes_wrong))
        .build(world_with_plague())
        .unwrap();
    sim.set_cache_verification(3);
    // World ticks 3 and 6 are before the cache goes wrong; 9 is the first bad check.
    sim.run(8).unwrap();
    let error = sim.step().unwrap_err();
    assert!(matches!(error, TickError::CacheMismatch { tick: 8, .. }));
}

#[test]
fn two_caches_may_not_share_a_name() {
    let mut builder = full_builder(1);
    builder
        .add_verifiable(Verifiable::new("same", always_right))
        .unwrap();
    assert_eq!(
        builder
            .add_verifiable(Verifiable::new("same", always_right))
            .err(),
        Some(SimError::DuplicateVerifiable("same"))
    );
}
