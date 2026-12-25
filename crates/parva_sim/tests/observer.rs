//! Observing the tick: the observer sees every system's work in order, cannot
//! change the result, and chunk hashes say what changed.

mod common;

use std::sync::{Arc, Mutex};

use parva_sim::{Boundary, Stage, TickObserver, TickPhase};

use common::*;

type Events = Vec<(u64, String, Stage, Boundary)>;
type Ticks = Vec<(u64, Boundary)>;
type Watched = (parva_sim::Sim, Arc<Mutex<Events>>, Arc<Mutex<Ticks>>);

/// Records what it is told.
struct Recorder {
    events: Arc<Mutex<Events>>,
    ticks: Arc<Mutex<Ticks>>,
    current: u64,
}

impl TickObserver for Recorder {
    fn tick(&mut self, tick: u64, boundary: Boundary) {
        self.current = tick;
        self.ticks.lock().unwrap().push((tick, boundary));
    }

    fn system(&mut self, _system: u32, name: &'static str, stage: Stage, boundary: Boundary) {
        self.events
            .lock()
            .unwrap()
            .push((self.current, name.to_owned(), stage, boundary));
    }
}

fn observed(seed: u64) -> Watched {
    let events = Arc::new(Mutex::new(Vec::new()));
    let ticks = Arc::new(Mutex::new(Vec::new()));
    let mut sim = full_sim(seed);
    assert!(!sim.has_observer(), "none is installed by default");
    sim.set_observer(Box::new(Recorder {
        events: Arc::clone(&events),
        ticks: Arc::clone(&ticks),
        current: 0,
    }));
    assert!(sim.has_observer());
    (sim, events, ticks)
}

#[test]
fn an_observer_changes_neither_the_hashes_nor_the_logs() {
    let mut plain = full_sim(0xFEED);
    plain.run(400).unwrap();

    let (mut watched, _, _) = observed(0xFEED);
    watched.run(400).unwrap();

    assert_eq!(watched.world().hash(), plain.world().hash());
    assert_eq!(watched.hash_log().entries(), plain.hash_log().entries());
    assert_eq!(
        watched.world().canonical_bytes(),
        plain.world().canonical_bytes()
    );

    // Removing it mid-run changes nothing either.
    assert!(watched.take_observer().is_some());
    assert!(!watched.has_observer());
    watched.run(100).unwrap();
    plain.run(100).unwrap();
    assert_eq!(watched.world().hash(), plain.world().hash());
}

#[test]
fn every_begin_has_its_end_and_ticks_are_bracketed() {
    let (mut sim, events, ticks) = observed(1);
    sim.run(40).unwrap();

    let ticks = ticks.lock().unwrap();
    assert_eq!(ticks.len(), 80);
    for (index, pair) in ticks.chunks(2).enumerate() {
        assert_eq!(pair[0], (index as u64, Boundary::Begin));
        assert_eq!(pair[1], (index as u64, Boundary::End));
    }

    let events = events.lock().unwrap();
    // Stages never nest: a Begin is followed by its own End.
    for pair in events.chunks(2) {
        let (begin, end) = (&pair[0], &pair[1]);
        assert_eq!(begin.3, Boundary::Begin);
        assert_eq!(end.3, Boundary::End);
        assert_eq!((&begin.1, begin.2, begin.0), (&end.1, end.2, end.0));
    }
    // The daily income system decides and applies its effects on every tick.
    for tick in 0..40u64 {
        for stage in [Stage::Decide, Stage::Effects] {
            let seen = events
                .iter()
                .filter(|e| {
                    e.0 == tick && e.1 == "income" && e.2 == stage && e.3 == Boundary::Begin
                })
                .count();
            assert_eq!(seen, 1, "income {stage:?} at tick {tick}");
        }
    }
    // Decide runs before its effects within a tick.
    let at = |stage| {
        events
            .iter()
            .position(|e| e.0 == 3 && e.1 == "income" && e.2 == stage && e.3 == Boundary::Begin)
            .unwrap()
    };
    assert!(at(Stage::Decide) < at(Stage::Effects));
    // Exclusive systems are reported too (ageing runs every 30 ticks).
    assert!(events.iter().any(|e| e.2 == Stage::Exclusive));
}

#[test]
fn a_failing_system_still_gets_its_end() {
    use parva_sim::{Access, DayCalendar, Schedule, SimBuilder, SystemError, SystemSpec};

    fn boom(_: &mut parva_sim::ApplyCtx<'_>) -> Result<(), SystemError> {
        Err(SystemError::Failed("boom".to_owned()))
    }
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::exclusive(
            "boom",
            Schedule::daily(),
            Access::new(),
            boom,
        ))
        .unwrap();
    let mut sim = builder.build(test_world()).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    sim.set_observer(Box::new(Recorder {
        events: Arc::clone(&events),
        ticks: Arc::default(),
        current: 0,
    }));
    assert!(sim.step().is_err());
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].3, Boundary::End);
}

#[test]
fn chunk_hashes_count_what_changed_between_two_moments() {
    let mut sim = full_sim(5);
    let before = sim.world().chunk_hashes();
    assert!(before.total() > 0);
    assert_eq!(before.changed_since(&before), 0);
    assert_eq!(sim.snapshot().chunk_hashes(), before);

    sim.step().unwrap();
    let after = sim.world().chunk_hashes();
    let changed = after.changed_since(&before);
    assert!(changed > 0, "a tick that pays wealth changes chunks");
    assert!(changed <= after.total());
    // Symmetric for equal shapes, and zero against itself.
    assert_eq!(before.changed_since(&after), changed);
    assert_eq!(after.changed_since(&after), 0);

    // Holding a ChunkHashes does not hold the world: the same state hashes the same.
    let again = sim.world().chunk_hashes();
    assert_eq!(again, after);
}

/// Records the phases alone.
struct Phases(Arc<Mutex<Vec<(TickPhase, Boundary)>>>);

impl TickObserver for Phases {
    fn phase(&mut self, phase: TickPhase, boundary: Boundary) {
        self.0.lock().unwrap().push((phase, boundary));
    }
}

#[test]
fn a_tick_runs_every_phase_once_and_in_order() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut sim = full_sim(9);
    sim.set_observer(Box::new(Phases(Arc::clone(&seen))));
    sim.run(40).unwrap();

    let tick: Vec<(TickPhase, Boundary)> = TickPhase::ALL
        .iter()
        .flat_map(|phase| [(*phase, Boundary::Begin), (*phase, Boundary::End)])
        .collect();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 40 * tick.len());
    assert!(seen.chunks(tick.len()).all(|phases| phases == tick));
}
