//! The loads of the stress world as systems and one event handler. They model nothing: each
//! one exists to make the engine do one kind of work.
//!
//! Writes go through one effect per row, the way the reference game writes, so that the cost
//! of effects shows in a measurement. The one exception is `monthly`, which writes every cell
//! of a table on one day: it writes chunk by chunk, as a game must with a load of that size.

use parva_det::Fx;
use parva_sim::{
    ApplyCtx, ByteReader, CanonWriter, DecideCtx, Effect, EffectSink, EventKind, RowId, SystemError,
};

use crate::commands::{SetFocus, issuer_of};
use crate::content::Tuning;
use crate::map::Atlas;
use crate::tables::{
    ActorId, ActorTable, ArmyId, ArmyTable, CohortId, CohortTable, ProvinceId, ProvinceTable,
};

/// The values the loads write stay below this.
pub const VALUE_LIMIT: Fx = Fx::from_int(1_000);

/// The queued event of the `events` load.
pub const EVENT_PULSE: EventKind = EventKind(1);

const PURPOSE_SCATTER: u32 = 1;
const PURPOSE_MARCH: u32 = 2;
const PURPOSE_PULSE: u32 = 3;
const PURPOSE_ORDER: u32 = 4;
const PURPOSE_ROUTE: u32 = 5;

/// A draw below `bound` as an index; `None` when there is nothing to draw from.
fn pick<T: Copy>(rng: &mut parva_det::rng::RngStream, items: &[T]) -> Option<T> {
    let bound = u64::try_from(items.len()).ok()?;
    let at = usize::try_from(rng.next_below(bound)).ok()?;
    items.get(at).copied()
}

/// A value the loads write, `step` further on and back to the start past [`VALUE_LIMIT`].
/// Both are non-negative.
pub(crate) fn advanced(value: Fx, step: Fx) -> Fx {
    Fx::from_raw((value.raw() + step.raw()) % VALUE_LIMIT.raw())
}

// --- scatter --------------------------------------------------------------------

struct Develop {
    province: ProvinceId,
}

impl Effect for Develop {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let provinces = ctx.table_mut::<ProvinceTable>()?;
        if let Some(development) = provinces.get_development(self.province) {
            provinces.set_development(self.province, advanced(development, Fx::from_int(1)));
        }
        Ok(())
    }
}

/// Daily: writes a few provinces chosen all over the table.
pub fn scatter(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let count = u64::try_from(ctx.table::<ProvinceTable>()?.len()).unwrap_or(u64::MAX);
    let permille = ctx.resource::<Tuning>()?.values.scatter_permille;
    let writes = count.saturating_mul(u64::from(permille)).div_ceil(1000);
    let mut rng = ctx.rng(0, PURPOSE_SCATTER);
    for _ in 0..writes {
        let row = u32::try_from(rng.next_below(count)).unwrap_or(0);
        let province = ProvinceId::new(row, 0);
        out.emit(u64::from(row), Develop { province });
    }
    Ok(())
}

// --- monthly --------------------------------------------------------------------

/// What a month adds to a column of a cohort: from `0.0001` to `10`, different from row to
/// row and from column to column, so that the table stays as varied as it started. It costs
/// no random draw.
fn monthly_step(row: usize, column: u64) -> Fx {
    let mixed = (row as u64 + 1)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(column)
        .wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    Fx::from_raw(1 + i64::try_from((mixed >> 32) % 100_000).unwrap_or(0))
}

/// The row of a cohort in the columns of its table.
fn row_of(cohort: CohortId) -> usize {
    usize::try_from(cohort.index()).unwrap_or(usize::MAX)
}

/// A month of the cohorts of one chunk of rows, in slot order.
struct Age {
    cohorts: Vec<CohortId>,
}

impl Effect for Age {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let cohorts = ctx.table_mut::<CohortTable>()?;
        // A cohort removed since Decide is not written: its cells must stay at their defaults.
        let rows: Vec<usize> = self
            .cohorts
            .iter()
            .filter(|cohort| cohorts.contains(**cohort))
            .map(|cohort| row_of(*cohort))
            .collect();
        let mut column = 0;
        macro_rules! advance {
            ($($column_mut:ident),*) => {
                $(
                    column += 1;
                    cohorts.$column_mut().update_rows(&rows, |row, value| {
                        *value = advanced(*value, monthly_step(row, column));
                    });
                )*
            };
        }
        advance!(
            size_column_mut,
            births_column_mut,
            deaths_column_mut,
            wealth_column_mut,
            income_column_mut,
            spending_column_mut,
            savings_column_mut,
            literacy_column_mut,
            militancy_column_mut,
            consciousness_column_mut,
            employment_column_mut,
            life_needs_column_mut,
            everyday_needs_column_mut,
            luxury_needs_column_mut,
            loyalty_column_mut,
            health_column_mut,
            migration_column_mut,
            conversion_column_mut,
            assimilation_column_mut,
            promotion_column_mut,
            demotion_column_mut,
            growth_column_mut,
            taxes_column_mut
        );
        Ok(())
    }
}

