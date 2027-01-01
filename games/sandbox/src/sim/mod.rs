//! The simulation of the sandbox: tables, calendar, systems, commands, AI,
//! events, construction, diplomacy, the economy, the save migration and the game
//! that ties them to the engine's command line.
//!
//! The economy is [`econ`]: what is made, bought, paid and levied, market by
//! market, once a quarter.
//!
//! [`SandboxGame`] implements [`parva_cli::Game`], so the same code runs under
//! `sandbox run --headless`, in the tests, and (later) in the windowed client.
//! [`assemble`] is the one place a simulation is put together; a test that needs
//! to change it (say, to inject a fault for `bisect`) takes the builder from it.
//!
//! The computer's countries are driven by [`parva_ai`] ([`ai`]): what each
//! knows is [`knowledge`], and how eagerly it does what is its `ai_profile`.
//!
//! Fractions are `Fx` everywhere in here: float arithmetic is denied for the
//! module, as the world hash must be the same on every platform.

#![deny(clippy::float_arithmetic)]

use parva_ai::{AiGoalTable, AiMemoryTable, Profiles};
use parva_cli::game::{SetupFinding, set_content_ids};
use parva_cli::{BoxError, ContentLayer, Game, SimStart};
use parva_content::{ContentCompiler, ContentDb};
use parva_det::Fx;
use parva_rules::ExplainNode;
use parva_rules::event::EventRuntime;
use parva_save::{MigrationStep, SaveError, TableRegistry};
use parva_sim::ledger::{self, LedgerExternalTable, LedgerLineTable};
use parva_sim::{
    Access, ContentSwap, CooldownTable, EventHistoryTable, FRAME_COUNT, GroupMemberTable,
    GroupTable, PendingChoiceTable, ProcessTable, Schedule, Sim, SimBuilder, SimConfig, Snapshot,
    SystemSpec, TemplateOriginTable, World, cooldown_sweep, ensure_frames, history_systems,
    knowledge_system, register_processes,
};
use std::collections::BTreeMap;
use std::sync::Arc;

pub mod ai;
pub mod calendar;
pub mod commands;
pub mod construction;
pub mod content;
pub mod diplomacy;
pub mod econ;
pub mod events;
pub mod knowledge;
pub mod map;
pub mod migration;
pub mod resources;
pub mod setup;
pub mod systems;
pub mod tables;
pub mod view;

use content::Runtime;
use econ::markets::MarketMap;
use econ::setup::Definitions;
use econ::tables::{
    CohortTable, MarketGoodFrameTable, MarketGoodTable, MarketTable, WorkplaceTable,
};
use map::MapRoutes;
use tables::{
    ArmyTable, CountryFrameTable, CountryTable, OpinionTable, ProvinceFrameTable, ProvinceId,
    ProvinceTable,
};

/// [`tables::Province::kind`] of a land province.
pub const KIND_LAND: u8 = 0;
/// [`tables::Province::kind`] of a water province.
pub const KIND_WATER: u8 = 1;
/// [`tables::Province::kind`] of an impassable province.
pub const KIND_IMPASSABLE: u8 = 2;

