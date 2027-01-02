//! A panic on a worker thread is reported once, from the thread that runs the
//! tick, as on one thread; one that a row system catches outside strict mode is
//! reported once too, from the worker, since nothing runs it again. A test binary
//! of its own, with one test: it watches the process's panic hook, which has to
//! be in place before the first pool of the process.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use parva_sim::{
    Access, DayCalendar, DecideCtx, EffectSink, Schedule, Sim, SimBuilder, SystemError, SystemSpec,
    TickError, WorkBudget, World,
};

/// Rows enough for the tick to go to the workers ([`parva_sim::Sim::set_threads`]).
const ROWS: u32 = 20_000;

/// The threads the panicking system ran on: a worker and then the caller.
static RAN_ON: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[derive(parva_sim::Table)]
#[table(name = "ballast", id = BallastId, kind = Static)]
struct Ballast {
    kilos: u32,
}

fn quiet(_ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    Ok(())
}

fn loud(_ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    let thread = std::thread::current().name().unwrap_or_default().to_owned();
    RAN_ON.lock().unwrap().push(thread);
    panic!("loud")
}

fn loud_row(
    _ctx: &DecideCtx<'_>,
    row: u32,
    _work: &mut WorkBudget,
    _out: &mut EffectSink,
) -> Result<(), SystemError> {
    if row == 7 {
        let thread = std::thread::current().name().unwrap_or_default().to_owned();
        RAN_ON.lock().unwrap().push(thread);
        panic!("loud row")
    }
    Ok(())
}

/// A simulation on two threads with a quiet system and `second`.
fn sim_with(second: SystemSpec) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::decide(
            "quiet",
            Schedule::daily(),
            Access::new().read::<BallastTable>(),
            quiet,
        ))
        .unwrap()
        .add_system(second)
        .unwrap();
    let mut ballast = BallastTable::new();
    for _ in 0..ROWS {
        ballast.insert(Ballast { kilos: 1 }).unwrap();
    }
    let mut world = World::new();
    world.insert(ballast).unwrap();
    let mut sim = builder.build(world).unwrap();
    sim.set_threads(2).unwrap();
    sim
}

/// A simulation on two threads whose tick stays on the caller's thread, with one
/// row system: its rows are split all the same.
fn lone_rows_sim(strict: bool) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::decide_each::<BallastTable>(
            "loud_rows",
            Schedule::daily(),
            Access::new().read::<BallastTable>(),
            1,
            loud_row,
        ))
        .unwrap();
    let mut ballast = BallastTable::new();
    for _ in 0..ROWS {
        ballast.insert(Ballast { kilos: 1 }).unwrap();
    }
    let mut world = World::new();
    world.insert(ballast).unwrap();
    let mut sim = builder.build(world).unwrap();
    sim.set_threads(2).unwrap();
    sim.set_strict(strict);
    sim
}

fn rows_sim(strict: bool) -> Sim {
    let mut sim = sim_with(SystemSpec::decide_each::<BallastTable>(
        "loud_rows",
        Schedule::daily(),
        Access::new().read::<BallastTable>(),
        1,
        loud_row,
    ));
    sim.set_strict(strict);
    sim
}

#[test]
fn a_panic_of_a_decide_system_or_row_is_reported_once() {
    let reports: Arc<Mutex<Vec<std::thread::ThreadId>>> = Arc::default();
    let seen = Arc::clone(&reports);
    std::panic::set_hook(Box::new(move |_| {
        seen.lock().unwrap().push(std::thread::current().id());
    }));
    let caller = std::thread::current().id();
    // The reports and the threads of the panics since the last call.
    let take = || {
        (
            std::mem::take(&mut *reports.lock().unwrap()),
            std::mem::take(&mut *RAN_ON.lock().unwrap()),
        )
    };

    // A whole system: tried on a worker, raised again by the caller.
    let mut sim = sim_with(SystemSpec::decide(
        "loud",
        Schedule::daily(),
        Access::new().read::<BallastTable>(),
        loud,
    ));
    let whole = catch_unwind(AssertUnwindSafe(|| sim.step()));
    let after_whole = take();

    // A row, outside strict mode: caught on the worker, and the tick goes on.
    let mut sim = rows_sim(false);
    let lenient = sim.step();
    let errors = sim.counters()[1].row_errors;
    let after_lenient = take();

    // A row, in strict mode: the caller runs the phase again and reports it.
    let mut sim = rows_sim(true);
    let strict = sim.step();
    let after_strict = take();

    // The same two where only the rows go to the workers.
    let mut sim = lone_rows_sim(false);
    let lone_lenient = sim.step();
    let after_lone_lenient = take();

    let mut sim = lone_rows_sim(true);
    let lone_strict = sim.step();
    let after_lone_strict = take();
    let _ = std::panic::take_hook();

    assert!(whole.is_err());
    let (reported, ran_on) = after_whole;
    assert_eq!(ran_on.len(), 2, "{ran_on:?}");
    assert!(ran_on[0].starts_with("parva-decide-"), "{ran_on:?}");
    assert_eq!(reported, [caller]);

    assert!(lenient.is_ok());
    assert_eq!(errors, 1);
    let (reported, ran_on) = after_lenient;
    assert_eq!(ran_on.len(), 1, "{ran_on:?}");
    assert!(ran_on[0].starts_with("parva-decide-"), "{ran_on:?}");
    assert_eq!(reported.len(), 1);
    assert_ne!(reported[0], caller);

    assert!(matches!(strict, Err(TickError::Row { row: 7, .. })));
    let (reported, ran_on) = after_strict;
    assert_eq!(ran_on.len(), 2, "{ran_on:?}");
    assert!(ran_on[0].starts_with("parva-decide-"), "{ran_on:?}");
    assert_eq!(reported, [caller]);

    assert!(lone_lenient.is_ok());
    let (reported, ran_on) = after_lone_lenient;
    assert_eq!(ran_on.len(), 1, "{ran_on:?}");
    assert!(ran_on[0].starts_with("parva-decide-"), "{ran_on:?}");
    assert_eq!(reported.len(), 1);
    assert_ne!(reported[0], caller);

    assert!(matches!(lone_strict, Err(TickError::Row { row: 7, .. })));
    let (reported, ran_on) = after_lone_strict;
    assert_eq!(ran_on.len(), 2, "{ran_on:?}");
    assert!(ran_on[0].starts_with("parva-decide-"), "{ran_on:?}");
    assert_eq!(reported, [caller]);
}
