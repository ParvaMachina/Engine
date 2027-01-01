//! The systems of the sandbox (ADR-009): what happens on its own as days pass.
//!
//! Every system is a decide system: it reads the tick's snapshot and emits
//! effects, which the engine applies in a fixed order. An effect re-reads the
//! live state when it applies, because effects of earlier systems may have
//! changed it since the snapshot was taken.
//!
//! - `march` (daily): armies walk their routes, a leg at a time;
//! - `combat` (daily): armies of countries at war that stand in one province fight;
//! - `siege` (daily): an army standing in an enemy or ownerless province takes it;
//! - `economy` (monthly, staggered by country): upkeep paid to the people of the
//!   capital (of the whole country when nobody lives there), what the country
//!   spends at its markets, stability, growth; without the `market` feature also
//!   the taxes, on development (with it they are levied on what people earn, in
//!   the `market` system);
//! - `summaries` (daily, exclusive): the army strength of every country and the
//!   garrison and population of every province, columns that news of them can
//!   carry.
//!
//! Construction, diplomacy, the sandbox's own scheduled events and the AI have
//! their own modules; the content events are the engine's.

use std::collections::BTreeMap;

use parva_det::Fx;
use parva_rules::{Ctx, ModifierTarget};
use parva_sim::ledger::{self, Batch};
use parva_sim::{
    ApplyCtx, Column, DecideCtx, Effect, EffectSink, Invariant, RowId, SystemError, Table, World,
};

use super::commands::start_leg;
use super::content::{Runtime, TAX_EFFICIENCY, runtime_of};
use super::diplomacy::shift_opinion;
use super::econ;
use super::econ::tables::CohortTable;
use super::econ::{GOLD, MARKET, TAX, UPKEEP, pay_wages};
use super::map::MapRoutes;
use super::tables::{ArmyId, ArmyTable, CountryId, CountryTable, ProvinceId, ProvinceTable};
use super::view::WorldData;
use super::{
    ARMY_DEBT_LOSS, ARMY_MAX_STRENGTH, ARMY_RECOVERY, BASE_STABILITY, BATTLE_ATTRITION,
    CAPTURE_OPINION, GROWTH_PER_MONTH, KIND_LAND, MAX_DEVELOPMENT, MAX_STABILITY, MAX_TAX_RATE,
    MONTHLY_TAX_FACTOR, SIEGE_DAYS, STABILITY_PER_TAX_POINT, STABILITY_SMOOTHING, TAX_RATE_NEUTRAL,
    TREASURY_DEBT_STABILITY_COST, UPKEEP_PER_STRENGTH, WAR_STABILITY_COST,
};

/// Armies that stand still, by the province row they stand in, with their owners.
///
/// An army on the march is between provinces and takes no part in a battle or a
/// siege; it is standing again the day it arrives.
fn standing_armies(armies: &ArmyTable) -> BTreeMap<u32, Vec<(ArmyId, CountryId)>> {
    let mut standing: BTreeMap<u32, Vec<(ArmyId, CountryId)>> = BTreeMap::new();
    for id in armies.ids() {
        let Some(army) = armies.get(id) else { continue };
        if army.next_stop.is_none() && !army.location.is_none() {
            standing
                .entry(army.location.index())
                .or_default()
                .push((id, army.owner));
        }
    }
    standing
}

// --- summaries ------------------------------------------------------------------

/// The strength standing in every province and the strength of every country,
/// both by row slot, as the army table says.
fn army_totals(armies: &ArmyTable, provinces: usize, countries: usize) -> (Vec<Fx>, Vec<Fx>) {
    let mut garrisons = vec![Fx::ZERO; provinces];
    let mut strengths = vec![Fx::ZERO; countries];
    let add = |totals: &mut [Fx], row: u32, strength: Fx| {
        if let Some(total) = usize::try_from(row)
            .ok()
            .and_then(|row| totals.get_mut(row))
        {
            *total += strength;
        }
    };
    for id in armies.ids() {
        let Some(army) = armies.get(id) else { continue };
        if !army.owner.is_none() {
            add(&mut strengths, army.owner.index(), army.strength);
        }
        if army.next_stop.is_none() && !army.location.is_none() {
            add(&mut garrisons, army.location.index(), army.strength);
        }
    }
    (garrisons, strengths)
}

