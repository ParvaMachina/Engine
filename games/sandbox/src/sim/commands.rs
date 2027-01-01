//! The commands of the sandbox (ADR-011): the only way to change the world from
//! outside the tick, for the player and for the AI alike.
//!
//! - [`SetTaxRate`]: a country sets its tax rate;
//! - [`MoveArmy`]: an army is ordered to a province; the route is found with the
//!   map's shortest path and walked a leg at a time by the `march` system;
//! - [`DeclareWar`]: a country declares war on another, and the war ends by a
//!   scheduled event;
//! - [`Build`]: a country pays the people of one of its provinces to develop it,
//!   which takes months (see [`super::construction`]);
//! - [`Invest`]: the same for one of the workplaces of a province, to give it
//!   room for more workers;
//! - [`SetController`]: a country is handed to a player, or back to the AI.
//!
//! An applied command tells the AI so ([`parva_ai::confirm`]): an order the AI
//! gave that nothing confirms was refused, and waits longer the next time.
//!
//! Every command validates twice, as the engine requires: on submission against a
//! snapshot, and again when its tick boundary comes. Both go through one `check`
//! function. The AI sends these very commands (a decide system asks for them with
//! `EffectSink::command` and they run at the next tick boundary, in the engine's
//! internal lane), so it is held to exactly the rules the player is, and a
//! command the rules refuse is a refusal in the log, not a lost order.
//!
//! Every condition a command is refused on is in `check`, so `apply` never
//! refuses what `validate` accepted and each command says so
//! (`Command::APPLY_NEVER_REFUSES`): the engine then keeps no copy of the world
//! while it applies. Each also declares which bytes of its payload are rows
//! (`Command::PAYLOAD`), and [`remap_issuer`] says which country an issuer speaks
//! for, so a save with orders waiting in its queue loads into changed content.

use parva_det::Fx;
use parva_sim::ledger::{self, Batch};
use parva_sim::{
    ApplyCtx, ByteReader, CanonWriter, Command, CooldownTable, DecodeError, Denial, DenialValue,
    FieldKind, Issuer, PayloadLayout, PayloadSchema, PendingChoiceId, PendingChoiceTable,
    ProcessSpec, ProcessTable, RefMapper, ResourceError, RowId, RowTable, Snapshot,
    TableAccessError, TaggedRow,
};

use super::ai::{BUILD, DECLARE_WAR, INVEST, LOWER_TAX, MARCH, RAISE_TAX, RETURN_HOME};
use super::construction::{
    grown_capacity, investment_under_way, province_ref, under_way, work_per_day,
};
use super::content::Runtime;
use super::diplomacy::shift_opinion;
use super::econ::tables::{CohortTable, WorkplaceId, WorkplaceTable};
use super::econ::{CONSTRUCTION, pay_wages};
use super::events::{EVENT_PEACE, encode_peace};
use super::map::{Hop, MapRoutes};
use super::resources::Resources;
use super::tables::{
    ArmyId, ArmyTable, CountryId, CountryTable, OpinionTable, ProvinceId, ProvinceTable,
};
use super::view::View;
use super::{
    BUILD_COST, BUILD_DEVELOPMENT_GAIN, BUILD_WORK, COOLDOWN_BUILD, COOLDOWN_INVEST,
    DECLARATION_OPINION_AGGRESSOR, DECLARATION_OPINION_TARGET, INVEST_COST, KIND_LAND,
    MAX_DEVELOPMENT, MAX_STABILITY, MAX_TAX_RATE, PROCESS_BUILD, PROCESS_INVEST,
    WAR_DECLARATION_STABILITY_COST, WAR_MIN_DAYS, WAR_SPREAD_DAYS,
};

/// Random-stream purpose of the length of a war.
const PURPOSE_WAR_LENGTH: u32 = 1;

/// The issuer that speaks for `country`: its slot plus one (issuer `0` is nobody).
pub fn issuer_of(country: CountryId) -> Issuer {
    Issuer(country.index().saturating_add(1))
}

