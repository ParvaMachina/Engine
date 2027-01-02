//! Contributions: one row per subject, key and source; fading and ending as
//! closed forms of the tick; caps that refuse with a reason; a sweep that says
//! what it removed; and totals that are the sum of the lines that explain them.

#![allow(missing_docs)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use proptest::prelude::*;

use parva_sim::{
    Access, ApplyCtx, ByteReader, CONTRIBUTION_INVARIANT, CanonWriter, Command, CommandOutcome,
    ContributionItem, ContributionOutcome, ContributionSpec, ContributionTable, DayCalendar,
    DecodeError, Denial, DenialValue, FADE_INTERVAL, Fx, Issuer, Layer, LayerSums, NO_END, RowId,
    SUBJECT_LIMIT, Schedule, Sim, SimBuilder, Slice, Snapshot, SubmitError, SystemError,
    SystemSpec, Table, TableTag, TaggedRow, TickError, World, check_contribution, contribution,
    contribution_invariant, name_collision, name_tag,
};

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Dynamic)]
pub struct Province {
    /// The total of key [`STABILITY`] as of `as_of`, written by whoever changes
    /// a contribution.
    pub stability: Fx,
    pub as_of: u64,
}

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
pub struct Country {
    pub stability: Fx,
    pub as_of: u64,
}

