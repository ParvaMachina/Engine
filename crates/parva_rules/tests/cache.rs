//! The reactive cache and evaluation hoisting: hits and invalidation, volatile rules,
//! verification, and the property that caching never changes an answer.

mod common;

use std::cell::RefCell;
use std::collections::BTreeMap;

use common::{ctx, large_world, schema, scopes, world};
use parva_rules::{
    ColumnRef, Ctx, DataSource, MemorySource, Moment, Program, Quantifier, RuleCache,
    ScopeScanSpec, ScopeSwitchSpec, Trigger, TriggerSpec, Value, compile, compile_trigger,
};
use parva_sim::Fx;
use proptest::prelude::*;

fn col(table: &'static str, column: &'static str) -> ColumnRef {
    ColumnRef { table, column }
}

fn cond(source: &str) -> TriggerSpec {
    TriggerSpec::condition(source)
}

fn scan(
    scope: &str,
    filter: Option<&str>,
    quantifier: Quantifier,
    then: TriggerSpec,
) -> TriggerSpec {
    TriggerSpec::Scan {
        scan: ScopeScanSpec {
            scope: scope.to_string(),
            filter: filter.map(str::to_string),
            quantifier,
        },
        then: Box::new(then),
    }
}

fn trigger(spec: &TriggerSpec) -> Trigger {
    compile_trigger(spec, &schema()).unwrap_or_else(|error| panic!("should compile: {error}"))
}

fn program(source: &str) -> Program {
    compile(source, &schema()).unwrap()
}

#[test]
fn a_value_is_computed_once_until_what_it_reads_changes() {
    let mut data = world();
    let scopes = scopes();
    let program = program("province.owner.stability * 2");
    let mut cache = RuleCache::new();

    let first = cache.eval(1, &program, &ctx(&data, &scopes));
    assert_eq!(first, Value::Fx(Fx::from_int(120)));
    let second = cache.eval(1, &program, &ctx(&data, &scopes));
    assert_eq!(second, first);
    assert_eq!((cache.stats().hits, cache.stats().misses), (1, 1));
    assert_eq!(cache.len(), 1);

    // The answer does not depend on scopes the rule does not read.
    let other_actor = [Some(1), Some(0), Some(0)];
    cache.eval(1, &program, &ctx(&data, &other_actor));
    assert_eq!(cache.stats().hits, 2);
    // It does depend on the province.
    let other_province = [Some(0), Some(1), Some(1)];
    let value = cache.eval(1, &program, &ctx(&data, &other_province));
    assert_eq!(value, Value::Fx(Fx::from_int(70)));
    assert_eq!(cache.len(), 2);

    // A column it does not read changes: nothing is dropped.
    data.set_fx("country", "treasury", 0, Fx::from_int(1));
    assert_eq!(cache.invalidate_columns([col("country", "treasury")]), 0);
    // A column it reads changes: both entries (one per province) go.
    data.set_fx("country", "stability", 0, Fx::from_int(70));
    assert_eq!(cache.invalidate_columns([col("country", "stability")]), 2);
    assert!(cache.is_empty());
    assert_eq!(
        cache.eval(1, &program, &ctx(&data, &scopes)),
        Value::Fx(Fx::from_int(140))
    );
}

#[test]
fn owners_do_not_share_entries() {
    let data = world();
    let scopes = scopes();
    let a = program("actor.stability");
    let b = program("target.stability");
    let mut cache = RuleCache::new();
    assert_eq!(
        cache.eval(1, &a, &ctx(&data, &scopes)),
        Value::Fx(Fx::from_int(60))
    );
    assert_eq!(
        cache.eval(2, &b, &ctx(&data, &scopes)),
        Value::Fx(Fx::from_int(35))
    );
    assert_eq!(cache.invalidate_owner(1), 1);
    assert_eq!(cache.len(), 1);
    cache.clear();
    assert!(cache.is_empty());
}

