//! Derived attributes: ordering, stacking with modifiers, explanation, cached computation
//! and compile-time errors.

#![allow(missing_docs, dead_code)]

use parva_rules::{
    AttributeErrorKind, AttributeSpec, AttributeSystem, ColumnRef, ExplainKind, MemorySource,
    Modifier, ModifierKey, ModifierKeyDecl, ModifierSet, ModifierSource, ModifierTarget, RuleCache,
    Schema, Stacking, Value, compile_attributes,
};
use parva_rules::{Moment, compile_condition};
use parva_sim::{Fx, Reflect, Table};
use proptest::prelude::*;

#[derive(Table)]
#[table(name = "region", id = RegionId, kind = Static)]
pub struct Region {
    pub tax_rate: Fx,
    #[save(skip)]
    #[derived]
    pub bonus: Fx,
}

#[derive(Table)]
#[table(name = "town", id = TownId, kind = Dynamic)]
pub struct Town {
    pub population: Fx,
    pub level: u32,
    #[relation]
    pub region: RegionId,
    #[relation]
    pub neighbor: TownId,
    #[save(skip)]
    #[derived]
    pub income: Fx,
    #[save(skip)]
    #[derived]
    pub upkeep: Fx,
    #[save(skip)]
    #[derived]
    pub net: Fx,
    #[save(skip)]
    #[derived]
    pub is_big: bool,
}

const INCOME_MOD: ModifierKey = ModifierKey(0);

fn schema() -> Schema {
    Schema::new(&[RegionTable::table_meta(), TownTable::table_meta()])
        .unwrap()
        .with_scope("region", "region")
        .unwrap()
        .with_scope("town", "town")
        .unwrap()
        .modifier_key(ModifierKeyDecl {
            name: "income_mod",
            target: "town",
            stacking: Stacking::capped(Fx::ZERO, Fx::from_int(500)),
        })
        .unwrap()
        .modifier_key(ModifierKeyDecl {
            name: "bonus_mod",
            target: "region",
            stacking: Stacking::unbounded(),
        })
        .unwrap()
}

fn specs() -> Vec<AttributeSpec> {
    vec![
        AttributeSpec::new("town", "net", "town", "town.income - town.upkeep"),
        AttributeSpec::new("town", "upkeep", "town", "town.level * 2"),
        AttributeSpec::new(
            "town",
            "income",
            "town",
            "town.population * 0.1 + town.region.bonus",
        )
        .with_modifier_key("income_mod"),
        AttributeSpec::new("region", "bonus", "region", "region.tax_rate * 10"),
    ]
}

fn world() -> MemorySource {
    let mut data = MemorySource::new();
    data.set_fx("region", "tax_rate", 0, Fx::from_int(2));
    data.set_fx("region", "tax_rate", 1, Fx::from_ratio(1, 2));
    for (row, population, level, region) in [(0, 100, 1, 0), (1, 50, 3, 1), (2, 400, 2, 0)] {
        data.set_fx("town", "population", row, Fx::from_int(population));
        data.set_fx("town", "level", row, Fx::from_int(level));
        data.set_row("town", "region", row, Some(region));
        // Each town's neighbour is the previous one (town 0 has none).
        data.set_row("town", "neighbor", row, row.checked_sub(1));
    }
    data
}

fn col(table: &'static str, column: &'static str) -> ColumnRef {
    ColumnRef { table, column }
}

fn system() -> AttributeSystem {
    compile_attributes(&specs(), &schema()).unwrap()
}

fn income_modifiers() -> ModifierSet {
    let mut set = ModifierSet::new();
    let town = |row| ModifierTarget { table: "town", row };
    set.add(
        town(0),
        INCOME_MOD,
        Modifier::fixed(ModifierSource { kind: 5, id: 1 }, Fx::from_int(10)),
    );
    set.add(
        town(2),
        INCOME_MOD,
        Modifier::increase(ModifierSource { kind: 5, id: 2 }, Fx::from_ratio(1, 2)),
    );
    set
}

fn values(computed: &parva_rules::ComputedAttributes) -> Vec<(String, u32, i64)> {
    computed
        .iter()
        .map(|(column, row, value)| (column.to_string(), row, value.to_int()))
        .collect()
}

