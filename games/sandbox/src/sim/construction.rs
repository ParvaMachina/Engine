//! Construction: a province is developed, and a workplace grows, by a piece of
//! work that takes months (the engine's [process
//! framework](parva_sim::process)).
//!
//! The [`Build`](super::commands::Build) command pays for it and starts a process
//! of [`PROCESS_BUILD`] owned by the province. Its progress grows at the speed of
//! the owner ([`CONSTRUCTION_SPEED`]), which
//! `construction` (monthly, staggered by process) keeps up to date: a country at
//! war or in disorder builds slower, and the completion is planned again. When it
//! completes, the province is developed and may not be developed again before the
//! cooldown runs out.
//!
//! The [`Invest`](super::commands::Invest) command does the same for a
//! workplace: a process of [`PROCESS_INVEST`] owned by the workplace, at the same
//! pace, that gives it room for more workers ([`grown_capacity`]). The people of
//! a province take its posts in proportion to their room, so this is what moves
//! work from one good to another. It is paid when it starts; if the development
//! of the province fell while it was under way, it adds as far as the ceiling
//! then allows ([`finished_capacity`]).

use parva_det::Fx;
use parva_rules::{Ctx, ModifierTarget};
use parva_sim::{
    Access, ApplyCtx, Completed, DecideCtx, Effect, EffectSink, EventHandler, EventKind, ProcessId,
    ProcessTable, RowId, SystemError, TableTag, TaggedRow,
};

use super::commands::id_from_raw;
use super::content::{CONSTRUCTION_SPEED, Runtime, runtime_of};
use super::econ::tables::{WorkplaceId, WorkplaceTable};
use super::resources::Resources;
use super::tables::{CountryId, CountryTable, ProvinceId, ProvinceTable};
use super::view::{View, WorldData};
use super::{
    BUILD_COOLDOWN_DAYS, BUILD_DEVELOPMENT_GAIN, BUILD_WORK_PER_DAY, COOLDOWN_BUILD,
    COOLDOWN_INVEST, INVEST_COOLDOWN_DAYS, INVEST_POSTS_PER_DEVELOPMENT, MAX_DEVELOPMENT,
    MAX_POSTS_PER_DEVELOPMENT, PROCESS_BUILD, PROCESS_INVEST,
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

/// The investment in `workplace` under way, if any.
pub fn investment_under_way(processes: &ProcessTable, workplace: WorkplaceId) -> Option<ProcessId> {
    processes
        .of_owner(TaggedRow::of(workplace))
        .into_iter()
        .find(|id| processes.get_kind(*id) == Some(PROCESS_INVEST))
}

/// The room for workers one investment leaves a workplace of `capacity` with, in
/// a province developed to `development`; `None` when it takes no more.
pub fn grown_capacity(capacity: Fx, development: Fx) -> Option<Fx> {
    let grown = capacity + development * INVEST_POSTS_PER_DEVELOPMENT;
    (grown > capacity && grown <= development * MAX_POSTS_PER_DEVELOPMENT).then_some(grown)
}

/// The room a finished investment leaves a workplace of `capacity` with: what
/// [`grown_capacity`] would add, as far as `development` still allows, and never
/// less than it had.
pub fn finished_capacity(capacity: Fx, development: Fx) -> Fx {
    (capacity + development * INVEST_POSTS_PER_DEVELOPMENT)
        .min(development * MAX_POSTS_PER_DEVELOPMENT)
        .max(capacity)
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
        .total_in(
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
        .map_err(|error| SystemError::Failed(format!("construction speed: {error}")))?;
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

/// The province a process of the sandbox works on: the province that owns it, or
/// the one its workplace stands in.
fn site_of(
    processes: &ProcessTable,
    workplaces: &WorkplaceTable,
    id: ProcessId,
) -> Option<ProvinceId> {
    let table = TableTag(processes.get_owner_table(id)?);
    let owner = processes.get_owner(id)?;
    match processes.get_kind(id)? {
        PROCESS_BUILD if table == TableTag::of_table::<ProvinceTable>() => Some(id_from_raw(owner)),
        PROCESS_INVEST if table == TableTag::of_table::<WorkplaceTable>() => {
            workplaces.get_province(id_from_raw(owner))
        }
        _ => None,
    }
}

/// Monthly, spread over the month by process: every construction and investment
/// proceeds at the pace of the country that owns the province now.
pub fn progress(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let runtime = runtime_of(ctx)?;
    let processes = ctx.table::<ProcessTable>()?;
    let provinces = ctx.table::<ProvinceTable>()?;
    let workplaces = ctx.table::<WorkplaceTable>()?;
    for id in processes.ids() {
        if !ctx.owns(id.to_raw()) {
            continue;
        }
        let Some(owner) = site_of(processes, workplaces, id)
            .and_then(|province| provinces.get_owner(province))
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

/// A piece of work is finished: the province is developed, or the workplace has
/// more room, and it rests.
fn complete(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let done = Completed::decode(payload)
        .map_err(|error| SystemError::Failed(format!("process completed event: {error}")))?;
    let table = done.owner.table;
    match done.kind {
        PROCESS_BUILD if table == TableTag::of_table::<ProvinceTable>() => develop(ctx, done.owner),
        PROCESS_INVEST if table == TableTag::of_table::<WorkplaceTable>() => grow(ctx, done.owner),
        _ => Ok(()),
    }
}

fn develop(ctx: &mut ApplyCtx<'_>, owner: TaggedRow) -> Result<(), SystemError> {
    let province: ProvinceId = id_from_raw(owner.raw);
    let provinces = ctx.table_mut::<ProvinceTable>()?;
    let Some(development) = provinces.get_development(province) else {
        return Ok(());
    };
    provinces.set_development(
        province,
        (development + BUILD_DEVELOPMENT_GAIN).min(MAX_DEVELOPMENT),
    );
    ctx.start_cooldown(owner, COOLDOWN_BUILD, BUILD_COOLDOWN_DAYS)
}

fn grow(ctx: &mut ApplyCtx<'_>, owner: TaggedRow) -> Result<(), SystemError> {
    let workplace: WorkplaceId = id_from_raw(owner.raw);
    let workplaces = ctx.table::<WorkplaceTable>()?;
    let (Some(province), Some(capacity)) = (
        workplaces.get_province(workplace),
        workplaces.get_capacity(workplace),
    ) else {
        return Ok(());
    };
    let development = ctx.table::<ProvinceTable>()?.get_development(province);
    let Some(development) = development else {
        return Ok(());
    };
    ctx.table_mut::<WorkplaceTable>()?
        .set_capacity(workplace, finished_capacity(capacity, development));
    ctx.start_cooldown(owner, COOLDOWN_INVEST, INVEST_COOLDOWN_DAYS)
}

/// The subscriber that applies a finished construction.
pub fn completion_handler() -> EventHandler {
    EventHandler::new(
        EventKind::PROCESS_COMPLETED,
        "sandbox.complete_build",
        Access::new()
            .write::<ProvinceTable>()
            .write::<WorkplaceTable>()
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
        .read::<WorkplaceTable>()
        .schedules(&[EventKind::PROCESS_DONE])
}
