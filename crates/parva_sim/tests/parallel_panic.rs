//! A panic on a worker thread is reported once, from the thread that runs the
//! tick, as on one thread. A test binary of its own: it watches the process's
//! panic hook, which has to be in place before the first pool of the process.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use parva_sim::{
    Access, DayCalendar, DecideCtx, EffectSink, Schedule, SimBuilder, SystemError, SystemSpec,
    World,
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

#[test]
fn a_panic_of_a_decide_system_is_reported_once_and_by_the_caller() {
    let reports: Arc<Mutex<Vec<std::thread::ThreadId>>> = Arc::default();
    let seen = Arc::clone(&reports);
    std::panic::set_hook(Box::new(move |_| {
        seen.lock().unwrap().push(std::thread::current().id());
    }));
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    for (name, run) in [("quiet", quiet as parva_sim::DecideFn), ("loud", loud)] {
        builder
            .add_system(SystemSpec::decide(
                name,
                Schedule::daily(),
                Access::new().read::<BallastTable>(),
                run,
            ))
            .unwrap();
    }
    let mut ballast = BallastTable::new();
    for _ in 0..ROWS {
        ballast.insert(Ballast { kilos: 1 }).unwrap();
    }
    let mut world = World::new();
    world.insert(ballast).unwrap();
    let mut sim = builder.build(world).unwrap();
    sim.set_threads(2).unwrap();
    let outcome = catch_unwind(AssertUnwindSafe(|| sim.step()));
    let caller = std::thread::current().id();
    let reported = reports.lock().unwrap().clone();
    let _ = std::panic::take_hook();
    assert!(outcome.is_err());
    let ran_on = RAN_ON.lock().unwrap();
    assert_eq!(ran_on.len(), 2, "{ran_on:?}");
    assert!(ran_on[0].starts_with("parva-decide-"), "{ran_on:?}");
    assert_eq!(reported, [caller]);
}