/// Set in the issuer the AI speaks with for a country it plays.
const AI_ISSUER_BIT: u32 = 1 << 31;

/// The issuer the controller of `country` speaks with: a player's is
/// [`issuer_of`], the AI's carries a bit of its own. So an order or a choice can
/// be told from whose it was.
pub fn controller_issuer(country: CountryId, ai: bool) -> Issuer {
    let issuer = issuer_of(country);
    if ai {
        Issuer(issuer.0 | AI_ISSUER_BIT)
    } else {
        issuer
    }
}

/// Whether `issuer` is one the AI speaks with.
pub fn is_ai_issuer(issuer: Issuer) -> bool {
    issuer.0 & AI_ISSUER_BIT != 0
}

/// Which country `issuer` speaks for, and who speaks for it once the rows of
/// the save have moved (`parva_sim::IssuerMapFn`): the same controller of the
/// country at its new row. An issuer that speaks for nobody stays as it is.
///
/// # Errors
///
/// The mapper refuses the country's row.
pub fn remap_issuer(issuer: Issuer, mapper: &mut dyn RefMapper) -> Result<Issuer, String> {
    let Some(row) = (issuer.0 & !AI_ISSUER_BIT).checked_sub(1) else {
        return Ok(issuer);
    };
    let row = mapper.row("country", row)?;
    let moved = controller_issuer(CountryId::new(row, 0), is_ai_issuer(issuer));
    Ok(moved)
}

/// A row of the payload that is a country.
const COUNTRY_ROW: FieldKind = FieldKind::RowRaw(RowTable::Fixed("country"));
/// A row of the payload that is a province.
const PROVINCE_ROW: FieldKind = FieldKind::RowRaw(RowTable::Fixed("province"));
/// A row of the payload that is an army.
const ARMY_ROW: FieldKind = FieldKind::RowRaw(RowTable::Fixed("army"));
/// A row of the payload that is a workplace.
const WORKPLACE_ROW: FieldKind = FieldKind::RowRaw(RowTable::Fixed("workplace"));

/// Whether `issuer` may give orders for `country`: the country's own issuer
/// always, the AI's only while the AI plays it, so an order the AI gave before a
/// player took the country is refused.
fn may_order(countries: &CountryTable, issuer: Issuer, country: CountryId) -> bool {
    issuer == issuer_of(country)
        || (issuer == controller_issuer(country, true) && countries.get_ai(country) == Some(true))
}

/// A row id from its packed form (`generation << 32 | index`).
pub fn id_from_raw<I: RowId>(raw: u64) -> I {
    let index = u32::try_from(raw & 0xffff_ffff).unwrap_or(u32::MAX);
    let generation = u32::try_from(raw >> 32).unwrap_or(0);
    I::new(index, generation)
}

fn denied(key: &str) -> Denial {
    Denial::new(key)
}

/// Localisation key of a denial that is no rule's refusal but a table the world
/// does not have: a bug in the wiring, not an outcome of play. It is a refusal in
/// the log like any other and does not stop the simulation.
const TABLE_UNAVAILABLE: &str = "sandbox.table_unavailable";

/// As [`TABLE_UNAVAILABLE`], for a resource.
const RESOURCE_UNAVAILABLE: &str = "sandbox.resource_unavailable";

fn table_denial(error: TableAccessError) -> Denial {
    Denial::new(TABLE_UNAVAILABLE).with_param("error", DenialValue::Text(error.to_string()))
}

fn resource_denial(error: ResourceError) -> Denial {
    Denial::new(RESOURCE_UNAVAILABLE).with_param("error", DenialValue::Text(error.to_string()))
}

