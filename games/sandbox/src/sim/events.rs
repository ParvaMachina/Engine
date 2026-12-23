//! Scheduled events (ADR-009) and what the engine's content events need of the
//! sandbox.
//!
//! Events are plain data in the world's queue, so a save needs no code for them.
//! The sandbox has two kinds of its own:
//!
//! - [`EVENT_PEACE`]: a war ends;
//! - [`EVENT_M1_CONTENT`]: the effects of a content event drawn by an M1 game
//!   that were still waiting when it was saved. Nothing schedules it any more; its
//!   handler starts the engine's event of the same id.
//!
//! The content events themselves are the engine's ([`parva_rules::event`]); what
//! only the sandbox knows about them is the [`binding`]: how to read its tables,
//! who owns a row and which owners the AI answers for.

use parva_content::ContentDb;
use parva_rules::DataSource;
use parva_rules::event::{EventBinding, EventRuntime};
use parva_save::SaveError;
use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, DecideCtx, EventHandler, EventKind, FieldKind,
    Issuer, KeyHalf, PayloadLayout, RowId, RowTable, SystemError, World,
};

use super::TRUCE_DAYS;
use super::commands::{controller_issuer, id_from_raw, is_ai_issuer};
use super::content::{KIND_EVENT, apply_writes};
use super::tables::{CountryId, CountryTable, ProvinceId, ProvinceTable};
use super::view::WorldData;

/// A war ends in a white peace.
pub const EVENT_PEACE: EventKind = EventKind(1);
/// The effects of a content event of an M1 save are due.
pub const EVENT_M1_CONTENT: EventKind = EventKind(2);

/// The ids of the events of M1, in the order M1 numbered them: the payload of an
/// [`EVENT_M1_CONTENT`] event names an event by this index.
pub const M1_EVENT_IDS: [&str; 8] = [
    "harvest_failure",
    "bumper_harvest",
    "trade_boom",
    "bankruptcy_riots",
    "war_fever",
    "plague",
    "reform_movement",
    "coronation_festival",
];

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

fn decode_m1_content_event(payload: &[u8]) -> Result<(u32, u64), SystemError> {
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
    Ok((rule, country))
}

/// Every [`EVENT_M1_CONTENT`] waiting in the queue of a loaded world names an
/// event the content still defines. It holds an index into [`M1_EVENT_IDS`], not
/// a content index, so no load rewrites or checks it, and one whose event is gone
/// would be dropped without a word when it fires.
pub(crate) fn check_m1_events(content: &ContentDb, world: &World) -> Result<(), SaveError> {
    for event in world.events().iter() {
        if event.kind != EVENT_M1_CONTENT {
            continue;
        }
        let id = decode_m1_content_event(event.payload)
            .ok()
            .and_then(|(rule, _)| M1_EVENT_IDS.get(usize::try_from(rule).ok()?))
            .ok_or_else(|| SaveError::MigrationFailed {
                step: "queued events".to_owned(),
                reason: "a queued M1 content event does not name an M1 event".to_owned(),
            })?;
        let defined = content.events().and_then(|set| set.index_of(id));
        if defined.is_none() {
            return Err(SaveError::MissingContentId {
                kind: KIND_EVENT.to_owned(),
                id: (*id).to_owned(),
            });
        }
    }
    Ok(())
}

/// Starts the event an M1 game drew, as the engine's event of the same id: its
/// trigger is checked again when it fires, as M1 did. A load refuses a queue that
/// names an event the content no longer defines ([`check_m1_events`]).
fn start_m1_event(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let (rule, country) = decode_m1_content_event(payload)?;
    let id = usize::try_from(rule)
        .ok()
        .and_then(|index| M1_EVENT_IDS.get(index))
        .ok_or_else(|| SystemError::Failed(format!("M1 has no content event {rule}")))?;
    let Some(def) = ctx.resource::<EventRuntime>()?.set().index_of(id) else {
        return Ok(());
    };
    // The payload of `EventKind::FIRE` (`parva_rules::event::fire_layout`): the
    // event, the row it fires for and `0` for an event a pulse drew.
    let mut out = CanonWriter::new_vec();
    out.write_u32(def).write_u64(country).write_u8(0);
    let tick = ctx.tick();
    ctx.schedule_event(tick, u64::from(def), EventKind::FIRE, out.into_inner())?;
    Ok(())
}

/// What an [`EVENT_PEACE`] refers to: the two countries. Its order key is the
/// raw id of the aggressor.
fn peace_layout() -> PayloadLayout {
    let country = || FieldKind::RowRaw(RowTable::Fixed("country"));
    PayloadLayout::plain(vec![country(), country()])
        .with_order_key(KeyHalf::Plain, KeyHalf::Row("country"))
}

/// What an [`EVENT_M1_CONTENT`] refers to: the country. The event is an index
/// into [`M1_EVENT_IDS`], which no content change moves; the order key holds it
/// above the country's slot.
fn m1_content_layout() -> PayloadLayout {
    PayloadLayout::plain(vec![
        FieldKind::U32,
        FieldKind::RowRaw(RowTable::Fixed("country")),
    ])
    .with_order_key(KeyHalf::Plain, KeyHalf::Row("country"))
}

/// The handlers of the sandbox's own event kinds.
pub fn handlers() -> [EventHandler; 2] {
    [
        EventHandler::new(
            EVENT_PEACE,
            "make_peace",
            Access::new().write::<CountryTable>(),
            make_peace,
        )
        .with_payload(peace_layout()),
        EventHandler::new(
            EVENT_M1_CONTENT,
            "m1_content_event",
            Access::new()
                .resource::<EventRuntime>()
                .schedules(&[EventKind::FIRE]),
            start_m1_event,
        )
        .with_payload(m1_content_layout()),
    ]
}

// --- the binding of the content events ------------------------------------------

fn decide_source<'a, 'b>(ctx: &'a DecideCtx<'b>) -> Box<dyn DataSource + 'a> {
    Box::new(WorldData(ctx))
}

fn apply_source<'a, 'b>(ctx: &'a ApplyCtx<'b>) -> Box<dyn DataSource + 'a> {
    Box::new(WorldData(ctx))
}

/// Who owns the row `slot` of `table`: the country itself, or the owner of the
/// province.
fn owner_of(ctx: &ApplyCtx<'_>, table: &'static str, slot: u32) -> Option<Issuer> {
    let country = match table {
        "country" => CountryId::new(slot, 0),
        "province" => ctx
            .table::<ProvinceTable>()
            .ok()?
            .get_owner(ProvinceId::new(slot, 0))?,
        _ => return None,
    };
    let ai = ctx.table::<CountryTable>().ok()?.get_ai(country)?;
    // The choices of a country belong to whoever controls it
    // (`SetController` hands the open ones over).
    Some(controller_issuer(country, ai))
}

/// How the event runtime reaches the sandbox.
pub fn binding() -> EventBinding {
    EventBinding {
        decide_source,
        apply_source,
        apply_writes,
        owner_of,
        is_ai: is_ai_issuer,
    }
}
