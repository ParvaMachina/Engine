//! Contributions the state holds, stacked with a set's own in one itemisation:
//! `total_with` and `breakdown_with`.

mod common;

use common::{PROVINCE_SCOPE, ctx, schema, scopes, world};
use parva_rules::{
    ExtraContribution, Layer, Modifier, ModifierKey, ModifierSet, ModifierSource, ModifierTarget,
    Stacking, compile_condition,
};
use parva_sim::{ContributionItem, Fx};
use proptest::prelude::*;

const TAX: ModifierKey = ModifierKey(1);
const PROVINCE_0: ModifierTarget = ModifierTarget {
    table: "province",
    row: 0,
};

fn source(kind: u32, id: u32) -> ModifierSource {
    ModifierSource { kind, id }
}

fn extra(kind: u32, id: u32, layer: Layer, amount: Fx) -> ExtraContribution {
    ExtraContribution {
        source: source(kind, id),
        layer,
        amount,
    }
}

#[test]
fn content_and_state_contributions_share_one_breakdown() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let mut set = ModifierSet::new();
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::fixed(source(1, 5), Fx::from_int(10)),
    );
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::multiply(source(3, 1), Fx::from_int(2)),
    );
    let item = ContributionItem {
        key: 7,
        source: 9,
        layer: Layer::Increase,
        amount: Fx::from_ratio(1, 2),
        fade: Fx::ZERO,
        since: 0,
        until: None,
    };
    let state = [
        ExtraContribution::from_item(2, &item),
        extra(1, 5, Layer::Flat, Fx::from_int(-4)),
        extra(0, 1, Layer::Flat, Fx::from_int(14)),
    ];
    let breakdown = set.breakdown_with(
        PROVINCE_0,
        TAX,
        Fx::from_int(20),
        Stacking::unbounded(),
        PROVINCE_SCOPE,
        &ctx,
        &state,
    );
    // (20 + 14 + 10 - 4) * 1.5 * 2
    assert_eq!(breakdown.total, Fx::from_int(120));
    assert!(breakdown.is_consistent());
    let lines: Vec<(ModifierSource, Fx)> = breakdown
        .items
        .iter()
        .map(|line| (line.source, line.amount))
        .collect();
    assert_eq!(
        lines,
        [
            (source(0, 1), Fx::from_int(14)),
            (source(1, 5), Fx::from_int(10)),
            (source(1, 5), Fx::from_int(-4)),
            (source(2, 9), Fx::from_ratio(1, 2)),
            (source(3, 1), Fx::from_int(2)),
        ],
        "by source; the set's line first among equal sources"
    );
    assert_eq!(
        set.total_with(
            PROVINCE_0,
            TAX,
            Fx::from_int(20),
            Stacking::unbounded(),
            PROVINCE_SCOPE,
            &ctx,
            &state,
        ),
        breakdown.total
    );
    let tree = breakdown.explain();
    assert!(
        tree.children
            .iter()
            .any(|child| child.text == "source 2:9 (increase)"),
        "{tree:?}"
    );
}

#[test]
fn without_extra_items_the_answers_are_those_of_the_set() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let mut set = ModifierSet::new();
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::fixed(source(1, 1), Fx::from_int(3)),
    );
    let stacking = Stacking::at_most(Fx::from_int(4));
    let plain = set.breakdown_stacked(
        PROVINCE_0,
        TAX,
        Fx::from_int(2),
        stacking,
        PROVINCE_SCOPE,
        &ctx,
    );
    let with = set.breakdown_with(
        PROVINCE_0,
        TAX,
        Fx::from_int(2),
        stacking,
        PROVINCE_SCOPE,
        &ctx,
        &[],
    );
    assert_eq!(with, plain);
    assert_eq!(
        set.total_with(
            PROVINCE_0,
            TAX,
            Fx::from_int(2),
            stacking,
            PROVINCE_SCOPE,
            &ctx,
            &[],
        ),
        Fx::from_int(4)
    );
}

/// `(id, layer, amount in hundredths, in the state, active in the set)`.
type Item = (u32, Layer, i64, bool, bool);

fn any_items() -> impl Strategy<Value = Vec<Item>> {
    let layer = prop_oneof![
        Just(Layer::Flat),
        Just(Layer::Increase),
        Just(Layer::Multiply)
    ];
    proptest::collection::vec(
        (0..6u32, layer, -300..300i64, any::<bool>(), any::<bool>()),
        0..10,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn the_total_is_that_of_the_itemisation_whatever_the_order(
        items in any_items(),
        base in -1000..1000i64,
        high in 0..500i64,
        rotation in 0..10usize,
    ) {
        let data = world();
        let scopes = scopes();
        let ctx = ctx(&data, &scopes);
        let off = compile_condition("province.level > 100", &schema()).unwrap();
        let mut set = ModifierSet::new();
        let mut state = Vec::new();
        for &(id, layer, hundredths, in_state, active) in &items {
            let amount = Fx::from_ratio(hundredths, 100);
            if in_state {
                state.push(extra(1, id, layer, amount));
            } else {
                let mut modifier = Modifier::fixed(source(1, id), amount).in_layer(layer);
                if !active {
                    modifier = modifier.when(off.clone()).unwrap();
                }
                set.add(PROVINCE_0, TAX, modifier);
            }
        }
        let stacking = Stacking::at_most(Fx::from_int(high));
        let base = Fx::from_int(base);
        let run = |state: &[ExtraContribution]| {
            set.breakdown_with(PROVINCE_0, TAX, base, stacking, PROVINCE_SCOPE, &ctx, state)
        };
        let breakdown = run(&state);
        prop_assert!(breakdown.is_consistent());
        prop_assert_eq!(breakdown.items.len(), items.len());
        prop_assert_eq!(
            set.total_with(PROVINCE_0, TAX, base, stacking, PROVINCE_SCOPE, &ctx, &state),
            breakdown.total
        );
        if !state.is_empty() {
            let by = rotation % state.len();
            state.rotate_left(by);
            prop_assert_eq!(run(&state), breakdown);
        }
    }
}
