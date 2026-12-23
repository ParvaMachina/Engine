//! Explanations for the tooltip: where a number came from.
//!
//! The simulation can itemise a country's tax efficiency ([`tax_efficiency`]): the base and every
//! modifier that contributes, with the ones whose condition is false listed as inactive. This
//! module turns that breakdown into nested tooltip content: the first level lists the sources
//! (with the stacking layer of the ones that do not simply add up), then what each stacking stage
//! came to, and a source that has a condition or a computed amount opens the explanation of it
//! (the value of every sub-expression) as the next level.

use parva_content::ContentDb;
use parva_det::Fx;
use parva_l10n::{Arg, Localization};
use parva_rules::{Breakdown, Contribution, ExplainNode, Layer};
use parva_sim::Snapshot;
use parva_ui::{TooltipContent, TooltipLine};

use super::strings::{modifier_name, number, signed_percent, text};
use crate::sim::systems::tax_efficiency;
use crate::sim::tables::CountryId;

/// How a contribution reads on the first level: its source, what it adds, whether it counts and,
/// when it does not simply add to the base, which stacking layer it is in.
pub fn contribution_line(l10n: &Localization, db: &ContentDb, item: &Contribution) -> String {
    let name = modifier_name(l10n, db, item.source);
    let (key, amount) = match (item.layer, item.active) {
        (Layer::Flat, true) => ("tooltip-line", signed_percent(l10n, item.amount)),
        (Layer::Increase, true) => ("tooltip-line-increase", signed_percent(l10n, item.amount)),
        (Layer::Multiply, true) => ("tooltip-line-multiply", number(l10n, item.amount, 2)),
        (Layer::Flat, false) => ("tooltip-line-inactive", signed_percent(l10n, item.amount)),
        (Layer::Increase, false) => (
            "tooltip-line-inactive-increase",
            signed_percent(l10n, item.amount),
        ),
        (Layer::Multiply, false) => (
            "tooltip-line-inactive-multiply",
            number(l10n, item.amount, 2),
        ),
    };
    l10n.format(
        key,
        &[("name", Arg::Text(name)), ("amount", Arg::Text(amount))],
    )
}

/// What the stacking stages came to: the sum of the flat sources, and every later stage that
/// changes it.
pub fn stage_lines(l10n: &Localization, breakdown: &Breakdown) -> Vec<String> {
    let stages = breakdown.stages();
    let value = |share: Fx| Arg::Text(signed_percent(l10n, share));
    let mut lines = vec![l10n.format("tooltip-stage-flat", &[("value", value(stages.flat))])];
    if stages.factor != Fx::ONE {
        lines.push(l10n.format(
            "tooltip-stage-increase",
            &[
                ("factor", Arg::Text(number(l10n, stages.factor, 2))),
                ("value", value(stages.increased)),
            ],
        ));
    }
    if stages.multiplied != stages.increased {
        lines.push(l10n.format(
            "tooltip-stage-multiply",
            &[("value", value(stages.multiplied))],
        ));
    }
    if stages.capped != stages.multiplied {
        lines.push(l10n.format("tooltip-stage-capped", &[("value", value(stages.capped))]));
    }
    lines
}

fn expression_lines(node: &ExplainNode) -> Vec<String> {
    node.render().lines().map(str::to_owned).collect()
}

/// The second level of a source: its condition and its amount, each as a rendered explanation.
fn source_detail(
    l10n: &Localization,
    db: &ContentDb,
    item: &Contribution,
) -> Option<TooltipContent> {
    if item.condition.is_none() && item.amount_explain.is_none() {
        return None;
    }
    let mut content = TooltipContent::titled(modifier_name(l10n, db, item.source));
    let parts = [
        ("tooltip-condition", &item.condition),
        ("tooltip-amount", &item.amount_explain),
    ];
    for (heading, node) in parts {
        let Some(node) = node else { continue };
        content = content.with_line(TooltipLine::plain(text(l10n, heading)));
        for line in expression_lines(node) {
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
pub fn breakdown_tooltip(
    l10n: &Localization,
    db: &ContentDb,
    breakdown: &Breakdown,
) -> TooltipContent {
    let mut content =
        TooltipContent::titled(text(l10n, "tooltip-tax-title")).with_body(l10n.format(
            "tooltip-tax-body",
            &[
                ("base", Arg::Text(number(l10n, breakdown.base, 2))),
                ("total", Arg::Text(signed_percent(l10n, breakdown.total))),
            ],
        ));
    for item in &breakdown.items {
        let line = contribution_line(l10n, db, item);
        content = content.with_line(match source_detail(l10n, db, item) {
            Some(detail) => TooltipLine::nested(line, detail),
            None => TooltipLine::plain(line),
        });
    }
    for line in stage_lines(l10n, breakdown) {
        content = content.with_line(TooltipLine::plain(line));
    }
    content
}

/// The tax efficiency of `country` itemised, and its tooltip. `None` when the snapshot has no
/// registered content or no such country.
pub fn tax_efficiency_tooltip(
    l10n: &Localization,
    snapshot: &Snapshot,
    db: &ContentDb,
    country: CountryId,
) -> Option<(Breakdown, TooltipContent)> {
    let breakdown = tax_efficiency(snapshot, country)?;
    let tooltip = breakdown_tooltip(l10n, db, &breakdown);
    Some((breakdown, tooltip))
}
