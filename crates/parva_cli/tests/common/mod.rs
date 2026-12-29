//! A small game for the command line tests: two tables, an income system, a
//! command, optional glitch, content kinds and saves.

#![allow(dead_code, missing_docs)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use parva_cli::game::SetupFinding;
use parva_cli::{BoxError, ContentLayer, Game, SimStart};
use parva_content::events::TriggerDef;
use parva_content::types::{EffectDef, TextKey};
use parva_content::{ContentCompiler, ContentDb, KindRegistry};
use parva_rules::Schema;
use parva_save::TableRegistry;
use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Command, ContentSwap, DayCalendar, DecideCtx,
    DecodeError, Denial, DenialValue, Effect, EffectSink, EventHandler, EventKind, Fx, Issuer,
    Reflect, Resource, RowId, Schedule, Sim, SimConfig, Snapshot, SystemError, SystemSpec, Table,
    Verifiable, WorkBudget, World,
};
use schemars::JsonSchema;
use serde::Deserialize;

/// The highest income the test game's setup check accepts.
pub const MAX_INCOME: i64 = 1_000;
pub const GLITCH_TICK: u64 = 40;
pub const PANIC_TICK: u64 = 40;
/// The rows of [`TestGame::crowd`], each decided for every tick.
pub const CROWD: u32 = 20_000;
/// The panics [`TestGame::bad_row`] raised on a worker thread.
pub static WORKER_PANICS: AtomicU32 = AtomicU32::new(0);
/// Bytes [`TestGame::leak`] loses every tick.
const LEAK_BYTES: usize = 2 << 10;
/// The tick from which the broken cache of [`TestGame::broken_cache`] is wrong.
pub const CACHE_TICK: u64 = 20;
const PING: EventKind = EventKind(40);

#[derive(Table)]
#[table(name = "region", id = RegionId, kind = Static)]
pub struct Region {
    pub income: Fx,
    pub wealth: Fx,
    pub open: bool,
}

/// Only in [`TestGame::crowd`].
#[derive(Table)]
#[table(name = "resident", id = ResidentId, kind = Static)]
pub struct Resident {
    pub age: u32,
}

/// Only in [`TestGame::own_engine`]: a table with the name of the counters.
#[derive(Table)]
#[table(name = "engine", id = OwnEngineId, kind = Static)]
pub struct OwnEngine {
    pub power: u32,
}

#[derive(Table)]
#[table(name = "ledger", id = LedgerId, kind = Static)]
pub struct Ledger {
    pub grants: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegionDef {
    pub income: i64,
    pub open: bool,
}

/// Only in [`TestGame::scoped`]: a definition with a text key and rules.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LabelDef {
    /// The text shown.
    pub title: TextKey,
    /// A rule over the scoped region.
    pub when: Option<TriggerDef>,
    /// Effects on the scoped region.
    pub then: Option<Vec<EffectDef>>,
}

/// What the content tunes: the income of all regions above what the default
/// content has, added to every open region's daily earnings. Zero for the
/// default content, so it changes nothing there; one with `content_alt`.
pub struct Tuning {
    pub extra: i64,
    content: [u8; 32],
}

impl Resource for Tuning {
    const NAME: &'static str = "test.tuning";

    fn fingerprint(&self) -> [u8; 32] {
        self.content
    }
}

/// Total income of the default content.
const DEFAULT_TOTAL_INCOME: i64 = 10;

impl Tuning {
    pub fn of(content: &ContentDb) -> Tuning {
        let total: i64 = content
            .kind("region")
            .map(|kind| {
                kind.iter()
                    .filter_map(|definition| definition.parse::<RegionDef>().ok())
                    .map(|def| def.income)
                    .sum()
            })
            .unwrap_or(DEFAULT_TOTAL_INCOME);
        Tuning {
            extra: total - DEFAULT_TOTAL_INCOME,
            content: *content.fingerprint().as_bytes(),
        }
    }
}

pub fn ledger_id() -> LedgerId {
    LedgerId::new(0, 0)
}

