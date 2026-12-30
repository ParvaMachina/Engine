//! Why a price is what it is: the step of the last turn of its market, worked
//! out again from what the row keeps (the price before, what was on offer and
//! what was asked for) and the content.

use parva_rules::{Ctx, ExplainKind, ExplainNode, ModifierTarget};
use parva_sim::Snapshot;

use super::market::{price_inputs, price_rule};
use super::tables::{MarketGoodId, MarketGoodTable};
use crate::sim::content::{Runtime, SOURCE_PRICE_MODIFIER, runtime_of};
use crate::sim::view::WorldData;

/// The derivation of the price of row `row` of `market_good`: the price before,
/// the base price, every contribution with its source and condition, the caps,
/// the share of the way and the result.
///
/// `None` for a row that is not there, or a world without content.
pub(super) fn price(snapshot: &Snapshot, row: u32) -> Option<ExplainNode> {
    let runtime = runtime_of(snapshot).ok()?;
    let goods = snapshot.table::<MarketGoodTable>()?;
    let id = MarketGoodId::new(row, 0);
    let good = usize::try_from(goods.get_good(id)?).ok()?;
    let inputs = price_inputs(runtime, good, goods.get_price_before(id)?)?;
    let target = ModifierTarget {
        table: "market_good",
        row,
    };
    let rule = price_rule(runtime);
    let data = WorldData(snapshot);
    let mut tree = rule.explain(target, inputs, &Ctx::new(&data, &[])).ok()?;
    name_modifiers(runtime, &mut tree);
    Some(tree)
}

/// Puts the id of its price modifier before the label of every contribution.
fn name_modifiers(runtime: &Runtime, node: &mut ExplainNode) {
    if let ExplainKind::Contribution(source) | ExplainKind::Inactive(source) = node.kind
        && source.kind == SOURCE_PRICE_MODIFIER
        && let Some(id) = runtime.price_modifier_ids.get(source.id as usize)
    {
        node.text = format!("{id}: {}", node.text);
    }
    for child in &mut node.children {
        name_modifiers(runtime, child);
    }
}