/// Highest tax rate a country may set.
pub const MAX_TAX_RATE: Fx = Fx::from_ratio(6, 10);
/// Stability is a percentage.
pub const MAX_STABILITY: Fx = Fx::from_int(100);
/// A province cannot be developed past this.
pub const MAX_DEVELOPMENT: Fx = Fx::from_int(15);
/// The most gold, in credit or in debt, a content event can leave a treasury
/// with: far below what an account holds, so that the postings of later ticks
/// still fit.
pub const MAX_TREASURY: Fx = Fx::from_int(1_000_000_000_000);
/// The most people, in thousands, a content event can put in a province.
pub const MAX_PROVINCE_POPULATION: Fx = Fx::from_int(1_000_000_000);
/// Stability of a country at the start.
pub const START_STABILITY: Fx = Fx::from_int(60);
/// Stability a country settles at with the neutral tax rate, in peace and in credit.
pub const BASE_STABILITY: Fx = Fx::from_int(60);
/// The tax rate that neither raises nor lowers the stability target.
pub const TAX_RATE_NEUTRAL: Fx = Fx::from_ratio(2, 10);
/// Stability target points lost per whole point of tax rate above neutral.
pub const STABILITY_PER_TAX_POINT: Fx = Fx::from_int(150);
/// Share of the way to its target that stability moves in a month.
pub const STABILITY_SMOOTHING: Fx = Fx::from_ratio(2, 10);
/// Stability target points a war costs.
pub const WAR_STABILITY_COST: Fx = Fx::from_int(15);
/// Stability target points a negative treasury costs.
pub const TREASURY_DEBT_STABILITY_COST: Fx = Fx::from_int(20);
/// Stability the aggressor loses on the day it declares war.
pub const WAR_DECLARATION_STABILITY_COST: Fx = Fx::from_int(5);
/// Share of the tax base a month's collection yields at a tax rate of one.
pub const MONTHLY_TAX_FACTOR: Fx = Fx::from_ratio(1, 2);
/// Monthly upkeep of an army, per point of strength.
pub const UPKEEP_PER_STRENGTH: Fx = Fx::from_ratio(4, 100);
/// Development a province gains in a month at full stability.
pub const GROWTH_PER_MONTH: Fx = Fx::from_ratio(2, 100);
/// Strength an army cannot grow past.
pub const ARMY_MAX_STRENGTH: Fx = Fx::from_int(100);
/// Strength a paid army recovers in a month.
pub const ARMY_RECOVERY: Fx = Fx::from_int(2);
/// Strength an unpaid army loses in a month.
pub const ARMY_DEBT_LOSS: Fx = Fx::from_int(3);
/// Share of the enemy's strength an army loses in a day of battle.
pub const BATTLE_ATTRITION: Fx = Fx::from_ratio(3, 100);
/// Days a province must be besieged before it falls.
pub const SIEGE_DAYS: u32 = 30;
/// The shortest a war lasts, in days.
pub const WAR_MIN_DAYS: u64 = 240;
/// A war lasts this many days longer than the minimum at most.
pub const WAR_SPREAD_DAYS: u64 = 360;
/// Days after a peace before either country may be drawn into a new war.
pub const TRUCE_DAYS: u64 = 1095;

/// Gold a construction costs.
pub const BUILD_COST: Fx = Fx::from_int(60);
/// Work a construction takes.
pub const BUILD_WORK: Fx = Fx::from_int(100);
/// Work a country does in a day at the normal construction speed: a construction
/// then takes 200 days.
pub const BUILD_WORK_PER_DAY: Fx = Fx::from_ratio(5, 10);
/// Development a finished construction adds to its province.
pub const BUILD_DEVELOPMENT_GAIN: Fx = Fx::from_int(1);
/// Days after a construction before the province may be developed again.
pub const BUILD_COOLDOWN_DAYS: u64 = 730;
/// The `kind` of a construction in the `process` table.
pub const PROCESS_BUILD: u32 = 1;
/// The cooldown key of a province that was just developed.
pub const COOLDOWN_BUILD: u32 = 1;

/// Gold an investment in a workplace costs.
pub const INVEST_COST: Fx = Fx::from_int(40);
/// Room for workers an investment adds to a workplace per point of development
/// of its province, in thousands.
pub const INVEST_POSTS_PER_DEVELOPMENT: Fx = Fx::from_int(1_500);
/// Room for workers per point of development of its province past which a
/// workplace takes no more investment, in thousands.
pub const MAX_POSTS_PER_DEVELOPMENT: Fx = Fx::from_int(18_000);
/// Days after an investment before the workplace takes another.
pub const INVEST_COOLDOWN_DAYS: u64 = 730;
/// The `kind` of an investment in the `process` table.
pub const PROCESS_INVEST: u32 = 2;
/// The cooldown key of a workplace that was just invested in.
pub const COOLDOWN_INVEST: u32 = 2;

