//! Modifier aggregation: totals equal their items, every item names its source.

mod common;

use common::{PROVINCE_SCOPE, ctx, schema, scopes, world};
use parva_rules::{
    ExplainKind, Layer, Modifier, ModifierError, ModifierKey, ModifierKeyDecl, ModifierSet,
    ModifierSource, ModifierTarget, SchemaError, Stacking, Ty, Value, compile, compile_condition,
};
use parva_sim::Fx;
use proptest::prelude::*;

const TAX: ModifierKey = ModifierKey(1);
const GROWTH: ModifierKey = ModifierKey(2);
const PROVINCE_0: ModifierTarget = ModifierTarget {
    table: "province",
    row: 0,
};
const PROVINCE_1: ModifierTarget = ModifierTarget {
    table: "province",
    row: 1,
};

fn source(kind: u32, id: u32) -> ModifierSource {
    ModifierSource { kind, id }
}

fn fx(raw_int: i64) -> Fx {
    Fx::from_int(raw_int)
}

#[test]
fn breakdown_total_is_base_plus_items_and_each_item_has_a_source() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let mut set = ModifierSet::new();
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(1, 7), fx(5)));
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::fixed(source(2, 3), Fx::from_ratio(-3, 2)),
    );
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(1, 2), fx(10)));
    // Other keys and other rows do not leak in.
    set.add(PROVINCE_0, GROWTH, Modifier::fixed(source(9, 9), fx(100)));
    set.add(PROVINCE_1, TAX, Modifier::fixed(source(9, 9), fx(100)));

    let breakdown = set.breakdown(PROVINCE_0, TAX, fx(20), PROVINCE_SCOPE, &ctx);
    assert_eq!(breakdown.base, fx(20));
    assert_eq!(breakdown.total, Fx::from_ratio(67, 2));
    assert!(breakdown.is_consistent());
    // Total equals base plus the sum of the items, whatever the items are.
    let sum: Fx = breakdown.items.iter().map(|item| item.applied()).sum();
    assert_eq!(breakdown.total, breakdown.base + sum);

    // Deterministic order: by source (kind, id), not by insertion.
    let sources: Vec<ModifierSource> = breakdown.items.iter().map(|i| i.source).collect();
    assert_eq!(sources, [source(1, 2), source(1, 7), source(2, 3)]);
    let amounts: Vec<Fx> = breakdown.items.iter().map(|i| i.amount).collect();
    assert_eq!(amounts, [fx(10), fx(5), Fx::from_ratio(-3, 2)]);
    assert!(breakdown.items.iter().all(|item| item.active));
}

#[test]
fn no_modifiers_means_the_base_value() {
    let data = world();
    let scopes = scopes();
    let set = ModifierSet::new();
    let breakdown = set.breakdown(PROVINCE_0, TAX, fx(8), PROVINCE_SCOPE, &ctx(&data, &scopes));
    assert_eq!(breakdown.total, fx(8));
    assert!(breakdown.items.is_empty());
    assert!(breakdown.is_consistent());
}

#[test]
fn insertion_order_does_not_change_the_result() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let entries = [
        (source(3, 1), fx(4)),
        (source(1, 1), fx(-2)),
        (source(2, 8), fx(9)),
        (source(1, 1), fx(6)),
    ];
    let build = |order: &[usize]| {
        let mut set = ModifierSet::new();
        for index in order {
            let (src, amount) = entries[*index];
            set.add(PROVINCE_0, TAX, Modifier::fixed(src, amount));
        }
        set.breakdown(PROVINCE_0, TAX, fx(1), PROVINCE_SCOPE, &ctx)
    };
    let forward = build(&[0, 1, 2, 3]);
    // Same-source entries keep their relative order (a tie-break by insertion);
    // across sources the order is by source.
    let shuffled = build(&[2, 3, 0, 1]);
    assert_eq!(forward.total, shuffled.total);
    let order = |b: &parva_rules::Breakdown| -> Vec<ModifierSource> {
        b.items.iter().map(|i| i.source).collect()
    };
    assert_eq!(order(&forward), order(&shuffled));
}