/// Tells the AI that an order it may be waiting on went through: `actions` are
/// the actions of the AI that send this command.
fn confirm_order(
    ctx: &mut ApplyCtx<'_>,
    country: CountryId,
    actions: &[u32],
    target: Option<TaggedRow>,
) -> Result<(), Denial> {
    for action in actions {
        parva_ai::confirm(ctx, TaggedRow::of(country), *action, target).map_err(|error| {
            denied(TABLE_UNAVAILABLE).with_param("error", DenialValue::Text(error.to_string()))
        })?;
    }
    Ok(())
}

/// A command of the sandbox: its check and its effect on the world, apart from
/// the engine's plumbing.
pub trait Act: Command {
    /// Whether `issuer` may do this now.
    ///
    /// # Errors
    ///
    /// The reason it may not.
    fn check<V: View + Resources + ?Sized>(&self, view: &V, issuer: Issuer) -> Result<(), Denial>;

    /// Checks, then does it. Every refusal of a rule is in [`check`](Act::check),
    /// and it happens before the first write, so a refused command leaves the
    /// world as it was. What could still fail afterwards is a bug in the wiring
    /// (a missing table or event handler); on the engine's path it halts the
    /// simulation, because the command declares it never refuses in `apply`.
    ///
    /// # Errors
    ///
    /// The reason it was refused.
    fn execute(&self, ctx: &mut ApplyCtx<'_>, issuer: Issuer) -> Result<(), Denial>;
}

// --- SetTaxRate -----------------------------------------------------------------

/// A country sets its tax rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetTaxRate {
    /// The country.
    pub country: CountryId,
    /// The new rate, `0..=MAX_TAX_RATE`.
    pub rate: Fx,
}

impl Act for SetTaxRate {
    fn check<V: View + Resources + ?Sized>(&self, view: &V, issuer: Issuer) -> Result<(), Denial> {
        let countries = view.table::<CountryTable>().map_err(table_denial)?;
        if !countries.contains(self.country) {
            return Err(denied("tax.unknown_country"));
        }
        if !may_order(countries, issuer, self.country) {
            return Err(denied("command.not_your_country"));
        }
        if self.rate < Fx::ZERO || self.rate > MAX_TAX_RATE {
            return Err(denied("tax.out_of_range").with_param("max", DenialValue::Fx(MAX_TAX_RATE)));
        }
        Ok(())
    }

    fn execute(&self, ctx: &mut ApplyCtx<'_>, issuer: Issuer) -> Result<(), Denial> {
        self.check(&*ctx, issuer)?;
        let countries = ctx.table_mut::<CountryTable>().map_err(table_denial)?;
        countries.set_tax_rate(self.country, self.rate);
        confirm_order(ctx, self.country, &[RAISE_TAX, LOWER_TAX], None)
    }
}

impl Command for SetTaxRate {
    const KIND: &'static str = "sandbox.set_tax_rate";
    const PAYLOAD: PayloadSchema =
        PayloadSchema::Declared(PayloadLayout::from_static(&[COUNTRY_ROW, FieldKind::Fx]));
    const APPLY_NEVER_REFUSES: bool = true;

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.country.to_raw()).write_fx(self.rate);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(SetTaxRate {
            country: id_from_raw(input.read_u64()?),
            rate: input.read_fx()?,
        })
    }

    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> {
        self.check(view, issuer)
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let issuer = ctx.issuer().ok_or_else(|| denied("command.no_issuer"))?;
        self.execute(ctx, issuer)
    }
}

// --- MoveArmy -------------------------------------------------------------------

/// An army is ordered to a province.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveArmy {
    /// The army.
    pub army: ArmyId,
    /// The land province to go to.
    pub destination: ProvinceId,
}

/// Starts the next leg of the march of `army` with `hop`, the first step of its
/// route, or ends the march when there is none. Returns whether a leg began.
pub fn start_leg(armies: &mut ArmyTable, army: ArmyId, hop: Option<Hop>) -> bool {
    match hop {
        Some(hop) => {
            armies.set_next_stop(army, ProvinceId::new(hop.next, 0));
            armies.set_leg_days(army, hop.days);
            true
        }
        None => {
            armies.set_destination(army, ProvinceId::NONE);
            false
        }
    }
}

