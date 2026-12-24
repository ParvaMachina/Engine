//! Action preview: the real command runs on a copy of the world, and the report
//! says what it changed, while the world, its hash and its queues stay as they
//! were.

#![allow(missing_docs)]

use std::sync::Arc;

use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, CellValue, Change, Command, DayCalendar, Denial,
    DenialValue, EventHandler, EventKind, Fx, Issuer, Notification, PreviewEnv, Sim, SimBuilder,
    Snapshot, SystemError, Table, World, diff, preview_on,
};

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
pub struct Country {
    pub treasury: Fx,
    pub stability: u32,
}

const ALARM: EventKind = EventKind(5);

fn country(index: u32) -> CountryId {
    CountryId::new(index, 0)
}

fn world() -> World {
    let mut countries = CountryTable::new();
    for n in 0..3 {
        countries
            .insert(Country {
                treasury: Fx::from_int(100 * (i64::from(n) + 1)),
                stability: 5,
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(countries).unwrap();
    world
}

fn alarm(_ctx: &mut ApplyCtx<'_>, _payload: &[u8]) -> Result<(), SystemError> {
    Ok(())
}

fn decode_id(input: &mut ByteReader<'_>) -> Result<CountryId, parva_sim::DecodeError> {
    let raw = input.read_u64()?;
    Ok(CountryId::new(
        (raw & 0xFFFF_FFFF) as u32,
        (raw >> 32) as u32,
    ))
}

/// Takes `amount` from a country's treasury, schedules an alarm and says so.
struct Spend {
    country: CountryId,
    amount: i64,
}

impl Command for Spend {
    const KIND: &'static str = "test.spend";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(parva_sim::RowId::to_raw(self.country))
            .write_i64(self.amount);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, parva_sim::DecodeError> {
        Ok(Spend {
            country: decode_id(input)?,
            amount: input.read_i64()?,
        })
    }

    fn validate(&self, view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        let countries = view
            .table::<CountryTable>()
            .ok_or_else(|| Denial::new("spend.unavailable"))?;
        let treasury = countries
            .get_treasury(self.country)
            .ok_or_else(|| Denial::new("spend.unknown_country"))?;
        if treasury < Fx::from_int(self.amount) {
            return Err(
                Denial::new("spend.too_poor").with_param("needed", DenialValue::Int(self.amount))
            );
        }
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let countries = ctx
            .table_mut::<CountryTable>()
            .map_err(|_| Denial::new("spend.unavailable"))?;
        let treasury = countries
            .get_treasury(self.country)
            .ok_or_else(|| Denial::new("spend.unknown_country"))?;
        countries.set_treasury(self.country, treasury - Fx::from_int(self.amount));
        let due = ctx.tick() + 3;
        ctx.schedule_event(due, 0, ALARM, vec![1])
            .map_err(|_| Denial::new("spend.no_alarm"))?;
        ctx.notify(Notification::new("spend.done").param("amount", DenialValue::Int(self.amount)));
        Ok(())
    }
}

/// Rolls a die and stores it: its outcome depends on the random stream.
struct Gamble {
    country: CountryId,
}

impl Command for Gamble {
    const KIND: &'static str = "test.gamble";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(parva_sim::RowId::to_raw(self.country));
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, parva_sim::DecodeError> {
        Ok(Gamble {
            country: decode_id(input)?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let roll = ctx
            .rng(parva_sim::RowId::to_raw(self.country), 1)
            .next_u64();
        let stability = u32::try_from(roll % 1_000_000).unwrap_or(0);
        ctx.table_mut::<CountryTable>()
            .map_err(|_| Denial::new("gamble.unavailable"))?
            .set_stability(self.country, stability);
        Ok(())
    }
}

/// Draws a number and throws it away: random in form, not in outcome. A seed
/// trial could not tell it from a deterministic command.
struct Idle;

impl Command for Idle {
    const KIND: &'static str = "test.idle";

    fn encode(&self, _out: &mut CanonWriter<Vec<u8>>) {}

    fn decode(_input: &mut ByteReader<'_>) -> Result<Self, parva_sim::DecodeError> {
        Ok(Idle)
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let _ = ctx.rng(0, 0).next_u64();
        Ok(())
    }
}

/// Writes, then refuses.
struct Regret {
    country: CountryId,
}

impl Command for Regret {
    const KIND: &'static str = "test.regret";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(parva_sim::RowId::to_raw(self.country));
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, parva_sim::DecodeError> {
        Ok(Regret {
            country: decode_id(input)?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        ctx.table_mut::<CountryTable>()
            .map_err(|_| Denial::new("regret.unavailable"))?
            .set_treasury(self.country, Fx::ZERO);
        Err(Denial::new("regret.changed_my_mind"))
    }
}

fn sim() -> Sim {
    let mut b = SimBuilder::new(Arc::new(DayCalendar)).seed(42);
    b.add_event_handler(EventHandler::new(ALARM, "alarm", Access::new(), alarm))
        .unwrap()
        .register_command::<Spend>()
        .unwrap()
        .register_command::<Gamble>()
        .unwrap()
        .register_command::<Idle>()
        .unwrap()
        .register_command::<Regret>()
        .unwrap();
    b.build(world()).unwrap()
}

fn treasury(sim: &Sim, index: u32) -> Fx {
    sim.world()
        .table::<CountryTable>()
        .unwrap()
        .get_treasury(country(index))
        .unwrap()
}

#[test]
fn a_preview_changes_nothing_in_the_simulation() {
    let mut sim = sim();
    sim.run(2).unwrap();
    let hash = sim.world().hash();
    let bytes = sim.world().canonical_bytes();
    let tick = sim.tick();
    let queued = sim.world().events().len();

    let report = sim
        .preview(
            Issuer(1),
            &Spend {
                country: country(1),
                amount: 50,
            },
        )
        .unwrap();
    assert!(!report.changes.is_empty());

    assert_eq!(sim.world().hash(), hash, "the world hash is the same");
    assert_eq!(sim.world().hash(), sim.world().hash_from_scratch());
    assert_eq!(sim.world().canonical_bytes(), bytes);
    assert_eq!(sim.tick(), tick);
    assert_eq!(sim.world().events().len(), queued);
    assert_eq!(treasury(&sim, 1), Fx::from_int(200));
    assert!(sim.command_log().is_empty(), "nothing was logged");
    assert_eq!(sim.pending_commands(), 0, "nothing was queued");
    assert_eq!(sim.pending_notifications(), 0, "nothing was raised");
    assert_eq!(sim.hash_log().len(), 2);
}

#[test]
fn the_report_lists_the_cells_that_change_and_what_else_the_command_did() {
    let mut sim = sim();
    sim.run(1).unwrap();
    let report = sim
        .preview(
            Issuer(1),
            &Spend {
                country: country(2),
                amount: 70,
            },
        )
        .unwrap();

    let cells: Vec<_> = report
        .changes
        .iter()
        .filter_map(|change| match change {
            Change::Cell(cell) => Some(cell),
            _ => None,
        })
        .collect();
    assert_eq!(cells.len(), 1, "one cell was written");
    assert_eq!(
        (cells[0].table, cells[0].row, cells[0].column),
        ("country", 2, "treasury")
    );
    assert_eq!(cells[0].before, CellValue::Fx(Fx::from_int(300)));
    assert_eq!(cells[0].after, CellValue::Fx(Fx::from_int(230)));
    assert!(
        report.changes.contains(&Change::Events),
        "the queue changed too"
    );
    assert_eq!(report.events_scheduled, 1);
    assert_eq!(report.notifications.len(), 1);
    assert_eq!(report.notifications[0].key, "spend.done");
    assert_eq!(report.notifications[0].tick, 1);
    assert!(!report.random);
    assert!(!report.truncated);
}

#[test]
fn what_a_preview_shows_is_what_the_command_then_does() {
    let mut sim = sim();
    sim.run(1).unwrap();
    let command = Spend {
        country: country(0),
        amount: 25,
    };
    let report = sim.preview(Issuer(1), &command).unwrap();

    let before = sim.snapshot();
    sim.submit(Issuer(1), 0, command).unwrap();
    // Apply the command alone: tick 1's boundary, without the rest of the tick.
    sim.step().unwrap();
    let real = diff(before.as_world(), sim.world(), 1024);
    let real_cells: Vec<_> = real
        .changes
        .iter()
        .filter_map(|change| match change {
            Change::Cell(cell) => Some(cell.clone()),
            _ => None,
        })
        .collect();
    let previewed_cells: Vec<_> = report
        .changes
        .iter()
        .filter_map(|change| match change {
            Change::Cell(cell) => Some(cell.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(real_cells, previewed_cells);
    assert_eq!(
        sim.drain_notifications().items.len(),
        report.notifications.len()
    );
}

#[test]
fn a_command_that_would_be_refused_is_refused_and_leaves_no_trace() {
    let sim = sim();
    let hash = sim.world().hash();

    // From `validate`.
    let denial = sim
        .preview(
            Issuer(1),
            &Spend {
                country: country(0),
                amount: 1_000,
            },
        )
        .unwrap_err();
    assert_eq!(denial.key, "spend.too_poor");
    assert_eq!(
        denial.params,
        vec![("needed".to_owned(), DenialValue::Int(1_000))]
    );

    // From `apply`, after it wrote: the copy is thrown away.
    let denial = sim
        .preview(
            Issuer(1),
            &Regret {
                country: country(0),
            },
        )
        .unwrap_err();
    assert_eq!(denial.key, "regret.changed_my_mind");
    assert_eq!(treasury(&sim, 0), Fx::from_int(100));
    assert_eq!(sim.world().hash(), hash);
}

#[test]
fn a_command_that_draws_random_numbers_is_marked_random() {
    let sim = sim();
    let gamble = sim
        .preview(
            Issuer(1),
            &Gamble {
                country: country(0),
            },
        )
        .unwrap();
    assert!(gamble.random, "the roll is in the outcome");

    // Drawing is what counts, not whether the outcome moved with the seed: this
    // command throws its draw away, so every seed gives the same (empty) outcome.
    let idle = sim.preview(Issuer(1), &Idle).unwrap();
    assert!(idle.random);
    assert!(idle.changes.is_empty());

    let spend = sim
        .preview(
            Issuer(1),
            &Spend {
                country: country(0),
                amount: 1,
            },
        )
        .unwrap();
    assert!(!spend.random);
}

#[test]
fn a_preview_does_not_depend_on_how_it_is_asked() {
    let mut sim = sim();
    sim.run(3).unwrap();
    let command = Spend {
        country: country(1),
        amount: 10,
    };
    let from_sim = sim.preview(Issuer(1), &command).unwrap();
    let env = PreviewEnv::new(sim.clock(), sim.event_handlers(), sim.config());
    let from_snapshot = preview_on(&sim.snapshot(), &env, Issuer(1), &command).unwrap();
    assert_eq!(from_sim, from_snapshot);

    // Previewed twice, the answer is the same.
    assert_eq!(from_sim, sim.preview(Issuer(1), &command).unwrap());
}

#[test]
fn the_limit_truncates_the_report() {
    let sim = sim();
    let command = Spend {
        country: country(0),
        amount: 1,
    };
    let env = PreviewEnv::new(sim.clock(), sim.event_handlers(), sim.config()).with_limit(1);
    let report = preview_on(&sim.snapshot(), &env, Issuer(1), &command).unwrap();
    assert_eq!(report.changes.len(), 1);
    assert!(report.truncated);
}

#[test]
fn a_command_type_the_simulation_does_not_know_cannot_be_previewed() {
    struct Stranger;
    impl Command for Stranger {
        const KIND: &'static str = "test.stranger";
        fn encode(&self, _out: &mut CanonWriter<Vec<u8>>) {}
        fn decode(_input: &mut ByteReader<'_>) -> Result<Self, parva_sim::DecodeError> {
            Ok(Stranger)
        }
        fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
            Ok(())
        }
        fn apply(&self, _ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
            Ok(())
        }
    }
    let denial = sim().preview(Issuer(1), &Stranger).unwrap_err();
    assert_eq!(denial.key, "preview.unregistered_command");
}
