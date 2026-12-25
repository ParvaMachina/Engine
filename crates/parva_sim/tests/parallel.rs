//! The decide phase on several threads: every tick is the tick of one thread,
//! in its hash, its logs, what the development tools record, and in how it
//! fails.

mod common;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use parva_sim::{
    Access, ApplyCtx, Boundary, DecideCtx, DecisionRecord, Effect, EffectSink, Issuer, MAX_THREADS,
    Notification, NotificationBatch, Probe, RowId, Schedule, Shuffle, Sim, SimBuilder, Stage,
    SystemError, SystemSpan, SystemSpec, ThreadsError, TickError, TickObserver, TickPhase,
    TickReport, World,
};

use common::*;

const SEED: u64 = 0xD1CE;

/// More rows than a tick needs beside its largest system to go to the workers
/// (16384, [`Sim::set_threads`]).
const BALLAST: u32 = 20_000;

/// Rows that are only declared: they make a tick large without making it slow.
#[derive(parva_sim::Table)]
#[table(name = "ballast", id = BallastId, kind = Static)]
struct Ballast {
    kilos: u32,
}

/// The test world with `rows` rows of ballast.
fn world(rows: u32) -> World {
    let mut ballast = BallastTable::new();
    for _ in 0..rows {
        ballast.insert(Ballast { kilos: 1 }).unwrap();
    }
    let mut world = world_with_plague();
    world.insert(ballast).unwrap();
    world
}

fn idle(_ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    Ok(())
}

/// Long enough for a year's census, a plague and many commands.
const TICKS: u64 = 520;

/// The thread counts compared with one thread: a few, and at least as many as
/// the machine has.
fn thread_counts() -> Vec<u32> {
    let machine = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let many = u32::try_from(machine)
        .unwrap_or(MAX_THREADS)
        .clamp(8, MAX_THREADS);
    vec![4, many]
}

// --- more decide systems --------------------------------------------------------

/// Schedules the roll of a region for the next tick: two ticks of one system
/// take event numbers in entity order.
struct Schedules {
    slot: u32,
}

impl Effect for Schedules {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let due = ctx.tick() + 1;
        ctx.schedule_event(due, 0, ROLL_EVENT, self.slot.to_le_bytes().to_vec())?;
        ctx.notify(Notification::new("test.scheduled"));
        Ok(())
    }
}

fn dice(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    for region in 0..REGIONS {
        if ctx.rng(u64::from(region), 2).next_below(4) == 0 {
            out.emit(u64::from(region), Schedules { slot: region });
        }
    }
    Ok(())
}

/// Every issuer asks for a gift now and then.
fn gifts(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let agents = ctx.table::<AgentTable>()?;
    for id in agents.ids() {
        if ctx.rng(id.to_raw(), 4).next_below(40) == 0 {
            let issuer = Issuer(1 + id.index() % 3);
            out.command(
                issuer,
                Gift {
                    agent: id,
                    amount: parva_sim::Fx::from_int(2),
                },
            );
        }
    }
    Ok(())
}

/// The game with two daily systems that declare the ballast, so that with it
/// every tick goes to the workers.
fn builder() -> SimBuilder {
    let mut builder = full_builder(SEED);
    builder
        .add_system(SystemSpec::decide(
            "dice",
            Schedule::daily(),
            Access::new()
                .read::<BallastTable>()
                .write::<RegionTable>()
                .schedules(&[ROLL_EVENT]),
            dice,
        ))
        .unwrap()
        .add_system(SystemSpec::decide(
            "idle",
            Schedule::daily(),
            Access::new().read::<BallastTable>(),
            idle,
        ))
        .unwrap()
        .add_system(SystemSpec::decide(
            "gifts",
            Schedule::every(3),
            Access::new().read::<AgentTable>(),
            gifts,
        ))
        .unwrap();
    builder
}

fn sim_on(threads: u32) -> Sim {
    let mut sim = builder().build(world(BALLAST)).unwrap();
    sim.set_threads(threads).unwrap();
    assert_eq!(sim.threads(), threads);
    sim
}

// --- what a run leaves behind -----------------------------------------------------

