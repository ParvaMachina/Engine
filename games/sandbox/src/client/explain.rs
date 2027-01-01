//! Explanations for the tooltip: where a number came from.
//!
//! The simulation can itemise a country's tax efficiency ([`tax_efficiency`]): the base and every
//! modifier that contributes, with the ones whose condition is false listed as inactive. This
//! module turns that breakdown into nested tooltip content: the first level lists the sources
//! (with the stacking layer of the ones that do not simply add up), then what each stacking stage
//! came to, and a source that has a condition or a computed amount opens the explanation of it
//! (the value of every sub-expression) as the next level.
//!
//! The price of a good of a market is itemised the same way ([`price_tooltip`]), from the
//! derivation `sandbox explain --why market_good:<row>:price` prints: the price before, the base
//! price, every price modifier, the stacking stages, the target, the share of the way and the
//! price itself.

use parva_content::ContentDb;
use parva_det::Fx;
use parva_l10n::{Arg, Localization};
use parva_rules::{
    Breakdown, Contribution, ExplainKind, ExplainNode, Layer, ModifierSource, Value,
};
use parva_sim::Snapshot;
use parva_ui::{TooltipContent, TooltipLine};

use super::numbers::parse_fx;
use super::strings::{UNKNOWN_MARK, modifier_name, number, percent, signed_percent, text};
use crate::sim::content::KIND_PRICE_MODIFIER;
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

/// Whether `node` is a number or a truth value written out, which explains itself.
fn is_literal(node: &ExplainNode) -> bool {
    node.children.is_empty() && matches!(node.text.trim(), "true" | "false")
        || node.children.is_empty() && parse_fx(&node.text).is_some()
}

/// The source text of an expression for a reader: the values it reads by name, the operators as
/// signs and the numbers in the digits of the language. What has no translation stays as it is
/// written.
pub fn readable_expression(l10n: &Localization, source: &str) -> String {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
    let mut out = String::new();
    let mut rest = source.trim();
    while let Some(first) = rest.chars().next() {
        if first.is_whitespace() {
            out.push(' ');
            rest = rest.trim_start();
        } else if word(first) {
            let end = rest.find(|c| !word(c)).unwrap_or(rest.len());
            let (token, tail) = rest.split_at(end);
            rest = tail;
            // A negated value reads in the word order of the language.
            let operand = (token == "not")
                .then(|| tail.trim_start())
                .and_then(|after| {
                    let end = after.find(|c| !word(c)).unwrap_or(after.len());
                    (end > 0).then(|| after.split_at(end))
                });
            match operand {
                Some((operand, tail)) => {
                    let what = Arg::Text(readable_word(l10n, operand));
                    out.push_str(&l10n.format("rule-negated", &[("what", what)]));
                    rest = tail;
                }
                None => out.push_str(&readable_word(l10n, token)),
            }
        } else if first == '"' {
            let end = rest[1..].find('"').map_or(rest.len(), |at| at + 2);
            let (token, tail) = rest.split_at(end);
            out.push_str(token);
            rest = tail;
        } else {
            let signs = [(">=", "≥"), ("<=", "≤"), ("!=", "≠"), ("==", "=")];
            match signs.iter().find(|(ascii, _)| rest.starts_with(ascii)) {
                Some((ascii, sign)) => {
                    out.push_str(sign);
                    rest = &rest[ascii.len()..];
                }
                None => {
                    out.push(first);
                    rest = &rest[first.len_utf8()..];
                }
            }
        }
    }
    out
}

fn readable_word(l10n: &Localization, token: &str) -> String {
    if token.starts_with(|c: char| c.is_ascii_digit()) {
        return parse_fx(token).map_or_else(|| token.to_owned(), |value| number(l10n, value, 4));
    }
    let key = match token {
        "and" | "or" | "not" => format!("rule-{token}"),
        "true" => "rule-yes".to_owned(),
        "false" => "rule-no".to_owned(),
        _ => format!("rule-{}", token.replace('.', "-")),
    };
    if l10n.has_message(&key) {
        text(l10n, &key)
    } else {
        token.to_owned()
    }
}

