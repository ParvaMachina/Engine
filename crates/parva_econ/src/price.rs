//! Prices: one step towards a target, and why the price is what it is.
//!
//! The target of a price is its base with the modifiers of the game's price key
//! stacked on it (shortage, stores, events: content), clamped into the caps the
//! schema declares for the key. The price then moves a share of the way there
//! ([`step`]).
//!
//! [`PriceRule::price`] computes a price without building any explanation;
//! [`PriceRule::explain`] computes the same numbers as a tree: the price before,
//! the base, every contribution with its source and condition, the caps, the
//! share and the result. Nothing is stored: the explanation is the same value
//! **as long as the expressions read the same inputs**. A price expression must
//! therefore read nothing the step changes (not the price itself), and only what
//! still holds when somebody asks; a game checks this on the read set of each
//! expression ([`Program::read_set`](parva_rules::Program::read_set)) when it
//! loads its content.

use parva_det::{Fx, fx::SCALE};
use parva_rules::{
    Ctx, ExplainKind, ExplainNode, ModifierKey, ModifierSet, ModifierTarget, Schema, Value,
};

use crate::Error;
use crate::error::{fit, non_negative, unit_interval};

/// `previous + (target - previous) * share`, the move rounded away from zero, so
/// that a price reaches its target and does not stop one rounding step short.
///
/// # Errors
///
/// [`Error::Negative`], and [`Error::AboveOne`] for the share.
pub fn step(previous: Fx, target: Fx, share: Fx) -> Result<Fx, Error> {
    non_negative("previous price", 0, previous)?;
    non_negative("target price", 0, target)?;
    unit_interval("price share", 0, share)?;
    let distance = i128::from(target.raw()) - i128::from(previous.raw());
    let scale = i128::from(SCALE);
    let exact = distance * i128::from(share.raw());
    // No further than the target, as the share is at most one.
    let moved = (exact.abs() + scale - 1) / scale * exact.signum();
    fit(i128::from(previous.raw()) + moved)
}

/// How the prices of a game are computed.
#[derive(Clone, Copy)]
pub struct PriceRule<'a> {
    /// The modifiers of the game.
    pub modifiers: &'a ModifierSet,
    /// The schema that declares `key` and its caps.
    pub schema: &'a Schema,
    /// The modifier key of the price.
    pub key: ModifierKey,
    /// The scope the expressions of `key` name their row by
    /// ([`Schema::scope_index`]).
    pub scope: usize,
}

/// The numbers one price step starts from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PriceInputs {
    /// The price before the step.
    pub previous: Fx,
    /// The price with no modifier.
    pub base: Fx,
    /// The share of the way to the target one step goes, within `0..=1`.
    pub share: Fx,
}

/// A computed price.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Price {
    /// Where the price is heading.
    pub target: Fx,
    /// The price after the step.
    pub value: Fx,
}

impl PriceRule<'_> {
    /// The price of the row `row`, whose expressions read through `ctx`.
    ///
    /// # Errors
    ///
    /// [`Error::Modifier`] for a key the schema does not declare for the table of
    /// `row`, [`Error::Negative`] for an input or a target below zero and
    /// [`Error::AboveOne`] for the share.
    pub fn price(
        &self,
        row: ModifierTarget,
        inputs: PriceInputs,
        ctx: &Ctx<'_>,
    ) -> Result<Price, Error> {
        non_negative("base price", 0, inputs.base)?;
        let target =
            self.modifiers
                .total_in(self.schema, row, self.key, inputs.base, self.scope, ctx)?;
        Ok(Price {
            target,
            value: step(inputs.previous, target, inputs.share)?,
        })
    }

    /// The price of [`price`](PriceRule::price) with the same arguments as a tree.
    /// The root holds the price; its children are the price before, the
    /// breakdown of the target, the share and the step.
    ///
    /// # Errors
    ///
    /// As [`price`](PriceRule::price).
    pub fn explain(
        &self,
        row: ModifierTarget,
        inputs: PriceInputs,
        ctx: &Ctx<'_>,
    ) -> Result<ExplainNode, Error> {
        non_negative("base price", 0, inputs.base)?;
        let breakdown = self.modifiers.breakdown_in(
            self.schema,
            row,
            self.key,
            inputs.base,
            self.scope,
            ctx,
        )?;
        let value = step(inputs.previous, breakdown.total, inputs.share)?;
        let mut target = breakdown.explain();
        target.text = format!("target: {}", target.text);
        let leaf = |kind, text: &str, value| ExplainNode {
            kind,
            text: text.to_owned(),
            value: Value::Fx(value),
            children: Vec::new(),
            conjunction: false,
        };
        Ok(ExplainNode {
            kind: ExplainKind::Total,
            text: "price".to_owned(),
            value: Value::Fx(value),
            children: vec![
                leaf(ExplainKind::Fact, "previous price", inputs.previous),
                target,
                leaf(ExplainKind::Fact, "share of the way", inputs.share),
                leaf(
                    ExplainKind::Stage,
                    "previous price + (target - previous price) * share of the way",
                    value,
                ),
            ],
            conjunction: false,
        })
    }
}
