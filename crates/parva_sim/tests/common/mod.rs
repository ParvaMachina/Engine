//! A small three-table world, its systems, an event handler and a few commands,
//! shared by the tick, command and determinism tests.

#![allow(dead_code)]

use std::sync::Arc;

use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Command, DayCalendar, DecideCtx, DecodeError,
    Denial, DenialValue, Effect, EffectSink, EventHandler, EventKind, Fx, Invariant, Issuer, RowId,
    Schedule, Sim, SimBuilder, Snapshot, SystemError, SystemSpec, Table, World,
};

#[derive(Table)]
#[table(name = "region", id = RegionId, kind = Static)]
pub struct Region {
    pub wealth: Fx,
}

#[derive(Table)]
#[table(name = "agent", id = AgentId, kind = Dynamic)]
pub struct Agent {
    #[relation]
    pub home: RegionId,
    pub gold: Fx,
    pub age: u32,
}

#[derive(Table)]
#[table(name = "ledger", id = LedgerId, kind = Static)]
pub struct Ledger {
    pub collected: u32,
    pub births: u32,
    pub deaths: u32,
}

pub const REGIONS: u32 = 8;
pub const AGENTS: u32 = 50;
pub const PLAGUE: EventKind = EventKind(1);
pub const PLAGUE_PERIOD: u64 = 500;

pub fn ledger_id() -> LedgerId {
    LedgerId::new(0, 0)
}

pub fn agent_from_raw(raw: u64) -> AgentId {
    AgentId::new((raw & 0xFFFF_FFFF) as u32, (raw >> 32) as u32)
}

pub fn region_from_raw(raw: u64) -> RegionId {
    RegionId::new((raw & 0xFFFF_FFFF) as u32, (raw >> 32) as u32)
}

/// Three tables: 8 regions, 50 agents spread over them, one ledger row.
pub fn test_world() -> World {
    let mut regions = RegionTable::new();
    for _ in 0..REGIONS {
        regions.insert(Region { wealth: Fx::ZERO }).unwrap();
    }
    let mut agents = AgentTable::new();
    for n in 0..AGENTS {
        agents
            .insert(Agent {
                home: RegionId::new(n % REGIONS, 0),
                gold: Fx::from_int(10),
                age: n % 40,
            })
            .unwrap();
    }
    let mut ledgers = LedgerTable::new();
    ledgers
        .insert(Ledger {
            collected: 0,
            births: 0,
            deaths: 0,
        })
        .unwrap();
    let mut world = World::new();
    world.insert(regions).unwrap();
    world.insert(agents).unwrap();
    world.insert(ledgers).unwrap();
    world
}

// --- effects -------------------------------------------------------------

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

pub struct Pay {
    pub agent: AgentId,
    pub amount: Fx,
}

impl Effect for Pay {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let agents = ctx.table_mut::<AgentTable>()?;
        if let Some(gold) = agents.get_gold(self.agent) {
            agents.set_gold(self.agent, gold + self.amount);
            let ledgers = ctx.table_mut::<LedgerTable>()?;
            let collected = ledgers.get_collected(ledger_id()).unwrap_or(0);
            ledgers.set_collected(ledger_id(), collected + 1);
        }
        Ok(())
    }
}

// --- systems ---------------------------------------------------------------

/// Daily: every agent earns a random amount for its home region.
pub fn income(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let agents = ctx.table::<AgentTable>()?;
    for id in agents.ids() {
        let Some(home) = agents.get_home(id) else {
            continue;
        };
        let amount = Fx::from_int(i64::try_from(ctx.rng(id.to_raw(), 1).next_below(10)).unwrap());
        out.emit(
            id.to_raw(),
            AddWealth {
                region: home,
                amount,
            },
        );
    }
    Ok(())
}

/// Monthly, staggered by agent slot: each agent pays itself one gold a month.
pub fn tax(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let agents = ctx.table::<AgentTable>()?;
    for id in agents.ids() {
        if ctx.owns(u64::from(id.index())) {
            out.emit(
                id.to_raw(),
                Pay {
                    agent: id,
                    amount: Fx::ONE,
                },
            );
        }
    }
    Ok(())
}

/// Every 30 ticks: everyone gets a month older.
pub fn ageing(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let agents = ctx.table_mut::<AgentTable>()?;
    let ids: Vec<AgentId> = agents.ids().collect();
    for id in ids {
        let age = agents.get_age(id).unwrap_or(0);
        agents.set_age(id, age + 1);
    }
    Ok(())
}

