//! Modifier aggregation: totals equal their items, every item names its source.

mod common;

use common::{PROVINCE_SCOPE, ctx, schema, scopes, world};
use parva_rules::{
    ExplainKind, Modifier, ModifierError, ModifierKey, ModifierSet, ModifierSource, ModifierTarget,
    Ty, Value, compile, compile_condition,
};
use parva_sim::Fx;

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