#[test]
fn rules_that_read_the_clock_or_events_bypass_the_cache() {
    let mut data = world();
    let scopes = scopes();
    let mut cache = RuleCache::new();
    let clock = program("year() >= 1444");
    let event = program("had_event(\"plague\", 30)");
    for _ in 0..2 {
        cache.eval(1, &clock, &ctx(&data, &scopes));
        cache.eval(2, &event, &ctx(&data, &scopes));
    }
    assert_eq!(cache.stats().bypassed, 4);
    assert!(cache.is_empty());
    // So the answer follows the data without any report.
    assert_eq!(
        cache.eval(1, &clock, &ctx(&data, &scopes)),
        Value::Bool(false)
    );
    data.set_moment(Moment {
        tick: 1,
        year: 1500,
        month: 1,
        day: 1,
    });
    assert_eq!(
        cache.eval(1, &clock, &ctx(&data, &scopes)),
        Value::Bool(true)
    );

    let clocked = trigger(&TriggerSpec::All(vec![cond("year() > 1")]));
    cache.evaluate_trigger(3, &clocked, &ctx(&data, &scopes));
    assert!(cache.is_empty());
}

#[test]
fn trigger_outcomes_are_cached_and_follow_row_changes() {
    let mut data = large_world();
    let scopes = scopes();
    // Every province has a level of at least 1.
    let all_leveled = trigger(&scan(
        "province",
        None,
        Quantifier::All,
        cond("province.level >= 1"),
    ));
    let mut cache = RuleCache::new();
    let held = cache.evaluate_trigger(7, &all_leveled, &ctx(&data, &scopes));
    assert!(held.holds);
    assert!(
        cache
            .evaluate_trigger(7, &all_leveled, &ctx(&data, &scopes))
            .holds
    );
    assert_eq!(cache.stats().hits, 1);

    // A province without any data appears; no column the trigger reads was written, but
    // the set of rows it scans changed: the host reports the table.
    data.add_row("province", 9);
    assert_eq!(cache.invalidate_table("province"), 1);
    let now = cache.evaluate_trigger(7, &all_leveled, &ctx(&data, &scopes));
    assert!(!now.holds);
    assert_eq!(now, all_leveled.evaluate(&ctx(&data, &scopes)));

    // A trigger over other tables is not touched by it.
    let countries = trigger(&scan(
        "actor",
        None,
        Quantifier::Any,
        cond("actor.stability > 50"),
    ));
    cache.evaluate_trigger(8, &countries, &ctx(&data, &scopes));
    let before = cache.len();
    assert_eq!(cache.invalidate_table("province"), 1);
    assert_eq!(cache.len(), before - 1);
}

#[test]
fn verification_records_a_change_nobody_reported() {
    let mut data = world();
    let scopes = scopes();
    let program = program("actor.stability + 1");
    let mut cache = RuleCache::new();
    cache.set_verify(true);
    cache.eval(1, &program, &ctx(&data, &scopes));
    cache.eval(1, &program, &ctx(&data, &scopes));
    assert!(cache.mismatches().is_empty());

    data.set_fx("country", "stability", 0, Fx::from_int(10));
    let value = cache.eval(1, &program, &ctx(&data, &scopes));
    // The answer is the right one, and the stale entry is on record.
    assert_eq!(value, Value::Fx(Fx::from_int(11)));
    assert_eq!(cache.mismatches().len(), 1);
    let mismatch = &cache.mismatches()[0];
    assert_eq!(mismatch.key.owner(), 1);
    // The entry was replaced: the next lookup is a clean hit.
    cache.eval(1, &program, &ctx(&data, &scopes));
    assert_eq!(cache.mismatches().len(), 1);
}

#[test]
fn verification_changes_no_answer() {
    let data = large_world();
    let scopes = scopes();
    let t = trigger(&scan(
        "province",
        Some("province.owner == actor"),
        Quantifier::AtLeast(2),
        cond("province.level >= 2"),
    ));
    let mut plain = RuleCache::new();
    let mut verified = RuleCache::new();
    verified.set_verify(true);
    for _ in 0..3 {
        assert_eq!(
            plain.evaluate_trigger(1, &t, &ctx(&data, &scopes)),
            verified.evaluate_trigger(1, &t, &ctx(&data, &scopes))
        );
    }
    assert!(verified.mismatches().is_empty());
}

// --- Hoisting -------------------------------------------------------------------------------