impl Act for MoveArmy {
    fn check<V: View + Resources + ?Sized>(&self, view: &V, issuer: Issuer) -> Result<(), Denial> {
        let armies = view.table::<ArmyTable>().map_err(table_denial)?;
        let provinces = view.table::<ProvinceTable>().map_err(table_denial)?;
        let routes = view.resource::<MapRoutes>().map_err(resource_denial)?;
        let Some(army) = armies.get(self.army) else {
            return Err(denied("move.unknown_army"));
        };
        let countries = view.table::<CountryTable>().map_err(table_denial)?;
        if !may_order(countries, issuer, army.owner) {
            return Err(denied("command.not_your_army"));
        }
        if provinces.get_kind(self.destination) != Some(KIND_LAND) {
            return Err(denied("move.not_land"));
        }
        // An army on the march first reaches the province it is heading for.
        let start = if army.next_stop.is_none() {
            army.location
        } else {
            army.next_stop
        };
        if start == self.destination {
            if army.next_stop.is_none() {
                return Err(denied("move.already_there"));
            }
        } else if routes
            .next_hop(start.index(), self.destination.index())
            .is_none()
        {
            return Err(denied("move.no_route"));
        }
        Ok(())
    }

    fn execute(&self, ctx: &mut ApplyCtx<'_>, issuer: Issuer) -> Result<(), Denial> {
        self.check(&*ctx, issuer)?;
        let Some(army) = ctx
            .table::<ArmyTable>()
            .map_err(table_denial)?
            .get(self.army)
        else {
            return Err(denied("move.unknown_army"));
        };
        // An army already on a leg finishes it first; the march system takes the
        // next leg when it arrives.
        let hop = if army.next_stop.is_none() {
            ctx.resource::<MapRoutes>()
                .map_err(resource_denial)?
                .next_hop(army.location.index(), self.destination.index())
        } else {
            None
        };
        let armies = ctx.table_mut::<ArmyTable>().map_err(table_denial)?;
        armies.set_destination(self.army, self.destination);
        if army.next_stop.is_none() {
            start_leg(armies, self.army, hop);
        }
        let target = Some(TaggedRow::of(self.destination));
        confirm_order(ctx, army.owner, &[MARCH, RETURN_HOME], target)
    }
}

impl Command for MoveArmy {
    const KIND: &'static str = "sandbox.move_army";
    const PAYLOAD: PayloadSchema =
        PayloadSchema::Declared(PayloadLayout::from_static(&[ARMY_ROW, PROVINCE_ROW]));
    const APPLY_NEVER_REFUSES: bool = true;

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.army.to_raw())
            .write_u64(self.destination.to_raw());
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(MoveArmy {
            army: id_from_raw(input.read_u64()?),
            destination: id_from_raw(input.read_u64()?),
        })
    }

    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> {
        self.check(view, issuer)
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let issuer = ctx.issuer().ok_or_else(|| denied("command.no_issuer"))?;
        self.execute(ctx, issuer)
    }
}

// --- DeclareWar -----------------------------------------------------------------

/// A country declares war on another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeclareWar {
    /// The country declaring.
    pub aggressor: CountryId,
    /// The country attacked.
    pub target: CountryId,
}