/// The rows of a column that differ from `totals`, with what they should hold.
/// Only those are written: a row left alone stays shared with the snapshots and
/// keeps its hash. Chunks that already agree are passed over whole.
fn changed(held: &Column<Fx>, totals: &[Fx]) -> Vec<(u32, Fx)> {
    let mut found = Vec::new();
    for ((chunk, wanted), first) in held
        .chunks()
        .zip(totals.chunks(held.chunk_rows()))
        .zip((0u32..).step_by(held.chunk_rows()))
    {
        if chunk == wanted {
            continue;
        }
        for ((held, total), row) in chunk.iter().zip(wanted).zip(first..) {
            if held != total {
                found.push((row, *total));
            }
        }
    }
    found
}

/// The people living in every province, by row slot, as the cohorts say.
fn population_totals(cohorts: &CohortTable, provinces: usize) -> Vec<Fx> {
    let mut totals = vec![Fx::ZERO; provinces];
    // Chunk by chunk, as this runs every day: a free slot holds no people.
    for (homes, sizes) in cohorts
        .home_column()
        .chunks()
        .zip(cohorts.size_column().chunks())
    {
        for (home, size) in homes.iter().zip(sizes) {
            if let Some(total) = totals.get_mut(home.index() as usize) {
                *total += *size;
            }
        }
    }
    totals
}

/// As [`store_garrisons`], for the provinces' population.
fn store_population(provinces: &mut ProvinceTable, totals: &[Fx]) {
    for (row, total) in changed(provinces.population_column(), totals) {
        provinces.set_population(ProvinceId::new(row, 0), total);
    }
}

/// Provinces are never removed, so a row's slot is its id.
fn store_garrisons(provinces: &mut ProvinceTable, garrisons: &[Fx]) {
    for (row, total) in changed(provinces.garrison_strength_column(), garrisons) {
        provinces.set_garrison_strength(ProvinceId::new(row, 0), total);
    }
}

/// As [`store_garrisons`], for the countries' army strength.
fn store_strengths(countries: &mut CountryTable, strengths: &[Fx]) {
    for (row, total) in changed(countries.army_strength_column(), strengths) {
        countries.set_army_strength(CountryId::new(row, 0), total);
    }
}

/// Daily, after everything that moves, raises or loses armies or people: the
/// summaries of the army and cohort tables.
pub fn summaries(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let provinces = ctx.table::<ProvinceTable>()?.slot_count();
    let countries = ctx.table::<CountryTable>()?.slot_count();
    let (garrisons, strengths) = army_totals(ctx.table::<ArmyTable>()?, provinces, countries);
    let population = population_totals(ctx.table::<CohortTable>()?, provinces);
    store_garrisons(ctx.table_mut::<ProvinceTable>()?, &garrisons);
    store_population(ctx.table_mut::<ProvinceTable>()?, &population);
    store_strengths(ctx.table_mut::<CountryTable>()?, &strengths);
    Ok(())
}