#[test]
fn conditions_gate_contributions_and_stay_listed() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let schema = schema();
    let coastal = compile_condition("province.coastal", &schema).unwrap();
    let rich = compile_condition("actor.treasury > 1000", &schema).unwrap();
    let mut set = ModifierSet::new();
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::fixed(source(1, 1), fx(10)).when(coastal).unwrap(),
    );
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::fixed(source(1, 2), fx(50)).when(rich).unwrap(),
    );
    let breakdown = set.breakdown(PROVINCE_0, TAX, fx(0), PROVINCE_SCOPE, &ctx);
    assert_eq!(breakdown.total, fx(10));
    assert!(breakdown.is_consistent());
    assert_eq!(breakdown.items.len(), 2);
    assert!(breakdown.items[0].active);
    assert!(!breakdown.items[1].active);
    assert_eq!(breakdown.items[1].applied(), Fx::ZERO);
    // The inactive item still says why: its condition's explanation is there.
    let why = breakdown.items[1].condition.as_ref().unwrap();
    assert_eq!(why.value, Value::Bool(false));
    assert_eq!(why.children[0].text, "actor.treasury");
    assert_eq!(why.children[0].value, Value::Fx(Fx::from_ratio(241, 2)));
}

#[test]
fn computed_amounts_read_the_world() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let schema = schema();
    // 1% of the population, plus a level bonus.
    let amount = compile("province.population * 0.01 + province.level", &schema).unwrap();
    let mut set = ModifierSet::new();
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::computed(source(4, 4), amount).unwrap(),
    );
    let breakdown = set.breakdown(PROVINCE_0, TAX, fx(0), PROVINCE_SCOPE, &ctx);
    assert_eq!(breakdown.total, fx(15));
    let item = &breakdown.items[0];
    assert_eq!(
        item.amount_explain.as_ref().unwrap().value,
        Value::Fx(fx(15))
    );
    assert!(breakdown.is_consistent());
}

#[test]
fn modifier_constructors_check_types() {
    let schema = schema();
    let flag = compile("province.coastal", &schema).unwrap();
    let number = compile("province.level", &schema).unwrap();
    assert_eq!(flag.ty(), Ty::Bool);
    assert_eq!(
        Modifier::computed(source(1, 1), flag).unwrap_err(),
        ModifierError::AmountNotNumber
    );
    assert_eq!(
        Modifier::fixed(source(1, 1), fx(1))
            .when(number)
            .unwrap_err(),
        ModifierError::ConditionNotBool
    );
}

#[test]
fn removing_a_source_removes_all_its_contributions() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let mut set = ModifierSet::new();
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(1, 1), fx(10)));
    set.add(PROVINCE_0, GROWTH, Modifier::fixed(source(1, 1), fx(3)));
    set.add(PROVINCE_1, TAX, Modifier::fixed(source(1, 1), fx(4)));
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(1, 2), fx(1)));
    assert_eq!(set.len(), 4);
    assert_eq!(set.remove_source(source(1, 1)), 3);
    assert_eq!(set.len(), 1);
    let breakdown = set.breakdown(PROVINCE_0, TAX, fx(0), PROVINCE_SCOPE, &ctx);
    assert_eq!(breakdown.total, fx(1));
    assert!(set.keys_of(PROVINCE_1).is_empty());
    assert_eq!(set.keys_of(PROVINCE_0), [TAX]);
    assert_eq!(set.remove_source(source(1, 1)), 0);
    set.remove_source(source(1, 2));
    assert!(set.is_empty());
}

#[test]
fn saturation_keeps_the_invariant() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let mut set = ModifierSet::new();
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(1, 1), Fx::MAX));
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(1, 2), Fx::MAX));
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(1, 3), fx(-5)));
    let breakdown = set.breakdown(PROVINCE_0, TAX, fx(7), PROVINCE_SCOPE, &ctx);
    assert!(breakdown.is_consistent());
}