impl Act for DeclareWar {
    fn check<V: View + Resources + ?Sized>(&self, view: &V, issuer: Issuer) -> Result<(), Denial> {
        let countries = view.table::<CountryTable>().map_err(table_denial)?;
        let (Some(aggressor), Some(target)) =
            (countries.get(self.aggressor), countries.get(self.target))
        else {
            return Err(denied("war.unknown_country"));
        };
        view.table::<OpinionTable>().map_err(table_denial)?;
        if !may_order(countries, issuer, self.aggressor) {
            return Err(denied("command.not_your_country"));
        }
        if self.aggressor == self.target {
            return Err(denied("war.self"));
        }
        if aggressor.at_war {
            return Err(denied("war.already_at_war"));
        }
        if target.at_war {
            return Err(denied("war.target_at_war"));
        }
        let now = view.now();
        for (who, truce_until) in [
            ("aggressor", aggressor.truce_until),
            ("target", target.truce_until),
        ] {
            if now < truce_until {
                return Err(denied("war.truce")
                    .with_param("who", DenialValue::Text(who.to_owned()))
                    .with_param(
                        "until",
                        DenialValue::Int(i64::try_from(truce_until).unwrap_or(i64::MAX)),
                    ));
            }
        }
        Ok(())
    }

    fn execute(&self, ctx: &mut ApplyCtx<'_>, issuer: Issuer) -> Result<(), Denial> {
        self.check(&*ctx, issuer)?;
        let length = WAR_MIN_DAYS
            + ctx
                .rng(self.aggressor.to_raw(), PURPOSE_WAR_LENGTH)
                .next_below(WAR_SPREAD_DAYS);
        let ends = ctx.tick().saturating_add(length);
        // The only step that can still fail goes first, so a failure leaves the
        // world as it was.
        ctx.schedule_event(
            ends,
            self.aggressor.to_raw(),
            EVENT_PEACE,
            encode_peace(self.aggressor, self.target),
        )
        .map_err(|error| {
            denied("war.cannot_schedule_peace")
                .with_param("error", DenialValue::Text(error.to_string()))
        })?;
        let countries = ctx.table_mut::<CountryTable>().map_err(table_denial)?;
        for (side, other) in [(self.aggressor, self.target), (self.target, self.aggressor)] {
            countries.set_at_war(side, true);
            countries.set_enemy(side, other);
        }
        if let Some(stability) = countries.get_stability(self.aggressor) {
            let lowered = (stability - WAR_DECLARATION_STABILITY_COST)
                .max(Fx::ZERO)
                .min(MAX_STABILITY);
            countries.set_stability(self.aggressor, lowered);
        }
        for (from, to, delta) in [
            (self.target, self.aggressor, DECLARATION_OPINION_TARGET),
            (self.aggressor, self.target, DECLARATION_OPINION_AGGRESSOR),
        ] {
            shift_opinion(ctx, from, to, delta).map_err(|error| {
                denied("war.cannot_record_opinion")
                    .with_param("error", DenialValue::Text(error.to_string()))
            })?;
        }
        let target = Some(TaggedRow::of(self.target));
        confirm_order(ctx, self.aggressor, &[DECLARE_WAR], target)
    }
}

impl Command for DeclareWar {
    const KIND: &'static str = "sandbox.declare_war";
    const PAYLOAD: PayloadSchema =
        PayloadSchema::Declared(PayloadLayout::from_static(&[COUNTRY_ROW, COUNTRY_ROW]));
    const APPLY_NEVER_REFUSES: bool = true;

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.aggressor.to_raw())
            .write_u64(self.target.to_raw());
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(DeclareWar {
            aggressor: id_from_raw(input.read_u64()?),
            target: id_from_raw(input.read_u64()?),
        })
    }

    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> {
        self.check(view, issuer)
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let issuer = ctx.issuer().ok_or_else(|| denied("command.no_issuer"))?;
        self.execute(ctx, issuer)
    }
}

// --- Build ----------------------------------------------------------------------

fn cannot_start(error: String) -> Denial {
    denied("build.cannot_start").with_param("error", DenialValue::Text(error))
}

/// The work a day of a construction of `owner` would do now.
fn build_rate<V: View + Resources + ?Sized>(view: &V, owner: CountryId) -> Result<Fx, Denial> {
    let runtime = view.resource::<Runtime>().map_err(resource_denial)?;
    work_per_day(view, runtime, owner).map_err(|error| cannot_start(error.to_string()))
}

