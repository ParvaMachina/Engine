//! Probability: chances and weighted choices on top of `parva_det::rng`.
//!
//! Random numbers in the simulation are a pure function of a *draw key*
//! `(seed, tick, system, entity, purpose)` and a counter, never of a hidden
//! generator (ADR-010). This module is the rule-level face of that:
//!
//! - [`Probability`]: a fixed-point value in `[0, 1]`; [`roll`] decides a yes/no
//!   draw. A roll always consumes exactly one draw, whatever the probability, so
//!   the draws after it do not depend on how likely it was.
//! - [`Chance`]: a compiled number expression read as a probability (a chance
//!   that may depend on the world, e.g. `0.1 + actor.stability / 500`).
//! - [`WeightedChoice`]: options with weight expressions (and optional
//!   conditions that take an option out), picked with
//!   [`RngStream::next_weighted`]. The same weights and the same
//!   `(seed, stream, counter)` always pick the same option.
//!
//! Rules themselves stay pure: nothing here is reachable from an expression.
//! The caller owns the stream and decides the draw coordinates, which is what
//! lets a replay or a bisect reproduce the draw.

use std::collections::BTreeSet;

use parva_det::fx::SCALE;
use parva_det::{Fx, RngStream, weighted_index};

use crate::eval::Ctx;
use crate::ir::Program;
use crate::limits::MAX_WEIGHTED_OPTIONS;
use crate::schema::{ColumnRef, Schema, Ty};
use crate::{Error, ErrorKind, LocatedError, Span, compile_as, compile_condition};

/// A probability: a fixed-point number clamped to `[0, 1]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Probability(Fx);

impl Probability {
    /// Never.
    pub const ZERO: Probability = Probability(Fx::ZERO);
    /// Always.
    pub const ONE: Probability = Probability(Fx::ONE);

    /// Clamps `value` into `[0, 1]`.
    pub fn new(value: Fx) -> Probability {
        Probability(value.max(Fx::ZERO).min(Fx::ONE))
    }

    /// `percent` out of 100, clamped.
    pub fn from_percent(percent: Fx) -> Probability {
        Probability::new(percent / Fx::from_int(100))
    }

    /// The per-pulse probability of an event that is checked every `pulse_days`
    /// days and should fire after `mean_days` days on average: `pulse / mean`,
    /// clamped. A mean of zero or less fires at every pulse.
    pub fn from_mean_time(mean_days: Fx, pulse_days: Fx) -> Probability {
        if mean_days <= Fx::ZERO {
            return Probability::ONE;
        }
        Probability::new(pulse_days / mean_days)
    }

    /// The probability as a number in `[0, 1]`.
    pub fn value(self) -> Fx {
        self.0
    }
}

/// Decides one yes/no draw: `true` with probability `probability`.
///
/// Takes exactly one draw from `stream`. The draw is uniform in steps of
/// `0.0001`, so `Probability::ZERO` is never true and `Probability::ONE` always.
pub fn roll(probability: Probability, stream: &mut RngStream) -> bool {
    let draw = stream.next_below(SCALE.unsigned_abs());
    // The probability is clamped to `[0, SCALE]`, so the conversion cannot fail.
    draw < u64::try_from(probability.0.raw()).unwrap_or(0)
}

/// A number expression read as a probability.
#[derive(Clone, Debug)]
pub struct Chance {
    program: Program,
}

impl Chance {
    /// Compiles `source` as a number expression.
    ///
    /// # Errors
    ///
    /// As [`compile_as`] with [`Ty::Fx`].
    pub fn compile(source: &str, schema: &Schema) -> Result<Chance, Error> {
        Ok(Chance {
            program: compile_as(source, schema, Ty::Fx)?,
        })
    }

    /// The probability in the world `ctx` reads, clamped to `[0, 1]`.
    pub fn probability(&self, ctx: &Ctx<'_>) -> Probability {
        Probability::new(self.program.eval_fx(ctx))
    }

    /// Takes one draw from `stream` at the probability of `ctx`'s world.
    pub fn roll(&self, ctx: &Ctx<'_>, stream: &mut RngStream) -> bool {
        roll(self.probability(ctx), stream)
    }

    /// The compiled expression.
    pub fn program(&self) -> &Program {
        &self.program
    }

    /// Whether the chance reads the date or tick.
    pub fn uses_clock(&self) -> bool {
        self.program.uses_clock()
    }

    /// Ids of the events the chance asks about with `had_event`, sorted.
    pub fn event_ids(&self) -> Vec<&str> {
        self.program.event_ids()
    }
}

/// Surface form of one option of a weighted choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WeightedOptionSpec {
    /// Number expression for the weight; zero and negative weights make the
    /// option unpickable.
    pub weight: String,
    /// `Bool` expression that must hold for the option to be pickable; `None`
    /// means always.
    pub when: Option<String>,
}

impl WeightedOptionSpec {
    /// An option with a weight and no condition.
    pub fn new(weight: impl Into<String>) -> WeightedOptionSpec {
        WeightedOptionSpec {
            weight: weight.into(),
            when: None,
        }
    }