/// Yearly: each region may found new agents.
pub fn census(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let regions: Vec<RegionId> = ctx.table::<RegionTable>()?.ids().collect();
    let mut born = 0u32;
    for region in regions {
        let count = ctx.rng(region.to_raw(), 7).next_below(3);
        let agents = ctx.table_mut::<AgentTable>()?;
        for _ in 0..count {
            if agents
                .insert(Agent {
                    home: region,
                    gold: Fx::ZERO,
                    age: 0,
                })
                .is_some()
            {
                born += 1;
            }
        }
    }
    let ledgers = ctx.table_mut::<LedgerTable>()?;
    let births = ledgers.get_births(ledger_id()).unwrap_or(0);
    ledgers.set_births(ledger_id(), births + born);
    Ok(())
}

/// A system that touches a table it did not declare.
pub fn sneaky(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    ctx.table_mut::<RegionTable>()?;
    Ok(())
}

/// Event handler: a plague kills a share of the agents, then comes again.
pub fn plague(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let severity = ByteReader::new(payload)
        .read_u64()
        .map_err(|e| SystemError::Failed(e.to_string()))?;
    let victims: Vec<AgentId> = {
        let agents = ctx.table::<AgentTable>()?;
        agents
            .ids()
            .filter(|id| ctx.rng(id.to_raw(), 3).chance(severity, 100))
            .collect()
    };
    let agents = ctx.table_mut::<AgentTable>()?;
    for id in &victims {
        agents.remove(*id);
    }
    let ledgers = ctx.table_mut::<LedgerTable>()?;
    let deaths = ledgers.get_deaths(ledger_id()).unwrap_or(0);
    ledgers.set_deaths(ledger_id(), deaths + u32::try_from(victims.len()).unwrap());
    let next = ctx.tick() + PLAGUE_PERIOD;
    ctx.schedule_event(next, 0, PLAGUE, severity.to_le_bytes().to_vec())?;
    Ok(())
}

pub fn gold_is_not_negative(world: &World) -> Result<(), String> {
    let agents = world.table::<AgentTable>().ok_or("no agent table")?;
    for id in agents.ids() {
        if agents.get_gold(id).is_some_and(|gold| gold < Fx::ZERO) {
            return Err(format!("agent {} has negative gold", id.index()));
        }
    }
    Ok(())
}

// --- commands ----------------------------------------------------------------

fn access_denial(error: impl ToString) -> Denial {
    Denial::new("test.access").with_param("error", DenialValue::Text(error.to_string()))
}

/// Gives gold to an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gift {
    pub agent: AgentId,
    pub amount: Fx,
}

impl Command for Gift {
    const KIND: &'static str = "test.gift";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.agent.to_raw()).write_fx(self.amount);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Gift {
            agent: agent_from_raw(input.read_u64()?),
            amount: input.read_fx()?,
        })
    }

    fn validate(&self, view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        let agents = view
            .table::<AgentTable>()
            .ok_or_else(|| Denial::new("test.no_agent_table"))?;
        if !agents.contains(self.agent) {
            return Err(Denial::new("gift.no_such_agent")
                .with_param("agent", DenialValue::Id(self.agent.to_raw())));
        }
        if self.amount <= Fx::ZERO {
            return Err(Denial::new("gift.not_positive")
                .with_param("amount", DenialValue::Fx(self.amount))
                .with_cause(Denial::new("gift.amount_rule")));
        }
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let agents = ctx.table_mut::<AgentTable>().map_err(access_denial)?;
        let gold = agents
            .get_gold(self.agent)
            .ok_or_else(|| Denial::new("gift.no_such_agent"))?;
        agents.set_gold(self.agent, gold + self.amount);
        Ok(())
    }
}

/// Founds `count` agents in a region.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settle {
    pub region: RegionId,
    pub count: u32,
}