/// The summaries of a world outside the simulation: a new one, or one loaded
/// from a save that did not have the columns. Nothing changes in a world whose
/// summaries are up to date; a world without the tables is left alone.
pub fn summarise_world(world: &mut World) {
    let (Some(armies), Some(provinces), Some(countries)) = (
        world.table::<ArmyTable>(),
        world.table::<ProvinceTable>(),
        world.table::<CountryTable>(),
    ) else {
        return;
    };
    let (garrisons, strengths) =
        army_totals(armies, provinces.slot_count(), countries.slot_count());
    // A world whose people are not in cohorts keeps the population it has.
    let population = world
        .table::<CohortTable>()
        .filter(|cohorts| cohorts.row_count() > 0)
        .map(|cohorts| population_totals(cohorts, provinces.slot_count()));
    if let Some(provinces) = world.table_mut::<ProvinceTable>() {
        store_garrisons(provinces, &garrisons);
        if let Some(population) = population {
            store_population(provinces, &population);
        }
    }
    if let Some(countries) = world.table_mut::<CountryTable>() {
        store_strengths(countries, &strengths);
    }
}

// --- march ----------------------------------------------------------------------

/// One day of march (or the start of one) for an army.
struct Step {
    army: ArmyId,
}

impl Effect for Step {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let (army, hop) = {
            let armies = ctx.table::<ArmyTable>()?;
            let Some(army) = armies.get(self.army) else {
                return Ok(());
            };
            let starts_a_leg = army.next_stop.is_none()
                && !army.destination.is_none()
                && army.destination != army.location;
            let hop = if starts_a_leg {
                ctx.resource::<MapRoutes>()?
                    .next_hop(army.location.index(), army.destination.index())
            } else {
                None
            };
            (army, hop)
        };
        let armies = ctx.table_mut::<ArmyTable>()?;
        if !army.next_stop.is_none() {
            if army.leg_days > 1 {
                armies.set_leg_days(self.army, army.leg_days - 1);
                return Ok(());
            }
            // Arrived: the army stands in the province for a day before it goes on.
            armies.set_location(self.army, army.next_stop);
            armies.set_next_stop(self.army, ProvinceId::NONE);
            armies.set_leg_days(self.army, 0);
            if army.destination == army.next_stop {
                armies.set_destination(self.army, ProvinceId::NONE);
            }
            return Ok(());
        }
        if army.destination.is_none() {
            return Ok(());
        }
        if army.destination == army.location {
            armies.set_destination(self.army, ProvinceId::NONE);
            return Ok(());
        }
        start_leg(armies, self.army, hop);
        Ok(())
    }
}

/// Daily: every army with somewhere to go takes its step.
pub fn march(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let armies = ctx.table::<ArmyTable>()?;
    for id in armies.ids() {
        let marching = armies.get_next_stop(id).is_some_and(|stop| !stop.is_none());
        let ordered = armies
            .get_destination(id)
            .is_some_and(|stop| !stop.is_none());
        if marching || ordered {
            out.emit(id.to_raw(), Step { army: id });
        }
    }
    Ok(())
}

// --- combat ---------------------------------------------------------------------

/// One day of fighting in a province.
struct Battle {
    province: u32,
}

impl Effect for Battle {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let casualties = {
            let armies = ctx.table::<ArmyTable>()?;
            let countries = ctx.table::<CountryTable>()?;
            let here: Vec<(ArmyId, CountryId, Fx)> = standing_armies(armies)
                .remove(&self.province)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(id, owner)| Some((id, owner, armies.get_strength(id)?)))
                .collect();
            let mut casualties: Vec<(ArmyId, Fx, Fx)> = Vec::new();
            for (id, owner, strength) in &here {
                let enemy = match countries.get_enemy(*owner) {
                    Some(enemy) if !enemy.is_none() => enemy,
                    _ => continue,
                };
                let faced: Fx = here
                    .iter()
                    .filter(|(_, other, _)| *other == enemy)
                    .map(|(_, _, strength)| *strength)
                    .sum();
                if faced > Fx::ZERO {
                    casualties.push((*id, *strength, faced * BATTLE_ATTRITION));
                }
            }
            casualties
        };
        let armies = ctx.table_mut::<ArmyTable>()?;
        for (id, strength, loss) in casualties {
            let left = strength - loss;
            if left > Fx::ZERO {
                armies.set_strength(id, left);
            } else {
                // The army is gone; its slot is recycled.
                let _ = armies.remove(id);
            }
        }
        Ok(())
    }
}