    /// The same option, available only when `condition` holds.
    #[must_use]
    pub fn when(mut self, condition: impl Into<String>) -> WeightedOptionSpec {
        self.when = Some(condition.into());
        self
    }
}

#[derive(Clone, Debug)]
struct WeightedOption {
    weight: Program,
    when: Option<Program>,
}

/// A compiled weighted choice over a fixed list of options.
#[derive(Clone, Debug)]
pub struct WeightedChoice {
    options: Vec<WeightedOption>,
    reads: BTreeSet<ColumnRef>,
    events: BTreeSet<String>,
    uses_clock: bool,
}

/// Compiles the options of a weighted choice.
///
/// # Errors
///
/// Returns the first error with its location (`[2].weight`, `[0].when`). More
/// than [`MAX_WEIGHTED_OPTIONS`] options is [`ErrorKind::Limit`].
pub fn compile_weighted(
    specs: &[WeightedOptionSpec],
    schema: &Schema,
) -> Result<WeightedChoice, LocatedError> {
    if specs.len() > MAX_WEIGHTED_OPTIONS {
        return Err(LocatedError {
            location: String::new(),
            error: Error::new(
                ErrorKind::Limit,
                format!("a weighted choice has at most {MAX_WEIGHTED_OPTIONS} options"),
                Span { start: 0, end: 0 },
            ),
        });
    }
    let mut options = Vec::with_capacity(specs.len());
    let mut reads = BTreeSet::new();
    let mut events = BTreeSet::new();
    let mut uses_clock = false;
    for (index, spec) in specs.iter().enumerate() {
        let fail = |field: &str, error: Error| LocatedError {
            location: format!("[{index}].{field}"),
            error,
        };
        let weight =
            compile_as(&spec.weight, schema, Ty::Fx).map_err(|error| fail("weight", error))?;
        let when = spec
            .when
            .as_deref()
            .map(|source| compile_condition(source, schema))
            .transpose()
            .map_err(|error| fail("when", error))?;
        for program in std::iter::once(&weight).chain(when.as_ref()) {
            reads.extend(program.read_set().iter().copied());
            events.extend(program.event_ids().into_iter().map(str::to_string));
            uses_clock |= program.uses_clock();
        }
        options.push(WeightedOption { weight, when });
    }
    Ok(WeightedChoice {
        options,
        reads,
        events,
        uses_clock,
    })
}

/// The weight an option contributes: its value in raw fixed-point units, zero
/// for negative weights.
fn raw_weight(weight: Fx) -> u64 {
    u64::try_from(weight.raw()).unwrap_or(0)
}

impl WeightedChoice {
    /// Number of options.
    pub fn len(&self) -> usize {
        self.options.len()
    }

    /// Whether there are no options.
    pub fn is_empty(&self) -> bool {
        self.options.is_empty()
    }

    /// Every column the weights and conditions can read, sorted.
    pub fn read_set(&self) -> &BTreeSet<ColumnRef> {
        &self.reads
    }

    /// Whether any weight or condition reads the date or tick. A choice that
    /// does depends on more than the tables.
    pub fn uses_clock(&self) -> bool {
        self.uses_clock
    }

    /// Ids of the events weights and conditions ask about with `had_event`, sorted.
    pub fn event_ids(&self) -> Vec<&str> {
        self.events.iter().map(String::as_str).collect()
    }

    /// The effective weight of every option in the world `ctx` reads: its weight
    /// expression, or zero when its condition is false or the weight negative.
    pub fn weights(&self, ctx: &Ctx<'_>) -> Vec<Fx> {
        self.options
            .iter()
            .map(|option| {
                let available = option
                    .when
                    .as_ref()
                    .is_none_or(|condition| condition.eval_bool(ctx));
                if available {
                    option.weight.eval_fx(ctx).max(Fx::ZERO)
                } else {
                    Fx::ZERO
                }
            })
            .collect()
    }

    fn raw_weights(&self, ctx: &Ctx<'_>) -> Vec<u64> {
        self.weights(ctx).into_iter().map(raw_weight).collect()
    }

    /// Picks an option index from the next draw of `stream`; `None` when no
    /// option has a positive weight (no draw is taken then).
    ///
    /// Unlike [`roll`], the number of draws taken depends on the weights: none
    /// when nothing can be picked, one for totals that fit 64 bits (more when
    /// the draw is rejected to avoid bias), two or more for wider totals. Code
    /// that takes further draws from the same `stream` afterwards should use
    /// [`pick_at`](WeightedChoice::pick_at) with fixed coordinates instead.
    pub fn pick(&self, ctx: &Ctx<'_>, stream: &mut RngStream) -> Option<usize> {
        stream.next_weighted(&self.raw_weights(ctx))
    }

    /// Picks the option for the draw `(seed, stream, counter)`; stateless, so it
    /// is a pure function of the world and the coordinates.
    pub fn pick_at(&self, ctx: &Ctx<'_>, seed: u64, stream: u64, counter: u64) -> Option<usize> {
        weighted_index(seed, stream, counter, &self.raw_weights(ctx))
    }
}
