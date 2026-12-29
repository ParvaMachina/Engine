//! Prices: the step reaches its target, and the explanation is the price.

#![cfg(feature = "price")]

use parva_econ::price::{PriceInputs, PriceRule, step};
use parva_econ::{Error, Fx};
use parva_rules::{
    Ctx, ExplainKind, ExplainNode, MemorySource, Modifier, ModifierKey, ModifierKeyDecl,
    ModifierSet, ModifierSource, ModifierTarget, Schema, Stacking, Value, compile,
    compile_condition,
};
use parva_sim::{Reflect, Table};
use proptest::prelude::*;

/// One good on sale somewhere.
#[derive(Table)]
#[table(name = "stall", id = StallId, kind = Static)]
pub struct Stall {
    /// On offer.
    pub supply: Fx,
    /// Asked for.
    pub demand: Fx,
}

const KEY: ModifierKey = ModifierKey(0);
const ROW: ModifierTarget = ModifierTarget {
    table: "stall",
    row: 0,
};

fn schema() -> Schema {
    Schema::new(&[StallTable::table_meta()])
        .unwrap()
        .with_scope("stall", "stall")
        .unwrap()
        .modifier_key(ModifierKeyDecl {
            name: "price",
            target: "stall",
            stacking: Stacking::capped(Fx::ONE, Fx::from_int(50)),
        })
        .unwrap()
}

/// Shortage raises the price by its share of the supply; a rumour that is not
/// true adds nothing.
fn modifiers(schema: &Schema) -> ModifierSet {
    let mut set = ModifierSet::new();
    let shortage = compile("stall.demand / stall.supply - 1", schema).unwrap();
    set.add(
        ROW,
        KEY,
        Modifier::computed(ModifierSource { kind: 1, id: 1 }, shortage)
            .unwrap()
            .in_layer(parva_rules::Layer::Increase),
    );
    let never = compile_condition("stall.supply < 0", schema).unwrap();
    set.add(
        ROW,
        KEY,
        Modifier::fixed(ModifierSource { kind: 2, id: 7 }, Fx::from_int(100))
            .when(never)
            .unwrap(),
    );
    set
}

fn data(supply: i64, demand: i64) -> MemorySource {
    let mut data = MemorySource::new();
    data.set_fx("stall", "supply", 0, Fx::from_int(supply));
    data.set_fx("stall", "demand", 0, Fx::from_int(demand));
    data
}

fn number(node: &ExplainNode) -> Fx {
    match node.value {
        Value::Fx(value) => value,
        other => panic!("not a number: {other}"),
    }
}

#[test]
fn a_price_moves_part_of_the_way_to_its_target() {
    let schema = schema();
    let set = modifiers(&schema);
    let rule = PriceRule {
        modifiers: &set,
        schema: &schema,
        key: KEY,
        scope: 0,
    };
    let source = data(100, 150);
    let ctx = Ctx::new(&source, &[Some(0)]);
    let inputs = PriceInputs {
        previous: Fx::from_int(10),
        base: Fx::from_int(12),
        share: Fx::from_ratio(1, 4),
    };
    // Target 12 * 1.5 = 18, a quarter of the way from 10.
    let price = rule.price(ROW, inputs, &ctx).unwrap();
    assert_eq!(price.target, Fx::from_int(18));
    assert_eq!(price.value, Fx::from_int(12));

    let tree = rule.explain(ROW, inputs, &ctx).unwrap();
    assert_eq!(tree.kind, ExplainKind::Total);
    assert_eq!(number(&tree), price.value);
    assert_eq!(number(&tree.children[0]), inputs.previous);
    let target = &tree.children[1];
    assert_eq!(number(target), price.target);
    assert!(
        target
            .children
            .iter()
            .any(|child| child.kind == ExplainKind::Base)
    );
    assert_eq!(
        tree.contributing_sources(),
        [ModifierSource { kind: 1, id: 1 }]
    );
    let text = tree.render();
    assert!(text.contains("condition false"), "{text}");
    assert!(text.contains("capped to [1, 50]"), "{text}");
}

#[test]
fn a_step_reaches_its_target_however_small_the_distance() {
    let share = Fx::from_ratio(1, 4);
    let target = Fx::from_int(3);
    for start in [Fx::from_raw(29_999), Fx::from_raw(30_001)] {
        assert_eq!(step(start, target, share).unwrap(), target);
    }
    assert_eq!(step(target, target, share).unwrap(), target);
    assert_eq!(step(Fx::ONE, target, Fx::ZERO).unwrap(), Fx::ONE);
    assert!(matches!(
        step(Fx::ONE, target, Fx::from_int(2)),
        Err(Error::AboveOne { .. })
    ));
}

#[test]
fn a_key_of_another_table_is_refused() {
    let schema = schema();
    let set = ModifierSet::new();
    let rule = PriceRule {
        modifiers: &set,
        schema: &schema,
        key: ModifierKey(9),
        scope: 0,
    };
    let source = data(1, 1);
    let ctx = Ctx::new(&source, &[Some(0)]);
    let inputs = PriceInputs {
        previous: Fx::ONE,
        base: Fx::ONE,
        share: Fx::ONE,
    };
    assert!(matches!(
        rule.price(ROW, inputs, &ctx),
        Err(Error::Modifier(_))
    ));
}

proptest! {
    #[test]
    fn the_explanation_holds_the_price(
        supply in 1i64..1_000,
        demand in 0i64..10_000,
        previous in 0i64..1_000_000,
        base in 0i64..1_000_000,
        share in 0i64..=10_000,
    ) {
        let schema = schema();
        let set = modifiers(&schema);
        let rule = PriceRule { modifiers: &set, schema: &schema, key: KEY, scope: 0 };
        let source = data(supply, demand);
        let ctx = Ctx::new(&source, &[Some(0)]);
        let inputs = PriceInputs {
            previous: Fx::from_raw(previous),
            base: Fx::from_raw(base),
            share: Fx::from_raw(share),
        };
        let price = rule.price(ROW, inputs, &ctx).unwrap();
        let tree = rule.explain(ROW, inputs, &ctx).unwrap();
        prop_assert_eq!(number(&tree), price.value);
        prop_assert_eq!(number(&tree.children[1]), price.target);
        let (low, high) = (inputs.previous.min(price.target), inputs.previous.max(price.target));
        prop_assert!(price.value >= low && price.value <= high);
    }
}