#[test]
fn breakdown_renders_as_an_explain_tree_with_sources() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let schema = schema();
    let mut set = ModifierSet::new();
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(1, 7), fx(5)));
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::fixed(source(2, 3), fx(2))
            .when(compile_condition("actor.is_player == false", &schema).unwrap())
            .unwrap(),
    );
    let breakdown = set.breakdown(PROVINCE_0, TAX, fx(20), PROVINCE_SCOPE, &ctx);
    let tree = breakdown.explain();
    assert_eq!(tree.kind, ExplainKind::Total);
    assert_eq!(tree.value, Value::Fx(fx(25)));
    assert_eq!(tree.children[0].kind, ExplainKind::Base);
    assert_eq!(
        tree.children[1].kind,
        ExplainKind::Contribution(source(1, 7))
    );
    assert_eq!(tree.children[2].kind, ExplainKind::Inactive(source(2, 3)));
    // The tree's applied sources are exactly the sources that added something.
    assert_eq!(tree.contributing_sources(), [source(1, 7)]);
    // Children values (base and applied items) add up to the total.
    let sum: Fx = tree.children.iter().map(|c| c.value.fx()).sum();
    assert_eq!(sum, tree.value.fx());
    assert_eq!(
        tree.render(),
        "key 1 on province#0 = 25\n  \
           base = 20\n  \
           source 1:7 = 5\n  \
           source 2:3 (condition false) = 0\n    \
             actor.is_player == false = false\n      \
               actor.is_player = true\n      \
               false = false\n"
    );
}

#[test]
fn read_set_covers_conditions_and_computed_amounts() {
    let schema = schema();
    let mut set = ModifierSet::new();
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(1, 1), fx(1)));
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::computed(
            source(1, 2),
            compile("province.population / 100", &schema).unwrap(),
        )
        .unwrap()
        .when(compile_condition("province.owner.is_player", &schema).unwrap())
        .unwrap(),
    );
    let names: Vec<String> = set.read_set().iter().map(ToString::to_string).collect();
    assert_eq!(
        names,
        ["country.is_player", "province.owner", "province.population"]
    );
}

#[test]
fn breakdown_is_evaluated_for_the_target_row_not_the_context_row() {
    let data = world();
    // The context binds `province` to row 0; the breakdown is asked about row 1.
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let schema = schema();
    let mut set = ModifierSet::new();
    // Coastal and unconditional alternatives: province 0 is coastal, 1 is not.
    set.add(
        PROVINCE_1,
        TAX,
        Modifier::fixed(source(1, 1), fx(10))
            .when(compile_condition("province.coastal", &schema).unwrap())
            .unwrap(),
    );
    set.add(
        PROVINCE_1,
        TAX,
        Modifier::computed(
            source(1, 2),
            compile("province.population", &schema).unwrap(),
        )
        .unwrap(),
    );
    let breakdown = set.breakdown(PROVINCE_1, TAX, fx(0), PROVINCE_SCOPE, &ctx);
    assert!(!breakdown.items[0].active, "province 1 is not coastal");
    assert_eq!(
        breakdown.items[1].amount,
        fx(40),
        "province 1 has 40 people"
    );
    assert_eq!(breakdown.total, fx(40));
    // An unbound or too-short scope list is fine: the target scope is bound anyway.
    let empty: [Option<u32>; 0] = [];
    let bare = parva_rules::Ctx::new(&data, &empty);
    let again = set.breakdown(PROVINCE_1, TAX, fx(0), PROVINCE_SCOPE, &bare);
    assert_eq!(again.total, fx(40));
}

// --- Stacking: layers, caps, declared keys -------------------------------------------------

fn fx_ratio(numerator: i64, denominator: i64) -> Fx {
    Fx::from_ratio(numerator, denominator)
}

/// base 100; flat +20 and -10; increases +25% and +10%; multipliers x1.1 and x0.5.
fn layered_set() -> ModifierSet {
    let mut set = ModifierSet::new();
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(1, 1), fx(20)));
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(1, 2), fx(-10)));
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::increase(source(2, 1), fx_ratio(1, 4)),
    );
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::increase(source(2, 2), fx_ratio(1, 10)),
    );
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::multiply(source(3, 1), fx_ratio(11, 10)),
    );
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::multiply(source(3, 2), fx_ratio(1, 2)),
    );
    set
}