/// Every call an observer got.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Call {
    Tick(u64, Boundary),
    Phase(TickPhase, Boundary),
    System(&'static str, Stage, Boundary),
    Repeated(&'static str),
}

#[derive(Default)]
struct Calls(
    Arc<Mutex<Vec<Call>>>,
    /// Systems that were about to run on a worker. Not a call of the record:
    /// with `None` for a span the observer is told as on one thread.
    Arc<AtomicUsize>,
);

impl TickObserver for Calls {
    fn tick(&mut self, tick: u64, boundary: Boundary) {
        self.0.lock().unwrap().push(Call::Tick(tick, boundary));
    }

    fn phase(&mut self, phase: TickPhase, boundary: Boundary) {
        self.0.lock().unwrap().push(Call::Phase(phase, boundary));
    }

    fn system(&mut self, _system: u32, name: &'static str, stage: Stage, boundary: Boundary) {
        self.0
            .lock()
            .unwrap()
            .push(Call::System(name, stage, boundary));
    }

    fn decide_repeated(&mut self, _system: u32, name: &'static str) {
        self.0.lock().unwrap().push(Call::Repeated(name));
    }

    fn decide_span(&mut self, _system: u32, _name: &'static str) -> Option<Box<dyn SystemSpan>> {
        self.1.fetch_add(1, Ordering::Relaxed);
        None
    }
}

/// A test that compares threads has to have used them.
fn assert_pooled(pooled: usize, threads: u32, what: &str) {
    assert_eq!(pooled > 0, threads > 1, "{what}: {pooled} on the workers");
}

/// The cells of the three tables that a writer can be recorded for.
fn writers(sim: &Sim) -> Vec<String> {
    let columns: [(&str, &[&str]); 3] = [
        ("region", &["wealth"]),
        ("agent", &["home", "gold", "age", "$generations", "$links"]),
        ("ledger", &["collected", "births", "deaths"]),
    ];
    let mut out = Vec::new();
    for (table, names) in columns {
        for row in 0..200 {
            for column in names {
                if let Some(writer) = sim.last_writer(table, row, column) {
                    out.push(format!("{table}[{row}].{column} {writer:?}"));
                }
            }
        }
    }
    out
}

#[derive(Debug, PartialEq)]
struct Trace {
    reports: Vec<TickReport>,
    calls: Vec<Call>,
    commands: Vec<String>,
    decisions: Vec<DecisionRecord>,
    writers: Vec<String>,
    notifications: NotificationBatch,
    bytes: Vec<u8>,
}

/// Runs the whole game with every development tool on.
fn trace(threads: u32, shuffle: Option<Shuffle>) -> Trace {
    let mut sim = sim_on(threads);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let pooled = Arc::new(AtomicUsize::new(0));
    sim.set_observer(Box::new(Calls(Arc::clone(&calls), Arc::clone(&pooled))));
    sim.set_attribution(true);
    sim.set_causality(Some(1_000_000));
    sim.set_shuffle(shuffle);
    for n in 0..40u32 {
        let agent = AgentId::new(n % AGENTS, 0);
        let amount = parva_sim::Fx::from_int(i64::from(n % 5));
        // Some of them are refused (an amount of zero).
        let _ = sim.submit_at(
            u64::from(n * 11),
            Issuer(9),
            u64::from(n),
            Gift { agent, amount },
        );
        // And some are refused at their boundary, after writing.
        sim.submit_at(
            u64::from(n * 13),
            Issuer(8),
            u64::from(n),
            Fragile { agent },
        )
        .unwrap();
    }
    let mut reports = Vec::new();
    for _ in 0..TICKS {
        reports.push(sim.step().expect("the tick runs"));
    }
    assert_pooled(pooled.load(Ordering::Relaxed), threads, "trace");
    Trace {
        reports,
        calls: calls.lock().unwrap().clone(),
        commands: sim
            .command_log()
            .sourced()
            .map(|entry| format!("{entry:?}"))
            .collect(),
        decisions: sim.causality().unwrap().iter().cloned().collect(),
        writers: writers(&sim),
        notifications: sim.drain_notifications(),
        bytes: sim.world().canonical_bytes(),
    }
}

fn assert_same(one: &Trace, many: &Trace, what: &str) {
    for (a, b) in one.reports.iter().zip(&many.reports) {
        assert_eq!(a, b, "{what}");
    }
    assert_eq!(one.reports.len(), many.reports.len(), "{what}");
    assert!(one.calls == many.calls, "{what}: observer calls differ");
    assert_eq!(one.commands, many.commands, "{what}");
    assert_eq!(one.decisions, many.decisions, "{what}");
    assert_eq!(one.writers, many.writers, "{what}");
    assert_eq!(one.notifications, many.notifications, "{what}");
    assert!(one.bytes == many.bytes, "{what}: the worlds differ");
}

#[test]
fn every_tick_is_the_same_on_any_number_of_threads() {
    let one = trace(1, None);
    // The run does something of each kind.
    assert!(one.reports.iter().any(|report| report.effects_applied > 50));
    assert!(one.reports.iter().any(|report| report.events_run > 0));
    assert!(
        one.reports
            .iter()
            .any(|report| report.commands_rejected > 0)
    );
    assert!(one.commands.iter().any(|entry| entry.contains("Internal")));
    assert!(!one.writers.is_empty() && !one.notifications.items.is_empty());
    for threads in thread_counts() {
        assert_same(&one, &trace(threads, None), &format!("{threads} threads"));
    }
}

#[test]
fn shuffled_orders_are_the_same_on_any_number_of_threads() {
    let shuffle = Some(Shuffle::with_entities(7));
    let one = trace(1, shuffle);
    assert_same(&one, &trace(4, shuffle), "4 threads, shuffled");
    let plain = trace(1, None);
    assert!(one.bytes == plain.bytes, "shuffling moves no state");
}

#[test]
fn the_number_of_threads_can_change_between_ticks() {
    let mut plain = sim_on(1);
    plain.run(TICKS).unwrap();
    let mut changing = sim_on(1);
    let pooled = Arc::new(AtomicUsize::new(0));
    changing.set_observer(Box::new(Calls(Arc::default(), Arc::clone(&pooled))));
    for tick in 0..TICKS {
        changing
            .set_threads(1 + u32::try_from(tick / 7 % 4).unwrap())
            .unwrap();
        changing.step().unwrap();
    }
    assert_pooled(pooled.load(Ordering::Relaxed), 4, "changing");
    assert_eq!(changing.hash_log().entries(), plain.hash_log().entries());
}

#[test]
fn a_thread_count_outside_the_range_is_refused() {
    let mut sim = sim_on(2);
    for threads in [0, MAX_THREADS + 1] {
        assert_eq!(
            sim.set_threads(threads),
            Err(ThreadsError::OutOfRange(threads))
        );
        assert_eq!(sim.threads(), 2, "it keeps what it had");
    }
    sim.set_threads(1).unwrap();
    assert_eq!(sim.threads(), 1);
}

// --- where the systems run ------------------------------------------------------

type Seen = Arc<Mutex<Vec<(&'static str, String)>>>;

fn thread_name() -> String {
    std::thread::current().name().unwrap_or_default().to_owned()
}

/// Times decide systems from their threads.
#[derive(Default)]
struct Spans {
    calls: Calls,
    /// `(system, the thread it ran on)`, in the order the spans were joined.
    joined: Seen,
}

struct Span {
    name: &'static str,
    began: Option<String>,
    ended: Option<String>,
    joined: Seen,
}

impl SystemSpan for Span {
    fn boundary(&mut self, boundary: Boundary) {
        match boundary {
            Boundary::Begin => self.began = Some(thread_name()),
            Boundary::End => self.ended = Some(thread_name()),
        }
    }

    fn join(self: Box<Self>) {
        let began = self.began.expect("it began");
        assert_eq!(Some(&began), self.ended.as_ref());
        self.joined.lock().unwrap().push((self.name, began));
    }
}

impl TickObserver for Spans {
    fn system(&mut self, system: u32, name: &'static str, stage: Stage, boundary: Boundary) {
        self.calls.system(system, name, stage, boundary);
    }

    fn decide_span(&mut self, _system: u32, name: &'static str) -> Option<Box<dyn SystemSpan>> {
        Some(Box::new(Span {
            name,
            began: None,
            ended: None,
            joined: Arc::clone(&self.joined),
        }))
    }
}

#[test]
fn spans_watch_the_workers_and_join_in_system_order() {
    let mut sim = sim_on(4);
    let spans = Spans::default();
    let joined = Arc::clone(&spans.joined);
    let calls = Arc::clone(&spans.calls.0);
    sim.set_observer(Box::new(spans));
    sim.step().unwrap();
    let joined = joined.lock().unwrap();
    let names: Vec<&str> = joined.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, ["income", "tax", "dice", "idle", "gifts"]);
    for (name, thread) in joined.iter() {
        assert!(thread.starts_with("parva-decide-"), "{name} on `{thread}`");
    }
    // The span reports the stage: `system` is not told of it as well.
    assert!(
        !calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| matches!(call, Call::System(_, Stage::Decide, _)))
    );
}