/// Daily: provinces where armies of countries at war stand together are fought over.
pub fn combat(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let armies = ctx.table::<ArmyTable>()?;
    let countries = ctx.table::<CountryTable>()?;
    for (province, present) in standing_armies(armies) {
        let hostile = present.iter().any(|(_, owner)| {
            countries.get_enemy(*owner).is_some_and(|enemy| {
                !enemy.is_none() && present.iter().any(|(_, other)| *other == enemy)
            })
        });
        if hostile {
            out.emit(u64::from(province), Battle { province });
        }
    }
    Ok(())
}

// --- siege ----------------------------------------------------------------------

/// One day of siege of a province by a country.
struct Siege {
    province: u32,
    besieger: CountryId,
}

impl Effect for Siege {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let provinces = ctx.table_mut::<ProvinceTable>()?;
        let id = ProvinceId::new(self.province, 0);
        let Some(province) = provinces.get(id) else {
            return Ok(());
        };
        if province.owner == self.besieger {
            return Ok(());
        }
        let days = if province.besieger == self.besieger {
            province.siege_days.saturating_add(1)
        } else {
            provinces.set_besieger(id, self.besieger);
            1
        };
        if days >= SIEGE_DAYS {
            provinces.set_owner(id, self.besieger);
            provinces.set_besieger(id, CountryId::NONE);
            provinces.set_siege_days(id, 0);
            if !province.owner.is_none() {
                shift_opinion(ctx, province.owner, self.besieger, CAPTURE_OPINION)?;
            }
        } else {
            provinces.set_siege_days(id, days);
        }
        Ok(())
    }
}

/// Daily: a standing army besieges the land province it stands in when the
/// province has no owner, or its owner is the army's enemy and has no army there.
///
/// Progress is kept when the besieger leaves; a different besieger starts over.
pub fn siege(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let armies = ctx.table::<ArmyTable>()?;
    let countries = ctx.table::<CountryTable>()?;
    let provinces = ctx.table::<ProvinceTable>()?;
    for (province, present) in standing_armies(armies) {
        let id = ProvinceId::new(province, 0);
        if provinces.get_kind(id) != Some(KIND_LAND) {
            continue;
        }
        let owner = provinces.get_owner(id).unwrap_or(CountryId::NONE);
        let besieger = present.iter().map(|(_, who)| *who).find(|who| {
            if *who == owner {
                return false;
            }
            owner.is_none()
                || (countries.get_enemy(*who) == Some(owner)
                    && !present.iter().any(|(_, other)| *other == owner))
        });
        if let Some(besieger) = besieger {
            out.emit(u64::from(province), Siege { province, besieger });
        }
    }
    Ok(())
}

// --- economy --------------------------------------------------------------------

/// One month of a country's books.
struct Settle {
    country: CountryId,
    income: Fx,
    upkeep: Fx,
    stability_target: Fx,
}

impl Effect for Settle {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let owned: Vec<ProvinceId> = ctx
            .table::<ProvinceTable>()?
            .by_owner(self.country)
            .to_vec();
        let garrison: Vec<ArmyId> = ctx.table::<ArmyTable>()?.by_owner(self.country).to_vec();

        let countries = ctx.table::<CountryTable>()?;
        let (Some(capital), Some(stability)) = (
            countries.get_capital(self.country),
            countries.get_stability(self.country),
        ) else {
            return Ok(());
        };
        // The taxes come in and the upkeep goes to the people of the capital, or
        // to the country's other people when the capital stands empty.
        let cell = CountryTable::treasury_cell(self.country);
        let mut books = Batch::new();
        if self.income != Fx::ZERO {
            books
                .take_external(GOLD, self.income, TAX)
                .give(cell, self.income, TAX);
        }
        pay_wages(
            &mut books,
            ctx.table::<CohortTable>()?,
            capital,
            &owned,
            cell,
            self.upkeep,
            UPKEEP,
        )
        .map_err(|error| SystemError::Failed(format!("upkeep: {error}")))?;
        ledger::post_batch(ctx, &books)?;
        econ::spend(ctx, self.country, &owned)?;