#[test]
fn layers_stack_in_a_fixed_order() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let breakdown = layered_set().breakdown(PROVINCE_0, TAX, fx(100), PROVINCE_SCOPE, &ctx);
    let stages = breakdown.stages();
    // (100 + 20 - 10) = 110; the increases are summed first: 110 * 1.35 = 148.5, not
    // 110 * 1.25 * 1.10; then each multiplier in turn: 148.5 * 1.1 = 163.35, * 0.5 = 81.675.
    assert_eq!(stages.flat, fx(110));
    assert_eq!(stages.factor, fx_ratio(135, 100));
    assert_eq!(stages.increased, fx_ratio(1485, 10));
    assert_eq!(stages.multiplied, fx_ratio(81_675, 1000));
    assert_eq!(breakdown.total, fx_ratio(81_675, 1000));
    assert!(breakdown.is_consistent());
    let layers: Vec<Layer> = breakdown.items.iter().map(|item| item.layer).collect();
    assert_eq!(
        layers,
        [
            Layer::Flat,
            Layer::Flat,
            Layer::Increase,
            Layer::Increase,
            Layer::Multiply,
            Layer::Multiply
        ]
    );
}

#[test]
fn the_layer_order_does_not_depend_on_the_source_order() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    // The multiplier has the smallest source, so it sorts first among the items, yet it
    // still applies after the flat amount and the increase.
    let mut set = ModifierSet::new();
    set.add(PROVINCE_0, TAX, Modifier::multiply(source(0, 1), fx(2)));
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::increase(source(0, 2), fx_ratio(1, 2)),
    );
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(9, 9), fx(10)));
    let breakdown = set.breakdown(PROVINCE_0, TAX, fx(10), PROVINCE_SCOPE, &ctx);
    // ((10 + 10) * 1.5) * 2 = 60; the other order would give (10 * 2 + 10) * 1.5 = 45.
    assert_eq!(breakdown.total, fx(60));
}

#[test]
fn caps_clamp_the_stacked_value() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let set = layered_set();
    let capped_high = set.breakdown_stacked(
        PROVINCE_0,
        TAX,
        fx(100),
        Stacking::at_most(fx(80)),
        PROVINCE_SCOPE,
        &ctx,
    );
    assert_eq!(capped_high.total, fx(80));
    assert_eq!(capped_high.stages().multiplied, fx_ratio(81_675, 1000));
    assert!(capped_high.is_consistent());
    let capped_low = set.breakdown_stacked(
        PROVINCE_0,
        TAX,
        fx(100),
        Stacking::at_least(fx(90)),
        PROVINCE_SCOPE,
        &ctx,
    );
    assert_eq!(capped_low.total, fx(90));
    let inside = set.breakdown_stacked(
        PROVINCE_0,
        TAX,
        fx(100),
        Stacking::capped(fx(0), fx(1000)),
        PROVINCE_SCOPE,
        &ctx,
    );
    assert_eq!(inside.total, fx_ratio(81_675, 1000));
    assert!(Stacking::unbounded().is_unbounded());
    assert!(!Stacking::capped(fx(5), fx(1)).is_valid());
}

#[test]
fn inactive_layers_contribute_their_neutral_value() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let schema = schema();
    let never = || compile_condition("province.level > 100", &schema).unwrap();
    let mut set = ModifierSet::new();
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::multiply(source(1, 1), fx(3))
            .when(never())
            .unwrap(),
    );
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::increase(source(1, 2), fx(1))
            .when(never())
            .unwrap(),
    );
    let breakdown = set.breakdown(PROVINCE_0, TAX, fx(7), PROVINCE_SCOPE, &ctx);
    assert_eq!(breakdown.total, fx(7));
    assert_eq!(breakdown.items[0].applied(), Fx::ONE);
    assert_eq!(breakdown.items[1].applied(), Fx::ZERO);
    assert!(breakdown.items.iter().all(|item| !item.active));
}

#[test]
fn computed_amounts_work_in_every_layer() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let schema = schema();
    // Province 0 has level 3: +30% as a computed increase.
    let amount = compile("province.level / 10", &schema).unwrap();
    let mut set = ModifierSet::new();
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::computed(source(1, 1), amount)
            .unwrap()
            .in_layer(Layer::Increase),
    );
    let breakdown = set.breakdown(PROVINCE_0, TAX, fx(100), PROVINCE_SCOPE, &ctx);
    assert_eq!(breakdown.total, fx(130));
    assert_eq!(set.read_set().len(), 1);
}