/// A data source that counts the cells read from each column.
struct Counting<'a> {
    inner: &'a MemorySource,
    reads: RefCell<BTreeMap<ColumnRef, usize>>,
}

impl<'a> Counting<'a> {
    fn new(inner: &'a MemorySource) -> Counting<'a> {
        Counting {
            inner,
            reads: RefCell::new(BTreeMap::new()),
        }
    }

    fn count(&self, table: &'static str, column: &'static str) -> usize {
        self.reads
            .borrow()
            .get(&col(table, column))
            .copied()
            .unwrap_or(0)
    }
}

impl DataSource for Counting<'_> {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        *self.reads.borrow_mut().entry(column).or_insert(0) += 1;
        self.inner.read(column, row)
    }

    fn moment(&self) -> Moment {
        self.inner.moment()
    }

    fn event_age(&self, id: &str, table: &'static str, row: u32) -> Option<u64> {
        self.inner.event_age(id, table, row)
    }

    fn rows(&self, table: &'static str, limit: usize) -> Vec<u32> {
        self.inner.rows(table, limit)
    }
}

#[test]
fn work_that_does_not_depend_on_the_scanned_row_is_done_once() {
    let data = large_world();
    let scopes = scopes();
    // `actor.treasury` is the same for every province; `province.level` is not.
    let t = trigger(&scan(
        "province",
        None,
        Quantifier::All,
        cond("actor.treasury > 100 and province.level >= 1"),
    ));

    let plain_source = Counting::new(&data);
    let plain = t.evaluate(&Ctx::new(&plain_source, &scopes));
    assert!(plain.holds);
    assert_eq!(plain_source.count("country", "treasury"), 5);
    assert_eq!(plain_source.count("province", "level"), 5);

    let hoisted_source = Counting::new(&data);
    let hoisted = t.evaluate_hoisted(&Ctx::new(&hoisted_source, &scopes));
    assert_eq!(hoisted, plain);
    assert_eq!(hoisted_source.count("country", "treasury"), 1);
    assert_eq!(hoisted_source.count("province", "level"), 5);
}

#[test]
fn hoisting_reaches_into_filters_and_nested_scans() {
    let data = large_world();
    let scopes = scopes();
    let t = trigger(&scan(
        "province",
        Some("target.stability > 10"),
        Quantifier::All,
        scan(
            "target",
            None,
            Quantifier::Any,
            cond("province.level >= 1 and actor.stability > 10"),
        ),
    ));
    let plain_source = Counting::new(&data);
    let hoisted_source = Counting::new(&data);
    let plain = t.evaluate(&Ctx::new(&plain_source, &scopes));
    let hoisted = t.evaluate_hoisted(&Ctx::new(&hoisted_source, &scopes));
    assert_eq!(plain, hoisted);
    assert!(plain.holds);
    // The filter reads `target.stability` once per province; hoisted, once.
    assert_eq!(plain_source.count("country", "stability"), 10);
    assert_eq!(hoisted_source.count("country", "stability"), 2);
}

// --- Caching never changes an answer ---------------------------------------------------------

const PROGRAMS: [&str; 7] = [
    "province.owner.stability > 40 and province.level >= 2",
    "actor.treasury + target.treasury * 2",
    "if(province.coastal, province.population, actor.rank * 10)",
    "province.owner == actor",
    "clamp(province.owner.treasury, 10, 100)",
    "province.owner.capital.level",
    "max(actor.stability, target.stability) - province.level",
];

fn triggers() -> Vec<Trigger> {
    vec![
        trigger(&scan(
            "province",
            Some("province.owner == actor"),
            Quantifier::AtLeast(2),
            cond("province.level >= 2"),
        )),
        trigger(&TriggerSpec::All(vec![
            cond("actor.stability > 30"),
            TriggerSpec::Not(Box::new(scan(
                "province",
                None,
                Quantifier::Any,
                cond("province.coastal and province.owner.treasury > 50"),
            ))),
        ])),
        trigger(&TriggerSpec::Switch {
            switch: ScopeSwitchSpec {
                scope: "target".to_string(),
                from: "province.owner".to_string(),
            },
            then: Box::new(cond("target.stability > actor.stability")),
        }),
        trigger(&scan(
            "province",
            None,
            Quantifier::All,
            cond("actor.treasury > 10 and province.level >= 1"),
        )),
    ]
}