/// The best opinion a country can have of another.
pub const MAX_OPINION: Fx = Fx::from_int(100);
/// The worst opinion a country can have of another.
pub const MIN_OPINION: Fx = Fx::from_int(-100);
/// The opinion a country drifts to of a neighbour it is at peace with.
pub const NEIGHBOUR_OPINION: Fx = Fx::from_int(20);
/// How far an opinion drifts in a month.
pub const OPINION_DRIFT: Fx = Fx::from_int(1);
/// What a declaration of war costs the aggressor in its target's eyes.
pub const DECLARATION_OPINION_TARGET: Fx = Fx::from_int(-50);
/// What a declaration of war costs the target in the aggressor's eyes.
pub const DECLARATION_OPINION_AGGRESSOR: Fx = Fx::from_int(-25);
/// What taking a province costs the taker in the eyes of who lost it.
pub const CAPTURE_OPINION: Fx = Fx::from_int(-5);

/// Puts a simulation together: the world (new, or the loaded one), the resources
/// (the compiled content and events, and the map's routes), the systems, the
/// event handlers, the commands and the invariants.
///
/// Returns the builder and the world instead of a finished [`Sim`], so that a
/// caller can still add to it. [`SandboxGame::build_sim`] finishes it.
///
/// # Errors
///
/// Fails when the content cannot drive the simulation, the scenario is unknown,
/// or the simulation cannot be assembled. A loaded world comes from the save
/// loader, which has already followed its content indices to those of
/// `content`; what it names by key, its countries, is checked here
/// ([`SaveError::MissingContentId`]).
pub fn assemble(
    content: &ContentDb,
    seed: u64,
    start: SimStart<'_>,
) -> Result<(SimBuilder, World), BoxError> {
    let builder = configure(content, seed)?;
    let world = match start {
        SimStart::New { scenario } => setup::build_world(content, scenario)?,
        SimStart::Loaded { mut world } => {
            check_countries(content, &world)?;
            events::check_m1_events(content, &world)?;
            complete_loaded(content, &mut world)?;
            world
        }
    };
    Ok((builder, world))
}

/// What a save of an earlier build does not hold: the economy (of before M4a),
/// the summaries of its armies and the frames of the observed tables, filled
/// with the state it loads with. A save that has them is left as it is, but for
/// the rows of the markets' goods, which follow the order of the content.
fn complete_loaded(content: &ContentDb, world: &mut World) -> Result<(), BoxError> {
    let definitions = Definitions::read(content)?;
    let without_economy = econ::setup::is_unpopulated(world);
    if without_economy {
        econ::setup::populate(world, &definitions)?;
    } else {
        econ::setup::align_goods(world, &definitions)?;
    }
    systems::summarise_world(world);
    ensure_frames::<ProvinceTable>(world)?;
    ensure_frames::<CountryTable>(world)?;
    ensure_frames::<MarketGoodTable>(world)?;
    if without_economy {
        frame_population(world);
    }
    parva_ai::add_tables(world)?;
    Ok(())
}

/// Puts the population of today into every frame of the provinces: a save of
/// before the economy kept none, so its news of it look fresher than they are.
fn frame_population(world: &mut World) {
    let Some(provinces) = world.table::<ProvinceTable>() else {
        return;
    };
    let population: Vec<Fx> = (0..provinces.slot_count())
        .map(|row| {
            u32::try_from(row)
                .ok()
                .and_then(|row| provinces.get_population(ProvinceId::new(row, 0)))
                .unwrap_or_default()
        })
        .collect();
    let Some(frames) = world.table_mut::<ProvinceFrameTable>() else {
        return;
    };
    let ids: Vec<_> = frames.ids().collect();
    let stride = ids.len() / FRAME_COUNT as usize;
    for (at, id) in ids.into_iter().enumerate() {
        if frames.get_recorded(id) == Some(true)
            && let Some(value) = at.checked_rem(stride).and_then(|row| population.get(row))
        {
            frames.set_population(id, *value);
        }
    }
}