/// The owner of a province pays to develop it. The work takes months and goes on
/// at the owner's construction speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Build {
    /// The land province to develop.
    pub province: ProvinceId,
}

impl Act for Build {
    fn check<V: View + Resources + ?Sized>(&self, view: &V, issuer: Issuer) -> Result<(), Denial> {
        let provinces = view.table::<ProvinceTable>().map_err(table_denial)?;
        if provinces.get_kind(self.province) != Some(KIND_LAND) {
            return Err(denied("build.not_land"));
        }
        let Some(owner) = provinces
            .get_owner(self.province)
            .filter(|owner| !owner.is_none())
        else {
            return Err(denied("build.unowned"));
        };
        let countries = view.table::<CountryTable>().map_err(table_denial)?;
        if !may_order(countries, issuer, owner) {
            return Err(denied("command.not_your_province"));
        }
        if countries
            .get_treasury(owner)
            .is_none_or(|gold| gold < BUILD_COST)
        {
            return Err(denied("build.no_funds").with_param("cost", DenialValue::Fx(BUILD_COST)));
        }
        if provinces
            .get_development(self.province)
            .is_none_or(|level| level + BUILD_DEVELOPMENT_GAIN > MAX_DEVELOPMENT)
        {
            return Err(denied("build.fully_developed"));
        }
        let processes = view.table::<ProcessTable>().map_err(table_denial)?;
        if under_way(processes, self.province).is_some() {
            return Err(denied("build.already_building"));
        }
        let cooldowns = view.table::<CooldownTable>().map_err(table_denial)?;
        if let Some(ready) = cooldowns
            .ready_at(province_ref(self.province), COOLDOWN_BUILD)
            .filter(|ready| *ready > view.now())
        {
            return Err(denied("build.cooldown").with_param(
                "until",
                DenialValue::Int(i64::try_from(ready).unwrap_or(i64::MAX)),
            ));
        }
        // The speed must be computable and the process cannot start with a
        // negative rate. The cap of `construction_speed` keeps it positive
        // today; a wider cap must be a refusal here, not a halt in `apply`.
        if build_rate(view, owner)? < Fx::ZERO {
            return Err(cannot_start("a process rate cannot be negative".to_owned()));
        }
        Ok(())
    }

    fn execute(&self, ctx: &mut ApplyCtx<'_>, issuer: Issuer) -> Result<(), Denial> {
        self.check(&*ctx, issuer)?;
        let Some(owner) = ctx
            .table::<ProvinceTable>()
            .map_err(table_denial)?
            .get_owner(self.province)
        else {
            return Err(denied("build.unowned"));
        };
        let rate = build_rate(&*ctx, owner)?;
        // The process goes first: it is the one step that can still be refused,
        // so a refusal leaves the world as it was. The wages after it cannot
        // fail: no head count is negative (a cohort has no overdraft), the
        // treasury may go below zero, and no content write brings an account
        // near what it holds. A failure there is a bug and halts the simulation.
        ctx.start_process(ProcessSpec::new(
            province_ref(self.province),
            PROCESS_BUILD,
            BUILD_WORK,
            rate,
        ))
        .map_err(|error| cannot_start(error.to_string()))?;
        // The price goes to the people of the province that is being built on,
        // or to the owner's other people when nobody lives there.
        let provinces = ctx.table::<ProvinceTable>().map_err(table_denial)?;
        let mut wages = Batch::new();
        pay_wages(
            &mut wages,
            ctx.table::<CohortTable>().map_err(table_denial)?,
            self.province,
            provinces.by_owner(owner),
            CountryTable::treasury_cell(owner),
            BUILD_COST,
            CONSTRUCTION,
        )
        .map_err(|error| cannot_start(error.to_string()))?;
        ledger::post_batch(ctx, &wages).map_err(|error| cannot_start(error.to_string()))?;
        let target = Some(province_ref(self.province));
        confirm_order(ctx, owner, &[BUILD], target)
    }
}

