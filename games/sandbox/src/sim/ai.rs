//! The AI (ADR-011): one decision per country per month, from a utility of the
//! options in front of it.
//!
//! The AI is a decide system. It reads the tick's snapshot and nothing else, and
//! it changes the world only by asking for the same commands a player sends
//! (`EffectSink::command`): there is no second path into the state. Its orders
//! run at the next tick boundary, in the engine's internal lane, are validated
//! against the state of that boundary and logged with the AI as their source; an
//! order the rules refuse is refused like a player's, and shows up in the log with
//! its reason. Its randomness is the engine's counter-based stream, so a replay
//! derives the same decisions.
//!
//! A country weighs, in turn:
//!
//! 1. its tax rate: up when the treasury is thin and the people calm, down when
//!    they are restless or the treasury overflows;
//! 2. a war on a neighbour: attractive when its armies outweigh the neighbour's
//!    by enough, tempered by a little noise and a monthly chance;
//! 3. its armies: while at war, idle armies go for the nearest enemy province
//!    they can walk to; at peace they go home to the capital.

use std::collections::BTreeSet;

use parva_det::Fx;
use parva_map::MapGraph;
use parva_sim::{DecideCtx, EffectSink, RowId, SystemError};

use super::commands::{DeclareWar, MoveArmy, SetTaxRate, issuer_of};
use super::map::{MapRoutes, center_distance_squared, graph};
use super::tables::{
    ArmyId, ArmyTable, Country, CountryId, CountryTable, ProvinceId, ProvinceTable,
};
use super::{
    AI_MAX_TAX_RATE, AI_MIN_ARMY_STRENGTH_FOR_WAR, AI_MIN_TAX_RATE, AI_MIN_TREASURY_FOR_WAR,
    AI_TAX_STEP, AI_WAR_THRESHOLD, KIND_LAND,
};

/// Random-stream purpose of the war decision.
const PURPOSE_WAR: u32 = 2;

fn strength_of(armies: &ArmyTable, owner: CountryId) -> Fx {
    armies
        .by_owner(owner)
        .iter()
        .filter_map(|army| armies.get_strength(*army))
        .sum()
}

/// The tax rate the country wants next, if it wants a change.
fn tax_decision(country: &Country) -> Option<Fx> {
    let thin_treasury = country.treasury < Fx::from_int(40);
    let calm = country.stability > Fx::from_int(40);
    let restless = country.stability < Fx::from_int(30);
    let overflowing = country.treasury > Fx::from_int(400);
    let wanted = if thin_treasury && calm {
        (country.tax_rate + AI_TAX_STEP).min(AI_MAX_TAX_RATE)
    } else if restless || overflowing {
        (country.tax_rate - AI_TAX_STEP).max(AI_MIN_TAX_RATE)
    } else {
        country.tax_rate
    };
    (wanted != country.tax_rate).then_some(wanted)
}

/// The countries that own land next to `country`'s.
fn neighbours(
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

/// The neighbour worth declaring war on, with how worthwhile, if any is.
fn war_decision(
    ctx: &DecideCtx<'_>,
    id: CountryId,
    country: &Country,
    countries: &CountryTable,
    provinces: &ProvinceTable,
    armies: &ArmyTable,
    graph: &MapGraph,
) -> Option<CountryId> {
    // The dice are thrown before any early exit, so the number of draws does not
    // depend on the state: the streams stay in step whatever the branch.
    let mut dice = ctx.rng(id.to_raw(), PURPOSE_WAR);
    let noise = Fx::from_int(i64::try_from(dice.next_below(5)).unwrap_or(0));
    let in_the_mood = dice.chance(1, 6);
    if country.at_war
        || ctx.tick() < country.truce_until
        || country.treasury < AI_MIN_TREASURY_FOR_WAR
        || !in_the_mood
    {
        return None;
    }
    let mine = strength_of(armies, id);
    if mine < AI_MIN_ARMY_STRENGTH_FOR_WAR {
        return None;
    }
    let mut best: Option<(Fx, CountryId)> = None;
    for other in neighbours(graph, provinces, id) {
        let Some(theirs) = countries.get(other) else {
            continue;
        };
        if theirs.at_war || ctx.tick() < theirs.truce_until {
            continue;
        }
        let their_strength = strength_of(armies, other);
        // How much stronger we are, in tens: positive means we would likely win.
        let utility = (mine.saturating_mul_int(4) - their_strength.saturating_mul_int(5))
            .saturating_div_int(20)
            + noise;
        if utility >= AI_WAR_THRESHOLD && best.is_none_or(|(score, _)| utility > score) {
            best = Some((utility, other));
        }
    }
    best.map(|(_, other)| other)
}

/// The enemy province an army at `from` should march on: the nearest one it can
/// walk to, unless it already stands in one.
fn target_province(
    routes: &MapRoutes,
    graph: &MapGraph,
    provinces: &ProvinceTable,
    enemy: CountryId,
    from: ProvinceId,
) -> Option<ProvinceId> {
    let mut candidates: Vec<(i64, ProvinceId)> = provinces
        .by_owner(enemy)
        .iter()
        .filter(|province| provinces.get_kind(**province) == Some(KIND_LAND))
        .filter_map(|province| {
            Some((
                center_distance_squared(graph, from.index(), province.index())?,
                *province,
            ))
        })
        .collect();
    candidates.sort();
    candidates
        .into_iter()
        .find(|(_, province)| routes.next_hop(from.index(), province.index()).is_some())
        .map(|(_, province)| province)
}

/// Monthly, spread over the month by country: every AI country decides.
pub fn think(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let countries = ctx.table::<CountryTable>()?;
    let provinces = ctx.table::<ProvinceTable>()?;
    let armies = ctx.table::<ArmyTable>()?;
    let routes = ctx.resource::<MapRoutes>()?;
    let graph = graph().map_err(|error| SystemError::Failed(error.to_string()))?;

    for id in countries.ids() {
        if !ctx.owns(u64::from(id.index())) {
            continue;
        }
        let Some(country) = countries.get(id) else {
            continue;
        };
        if !country.ai {
            continue;
        }
        let issuer = issuer_of(id);

        if let Some(rate) = tax_decision(&country) {
            out.command(issuer, SetTaxRate { country: id, rate });
        }

        let declared = war_decision(ctx, id, &country, countries, provinces, armies, graph);
        if let Some(target) = declared {
            out.command(
                issuer,
                DeclareWar {
                    aggressor: id,
                    target,
                },
            );
        }
        let enemy = declared.or_else(|| country.at_war.then_some(country.enemy));

        let own_armies: Vec<ArmyId> = armies.by_owner(id).to_vec();
        for army_id in own_armies {
            let Some(army) = armies.get(army_id) else {
                continue;
            };
            if !army.next_stop.is_none() || !army.destination.is_none() {
                continue;
            }
            let destination = match enemy {
                Some(enemy) => {
                    let standing_in_enemy_land = provinces.get_owner(army.location) == Some(enemy);
                    if standing_in_enemy_land {
                        None
                    } else {
                        target_province(routes, graph, provinces, enemy, army.location)
                    }
                }
                None => (army.location != country.capital && !country.capital.is_none())
                    .then_some(country.capital),
            };
            if let Some(destination) = destination {
                out.command(
                    issuer,
                    MoveArmy {
                        army: army_id,
                        destination,
                    },
                );
            }
        }
    }
    Ok(())
}
