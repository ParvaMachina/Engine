//! A small game for host tests: two tables, one income system, one command and
//! optional faults (an error or a panic at a fixed tick).

#![allow(dead_code, missing_docs)]

use std::sync::Arc;

use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Command, DayCalendar, DecideCtx, DecodeError,
    Denial, DenialValue, Effect, EffectSink, Fx, Issuer, RowId, Schedule, Sim, SimBuilder,
    Snapshot, SystemError, SystemSpec, Table, World,
};

#[derive(Table)]
#[table(name = "region", id = RegionId, kind = Static)]
pub struct Region {
    pub wealth: Fx,
    pub open: bool,
}

#[derive(Table)]
#[table(name = "ledger", id = LedgerId, kind = Static)]
pub struct Ledger {
    pub grants: u32,
}

pub const REGIONS: u32 = 16;
pub const FAULT_TICK: u64 = 5;

/// What goes wrong, and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    None,
    /// A system returns an error at [`FAULT_TICK`].
    Error,
    /// A system panics at [`FAULT_TICK`].
    Panic,
}

pub fn ledger_id() -> LedgerId {
    LedgerId::new(0, 0)
}

pub fn test_world() -> World {
    let mut regions = RegionTable::new();
    for n in 0..REGIONS {
        regions
            .insert(Region {
                wealth: Fx::from_int(i64::from(n)),
                open: n % 2 == 0,
            })
            .unwrap();
    }
    let mut ledgers = LedgerTable::new();
    ledgers.insert(Ledger { grants: 0 }).unwrap();
    let mut world = World::new();
    world.insert(regions).unwrap();
    world.insert(ledgers).unwrap();
    world
}

pub struct AddWealth {
    pub region: RegionId,
    pub amount: Fx,
}

impl Effect for AddWealth {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let regions = ctx.table_mut::<RegionTable>()?;
        if let Some(wealth) = regions.get_wealth(self.region) {
            regions.set_wealth(self.region, wealth + self.amount);
        }
        Ok(())
    }
}

pub fn income(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let regions = ctx.table::<RegionTable>()?;
    for id in regions.ids() {
        if regions.get_open(id) != Some(true) {
            continue;
        }
        let amount = Fx::from_int(i64::try_from(ctx.rng(id.to_raw(), 1).next_below(10)).unwrap());
        out.emit(id.to_raw(), AddWealth { region: id, amount });
    }
    Ok(())
}

pub fn fail_at_fault_tick(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if ctx.tick() == FAULT_TICK {
        return Err(SystemError::Failed("scripted failure".to_owned()));
    }
    Ok(())
}

pub fn panic_at_fault_tick(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    assert!(ctx.tick() != FAULT_TICK, "scripted panic");
    Ok(())
}

/// Adds `amount` to an open region's wealth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub region: u32,
    pub amount: i64,
}

fn region_id(index: u32) -> RegionId {
    RegionId::new(index, 0)
}

impl Command for Grant {
    const KIND: &'static str = "test.grant";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u32(self.region).write_i64(self.amount);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Grant {
            region: input.read_u32()?,
            amount: input.read_i64()?,
        })
    }

    fn validate(&self, view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        let regions = view
            .table::<RegionTable>()
            .ok_or_else(|| Denial::new("test.no_region_table"))?;
        let id = region_id(self.region);
        if !regions.contains(id) {
            return Err(Denial::new("grant.no_such_region")
                .with_param("region", DenialValue::Id(id.to_raw())));
        }
        if self.amount <= 0 {
            return Err(Denial::new("grant.not_positive"));
        }
        if regions.get_open(id) != Some(true) {
            return Err(Denial::new("grant.region_closed"));
        }
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let access = |error: parva_sim::TableAccessError| {
            Denial::new("test.access").with_param("error", DenialValue::Text(error.to_string()))
        };
        let id = region_id(self.region);
        let regions = ctx.table_mut::<RegionTable>().map_err(access)?;
        let wealth = regions
            .get_wealth(id)
            .ok_or_else(|| Denial::new("grant.no_such_region"))?;
        regions.set_wealth(id, wealth + Fx::from_int(self.amount));
        let ledgers = ctx.table_mut::<LedgerTable>().map_err(access)?;
        let grants = ledgers.get_grants(ledger_id()).unwrap_or(0);
        ledgers.set_grants(ledger_id(), grants + 1);
        Ok(())
    }
}

pub fn builder(seed: u64, fault: Fault) -> SimBuilder {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(seed);
    builder
        .add_system(SystemSpec::decide(
            "income",
            Schedule::daily(),
            Access::new().write::<RegionTable>(),
            income,
        ))
        .unwrap();
    match fault {
        Fault::None => {}
        Fault::Error => {
            builder
                .add_system(SystemSpec::exclusive(
                    "fail",
                    Schedule::daily(),
                    Access::new(),
                    fail_at_fault_tick,
                ))
                .unwrap();
        }
        Fault::Panic => {
            builder
                .add_system(SystemSpec::exclusive(
                    "boom",
                    Schedule::daily(),
                    Access::new(),
                    panic_at_fault_tick,
                ))
                .unwrap();
        }
    }
    builder.register_command::<Grant>().unwrap();
    builder
}

pub fn sim(seed: u64) -> Sim {
    sim_with(seed, Fault::None)
}

pub fn sim_with(seed: u64, fault: Fault) -> Sim {
    builder(seed, fault).build(test_world()).unwrap()
}

/// The hash a plain, undisturbed run of `ticks` ticks ends at.
pub fn reference_hash(seed: u64, ticks: u64) -> u64 {
    let mut sim = sim(seed);
    sim.run(ticks).unwrap();
    sim.world().hash()
}