#[test]
fn a_stacked_breakdown_explains_each_stage() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let mut set = ModifierSet::new();
    set.add(PROVINCE_0, TAX, Modifier::fixed(source(1, 1), fx(20)));
    set.add(
        PROVINCE_0,
        TAX,
        Modifier::increase(source(2, 1), fx_ratio(1, 2)),
    );
    set.add(PROVINCE_0, TAX, Modifier::multiply(source(3, 1), fx(2)));
    let breakdown = set.breakdown_stacked(
        PROVINCE_0,
        TAX,
        fx(80),
        Stacking::at_most(fx(250)),
        PROVINCE_SCOPE,
        &ctx,
    );
    let tree = breakdown.explain();
    assert_eq!(tree.value, Value::Fx(fx(250)));
    assert_eq!(
        tree.render(),
        "key 1 on province#0 = 250\n  \
           base = 80\n  \
           source 1:1 = 20\n  \
           source 2:1 (increase) = 0.5\n  \
           source 3:1 (multiplier) = 2\n  \
           after flat = 100\n  \
           after increases (x1.5) = 150\n  \
           after multipliers = 300\n  \
           capped to [-, 250] = 250\n"
    );
    let stages: Vec<&parva_rules::ExplainNode> = tree
        .children
        .iter()
        .filter(|child| child.kind == ExplainKind::Stage)
        .collect();
    assert_eq!(stages.len(), 4);
    // Contributing sources are still reported.
    assert_eq!(
        tree.contributing_sources(),
        [source(1, 1), source(2, 1), source(3, 1)]
    );
}

#[test]
fn modifier_keys_are_declared_on_the_schema() {
    let schema = schema()
        .modifier_key(ModifierKeyDecl {
            name: "tax",
            target: "province",
            stacking: Stacking::capped(fx(0), fx(100)),
        })
        .unwrap()
        .modifier_key(ModifierKeyDecl {
            name: "stability_bonus",
            target: "country",
            stacking: Stacking::unbounded(),
        })
        .unwrap();
    assert_eq!(schema.modifier_key_id("tax"), Some(ModifierKey(0)));
    assert_eq!(
        schema.modifier_key_id("stability_bonus"),
        Some(ModifierKey(1))
    );
    assert_eq!(schema.modifier_key_id("missing"), None);
    assert_eq!(schema.modifier_keys().len(), 2);

    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let mut set = ModifierSet::new();
    set.add(
        PROVINCE_0,
        ModifierKey(0),
        Modifier::fixed(source(1, 1), fx(500)),
    );
    // The declared cap applies.
    let breakdown = set
        .breakdown_in(
            &schema,
            PROVINCE_0,
            ModifierKey(0),
            fx(1),
            PROVINCE_SCOPE,
            &ctx,
        )
        .unwrap();
    assert_eq!(breakdown.total, fx(100));
    // An undeclared key and a key declared for another table are refused.
    assert_eq!(
        set.breakdown_in(
            &schema,
            PROVINCE_0,
            ModifierKey(7),
            fx(1),
            PROVINCE_SCOPE,
            &ctx
        )
        .unwrap_err(),
        ModifierError::UnknownKey(ModifierKey(7))
    );
    assert_eq!(
        set.breakdown_in(
            &schema,
            PROVINCE_0,
            ModifierKey(1),
            fx(1),
            PROVINCE_SCOPE,
            &ctx
        )
        .unwrap_err(),
        ModifierError::WrongTarget(ModifierKey(1))
    );
}

