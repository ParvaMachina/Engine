//! The stress world as a game of the engine's command line.

use std::sync::Arc;

use parva_cli::game::SetupFinding;
use parva_cli::{BoxError, ContentLayer, DEFAULT_SCENARIO, Game, SimStart};
use parva_content::{ContentCompiler, ContentDb};
use parva_save::TableRegistry;
use parva_sim::{
    Access, Calendar, CommandRegistry, Date, Day, DayCalendar, EventHandler, Schedule, Sim,
    SimBuilder, SimConfig, SystemSpec,
};

use crate::commands::{SetFocus, remap_issuer};
use crate::content::{self, Tuning};
use crate::map::{Atlas, StressMap};
use crate::options::{Load, Scenario};
use crate::setup::build_world;
use crate::systems::{self, EVENT_PULSE};
use crate::tables::{ActorTable, ArmyTable, CohortTable, ProvinceTable};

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

/// Puts the loads that run into a simulation. The event handler and the command are always
/// registered: a saved world may hold events of the first and replays records of the second.
fn configure(
    scenario: &Scenario,
    tuning: Tuning,
    map: Arc<StressMap>,
    seed: u64,
) -> Result<SimBuilder, BoxError> {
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
        // A pulse names a province row, and province rows never move.
        registry.declare_plain_events(&[EVENT_PULSE.0]);
        let mut commands = CommandRegistry::new();
        commands.register::<SetFocus>()?;
        registry.declare_command_payloads(&commands, remap_issuer)?;
        Ok(registry)
    }

    fn map_fingerprint(&self) -> [u8; 32] {
        self.map.as_ref().map_or([0; 32], |map| map.fingerprint())
    }

    fn check_setup(&self, content: &ContentDb) -> Vec<SetupFinding> {
        match Tuning::read(content) {
            Ok(_) => Vec::new(),
            Err(error) => vec![SetupFinding::new(error.to_string())],
        }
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
        let world = match start {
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
        Ok(configure(scenario, tuning, map, seed)?.build(world)?)
    }
}
