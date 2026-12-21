//! A small three-table game (two static tables, one dynamic with a relation),
//! its systems, an event handler and commands. Tables restore through the
//! derive-generated `Table::restore`.

#![allow(dead_code)]

use std::sync::Arc;

use parva_save::{
    Codec, Container, ContainerKind, Header, Limits, SaveIdentity, SaveOptions, Section,
    TableRegistry, encode_container,
};
use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Command, DayCalendar, DecideCtx, DecodeError,
    Denial, DenialValue, Effect, EffectSink, EventHandler, EventKind, Fx, Invariant, Issuer, RowId,
    Schedule, Sim, SimBuilder, Snapshot, SystemError, SystemSpec, Table, World,
};

#[derive(Table)]
#[table(name = "region", id = RegionId, kind = Static)]
pub struct Region {
    pub wealth: Fx,
    pub flags: u8,
    pub open: bool,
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
pub const SEED: u64 = 0xC0FFEE;

pub fn ledger_id() -> LedgerId {
    LedgerId::new(0, 0)
}

pub fn agent_from_raw(raw: u64) -> AgentId {
    AgentId::new((raw & 0xFFFF_FFFF) as u32, (raw >> 32) as u32)
}

pub fn region_from_raw(raw: u64) -> RegionId {
    RegionId::new((raw & 0xFFFF_FFFF) as u32, (raw >> 32) as u32)
}

pub fn registry() -> TableRegistry {
    let mut registry = TableRegistry::new();
    registry
        .register::<RegionTable>()
        .unwrap()
        .register::<AgentTable>()
        .unwrap()
        .register::<LedgerTable>()
        .unwrap();
    registry
}

pub fn identity() -> SaveIdentity {
    SaveIdentity {
        game_id: "test-game".into(),
        game_version: "0.1.0".into(),
        content_fingerprint: [7; 32],
        map_fingerprint: [9; 32],
    }
}

pub fn options() -> SaveOptions {
    SaveOptions::default()
}

pub fn tiny_limits() -> Limits {
    Limits::default()
}

// --- the world -----------------------------------------------------------------------

pub fn test_world() -> World {
    let mut regions = RegionTable::new();
    for n in 0..REGIONS {
        regions
            .insert(Region {
                wealth: Fx::from_int(i64::from(n)),
                flags: n as u8,
                open: n % 2 == 0,
            })
            .unwrap();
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

pub fn world_with_plague() -> World {
    let mut world = test_world();
    world.schedule_event(PLAGUE_PERIOD, 0, PLAGUE, 10u64.to_le_bytes().to_vec());
    world
}

// --- systems -------------------------------------------------------------------------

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

pub fn ageing(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let agents = ctx.table_mut::<AgentTable>()?;
    let ids: Vec<AgentId> = agents.ids().collect();
    for id in ids {
        let age = agents.get_age(id).unwrap_or(0);
        agents.set_age(id, age + 1);
    }
    Ok(())
}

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

/// A plague kills a share of the agents (freeing slots), then comes again.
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

// --- commands --------------------------------------------------------------------------

fn access_denial(error: impl ToString) -> Denial {
    Denial::new("test.access").with_param("error", DenialValue::Text(error.to_string()))
}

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
            return Err(Denial::new("gift.not_positive"));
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
            return Err(Denial::new("settle.bad_count"));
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

// --- assembly ------------------------------------------------------------------------------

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
        .register_command::<SetGold>()
        .unwrap()
        .add_invariant(Invariant::new("gold_is_not_negative", gold_is_not_negative))
        .unwrap();
    builder
}

pub fn full_sim(seed: u64) -> Sim {
    full_builder(seed).build(world_with_plague()).unwrap()
}

/// A simulation built around `world` (as loaded), with the same systems.
pub fn sim_around(world: World, seed: u64) -> Sim {
    full_builder(seed).build(world).unwrap()
}

/// Runs a scripted year-and-a-half with commands so that agents die, slots are
/// recycled and the plague keeps rescheduling itself.
pub fn run_script(sim: &mut Sim, from: u64, to: u64) {
    for tick in from..to {
        if tick % 37 == 5 {
            let agent = AgentId::new((tick % 20) as u32, 0);
            let _ = sim.submit(
                Issuer(1),
                tick + 1,
                Gift {
                    agent,
                    amount: Fx::from_int(3),
                },
            );
        }
        if tick % 91 == 7 {
            let _ = sim.submit(
                Issuer(2),
                tick + 1,
                Settle {
                    region: RegionId::new((tick % u64::from(REGIONS)) as u32, 0),
                    count: 3,
                },
            );
        }
        sim.step().unwrap();
    }
}

// --- helpers for the byte-level tests ----------------------------------------------------

/// A scratch directory removed on drop.
pub struct TempDir(pub std::path::PathBuf);

impl TempDir {
    pub fn new(name: &str) -> TempDir {
        let path = std::env::temp_dir().join(format!("parva_save_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    pub fn path(&self, file: &str) -> std::path::PathBuf {
        self.0.join(file)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A simulation that has run long enough to have recycled slots, a rescheduled
/// plague and a few commands in its marks.
/// Just after the first plague (tick 500): agents are dead and their slots are free.
pub const AGED_TICK: u64 = 503;

pub fn aged_sim() -> Sim {
    let mut sim = full_sim(SEED);
    run_script(&mut sim, 0, AGED_TICK);
    sim
}

/// The saved bytes of [`aged_sim`] (zstd).
pub fn aged_save() -> Vec<u8> {
    parva_save::encode_sim(&aged_sim(), &identity(), &registry(), &options()).unwrap()
}

/// Reads every section of `bytes`, lets `edit` change them (and the header), and
/// writes a new container whose checksums are valid again: input that is
/// well-formed on the outside and wrong on the inside.
pub fn rewrite_save(bytes: &[u8], edit: impl FnOnce(&mut Vec<Section>, &mut Header)) -> Vec<u8> {
    let limits = Limits::default();
    let container = Container::parse(bytes.to_vec(), ContainerKind::Save, &limits).unwrap();
    let mut header = container.header().clone();
    let mut sections: Vec<Section> = header
        .sections
        .iter()
        .map(|entry| {
            let mut section = Section::new(
                entry.name.clone(),
                Codec::Zstd,
                container.reader().bytes(&entry.name, u64::MAX).unwrap(),
            );
            section.schema_version = entry.schema_version;
            section
        })
        .collect();
    edit(&mut sections, &mut header);
    encode_container(header, sections, &limits).unwrap()
}

/// The section called `name`.
pub fn section_named<'a>(sections: &'a mut [Section], name: &str) -> &'a mut Section {
    sections
        .iter_mut()
        .find(|section| section.name == name)
        .unwrap_or_else(|| panic!("no section {name}"))
}