#[derive(Clone, Debug)]
enum Op {
    SetFx(u8, u32, i64),
    SetCoastal(u32, bool),
    SetOwner(u32, Option<u32>),
    AddRow(u32),
    Eval(usize, [Option<u32>; 3]),
    Trigger(usize, [Option<u32>; 3]),
}

/// Few distinct bindings, so that the same question is asked again and the cache is used.
fn binding() -> impl Strategy<Value = [Option<u32>; 3]> {
    [
        prop_oneof![8 => (0..2u32).prop_map(Some), 1 => Just(None)],
        prop_oneof![8 => (0..3u32).prop_map(Some), 1 => Just(None)],
        prop_oneof![8 => (0..2u32).prop_map(Some), 1 => Just(None)],
    ]
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => (0..4u8, 0..5u32, -50..200i64).prop_map(|(c, r, v)| Op::SetFx(c, r, v)),
        1 => (0..5u32, any::<bool>()).prop_map(|(r, v)| Op::SetCoastal(r, v)),
        1 => (0..5u32, prop::option::of(0..3u32)).prop_map(|(r, o)| Op::SetOwner(r, o)),
        1 => (5..9u32).prop_map(Op::AddRow),
        3 => (0..PROGRAMS.len(), binding()).prop_map(|(p, b)| Op::Eval(p, b)),
        3 => (0..4usize, binding()).prop_map(|(t, b)| Op::Trigger(t, b)),
    ]
}

fn apply(data: &mut MemorySource, cache: &mut RuleCache, op: &Op) {
    match *op {
        Op::SetFx(which, row, value) => {
            // Countries are rows 0..3 (the standard world has 0 and 1), provinces 0..5.
            let (table, column, row) = match which {
                0 => ("country", "stability", row % 3),
                1 => ("country", "treasury", row % 3),
                2 => ("province", "level", row),
                _ => ("province", "population", row),
            };
            data.set_fx(table, column, row, Fx::from_int(value));
            cache.invalidate_columns([col(table, column)]);
        }
        Op::SetCoastal(row, value) => {
            data.set_bool("province", "coastal", row, value);
            cache.invalidate_columns([col("province", "coastal")]);
        }
        Op::SetOwner(row, owner) => {
            data.set_row("province", "owner", row, owner);
            cache.invalidate_columns([col("province", "owner")]);
        }
        Op::AddRow(row) => {
            data.add_row("province", row);
            cache.invalidate_table("province");
        }
        Op::Eval(..) | Op::Trigger(..) => {}
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn cached_evaluation_equals_uncached_evaluation(
        ops in proptest::collection::vec(op(), 1..60),
    ) {
        let programs: Vec<Program> = PROGRAMS.iter().map(|source| program(source)).collect();
        let triggers = triggers();
        let mut data = large_world();
        let mut cache = RuleCache::new();
        cache.set_verify(true);
        for op in &ops {
            apply(&mut data, &mut cache, op);
            match op {
                Op::Eval(index, scopes) => {
                    let ctx = ctx(&data, scopes);
                    let cached = cache.eval(*index as u32, &programs[*index], &ctx);
                    prop_assert_eq!(cached, programs[*index].eval(&ctx), "{}", PROGRAMS[*index]);
                }
                Op::Trigger(index, scopes) => {
                    let ctx = ctx(&data, scopes);
                    let plain = triggers[*index].evaluate(&ctx);
                    let cached = cache.evaluate_trigger(100 + *index as u32, &triggers[*index], &ctx);
                    prop_assert_eq!(cached, plain, "trigger {}", index);
                    // Hoisting is an optimisation of the same evaluation.
                    prop_assert_eq!(triggers[*index].evaluate_hoisted(&ctx), plain);
                    prop_assert_eq!(triggers[*index].explain(&ctx).value, Value::Bool(plain.holds));
                }
                _ => {}
            }
        }
        // Every hit was recomputed and agreed: the reports were complete.
        prop_assert!(cache.mismatches().is_empty(), "{:?}", cache.mismatches());
    }
}