const PROVINCES: u32 = 3;
const COUNTRIES: u32 = 2;
const STABILITY: u32 = 1;
const TAX: u32 = 2;
const BASE: Fx = Fx::from_int(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Subject {
    country: bool,
    index: u32,
}

const fn province(index: u32) -> Subject {
    Subject {
        country: false,
        index,
    }
}

const fn country(index: u32) -> Subject {
    Subject {
        country: true,
        index,
    }
}

impl Subject {
    fn row(self, generation: u32) -> TaggedRow {
        if self.country {
            TaggedRow::of(CountryId::new(self.index, generation))
        } else {
            TaggedRow::of(ProvinceId::new(self.index, generation))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Add {
    on: Subject,
    key: u32,
    source: u32,
    layer: Layer,
    amount: Fx,
    fade: Fx,
    /// Ticks it lasts; `0` is for ever.
    lasts: u64,
    limit: u32,
    /// Whether `validate` checks for room (a command) or `apply` meets a full
    /// table (an event).
    checked: bool,
}

fn add(on: Subject, key: u32, source: u32, amount: i64) -> Add {
    Add {
        on,
        key,
        source,
        layer: Layer::Flat,
        amount: Fx::from_int(amount),
        fade: Fx::ZERO,
        lasts: 0,
        limit: 1000,
        checked: true,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Add(Add),
    Remove {
        on: Subject,
        key: u32,
        source: u32,
    },
    RemoveSource {
        on: Subject,
        source: u32,
    },
    /// Takes the row away; `clean` takes its contributions too.
    Delete {
        on: Subject,
        clean: bool,
    },
    Insert {
        country: bool,
    },
    Sweep {
        index: u64,
        count: u64,
    },
}

/// What the commands saw.
#[derive(Default)]
struct Seen {
    outcomes: Vec<ContributionOutcome>,
    keys: Vec<Vec<u32>>,
    swept: Vec<Vec<(TaggedRow, u32)>>,
    pokes: Vec<String>,
}

#[derive(Default)]
struct Log(Mutex<Seen>);

/// The live generation of the slot of `on`, or a stale one.
fn generation(ctx: &ApplyCtx<'_>, on: Subject) -> u32 {
    let table = if on.country { "country" } else { "province" };
    match ctx.row_raw(table, on.index).unwrap() {
        Some(raw) => u32::try_from(raw >> 32).unwrap(),
        None => u32::MAX,
    }
}

/// Writes the total of [`STABILITY`] of `subject` again, as of this tick.
fn write_total(ctx: &mut ApplyCtx<'_>, subject: TaggedRow) {
    let now = ctx.tick();
    let total = ctx
        .table::<ContributionTable>()
        .unwrap()
        .total_at(subject, STABILITY, BASE, now);
    let slot = u32::try_from(subject.raw & 0xFFFF_FFFF).unwrap();
    let generation = u32::try_from(subject.raw >> 32).unwrap();
    if subject.table == TableTag::of("country") {
        let table = ctx.table_mut::<CountryTable>().unwrap();
        let id = CountryId::new(slot, generation);
        table.set_stability(id, total);
        table.set_as_of(id, now);
    } else {
        let table = ctx.table_mut::<ProvinceTable>().unwrap();
        let id = ProvinceId::new(slot, generation);
        table.set_stability(id, total);
        table.set_as_of(id, now);
    }
}

impl Op {
    fn apply_to(self, ctx: &mut ApplyCtx<'_>) {
        let log = ctx.probe::<Log>();
        let seen = |note: &dyn Fn(&mut Seen)| {
            if let Some(log) = &log {
                note(&mut log.0.lock().unwrap());
            }
        };
        match self {
            Op::Add(add) => {
                let generation = generation(ctx, add.on);
                if generation == u32::MAX {
                    return;
                }
                let subject = add.on.row(generation);
                let mut spec = ContributionSpec::new(subject, add.key, add.source, add.amount)
                    .layer(add.layer)
                    .fading(add.fade);
                if add.lasts > 0 {
                    spec = spec.until(ctx.tick() + add.lasts);
                }
                let outcome = ctx.add_contribution(spec, add.limit as usize).unwrap();
                seen(&|seen| seen.outcomes.push(outcome.clone()));
                write_total(ctx, subject);
            }
            Op::Remove { on, key, source } => {
                let generation = generation(ctx, on);
                if generation == u32::MAX {
                    return;
                }
                let subject = on.row(generation);
                ctx.remove_contribution(subject, key, source).unwrap();
                write_total(ctx, subject);
            }
            Op::RemoveSource { on, source } => {
                let generation = generation(ctx, on);
                if generation == u32::MAX {
                    return;
                }
                let subject = on.row(generation);
                let keys = ctx.remove_contribution_source(subject, source).unwrap();
                seen(&|seen| seen.keys.push(keys.clone()));
                write_total(ctx, subject);
            }
            Op::Delete { on, clean } => {
                let generation = generation(ctx, on);
                if generation == u32::MAX {
                    return;
                }
                if clean {
                    let keys = ctx.remove_contributions(on.row(generation)).unwrap();
                    seen(&|seen| seen.keys.push(keys.clone()));
                }
                if on.country {
                    let table = ctx.table_mut::<CountryTable>().unwrap();
                    table.remove(CountryId::new(on.index, generation));
                } else {
                    let table = ctx.table_mut::<ProvinceTable>().unwrap();
                    table.remove(ProvinceId::new(on.index, generation));
                }
            }
            Op::Insert { country } => {
                if country {
                    let table = ctx.table_mut::<CountryTable>().unwrap();
                    let _ = table.insert(Country {
                        stability: BASE,
                        as_of: 0,
                    });
                } else {
                    let table = ctx.table_mut::<ProvinceTable>().unwrap();
                    let _ = table.insert(Province {
                        stability: BASE,
                        as_of: 0,
                    });
                }
            }
            Op::Sweep { index, count } => {
                let swept = ctx.sweep_contributions(Slice::new(index, count)).unwrap();
                seen(&|seen| seen.swept.push(swept.clone()));
                for (subject, _) in swept {
                    write_total(ctx, subject);
                }
            }
        }
    }
}

fn write_subject(out: &mut CanonWriter<Vec<u8>>, on: Subject) {
    out.write_bool(on.country).write_u32(on.index);
}

fn read_subject(input: &mut ByteReader<'_>) -> Result<Subject, DecodeError> {
    Ok(Subject {
        country: input.read_bool()?,
        index: input.read_u32()?,
    })
}

impl Command for Op {
    const KIND: &'static str = "test.op";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        match *self {
            Op::Add(add) => {
                out.write_u8(0);
                write_subject(out, add.on);
                out.write_u32(add.key)
                    .write_u32(add.source)
                    .write_u32(add.layer.code())
                    .write_fx(add.amount)
                    .write_fx(add.fade)
                    .write_u64(add.lasts)
                    .write_u32(add.limit)
                    .write_bool(add.checked);
            }
            Op::Remove { on, key, source } => {
                out.write_u8(1);
                write_subject(out, on);
                out.write_u32(key).write_u32(source);
            }
            Op::RemoveSource { on, source } => {
                out.write_u8(2);
                write_subject(out, on);
                out.write_u32(source);
            }
            Op::Delete { on, clean } => {
                out.write_u8(3);
                write_subject(out, on);
                out.write_bool(clean);
            }
            Op::Insert { country } => {
                out.write_u8(4).write_bool(country);
            }
            Op::Sweep { index, count } => {
                out.write_u8(5).write_u64(index).write_u64(count);
            }
        }
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(match input.read_u8()? {
            0 => Op::Add(Add {
                on: read_subject(input)?,
                key: input.read_u32()?,
                source: input.read_u32()?,
                layer: Layer::from_code(input.read_u32()?).unwrap_or_default(),
                amount: input.read_fx()?,
                fade: input.read_fx()?,
                lasts: input.read_u64()?,
                limit: input.read_u32()?,
                checked: input.read_bool()?,
            }),
            1 => Op::Remove {
                on: read_subject(input)?,
                key: input.read_u32()?,
                source: input.read_u32()?,
            },
            2 => Op::RemoveSource {
                on: read_subject(input)?,
                source: input.read_u32()?,
            },
            3 => Op::Delete {
                on: read_subject(input)?,
                clean: input.read_bool()?,
            },
            4 => Op::Insert {
                country: input.read_bool()?,
            },
            _ => Op::Sweep {
                index: input.read_u64()?,
                count: input.read_u64()?,
            },
        })
    }

    fn validate(&self, view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        match *self {
            Op::Add(add) if add.checked => {
                check_contribution(view, add.on.row(0), add.key, add.source, add.limit as usize)
            }
            _ => Ok(()),
        }
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        self.apply_to(ctx);
        Ok(())
    }
}

/// One call through a reference with a chosen generation, as a system holding
/// on to a row would make it.
#[derive(Clone, Copy)]
struct Poke {
    on: Subject,
    generation: u32,
    call: Call,
}

#[derive(Clone, Copy)]
enum Call {
    Add { key: u32, source: u32 },
    Remove { key: u32, source: u32 },
    RemoveSource { source: u32 },
    RemoveAll,
}

impl Command for Poke {
    const KIND: &'static str = "test.poke";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        write_subject(out, self.on);
        out.write_u32(self.generation);
        let (call, key, source) = match self.call {
            Call::Add { key, source } => (0, key, source),
            Call::Remove { key, source } => (1, key, source),
            Call::RemoveSource { source } => (2, 0, source),
            Call::RemoveAll => (3, 0, 0),
        };
        out.write_u8(call).write_u32(key).write_u32(source);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        let on = read_subject(input)?;
        let generation = input.read_u32()?;
        let call = input.read_u8()?;
        let (key, source) = (input.read_u32()?, input.read_u32()?);
        Ok(Poke {
            on,
            generation,
            call: match call {
                0 => Call::Add { key, source },
                1 => Call::Remove { key, source },
                2 => Call::RemoveSource { source },
                _ => Call::RemoveAll,
            },
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let subject = self.on.row(self.generation);
        let answer = match self.call {
            Call::Add { key, source } => {
                let spec = ContributionSpec::new(subject, key, source, Fx::from_int(99));
                match ctx.add_contribution(spec, 1000) {
                    Ok(outcome) => format!("{outcome:?}"),
                    Err(_) => "error".to_owned(),
                }
            }
            Call::Remove { key, source } => format!(
                "{:?}",
                ctx.remove_contribution(subject, key, source).unwrap()
            ),
            Call::RemoveSource { source } => format!(
                "{:?}",
                ctx.remove_contribution_source(subject, source).unwrap()
            ),
            Call::RemoveAll => format!("{:?}", ctx.remove_contributions(subject).unwrap()),
        };
        if let Some(log) = ctx.probe::<Log>() {
            log.0.lock().unwrap().pokes.push(answer);
        }
        Ok(())
    }
}

fn world() -> World {
    let mut world = World::new();
    let mut provinces = ProvinceTable::new();
    for _ in 0..PROVINCES {
        provinces
            .insert(Province {
                stability: BASE,
                as_of: 0,
            })
            .unwrap();
    }
    let mut countries = CountryTable::new();
    for _ in 0..COUNTRIES {
        countries
            .insert(Country {
                stability: BASE,
                as_of: 0,
            })
            .unwrap();
    }
    world.insert(provinces).unwrap();
    world.insert(countries).unwrap();
    contribution::add_tables(&mut world).unwrap();
    world
}

struct Run {
    sim: Sim,
    log: Arc<Log>,
    seq: u64,
}

impl Run {
    fn new() -> Run {
        let mut builder = SimBuilder::new(Arc::new(DayCalendar));
        builder
            .register_command::<Op>()
            .unwrap()
            .register_command::<Poke>()
            .unwrap()
            .add_invariant(contribution_invariant())
            .unwrap();
        let mut sim = builder.build(world()).unwrap();
        let log = Arc::new(Log::default());
        sim.set_probe(Some(log.clone()));
        Run { sim, log, seq: 0 }
    }

    fn submit(&mut self, op: Op) -> Result<(), SubmitError> {
        self.seq += 1;
        self.sim.submit(Issuer(1), self.seq, op).map(|_| ())
    }

    /// Runs `op` in one tick and returns what became of the command, refused
    /// at submission or at the tick.
    fn run(&mut self, op: Op) -> CommandOutcome {
        let submitted = self.submit(op);
        self.sim.step().unwrap();
        match submitted {
            Ok(()) => self
                .sim
                .command_log()
                .records()
                .last()
                .unwrap()
                .outcome
                .clone(),
            Err(SubmitError::Denied(denial)) => CommandOutcome::Rejected { key: denial.key },
            Err(error) => panic!("{error:?}"),
        }
    }

    /// Runs `poke` in one tick and returns what the call answered.
    fn poke(&mut self, on: Subject, generation: u32, call: Call) -> String {
        self.seq += 1;
        let poke = Poke {
            on,
            generation,
            call,
        };
        self.sim.submit(Issuer(1), self.seq, poke).unwrap();
        self.sim.step().unwrap();
        self.log.0.lock().unwrap().pokes.pop().unwrap()
    }

    fn ok(&mut self, op: Op) {
        assert_eq!(self.run(op), CommandOutcome::Applied, "{op:?}");
    }

    /// The tick the last command ran at.
    fn at(&self) -> u64 {
        self.sim.tick() - 1
    }

    fn table(&self) -> &ContributionTable {
        self.sim.world().table::<ContributionTable>().unwrap()
    }

    fn items(&self, on: Subject, key: u32, tick: u64) -> Vec<ContributionItem> {
        self.table().items_at(on.row(0), key, tick).collect()
    }

    fn total(&self, on: Subject, tick: u64) -> Fx {
        self.table().total_at(on.row(0), STABILITY, BASE, tick)
    }

    fn rows(&self) -> usize {
        self.table().row_count()
    }

    fn outcomes(&self) -> Vec<ContributionOutcome> {
        std::mem::take(&mut self.log.0.lock().unwrap().outcomes)
    }
}

fn fx(raw: i64) -> Fx {
    Fx::from_raw(raw)
}

#[test]
fn a_source_has_one_row_per_key_and_adding_again_replaces_it() {
    let mut run = Run::new();
    run.ok(Op::Add(add(province(0), STABILITY, 7, 5)));
    run.ok(Op::Add(add(province(0), STABILITY, 3, -2)));
    run.ok(Op::Add(add(province(0), TAX, 7, 1)));
    // A country with the same raw id as the province is another subject.
    run.ok(Op::Add(add(country(0), STABILITY, 7, 100)));
    assert_eq!(run.rows(), 4);
    assert_eq!(run.total(province(0), run.at()), BASE + Fx::from_int(3));

    run.ok(Op::Add(add(province(0), STABILITY, 7, 9)));
    assert_eq!(run.rows(), 4);
    assert_eq!(run.total(province(0), run.at()), BASE + Fx::from_int(7));
    assert_eq!(run.total(country(0), run.at()), BASE + Fx::from_int(100));
    let items = run.items(province(0), STABILITY, run.at());
    assert_eq!(
        items
            .iter()
            .map(|item| (item.source, item.amount, item.since))
            .collect::<Vec<_>>(),
        [(3, Fx::from_int(-2), 1), (7, Fx::from_int(9), 4)],
        "ascending by source, the replaced one with its new start"
    );
    assert_eq!(
        run.outcomes(),
        [
            ContributionOutcome::Added,
            ContributionOutcome::Added,
            ContributionOutcome::Added,
            ContributionOutcome::Added,
            ContributionOutcome::Replaced,
        ]
    );
}

#[test]
fn fading_is_linear_towards_the_neutral_value_of_the_layer() {
    let mut run = Run::new();
    let fading = |source, layer, amount: Fx, fade: Fx| {
        let mut add = add(province(0), STABILITY, source, 0);
        add.layer = layer;
        add.amount = amount;
        add.fade = fade;
        Op::Add(add)
    };
    run.ok(fading(1, Layer::Flat, Fx::from_int(10), Fx::from_int(3)));
    run.ok(fading(2, Layer::Flat, Fx::from_int(-6), Fx::from_int(3)));
    run.ok(fading(3, Layer::Multiply, fx(15_000), fx(1_000)));
    let amounts = |run: &Run, tick: u64| -> BTreeMap<u32, Fx> {
        run.items(province(0), STABILITY, tick)
            .into_iter()
            .map(|item| (item.source, item.amount))
            .collect()
    };
    // Written at ticks 0, 1 and 2; asked about one interval after each.
    assert_eq!(amounts(&run, FADE_INTERVAL)[&1], Fx::from_int(7));
    assert_eq!(amounts(&run, 1 + FADE_INTERVAL)[&2], Fx::from_int(-3));
    assert_eq!(amounts(&run, 2 + FADE_INTERVAL)[&3], fx(14_000));
    // Half an interval is half of the fade.
    assert_eq!(amounts(&run, FADE_INTERVAL / 2)[&1], fx(85_000));
    // -6 is gone after two intervals, 10 after three and a third, 1.5 after five.
    let there = |tick: u64| amounts(&run, tick).into_keys().collect::<Vec<_>>();
    assert_eq!(there(2 * FADE_INTERVAL), [1, 2, 3]);
    assert_eq!(there(1 + 2 * FADE_INTERVAL), [1, 3]);
    assert_eq!(there(99), [1, 3]);
    assert_eq!(there(100), [3]);
    assert_eq!(there(2 + 5 * FADE_INTERVAL), Vec::<u32>::new());
    // Before it was written, a contribution is not there.
    assert_eq!(there(0), [1]);
}

#[test]
fn a_contribution_is_gone_from_its_end_tick_on() {
    let mut run = Run::new();
    let mut short = add(province(1), STABILITY, 4, 8);
    short.lasts = 5;
    run.ok(Op::Add(short));
    let items = run.items(province(1), STABILITY, 4);
    assert_eq!(items[0].until, Some(5));
    assert_eq!(run.items(province(1), STABILITY, 5), []);
    assert_eq!(run.total(province(1), 5), BASE);
    assert_eq!(run.rows(), 1, "nothing walks the rows until a sweep does");
}

#[test]
fn layers_stack_on_the_base_as_modifiers_do() {
    let mut run = Run::new();
    for (source, layer, amount) in [
        (1, Layer::Multiply, fx(20_000)),
        (2, Layer::Increase, fx(2_500)),
        (3, Layer::Flat, Fx::from_int(10)),
        (4, Layer::Increase, fx(2_500)),
    ] {
        let mut line = add(province(0), STABILITY, source, 0);
        line.layer = layer;
        line.amount = amount;
        run.ok(Op::Add(line));
    }
    // (50 + 10) * (1 + 0.5) * 2
    assert_eq!(run.total(province(0), run.at()), Fx::from_int(180));
}

#[test]
fn a_full_subject_or_table_refuses_a_command_and_drops_an_event() {
    let mut run = Run::new();
    let limit = u32::try_from(SUBJECT_LIMIT).unwrap();
    for source in 0..limit {
        run.ok(Op::Add(add(province(0), source % 3, source, 1)));
    }
    assert_eq!(run.table().count_of(province(0).row(0)), SUBJECT_LIMIT);

    // The 33rd: a command is refused with the reason.
    let one_more = add(province(0), STABILITY, limit, 1);
    assert_eq!(
        run.run(Op::Add(one_more)),
        CommandOutcome::Rejected {
            key: "contribution.subject_full".to_owned()
        }
    );
    // Without a check (an event) it is dropped and said so.
    run.outcomes();
    run.sim.drain_notifications();
    run.ok(Op::Add(Add {
        checked: false,
        ..one_more
    }));
    assert_eq!(
        run.outcomes(),
        [ContributionOutcome::Dropped(
            Denial::new("contribution.subject_full")
                .with_param("limit", DenialValue::Int(i64::from(limit)))
        )]
    );
    let notes = run.sim.drain_notifications().items;
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].key, "contribution.dropped");
    assert_eq!(run.rows(), SUBJECT_LIMIT);

    // Replacing what a source already has needs no room.
    run.ok(Op::Add(add(province(0), STABILITY, 1, 5)));
    assert_eq!(run.outcomes(), [ContributionOutcome::Replaced]);

    // The table limit the game gives stops another subject.
    let mut other = add(province(1), STABILITY, 1, 1);
    other.limit = limit;
    assert_eq!(
        run.run(Op::Add(other)),
        CommandOutcome::Rejected {
            key: "contribution.table_full".to_owned()
        }
    );
    other.limit = limit + 1;
    run.ok(Op::Add(other));
    assert_eq!(run.rows(), SUBJECT_LIMIT + 1);
}

#[test]
fn a_command_on_a_world_without_the_table_is_refused() {
    let snapshot = World::new().snapshot();
    let denial = check_contribution(&snapshot, province(0).row(0), 1, 1, 10).unwrap_err();
    assert_eq!(denial.key, "contribution.unavailable");
}

#[test]
fn a_sweep_removes_what_is_gone_and_reports_it_so_the_totals_follow() {
    let mut run = Run::new();
    let mut ending = add(province(0), STABILITY, 1, 8);
    ending.lasts = 3;
    let mut also_ending = add(province(0), STABILITY, 2, 4);
    also_ending.lasts = 3;
    let mut fading = add(country(1), STABILITY, 1, 1);
    fading.fade = Fx::from_int(30);
    run.ok(Op::Add(ending));
    run.ok(Op::Add(also_ending));
    run.ok(Op::Add(fading));
    run.ok(Op::Add(add(province(2), STABILITY, 1, 6)));
    run.sim.run_until(10).unwrap();
    assert_eq!(run.rows(), 4);

    run.ok(Op::Sweep { index: 0, count: 1 });
    let swept = run.log.0.lock().unwrap().swept.clone();
    let mut expected = vec![
        (province(0).row(0), STABILITY),
        (country(1).row(0), STABILITY),
    ];
    expected.sort_unstable();
    assert_eq!(swept, [expected], "one pair per subject and key");
    assert_eq!(run.rows(), 1);
    let provinces = run.sim.world().table::<ProvinceTable>().unwrap();
    let first = ProvinceId::new(0, 0);
    assert_eq!(provinces.get_stability(first), Some(BASE));
    assert_eq!(provinces.get_as_of(first), Some(run.at()));
}

#[test]
fn the_shares_of_a_staggered_sweep_cover_every_row() {
    let mut run = Run::new();
    for source in 0..20 {
        let mut line = add(province(source % 3), STABILITY, source, 1);
        line.lasts = 1;
        run.ok(Op::Add(line));
    }
    let count = 7;
    for index in 0..count {
        let before = run.rows();
        run.ok(Op::Sweep { index, count });
        assert!(run.rows() < before, "share {index} had rows of its own");
    }
    assert_eq!(run.rows(), 0);
}

#[test]
fn removing_a_source_says_which_keys_lost_a_line() {
    let mut run = Run::new();
    run.ok(Op::Add(add(province(0), TAX, 5, 1)));
    run.ok(Op::Add(add(province(0), STABILITY, 5, 2)));
    run.ok(Op::Add(add(province(0), STABILITY, 6, 4)));
    run.ok(Op::RemoveSource {
        on: province(0),
        source: 5,
    });
    assert_eq!(run.log.0.lock().unwrap().keys, [vec![STABILITY, TAX]]);
    assert_eq!(run.total(province(0), run.at()), BASE + Fx::from_int(4));
    run.ok(Op::Remove {
        on: province(0),
        key: STABILITY,
        source: 6,
    });
    assert_eq!(run.rows(), 0);
}

#[test]
fn a_removed_row_takes_its_contributions_and_a_new_one_on_the_slot_has_none() {
    let mut run = Run::new();
    run.ok(Op::Add(add(province(1), STABILITY, 1, 5)));
    run.ok(Op::Add(add(province(1), TAX, 1, 5)));
    run.ok(Op::Delete {
        on: province(1),
        clean: true,
    });
    assert_eq!(run.rows(), 0);
    run.ok(Op::Insert { country: false });
    let reused = ProvinceId::new(1, 1).to_raw();
    assert_eq!(
        run.sim
            .world()
            .table::<ProvinceTable>()
            .unwrap()
            .ids()
            .filter(|id| id.to_raw() == reused)
            .count(),
        1,
        "the slot was reused"
    );
    assert_eq!(run.table().count_of(province(1).row(1)), 0);
}

#[test]
fn a_reference_to_the_earlier_row_of_a_slot_touches_nothing_of_the_new_one() {
    let mut run = Run::new();
    run.ok(Op::Add(add(province(1), STABILITY, 1, 5)));
    run.ok(Op::Delete {
        on: province(1),
        clean: true,
    });
    run.ok(Op::Insert { country: false });
    run.ok(Op::Add(add(province(1), STABILITY, 1, 7)));
    let new = province(1).row(1);
    let lines = |run: &Run| {
        run.table()
            .all_at(new, run.at())
            .map(|item| (item.key, item.source, item.amount))
            .collect::<Vec<_>>()
    };
    let expected = [(STABILITY, 1, Fx::from_int(7))];
    assert_eq!(lines(&run), expected);
    let old = province(1).row(0);
    assert_eq!(run.table().count_of(old), 0);

    let remove = Call::Remove {
        key: STABILITY,
        source: 1,
    };
    assert_eq!(run.poke(province(1), 0, remove), "false");
    let by_source = Call::RemoveSource { source: 1 };
    assert_eq!(run.poke(province(1), 0, by_source), "[]");
    assert_eq!(run.poke(province(1), 0, Call::RemoveAll), "[]");
    assert_eq!(lines(&run), expected);

    // Adding through it neither replaces the new row's line nor adds another.
    for source in [1, 2] {
        let add = Call::Add {
            key: STABILITY,
            source,
        };
        assert_eq!(run.poke(province(1), 0, add), "error", "source {source}");
        let denial =
            check_contribution(&run.sim.snapshot(), old, STABILITY, source, 1000).unwrap_err();
        assert_eq!(denial.key, "contribution.stale_subject");
    }
    assert_eq!(lines(&run), expected);
    assert_eq!(run.rows(), 1);

    // The reference of the new row works.
    assert_eq!(run.poke(province(1), 1, remove), "true");
    assert_eq!(run.rows(), 0);
}

#[test]
fn what_an_earlier_row_left_behind_yields_to_the_new_one() {
    // No invariant: the rows of the removed province stay behind on purpose.
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .register_command::<Op>()
        .unwrap()
        .register_command::<Poke>()
        .unwrap();
    let mut sim = builder.build(world()).unwrap();
    let log = Arc::new(Log::default());
    sim.set_probe(Some(log.clone()));
    let mut run = Run { sim, log, seq: 0 };

    run.ok(Op::Add(add(province(1), STABILITY, 1, 5)));
    run.ok(Op::Add(add(province(1), TAX, 1, 5)));
    run.ok(Op::Delete {
        on: province(1),
        clean: false,
    });
    run.ok(Op::Insert { country: false });
    let remove = Call::Remove {
        key: STABILITY,
        source: 1,
    };
    assert_eq!(run.poke(province(1), 1, remove), "false");
    assert_eq!(
        run.poke(province(1), 1, Call::RemoveSource { source: 1 }),
        "[]"
    );
    let add = Call::Add {
        key: STABILITY,
        source: 1,
    };
    assert_eq!(run.poke(province(1), 1, add), "Added");
    assert_eq!(run.table().count_of(province(1).row(1)), 1);
    assert_eq!(run.rows(), 2);
    // Removing everything of the new row takes the leftover with it.
    assert_eq!(
        run.poke(province(1), 1, Call::RemoveAll),
        format!("[{STABILITY}, {TAX}]")
    );
    assert_eq!(run.rows(), 0);
}

/// Sweeps the monthly share of the day, as the module documentation says to.
fn monthly_sweep(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if let Some(slice) = Schedule::monthly().staggered().slice_at(ctx.info()) {
        ctx.sweep_contributions(slice)?;
    }
    Ok(())
}

#[test]
fn a_system_that_declares_the_table_sweeps_it_over_a_month() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .register_command::<Op>()
        .unwrap()
        .add_system(SystemSpec::exclusive(
            "test.sweep",
            Schedule::daily(),
            contribution::access(Access::new()),
            monthly_sweep,
        ))
        .unwrap()
        .add_invariant(contribution_invariant())
        .unwrap();
    let mut sim = builder.build(world()).unwrap();
    for source in 0..60 {
        let mut line = add(province(source % 3), STABILITY, source, 1);
        line.lasts = 1;
        sim.submit(Issuer(1), u64::from(source), Op::Add(line))
            .unwrap();
    }
    let rows = |sim: &Sim| {
        sim.world()
            .table::<ContributionTable>()
            .unwrap()
            .row_count()
    };
    sim.run_until(10).unwrap();
    assert!(
        (1..60).contains(&rows(&sim)),
        "a share a day: {} rows",
        rows(&sim)
    );
    // Two months of days, so every share ran after the rows had ended.
    sim.run_until(62).unwrap();
    assert_eq!(rows(&sim), 0);
}

#[test]
fn a_contribution_left_behind_halts_the_simulation() {
    let mut run = Run::new();
    run.ok(Op::Add(add(country(1), STABILITY, 1, 5)));
    run.submit(Op::Delete {
        on: country(1),
        clean: false,
    })
    .unwrap();
    let error = run.sim.step().unwrap_err();
    assert!(
        matches!(&error, TickError::Invariant { violation, .. }
            if violation.name == CONTRIBUTION_INVARIANT && violation.message.contains("`country`")),
        "{error}"
    );
}

#[test]
fn a_written_total_is_explained_at_the_tick_it_was_written() {
    let mut run = Run::new();
    let mut fading = add(province(0), STABILITY, 1, 20);
    fading.fade = Fx::from_int(6);
    let mut ending = add(province(0), STABILITY, 2, 3);
    ending.lasts = 40;
    run.ok(Op::Add(fading));
    run.sim.run_until(15).unwrap();
    run.ok(Op::Add(ending));
    run.sim.run_until(200).unwrap();
    let provinces = run.sim.world().table::<ProvinceTable>().unwrap();
    let first = ProvinceId::new(0, 0);
    let as_of = provinces.get_as_of(first).unwrap();
    let written = provinces.get_stability(first).unwrap();
    assert_eq!(as_of, 15);
    assert_eq!(written, BASE + Fx::from_int(17 + 3));
    assert_eq!(run.total(province(0), as_of), written);
    let lines: Fx = run
        .items(province(0), STABILITY, as_of)
        .iter()
        .map(|item| item.amount)
        .sum();
    assert_eq!(BASE + lines, written);
    assert_eq!(run.total(province(0), 200), BASE, "the live value moved on");
}

#[test]
fn a_spec_that_cannot_be_a_row_is_an_error() {
    struct Bad(u8);
    impl Command for Bad {
        const KIND: &'static str = "test.bad";
        fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
            out.write_u8(self.0);
        }
        fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
            Ok(Bad(input.read_u8()?))
        }
        fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
            Ok(())
        }
        fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
            let good = ContributionSpec::new(province(0).row(0), 1, 1, Fx::ONE);
            let spec = match self.0 {
                0 => ContributionSpec {
                    subject: province(u32::MAX).row(0),
                    ..good
                },
                1 => ContributionSpec {
                    key: u32::MAX,
                    ..good
                },
                2 => ContributionSpec {
                    source: u32::MAX,
                    ..good
                },
                3 => good.fading(Fx::from_int(-1)),
                4 => good.until(ctx.tick()),
                _ => good.until(NO_END),
            };
            ctx.add_contribution(spec, 10)
                .map(|_| ())
                .map_err(|_| Denial::new("bad.spec"))
        }
    }
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder.register_command::<Bad>().unwrap();
    let mut sim = builder.build(world()).unwrap();
    for case in 0..6 {
        sim.submit(Issuer(1), u64::from(case), Bad(case)).unwrap();
        sim.step().unwrap();
        let outcome = &sim.command_log().records().last().unwrap().outcome;
        assert_eq!(
            *outcome == CommandOutcome::Applied,
            case == 5,
            "case {case}"
        );
    }
    let table = sim.world().table::<ContributionTable>().unwrap();
    assert_eq!(table.row_count(), 1);
}