fn note_thread(ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    if let Some(seen) = ctx.probe::<Mutex<Vec<String>>>() {
        seen.lock().unwrap().push(thread_name());
    }
    Ok(())
}

#[test]
fn with_a_probe_the_systems_run_on_the_callers_thread() {
    let mut builder = builder();
    for name in ["first", "second"] {
        builder
            .add_system(SystemSpec::decide(
                name,
                Schedule::daily(),
                Access::new(),
                note_thread,
            ))
            .unwrap();
    }
    let mut sim = builder.build(world(BALLAST)).unwrap();
    sim.set_threads(4).unwrap();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let probe: Probe = seen.clone();
    sim.set_probe(Some(probe));
    sim.step().unwrap();
    assert_eq!(*seen.lock().unwrap(), [thread_name(), thread_name()]);
}

// --- small ticks ------------------------------------------------------------------

/// Ticks with `rows` of ballast, watched; the systems whose spans were joined.
fn spans_of(
    rows: u32,
    mut builder: SimBuilder,
    second: bool,
    threshold: Option<u64>,
) -> Vec<&'static str> {
    let mut names = vec!["heavy"];
    if second {
        names.push("heavy_too");
    }
    for name in names {
        builder
            .add_system(SystemSpec::decide(
                name,
                Schedule::daily(),
                Access::new().read::<BallastTable>(),
                idle,
            ))
            .unwrap();
    }
    let mut sim = builder.build(world(rows)).unwrap();
    sim.set_threads(4).unwrap();
    if let Some(rows) = threshold {
        sim.set_dispatch_threshold(rows);
    }
    let spans = Spans::default();
    let joined = Arc::clone(&spans.joined);
    sim.set_observer(Box::new(spans));
    sim.step().unwrap();
    let joined = std::mem::take(&mut *joined.lock().unwrap());
    joined.into_iter().map(|(name, _)| name).collect()
}

