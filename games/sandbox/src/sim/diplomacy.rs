//! What countries think of each other: a pair relation
//! ([`Opinion`](super::tables::Opinion)).
//!
//! Wars and conquest sour it, peaceful neighbourhood mends it:
//!
//! - a declaration of war costs the aggressor in the eyes of its target, and the
//!   target in the eyes of the aggressor;
//! - a province taken costs the taker in the eyes of the country that lost it;
//! - `diplomacy` (monthly, staggered by country): the opinion a country has of a
//!   neighbour it is at peace with moves one point towards
//!   [`NEIGHBOUR_OPINION`], and the opinion it has of anyone else one point
//!   towards neutral.
//!
//! The AI reads it when it weighs a war.

use std::collections::{BTreeMap, BTreeSet};

use parva_det::Fx;
use parva_map::MapGraph;
use parva_sim::{ApplyCtx, DecideCtx, Effect, EffectSink, RowId, SystemError};

use super::map::graph;
use super::tables::{CountryId, CountryTable, Opinion, OpinionTable, ProvinceId, ProvinceTable};
use super::{MAX_OPINION, MIN_OPINION, NEIGHBOUR_OPINION, OPINION_DRIFT};

/// What `from` thinks of `to`; neutral (`0`) when there is no row.
pub fn opinion(opinions: &OpinionTable, from: CountryId, to: CountryId) -> Fx {
    opinions
        .find(from, to)
        .and_then(|id| opinions.get_value(id))
        .unwrap_or(Fx::ZERO)
}

/// Sets what `from` thinks of `to`, within the bounds; a neutral opinion has no
/// row.
fn store(
    opinions: &mut OpinionTable,
    from: CountryId,
    to: CountryId,
    value: Fx,
) -> Result<(), SystemError> {
    let value = value.max(MIN_OPINION).min(MAX_OPINION);
    if value == Fx::ZERO {
        opinions.remove_pair(from, to);
        return Ok(());
    }
    opinions
        .upsert(Opinion { from, to, value })
        .map(|_| ())
        .map_err(|error| SystemError::Failed(format!("opinion: {error}")))
}

/// Moves what `from` thinks of `to` by `delta`.
///
/// # Errors
///
/// Fails when the caller did not declare the `opinion` table for writing.
pub fn shift_opinion(
    ctx: &mut ApplyCtx<'_>,
    from: CountryId,
    to: CountryId,
    delta: Fx,
) -> Result<(), SystemError> {
    let opinions = ctx.table_mut::<OpinionTable>()?;
    let next = opinion(opinions, from, to) + delta;
    store(opinions, from, to, next)
}

/// The countries that own land next to `country`'s.
pub fn neighbours(
    graph: &MapGraph,
    provinces: &ProvinceTable,
    country: CountryId,
) -> BTreeSet<CountryId> {
    let mut found = BTreeSet::new();
    for province in provinces.by_owner(country) {
        let Some(info) = graph.provinces().get(province.index() as usize) else {
            continue;
        };
        for edge in graph.edges_of(info.id) {
            let Some(row) = graph.index_of(edge.to) else {
                continue;
            };
            let Ok(row) = u32::try_from(row) else {
                continue;
            };
            let owner = provinces
                .get_owner(ProvinceId::new(row, 0))
                .unwrap_or(CountryId::NONE);
            if !owner.is_none() && owner != country {
                found.insert(owner);
            }
        }
    }
    found
}

/// One month of what a country thinks of the others.
struct Drift {
    from: CountryId,
    /// The countries whose opinion changes, with where each is heading.
    targets: BTreeMap<CountryId, Fx>,
}

impl Effect for Drift {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let opinions = ctx.table_mut::<OpinionTable>()?;
        for (to, target) in &self.targets {
            let current = opinion(opinions, self.from, *to);
            let next = if current < *target {
                (current + OPINION_DRIFT).min(*target)
            } else {
                (current - OPINION_DRIFT).max(*target)
            };
            if next != current {
                store(opinions, self.from, *to, next)?;
            }
        }
        Ok(())
    }
}

/// Monthly, spread over the month by country: opinions drift towards what the
/// neighbourhood says.
pub fn drift(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let countries = ctx.table::<CountryTable>()?;
    let provinces = ctx.table::<ProvinceTable>()?;
    let opinions = ctx.table::<OpinionTable>()?;
    let graph = graph().map_err(|error| SystemError::Failed(error.to_string()))?;
    for id in countries.ids() {
        if !ctx.owns(u64::from(id.index())) {
            continue;
        }
        // Every opinion held heads for neutral, unless a neighbour at peace says
        // otherwise; at war, a neighbour's opinion stays where the war put it.
        let mut targets: BTreeMap<CountryId, Fx> = opinions
            .iter_from(id)
            .filter_map(|row| Some((opinions.get_to(row)?, Fx::ZERO)))
            .collect();
        for other in neighbours(graph, provinces, id) {
            if countries.get_enemy(id) == Some(other) {
                targets.remove(&other);
            } else {
                targets.insert(other, NEIGHBOUR_OPINION);
            }
        }
        if !targets.is_empty() {
            out.emit(id.to_raw(), Drift { from: id, targets });
        }
    }
    Ok(())
}