pub fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// The test game. With `glitch`, one extra system changes the ledger at
/// [`GLITCH_TICK`]: a build that behaves differently from the reference one.
///
/// With `panic`, another system panics at [`PANIC_TICK`]. The scenario `explode`
/// panics while the game builds its world.
#[derive(Clone, Copy, Debug, Default)]
pub struct TestGame {
    pub glitch: bool,
    pub panic: bool,
    /// `bind_content` panics: a game whose content binding is broken.
    pub bind_panic: bool,
    /// The rules have the scope `region`, and content has the kind `label`.
    pub scoped: bool,
    /// A system schedules events without declaring it.
    pub undeclared: bool,
    /// A registered cache is wrong from [`CACHE_TICK`] on.
    pub broken_cache: bool,
    /// The saves declare the content kind `region`, so they carry its ids.
    pub tracked: bool,
    /// A system asks for a gift every day, and the command log keeps one record.
    pub bounded_log: bool,
    /// A system leaks memory every day; the state does not know of it.
    pub leak: bool,
    /// A row system panics for one region every day, and the build is not
    /// strict: the run goes on. Its work goes to the worker threads even when
    /// it is little.
    pub bad_row: bool,
    /// The build with [`bad_row`](Self::bad_row) is strict after all: the first
    /// failed row stops the run.
    pub strict_rows: bool,
    /// Two row systems: one over [`CROWD`] residents every tick, and one over
    /// the regions that runs in tick 0 and not again for a long while.
    pub crowd: bool,
    /// A row system over the regions that runs every day: one row cuts its
    /// work short, another asks for a gift that is refused.
    pub busy: bool,
    /// The game has a table of its own called `engine`.
    pub own_engine: bool,
}

pub struct Gift {
    pub region: u32,
    pub amount: i64,
}

impl Command for Gift {
    const KIND: &'static str = "test.gift";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u32(self.region).write_i64(self.amount);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Gift {
            region: input.read_u32()?,
            amount: input.read_i64()?,
        })
    }

    fn validate(&self, view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        let regions = view
            .table::<RegionTable>()
            .ok_or_else(|| Denial::new("test.no_region_table"))?;
        if !regions.contains(RegionId::new(self.region, 0)) {
            return Err(Denial::new("gift.no_such_region"));
        }
        if self.amount <= 0 {
            return Err(Denial::new("gift.not_positive"));
        }
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let access = |error: parva_sim::TableAccessError| {
            Denial::new("test.access").with_param("error", DenialValue::Text(error.to_string()))
        };
        let id = RegionId::new(self.region, 0);
        let regions = ctx.table_mut::<RegionTable>().map_err(access)?;
        let wealth = regions
            .get_wealth(id)
            .ok_or_else(|| Denial::new("gift.no_such_region"))?;
        regions.set_wealth(id, wealth + Fx::from_int(self.amount));
        let ledgers = ctx.table_mut::<LedgerTable>().map_err(access)?;
        let grants = ledgers.get_grants(ledger_id()).unwrap_or(0);
        ledgers.set_grants(ledger_id(), grants + 1);
        Ok(())
    }
}