        let countries = ctx.table_mut::<CountryTable>()?;
        let treasury = countries.get_treasury(self.country).unwrap_or_default();
        let stability = (stability + (self.stability_target - stability) * STABILITY_SMOOTHING)
            .max(Fx::ZERO)
            .min(MAX_STABILITY);
        countries.set_stability(self.country, stability);

        // An orderly country develops; development stops at a ceiling.
        let growth = GROWTH_PER_MONTH * (stability / MAX_STABILITY);
        let provinces = ctx.table_mut::<ProvinceTable>()?;
        for province in owned {
            if let Some(development) = provinces.get_development(province) {
                provinces.set_development(province, (development + growth).min(MAX_DEVELOPMENT));
            }
        }

        // Paid armies recover; unpaid ones melt away.
        let armies = ctx.table_mut::<ArmyTable>()?;
        for army in garrison {
            if let Some(strength) = armies.get_strength(army) {
                let strength = if treasury >= Fx::ZERO {
                    (strength + ARMY_RECOVERY).min(ARMY_MAX_STRENGTH)
                } else {
                    (strength - ARMY_DEBT_LOSS).max(Fx::ONE)
                };
                armies.set_strength(army, strength);
            }
        }
        Ok(())
    }
}

/// Monthly, spread over the month by country: works out each country's upkeep,
/// where its stability is heading and, without the market, its income.
///
/// The tax efficiency is the sandbox's modifier key: the content's modifiers add
/// to it, and [`tax_efficiency`] itemises it for the interface.
pub fn economy(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let runtime = runtime_of(ctx)?;
    let countries = ctx.table::<CountryTable>()?;
    let provinces = ctx.table::<ProvinceTable>()?;
    let armies = ctx.table::<ArmyTable>()?;
    for id in countries.ids() {
        if !ctx.owns(u64::from(id.index())) {
            continue;
        }
        let Some(country) = countries.get(id) else {
            continue;
        };
        // With the market the taxes are levied on what people earn, by the
        // `market` system.
        let income = if MARKET {
            Fx::ZERO
        } else {
            let efficiency = efficiency_of(ctx, runtime, id)?;
            let tax_base: Fx = provinces
                .by_owner(id)
                .iter()
                .filter_map(|province| provinces.get_development(*province))
                .sum();
            tax_base * country.tax_rate * (Fx::ONE + efficiency).max(Fx::ZERO) * MONTHLY_TAX_FACTOR
        };
        let strength: Fx = armies
            .by_owner(id)
            .iter()
            .filter_map(|army| armies.get_strength(*army))
            .sum();
        let upkeep = strength * UPKEEP_PER_STRENGTH;

        let mut target =
            BASE_STABILITY - (country.tax_rate - TAX_RATE_NEUTRAL) * STABILITY_PER_TAX_POINT;
        if country.at_war {
            target -= WAR_STABILITY_COST;
        }
        if country.treasury < Fx::ZERO {
            target -= TREASURY_DEBT_STABILITY_COST;
        }
        out.emit(
            id.to_raw(),
            Settle {
                country: id,
                income,
                upkeep,
                stability_target: target.max(Fx::ZERO).min(MAX_STABILITY),
            },
        );
    }
    Ok(())
}

