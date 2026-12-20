//! Scheduled events (ADR-009): the end of a war, and the effects of a content
//! event that was drawn some days ago.
//!
//! Events are plain data in the world's queue, so a save needs no code for them;
//! the two handlers here are registered by [`super::assemble`].

use parva_rules::Ctx;
use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, DecideCtx, Effect, EffectSink, EventHandler,
    EventKind, RowId, SystemError,
};

use super::TRUCE_DAYS;
use super::commands::id_from_raw;
use super::content::{Runtime, apply_writes, runtime_of};
use super::tables::{CountryId, CountryTable, ProvinceTable};
use super::view::WorldData;

/// A war ends in a white peace.
pub const EVENT_PEACE: EventKind = EventKind(1);
/// The effects of a content event are applied.
pub const EVENT_CONTENT: EventKind = EventKind(2);

/// Random-stream purposes of event draws start here; the event's index is added.
const PURPOSE_EVENT_DRAW: u32 = 1000;

/// Payload of a peace event: the two countries at war.
pub fn encode_peace(a: CountryId, b: CountryId) -> Vec<u8> {
    let mut out = CanonWriter::new_vec();
    out.write_u64(a.to_raw()).write_u64(b.to_raw());
    out.into_inner()
}

fn decode_peace(payload: &[u8]) -> Result<(CountryId, CountryId), SystemError> {
    let mut input = ByteReader::new(payload);
    let a = input
        .read_u64()
        .map_err(|error| SystemError::Failed(format!("peace payload: {error}")))?;
    let b = input
        .read_u64()
        .map_err(|error| SystemError::Failed(format!("peace payload: {error}")))?;
    if !input.is_empty() {
        return Err(SystemError::Failed(
            "peace payload has trailing bytes".to_owned(),
        ));
    }
    Ok((id_from_raw(a), id_from_raw(b)))
}

fn encode_content_event(rule: u32, country: CountryId) -> Vec<u8> {
    let mut out = CanonWriter::new_vec();
    out.write_u32(rule).write_u64(country.to_raw());
    out.into_inner()
}

fn decode_content_event(payload: &[u8]) -> Result<(u32, CountryId), SystemError> {
    let mut input = ByteReader::new(payload);
    let failed = |error: parva_sim::DecodeError| {
        SystemError::Failed(format!("content event payload: {error}"))
    };
    let rule = input.read_u32().map_err(failed)?;
    let country = input.read_u64().map_err(failed)?;
    if !input.is_empty() {
        return Err(SystemError::Failed(
            "content event payload has trailing bytes".to_owned(),
        ));
    }
    Ok((rule, id_from_raw(country)))
}

/// Ends the war between two countries, if it is still on, and starts a truce.
fn make_peace(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let (a, b) = decode_peace(payload)?;
    let truce_until = ctx.tick().saturating_add(TRUCE_DAYS);
    let countries = ctx.table_mut::<CountryTable>()?;
    for (side, other) in [(a, b), (b, a)] {
        if countries.get_at_war(side) == Some(true) && countries.get_enemy(side) == Some(other) {
            countries.set_at_war(side, false);
            countries.set_enemy(side, CountryId::NONE);
            countries.set_truce_until(side, truce_until);
        }
    }
    Ok(())
}

/// Applies the effects of a content event, if its trigger still holds.
fn fire_content_event(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let (rule_index, country) = decode_content_event(payload)?;
    let planned = {
        let runtime = runtime_of(&*ctx)?;
        let Some(rule) = usize::try_from(rule_index)
            .ok()
            .and_then(|index| runtime.events.get(index))
        else {
            return Err(SystemError::Failed(format!(
                "content event {rule_index} does not exist"
            )));
        };
        let mut scopes = vec![None; runtime.actor_scope + 1];
        scopes[runtime.actor_scope] = Some(country.index());
        let data = WorldData(&*ctx);
        let rules_ctx = Ctx::new(&data, &scopes);
        // The world moved on while the event was queued: it only happens if it still can.
        if !rule.trigger.eval_bool(&rules_ctx) {
            return Ok(());
        }
        rule.effects.plan(&rules_ctx)
    };
    apply_writes(ctx, &planned)
}

/// The handlers of both event kinds.
pub fn handlers() -> [EventHandler; 2] {
    [
        EventHandler::new(
            EVENT_PEACE,
            "make_peace",
            Access::new().write::<CountryTable>(),
            make_peace,
        ),
        EventHandler::new(
            EVENT_CONTENT,
            "content_event",
            Access::new()
                .resource::<Runtime>()
                .write::<CountryTable>()
                .write::<ProvinceTable>(),
            fire_content_event,
        ),
    ]
}

/// Queues the effects of a drawn event for its day.
struct QueueEvent {
    rule: u32,
    country: CountryId,
    delay_days: u32,
}

impl Effect for QueueEvent {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let due = ctx.tick().saturating_add(u64::from(self.delay_days));
        let order = (u64::from(self.rule) << 32) | u64::from(self.country.index());
        ctx.schedule_event(
            due,
            order,
            EVENT_CONTENT,
            encode_content_event(self.rule, self.country),
        )?;
        Ok(())
    }
}

/// Monthly, spread over the month by country: draws the content events whose
/// trigger holds for a country, and queues the ones drawn.
pub fn draw_events(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let runtime = runtime_of(ctx)?;
    let countries = ctx.table::<CountryTable>()?;
    let data = WorldData(ctx);
    for country in countries.ids() {
        if !ctx.owns(u64::from(country.index())) {
            continue;
        }
        let mut scopes = vec![None; runtime.actor_scope + 1];
        scopes[runtime.actor_scope] = Some(country.index());
        let rules_ctx = Ctx::new(&data, &scopes);
        for (index, rule) in runtime.events.iter().enumerate() {
            if !rule.trigger.eval_bool(&rules_ctx) {
                continue;
            }
            let rule_index = u32::try_from(index).unwrap_or(u32::MAX);
            let mut dice = ctx.rng(
                country.to_raw(),
                PURPOSE_EVENT_DRAW.saturating_add(rule_index),
            );
            if dice.chance(u64::from(rule.chance_permille), 1000) {
                out.emit(
                    country.to_raw(),
                    QueueEvent {
                        rule: rule_index,
                        country,
                        delay_days: rule.delay_days,
                    },
                );
            }
        }
    }
    Ok(())
}