struct AddWealth {
    region: RegionId,
    amount: Fx,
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

fn earn(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let regions = ctx.table::<RegionTable>()?;
    let extra = Fx::from_int(ctx.resource::<Tuning>()?.extra);
    for id in regions.ids() {
        if regions.get_open(id) != Some(true) {
            continue;
        }
        let income = regions.get_income(id).unwrap_or(Fx::ZERO);
        let luck = Fx::from_int(i64::try_from(ctx.rng(id.to_raw(), 1).next_below(3)).unwrap());
        out.emit(
            id.to_raw(),
            AddWealth {
                region: id,
                amount: income + luck + extra,
            },
        );
    }
    Ok(())
}

fn glitch(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if ctx.tick() == GLITCH_TICK {
        let ledgers = ctx.table_mut::<LedgerTable>()?;
        let grants = ledgers.get_grants(ledger_id()).unwrap_or(0);
        ledgers.set_grants(ledger_id(), grants + 1_000);
    }
    Ok(())
}

fn explode(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    assert!(ctx.tick() != PANIC_TICK, "the test game blew up");
    Ok(())
}

fn ask(_ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    out.command(
        Issuer(3),
        Gift {
            region: 0,
            amount: 1,
        },
    );
    Ok(())
}

fn bad_row(
    _ctx: &DecideCtx<'_>,
    row: u32,
    _work: &mut WorkBudget,
    _out: &mut EffectSink,
) -> Result<(), SystemError> {
    if row != 1 {
        return Ok(());
    }
    let on_worker = std::thread::current()
        .name()
        .is_some_and(|name| name.starts_with(parva_sim::WORKER_THREAD_PREFIX));
    if on_worker {
        WORKER_PANICS.fetch_add(1, Ordering::SeqCst);
    }
    panic!("the test game has a bad row");
}

fn busy_row(
    _ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    if row == 0 {
        work.truncate();
    }
    if row == 1 {
        out.command(
            Issuer(4),
            Gift {
                region: 0,
                amount: 0,
            },
        );
    }
    Ok(())
}

fn idle_row(
    _ctx: &DecideCtx<'_>,
    _row: u32,
    _work: &mut WorkBudget,
    _out: &mut EffectSink,
) -> Result<(), SystemError> {
    Ok(())
}

fn leak(_ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    // Written, so that the pages are resident.
    std::hint::black_box(Box::leak(vec![1u8; LEAK_BYTES].into_boxed_slice()));
    Ok(())
}

fn plan_ping(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let due = ctx.tick() + 2;
    ctx.schedule_event(due, 0, PING, Vec::new())?;
    Ok(())
}

fn ping(_ctx: &mut ApplyCtx<'_>, _payload: &[u8]) -> Result<(), SystemError> {
    Ok(())
}

fn goes_wrong(world: &World) -> Result<(), String> {
    if world.tick() >= CACHE_TICK {
        Err(format!("holds the value of tick {CACHE_TICK}"))
    } else {
        Ok(())
    }
}

fn rules_schema() -> Schema {
    Schema::new(&[RegionTable::table_meta(), LedgerTable::table_meta()]).unwrap()
}

impl TestGame {
    fn world(&self, content: &ContentDb, scenario: &str) -> Result<World, BoxError> {
        let start_wealth = match scenario {
            "default" => Fx::ZERO,
            "rich" => Fx::from_int(100),
            "tweaked" => Fx::ZERO,
            "explode" => panic!("the test game cannot build this scenario"),
            other => return Err(format!("unknown scenario `{other}`").into()),
        };
        let mut regions = RegionTable::new();
        if let Some(kind) = content.kind("region") {
            for definition in kind.iter() {
                let def: RegionDef = definition.parse()?;
                regions
                    .insert(Region {
                        income: Fx::from_int(def.income),
                        wealth: start_wealth,
                        open: def.open,
                    })
                    .ok_or("the region table is full")?;
            }
        }
        let mut ledgers = LedgerTable::new();
        // The scenario `tweaked` differs from `default` in this one cell.
        let grants = u32::from(scenario == "tweaked");
        ledgers
            .insert(Ledger { grants })
            .ok_or("the ledger table is full")?;
        let mut world = World::new();
        world.insert(regions)?;
        world.insert(ledgers)?;
        if self.crowd {
            let mut residents = ResidentTable::new();
            for age in 0..CROWD {
                residents
                    .insert(Resident { age })
                    .ok_or("the resident table is full")?;
            }
            world.insert(residents)?;
        }
        if self.own_engine {
            let mut engines = OwnEngineTable::new();
            engines
                .insert(OwnEngine { power: 7 })
                .ok_or("the engine table is full")?;
            world.insert(engines)?;
        }
        Ok(world)
    }
}

impl Game for TestGame {
    fn id(&self) -> &str {
        "test-game"
    }

    fn version(&self) -> &str {
        "0.1.0"
    }

    fn content_compiler(&self) -> Result<ContentCompiler, BoxError> {
        let mut kinds = KindRegistry::new().register::<RegionDef>("region")?;
        let mut rules = rules_schema();
        if self.scoped {
            kinds = kinds.register::<LabelDef>("label")?;
            rules = rules.with_scope("region", "region")?;
        }
        Ok(ContentCompiler::new(kinds, rules)?)
    }

    fn default_content_layers(&self) -> Vec<ContentLayer> {
        vec![ContentLayer {
            name: "base".to_owned(),
            path: fixtures().join("content"),
        }]
    }

