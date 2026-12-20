//! Explanations for the tooltip: where a number came from.
//!
//! The simulation can itemise a country's tax efficiency ([`tax_efficiency`]): the base and every
//! modifier that contributes, with the ones whose condition is false listed as inactive. This
//! module turns that breakdown into nested tooltip content: the first level lists the sources,
//! and a source that has a condition or a computed amount opens the explanation of it (the value
//! of every sub-expression) as the next level.

use parva_content::ContentDb;
use parva_rules::{Breakdown, Contribution, ExplainNode};
use parva_sim::Snapshot;
use parva_ui::{TooltipContent, TooltipLine};

use super::names::{fx_fixed, modifier_title, signed_percent};
use crate::sim::systems::tax_efficiency;
use crate::sim::tables::CountryId;

/// How a contribution reads on the first level: its source, what it adds, and whether it counts.
pub fn contribution_line(db: &ContentDb, item: &Contribution) -> String {
    let name = modifier_title(db, item.source);
    if item.active {
        format!("{name}: {}", signed_percent(item.amount))
    } else {
        format!(
            "{name}: inactive (would be {})",
            signed_percent(item.amount)
        )
    }
}

fn expression_lines(node: &ExplainNode) -> Vec<String> {
    node.render().lines().map(str::to_owned).collect()
}

/// The second level of a source: its condition and its amount, each as a rendered explanation.
fn source_detail(db: &ContentDb, item: &Contribution) -> Option<TooltipContent> {
    if item.condition.is_none() && item.amount_explain.is_none() {
        return None;
    }
    let mut content = TooltipContent::titled(modifier_title(db, item.source));
    if let Some(condition) = &item.condition {
        content = content.with_line(TooltipLine::plain("Condition"));
        for line in expression_lines(condition) {
            content = content.with_line(TooltipLine {
                text: line,
                indent: 1,
                nested: None,
            });
        }
    }
    if let Some(amount) = &item.amount_explain {
        content = content.with_line(TooltipLine::plain("Amount"));
        for line in expression_lines(amount) {
            content = content.with_line(TooltipLine {
                text: line,
                indent: 1,
                nested: None,
            });
        }
    }
    Some(content)
}

/// The tooltip of a breakdown.
pub fn breakdown_tooltip(db: &ContentDb, breakdown: &Breakdown) -> TooltipContent {
    let mut content = TooltipContent::titled("Tax efficiency").with_body(format!(
        "Base {} plus what the sources below add: {} in all.",
        fx_fixed(breakdown.base, 2),
        signed_percent(breakdown.total)
    ));
    for item in &breakdown.items {
        let text = contribution_line(db, item);
        content = content.with_line(match source_detail(db, item) {
            Some(detail) => TooltipLine::nested(text, detail),
            None => TooltipLine::plain(text),
        });
    }
    content
}

/// The tax efficiency of `country` itemised, and its tooltip. `None` when the snapshot has no
/// registered content or no such country.
pub fn tax_efficiency_tooltip(
    snapshot: &Snapshot,
    db: &ContentDb,
    country: CountryId,
) -> Option<(Breakdown, TooltipContent)> {
    let breakdown = tax_efficiency(snapshot, country)?;
    let tooltip = breakdown_tooltip(db, &breakdown);
    Some((breakdown, tooltip))
}