#[test]
fn modifier_key_declarations_are_checked() {
    let decl = |name: &'static str, target: &'static str, stacking: Stacking| ModifierKeyDecl {
        name,
        target,
        stacking,
    };
    let base = || schema();
    assert_eq!(
        base()
            .modifier_key(decl("not valid", "province", Stacking::unbounded()))
            .unwrap_err(),
        SchemaError::InvalidModifierKeyName("not valid")
    );
    assert_eq!(
        base()
            .modifier_key(decl("tax", "nowhere", Stacking::unbounded()))
            .unwrap_err(),
        SchemaError::UnknownModifierTarget {
            key: "tax",
            target: "nowhere"
        }
    );
    assert_eq!(
        base()
            .modifier_key(decl("tax", "province", Stacking::capped(fx(5), fx(1))))
            .unwrap_err(),
        SchemaError::InvalidStacking("tax")
    );
    let twice = base()
        .modifier_key(decl("tax", "province", Stacking::unbounded()))
        .unwrap()
        .modifier_key(decl("tax", "country", Stacking::unbounded()))
        .unwrap_err();
    assert_eq!(twice, SchemaError::DuplicateModifierKey("tax"));
}

fn arbitrary_layer() -> impl Strategy<Value = Layer> {
    prop_oneof![
        Just(Layer::Flat),
        Just(Layer::Increase),
        Just(Layer::Multiply)
    ]
}

/// `(kind, id, layer, amount in hundredths, active)`.
/// `(kind, id, layer, amount in hundredths, active)`.
type Item = (u32, u32, Layer, i64, bool);