#[test]
fn two_names_with_one_tag_are_reported() {
    assert_eq!(name_collision(["opinion", "stability", "opinion"]), None);
    assert_ne!(name_tag("opinion"), name_tag("stability"));
    // With 32 bits, a few hundred thousand names are sure to hold a collision.
    let names: Vec<String> = (0..400_000).map(|n| format!("name_{n}")).collect();
    let (first, second) =
        name_collision(names.iter().map(String::as_str)).expect("a collision among the names");
    assert_ne!(first, second);
    assert_eq!(name_tag(first), name_tag(second));
}

// --- property ---------------------------------------------------------------------------

/// What the table should hold: `(subject, key, source)` to the line and the tick
/// it was written at.
type Model = BTreeMap<(Subject, u32, u32), (Add, u64)>;

/// The amount of a model line at `tick`, worked out on its own.
fn expected(line: &Add, since: u64, tick: u64) -> Option<Fx> {
    if tick < since || (line.lasts > 0 && tick >= since + line.lasts) {
        return None;
    }
    let mut amount = line.amount.raw();
    if line.fade.raw() > 0 {
        let neutral = line.layer.neutral().raw();
        let lost = line.fade.raw() * i64::try_from(tick - since).unwrap() / 30;
        let distance = amount - neutral;
        if distance.abs() <= lost {
            return None;
        }
        amount -= distance.signum() * lost;
    }
    Some(Fx::from_raw(amount))
}