#[test]
fn attributes_are_ordered_after_what_they_read() {
    let system = system();
    assert_eq!(
        system
            .columns()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["region.bonus", "town.income", "town.upkeep", "town.net"]
    );
    // The order does not depend on the order of the definitions.
    let mut reversed = specs();
    reversed.reverse();
    let other = compile_attributes(&reversed, &schema()).unwrap();
    assert_eq!(other.columns(), system.columns());
    assert_eq!(system.len(), 4);
    assert!(!system.is_empty());
    let reads: Vec<String> = system.read_set().iter().map(ToString::to_string).collect();
    assert_eq!(
        reads,
        [
            "region.bonus",
            "region.tax_rate",
            "town.income",
            "town.level",
            "town.population",
            "town.region",
            "town.upkeep"
        ]
    );
}

#[test]
fn values_are_computed_for_every_row_in_dependency_order() {
    let computed = system().compute(&world(), &ModifierSet::new());
    assert_eq!(computed.len(), 2 + 3 * 3);
    assert_eq!(
        values(&computed),
        [
            ("region.bonus".to_string(), 0, 20),
            ("region.bonus".to_string(), 1, 5),
            ("town.income".to_string(), 0, 30),
            ("town.income".to_string(), 1, 10),
            ("town.income".to_string(), 2, 60),
            ("town.net".to_string(), 0, 28),
            ("town.net".to_string(), 1, 4),
            ("town.net".to_string(), 2, 56),
            ("town.upkeep".to_string(), 0, 2),
            ("town.upkeep".to_string(), 1, 6),
            ("town.upkeep".to_string(), 2, 4),
        ]
    );
    assert_eq!(computed.get(col("town", "net"), 1), Some(Fx::from_int(4)));
    assert_eq!(computed.get(col("town", "net"), 9), None);
}

#[test]
fn modifiers_stack_on_the_base_and_feed_dependent_attributes() {
    let computed = system().compute(&world(), &income_modifiers());
    // Town 0: 30 + 10 flat. Town 2: 60 * 1.5. Town 1 has no modifier.
    assert_eq!(
        computed.get(col("town", "income"), 0),
        Some(Fx::from_int(40))
    );
    assert_eq!(
        computed.get(col("town", "income"), 1),
        Some(Fx::from_int(10))
    );
    assert_eq!(
        computed.get(col("town", "income"), 2),
        Some(Fx::from_int(90))
    );
    // `net` reads the stacked income, not the base.
    assert_eq!(computed.get(col("town", "net"), 0), Some(Fx::from_int(38)));
    assert_eq!(computed.get(col("town", "net"), 2), Some(Fx::from_int(86)));
}

#[test]
fn the_declared_caps_apply_to_the_attribute() {
    let mut modifiers = ModifierSet::new();
    modifiers.add(
        ModifierTarget {
            table: "town",
            row: 1,
        },
        INCOME_MOD,
        Modifier::multiply(ModifierSource { kind: 1, id: 1 }, Fx::from_int(1000)),
    );
    let computed = system().compute(&world(), &modifiers);
    assert_eq!(
        computed.get(col("town", "income"), 1),
        Some(Fx::from_int(500))
    );
}

#[test]
fn an_attribute_value_is_explained_from_base_to_stacking() {
    let system = system();
    let data = world();
    let modifiers = income_modifiers();
    let computed = system.compute(&data, &modifiers);
    for (column, row) in [("income", 0), ("income", 2), ("net", 0), ("upkeep", 1)] {
        let tree = system
            .explain(col("town", column), row, &data, &modifiers)
            .unwrap();
        assert_eq!(
            tree.value,
            Value::Fx(computed.get(col("town", column), row).unwrap()),
            "{column} #{row}"
        );
        assert_eq!(tree.kind, ExplainKind::Total);
    }
    let tree = system
        .explain(col("town", "income"), 0, &data, &modifiers)
        .unwrap();
    assert_eq!(
        tree.render(),
        "town.income of #0 = 40\n  \
           base = 30\n    \
             town.population * 0.1 + town.region.bonus = 30\n      \
               town.population * 0.1 = 10\n        \
                 town.population = 100\n        \
                 0.1 = 0.1\n      \
               town.region.bonus = 20\n  \
           source 5:1 = 10\n  \
           after flat = 40\n  \
           capped to [0, 500] = 40\n"
    );
    assert_eq!(
        tree.contributing_sources(),
        [ModifierSource { kind: 5, id: 1 }]
    );
    // An attribute without modifiers explains its base only.
    let plain = system
        .explain(col("town", "upkeep"), 1, &data, &modifiers)
        .unwrap();
    assert_eq!(plain.children.len(), 1);
    assert_eq!(plain.children[0].kind, ExplainKind::Base);
    // Not an attribute of this system.
    assert!(
        system
            .explain(col("town", "population"), 0, &data, &modifiers)
            .is_none()
    );
}