/// The AI profiles of `content`.
///
/// # Errors
///
/// Fails when an expression of a profile reads a scope nothing is bound to where
/// it stands.
fn profiles(content: &ContentDb) -> Result<Profiles, BoxError> {
    Ok(Profiles::compile(
        content,
        &ai::VOCABULARY,
        &content::rules_schema()?,
    )?)
}

/// Every country of a saved world is one the content defines: the rows carry
/// their content id as a tag, not an index a load could follow. And there are no
/// more rows than countries in the content: a country is never removed, and the
/// frames take many times the memory of the slots they are laid out for. (The
/// loader has already refused far too many, [`MAX_COUNTRY_ROWS_READ`].)
fn check_countries(content: &ContentDb, world: &World) -> Result<(), BoxError> {
    let defined = content.kind(content::KIND_COUNTRY);
    let countries = world
        .table::<CountryTable>()
        .ok_or("the loaded world has no country table")?;
    for country in countries.ids() {
        let id = setup::unpack_tag(countries.get_tag(country).unwrap_or(0));
        let found = defined.is_some_and(|kind| kind.iter().any(|def| def.id() == id));
        if !found {
            return Err(Box::new(SaveError::MissingContentId {
                kind: content::KIND_COUNTRY.to_owned(),
                id,
            }));
        }
    }
    let defined = defined.map_or(0, |kind| kind.iter().count());
    if countries.slot_count() > defined {
        return Err(Box::new(SaveError::RowCount {
            table: "country".to_owned(),
            expected: u64::try_from(defined)?,
            actual: u64::try_from(countries.slot_count())?,
        }));
    }
    Ok(())
}

/// Everything of the simulation but its world.
fn configure(content: &ContentDb, seed: u64) -> Result<SimBuilder, BoxError> {
    let runtime = Arc::new(Runtime::build(content)?);
    let events = content::event_runtime(content)?;
    let mut builder = SimBuilder::new(calendar::calendar()).config(SimConfig {
        seed,
        start_day: calendar::start_day(),
        ..SimConfig::default()
    });
    builder
        .resource(runtime)?
        .resource(Arc::new(MapRoutes::new()))?
        .resource(Arc::new(profiles(content)?))?;
    add_systems(&mut builder, &events)?;
    register_processes(&mut builder)?;
    builder.subscribe(construction::completion_handler())?;
    for handler in events::handlers() {
        builder.add_event_handler(handler)?;
    }
    builder
        .register_command::<commands::SetTaxRate>()?
        .register_command::<commands::MoveArmy>()?
        .register_command::<commands::DeclareWar>()?
        .register_command::<commands::Build>()?
        .register_command::<commands::Invest>()?
        .register_command::<commands::SetController>()?;
    for invariant in systems::invariants() {
        builder.add_invariant(invariant)?;
    }
    builder.add_ledger(econ::books());
    Ok(builder)
}

