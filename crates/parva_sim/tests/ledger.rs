//! The ledger: balances change only by postings, every unit adds up to zero with
//! the external account, a refused posting writes nothing, and a balance changed
//! past the ledger halts the simulation.

use std::sync::{Arc, Mutex};

use parva_sim::ledger::{self, access, post, post_batch, post_up_to};
use parva_sim::{
    Access, ApplyCtx, Batch, ByteReader, CanonWriter, Command, DecideCtx, DecodeError, Denial,
    Effect, EffectSink, EventHandler, EventKind, Fx, Issuer, LEDGER_CONSERVATION, LEDGER_LINES,
    Ledger, LedgerError, LedgerExternalTable, LedgerLineTable, Party, Reason, Resource, Schedule,
    Shuffle, Sim, SimBuilder, SimError, Snapshot, SystemError, SystemSpec, Table, TickError,
    UniformCalendar, Unit, World, Writer, apportion,
};
use proptest::prelude::*;

#[derive(Table)]
#[table(name = "state", id = StateId, kind = Static)]
struct State {
    #[balance(unit = "coin", overdraft, lines)]
    treasury: Fx,
}

#[derive(Table)]
#[table(name = "purse", id = PurseId, kind = Dynamic)]
struct Purse {
    #[balance(unit = "coin", lines)]
    money: Fx,
    #[balance(unit = "people")]
    size: Fx,
}

#[derive(Table)]
#[table(name = "stock", id = StockId, kind = Static)]
struct Stock {
    good: u32,
    #[balance(unit_by = "good", lines)]
    held: Fx,
}

#[derive(Table)]
#[table(name = "claim", id = ClaimId, kind = Pair, key = (holder, debtor))]
struct Claim {
    #[relation]
    holder: StateId,
    #[relation]
    debtor: StateId,
    weight: u32,
    #[balance(unit = "claim")]
    owed: Fx,
}

// Only the empty table is built.
#[allow(dead_code)]
#[derive(Table)]
#[table(name = "clashing_units", id = ClashingUnitsId, kind = Static)]
struct ClashingUnits {
    #[balance(unit = "n3711")]
    one: Fx,
    #[balance(unit = "n84172")]
    other: Fx,
}

// Only the empty table is built.
#[allow(dead_code)]
#[derive(Table)]
#[table(name = "clash", id = ClashId, kind = Static)]
struct Clash {
    #[balance(unit = "coin", lines)]
    c17587: Fx,
    #[balance(unit = "coin", lines)]
    c34126: Fx,
}

const STATES: u32 = 2;
const PURSES: u32 = 3;
/// Two goods, two rows each: row `n` holds good `n % 2`.
const STOCKS: u32 = 4;

const TAX: Reason = Reason::new("tax");
const TRADE: Reason = Reason::new("trade");

#[derive(Clone, Copy, Debug)]
enum Side {
    External,
    Treasury(u32),
    Money(u32),
    Size(u32),
    Held(u32),
}

impl Side {
    fn party(self) -> Party {
        match self {
            Side::External => Party::External,
            Side::Treasury(n) => Party::Cell(StateTable::treasury_cell(StateId::new(n, 0))),
            Side::Money(n) => Party::Cell(PurseTable::money_cell(PurseId::new(n, 0))),
            Side::Size(n) => Party::Cell(PurseTable::size_cell(PurseId::new(n, 0))),
            Side::Held(n) => Party::Cell(StockTable::held_cell(StockId::new(n, 0))),
        }
    }
}

#[derive(Clone, Debug)]
struct BatchLeg {
    side: Side,
    /// The unit of an external leg.
    unit: Unit,
    amount: Fx,
    take: bool,
    reason: Reason,
}

#[derive(Clone, Debug)]
enum Op {
    Post(Side, Side, Fx, Reason),
    UpTo(Side, Side, Fx),
    Batch(Vec<BatchLeg>),
    /// Removes a purse, whatever it holds.
    Remove(u32),
}

/// What each operation of a tick does, and what came of it.
struct Script {
    ticks: Vec<Vec<Op>>,
    results: Mutex<Vec<Result<Fx, LedgerError>>>,
}

impl Resource for Script {
    const NAME: &'static str = "script";

    fn fingerprint(&self) -> [u8; 32] {
        [0; 32]
    }
}

fn run_op(ctx: &mut ApplyCtx<'_>, op: &Op) -> Result<Fx, LedgerError> {
    match op {
        Op::Post(from, to, amount, reason) => {
            post(ctx, from.party(), to.party(), *amount, *reason).map(|()| *amount)
        }
        Op::UpTo(from, to, amount) => post_up_to(ctx, from.party(), to.party(), *amount, TRADE),
        Op::Batch(legs) => {
            let mut batch = Batch::new();
            for leg in legs {
                match (leg.side.party(), leg.take) {
                    (Party::Cell(cell), true) => batch.take(cell, leg.amount, leg.reason),
                    (Party::Cell(cell), false) => batch.give(cell, leg.amount, leg.reason),
                    (Party::External, true) => {
                        batch.take_external(leg.unit, leg.amount, leg.reason)
                    }
                    (Party::External, false) => {
                        batch.give_external(leg.unit, leg.amount, leg.reason)
                    }
                };
            }
            post_batch(ctx, &batch).map(|()| Fx::ZERO)
        }
        Op::Remove(n) => {
            ctx.table_mut::<PurseTable>()?.remove(PurseId::new(*n, 0));
            Ok(Fx::ZERO)
        }
    }
}

fn run_script(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let tick = usize::try_from(ctx.tick()).unwrap_or(usize::MAX);
    let ops = ctx
        .resource::<Script>()?
        .ticks
        .get(tick)
        .cloned()
        .unwrap_or_default();
    for op in &ops {
        let result = run_op(ctx, op);
        ctx.resource::<Script>()?
            .results
            .lock()
            .unwrap()
            .push(result);
    }
    Ok(())
}

