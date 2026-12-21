//! A seek reaches the state a direct run reaches in a world that has the parts a
//! plain test game lacks: scheduled and chained events, commands a decide system
//! asks for (the internal lane), the event history ring and a pair table.

#![allow(missing_docs)]

use std::sync::Arc;

use parva_host::{Timeline, TimelineConfig};
use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Command, CommandOutcome, CommandRecord, DayCalendar,
    DecideCtx, DecodeError, Denial, EffectSink, EventHandler, EventHistoryTable, EventKind, Fx,
    Issuer, Schedule, Sim, SimBuilder, Snapshot, SystemError, SystemSpec, Table, World,
    record_event,
};

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
struct Country {
    treasury: Fx,
}

#[derive(Table)]
#[table(name = "opinion", id = OpinionId, kind = Pair, key = (from, to))]
struct Opinion {
    #[relation]
    from: CountryId,
    #[relation]
    to: CountryId,
    value: Fx,
}

const PULSE: EventKind = EventKind(5);
const COUNTRIES: u32 = 6;

/// Adds one to a country's treasury.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Bonus {
    country: u32,
}

impl Command for Bonus {
    const KIND: &'static str = "test.bonus";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u32(self.country);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Bonus {
            country: input.read_u32()?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let refuse = |error: parva_sim::TableAccessError| Denial::new(error.to_string());
        let countries = ctx.table_mut::<CountryTable>().map_err(refuse)?;
        let id = CountryId::new(self.country, 0);
        let now = countries
            .get_treasury(id)
            .ok_or_else(|| Denial::new("bonus.no_country"))?;
        countries.set_treasury(id, now + Fx::ONE);
        Ok(())
    }
}

/// Every eleventh tick a decide system asks for a bonus for a country.
fn ask(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick().is_multiple_of(11) {
        let pick = ctx.rng(0, 1).next_below(u64::from(COUNTRIES));
        out.command(
            Issuer(7),
            Bonus {
                country: u32::try_from(pick).unwrap(),
            },
        );
    }
    Ok(())
}

/// A pulse: records itself, nudges an opinion between two countries it draws, and
/// schedules the next pulse a week on.
fn pulse(ctx: &mut ApplyCtx<'_>, _payload: &[u8]) -> Result<(), SystemError> {
    let tick = ctx.tick();
    record_event(ctx, 1, tick, None)?;
    let from = ctx.rng(0, 2).next_below(u64::from(COUNTRIES));
    let to = ctx.rng(1, 2).next_below(u64::from(COUNTRIES));
    let (from, to) = (
        CountryId::new(u32::try_from(from).unwrap(), 0),
        CountryId::new(u32::try_from(to).unwrap(), 0),
    );
    let opinions = ctx.table_mut::<OpinionTable>()?;
    match opinions.find(from, to) {
        Some(id) => {
            let value = opinions.get_value(id).unwrap_or(Fx::ZERO);
            opinions.set_value(id, value + Fx::ONE);
        }
        None => {
            opinions
                .upsert(Opinion {
                    from,
                    to,
                    value: Fx::ONE,
                })
                .map_err(|error| SystemError::Failed(error.to_string()))?;
        }
    }
    ctx.schedule_event(tick + 7, 0, PULSE, Vec::new())?;
    Ok(())
}

fn world() -> World {
    let mut countries = CountryTable::new();
    for n in 0..COUNTRIES {
        countries
            .insert(Country {
                treasury: Fx::from_int(i64::from(n)),
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(countries).unwrap();
    world.insert(OpinionTable::new()).unwrap();
    world.insert(EventHistoryTable::new()).unwrap();
    world.schedule_event(3, 0, PULSE, Vec::new());
    world
}

fn sim() -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(0xBEEF);
    builder
        .register_command::<Bonus>()
        .unwrap()
        .add_system(SystemSpec::decide(
            "ask",
            Schedule::daily(),
            Access::new(),
            ask,
        ))
        .unwrap()
        .add_event_handler(EventHandler::new(
            PULSE,
            "pulse",
            Access::new()
                .write::<OpinionTable>()
                .write::<EventHistoryTable>(),
            pulse,
        ))
        .unwrap();
    builder.build(world()).unwrap()
}

fn external() -> CommandRecord {
    let mut payload = CanonWriter::new_vec();
    Bonus { country: 2 }.encode(&mut payload);
    CommandRecord {
        tick: 40,
        issuer: Issuer(1),
        seq: 1,
        kind: Bonus::KIND.to_owned(),
        payload: payload.into_inner(),
        outcome: CommandOutcome::Applied,
    }
}

fn reference(ticks: u64) -> Sim {
    let mut sim = sim();
    sim.submit_record(&external()).unwrap();
    sim.run(ticks).unwrap();
    sim
}

#[test]
fn a_seek_carries_events_the_internal_lane_the_history_and_pairs() {
    let mut driven = sim();
    driven.submit_record(&external()).unwrap();
    let mut timeline = Timeline::new(
        &driven,
        TimelineConfig {
            interval: 20,
            ..TimelineConfig::default()
        },
    )
    .unwrap();
    for _ in 0..150 {
        timeline.before_tick(&mut driven).unwrap();
        driven.step().unwrap();
        timeline.observe(&driven);
    }
    // The world really has what the test is about.
    assert!(!driven.world().events().is_empty(), "a pulse is queued");
    assert!(
        driven
            .command_log()
            .sourced()
            .any(|(_, source)| matches!(source, parva_sim::CommandSource::Internal { .. }))
    );
    assert!(
        driven
            .world()
            .table::<EventHistoryTable>()
            .unwrap()
            .row_count()
            > 5
    );
    assert!(driven.world().table::<OpinionTable>().unwrap().row_count() > 3);

    for target in [149, 0, 3, 4, 10, 11, 12, 22, 39, 40, 41, 77, 100, 150, 61] {
        timeline.seek(&mut driven, target).unwrap();
        let expected = reference(target);
        assert_eq!(driven.world().hash(), expected.world().hash(), "{target}");
        assert_eq!(
            driven.world().canonical_bytes(),
            expected.world().canonical_bytes(),
            "{target}: bytes"
        );
        assert_eq!(
            driven.command_log().hash(),
            expected.command_log().hash(),
            "{target}: the log, internal commands included"
        );
        assert_eq!(driven.hash_log().entries(), expected.hash_log().entries());
        assert_eq!(driven.applied_seqs(), expected.applied_seqs());
        assert_eq!(
            driven.world().events().state_hash(),
            expected.world().events().state_hash(),
            "{target}: the event queue"
        );
    }
}