#[test]
fn cached_computation_equals_plain_computation() {
    let system = system();
    let modifiers = income_modifiers();
    let mut data = world();
    let mut cache = RuleCache::new();
    let first = system.compute_cached(&mut cache, 100, &data, &modifiers);
    assert_eq!(first, system.compute(&data, &modifiers));
    let stats = cache.stats();
    assert_eq!((stats.hits, stats.misses), (0, 11));

    // Nothing changed: everything is a hit.
    let again = system.compute_cached(&mut cache, 100, &data, &modifiers);
    assert_eq!(again, first);
    assert_eq!(cache.stats().hits, 11);
    assert_eq!(cache.stats().misses, 11);

    // A region's tax rate changes. The host reports the column it wrote; the cache drops
    // the bonus, then the income that reads the bonus, then the net that reads the income.
    data.set_fx("region", "tax_rate", 0, Fx::from_int(3));
    let dropped = cache.invalidate_columns([col("region", "tax_rate")]);
    assert_eq!(dropped, 2 + 3 + 3);
    let after = system.compute_cached(&mut cache, 100, &data, &modifiers);
    assert_eq!(after, system.compute(&data, &modifiers));
    assert_ne!(after, first);
    // The upkeep did not depend on the tax rate and was served from the cache.
    assert_eq!(cache.stats().hits, 11 + 3);
}

#[test]
fn changed_modifiers_are_reported_by_key() {
    let system = system();
    let mut modifiers = income_modifiers();
    let data = world();
    let mut cache = RuleCache::new();
    let before = system.compute_cached(&mut cache, 0, &data, &modifiers);
    modifiers.add(
        ModifierTarget {
            table: "town",
            row: 1,
        },
        INCOME_MOD,
        Modifier::fixed(ModifierSource { kind: 9, id: 9 }, Fx::from_int(7)),
    );
    // The cache cannot see the modifier set: until it is told, it serves the old values.
    let stale = system.compute_cached(&mut cache, 0, &data, &modifiers);
    assert_eq!(stale, before);
    let dropped = system.invalidate_modifier_key(&mut cache, 0, INCOME_MOD);
    assert_eq!(dropped, 3 + 3);
    let fresh = system.compute_cached(&mut cache, 0, &data, &modifiers);
    assert_eq!(fresh, system.compute(&data, &modifiers));
    assert_eq!(fresh.get(col("town", "income"), 1), Some(Fx::from_int(17)));
}

#[test]
fn verification_catches_an_unreported_change() {
    let system = system();
    let modifiers = ModifierSet::new();
    let mut data = world();
    let mut cache = RuleCache::new();
    cache.set_verify(true);
    system.compute_cached(&mut cache, 0, &data, &modifiers);
    assert!(cache.mismatches().is_empty());
    // A write the host forgot to report.
    data.set_fx("town", "level", 0, Fx::from_int(9));
    let result = system.compute_cached(&mut cache, 0, &data, &modifiers);
    // The answer is still right, and the stale entries are on record.
    assert_eq!(result, system.compute(&data, &modifiers));
    let stale: Vec<u32> = cache.mismatches().iter().map(|m| m.key.owner()).collect();
    assert!(!stale.is_empty());
    // Upkeep (owner 2) and net (owner 3) of town 0 were stale; income was not.
    assert!(stale.contains(&2) && stale.contains(&3) && !stale.contains(&1));
}

// --- Compile-time errors --------------------------------------------------------------------

fn error_of(specs: &[AttributeSpec]) -> (String, AttributeErrorKind) {
    let error = compile_attributes(specs, &schema()).unwrap_err();
    (error.attribute, error.kind)
}

fn town_attribute(column: &str, base: &str) -> AttributeSpec {
    AttributeSpec::new("town", column, "town", base)
}