/// The tables of a save and the steps that bring an older save to them; `m1` is
/// the step from the saves of M1, `ai_step` the step to the AI tables and
/// `economy_step` the step to the economy.
fn save_tables(
    m1: MigrationStep,
    ai_step: MigrationStep,
    economy_step: MigrationStep,
) -> Result<TableRegistry, BoxError> {
    let mut registry = TableRegistry::new();
    registry
        .register::<tables::ProvinceTable>()?
        .register::<tables::CountryTable>()?
        .register::<tables::ArmyTable>()?
        .register::<tables::OpinionTable>()?
        .register::<EventHistoryTable>()?
        .register::<PendingChoiceTable>()?
        .register::<ProcessTable>()?
        .register::<CooldownTable>()?
        .register::<GroupTable>()?
        .register::<GroupMemberTable>()?
        .register::<TemplateOriginTable>()?
        .register::<ProvinceFrameTable>()?
        .register::<CountryFrameTable>()?
        .register::<AiGoalTable>()?
        .register::<AiMemoryTable>()?
        .register::<MarketTable>()?
        .register::<MarketGoodTable>()?
        .register::<CohortTable>()?
        .register::<WorkplaceTable>()?
        .register::<MarketGoodFrameTable>()?
        .register::<LedgerExternalTable>()?
        .register::<LedgerLineTable>()?;
    econ::register_markers(&mut registry)?;
    registry
        .declare_row_refs(&parva_ai::row_ref_columns())?
        .declare_row_refs(&ledger::row_ref_columns())?
        .set_save_schema(migration::SAVE_SCHEMA)?
        .add_migration(m1)?
        .add_migration(migration::m2_to_m3b())?
        .add_migration(ai_step)?
        .add_migration(economy_step)?;
    // One row per province of the map, which is part of the game. A save with
    // another number is not loaded to be played, and is refused before its rows
    // are read: the frames take many times the memory of the rows. Looking at a
    // save takes one of another size, so what it may read is bounded as well: a
    // small file can hold rows by the million, and a migration step gives every
    // country a treasury history, however little the file holds of it.
    registry
        .set_row_count("province", u64::try_from(map::graph()?.provinces().len())?)?
        .set_max_row_count("province", u64::try_from(MAX_PROVINCE_ROWS_READ)?)?
        .set_max_row_count("country", u64::try_from(MAX_COUNTRY_ROWS_READ)?)?;
    // The content holds the rows of the economy well below these, and a file
    // that says it has more is refused before they are read.
    let frame_rows = u64::from(FRAME_COUNT) * 2 * u64::try_from(econ::MAX_MARKET_GOOD_ROWS_READ)?;
    registry.set_max_row_count("market_good_frames", frame_rows)?;
    for (table, rows) in [
        ("market", econ::MAX_MARKET_ROWS_READ),
        ("market_good", econ::MAX_MARKET_GOOD_ROWS_READ),
        ("cohort", econ::MAX_COHORT_ROWS_READ),
        ("workplace", econ::MAX_WORKPLACE_ROWS_READ),
        ("ledger_external", econ::MAX_EXTERNAL_ROWS_READ),
        ("ledger_line", econ::MAX_LINE_ROWS_READ),
    ] {
        registry.set_max_row_count(table, u64::try_from(rows)?)?;
    }
    Ok(registry)
}

/// The access of a system that evaluates modifiers, whose conditions may ask
/// `had_event`.
fn rules_access(access: Access) -> Access {
    access
        .resource::<Runtime>()
        .resource::<EventRuntime>()
        .read::<EventHistoryTable>()
}

/// What the AI reads: what a country knows is made of these, and the framework
/// keeps its goals and memory. Every observed table and its frames are among
/// them: a knowledge view reads them all.
fn ai_access() -> Access {
    parva_ai::access(
        rules_access(Access::new())
            .resource::<MapRoutes>()
            .resource::<Profiles>()
            .read::<ProvinceTable>()
            .read::<CountryTable>()
            .read::<ArmyTable>()
            .read::<OpinionTable>()
            .read::<ProcessTable>()
            .read::<CooldownTable>()
            .read::<ProvinceFrameTable>()
            .read::<CountryFrameTable>()
            .read::<MarketGoodTable>()
            .read::<MarketGoodFrameTable>()
            .read::<WorkplaceTable>()
            .resource::<MarketMap>(),
    )
}