fn stacked(model: &Model, on: Subject, key: u32, tick: u64) -> Fx {
    let mut sums = LayerSums::default();
    let mut multipliers = Vec::new();
    for ((subject, line_key, _), (line, since)) in model {
        if (*subject, *line_key) == (on, key)
            && let Some(amount) = expected(line, *since, tick)
        {
            sums.add(line.layer, amount);
            if line.layer == Layer::Multiply {
                multipliers.push(amount);
            }
        }
    }
    sums.apply(BASE, multipliers.into_iter()).multiplied
}

fn any_subject() -> impl Strategy<Value = Subject> {
    prop_oneof![
        (0..PROVINCES).prop_map(province),
        (0..COUNTRIES).prop_map(country),
    ]
}

fn any_add(layered: bool) -> impl Strategy<Value = Add> {
    let layer = if layered {
        prop_oneof![
            Just(Layer::Flat),
            Just(Layer::Increase),
            Just(Layer::Multiply)
        ]
        .boxed()
    } else {
        Just(Layer::Flat).boxed()
    };
    (
        any_subject(),
        1..3u32,
        0..6u32,
        layer,
        -30_000..30_000i64,
        prop_oneof![Just(0i64), 1..20_000i64],
        prop_oneof![Just(0u64), 1..40u64],
    )
        .prop_map(|(on, key, source, layer, amount, fade, lasts)| Add {
            layer,
            amount: Fx::from_raw(amount),
            fade: Fx::from_raw(fade),
            lasts,
            ..add(on, key, source, 0)
        })
}

