//! Construction: a province is developed by a piece of work that takes months
//! (the engine's [process framework](parva_sim::process)).
//!
//! The [`Build`](super::commands::Build) command pays for it and starts a process
//! of [`PROCESS_BUILD`] owned by the province. Its progress grows at the speed of
//! the owner ([`CONSTRUCTION_SPEED`](super::content::CONSTRUCTION_SPEED)), which
//! `construction` (monthly, staggered by process) keeps up to date: a country at
//! war or in disorder builds slower, and the completion is planned again. When it
//! completes, the province is developed and may not be developed again before the
//! cooldown runs out.

use parva_det::Fx;
use parva_rules::{Ctx, ModifierTarget};
use parva_sim::{
    Access, ApplyCtx, Completed, DecideCtx, Effect, EffectSink, EventHandler, EventKind, ProcessId,
    ProcessTable, RowId, SystemError, TableTag, TaggedRow,
};

use super::commands::id_from_raw;
use super::content::{CONSTRUCTION_SPEED, Runtime, runtime_of};
use super::resources::Resources;
use super::tables::{CountryId, CountryTable, ProvinceId, ProvinceTable};
use super::view::{View, WorldData};
use super::{
    BUILD_COOLDOWN_DAYS, BUILD_DEVELOPMENT_GAIN, BUILD_WORK_PER_DAY, COOLDOWN_BUILD,
    MAX_DEVELOPMENT, PROCESS_BUILD,
};

/// How a province names itself to the process and cooldown tables.
pub fn province_ref(province: ProvinceId) -> TaggedRow {
    TaggedRow::of(province)
}

/// The construction of `province` under way, if any.
pub fn under_way(processes: &ProcessTable, province: ProvinceId) -> Option<ProcessId> {
    processes
        .of_owner(province_ref(province))
        .into_iter()
        .find(|id| processes.get_kind(*id) == Some(PROCESS_BUILD))
}

/// How much work a day of construction of `country` does: the base pace times
/// the country's construction speed.
pub fn work_per_day<V: View + Resources + ?Sized>(
    view: &V,
    runtime: &Runtime,
    country: CountryId,
) -> Result<Fx, SystemError> {
    let data = WorldData(view);
    let mut scopes = vec![None; runtime.actor_scope + 1];
    scopes[runtime.actor_scope] = Some(country.index());
    let speed = runtime
        .modifiers
        .breakdown_in(
            &runtime.schema,
            ModifierTarget {
                table: "country",
                row: country.index(),
            },
            CONSTRUCTION_SPEED,
            Fx::ONE,
            runtime.actor_scope,
            &Ctx::new(&data, &scopes),
        )
        .map_err(|error| SystemError::Failed(format!("construction speed: {error}")))?
        .total;
    Ok(BUILD_WORK_PER_DAY * speed)
}

/// A new pace for one construction.
struct Repace {
    process: ProcessId,
    rate: Fx,
}

impl Effect for Repace {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        ctx.set_rate(self.process, self.rate)?;
        Ok(())
    }
}

/// Monthly, spread over the month by process: every construction proceeds at the
/// pace of the country that owns the province now.
pub fn progress(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let runtime = runtime_of(ctx)?;
    let processes = ctx.table::<ProcessTable>()?;
    let provinces = ctx.table::<ProvinceTable>()?;
    let province_tag = TableTag::of_table::<ProvinceTable>();
    for id in processes.ids() {
        if !ctx.owns(id.to_raw()) || processes.get_kind(id) != Some(PROCESS_BUILD) {
            continue;
        }
        let Some(owner) = processes
            .get_owner_table(id)
            .filter(|table| *table == province_tag.0)
            .and_then(|_| processes.get_owner(id))
            .and_then(|raw| provinces.get_owner(id_from_raw::<ProvinceId>(raw)))
            .filter(|country| !country.is_none())
        else {
            continue;
        };
        let rate = work_per_day(ctx, runtime, owner)?;
        if processes.get_rate(id) != Some(rate) {
            out.emit(id.to_raw(), Repace { process: id, rate });
        }
    }
    Ok(())
}

/// A construction is finished: the province is developed and rests.
fn complete(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let done = Completed::decode(payload)
        .map_err(|error| SystemError::Failed(format!("process completed event: {error}")))?;
    if done.kind != PROCESS_BUILD || done.owner.table != TableTag::of_table::<ProvinceTable>() {
        return Ok(());
    }
    let province: ProvinceId = id_from_raw(done.owner.raw);
    let provinces = ctx.table_mut::<ProvinceTable>()?;
    let Some(development) = provinces.get_development(province) else {
        return Ok(());
    };
    provinces.set_development(
        province,
        (development + BUILD_DEVELOPMENT_GAIN).min(MAX_DEVELOPMENT),
    );
    ctx.start_cooldown(done.owner, COOLDOWN_BUILD, BUILD_COOLDOWN_DAYS)
}

/// The subscriber that applies a finished construction.
pub fn completion_handler() -> EventHandler {
    EventHandler::new(
        EventKind::PROCESS_COMPLETED,
        "sandbox.complete_build",
        Access::new()
            .write::<ProvinceTable>()
            .write::<parva_sim::CooldownTable>(),
        complete,
    )
}

/// The access of the construction system.
pub fn progress_access() -> Access {
    parva_sim::process_access()
        .resource::<Runtime>()
        .read::<CountryTable>()
        .read::<ProvinceTable>()
        .schedules(&[EventKind::PROCESS_DONE])
}
