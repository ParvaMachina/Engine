//! The stress world as a game of the engine's command line.

use std::collections::BTreeMap;
use std::sync::Arc;

use parva_ai::{AiGoalTable, AiMemoryTable, Profiles};
use parva_cli::game::{SetupFinding, set_content_ids};
use parva_cli::{BoxError, ContentLayer, DEFAULT_SCENARIO, Game, SimStart};
use parva_content::{ContentCompiler, ContentDb};
use parva_save::TableRegistry;
use parva_sim::ledger::{self, LedgerExternalTable, LedgerLineTable};
use parva_sim::{
    Access, Calendar, CommandRegistry, Date, Day, DayCalendar, EventHandler, Schedule, Sim,
    SimBuilder, SimConfig, SystemSpec, World, ensure_frames, knowledge_system,
};

use crate::ai::{self, VOCABULARY};
use crate::commands::{ClaimProvince, DevelopProvince, SetFocus, remap_issuer};
use crate::content::{self, Tuning};
use crate::economy::{self, GOODS, market_provinces};
use crate::map::{Atlas, StressMap};
use crate::options::{Load, Scenario};
use crate::setup::build_world;
use crate::systems::{self, EVENT_PULSE};
use crate::tables::{
    ActorFrameTable, ActorTable, ArmyTable, CensusFrameTable, CensusTable, CohortTable,
    MarketGoodFrameTable, MarketGoodTable, MarketTable, PopTable, ProvinceFrameTable,
    ProvinceTable, TreasuryTable, WorkplaceTable,
};

/// The year the simulation starts in.
const START_YEAR: i32 = 1400;

/// The stress world: a [`Scenario`] on a map.
///
/// Both are optional so that the commands that build no world (`schema`, `capabilities`,
/// `validate`) need neither.
#[derive(Clone, Debug)]
pub struct StressGame {
    id: String,
    scenario: Option<Scenario>,
    map: Option<Arc<StressMap>>,
}

impl StressGame {
    /// The game of `scenario` on `map`.
    pub fn new(scenario: Option<Scenario>, map: Option<Arc<StressMap>>) -> StressGame {
        StressGame {
            id: scenario
                .as_ref()
                .map_or_else(|| "stress".to_owned(), Scenario::id),
            scenario,
            map,
        }
    }
}