#[test]
fn definitions_are_checked_against_the_schema() {
    assert_eq!(
        error_of(&[AttributeSpec::new("nowhere", "x", "town", "1")]).1,
        AttributeErrorKind::UnknownTable("nowhere".into())
    );
    assert_eq!(
        error_of(&[town_attribute("missing", "1")]).1,
        AttributeErrorKind::UnknownColumn {
            table: "town".into(),
            column: "missing".into()
        }
    );
    // Only derived columns are computed; a stored column is not an attribute.
    assert_eq!(
        error_of(&[town_attribute("population", "1")]),
        (
            "town.population".to_string(),
            AttributeErrorKind::NotDerived("town.population".into())
        )
    );
    assert_eq!(
        error_of(&[town_attribute("is_big", "true")]).1,
        AttributeErrorKind::NotNumber("town.is_big".into())
    );
    assert_eq!(
        error_of(&[town_attribute("upkeep", "1"), town_attribute("upkeep", "2")]).1,
        AttributeErrorKind::Duplicate("town.upkeep".into())
    );
    assert_eq!(
        error_of(&[AttributeSpec::new("town", "upkeep", "nowhere", "1")]).1,
        AttributeErrorKind::UnknownScope("nowhere".into())
    );
    assert_eq!(
        error_of(&[AttributeSpec::new("town", "upkeep", "region", "1")]).1,
        AttributeErrorKind::ScopeTable {
            scope: "region".into(),
            actual: "region".into(),
            table: "town".into()
        }
    );
}

#[test]
fn bases_are_checked_for_type_scope_and_purity() {
    let (name, kind) = error_of(&[town_attribute("upkeep", "town.level > 1")]);
    assert_eq!(name, "town.upkeep");
    assert!(
        matches!(kind, AttributeErrorKind::Expression(_)),
        "{kind:?}"
    );
    let (_, kind) = error_of(&[town_attribute("upkeep", "town.nope")]);
    assert!(
        matches!(kind, AttributeErrorKind::Expression(_)),
        "{kind:?}"
    );
    // An attribute reads its own row (and what the row points at), nothing else.
    assert_eq!(
        error_of(&[town_attribute("upkeep", "region.tax_rate")]).1,
        AttributeErrorKind::ForeignScope("region".into())
    );
    // It is a function of the tables: no clock, no event history.
    assert_eq!(
        error_of(&[town_attribute("upkeep", "year() - 1400")]).1,
        AttributeErrorKind::Volatile
    );
    assert_eq!(
        error_of(&[town_attribute(
            "upkeep",
            "if(had_event(\"plague\", 5), 1, 2)"
        )])
        .1,
        AttributeErrorKind::Volatile
    );
}

#[test]
fn modifier_keys_are_checked() {
    assert_eq!(
        error_of(&[town_attribute("upkeep", "1").with_modifier_key("nope")]).1,
        AttributeErrorKind::UnknownModifierKey("nope".into())
    );
    assert_eq!(
        error_of(&[town_attribute("upkeep", "1").with_modifier_key("bonus_mod")]).1,
        AttributeErrorKind::ModifierKeyTable {
            key: "bonus_mod".into(),
            actual: "region".into(),
            table: "town".into()
        }
    );
}

#[test]
fn circular_attributes_are_rejected() {
    // Two attributes reading each other.
    let (_, kind) = error_of(&[
        town_attribute("income", "town.upkeep + 1"),
        town_attribute("upkeep", "town.income + 1"),
    ]);
    assert_eq!(
        kind,
        AttributeErrorKind::Cycle(vec!["town.income".into(), "town.upkeep".into()])
    );
    // An attribute reading its own column, even through a relation, is a cycle too.
    let (_, kind) = error_of(&[town_attribute("income", "town.income * 2")]);
    assert_eq!(kind, AttributeErrorKind::Cycle(vec!["town.income".into()]));
    // The attributes that do not take part in the cycle are not blamed.
    let (_, kind) = error_of(&[
        town_attribute("net", "town.level"),
        town_attribute("income", "town.upkeep"),
        town_attribute("upkeep", "town.income"),
    ]);
    assert_eq!(
        kind,
        AttributeErrorKind::Cycle(vec!["town.income".into(), "town.upkeep".into()])
    );
}

// --- Stale cache regressions and row order -------------------------------------------------