impl Command for Settle {
    const KIND: &'static str = "test.settle";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.region.to_raw()).write_u32(self.count);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Settle {
            region: region_from_raw(input.read_u64()?),
            count: input.read_u32()?,
        })
    }

    fn validate(&self, view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        let regions = view
            .table::<RegionTable>()
            .ok_or_else(|| Denial::new("test.no_region_table"))?;
        if !regions.contains(self.region) {
            return Err(Denial::new("settle.no_such_region"));
        }
        if self.count == 0 || self.count > 5 {
            return Err(Denial::new("settle.bad_count")
                .with_param("count", DenialValue::Int(i64::from(self.count))));
        }
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let agents = ctx.table_mut::<AgentTable>().map_err(access_denial)?;
        for _ in 0..self.count {
            agents
                .insert(Agent {
                    home: self.region,
                    gold: Fx::ZERO,
                    age: 0,
                })
                .ok_or_else(|| Denial::new("settle.table_full"))?;
        }
        Ok(())
    }
}

/// Passes validation, writes, then refuses: the write must not survive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fragile {
    pub agent: AgentId,
}

impl Command for Fragile {
    const KIND: &'static str = "test.fragile";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.agent.to_raw());
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Fragile {
            agent: agent_from_raw(input.read_u64()?),
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let agents = ctx.table_mut::<AgentTable>().map_err(access_denial)?;
        agents.set_gold(self.agent, Fx::from_int(999));
        let ledgers = ctx.table_mut::<LedgerTable>().map_err(access_denial)?;
        ledgers.set_deaths(ledger_id(), 77);
        ctx.schedule_event(ctx.tick() + 1, 0, PLAGUE, 1u64.to_le_bytes().to_vec())
            .map_err(access_denial)?;
        Err(Denial::new("fragile.always"))
    }
}

/// Sets an agent's gold to an absolute value: order-sensitive on purpose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetGold {
    pub agent: AgentId,
    pub amount: Fx,
}

impl Command for SetGold {
    const KIND: &'static str = "test.set_gold";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.agent.to_raw()).write_fx(self.amount);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(SetGold {
            agent: agent_from_raw(input.read_u64()?),
            amount: input.read_fx()?,
        })
    }

    fn validate(&self, view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        let agents = view
            .table::<AgentTable>()
            .ok_or_else(|| Denial::new("test.no_agent_table"))?;
        if !agents.contains(self.agent) {
            return Err(Denial::new("set_gold.no_such_agent"));
        }
        if self.amount < Fx::ZERO {
            return Err(Denial::new("set_gold.negative"));
        }
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let agents = ctx.table_mut::<AgentTable>().map_err(access_denial)?;
        if agents.set_gold(self.agent, self.amount) {
            Ok(())
        } else {
            Err(Denial::new("set_gold.no_such_agent"))
        }
    }
}

/// Draws one random number for a fixed `(entity, purpose)` and stores it in
/// region `slot`'s wealth, so two rolls of one tick can be compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Roll {
    pub slot: u32,
}

pub const ROLL_ENTITY: u64 = 5;
pub const ROLL_PURPOSE: u32 = 1;

fn store_draw(ctx: &mut ApplyCtx<'_>, slot: u32) -> Result<(), SystemError> {
    let draw = ctx.rng(ROLL_ENTITY, ROLL_PURPOSE).next_u64() >> 2;
    let regions = ctx.table_mut::<RegionTable>()?;
    regions.set_wealth(
        RegionId::new(slot, 0),
        Fx::from_raw(i64::try_from(draw).unwrap()),
    );
    Ok(())
}

impl Command for Roll {
    const KIND: &'static str = "test.roll";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u32(self.slot);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Roll {
            slot: input.read_u32()?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        store_draw(ctx, self.slot).map_err(access_denial)
    }
}

pub const ROLL_EVENT: EventKind = EventKind(2);

/// Event handler doing the same draw as [`Roll`]; the payload is the slot.
pub fn roll_event(ctx: &mut ApplyCtx<'_>, payload: &[u8]) -> Result<(), SystemError> {
    let slot = ByteReader::new(payload)
        .read_u32()
        .map_err(|e| SystemError::Failed(e.to_string()))?;
    store_draw(ctx, slot)
}

pub fn wealth_of(sim: &Sim, slot: u32) -> Fx {
    sim.world()
        .table::<RegionTable>()
        .unwrap()
        .get_wealth(RegionId::new(slot, 0))
        .unwrap()
}

/// Says `apply` never refuses, writes 999 gold, and then refuses all the same
/// when `broken`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Promise {
    pub agent: AgentId,
    pub broken: bool,
}