impl Command for Build {
    const KIND: &'static str = "sandbox.build";
    const PAYLOAD: PayloadSchema =
        PayloadSchema::Declared(PayloadLayout::from_static(&[PROVINCE_ROW]));
    const APPLY_NEVER_REFUSES: bool = true;

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.province.to_raw());
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Build {
            province: id_from_raw(input.read_u64()?),
        })
    }

    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> {
        self.check(view, issuer)
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let issuer = ctx.issuer().ok_or_else(|| denied("command.no_issuer"))?;
        self.execute(ctx, issuer)
    }
}

// --- Invest ---------------------------------------------------------------------

fn cannot_invest(error: String) -> Denial {
    denied("invest.cannot_start").with_param("error", DenialValue::Text(error))
}

/// The owner of the province a workplace stands in pays to give it room for
/// more workers. The work takes months and goes on at the owner's construction
/// speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invest {
    /// The workplace to grow.
    pub workplace: WorkplaceId,
}

impl Act for Invest {
    fn check<V: View + Resources + ?Sized>(&self, view: &V, issuer: Issuer) -> Result<(), Denial> {
        let workplaces = view.table::<WorkplaceTable>().map_err(table_denial)?;
        let Some(workplace) = workplaces.get(self.workplace) else {
            return Err(denied("invest.unknown_workplace"));
        };
        let provinces = view.table::<ProvinceTable>().map_err(table_denial)?;
        let Some(owner) = provinces
            .get_owner(workplace.province)
            .filter(|owner| !owner.is_none())
        else {
            return Err(denied("invest.unowned"));
        };
        let countries = view.table::<CountryTable>().map_err(table_denial)?;
        if !may_order(countries, issuer, owner) {
            return Err(denied("command.not_your_province"));
        }
        if countries
            .get_treasury(owner)
            .is_none_or(|gold| gold < INVEST_COST)
        {
            return Err(denied("invest.no_funds").with_param("cost", DenialValue::Fx(INVEST_COST)));
        }
        if provinces
            .get_development(workplace.province)
            .and_then(|development| grown_capacity(workplace.capacity, development))
            .is_none()
        {
            return Err(denied("invest.fully_grown"));
        }
        let processes = view.table::<ProcessTable>().map_err(table_denial)?;
        if investment_under_way(processes, self.workplace).is_some() {
            return Err(denied("invest.already_investing"));
        }
        let cooldowns = view.table::<CooldownTable>().map_err(table_denial)?;
        if let Some(ready) = cooldowns
            .ready_at(TaggedRow::of(self.workplace), COOLDOWN_INVEST)
            .filter(|ready| *ready > view.now())
        {
            return Err(denied("invest.cooldown").with_param(
                "until",
                DenialValue::Int(i64::try_from(ready).unwrap_or(i64::MAX)),
            ));
        }
        // As for a construction: a negative pace must be a refusal here.
        if build_rate(view, owner)? < Fx::ZERO {
            return Err(cannot_invest(
                "a process rate cannot be negative".to_owned(),
            ));
        }
        Ok(())
    }

    fn execute(&self, ctx: &mut ApplyCtx<'_>, issuer: Issuer) -> Result<(), Denial> {
        self.check(&*ctx, issuer)?;
        let Some(province) = ctx
            .table::<WorkplaceTable>()
            .map_err(table_denial)?
            .get_province(self.workplace)
        else {
            return Err(denied("invest.unknown_workplace"));
        };
        let Some(owner) = ctx
            .table::<ProvinceTable>()
            .map_err(table_denial)?
            .get_owner(province)
        else {
            return Err(denied("invest.unowned"));
        };
        let rate = build_rate(&*ctx, owner)?;
        // The process goes first, and the wages after it cannot fail, as for a
        // construction.
        ctx.start_process(ProcessSpec::new(
            TaggedRow::of(self.workplace),
            PROCESS_INVEST,
            BUILD_WORK,
            rate,
        ))
        .map_err(|error| cannot_invest(error.to_string()))?;
        let provinces = ctx.table::<ProvinceTable>().map_err(table_denial)?;
        let mut wages = Batch::new();
        pay_wages(
            &mut wages,
            ctx.table::<CohortTable>().map_err(table_denial)?,
            province,
            provinces.by_owner(owner),
            CountryTable::treasury_cell(owner),
            INVEST_COST,
            CONSTRUCTION,
        )
        .map_err(|error| cannot_invest(error.to_string()))?;
        ledger::post_batch(ctx, &wages).map_err(|error| cannot_invest(error.to_string()))?;
        let target = Some(TaggedRow::of(province));
        confirm_order(ctx, owner, &[INVEST], target)
    }
}