fn keyed_specs() -> Vec<AttributeSpec> {
    let mut specs = specs();
    for spec in &mut specs {
        if spec.column == "bonus" {
            spec.modifier_key = Some("bonus_mod".to_string());
        }
    }
    specs
}

fn at_year(year: i32) -> Moment {
    Moment {
        tick: 1,
        year,
        month: 1,
        day: 1,
    }
}

/// Modifiers that depend on the clock, on event history and on neither.
fn volatile_modifiers() -> ModifierSet {
    let schema = schema();
    let mut set = ModifierSet::new();
    set.add(
        ModifierTarget {
            table: "town",
            row: 0,
        },
        INCOME_MOD,
        Modifier::fixed(ModifierSource { kind: 7, id: 1 }, Fx::from_int(10))
            .when(compile_condition("year() >= 1500", &schema).unwrap())
            .unwrap(),
    );
    set.add(
        ModifierTarget {
            table: "region",
            row: 0,
        },
        ModifierKey(1),
        Modifier::fixed(ModifierSource { kind: 7, id: 2 }, Fx::from_int(3))
            .when(compile_condition("had_event(\"plague\", 30)", &schema).unwrap())
            .unwrap(),
    );
    set.add(
        ModifierTarget {
            table: "town",
            row: 2,
        },
        INCOME_MOD,
        Modifier::increase(ModifierSource { kind: 7, id: 3 }, Fx::from_ratio(1, 2)),
    );
    set
}

#[test]
fn a_modifier_reading_the_clock_is_never_served_stale() {
    let system = compile_attributes(&specs(), &schema()).unwrap();
    let modifiers = volatile_modifiers();
    let mut data = world();
    let mut cache = RuleCache::new();
    cache.set_verify(true);
    data.set_moment(at_year(1499));
    let before = system.compute_cached(&mut cache, 0, &data, &modifiers);
    assert_eq!(before.get(col("town", "income"), 0), Some(Fx::from_int(30)));
    // The year changes; no column does, so the host has nothing to report.
    data.set_moment(at_year(1500));
    let after = system.compute_cached(&mut cache, 0, &data, &modifiers);
    assert_eq!(after, system.compute(&data, &modifiers));
    assert_eq!(after.get(col("town", "income"), 0), Some(Fx::from_int(40)));
    // What reads the income follows it, although its own rule reads no clock.
    assert_eq!(after.get(col("town", "net"), 0), Some(Fx::from_int(38)));
    // The cache did not serve a stale value, so verification has nothing to blame the host for.
    assert!(cache.mismatches().is_empty(), "{:?}", cache.mismatches());
    // The attributes that cannot depend on the clock are still cached.
    assert!(cache.stats().hits > 0);
}

#[test]
fn a_modifier_asking_about_events_is_never_served_stale() {
    let system = compile_attributes(&keyed_specs(), &schema()).unwrap();
    let modifiers = volatile_modifiers();
    let mut data = world();
    let mut cache = RuleCache::new();
    cache.set_verify(true);
    let before = system.compute_cached(&mut cache, 0, &data, &modifiers);
    assert_eq!(
        before.get(col("region", "bonus"), 0),
        Some(Fx::from_int(20))
    );
    data.set_event_age("plague", "region", 0, 4);
    let after = system.compute_cached(&mut cache, 0, &data, &modifiers);
    assert_eq!(after, system.compute(&data, &modifiers));
    assert_eq!(after.get(col("region", "bonus"), 0), Some(Fx::from_int(23)));
    // Town income reads the bonus through the region relation and follows it.
    assert_eq!(after.get(col("town", "income"), 0), Some(Fx::from_int(33)));
    assert!(cache.mismatches().is_empty(), "{:?}", cache.mismatches());
}

