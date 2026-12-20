//! The commands of the sandbox (ADR-011): the only way to change the world from
//! outside the tick, for the player and for the AI alike.
//!
//! - [`SetTaxRate`]: a country sets its tax rate;
//! - [`MoveArmy`]: an army is ordered to a province; the route is found with the
//!   map's shortest path and walked a leg at a time by the `march` system;
//! - [`DeclareWar`]: a country declares war on another, and the war ends by a
//!   scheduled event.
//!
//! Every command validates twice, as the engine requires: on submission against a
//! snapshot, and again when its tick boundary comes. Both go through one `check`
//! function, so the AI, which sends the same commands (see [`Dispatch`]), is held
//! to exactly the rules the player is.

use parva_det::Fx;
use parva_sim::{
    ApplyCtx, ByteReader, CanonWriter, Command, DecodeError, Denial, DenialValue, Effect, Issuer,
    RowId, Snapshot, SystemError, TableAccessError,
};

use super::events::{EVENT_PEACE, encode_peace};
use super::map::next_hop;
use super::tables::{ArmyId, ArmyTable, CountryId, CountryTable, ProvinceId, ProvinceTable};
use super::view::View;
use super::{
    KIND_LAND, MAX_STABILITY, MAX_TAX_RATE, WAR_DECLARATION_STABILITY_COST, WAR_MIN_DAYS,
    WAR_SPREAD_DAYS,
};

/// Random-stream purpose of the length of a war.
const PURPOSE_WAR_LENGTH: u32 = 1;

/// The issuer that speaks for `country`: its slot plus one (issuer `0` is nobody).
pub fn issuer_of(country: CountryId) -> Issuer {
    Issuer(country.index().saturating_add(1))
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

/// Localisation key of a denial that is no rule's refusal but a table access the
/// system or command did not declare: a bug in the wiring, not an outcome of play.
const TABLE_UNAVAILABLE: &str = "sandbox.table_unavailable";

fn table_denial(error: TableAccessError) -> Denial {
    Denial::new(TABLE_UNAVAILABLE).with_param("error", DenialValue::Text(error.to_string()))
}

/// A command the AI can also send: its check and its effect on the world, apart
/// from the engine's plumbing.
pub trait Act: Command {
    /// Whether `issuer` may do this now.
    ///
    /// # Errors
    ///
    /// The reason it may not.
    fn check<V: View + ?Sized>(&self, view: &V, issuer: Issuer) -> Result<(), Denial>;

    /// Checks, then does it. Every refusal happens before the first write, so a
    /// refused command leaves the world as it was.
    ///
    /// # Errors
    ///
    /// The reason it was refused.
    fn execute(&self, ctx: &mut ApplyCtx<'_>, issuer: Issuer) -> Result<(), Denial>;
}

/// Sends a command from inside a tick: a decide system emits it as an effect and
/// it runs, checked, with the other effects of the tick.
///
/// The AI uses it, so that it only ever reads a snapshot and only ever changes
/// the world through the commands' own rules. A command the rules refuse is
/// dropped, as the engine has no way to hand a refusal back to a system; one that
/// could not even reach its tables is a wiring bug and fails the tick.
pub struct Dispatch<C> {
    issuer: Issuer,
    command: C,
}

impl<C: Act> Dispatch<C> {
    /// `command`, sent by `issuer`.
    pub fn new(issuer: Issuer, command: C) -> Dispatch<C> {
        Dispatch { issuer, command }
    }
}

impl<C: Act> Effect for Dispatch<C> {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        match self.command.execute(ctx, self.issuer) {
            Ok(()) => Ok(()),
            // A table the issuing system did not declare: surface it instead of
            // letting every command of that system vanish as a "refusal".
            Err(denial) if denial.keys().contains(&TABLE_UNAVAILABLE) => Err(SystemError::Failed(
                format!("dispatched command lost its tables: {denial:?}"),
            )),
            // A refusal by the rules is an ordinary outcome, not a failure.
            Err(_) => Ok(()),
        }
    }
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
    fn check<V: View + ?Sized>(&self, view: &V, issuer: Issuer) -> Result<(), Denial> {
        let countries = view.table::<CountryTable>().map_err(table_denial)?;
        if !countries.contains(self.country) {
            return Err(denied("tax.unknown_country"));
        }
        if issuer != issuer_of(self.country) {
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
        Ok(())
    }
}

impl Command for SetTaxRate {
    const KIND: &'static str = "sandbox.set_tax_rate";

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

/// Starts the next leg of the march of `army` from province row `from` towards
/// `destination`, or ends the march when no route exists. Returns whether a leg
/// began.
pub fn start_leg(armies: &mut ArmyTable, army: ArmyId, from: u32, destination: ProvinceId) -> bool {
    match next_hop(from, destination.index()) {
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
    fn check<V: View + ?Sized>(&self, view: &V, issuer: Issuer) -> Result<(), Denial> {
        let armies = view.table::<ArmyTable>().map_err(table_denial)?;
        let provinces = view.table::<ProvinceTable>().map_err(table_denial)?;
        let Some(army) = armies.get(self.army) else {
            return Err(denied("move.unknown_army"));
        };
        if issuer != issuer_of(army.owner) {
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
        } else if next_hop(start.index(), self.destination.index()).is_none() {
            return Err(denied("move.no_route"));
        }
        Ok(())
    }

    fn execute(&self, ctx: &mut ApplyCtx<'_>, issuer: Issuer) -> Result<(), Denial> {
        self.check(&*ctx, issuer)?;
        let armies = ctx.table_mut::<ArmyTable>().map_err(table_denial)?;
        let Some(army) = armies.get(self.army) else {
            return Err(denied("move.unknown_army"));
        };
        armies.set_destination(self.army, self.destination);
        if army.next_stop.is_none() {
            start_leg(armies, self.army, army.location.index(), self.destination);
        }
        Ok(())
    }
}

impl Command for MoveArmy {
    const KIND: &'static str = "sandbox.move_army";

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
    fn check<V: View + ?Sized>(&self, view: &V, issuer: Issuer) -> Result<(), Denial> {
        let countries = view.table::<CountryTable>().map_err(table_denial)?;
        let (Some(aggressor), Some(target)) =
            (countries.get(self.aggressor), countries.get(self.target))
        else {
            return Err(denied("war.unknown_country"));
        };
        if issuer != issuer_of(self.aggressor) {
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
        // The only step that can still refuse goes first, so a refusal leaves the
        // world as it was (the `Act::execute` contract).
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
        Ok(())
    }
}

impl Command for DeclareWar {
    const KIND: &'static str = "sandbox.declare_war";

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