#[test]
fn a_tick_goes_to_the_workers_only_with_work_beside_its_largest_system() {
    // Few rows.
    assert!(spans_of(100, full_builder(SEED), true, None).is_empty());
    // Many rows, all of one system: nothing to run beside it.
    assert!(spans_of(BALLAST, full_builder(SEED), false, None).is_empty());
    // Many rows of two systems.
    assert!(spans_of(BALLAST, full_builder(SEED), true, None).contains(&"heavy_too"));
    // A test may lower the threshold, for a small world too.
    assert!(spans_of(100, full_builder(SEED), true, Some(0)).contains(&"heavy_too"));
}

// --- failing ----------------------------------------------------------------------

/// Breaks the contract: what it does depends on the thread it runs on.
fn fails_on_a_worker(_ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    if thread_name().starts_with("parva-decide-") {
        return Err(SystemError::Failed("not on a worker".to_owned()));
    }
    Ok(())
}

fn panics_on_a_worker(_ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    assert!(!thread_name().starts_with("parva-decide-"), "on a worker");
    Ok(())
}

#[test]
fn a_system_that_fails_on_a_worker_only_is_named() {
    for run in [fails_on_a_worker as parva_sim::DecideFn, panics_on_a_worker] {
        for (threads, expected) in [(1, 0), (4, 10)] {
            let mut builder = builder();
            builder
                .add_system(SystemSpec::decide(
                    "moody",
                    Schedule::daily(),
                    Access::new(),
                    run,
                ))
                .unwrap();
            let mut sim = builder.build(world(BALLAST)).unwrap();
            sim.set_threads(threads).unwrap();
            let calls = Arc::new(Mutex::new(Vec::new()));
            sim.set_observer(Box::new(Calls(Arc::clone(&calls), Arc::default())));
            sim.run(10).expect("the second run of the phase succeeds");
            let repeated: Vec<Call> = calls
                .lock()
                .unwrap()
                .iter()
                .filter(|call| matches!(call, Call::Repeated(_)))
                .cloned()
                .collect();
            assert_eq!(
                repeated,
                vec![Call::Repeated("moody"); expected],
                "{threads} threads"
            );
        }
    }
}