/// Puts the loads that run into a simulation. The event handler and [`SetFocus`] are always
/// registered: a saved world may hold events of the first and replays records of the second.
/// What the optional loads add is registered only with them, and they are part of the game
/// id. `profiles` are those of the `ai` load.
fn configure(
    scenario: &Scenario,
    tuning: Tuning,
    profiles: Option<Profiles>,
    map: Arc<StressMap>,
    seed: u64,
) -> Result<SimBuilder, BoxError> {
    // Built now rather than in the first turn that asks, so that no tick carries it.
    if profiles.is_some() && scenario.runs(Load::Knowledge) && map.news().is_none() {
        return Err("the map has too many regions for a news matrix".into());
    }
    let values = tuning.values;
    let start_day = DayCalendar
        .day_of(Date::new(START_YEAR, 1, 1))
        .unwrap_or(Day(0));
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(SimConfig {
        seed,
        start_day,
        ..SimConfig::default()
    });
    let budget =
        usize::try_from(u64::from(values.route_cache_mib) * 1024 * 1024).unwrap_or(usize::MAX);
    let map_for_economy = Arc::clone(&map);
    builder
        .resource(Arc::new(tuning))?
        .resource(Arc::new(Atlas::new(map, budget)))?;
    if scenario.runs(Load::March) {
        builder.add_system(SystemSpec::decide(
            "march",
            Schedule::every(u64::from(values.march_period_days)).staggered(),
            Access::new().write::<ArmyTable>().resource::<Atlas>(),
            systems::march,
        ))?;
    }
    if scenario.runs(Load::Scatter) {
        builder.add_system(SystemSpec::decide(
            "scatter",
            Schedule::daily(),
            Access::new().write::<ProvinceTable>().resource::<Tuning>(),
            systems::scatter,
        ))?;
    }
    if scenario.runs(Load::Monthly) {
        builder.add_system(SystemSpec::decide(
            "monthly",
            Schedule::monthly(),
            Access::new().write::<CohortTable>(),
            systems::monthly,
        ))?;
    }
    if scenario.runs(Load::Paths) {
        builder.add_system(SystemSpec::decide(
            "routes",
            Schedule::daily(),
            Access::new()
                .write::<ActorTable>()
                .resource::<Atlas>()
                .resource::<Tuning>(),
            systems::routes,
        ))?;
    }
    if scenario.runs(Load::Commands) {
        builder.add_system(SystemSpec::decide(
            "orders",
            Schedule::monthly().staggered(),
            Access::new().read::<ActorTable>().resource::<Atlas>(),
            systems::orders,
        ))?;
    }
    if let Some(profiles) = profiles {
        builder.resource(Arc::new(profiles))?;
        ai::add_systems(
            &mut builder,
            scenario.runs(Load::Knowledge),
            scenario.runs(Load::Economy),
        )?;
        builder
            .register_command::<DevelopProvince>()?
            .register_command::<ClaimProvince>()?;
    }
    if scenario.runs(Load::Economy) {
        economy::add_systems(&mut builder, &map_for_economy)?;
    }
    // After everything that writes the observed columns: a frame holds the end of its tick.
    if scenario.runs(Load::Knowledge) {
        builder
            .add_system(knowledge_system::<ProvinceTable>())?
            .add_system(knowledge_system::<ActorTable>())?;
        if scenario.runs(Load::Economy) {
            builder
                .add_system(knowledge_system::<CensusTable>())?
                .add_system(knowledge_system::<MarketGoodTable>())?;
        }
    }
    builder.add_event_handler(EventHandler::new(
        EVENT_PULSE,
        "pulse",
        Access::new()
            .write::<ProvinceTable>()
            .resource::<Tuning>()
            .schedules(&[EVENT_PULSE]),
        systems::pulse,
    ))?;
    builder.register_command::<SetFocus>()?;
    Ok(builder)
}

/// Gives a world what the optional loads keep in it, where it does not hold it yet.
fn add_load_tables(scenario: &Scenario, world: &mut World) -> Result<(), BoxError> {
    if scenario.runs(Load::Knowledge) {
        ensure_frames::<ProvinceTable>(world)?;
        ensure_frames::<ActorTable>(world)?;
        // A save holds the tables of the loads it was made with, so those of the economy
        // are there for a loaded world as for a new one.
        if scenario.runs(Load::Economy) {
            ensure_frames::<CensusTable>(world)?;
            ensure_frames::<MarketGoodTable>(world)?;
        }
    }
    if scenario.runs(Load::Ai) {
        parva_ai::add_tables(world)?;
    }
    Ok(())
}

impl StressGame {
    fn runs(&self, load: Load) -> bool {
        self.scenario
            .as_ref()
            .is_some_and(|scenario| scenario.runs(load))
    }
}

impl Game for StressGame {
    fn id(&self) -> &str {
        &self.id
    }