/// Registers the systems, in the order their effects apply.
fn add_systems(builder: &mut SimBuilder, events: &EventRuntime) -> Result<(), BoxError> {
    builder
        .add_system(SystemSpec::decide(
            "march",
            Schedule::daily(),
            Access::new().write::<ArmyTable>().resource::<MapRoutes>(),
            systems::march,
        ))?
        .add_system(SystemSpec::decide(
            "combat",
            Schedule::daily(),
            Access::new().read::<CountryTable>().write::<ArmyTable>(),
            systems::combat,
        ))?
        .add_system(SystemSpec::decide(
            "siege",
            Schedule::daily(),
            Access::new()
                .read::<ArmyTable>()
                .read::<CountryTable>()
                .write::<ProvinceTable>()
                .write::<OpinionTable>(),
            systems::siege,
        ))?
        .add_system(SystemSpec::decide(
            "economy",
            Schedule::monthly().staggered(),
            ledger::access(
                rules_access(Access::new())
                    .write::<CountryTable>()
                    .write::<ProvinceTable>()
                    .write::<ArmyTable>()
                    .write::<CohortTable>()
                    .write::<MarketTable>()
                    .resource::<MarketMap>(),
            ),
            systems::economy,
        ))?
        .add_system(SystemSpec::decide(
            "construction",
            Schedule::monthly().staggered(),
            construction::progress_access()
                .resource::<EventRuntime>()
                .read::<EventHistoryTable>(),
            construction::progress,
        ))?
        .add_system(SystemSpec::decide(
            "diplomacy",
            Schedule::monthly().staggered(),
            Access::new()
                .read::<CountryTable>()
                .read::<ProvinceTable>()
                .write::<OpinionTable>(),
            diplomacy::drift,
        ))?;
    // After `economy`, whose postings its turn counts on.
    econ::add_systems(builder)?;
    events.install(builder)?;
    builder
        .add_system(SystemSpec::decide_each::<CountryTable>(
            "ai.strategy",
            Schedule::every(90).staggered().starting_after(1),
            ai_access(),
            0,
            ai::plan,
        ))?
        // The AI changes nothing itself: it asks for commands.
        .add_system(SystemSpec::decide_each::<CountryTable>(
            "ai",
            Schedule::monthly().staggered().starting_after(1),
            ai_access(),
            0,
            ai::think,
        ))?
        // After everything that moves, raises or loses armies, and before the
        // frames: a frame holds the summaries of its day.
        .add_system(SystemSpec::exclusive(
            "summaries",
            Schedule::daily(),
            Access::new()
                .read::<ArmyTable>()
                .read::<CohortTable>()
                .write::<ProvinceTable>()
                .write::<CountryTable>(),
            systems::summaries,
        ))?
        .add_system(knowledge_system::<ProvinceTable>())?
        .add_system(knowledge_system::<CountryTable>())?
        .add_system(knowledge_system::<MarketGoodTable>())?;
    for sampler in history_systems::<CountryTable>() {
        builder.add_system(sampler)?;
    }
    builder.add_system(cooldown_sweep())?;
    Ok(())
}

/// The most province rows a save is read with, far above any map of the game: a
/// save of another map can still be looked at.
const MAX_PROVINCE_ROWS_READ: usize = 1 << 16;

/// The most country rows a save is read with (a load into content that defines
/// more countries reads that many): a save with more is refused before any of
/// them is read. It is far above the content on purpose, so that a save of
/// content that lost countries is read, and refused by the id it misses.
const MAX_COUNTRY_ROWS_READ: usize = 4096;

/// The sandbox as a game of the engine's command line.
#[derive(Clone, Copy, Debug, Default)]
pub struct SandboxGame;