fn arbitrary_items() -> impl Strategy<Value = Vec<Item>> {
    proptest::collection::vec(
        (
            0..4u32,
            0..4u32,
            arbitrary_layer(),
            -300..300i64,
            any::<bool>(),
        ),
        0..10,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn stacking_is_consistent_capped_and_independent_of_insertion_order(
        items in arbitrary_items(),
        base in -1000..1000i64,
        low in -500..0i64,
        high in 0..500i64,
        rotation in 0..10usize,
    ) {
        let data = world();
        let scopes = scopes();
        let ctx = ctx(&data, &scopes);
        let schema = schema();
        let off = compile_condition("province.level > 100", &schema).unwrap();
        let build = |order: Vec<&Item>| {
            let mut set = ModifierSet::new();
            for (kind, id, layer, hundredths, active) in order {
                let mut modifier = Modifier::fixed(source(*kind, *id), fx_ratio(*hundredths, 100))
                    .in_layer(*layer);
                if !active {
                    modifier = modifier.when(off.clone()).unwrap();
                }
                set.add(PROVINCE_0, TAX, modifier);
            }
            set.breakdown_stacked(
                PROVINCE_0,
                TAX,
                fx(base),
                Stacking::capped(fx(low), fx(high)),
                PROVINCE_SCOPE,
                &ctx,
            )
        };
        let forward = build(items.iter().collect());
        prop_assert!(forward.is_consistent());
        prop_assert!(forward.total >= fx(low) && forward.total <= fx(high));
        // Entries of one source keep their insertion order, so reordering whole
        // sources (a rotation of the groups) must not change the result.
        let mut groups: Vec<Vec<&Item>> = Vec::new();
        for key in items.iter().map(|item| (item.0, item.1)).collect::<std::collections::BTreeSet<_>>() {
            groups.push(items.iter().filter(|item| (item.0, item.1) == key).collect());
        }
        if !groups.is_empty() {
            let at = rotation % groups.len();
            groups.rotate_left(at);
        }
        let rotated = build(groups.into_iter().flatten().collect());
        prop_assert_eq!(forward.total, rotated.total);
        let order = |b: &parva_rules::Breakdown| -> Vec<(ModifierSource, Layer)> {
            b.items.iter().map(|i| (i.source, i.layer)).collect()
        };
        prop_assert_eq!(order(&forward), order(&rotated));
    }
}

// --- The total without the explanation -----------------------------------------------------

#[test]
fn total_in_refuses_what_breakdown_in_refuses() {
    let schema = schema()
        .modifier_key(ModifierKeyDecl {
            name: "tax",
            target: "province",
            stacking: Stacking::capped(fx(0), fx(100)),
        })
        .unwrap();
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let set = ModifierSet::new();
    // No contribution at all: the base, still clamped into the declared caps.
    assert_eq!(
        set.total_in(
            &schema,
            PROVINCE_0,
            ModifierKey(0),
            fx(500),
            PROVINCE_SCOPE,
            &ctx
        ),
        Ok(fx(100))
    );
    assert_eq!(
        set.total_in(
            &schema,
            PROVINCE_0,
            ModifierKey(7),
            fx(1),
            PROVINCE_SCOPE,
            &ctx
        ),
        Err(ModifierError::UnknownKey(ModifierKey(7)))
    );
    let country = ModifierTarget {
        table: "country",
        row: 0,
    };
    assert_eq!(
        set.total_in(
            &schema,
            country,
            ModifierKey(0),
            fx(1),
            PROVINCE_SCOPE,
            &ctx
        ),
        Err(ModifierError::WrongTarget(ModifierKey(0)))
    );
}

/// An amount of a generated contribution: large enough to saturate now and then,
/// or read from the world.
#[derive(Clone, Copy, Debug)]
enum AmountSpec {
    Hundredths(i64),
    Raw(Fx),
    Read(&'static str),
}

fn arbitrary_amount() -> impl Strategy<Value = AmountSpec> {
    prop_oneof![
        6 => (-300..300i64).prop_map(AmountSpec::Hundredths),
        1 => prop_oneof![Just(Fx::MAX), Just(Fx::MIN)].prop_map(AmountSpec::Raw),
        3 => prop_oneof![
            Just("province.level / 10"),
            Just("province.population * 0.01 - province.level"),
            Just("if(province.coastal, 1.5, province.owner.stability / 7)"),
        ]
        .prop_map(AmountSpec::Read),
    ]
}

fn arbitrary_condition() -> impl Strategy<Value = Option<&'static str>> {
    prop_oneof![
        Just(None),
        Just(Some("province.coastal")),
        Just(Some("province.level > 100")),
        Just(Some("province.owner.is_player or actor.treasury > 100")),
    ]
}

fn arbitrary_cap() -> impl Strategy<Value = Option<Fx>> {
    proptest::option::of((-50_000..50_000i64).prop_map(|hundredths| fx_ratio(hundredths, 100)))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn total_in_equals_the_total_of_the_breakdown(
        items in proptest::collection::vec(
            (
                0..4u32,
                0..4u32,
                arbitrary_layer(),
                arbitrary_amount(),
                arbitrary_condition(),
            ),
            0..10,
        ),
        base in -100_000..100_000i64,
        (min, max) in (arbitrary_cap(), arbitrary_cap()),
        // The row asked about, and the row the caller's context binds: equal to it,
        // another one or none.
        row in 0..2u32,
        bound in proptest::option::of(0..2u32),
    ) {
        let data = world();
        let schema = schema();
        let target = ModifierTarget { table: "province", row };
        let mut set = ModifierSet::new();
        for (kind, id, layer, amount, condition) in items {
            let source = source(kind, id);
            let mut modifier = match amount {
                AmountSpec::Hundredths(value) => Modifier::fixed(source, fx_ratio(value, 100)),
                AmountSpec::Raw(value) => Modifier::fixed(source, value),
                AmountSpec::Read(text) => {
                    Modifier::computed(source, compile(text, &schema).unwrap()).unwrap()
                }
            }
            .in_layer(layer);
            if let Some(text) = condition {
                modifier = modifier
                    .when(compile_condition(text, &schema).unwrap())
                    .unwrap();
            }
            set.add(target, ModifierKey(0), modifier);
        }
        // A schema refuses caps that cross, so put them in order.
        let (min, max) = match (min, max) {
            (Some(a), Some(b)) => (Some(a.min(b)), Some(a.max(b))),
            caps => caps,
        };
        let schema = schema
            .modifier_key(ModifierKeyDecl {
                name: "tax",
                target: "province",
                stacking: Stacking { min, max },
            })
            .unwrap();
        let mut scopes = scopes();
        scopes[PROVINCE_SCOPE] = bound;
        let ctx = ctx(&data, &scopes);
        let base = fx_ratio(base, 100);
        let breakdown = set
            .breakdown_in(&schema, target, ModifierKey(0), base, PROVINCE_SCOPE, &ctx)
            .unwrap();
        let total = set
            .total_in(&schema, target, ModifierKey(0), base, PROVINCE_SCOPE, &ctx)
            .unwrap();
        prop_assert_eq!(total, breakdown.total);
        prop_assert!(breakdown.is_consistent());
    }
}