fn fx(value: i64) -> Fx {
    Fx::from_int(value)
}

fn books() -> Ledger {
    Ledger::new()
        .table::<StateTable>()
        .table::<PurseTable>()
        .table::<StockTable>()
        .table::<ClaimTable>()
}

/// Treasuries of 100, purses of 50 coins and 10 people, stocks of 20.
fn world() -> World {
    let mut states = StateTable::new();
    for _ in 0..STATES {
        states.insert(State { treasury: fx(100) }).unwrap();
    }
    let mut purses = PurseTable::new();
    for _ in 0..PURSES {
        purses
            .insert(Purse {
                money: fx(50),
                size: fx(10),
            })
            .unwrap();
    }
    let mut stocks = StockTable::new();
    for n in 0..STOCKS {
        stocks
            .insert(Stock {
                good: n % 2,
                held: fx(20),
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(states).unwrap();
    world.insert(purses).unwrap();
    world.insert(stocks).unwrap();
    world.insert(ClaimTable::new()).unwrap();
    ledger::add_tables(&mut world).unwrap();
    books().open(&mut world).unwrap();
    world
}

fn script_access() -> Access {
    access(
        Access::new()
            .write::<StateTable>()
            .write::<PurseTable>()
            .write::<StockTable>()
            .write::<ClaimTable>(),
    )
    .resource::<Script>()
}

/// Months of three days, so that a few ticks cross several.
fn builder(script: Arc<Script>, run: parva_sim::system::ExclusiveFn) -> SimBuilder {
    let mut builder = SimBuilder::new(Arc::new(UniformCalendar::new(12, 3).unwrap()));
    builder.resource(script).unwrap();
    builder
        .add_system(SystemSpec::exclusive(
            "script",
            Schedule::daily(),
            script_access(),
            run,
        ))
        .unwrap();
    builder.add_ledger(books());
    builder
}

fn sim_with(ticks: Vec<Vec<Op>>) -> (Sim, Arc<Script>) {
    let script = Arc::new(Script {
        ticks,
        results: Mutex::new(Vec::new()),
    });
    let sim = builder(Arc::clone(&script), run_script)
        .build(world())
        .unwrap();
    (sim, script)
}

fn results(script: &Script) -> Vec<Result<Fx, LedgerError>> {
    script.results.lock().unwrap().clone()
}

fn treasury(sim: &Sim, n: u32) -> Fx {
    let table = sim.world().table::<StateTable>().unwrap();
    table.get_treasury(StateId::new(n, 0)).unwrap()
}

fn money(sim: &Sim, n: u32) -> Fx {
    let table = sim.world().table::<PurseTable>().unwrap();
    table.get_money(PurseId::new(n, 0)).unwrap()
}

/// The hashes of every table: equal exactly when nothing was written.
fn table_hashes(sim: &Sim) -> Vec<(&'static str, u64)> {
    sim.world().table_hashes()
}

#[test]
fn opening_books_what_the_world_holds() {
    let world = world();
    let coin = Unit::named("coin");
    // Two treasuries of 100 and three purses of 50.
    assert_eq!(ledger::external(&world, coin, Reason::OPENING), fx(-350));
    assert_eq!(
        ledger::external(&world, Unit::named("people"), Reason::OPENING),
        fx(-30)
    );
    for good in [0, 1] {
        assert_eq!(
            ledger::external(&world, Unit::member("good", good), Reason::OPENING),
            fx(-40)
        );
    }
    books().check(&world).unwrap();
}

#[test]
fn a_simulation_says_which_columns_are_balances() {
    let (sim, _) = sim_with(Vec::new());
    let ledger = sim.ledger().expect("the books are registered");
    for (table, column) in [
        ("state", "treasury"),
        ("purse", "money"),
        ("purse", "size"),
        ("stock", "held"),
    ] {
        assert!(ledger.has_balance(table, column), "{table}.{column}");
    }
    // A column that is no balance, the column of another table, a table that is
    // not there and a column of the ledger's own.
    for (table, column) in [
        ("stock", "good"),
        ("state", "money"),
        ("nothing", "money"),
        ("ledger_external", "amount"),
    ] {
        assert!(!ledger.has_balance(table, column), "{table}.{column}");
    }

    let plain = SimBuilder::new(Arc::new(UniformCalendar::new(12, 3).unwrap()))
        .build(World::new())
        .unwrap();
    assert!(plain.ledger().is_none());
}

#[test]
fn opening_twice_is_refused() {
    let mut world = world();
    assert_eq!(books().open(&mut world), Err(LedgerError::NotEmpty));
}

#[test]
fn a_posting_moves_an_amount_and_keeps_the_books() {
    let (mut sim, script) = sim_with(vec![vec![
        Op::Post(Side::Money(0), Side::Treasury(0), fx(5), TAX),
        Op::Post(Side::External, Side::Treasury(0), fx(7), TRADE),
    ]]);
    sim.step().unwrap();
    assert!(results(&script).iter().all(Result::is_ok));
    assert_eq!(money(&sim, 0), fx(45));
    assert_eq!(treasury(&sim, 0), fx(112));
    // What came into the world left the external account.
    assert_eq!(
        ledger::external(sim.world(), Unit::named("coin"), TRADE),
        fx(-7)
    );
    let cell = StateTable::treasury_cell(StateId::new(0, 0));
    let line = |reason| ledger::line(sim.world(), cell, reason).unwrap();
    assert_eq!(line(Reason::OPENING).current, fx(100));
    assert_eq!(line(TAX).current, fx(5));
    assert_eq!(line(TRADE).current, fx(7));
    // A balance without `lines` has none.
    let people = PurseTable::size_cell(PurseId::new(0, 0));
    assert_eq!(ledger::line(sim.world(), people, Reason::OPENING), None);
    let purse = PurseTable::money_cell(PurseId::new(0, 0));
    assert_eq!(ledger::balance(sim.world(), purse), Some(fx(45)));
    assert_eq!(ledger::unit(sim.world(), purse), Some(Unit::named("coin")));
}

#[test]
fn the_lines_of_a_month_become_the_month_before() {
    let pay = |amount| Op::Post(Side::Money(0), Side::Treasury(0), fx(amount), TAX);
    // Months of three ticks: ticks 0..3 and 3..6, then 6.
    let (mut sim, _) = sim_with(vec![
        vec![pay(1)],
        vec![pay(2)],
        vec![],
        vec![pay(4)],
        vec![],
        vec![],
        vec![],
    ]);
    let cell = StateTable::treasury_cell(StateId::new(0, 0));
    let line = |sim: &Sim, reason| ledger::line(sim.world(), cell, reason).unwrap();
    sim.run(3).unwrap();
    assert_eq!(line(&sim, TAX).current, fx(3));
    sim.step().unwrap();
    assert_eq!(line(&sim, TAX).previous, fx(3));
    assert_eq!(line(&sim, TAX).current, fx(4));
    assert_eq!(line(&sim, Reason::OPENING).previous, fx(100));
    assert_eq!(line(&sim, Reason::OPENING).current, fx(103));
    sim.run(3).unwrap();
    assert_eq!(line(&sim, TAX).previous, fx(4));
    assert_eq!(line(&sim, TAX).current, Fx::ZERO);
    assert_eq!(line(&sim, Reason::OPENING).current, fx(107));
}

#[test]
fn refused_postings_write_nothing() {
    let huge = Fx::MAX;
    let cases = [
        (
            Op::Post(Side::Money(0), Side::Treasury(0), fx(51), TAX),
            "holds",
        ),
        (
            Op::Post(Side::External, Side::Treasury(0), huge, TAX),
            "overflows",
        ),
        (
            Op::Post(Side::Money(0), Side::Treasury(0), fx(-1), TAX),
            "negative",
        ),
        (
            Op::Post(Side::Money(0), Side::Size(0), fx(1), TAX),
            "cannot move coin into people",
        ),
        (
            Op::Post(Side::Held(0), Side::Held(1), fx(1), TAX),
            "cannot move good #0 into good #1",
        ),
        (
            Op::Post(Side::External, Side::External, fx(1), TAX),
            "needs an account",
        ),
        (
            Op::Post(Side::Money(0), Side::Treasury(0), fx(1), Reason::OPENING),
            "reserved",
        ),
        (
            Op::Post(Side::Money(9), Side::Treasury(0), fx(1), TAX),
            "not a live row",
        ),
    ];
    let (mut sim, script) = sim_with(vec![cases.iter().map(|(op, _)| op.clone()).collect()]);
    let before = table_hashes(&sim);
    sim.step().unwrap();
    assert_eq!(table_hashes(&sim), before);
    for ((op, expected), result) in cases.iter().zip(results(&script)) {
        let error = result.expect_err(expected).to_string();
        assert!(error.contains(expected), "{op:?}: {error}");
    }
}

#[test]
fn overdraft_goes_below_zero_and_post_up_to_moves_what_is_there() {
    let (mut sim, script) = sim_with(vec![vec![
        Op::Post(Side::Treasury(0), Side::Money(1), fx(130), TRADE),
        Op::UpTo(Side::Money(0), Side::Treasury(1), fx(80)),
        Op::UpTo(Side::Money(0), Side::Treasury(1), fx(80)),
        Op::UpTo(Side::Treasury(0), Side::External, fx(10)),
    ]]);
    sim.step().unwrap();
    assert_eq!(
        results(&script),
        vec![Ok(fx(130)), Ok(fx(50)), Ok(Fx::ZERO), Ok(fx(10))]
    );
    assert_eq!(treasury(&sim, 0), fx(-40));
    assert_eq!(treasury(&sim, 1), fx(150));
    assert_eq!(money(&sim, 0), Fx::ZERO);
}

fn leg(side: Side, amount: i64, take: bool) -> BatchLeg {
    BatchLeg {
        side,
        unit: Unit::named("coin"),
        amount: fx(amount),
        take,
        reason: TRADE,
    }
}

#[test]
fn a_batch_is_made_whole_or_not_at_all() {
    let unbalanced = Op::Batch(vec![
        leg(Side::Money(0), 10, true),
        leg(Side::Money(1), 4, false),
        leg(Side::Treasury(0), 5, false),
    ]);
    let one_short = Op::Batch(vec![
        leg(Side::Money(0), 10, true),
        leg(Side::Money(1), 90, true),
        leg(Side::Treasury(0), 100, false),
    ]);
    // Equal totals that mix two units do not balance either.
    let mixed = Op::Batch(vec![
        leg(Side::Money(0), 1, true),
        leg(Side::Size(1), 1, false),
    ]);
    let (mut sim, script) = sim_with(vec![vec![unbalanced, one_short, mixed]]);
    let before = table_hashes(&sim);
    sim.step().unwrap();
    assert_eq!(table_hashes(&sim), before);
    let refused = results(&script);
    assert_eq!(
        refused[0],
        Err(LedgerError::Unbalanced {
            unit: Unit::named("coin"),
            difference: fx(-1),
        })
    );
    assert!(matches!(refused[1], Err(LedgerError::Insufficient { .. })));
    assert!(matches!(refused[2], Err(LedgerError::Unbalanced { .. })));
}

#[test]
fn a_batch_judges_an_account_on_what_it_is_left_with() {
    // Purse 0 passes on more than it holds: it receives that first.
    let through = Op::Batch(vec![
        leg(Side::Money(0), 90, true),
        leg(Side::Money(1), 40, true),
        leg(Side::Money(0), 40, false),
        leg(Side::Treasury(0), 90, false),
    ]);
    let outside = Op::Batch(vec![
        leg(Side::External, 8, true),
        leg(Side::Money(2), 3, false),
        leg(Side::Treasury(1), 5, false),
    ]);
    let (mut sim, script) = sim_with(vec![vec![through, outside]]);
    sim.step().unwrap();
    assert!(results(&script).iter().all(Result::is_ok));
    assert_eq!(money(&sim, 0), Fx::ZERO);
    assert_eq!(money(&sim, 1), fx(10));
    assert_eq!(money(&sim, 2), fx(53));
    assert_eq!(treasury(&sim, 0), fx(190));
    assert_eq!(treasury(&sim, 1), fx(105));
    assert_eq!(
        ledger::external(sim.world(), Unit::named("coin"), TRADE),
        fx(-8)
    );
}

#[test]
fn a_batch_posts_nothing_from_outside_to_outside() {
    let outside = |unit, amount, take, reason| BatchLeg {
        side: Side::External,
        unit: Unit::named(unit),
        amount: fx(amount),
        take,
        reason,
    };
    // A unit no balance has, under two reasons: it would leave two accounts.
    let unknown = Op::Batch(vec![
        outside("gold", 5, true, TAX),
        outside("gold", 5, false, TRADE),
    ]);
    // A known unit, which the batch moves only between reasons.
    let shifted = Op::Batch(vec![
        outside("coin", 5, true, TAX),
        outside("coin", 5, false, TRADE),
    ]);
    // One unit has its accounts, the other has none.
    let beside = Op::Batch(vec![
        leg(Side::Money(0), 1, true),
        leg(Side::Money(1), 1, false),
        outside("people", 2, true, TAX),
        outside("people", 2, false, TRADE),
    ]);
    let nothing = Op::Batch(vec![outside("coin", 0, true, TAX)]);
    let empty = Op::Batch(Vec::new());
    let (mut sim, script) = sim_with(vec![vec![unknown, shifted, beside, nothing, empty]]);
    let before = table_hashes(&sim);
    sim.step().unwrap();
    assert_eq!(table_hashes(&sim), before);
    let refused = Err(LedgerError::NoAccount);
    assert_eq!(
        results(&script),
        vec![
            refused.clone(),
            refused.clone(),
            refused.clone(),
            refused,
            Ok(Fx::ZERO)
        ]
    );
}

#[test]
fn the_lines_of_a_removed_row_are_dropped_once_both_months_are_empty() {
    // Purse 0 gives everything away, is removed the next tick, and months of
    // three ticks end at the start of ticks 3 and 6.
    let empty_it = vec![
        Op::Post(Side::Money(0), Side::Treasury(0), fx(50), TAX),
        Op::Post(Side::Size(0), Side::External, fx(10), TAX),
    ];
    let mut ticks = vec![empty_it, vec![Op::Remove(0)]];
    ticks.resize(7, Vec::new());
    let (mut sim, _) = sim_with(ticks);
    let gone = PurseTable::money_cell(PurseId::new(0, 0));
    let line = |sim: &Sim, reason| ledger::line(sim.world(), gone, reason);
    let rows = |sim: &Sim| sim.world().table::<LedgerLineTable>().unwrap().len();
    sim.run(3).unwrap();
    // The purse and the treasury: an opening line and a tax line each.
    assert_eq!(rows(&sim), 4);
    sim.step().unwrap();
    // The month of the removal can still be read.
    assert_eq!(rows(&sim), 4);
    assert_eq!(line(&sim, TAX).unwrap().previous, fx(-50));
    assert_eq!(line(&sim, Reason::OPENING).unwrap().previous, fx(50));
    sim.run(3).unwrap();
    assert_eq!(line(&sim, TAX), None);
    assert_eq!(line(&sim, Reason::OPENING), None);
    // The lines of the row that stands stay, empty or not.
    assert_eq!(rows(&sim), 2);
}

/// `n3711` and `n84172` have the same 32-bit tag, `clash.c17587` and
/// `clash.c34126` the same column key.
#[test]
fn names_that_hash_alike_are_refused() {
    let mut batch_reasons = SimBuilder::new(Arc::new(UniformCalendar::new(12, 3).unwrap()));
    fn run(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let mut batch = Batch::new();
        batch
            .take(
                PurseTable::money_cell(PurseId::new(0, 0)),
                fx(1),
                Reason::new("n3711"),
            )
            .give(
                PurseTable::money_cell(PurseId::new(1, 0)),
                fx(1),
                Reason::new("n84172"),
            );
        assert_eq!(
            post_batch(ctx, &batch),
            Err(LedgerError::ReasonClash {
                first: "n3711",
                second: "n84172",
            })
        );
        Ok(())
    }
    batch_reasons
        .add_system(SystemSpec::exclusive(
            "clashing",
            Schedule::daily(),
            access(Access::new().write::<PurseTable>()),
            run,
        ))
        .unwrap();
    batch_reasons.add_ledger(books());
    let mut sim = batch_reasons.build(world()).unwrap();
    let before = table_hashes(&sim);
    sim.step().unwrap();
    assert_eq!(table_hashes(&sim), before);

    fn build<T: parva_sim::BalanceTable + Default>() -> SimError {
        let mut world = World::new();
        world.insert(T::default()).unwrap();
        ledger::add_tables(&mut world).unwrap();
        let mut builder = SimBuilder::new(Arc::new(UniformCalendar::new(12, 3).unwrap()));
        builder.add_ledger(Ledger::new().table::<T>());
        builder.build(world).unwrap_err()
    }
    assert_eq!(
        build::<ClashingUnitsTable>(),
        SimError::LedgerNameClash {
            first: "n3711".to_owned(),
            second: "n84172".to_owned(),
        }
    );
    assert_eq!(
        build::<ClashTable>(),
        SimError::LedgerNameClash {
            first: "clash.c17587".to_owned(),
            second: "clash.c34126".to_owned(),
        }
    );
}

#[test]
fn an_upsert_leaves_the_balance_of_an_existing_pair() {
    let mut claims = ClaimTable::new();
    let claim = |weight, owed| Claim {
        holder: StateId::new(0, 0),
        debtor: StateId::new(1, 0),
        weight,
        owed: fx(owed),
    };
    let id = claims.upsert(claim(1, 5)).unwrap();
    assert_eq!(claims.upsert(claim(2, 9)).unwrap(), id);
    assert_eq!(claims.get_weight(id), Some(2));
    assert_eq!(claims.get_owed(id), Some(fx(5)));
}

#[test]
fn a_build_needs_the_tables_of_the_ledger() {
    let script = Arc::new(Script {
        ticks: Vec::new(),
        results: Mutex::new(Vec::new()),
    });
    let mut world = World::new();
    world.insert(StateTable::new()).unwrap();
    world.insert(PurseTable::new()).unwrap();
    world.insert(StockTable::new()).unwrap();
    world.insert(ClaimTable::new()).unwrap();
    let error = builder(script, run_script).build(world).unwrap_err();
    assert_eq!(
        error,
        SimError::UnknownTable {
            owner: "script",
            table: "ledger_external",
        }
    );
    // Without a system that declares them, the ledger itself asks.
    let mut world = World::new();
    world.insert(StateTable::new()).unwrap();
    let mut builder = SimBuilder::new(Arc::new(UniformCalendar::new(12, 3).unwrap()));
    builder.add_ledger(Ledger::new().table::<StateTable>());
    assert_eq!(
        builder.build(world).unwrap_err(),
        SimError::UnknownTable {
            owner: "ledger",
            table: "ledger_external",
        }
    );
}

// --- changes past the ledger ------------------------------------------------

/// The state after one quiet tick is changed by `corrupt`, which runs as an
/// exclusive system in the second.
fn halts(corrupt: parva_sim::system::ExclusiveFn) -> (&'static str, String) {
    let script = Arc::new(Script {
        ticks: vec![vec![Op::Post(
            Side::Money(0),
            Side::Treasury(0),
            fx(1),
            TAX,
        )]],
        results: Mutex::new(Vec::new()),
    });
    let mut builder = builder(script, run_script);
    builder
        .add_system(SystemSpec::exclusive(
            "corrupt",
            Schedule::daily(),
            script_access(),
            corrupt,
        ))
        .unwrap();
    let mut sim = builder.build(world()).unwrap();
    let error = sim.run(4).unwrap_err();
    assert!(sim.is_halted());
    let TickError::Invariant { tick, violation } = error else {
        panic!("{error}");
    };
    // The very tick of the change.
    assert_eq!(sim.tick(), tick + 1);
    (violation.name, violation.message)
}

#[test]
fn a_balance_written_past_the_ledger_halts_with_its_unit() {
    let (name, message) = halts(|ctx| {
        if ctx.tick() > 0 {
            ctx.table_mut::<PurseTable>()?.money.set(1, fx(51));
        }
        Ok(())
    });
    assert_eq!(name, LEDGER_CONSERVATION);
    assert!(message.contains("unit `coin`"), "{message}");
}

#[test]
fn a_stock_written_past_the_ledger_names_the_good() {
    let (name, message) = halts(|ctx| {
        if ctx.tick() > 0 {
            ctx.table_mut::<StockTable>()?.held.set(1, fx(19));
        }
        Ok(())
    });
    assert_eq!(name, LEDGER_CONSERVATION);
    assert!(message.contains("unit `good #1`"), "{message}");
}

#[test]
fn a_row_inserted_with_an_unbooked_amount_halts() {
    let (name, message) = halts(|ctx| {
        if ctx.tick() > 0 {
            let _ = ctx.table_mut::<PurseTable>()?.insert(Purse {
                money: Fx::ZERO,
                size: fx(4),
            });
        }
        Ok(())
    });
    assert_eq!(name, LEDGER_CONSERVATION);
    assert!(message.contains("unit `people`"), "{message}");
}

#[test]
fn a_row_removed_with_an_amount_halts() {
    let (name, message) = halts(|ctx| {
        if ctx.tick() > 0 {
            ctx.table_mut::<PurseTable>()?.remove(PurseId::new(2, 0));
        }
        Ok(())
    });
    assert_eq!(name, LEDGER_CONSERVATION);
    assert!(message.contains("unit"), "{message}");
}

#[test]
fn an_amount_moved_past_the_ledger_breaks_the_lines() {
    // The sum of the unit still holds: only the lines know.
    let (name, message) = halts(|ctx| {
        if ctx.tick() > 0 {
            let states = ctx.table_mut::<StateTable>()?;
            states.treasury.update(0, |held| *held -= fx(3));
            states.treasury.update(1, |held| *held += fx(3));
        }
        Ok(())
    });
    assert_eq!(name, LEDGER_LINES);
    assert!(message.contains("unit `coin`"), "{message}");
}

#[test]
fn a_posting_outside_the_declared_access_writes_nothing() {
    fn run(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        post(
            ctx,
            Side::Money(0).party(),
            Side::Treasury(0).party(),
            fx(1),
            TAX,
        )?;
        Ok(())
    }
    let mut builder = SimBuilder::new(Arc::new(UniformCalendar::new(12, 3).unwrap()));
    builder
        .add_system(SystemSpec::exclusive(
            "narrow",
            Schedule::daily(),
            // The treasury is only read.
            access(Access::new().write::<PurseTable>().read::<StateTable>()),
            run,
        ))
        .unwrap();
    builder.add_ledger(books());
    let mut sim = builder.build(world()).unwrap();
    let before = table_hashes(&sim);
    assert!(matches!(
        sim.step(),
        Err(TickError::System {
            source: SystemError::Table(_),
            ..
        })
    ));
    assert_eq!(table_hashes(&sim), before);
}

// --- the causality log --------------------------------------------------------

/// Pays the first state from the first purse and then refuses, or not.
struct PayTax {
    refuse: bool,
}

impl Command for PayTax {
    const KIND: &'static str = "pay_tax";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_bool(self.refuse);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(PayTax {
            refuse: input.read_bool()?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        post(
            ctx,
            Side::Money(0).party(),
            Side::Treasury(0).party(),
            fx(1),
            TAX,
        )
        .map_err(|_| Denial::new("test.ledger"))?;
        if self.refuse {
            return Err(Denial::new("test.refused"));
        }
        Ok(())
    }
}

#[test]
fn the_causality_log_keeps_the_legs_of_what_stands() {
    let script = Arc::new(Script {
        ticks: vec![vec![Op::Batch(vec![
            leg(Side::External, 3, true),
            leg(Side::Money(1), 3, false),
        ])]],
        results: Mutex::new(Vec::new()),
    });
    let mut builder = builder(script, run_script);
    builder.register_command::<PayTax>().unwrap();
    let mut sim = builder.build(world()).unwrap();
    sim.set_causality(Some(16));
    sim.submit(Issuer(1), 1, PayTax { refuse: false }).unwrap();
    sim.submit(Issuer(1), 2, PayTax { refuse: true }).unwrap();
    sim.step().unwrap();

    let log = sim.causality().unwrap();
    let records: Vec<_> = log.postings().copied().collect();
    assert_eq!(records.len(), 4, "{records:?}");
    let (command, system) = records.split_at(2);
    assert!(matches!(command[0].source, Writer::Command { seq: 1, .. }));
    assert_eq!(command[0].id, command[1].id);
    assert_eq!(command[0].party, Side::Money(0).party());
    assert_eq!(command[0].delta, fx(-1));
    assert_eq!(command[1].party, Side::Treasury(0).party());
    assert_eq!(command[1].delta, fx(1));
    assert_eq!(command[1].reason, TAX);
    assert!(matches!(system[0].source, Writer::Exclusive { .. }));
    assert_ne!(system[0].id, command[0].id);
    assert_eq!(system[0].party, Party::External);
    assert_eq!(system[0].unit, Unit::named("coin"));
    assert_eq!(system[0].delta, fx(-3));
    assert!(records.iter().all(|record| record.tick == 0));
}

#[test]
fn a_full_posting_ring_drops_whole_postings() {
    let pay = Op::Post(Side::Money(0), Side::Treasury(0), fx(1), TAX);
    let (mut sim, _) = sim_with(vec![vec![pay.clone(), pay.clone(), pay]]);
    sim.set_causality(Some(5));
    sim.step().unwrap();
    let log = sim.causality().unwrap();
    assert_eq!(log.postings().count(), 4);
    assert_eq!(log.postings_dropped(), 2);
}

#[test]
fn the_causality_log_changes_no_hash() {
    let ops = vec![vec![Op::Post(Side::Money(0), Side::Treasury(0), fx(1), TAX)]; 7];
    let (mut plain, _) = sim_with(ops.clone());
    let (mut logged, _) = sim_with(ops);
    logged.set_causality(Some(64));
    plain.run(7).unwrap();
    logged.run(7).unwrap();
    assert_eq!(plain.world().hash(), logged.world().hash());
}

const PAY: EventKind = EventKind(1);

fn pay_event(ctx: &mut ApplyCtx<'_>, _: &[u8]) -> Result<(), SystemError> {
    post(
        ctx,
        Side::Money(0).party(),
        Side::Treasury(0).party(),
        fx(1),
        TAX,
    )?;
    Ok(())
}

/// The script pays once in tick 0, after whatever the test adds posted: a
/// posting left behind would take its place or join it.
fn paying_script() -> Arc<Script> {
    Arc::new(Script {
        ticks: vec![vec![Op::Post(
            Side::Money(2),
            Side::Treasury(1),
            fx(1),
            TAX,
        )]],
        results: Mutex::new(Vec::new()),
    })
}

/// The records of tick 0 as `(source, id)`, two legs to a posting.
fn legs(sim: &Sim) -> Vec<(Writer, u64)> {
    sim.causality()
        .unwrap()
        .postings()
        .map(|record| (record.source, record.id))
        .collect()
}

#[test]
fn a_subscribers_posting_is_logged_as_its_own() {
    let mut builder = builder(paying_script(), run_script);
    for name in ["first", "second"] {
        builder
            .subscribe(EventHandler::new(PAY, name, script_access(), pay_event))
            .unwrap();
    }
    let mut world = world();
    world.schedule_event(0, 0, PAY, Vec::new());
    let mut sim = builder.build(world).unwrap();
    sim.set_causality(Some(16));
    sim.step().unwrap();

    let legs = legs(&sim);
    assert_eq!(legs.len(), 6, "{legs:?}");
    for (posting, subscriber) in [(&legs[0..2], 0), (&legs[2..4], 1)] {
        for (source, id) in posting {
            assert!(
                matches!(source, Writer::Event { kind: PAY, subscriber: s, .. } if *s == subscriber),
                "{legs:?}"
            );
            assert_eq!(*id, posting[0].1);
        }
    }
    assert!(matches!(legs[4].0, Writer::Exclusive { .. }), "{legs:?}");
    assert!(matches!(legs[5].0, Writer::Exclusive { .. }), "{legs:?}");
}

struct PayTreasury(u32);

impl Effect for PayTreasury {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        post(
            ctx,
            Side::Money(self.0).party(),
            Side::Treasury(0).party(),
            fx(1),
            TAX,
        )?;
        Ok(())
    }
}

fn pay_each(_: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.emit(0, PayTreasury(0));
    out.emit(1, PayTreasury(1));
    Ok(())
}

#[test]
fn an_effects_posting_is_logged_once_in_any_order() {
    for shuffle in [None, Some(Shuffle::with_entities(7))] {
        let mut builder = builder(paying_script(), run_script);
        builder
            .add_system(SystemSpec::decide(
                "payers",
                Schedule::daily(),
                script_access(),
                pay_each,
            ))
            .unwrap();
        let mut sim = builder.build(world()).unwrap();
        sim.set_shuffle(shuffle);
        sim.set_causality(Some(16));
        sim.step().unwrap();

        // The trial run of a shuffle posts into a copy and logs nothing.
        let legs = legs(&sim);
        assert_eq!(legs.len(), 6, "{shuffle:?}: {legs:?}");
        let effects = legs
            .iter()
            .filter(|(source, _)| matches!(source, Writer::Effects { .. }))
            .count();
        assert_eq!(effects, 4, "{shuffle:?}: {legs:?}");
        assert_eq!(legs[0].1, legs[1].1);
        assert_eq!(legs[2].1, legs[3].1);
        assert_ne!(legs[0].1, legs[2].1);
        assert_eq!(money(&sim, 0), fx(49));
        assert_eq!(money(&sim, 1), fx(49));
    }
}

#[test]
fn a_rewind_takes_back_the_postings_of_its_ticks() {
    let pay = vec![Op::Post(Side::Money(0), Side::Treasury(0), fx(1), TAX)];
    let (mut sim, _) = sim_with(vec![pay; 4]);
    sim.set_causality(Some(64));
    let ticks = |sim: &Sim| -> Vec<u64> {
        sim.causality()
            .unwrap()
            .postings()
            .map(|record| record.tick)
            .collect()
    };
    sim.run(2).unwrap();
    let (world, seqs) = (sim.world().clone(), sim.applied_seqs());
    sim.run(2).unwrap();
    assert_eq!(ticks(&sim), vec![0, 0, 1, 1, 2, 2, 3, 3]);
    sim.rewind_to(&world, &seqs, &[], &[]).unwrap();
    assert_eq!(ticks(&sim), vec![0, 0, 1, 1]);
    sim.run(2).unwrap();
    assert_eq!(ticks(&sim), vec![0, 0, 1, 1, 2, 2, 3, 3]);
}

// --- the order of the legs ----------------------------------------------------

#[test]
fn a_refused_batch_names_the_first_account_in_cell_order() {
    // Two accounts are short. The one named comes first by table, column and
    // row, not by leg, and its legs add up although others came between them.
    let short = Op::Batch(vec![
        leg(Side::Money(2), 60, true),
        leg(Side::Money(1), 30, true),
        leg(Side::Size(0), 10, true),
        leg(Side::Money(0), 10, true),
        leg(Side::Money(1), 30, true),
        leg(Side::Treasury(0), 130, false),
        BatchLeg {
            side: Side::External,
            unit: Unit::named("people"),
            amount: fx(10),
            take: false,
            reason: TRADE,
        },
    ]);
    let (mut sim, script) = sim_with(vec![vec![short]]);
    let before = table_hashes(&sim);
    sim.step().unwrap();
    assert_eq!(table_hashes(&sim), before);
    assert_eq!(
        results(&script)[0],
        Err(LedgerError::Insufficient {
            cell: PurseTable::money_cell(PurseId::new(1, 0)),
            balance: fx(50),
            amount: fx(60),
        })
    );
}

/// The legs of some transfers of coins, and the same legs in another order.
fn two_orders() -> impl Strategy<Value = (Vec<BatchLeg>, Vec<BatchLeg>)> {
    let account = prop_oneof![
        (0..STATES).prop_map(Side::Treasury),
        (0..PURSES).prop_map(Side::Money),
        Just(Side::External),
    ];
    prop::collection::vec((account.clone(), account, 0i64..30), 1..20).prop_flat_map(|transfers| {
        let legs: Vec<BatchLeg> = transfers
            .into_iter()
            .flat_map(|(from, to, amount)| [leg(from, amount, true), leg(to, amount, false)])
            .collect();
        (Just(legs.clone()), Just(legs).prop_shuffle())
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn a_batch_does_the_same_in_whatever_order_its_legs_come(
        (legs, shuffled) in two_orders(),
    ) {
        let run = |legs: Vec<BatchLeg>| {
            let (mut sim, script) = sim_with(vec![vec![Op::Batch(legs)]]);
            sim.step().unwrap();
            (results(&script), table_hashes(&sim))
        };
        prop_assert_eq!(run(legs), run(shuffled));
    }
}

// --- apportion ----------------------------------------------------------------

/// [`apportion`] in the plainest form: every share in 128 bits, the remainders
/// sorted in full.
fn split_by_sorting(total: i64, weights: &[i64]) -> Vec<i64> {
    let whole: i128 = weights.iter().map(|w| i128::from(*w)).sum();
    let magnitude = i128::from(total).abs();
    let mut parts: Vec<i128> = weights
        .iter()
        .map(|w| magnitude * i128::from(*w) / whole)
        .collect();
    let mut order: Vec<usize> = (0..weights.len()).collect();
    order.sort_by_key(|&at| {
        let remainder = magnitude * i128::from(weights[at]) % whole;
        (std::cmp::Reverse(remainder), at)
    });
    let left = magnitude - parts.iter().sum::<i128>();
    for &at in order.iter().take(usize::try_from(left).unwrap()) {
        parts[at] += 1;
    }
    let sign: i128 = if total < 0 { -1 } else { 1 };
    parts
        .into_iter()
        .map(|part| i64::try_from(sign * part).unwrap())
        .collect()
}

proptest! {
    /// Short and long lists, products below and above 64 bits.
    #[test]
    fn apportion_splits_as_sorting_the_remainders_does(
        total in prop_oneof![
            Just(i64::MIN),
            Just(i64::MAX),
            any::<i64>(),
            -100_000i64..100_000,
        ],
        weights in prop::collection::vec(prop_oneof![0i64..7, 0i64..i64::MAX], 1..40),
    ) {
        prop_assume!(weights.iter().any(|w| *w > 0));
        let given: Vec<Fx> = weights.iter().map(|w| Fx::from_raw(*w)).collect();
        let parts = apportion(Fx::from_raw(total), &given).unwrap();
        let parts: Vec<i64> = parts.into_iter().map(Fx::raw).collect();
        prop_assert_eq!(parts, split_by_sorting(total, &weights));
    }
}

#[test]
fn apportion_gives_the_left_units_to_the_largest_remainders() {
    let raw = |parts: Vec<Fx>| parts.into_iter().map(Fx::raw).collect::<Vec<_>>();
    let split = |total, weights: &[i64]| {
        let weights: Vec<Fx> = weights.iter().map(|w| Fx::from_raw(*w)).collect();
        raw(apportion(Fx::from_raw(total), &weights).unwrap())
    };
    // Equal remainders: the earlier part first.
    assert_eq!(split(10, &[1, 1, 1]), vec![4, 3, 3]);
    assert_eq!(split(-10, &[1, 1, 1]), vec![-4, -3, -3]);
    // 7 by 1:2:4 is 1, 2, 4 exactly.
    assert_eq!(split(7, &[1, 2, 4]), vec![1, 2, 4]);
    // 5 by 3:3:1: shares 2.14, 2.14, 0.71.
    assert_eq!(split(5, &[3, 3, 1]), vec![2, 2, 1]);
    assert_eq!(split(0, &[]), Vec::<i64>::new());
    assert_eq!(split(0, &[0, 0]), vec![0, 0]);
    assert!(apportion(fx(1), &[Fx::ZERO]).is_err());
    assert!(apportion(fx(1), &[]).is_err());
    assert!(apportion(fx(1), &[fx(1), fx(-1)]).is_err());
}

proptest! {
    #[test]
    fn apportion_parts_add_up_to_the_total(
        total in prop_oneof![any::<i64>(), -1000i64..1000],
        weights in prop::collection::vec(prop_oneof![0i64..5, 0i64..i64::MAX], 1..12),
    ) {
        let total = Fx::from_raw(total);
        let weights: Vec<Fx> = weights.into_iter().map(Fx::from_raw).collect();
        let whole: i128 = weights.iter().map(|w| i128::from(w.raw())).sum();
        match apportion(total, &weights) {
            Ok(parts) => {
                prop_assert_eq!(parts.len(), weights.len());
                let sum: i128 = parts.iter().map(|p| i128::from(p.raw())).sum();
                prop_assert_eq!(sum, i128::from(total.raw()));
                // Each part is its exact share, rounded one way or the other.
                for (part, weight) in parts.iter().zip(&weights) {
                    let magnitude = i128::from(total.raw()).abs();
                    let share = magnitude * i128::from(weight.raw()) / whole.max(1);
                    let part = i128::from(part.raw()).abs();
                    prop_assert!(part == share || part == share + 1, "{} of {}", part, share);
                }
            }
            Err(_) => prop_assert!(whole == 0 && total != Fx::ZERO),
        }
    }
}

// --- random operations --------------------------------------------------------

fn side() -> impl Strategy<Value = Side> {
    prop_oneof![
        Just(Side::External),
        (0..STATES).prop_map(Side::Treasury),
        (0..PURSES).prop_map(Side::Money),
        (0..PURSES).prop_map(Side::Size),
        (0..STOCKS).prop_map(Side::Held),
    ]
}

fn amount() -> impl Strategy<Value = Fx> {
    prop_oneof![
        8 => (0i64..600_000).prop_map(Fx::from_raw),
        1 => (-10i64..0).prop_map(Fx::from_raw),
        1 => Just(Fx::MAX),
    ]
}

fn batch_leg() -> impl Strategy<Value = BatchLeg> {
    let unit = prop_oneof![
        Just(Unit::named("coin")),
        Just(Unit::named("people")),
        (0u32..2).prop_map(|good| Unit::member("good", good)),
    ];
    // Few distinct amounts, so that some batches balance by chance.
    (side(), unit, 0i64..3, any::<bool>()).prop_map(|(side, unit, amount, take)| BatchLeg {
        side,
        unit,
        amount: fx(amount),
        take,
        reason: TRADE,
    })
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (side(), side(), amount()).prop_map(|(from, to, amount)| Op::Post(from, to, amount, TAX)),
        (side(), side(), amount()).prop_map(|(from, to, amount)| Op::UpTo(from, to, amount)),
        prop::collection::vec(batch_leg(), 0..5).prop_map(Op::Batch),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn any_sequence_of_postings_keeps_every_unit_at_zero(
        ticks in prop::collection::vec(prop::collection::vec(op(), 0..8), 1..10),
    ) {
        let count = ticks.len() as u64;
        let operations: usize = ticks.iter().map(Vec::len).sum();
        let (mut sim, script) = sim_with(ticks);
        // The invariants run after every tick.
        prop_assert_eq!(sim.run(count), Ok(()));
        prop_assert_eq!(results(&script).len(), operations);
        let world = sim.world();
        prop_assert_eq!(books().check(world), Ok(()));
        // The same sums, counted apart from the ledger.
        let external = world.table::<LedgerExternalTable>().unwrap();
        let outside: i128 = external
            .amount_column()
            .iter()
            .map(|amount| i128::from(amount.raw()))
            .sum();
        let states = world.table::<StateTable>().unwrap().treasury_column();
        let purses = world.table::<PurseTable>().unwrap();
        let stocks = world.table::<StockTable>().unwrap().held_column();
        let inside: i128 = states
            .iter()
            .chain(purses.money_column().iter())
            .chain(purses.size_column().iter())
            .chain(stocks.iter())
            .map(|amount| i128::from(amount.raw()))
            .sum();
        prop_assert_eq!(inside + outside, 0);
        prop_assert!(purses.money_column().iter().all(|held| *held >= Fx::ZERO));
        prop_assert!(purses.size_column().iter().all(|held| *held >= Fx::ZERO));
        prop_assert!(stocks.iter().all(|held| *held >= Fx::ZERO));
        prop_assert!(world.table::<LedgerLineTable>().is_some());
    }
}