impl Game for SandboxGame {
    fn id(&self) -> &str {
        "sandbox"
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
            path: crate::data_dir().join("content/base"),
        }]
    }

    fn table_registry(&self) -> Result<TableRegistry, BoxError> {
        let mut registry = save_tables(
            migration::m1_to_m2()?,
            migration::m3b_to_ai()?,
            migration::m3b_to_m4a()?,
        )?;
        // Queued events of these kinds hold only row ids no migration step moves.
        registry.declare_plain_events(&[
            events::EVENT_PEACE.0,
            events::EVENT_M1_CONTENT.0,
            events::EVENT_TREASURY_WRITE.0,
            events::EVENT_POPULATION_WRITE.0,
        ]);
        Ok(registry)
    }

    /// The registry of a session on `content`: every event kind declares what
    /// its payload refers to (the same declarations the simulation runs with),
    /// every column that holds a content index says of which kind, and a save
    /// carries the ids of those kinds.
    fn content_registry(&self, content: &ContentDb) -> Result<TableRegistry, BoxError> {
        let mut step = migration::m1_to_m2()?;
        step.ops.extend(migration::m1_content_ids());
        let mut ai_step = migration::m3b_to_ai()?;
        ai_step.ops.extend(migration::ai_content_ids());
        let mut economy_step = migration::m3b_to_m4a()?;
        economy_step.ops.extend(migration::economy_content_ids());
        let mut registry = save_tables(step, ai_step, economy_step)?;
        let countries = content
            .kind(content::KIND_COUNTRY)
            .map_or(0, |kind| kind.len());
        registry.set_max_row_count(
            "country",
            u64::try_from(countries.max(MAX_COUNTRY_ROWS_READ))?,
        )?;
        // The sandbox makes no groups and no templates: their id tables are
        // empty, and the columns are declared so that the engine can tell.
        registry
            .declare_content_ref("group", "def", "group")?
            .declare_content_ref("template_origin", "template", "template")?
            .declare_content_ref("market_good", "good", content::KIND_GOOD)?
            .declare_content_ref("ledger_external", "unit_member", content::KIND_GOOD)?
            .declare_content_ref("cohort", "stratum", content::KIND_STRATUM)?
            .declare_content_ref("workplace", "recipe", content::KIND_RECIPE)?;
        let declared = configure(content, 0)?;
        registry
            .declare_event_payloads(declared.event_handlers())?
            .declare_command_payloads(declared.command_registry(), commands::remap_issuer)?;
        let columns = ai::VOCABULARY.content_columns();
        for (table, column, kind, _) in &columns {
            registry.declare_content_ref(table, column, kind)?;
        }
        set_content_ids(&mut registry, content)?;
        // The goals and actions are the game's vocabulary, not content: their
        // names are what a save maps the indices by.
        for (_, _, kind, ids) in columns {
            registry.set_content_ids(kind, ids, BTreeMap::new())?;
        }
        Ok(registry)
    }

    fn map_fingerprint(&self) -> [u8; 32] {
        map::map_fingerprint()
    }

    fn derivation(
        &self,
        snapshot: &Snapshot,
        table: &str,
        column: &str,
        row: u32,
    ) -> Option<ExplainNode> {
        econ::derivation(snapshot, table, column, row)
    }

    fn check_setup(&self, content: &ContentDb) -> Vec<SetupFinding> {
        setup::check_content(content)
    }

    /// The content resources of `content`: what a running host that swaps
    /// content, or a replay of such a run, puts under the simulation at the
    /// boundary of the swap. The map does not depend on content.
    ///
    /// A swap only changes what existing definitions say: the engine refuses one
    /// that adds, removes or reorders definitions (`swap.needs_restart`), so the
    /// indices the event history, the pending choices and the queue hold stay
    /// right.
    fn bind_content(&self, content: &ContentDb) -> Result<ContentSwap, BoxError> {
        let runtime = Runtime::build(content)?;
        let events = content::event_runtime(content)?;
        Ok(ContentSwap::new(*content.fingerprint().as_bytes())
            .with_resource(Arc::new(runtime))
            .with_resource(Arc::new(events))
            .with_resource(Arc::new(profiles(content)?)))
    }

    fn build_sim(
        &self,
        content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError> {
        let (builder, world) = assemble(content, seed, start)?;
        Ok(builder.build(world)?)
    }
}