const BAD_TICK: u64 = 12;

fn fails(ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == BAD_TICK {
        return Err(SystemError::Failed("the first one".to_owned()));
    }
    Ok(())
}

fn fails_too(ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == BAD_TICK {
        return Err(SystemError::Failed("the second one".to_owned()));
    }
    Ok(())
}

fn panics(ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    assert!(ctx.tick() != BAD_TICK, "the first panic");
    Ok(())
}

fn panics_too(ctx: &DecideCtx<'_>, _out: &mut EffectSink) -> Result<(), SystemError> {
    assert!(ctx.tick() != BAD_TICK, "the second panic");
    Ok(())
}

/// How a run ended and what it left.
#[derive(Debug, PartialEq)]
struct Failure {
    /// The error, or the panic's message.
    outcome: Result<TickError, String>,
    halted: bool,
    tick: u64,
    calls: Vec<Call>,
    hashes: Vec<parva_sim::TickHash>,
    bytes: Vec<u8>,
}

/// The failure, and the systems that went to the workers on the way.
fn failure(threads: u32, bad: &[(&'static str, parva_sim::DecideFn)]) -> (Failure, usize) {
    let mut builder = builder();
    for (name, run) in bad {
        builder
            .add_system(SystemSpec::decide(
                name,
                Schedule::daily(),
                Access::new(),
                *run,
            ))
            .unwrap();
    }
    let mut sim = builder.build(world(BALLAST)).unwrap();
    sim.set_threads(threads).unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let pooled = Arc::new(AtomicUsize::new(0));
    sim.set_observer(Box::new(Calls(Arc::clone(&calls), Arc::clone(&pooled))));
    let outcome = match catch_unwind(AssertUnwindSafe(|| sim.run(TICKS))) {
        Ok(result) => Ok(result.expect_err("a tick fails")),
        Err(payload) => Err(payload
            .downcast_ref::<&str>()
            .map(|text| (*text).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .expect("a text payload")),
    };
    let failure = Failure {
        outcome,
        halted: sim.is_halted(),
        tick: sim.tick(),
        calls: calls.lock().unwrap().clone(),
        hashes: sim.hash_log().entries().to_vec(),
        bytes: sim.world().canonical_bytes(),
    };
    (failure, pooled.load(Ordering::Relaxed))
}

#[test]
fn a_failing_system_fails_the_tick_as_on_one_thread() {
    let bad: [(&str, parva_sim::DecideFn); 3] = [
        ("fails", fails),
        ("fails_too", fails_too),
        // Never reached on one thread: its panic must not show.
        ("panics", panics),
    ];
    let (one, pooled) = failure(1, &bad);
    assert_pooled(pooled, 1, "failing");
    let Ok(TickError::System { name: "fails", .. }) = &one.outcome else {
        panic!("{:?}", one.outcome);
    };
    assert!(one.halted && one.tick == BAD_TICK);
    for threads in thread_counts() {
        let (many, pooled) = failure(threads, &bad);
        assert_pooled(pooled, threads, "a failure");
        assert_eq!(many, one, "{threads} threads");
    }
}

#[test]
fn a_panicking_system_panics_as_on_one_thread() {
    let bad: [(&str, parva_sim::DecideFn); 3] = [
        ("panics", panics),
        ("panics_too", panics_too),
        ("fails", fails),
    ];
    let (one, pooled) = failure(1, &bad);
    assert_pooled(pooled, 1, "panicking");
    assert_eq!(one.outcome, Err("the first panic".to_owned()));
    for threads in thread_counts() {
        let (many, pooled) = failure(threads, &bad);
        assert_pooled(pooled, threads, "a failure");
        assert_eq!(many, one, "{threads} threads");
    }
}