#[derive(Clone, Debug)]
enum Step {
    Tax(u32, i64),
    Population(u32, i64),
    Level(u32, i64),
    Year(i32),
    Event(Option<u64>),
    Compute,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        1 => (0..2u32, 0..6i64).prop_map(|(r, v)| Step::Tax(r, v)),
        1 => (0..3u32, 0..500i64).prop_map(|(r, v)| Step::Population(r, v)),
        1 => (0..3u32, 0..5i64).prop_map(|(r, v)| Step::Level(r, v)),
        2 => prop_oneof![Just(1499), Just(1500), Just(1501)].prop_map(Step::Year),
        2 => prop::option::of(0..60u64).prop_map(Step::Event),
        4 => Just(Step::Compute),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn cached_attributes_equal_plain_attributes_with_clock_and_event_modifiers(
        steps in proptest::collection::vec(step(), 1..40),
    ) {
        let system = compile_attributes(&keyed_specs(), &schema()).unwrap();
        let modifiers = volatile_modifiers();
        let mut data = world();
        let mut cache = RuleCache::new();
        cache.set_verify(true);
        for step in &steps {
            match *step {
                Step::Tax(row, value) => {
                    data.set_fx("region", "tax_rate", row, Fx::from_int(value));
                    cache.invalidate_columns([col("region", "tax_rate")]);
                }
                Step::Population(row, value) => {
                    data.set_fx("town", "population", row, Fx::from_int(value));
                    cache.invalidate_columns([col("town", "population")]);
                }
                Step::Level(row, value) => {
                    data.set_fx("town", "level", row, Fx::from_int(value));
                    cache.invalidate_columns([col("town", "level")]);
                }
                // The clock and the event history are not columns: nothing is reported.
                Step::Year(year) => data.set_moment(at_year(year)),
                Step::Event(age) => match age {
                    Some(age) => data.set_event_age("plague", "region", 0, age),
                    None => data.clear_event("plague", "region", 0),
                },
                Step::Compute => {
                    let cached = system.compute_cached(&mut cache, 0, &data, &modifiers);
                    prop_assert_eq!(cached, system.compute(&data, &modifiers));
                }
            }
        }
        prop_assert!(cache.mismatches().is_empty(), "{:?}", cache.mismatches());
    }
}

#[test]
fn a_modifier_reading_its_own_column_does_not_depend_on_row_order() {
    let schema = schema();
    let system = system();
    // Town 1's neighbour is town 0. Town 0's income is 30 now, but 0 in the data source
    // (the previous pass): the condition sees the previous pass, for every row alike.
    let mut modifiers = ModifierSet::new();
    modifiers.add(
        ModifierTarget {
            table: "town",
            row: 1,
        },
        INCOME_MOD,
        Modifier::fixed(ModifierSource { kind: 8, id: 1 }, Fx::from_int(100))
            .when(compile_condition("town.neighbor.income > 25", &schema).unwrap())
            .unwrap(),
    );
    let mut data = world();
    let computed = system.compute(&data, &modifiers);
    assert_eq!(
        computed.get(col("town", "income"), 1),
        Some(Fx::from_int(10))
    );
    for row in 0..3 {
        let tree = system
            .explain(col("town", "income"), row, &data, &modifiers)
            .unwrap();
        assert_eq!(
            tree.value,
            Value::Fx(computed.get(col("town", "income"), row).unwrap()),
            "town {row}"
        );
    }
    // Once the previous pass is in the data, the condition holds.
    data.set_fx("town", "income", 0, Fx::from_int(30));
    let next = system.compute(&data, &modifiers);
    assert_eq!(next.get(col("town", "income"), 1), Some(Fx::from_int(110)));
    let tree = system
        .explain(col("town", "income"), 1, &data, &modifiers)
        .unwrap();
    assert_eq!(tree.value, Value::Fx(Fx::from_int(110)));
}

#[test]
fn rows_beyond_the_ceiling_are_reported_not_dropped_silently() {
    let system = compile_attributes(
        &[AttributeSpec::new("region", "bonus", "region", "1")],
        &schema(),
    )
    .unwrap();
    let mut data = MemorySource::new();
    for row in 0..parva_rules::MAX_ATTRIBUTE_ROWS as u32 {
        data.add_row("region", row);
    }
    let full = system.compute(&data, &ModifierSet::new());
    assert!(!full.truncated());
    assert_eq!(full.len(), parva_rules::MAX_ATTRIBUTE_ROWS);
    data.add_row("region", parva_rules::MAX_ATTRIBUTE_ROWS as u32);
    let cut = system.compute(&data, &ModifierSet::new());
    assert!(cut.truncated());
    assert_eq!(cut.len(), parva_rules::MAX_ATTRIBUTE_ROWS);
    assert_eq!(
        cut.get(
            col("region", "bonus"),
            parva_rules::MAX_ATTRIBUTE_ROWS as u32
        ),
        None
    );
}