/// Monthly: writes every column of every cohort, all on one day, with one effect for the
/// cohorts of a chunk. A cohort's month depends on nothing but its own cells.
pub fn monthly(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let table = ctx.table::<CohortTable>()?;
    let chunk_rows = table.size_column().chunk_rows();
    let mut ids = table.ids().peekable();
    while let Some(first) = ids.next() {
        let chunk = row_of(first) / chunk_rows;
        let mut cohorts = vec![first];
        while let Some(next) = ids.next_if(|next| row_of(*next) / chunk_rows == chunk) {
            cohorts.push(next);
        }
        out.emit(row_of(first) as u64, Age { cohorts });
    }
    Ok(())
}

// --- march ----------------------------------------------------------------------

struct Step {
    army: ArmyId,
    to: ProvinceId,
}

impl Effect for Step {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        ctx.table_mut::<ArmyTable>()?
            .set_location(self.army, self.to);
        Ok(())
    }
}

/// Every army whose turn it is walks to a neighbouring province.
pub fn march(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let armies = ctx.table::<ArmyTable>()?;
    let map = ctx.resource::<Atlas>()?.map();
    for army in armies.ids_in(ctx.slice()) {
        let Some(location) = armies.get_location(army) else {
            continue;
        };
        let mut rng = ctx.rng(army.to_raw(), PURPOSE_MARCH);
        if let Some(row) = pick(&mut rng, map.neighbours(location.index())) {
            let to = ProvinceId::new(row, 0);
            out.emit(army.to_raw(), Step { army, to });
        }
    }
    Ok(())
}

// --- events ---------------------------------------------------------------------

/// The payload of a pulse: the province row it happens in.
pub fn encode_pulse(row: u32) -> Vec<u8> {
    let mut out = CanonWriter::new_vec();
    out.write_u32(row);
    out.into_inner()
}

/// A pulse fires: it is counted in its province and scheduled again, so the queue keeps its
/// length.
pub fn pulse(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let row = ByteReader::new(payload)
        .read_u32()
        .map_err(|error| SystemError::Failed(format!("pulse payload: {error}")))?;
    let horizon = ctx.resource::<Tuning>()?.values.pulse_horizon_days;
    let provinces = ctx.table_mut::<ProvinceTable>()?;
    let province = ProvinceId::new(row, 0);
    if let Some(pulses) = provinces.get_pulses(province) {
        provinces.set_pulses(province, pulses.wrapping_add(1));
    }
    let delay = 1 + ctx
        .rng(u64::from(row), PURPOSE_PULSE)
        .next_below(u64::from(horizon));
    ctx.schedule_event(
        ctx.tick().saturating_add(delay),
        u64::from(row),
        EVENT_PULSE,
        payload.to_vec(),
    )?;
    Ok(())
}

// --- commands -------------------------------------------------------------------

/// Monthly, spread over the month: every actor sends itself a command.
pub fn orders(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let land = ctx.resource::<Atlas>()?.map().land();
    for actor in ctx.table::<ActorTable>()?.ids_in(ctx.slice()) {
        let mut rng = ctx.rng(actor.to_raw(), PURPOSE_ORDER);
        if let Some(row) = pick(&mut rng, land) {
            let province = ProvinceId::new(row, 0);
            out.command(issuer_of(actor), SetFocus { actor, province });
        }
    }
    Ok(())
}

// --- paths ----------------------------------------------------------------------

struct Routed {
    actor: ActorId,
    cost: Option<u64>,
}

impl Effect for Routed {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let actors = ctx.table_mut::<ActorTable>()?;
        match self.cost {
            Some(cost) => {
                actors.set_route_cost(self.actor, cost);
            }
            None => {
                if let Some(missing) = actors.get_routes_missing(self.actor) {
                    actors.set_routes_missing(self.actor, missing.wrapping_add(1));
                }
            }
        }
        Ok(())
    }
}

/// Daily: searches routes from the capitals of actors to land anywhere on the map. Water and
/// impassable land cut the map apart, so some have no route.
pub fn routes(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let actors = ctx.table::<ActorTable>()?;
    let atlas = ctx.resource::<Atlas>()?;
    let count = u64::try_from(actors.len()).unwrap_or(u64::MAX);
    let queries = ctx.resource::<Tuning>()?.values.route_queries_per_day;
    for query in 0..queries {
        let mut rng = ctx.rng(u64::from(query), PURPOSE_ROUTE);
        let actor = ActorId::new(u32::try_from(rng.next_below(count)).unwrap_or(0), 0);
        let (Some(capital), Some(target)) = (
            actors.get_capital(actor),
            pick(&mut rng, atlas.map().land()),
        ) else {
            continue;
        };
        let cost = atlas.route_cost(capital.index(), target);
        out.emit(actor.to_raw(), Routed { actor, cost });
    }
    Ok(())
}