impl Command for Promise {
    const KIND: &'static str = "test.promise";
    const APPLY_NEVER_REFUSES: bool = true;

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.agent.to_raw()).write_bool(self.broken);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Promise {
            agent: agent_from_raw(input.read_u64()?),
            broken: input.read_bool()?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let agents = ctx.table_mut::<AgentTable>().map_err(access_denial)?;
        agents.set_gold(self.agent, Fx::from_int(999));
        if self.broken {
            return Err(Denial::new("promise.broken"));
        }
        Ok(())
    }
}

// --- assembly ------------------------------------------------------------------

/// Registers the full set of test systems, the plague handler, the commands and
/// the gold invariant on a builder.
pub fn full_builder(seed: u64) -> SimBuilder {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(seed);
    builder
        .add_system(SystemSpec::decide(
            "income",
            Schedule::daily(),
            Access::new().read::<AgentTable>().write::<RegionTable>(),
            income,
        ))
        .unwrap()
        .add_system(SystemSpec::decide(
            "tax",
            Schedule::monthly().staggered(),
            Access::new().write::<AgentTable>().write::<LedgerTable>(),
            tax,
        ))
        .unwrap()
        .add_system(SystemSpec::exclusive(
            "ageing",
            Schedule::every(30),
            Access::new().write::<AgentTable>(),
            ageing,
        ))
        .unwrap()
        .add_system(SystemSpec::exclusive(
            "census",
            Schedule::yearly(),
            Access::new()
                .read::<RegionTable>()
                .write::<AgentTable>()
                .write::<LedgerTable>(),
            census,
        ))
        .unwrap()
        .add_event_handler(EventHandler::new(
            PLAGUE,
            "plague",
            Access::new().write::<AgentTable>().write::<LedgerTable>(),
            plague,
        ))
        .unwrap()
        .register_command::<Gift>()
        .unwrap()
        .register_command::<Settle>()
        .unwrap()
        .register_command::<Fragile>()
        .unwrap()
        .register_command::<SetGold>()
        .unwrap()
        .register_command::<Roll>()
        .unwrap()
        .add_event_handler(EventHandler::new(
            ROLL_EVENT,
            "roll_event",
            Access::new().write::<RegionTable>(),
            roll_event,
        ))
        .unwrap()
        .add_invariant(Invariant::new("gold_is_not_negative", gold_is_not_negative))
        .unwrap();
    builder
}

/// A world with the first plague queued.
pub fn world_with_plague() -> World {
    let mut world = test_world();
    world.schedule_event(PLAGUE_PERIOD, 0, PLAGUE, 10u64.to_le_bytes().to_vec());
    world
}

/// The full simulation, ready to run.
pub fn full_sim(seed: u64) -> Sim {
    full_builder(seed).build(world_with_plague()).unwrap()
}

// --- saved parts -------------------------------------------------------------

/// Collects what `Table::visit` reports, the way a save does.
#[derive(Default)]
struct CollectParts {
    columns: Vec<parva_sim::ColumnParts>,
    scalars: Vec<(String, u64)>,
}

impl parva_sim::TableVisitor for CollectParts {
    fn column(&mut self, meta: &parva_sim::ColumnMeta, column: &dyn parva_sim::AnyColumn) {
        let mut cells = Vec::new();
        for chunk in 0..column.chunk_count() {
            column.write_chunk(chunk, &mut cells);
        }
        self.columns.push(parva_sim::ColumnParts {
            name: meta.name.to_owned(),
            chunk_rows: column.chunk_rows() as u32,
            cells,
        });
    }

    fn scalar(&mut self, name: &'static str, value: u64) {
        self.scalars.push((name.to_owned(), value));
    }
}

/// The saved form of `table`: what a save writes and a load hands back.
pub fn parts_of<T: Table>(table: &T) -> parva_sim::TableParts {
    let mut collect = CollectParts::default();
    table.visit(&mut collect);
    let scalar = |name: &str| {
        collect
            .scalars
            .iter()
            .find(|(scalar, _)| scalar == name)
            .map(|(_, value)| u32::try_from(*value).unwrap())
            .unwrap()
    };
    let mut columns = collect.columns.clone().into_iter();
    parva_sim::TableParts {
        generations: columns.next().unwrap(),
        links: columns.next().unwrap(),
        free_head: scalar("$free_head"),
        live: scalar("$live"),
        columns: columns.collect(),
    }
}