    fn version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }

    fn content_compiler(&self) -> Result<ContentCompiler, BoxError> {
        content::compiler()
    }

    fn default_content_layers(&self) -> Vec<ContentLayer> {
        vec![ContentLayer {
            name: "base".to_owned(),
            path: std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("content/base"),
        }]
    }

    fn table_registry(&self) -> Result<TableRegistry, BoxError> {
        let mut registry = TableRegistry::new();
        registry
            .register::<ProvinceTable>()?
            .register::<ActorTable>()?
            .register::<ArmyTable>()?
            .register::<CohortTable>()?;
        // The profile says how many provinces and actors a world has, and their
        // frames take many times the memory of the rows: a save with another
        // number is refused before its rows are read.
        if let Some(scenario) = &self.scenario {
            let shape = scenario.shape();
            registry
                .set_row_count("province", u64::from(shape.provinces))?
                .set_row_count("actor", u64::from(shape.actors))?;
        }
        // A pulse names a province row, and province rows never move.
        registry.declare_plain_events(&[EVENT_PULSE.0]);
        let mut commands = CommandRegistry::new();
        commands.register::<SetFocus>()?;
        if self.runs(Load::Ai) {
            commands.register::<DevelopProvince>()?;
            commands.register::<ClaimProvince>()?;
            registry
                .register::<AiGoalTable>()?
                .register::<AiMemoryTable>()?
                .declare_row_refs(&parva_ai::row_ref_columns())?;
            for (table, column, kind, _) in VOCABULARY.content_columns() {
                registry.declare_content_ref(table, column, kind)?;
            }
        }
        if self.runs(Load::Economy) {
            registry
                .register::<MarketTable>()?
                .register::<MarketGoodTable>()?
                .register::<PopTable>()?
                .register::<WorkplaceTable>()?
                .register::<CensusTable>()?
                .register::<TreasuryTable>()?
                .register::<LedgerExternalTable>()?
                .register::<LedgerLineTable>()?
                .declare_row_refs(&ledger::row_ref_columns())?;
            // The rows of these tables are reached by number.
            if let Some(scenario) = &self.scenario {
                let shape = scenario.shape();
                registry
                    .set_row_count("census", u64::from(shape.provinces))?
                    .set_row_count("treasury", u64::from(shape.actors))?;
            }
            if let Some(map) = &self.map {
                let markets = market_provinces(map).len() as u64;
                registry
                    .set_row_count("market", markets)?
                    .set_row_count("market_good", markets * GOODS as u64)?;
            }
        }
        if self.runs(Load::Knowledge) {
            registry
                .register::<ProvinceFrameTable>()?
                .register::<ActorFrameTable>()?;
            if self.runs(Load::Economy) {
                registry
                    .register::<CensusFrameTable>()?
                    .register::<MarketGoodFrameTable>()?;
            }
        }
        registry.declare_command_payloads(&commands, remap_issuer)?;
        Ok(registry)
    }

    fn content_registry(&self, content: &ContentDb) -> Result<TableRegistry, BoxError> {
        let mut registry = self.table_registry()?;
        set_content_ids(&mut registry, content)?;
        // The goals and actions are the game's vocabulary, not content: their names are
        // what a save maps the indices by.
        if self.runs(Load::Ai) {
            for (_, _, kind, ids) in VOCABULARY.content_columns() {
                registry.set_content_ids(kind, ids, BTreeMap::new())?;
            }
        }
        Ok(registry)
    }

    fn map_fingerprint(&self) -> [u8; 32] {
        self.map.as_ref().map_or([0; 32], |map| map.fingerprint())
    }

    fn check_setup(&self, content: &ContentDb) -> Vec<SetupFinding> {
        let tuning = Tuning::read(content).map(drop);
        let profiles = content::profiles(content).map(drop);
        [tuning, profiles]
            .into_iter()
            .filter_map(Result::err)
            .map(|error| SetupFinding::new(error.to_string()))
            .collect()
    }

    fn build_sim(
        &self,
        content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError> {
        let scenario = self
            .scenario
            .as_ref()
            .ok_or("this command builds a world: pass --profile s1k|s5k|s10k|s30k")?;
        let map = self.map.clone().ok_or(
            "this command builds a world: pass --map <file.pmap> \
             (make one with `parva gen-map --provinces N -o <file.pmap>`)",
        )?;
        let tuning = Tuning::read(content)?;
        let profiles = scenario
            .runs(Load::Ai)
            .then(|| content::profiles(content))
            .transpose()?;
        let mut world = match start {
            SimStart::New { scenario: name } => {
                if name != DEFAULT_SCENARIO {
                    return Err(format!(
                        "unknown scenario `{name}` (the stress world has `{DEFAULT_SCENARIO}`)"
                    )
                    .into());
                }
                build_world(
                    &map,
                    scenario.shape(),
                    tuning.values.pulse_horizon_days,
                    seed,
                )?
            }
            SimStart::Loaded { world } => world,
        };
        add_load_tables(scenario, &mut world)?;
        Ok(configure(scenario, tuning, profiles, map, seed)?.build(world)?)
    }
}