/// The tax efficiency of `country` with the caps of the key, as the taxes need
/// it: the number alone. It fails only on a bug in the content module (a key the
/// schema does not declare for countries).
pub(super) fn efficiency_of(
    ctx: &DecideCtx<'_>,
    runtime: &Runtime,
    country: CountryId,
) -> Result<Fx, SystemError> {
    let data = WorldData(ctx);
    let mut scopes = vec![None; runtime.actor_scope + 1];
    scopes[runtime.actor_scope] = Some(country.index());
    let rules_ctx = Ctx::new(&data, &scopes);
    runtime
        .modifiers
        .total_in(
            &runtime.schema,
            efficiency_target(country),
            TAX_EFFICIENCY,
            Fx::ZERO,
            runtime.actor_scope,
            &rules_ctx,
        )
        .map_err(efficiency_error)
}

fn efficiency_target(country: CountryId) -> ModifierTarget {
    ModifierTarget {
        table: "country",
        row: country.index(),
    }
}

fn efficiency_error(error: parva_rules::ModifierError) -> SystemError {
    SystemError::Failed(format!("tax efficiency: {error}"))
}

/// The tax efficiency of one country itemised: the base and what every modifier
/// adds, with the ones whose condition is false listed as inactive. This is what
/// the interface shows when a player asks why a country earns what it earns.
///
/// `None` when the snapshot's world has no registered content or no such country.
pub fn tax_efficiency(
    snapshot: &parva_sim::Snapshot,
    country: CountryId,
) -> Option<parva_rules::Breakdown> {
    let runtime = runtime_of(snapshot).ok()?;
    if !snapshot.table::<CountryTable>()?.contains(country) {
        return None;
    }
    let data = WorldData(snapshot);
    let mut scopes = vec![None; runtime.actor_scope + 1];
    scopes[runtime.actor_scope] = Some(country.index());
    let rules_ctx = Ctx::new(&data, &scopes);
    runtime
        .modifiers
        .breakdown_in(
            &runtime.schema,
            efficiency_target(country),
            TAX_EFFICIENCY,
            Fx::ZERO,
            runtime.actor_scope,
            &rules_ctx,
        )
        .ok()
}

// --- invariants -----------------------------------------------------------------

fn tax_rates_in_range(world: &World) -> Result<(), String> {
    let countries = world.table::<CountryTable>().ok_or("no country table")?;
    for id in countries.ids() {
        let rate = countries.get_tax_rate(id).unwrap_or_default();
        if rate < Fx::ZERO || rate > MAX_TAX_RATE {
            return Err(format!("country {} has tax rate {rate}", id.index()));
        }
    }
    Ok(())
}

fn wars_are_symmetric(world: &World) -> Result<(), String> {
    let countries = world.table::<CountryTable>().ok_or("no country table")?;
    for id in countries.ids() {
        let enemy = countries.get_enemy(id).unwrap_or(CountryId::NONE);
        let at_war = countries.get_at_war(id).unwrap_or(false);
        if at_war != !enemy.is_none() {
            return Err(format!(
                "country {} is at war: {at_war} but its enemy is {}",
                id.index(),
                enemy.index()
            ));
        }
        if at_war && countries.get_enemy(enemy) != Some(id) {
            return Err(format!(
                "country {} fights {}, which does not fight back",
                id.index(),
                enemy.index()
            ));
        }
    }
    Ok(())
}

fn armies_are_placed(world: &World) -> Result<(), String> {
    let armies = world.table::<ArmyTable>().ok_or("no army table")?;
    let provinces = world.table::<ProvinceTable>().ok_or("no province table")?;
    for id in armies.ids() {
        let Some(army) = armies.get(id) else { continue };
        if !provinces.contains(army.location) {
            return Err(format!("army {} is in no province", id.index()));
        }
        if army.strength <= Fx::ZERO {
            return Err(format!(
                "army {} has no men left but still exists",
                id.index()
            ));
        }
    }
    Ok(())
}

/// The sandbox's invariants.
pub fn invariants() -> [Invariant; 3] {
    [
        Invariant::new("tax_rates_in_range", tax_rates_in_range),
        Invariant::new("wars_are_symmetric", wars_are_symmetric),
        Invariant::new("armies_are_placed", armies_are_placed),
    ]
}