impl Command for Invest {
    const KIND: &'static str = "sandbox.invest";
    const PAYLOAD: PayloadSchema =
        PayloadSchema::Declared(PayloadLayout::from_static(&[WORKPLACE_ROW]));
    const APPLY_NEVER_REFUSES: bool = true;

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.workplace.to_raw());
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Invest {
            workplace: id_from_raw(input.read_u64()?),
        })
    }

    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> {
        self.check(view, issuer)
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let issuer = ctx.issuer().ok_or_else(|| denied("command.no_issuer"))?;
        self.execute(ctx, issuer)
    }
}

// --- SetController --------------------------------------------------------------

/// Hands a country to a player (`ai: false`) or back to the AI. A player's
/// country is left alone by the AI: orders the AI had already given and that are
/// still waiting are refused, and the choices that are open change hands with the
/// country, as do those that come later. Only the country's own issuer
/// ([`issuer_of`]) may send it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetController {
    /// The country.
    pub country: CountryId,
    /// Whether the AI plays it from now on.
    pub ai: bool,
}

impl Act for SetController {
    fn check<V: View + Resources + ?Sized>(&self, view: &V, issuer: Issuer) -> Result<(), Denial> {
        let countries = view.table::<CountryTable>().map_err(table_denial)?;
        if !countries.contains(self.country) {
            return Err(denied("controller.unknown_country"));
        }
        if issuer != issuer_of(self.country) {
            return Err(denied("command.not_your_country"));
        }
        view.table::<PendingChoiceTable>().map_err(table_denial)?;
        Ok(())
    }

    fn execute(&self, ctx: &mut ApplyCtx<'_>, issuer: Issuer) -> Result<(), Denial> {
        self.check(&*ctx, issuer)?;
        let old = controller_issuer(self.country, !self.ai);
        let new = controller_issuer(self.country, self.ai);
        let pending = ctx.table::<PendingChoiceTable>().map_err(table_denial)?;
        let open: Vec<PendingChoiceId> = pending
            .ids()
            .filter(|id| pending.get_owner(*id) == Some(old.0))
            .collect();
        let countries = ctx.table_mut::<CountryTable>().map_err(table_denial)?;
        countries.set_ai(self.country, self.ai);
        let pending = ctx
            .table_mut::<PendingChoiceTable>()
            .map_err(table_denial)?;
        for id in open {
            pending.set_owner(id, new.0);
        }
        Ok(())
    }
}

impl Command for SetController {
    const KIND: &'static str = "sandbox.set_controller";
    const PAYLOAD: PayloadSchema =
        PayloadSchema::Declared(PayloadLayout::from_static(&[COUNTRY_ROW, FieldKind::Bool]));
    const APPLY_NEVER_REFUSES: bool = true;

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.country.to_raw()).write_bool(self.ai);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(SetController {
            country: id_from_raw(input.read_u64()?),
            ai: input.read_bool()?,
        })
    }

    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> {
        self.check(view, issuer)
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let issuer = ctx.issuer().ok_or_else(|| denied("command.no_issuer"))?;
        self.execute(ctx, issuer)
    }
}