fn readable_value(l10n: &Localization, value: &Value) -> String {
    match value {
        Value::Fx(number_value) => number(l10n, *number_value, 4),
        Value::Bool(true) => text(l10n, "rule-yes"),
        Value::Bool(false) => text(l10n, "rule-no"),
        other => other.to_string(),
    }
}

/// `node` and what it is made of, one line each with its depth. Numbers written in the rule are
/// not repeated under the expression that holds them.
fn expression_lines(
    l10n: &Localization,
    node: &ExplainNode,
    depth: u8,
    lines: &mut Vec<(u8, String)>,
) {
    let line = l10n.format(
        "rule-line",
        &[
            ("expr", Arg::Text(readable_expression(l10n, &node.text))),
            ("value", Arg::Text(readable_value(l10n, &node.value))),
        ],
    );
    lines.push((depth, line));
    for child in &node.children {
        if !is_literal(child) {
            expression_lines(l10n, child, depth.saturating_add(1), lines);
        }
    }
}

/// The second level of a source: its condition and its amount, each as a rendered explanation.
fn source_detail(
    l10n: &Localization,
    db: &ContentDb,
    source: ModifierSource,
    condition: Option<&ExplainNode>,
    amount: Option<&ExplainNode>,
) -> Option<TooltipContent> {
    // A fixed amount is on the source's own line already.
    let amount = amount.filter(|node| !is_literal(node));
    if condition.is_none() && amount.is_none() {
        return None;
    }
    let mut content = TooltipContent::titled(modifier_name(l10n, db, source));
    let parts = [("tooltip-condition", condition), ("tooltip-amount", amount)];
    for (heading, node) in parts {
        let Some(node) = node else { continue };
        content = content.with_line(TooltipLine::plain(text(l10n, heading)));
        let mut lines = Vec::new();
        expression_lines(l10n, node, 1, &mut lines);
        for (indent, line) in lines {
            content = content.with_line(TooltipLine {
                text: line,
                indent,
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
        let detail = source_detail(
            l10n,
            db,
            item.source,
            item.condition.as_ref(),
            item.amount_explain.as_ref(),
        );
        content = content.with_line(match detail {
            Some(detail) => TooltipLine::nested(line, detail),
            None => TooltipLine::plain(line),
        });
    }
    for line in stage_lines(l10n, breakdown) {
        content = content.with_line(TooltipLine::plain(line));
    }
    content
}

/// How a price modifier stacks, as its definition says.
fn price_layer(db: &ContentDb, source: ModifierSource) -> Layer {
    let layer = db
        .kind(KIND_PRICE_MODIFIER)
        .and_then(|kind| {
            kind.iter()
                .nth(usize::try_from(source.id).unwrap_or(usize::MAX))
        })
        .and_then(|definition| definition.data().get("layer"))
        .and_then(|layer| layer.as_str());
    match layer {
        Some("increase") => Layer::Increase,
        Some("multiply") => Layer::Multiply,
        _ => Layer::Flat,
    }
}

/// An amount of gold as the price tooltip writes it.
fn price_amount(l10n: &Localization, value: &Value) -> String {
    readable_value(l10n, value)
}

/// One price modifier: its line and, behind it, its condition and amount.
fn price_contribution(
    l10n: &Localization,
    db: &ContentDb,
    node: &ExplainNode,
    source: ModifierSource,
    active: bool,
) -> TooltipLine {
    let name = modifier_name(l10n, db, source);
    // The condition is the truth value below the contribution, the amount the number.
    let condition = node
        .children
        .iter()
        .find(|child| matches!(child.value, Value::Bool(_)));
    let amount = node
        .children
        .iter()
        .find(|child| matches!(child.value, Value::Fx(_)));
    let layer = price_layer(db, source);
    let line = if active {
        let (key, written) = match (layer, &node.value) {
            (Layer::Flat, value) => ("tooltip-line", price_amount(l10n, value)),
            // A share of the price goes either way: a glut takes off, so it is no "increase".
            (Layer::Increase, Value::Fx(share)) => {
                ("price-tooltip-change", signed_percent(l10n, *share))
            }
            (Layer::Multiply, value) => ("tooltip-line-multiply", price_amount(l10n, value)),
            (Layer::Increase, value) => ("price-tooltip-change", price_amount(l10n, value)),
        };
        l10n.format(
            key,
            &[("name", Arg::Text(name)), ("amount", Arg::Text(written))],
        )
    } else {
        l10n.format("price-tooltip-inactive", &[("name", Arg::Text(name))])
    };
    match source_detail(l10n, db, source, condition, amount) {
        Some(detail) => TooltipLine::nested(line, detail),
        None => TooltipLine::plain(line),
    }
}

/// A running value after a stacking stage of the price's target. The engine labels the stages
/// in English; anything it labels otherwise is the limits of the price.
fn price_stage(l10n: &Localization, node: &ExplainNode) -> String {
    let value = ("value", Arg::Text(price_amount(l10n, &node.value)));
    if node.text == "after flat" {
        return l10n.format("price-stage-flat", &[value]);
    }
    if let Some(factor) = node
        .text
        .strip_prefix("after increases (x")
        .and_then(|rest| rest.strip_suffix(')'))
        .and_then(parse_fx)
    {
        let factor = ("factor", Arg::Text(number(l10n, factor, 2)));
        return l10n.format("price-stage-change", &[factor, value]);
    }
    if node.text == "after multipliers" {
        return l10n.format("tooltip-stage-multiply", &[value]);
    }
    l10n.format("tooltip-stage-capped", &[value])
}

/// The tooltip of the price of `good`, from the derivation of its cell
/// (`sim::econ::derivation`): one line for every item of it, in its order.
pub fn price_tooltip(
    l10n: &Localization,
    db: &ContentDb,
    good: &str,
    tree: &ExplainNode,
) -> TooltipContent {
    let mut facts = tree
        .children
        .iter()
        .filter(|node| node.kind == ExplainKind::Fact);
    let (previous, share) = (facts.next(), facts.next());
    let written = |node: Option<&ExplainNode>| {
        node.map_or_else(
            || UNKNOWN_MARK.to_owned(),
            |node| price_amount(l10n, &node.value),
        )
    };
    let value = price_amount(l10n, &tree.value);
    let mut content = TooltipContent::titled(l10n.format(
        "price-tooltip-title",
        &[("good", Arg::Text(good.to_owned()))],
    ))
    .with_body(l10n.format(
        "price-tooltip-body",
        &[
            ("value", Arg::Text(value.clone())),
            ("previous", Arg::Text(written(previous))),
        ],
    ));
    let line = |key: &str, value: String| {
        TooltipLine::plain(l10n.format(key, &[("value", Arg::Text(value))]))
    };
    let target = tree
        .children
        .iter()
        .find(|node| node.kind == ExplainKind::Total);
    for node in target.into_iter().flat_map(|target| &target.children) {
        content = content.with_line(match node.kind {
            ExplainKind::Base => line("price-tooltip-base", price_amount(l10n, &node.value)),
            ExplainKind::Contribution(source) => price_contribution(l10n, db, node, source, true),
            ExplainKind::Inactive(source) => price_contribution(l10n, db, node, source, false),
            _ => TooltipLine::plain(price_stage(l10n, node)),
        });
    }
    let share = share.map_or_else(
        || UNKNOWN_MARK.to_owned(),
        |node| match &node.value {
            Value::Fx(share) => percent(l10n, *share),
            other => other.to_string(),
        },
    );
    content
        .with_line(line("price-tooltip-target", written(target)))
        .with_line(line("price-tooltip-share", share))
        .with_line(line("price-tooltip-result", value))
}

/// The tooltip of a price in a market the player's country has no land in: its makeup is not
/// news.
pub fn unknown_price_tooltip(l10n: &Localization, good: &str) -> TooltipContent {
    TooltipContent::titled(l10n.format(
        "price-tooltip-title",
        &[("good", Arg::Text(good.to_owned()))],
    ))
    .with_body(text(l10n, "price-tooltip-unknown"))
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