fn any_op(layered: bool) -> impl Strategy<Value = (Op, u64)> {
    let op = prop_oneof![
        6 => any_add(layered).prop_map(Op::Add),
        1 => (any_subject(), 1..3u32, 0..6u32)
            .prop_map(|(on, key, source)| Op::Remove { on, key, source }),
        1 => (any_subject(), 0..6u32).prop_map(|(on, source)| Op::RemoveSource { on, source }),
        2 => (0..3u64).prop_map(|index| Op::Sweep { index, count: 3 }),
    ];
    // The ticks to wait after it.
    (op, 0..25u64)
}

fn check_against_model(ops: Vec<(Op, u64)>, flat_only: bool) -> Result<(), TestCaseError> {
    let mut run = Run::new();
    let mut model = Model::new();
    for (op, wait) in ops {
        run.ok(op);
        let now = run.at();
        match op {
            Op::Add(line) => {
                model.insert((line.on, line.key, line.source), (line, now));
            }
            Op::Remove { on, key, source } => {
                model.remove(&(on, key, source));
            }
            Op::RemoveSource { on, source } => {
                model.retain(|(subject, _, line), _| (*subject, *line) != (on, source));
            }
            Op::Sweep { index, count } => {
                // Which rows a share owns is the table's business; what it may
                // remove is only what is gone.
                let _ = (index, count);
            }
            Op::Delete { .. } | Op::Insert { .. } => unreachable!("not generated"),
        }
        run.sim.run_until(now + 1 + wait).unwrap();
        for on in [
            province(0),
            province(1),
            province(2),
            country(0),
            country(1),
        ] {
            let tick = run.at();
            for key in [STABILITY, TAX] {
                let total = run.table().total_at(on.row(0), key, BASE, tick);
                prop_assert_eq!(total, stacked(&model, on, key, tick));
                if flat_only {
                    let lines: Fx = run
                        .items(on, key, tick)
                        .iter()
                        .map(|item| item.amount)
                        .sum();
                    prop_assert_eq!(total, BASE + lines);
                }
            }
            // The written total is explained by the lines at the tick it carries.
            let (written, as_of) = if on.country {
                let table = run.sim.world().table::<CountryTable>().unwrap();
                let id = CountryId::new(on.index, 0);
                (table.get_stability(id), table.get_as_of(id))
            } else {
                let table = run.sim.world().table::<ProvinceTable>().unwrap();
                let id = ProvinceId::new(on.index, 0);
                (table.get_stability(id), table.get_as_of(id))
            };
            prop_assert_eq!(written, Some(run.total(on, as_of.unwrap())));
        }
    }
    // Everything sweeps away what is gone and nothing else.
    run.ok(Op::Sweep { index: 0, count: 1 });
    let now = run.at();
    let there = model
        .values()
        .filter(|(line, since)| expected(line, *since, now).is_some())
        .count();
    prop_assert_eq!(run.rows(), there);
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn a_total_is_the_sum_of_its_lines(ops in prop::collection::vec(any_op(false), 1..40)) {
        check_against_model(ops, true)?;
    }

    #[test]
    fn a_layered_total_is_its_lines_stacked(ops in prop::collection::vec(any_op(true), 1..40)) {
        check_against_model(ops, false)?;
    }
}