    fn table_registry(&self) -> Result<TableRegistry, BoxError> {
        let mut registry = TableRegistry::new();
        registry
            .register::<RegionTable>()?
            .register::<LedgerTable>()?;
        if self.tracked {
            registry.declare_content_kind("region")?;
        }
        if self.crowd {
            registry.register::<ResidentTable>()?;
        }
        if self.own_engine {
            registry.register::<OwnEngineTable>()?;
        }
        Ok(registry)
    }

    fn map_fingerprint(&self) -> [u8; 32] {
        [9; 32]
    }

    fn check_setup(&self, content: &ContentDb) -> Vec<SetupFinding> {
        let Some(regions) = content.kind("region") else {
            return Vec::new();
        };
        regions
            .iter()
            .filter_map(|definition| {
                let def: RegionDef = definition.parse().ok()?;
                (def.income > MAX_INCOME).then(|| {
                    SetupFinding::new(format!(
                        "region `{}` has an income of {}, above {MAX_INCOME}",
                        definition.id(),
                        def.income
                    ))
                    .at(definition.origin().cloned())
                    .with_help("lower the income")
                })
            })
            .collect()
    }

    fn bind_content(&self, content: &ContentDb) -> Result<ContentSwap, BoxError> {
        assert!(!self.bind_panic, "the test game cannot bind this content");
        Ok(ContentSwap::new(*content.fingerprint().as_bytes())
            .with_resource(Arc::new(Tuning::of(content))))
    }

    fn build_sim(
        &self,
        content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError> {
        let world = match start {
            SimStart::New { scenario } => self.world(content, scenario)?,
            SimStart::Loaded { world } => world,
        };
        let mut builder = parva_sim::SimBuilder::new(Arc::new(DayCalendar)).seed(seed);
        if self.bad_row {
            builder = builder.config(SimConfig {
                seed,
                strict: self.strict_rows,
                ..SimConfig::default()
            });
            builder.add_system(SystemSpec::decide_each::<RegionTable>(
                "bad_row",
                Schedule::daily(),
                Access::new().read::<RegionTable>(),
                1,
                bad_row,
            ))?;
        }
        if self.crowd {
            builder.add_system(SystemSpec::decide_each::<ResidentTable>(
                "census",
                Schedule::daily(),
                Access::new().read::<ResidentTable>(),
                0,
                idle_row,
            ))?;
            builder.add_system(SystemSpec::decide_each::<RegionTable>(
                "council",
                Schedule::every(1_000),
                Access::new().read::<RegionTable>(),
                0,
                idle_row,
            ))?;
        }
        if self.busy {
            builder.add_system(SystemSpec::decide_each::<RegionTable>(
                "busy",
                Schedule::daily(),
                Access::new().read::<RegionTable>(),
                1,
                busy_row,
            ))?;
        }
        builder.resource(Arc::new(Tuning::of(content)))?;
        builder.add_system(SystemSpec::decide(
            "earn",
            Schedule::daily(),
            Access::new().write::<RegionTable>().resource::<Tuning>(),
            earn,
        ))?;
        if self.glitch {
            builder.add_system(SystemSpec::exclusive(
                "glitch",
                Schedule::daily(),
                Access::new().write::<LedgerTable>(),
                glitch,
            ))?;
        }
        if self.panic {
            builder.add_system(SystemSpec::exclusive(
                "explode",
                Schedule::daily(),
                Access::new(),
                explode,
            ))?;
        }
        if self.undeclared {
            builder.add_event_handler(EventHandler::new(PING, "ping", Access::new(), ping))?;
            builder.add_system(SystemSpec::exclusive(
                "plan",
                Schedule::daily(),
                Access::new(),
                plan_ping,
            ))?;
        }
        if self.leak {
            builder.add_system(SystemSpec::exclusive(
                "leak",
                Schedule::daily(),
                Access::new(),
                leak,
            ))?;
        }
        if self.broken_cache {
            builder.add_verifiable(Verifiable::new("test.broken", goes_wrong))?;
        }
        builder.register_command::<Gift>()?;
        if self.bounded_log {
            builder.add_system(SystemSpec::decide(
                "ask",
                Schedule::daily(),
                Access::new(),
                ask,
            ))?;
        }
        let mut sim = builder.build(world)?;
        if self.bounded_log {
            sim.set_command_log_limit(Some(1));
        }
        if self.bad_row {
            sim.set_dispatch_threshold(0);
        }
        Ok(sim)
    }
}
