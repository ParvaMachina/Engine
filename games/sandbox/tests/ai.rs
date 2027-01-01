//! The AI (ADR-032): a century without a failure, characters that differ, what
//! it knows and why it decided, where it invests, and the tables it keeps.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use common::*;
use parva_ai::{AiGoalTable, AiMemoryTable};
use parva_cli::game::SetupFinding;
use parva_cli::{BoxError, ContentLayer, Game, SimStart};
use parva_content::{ContentCompiler, ContentDb};
use parva_det::{Fx, RngStream};
use parva_save::{Expect, Limits, SaveIdentity, SaveOptions, TableRegistry, encode_sim, load_save};
use parva_sim::ledger::{self, LedgerLineTable};
use parva_sim::{
    Access, AiRecord, ApplyCtx, CommandOutcome, CommandSource, ContentSwap, CooldownTable,
    FRAME_INTERVAL, KnowledgePolicy, Observer, PlayerView, ProcessTable, Resource, RowId, Schedule,
    Sim, Snapshot, Source, SystemError, SystemSpec, TableTag,
};
#[cfg(feature = "market")]
use parva_sim::{ByteReader, Command};
use sandbox::SandboxGame;
#[cfg(feature = "market")]
use sandbox::sim::commands::id_from_raw;
use sandbox::sim::commands::{Invest, SetController, issuer_of};
use sandbox::sim::construction::{finished_capacity, grown_capacity, investment_under_way};
use sandbox::sim::econ::CONSTRUCTION;
use sandbox::sim::econ::markets::MarketMap;
use sandbox::sim::econ::tables::{
    CohortTable, MarketGoodId, MarketGoodTable, MarketId, WorkplaceId, WorkplaceTable,
};
use sandbox::sim::knowledge::{Books, CountryKnowledge};
use sandbox::sim::map::{MapRoutes, borders};
use sandbox::sim::setup::pack_tag;
use sandbox::sim::tables::{
    ArmyId, ArmyTable, CountryFrameTable, CountryId, CountryTable, OpinionTable,
    ProvinceFrameTable, ProvinceId, ProvinceTable,
};
use sandbox::sim::{
    INVEST_COST, INVEST_POSTS_PER_DEVELOPMENT, MAX_POSTS_PER_DEVELOPMENT, assemble,
};
use serde_json::Value;

/// Records of decisions the causality log keeps in these tests.
const RECORDS: usize = 200_000;

fn identity(db: &ContentDb) -> SaveIdentity {
    SaveIdentity {
        game_id: SandboxGame.id().to_owned(),
        game_version: SandboxGame.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: SandboxGame.map_fingerprint(),
    }
}

fn save(sim: &Sim, db: &ContentDb) -> Vec<u8> {
    let registry = SandboxGame
        .content_registry(db)
        .expect("the registry builds");
    encode_sim(sim, &identity(db), &registry, &SaveOptions::default()).expect("the save encodes")
}

/// Loads a save for `db` and builds the simulation that goes on from it.
fn load(bytes: Vec<u8>, db: &ContentDb) -> Sim {
    let registry = SandboxGame
        .content_registry(db)
        .expect("the registry builds");
    let loaded = load_save(bytes, &registry, &Expect::default(), &Limits::default())
        .expect("the save loads");
    let mut sim = SandboxGame
        .build_sim(
            db,
            loaded.resume.seed,
            SimStart::Loaded {
                world: loaded.world,
            },
        )
        .expect("the loaded world builds a simulation");
    loaded.resume.apply_to(&mut sim);
    sim
}

#[test]
fn a_century_of_the_ai_runs_in_strict_mode_without_a_failure() {
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    // A row that fails, a command that is not registered and a table read that
    // was not declared all stop a strict run.
    sim.set_strict(true);
    sim.run_until(ticks_for_years(100))
        .expect("a hundred strict years");

    let kinds: Vec<&str> = sim
        .command_log()
        .records()
        .iter()
        .map(|record| record.kind.as_str())
        .collect();
    for kind in [
        "sandbox.set_tax_rate",
        "sandbox.declare_war",
        "sandbox.move_army",
        "sandbox.build",
        #[cfg(feature = "market")]
        "sandbox.invest",
    ] {
        assert!(kinds.contains(&kind), "the AI sent no `{kind}`");
    }
}

/// A layer that gives every country the profile `profile`.
fn all_play_as(profile: &str) -> PathBuf {
    let db = base_db();
    let patches: Vec<String> = db
        .kind("country")
        .expect("countries")
        .iter()
        .map(|definition| {
            format!(
                r#"{{ "op": "patch", "kind": "country", "id": "{}", "patch": {{ "profile": "{profile}" }} }}"#,
                definition.id()
            )
        })
        .collect();
    let dir = scratch(&format!("all_{profile}"));
    fs::write(
        dir.join("profile.jsonc"),
        format!("{{ \"definitions\": [ {} ] }}", patches.join(",")),
    )
    .expect("the layer is written");
    dir
}

/// Wars declared and constructions started over thirty years.
fn deeds(profile: &str) -> (usize, usize) {
    let db = build_db(&[base_layer(), all_play_as(profile)]);
    let (mut wars, mut builds) = (0, 0);
    for seed in [SEED, SEED + 1] {
        let mut sim = new_sim(&db, seed);
        sim.run_until(ticks_for_years(30)).expect("thirty years");
        for record in sim.command_log().records() {
            match record.kind.as_str() {
                "sandbox.declare_war" => wars += 1,
                "sandbox.build" => builds += 1,
                _ => {}
            }
        }
    }
    (wars, builds)
}

#[test]
fn the_profiles_give_countries_different_characters() {
    let (expansionist_wars, expansionist_builds) = deeds("expansionist");
    let (builder_wars, builder_builds) = deeds("builder");
    assert!(
        expansionist_wars > builder_wars * 2,
        "wars: expansionist {expansionist_wars}, builder {builder_wars}"
    );
    assert!(
        builder_builds > expansionist_builds,
        "constructions: builder {builder_builds}, expansionist {expansionist_builds}"
    );
}

/// The AI decisions of a game of `years` that chose something.
fn decisions(sim: &mut Sim, years: i32) -> Vec<AiRecord> {
    sim.set_causality(Some(RECORDS));
    sim.run_until(ticks_for_years(years)).expect("the run");
    let log = sim.causality().expect("it is on");
    assert_eq!(log.ai_dropped(), 0);
    log.ai_decisions()
        .filter(|record| {
            record.decision.system_name.starts_with("ai") && !record.decision.chosen.is_empty()
        })
        .cloned()
        .collect()
}

/// The replay of a game of `years`, written by the command line.
fn replay_of(name: &str, years: i32) -> PathBuf {
    let file = scratch(name).join("game.prvr");
    let out = sandbox(&[
        "run",
        "--headless",
        "--years",
        &years.to_string(),
        "--seed",
        &SEED.to_string(),
        "--replay-out",
        text(&file),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    file
}

/// `explain --actor` of the country in slot `row` at `tick`.
fn explain(replay: &std::path::Path, row: u64, tick: u64) -> Value {
    let out = sandbox(&[
        "explain",
        text(replay),
        "--actor",
        &format!("country={row}"),
        "--tick",
        &tick.to_string(),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    document(&out)["result"]["explanation"].clone()
}

/// `(name, score)` of every entry of a JSON array of chosen candidates.
fn scores(chosen: &Value) -> Vec<(String, String)> {
    chosen
        .as_array()
        .expect("a list")
        .iter()
        .map(|entry| {
            (
                entry["name"].as_str().expect("a name").to_owned(),
                entry["score"].as_str().expect("a score").to_owned(),
            )
        })
        .collect()
}

/// Every score of an explanation is the score the live turn chose with.
#[test]
fn the_explanation_of_a_decision_has_the_scores_of_the_live_turn() {
    const YEARS: i32 = 4;
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    let live = decisions(&mut sim, YEARS);
    let replay = replay_of("explained_scores", YEARS);

    // Twenty decisions, drawn without putting any back.
    let mut left: Vec<&AiRecord> = live.iter().collect();
    let mut dice = RngStream::new(SEED, 0, 0, 0, 1);
    let mut checked = 0;
    while checked < 20 {
        let at = usize::try_from(dice.next_below(left.len() as u64)).expect("an index");
        let record = left.swap_remove(at);
        let row = record.decision.actor & u64::from(u32::MAX);
        let explained = explain(&replay, row, record.tick);
        let of_system = explained["decisions"]
            .as_array()
            .expect("decisions")
            .iter()
            .find(|decision| decision["system"] == record.decision.system_name)
            .expect("the system that decided is explained");
        let expected: Vec<(String, String)> = record
            .decision
            .chosen
            .iter()
            .map(|option| (option.name.to_owned(), option.score.to_string()))
            .collect();
        assert_eq!(scores(&of_system["chosen"]), expected, "{explained}");
        let turns = of_system["turns"].as_array().expect("turns");
        assert_eq!(turns.len(), 1, "{explained}");
        assert_eq!(scores(&turns[0]["chosen"]), expected, "{explained}");
        checked += 1;
    }
}

// --- S1: what a country knows of a province that changed hands -----------------

/// What a test does to the world, behind the back of the rules.
#[derive(Clone, Copy)]
enum Deed {
    /// The province goes to the country.
    Cede(ProvinceId, CountryId),
    /// The army stands in the province, with nowhere to go.
    Post(ArmyId, ProvinceId),
    /// The army is on its way from where it is to the province.
    SetOut(ArmyId, ProvinceId),
    /// The province is developed to this much.
    Develop(ProvinceId, Fx),
}

/// Deeds, each done in its tick.
#[derive(Clone)]
struct Script(Vec<(u64, Deed)>);

impl Resource for Script {
    const NAME: &'static str = "test.script";

    fn fingerprint(&self) -> [u8; 32] {
        [0; 32]
    }
}

fn meddle(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let tick = ctx.tick();
    let due: Vec<Deed> = ctx
        .resource::<Script>()?
        .0
        .iter()
        .filter(|(when, _)| *when == tick)
        .map(|(_, deed)| *deed)
        .collect();
    for deed in due {
        match deed {
            Deed::Cede(province, owner) => {
                ctx.table_mut::<ProvinceTable>()?.set_owner(province, owner);
            }
            Deed::Post(army, province) => {
                let armies = ctx.table_mut::<ArmyTable>()?;
                armies.set_location(army, province);
                armies.set_next_stop(army, ProvinceId::NONE);
                armies.set_destination(army, ProvinceId::NONE);
                armies.set_leg_days(army, 0);
            }
            Deed::SetOut(army, province) => {
                let armies = ctx.table_mut::<ArmyTable>()?;
                armies.set_next_stop(army, province);
                armies.set_destination(army, province);
                armies.set_leg_days(army, 30);
            }
            Deed::Develop(province, level) => {
                ctx.table_mut::<ProvinceTable>()?
                    .set_development(province, level);
            }
        }
    }
    Ok(())
}

/// The game with [`meddle`] as its last system, after the day's frames: the
/// command line plays, replays and explains it like the game itself.
struct Meddling(Script);

impl Game for Meddling {
    fn id(&self) -> &str {
        SandboxGame.id()
    }

    fn version(&self) -> &str {
        SandboxGame.version()
    }

    fn content_compiler(&self) -> Result<ContentCompiler, BoxError> {
        SandboxGame.content_compiler()
    }

    fn default_content_layers(&self) -> Vec<ContentLayer> {
        SandboxGame.default_content_layers()
    }

    fn table_registry(&self) -> Result<TableRegistry, BoxError> {
        SandboxGame.table_registry()
    }

    fn content_registry(&self, content: &ContentDb) -> Result<TableRegistry, BoxError> {
        SandboxGame.content_registry(content)
    }

    fn map_fingerprint(&self) -> [u8; 32] {
        SandboxGame.map_fingerprint()
    }

    fn base_locale(&self) -> &str {
        SandboxGame.base_locale()
    }

    fn check_setup(&self, content: &ContentDb) -> Vec<SetupFinding> {
        SandboxGame.check_setup(content)
    }

    fn bind_content(&self, content: &ContentDb) -> Result<ContentSwap, BoxError> {
        SandboxGame.bind_content(content)
    }

    fn build_sim(
        &self,
        content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError> {
        let (mut builder, world) = assemble(content, seed, start)?;
        builder
            .resource(Arc::new(self.0.clone()))?
            .add_system(SystemSpec::exclusive(
                "test.meddle",
                Schedule::daily(),
                Access::new()
                    .resource::<Script>()
                    .write::<ProvinceTable>()
                    .write::<ArmyTable>(),
                meddle,
            ))?;
        Ok(builder.build(world)?)
    }
}

/// A layer whose conquering profiles weigh a goal by who owns the capital of the
/// rival, so that the explanation of every review of goals holds that cell.
fn capital_watching_layer() -> PathBuf {
    let dir = scratch("capital_watching");
    let patches: Vec<String> = ["balanced", "expansionist"]
        .iter()
        .map(|profile| {
            format!(
                r#"{{ "op": "patch", "kind": "ai_profile", "id": "{profile}",
                     "patch": {{ "goals": {{ "conquer": {{
                         "priority": "if(rival.capital.owner == rival, 100, 101)" }} }} }} }}"#
            )
        })
        .collect();
    fs::write(
        dir.join("watch.jsonc"),
        format!("{{ \"definitions\": [ {} ] }}", patches.join(",")),
    )
    .expect("the layer is written");
    dir
}

/// The knowledge policy of `country` over `snapshot`.
fn knowledge_of<'a>(
    snapshot: &'a Snapshot,
    routes: &'a MapRoutes,
    country: CountryId,
) -> CountryKnowledge<'a> {
    let books = Books {
        countries: snapshot.table::<CountryTable>().expect("countries"),
        provinces: snapshot.table::<ProvinceTable>().expect("provinces"),
        armies: snapshot.table::<ArmyTable>().expect("armies"),
        opinions: snapshot.table::<OpinionTable>().expect("opinions"),
        processes: snapshot.table::<ProcessTable>().expect("processes"),
        cooldowns: snapshot.table::<CooldownTable>().expect("cooldowns"),
    };
    CountryKnowledge::new(country, borders().expect("the map"), routes, books)
}

fn observer(country: CountryId) -> Observer {
    Observer::new::<CountryTable>(country)
}

/// A country that keeps an eye on the capital of a neighbour.
#[derive(Clone, Copy)]
struct Watch {
    country: CountryId,
    rival: CountryId,
    capital: ProvinceId,
    /// A third country, which the capital can go to.
    taker: CountryId,
}

/// Of a new game: the country that hears of the capital of a neighbour it does
/// not see the longest after it happened, with that delay, and a country with
/// such a capital on its border.
fn watches(db: &ContentDb) -> (Watch, u64, Watch) {
    let sim = new_sim(db, SEED);
    let snapshot = sim.snapshot();
    let routes = MapRoutes::new();
    let countries = snapshot.table::<CountryTable>().expect("countries");
    let provinces = snapshot.table::<ProvinceTable>().expect("provinces");
    let adjacent = borders().expect("the map");
    // The profiles that weigh the capital of a rival.
    let conquers = |id: CountryId| {
        let profile = db
            .kind("country")
            .expect("countries")
            .iter()
            .find(|definition| pack_tag(definition.id()) == countries.get_tag(id))
            .and_then(|definition| definition.data()["profile"].as_str());
        profile != Some("builder")
    };
    let mut far: Option<(Watch, u64)> = None;
    let mut near: Option<Watch> = None;
    for rival in countries.ids() {
        let capital = countries.get_capital(rival).expect("a capital");
        let row = capital.index();
        // Whether `id` borders the rival even without its capital.
        let other_border = |id: CountryId| {
            provinces.by_owner(id).iter().any(|own| {
                adjacent[own.index() as usize].iter().any(|next| {
                    *next != row && provinces.get_owner(ProvinceId::new(*next, 0)) == Some(rival)
                })
            })
        };
        for country in countries.ids().filter(|id| *id != rival && conquers(*id)) {
            let knows = knowledge_of(&snapshot, &routes, country);
            if !other_border(country) {
                continue;
            }
            let watch = Watch {
                country,
                rival,
                capital,
                taker: countries
                    .ids()
                    .find(|id| ![rival, country].contains(id))
                    .expect("a third country"),
            };
            if knows.sees(observer(country), "province", row) {
                near.get_or_insert(watch);
                continue;
            }
            let Some(delay) = knows.delay(observer(country), "province", row) else {
                continue;
            };
            let delay = u64::from(delay);
            if far.is_none_or(|(_, longest)| delay > longest) {
                far = Some((watch, delay));
            }
        }
    }
    let (far, delay) = far.expect("a capital a neighbour only hears of");
    (far, delay, near.expect("a capital on a border"))
}

/// The second tick `country` reviewed its goals in.
fn second_review(db: &ContentDb, country: CountryId) -> u64 {
    let mut sim = new_sim(db, SEED);
    sim.set_causality(Some(RECORDS));
    sim.run_until(200).expect("the run");
    let log = sim.causality().expect("it is on");
    log.ai_decisions()
        .filter(|record| {
            record.decision.system_name == "ai.strategy"
                && record.decision.actor == country.to_raw()
        })
        .nth(1)
        .expect("two reviews in 200 days")
        .tick
}

/// What `explain --actor` says `country` read at the cell (`column`, `row`) when
/// it reviewed its goals about `rival` in `tick`, in a game that goes by
/// `script`: `(value, source, age)`.
fn read_at_review(
    layer: &std::path::Path,
    script: Script,
    name: &str,
    (country, rival): (CountryId, CountryId),
    (column, row): (&str, u32),
    tick: u64,
) -> (String, String, u64) {
    let game = Meddling(script);
    let file = scratch(name).join("game.prvr");
    let base = base_layer();
    let content = ["--content", text(&base), "--content", text(layer)];
    let run = |first: &[&str]| {
        let mut args = first.to_vec();
        args.extend_from_slice(&content);
        args.extend_from_slice(&["--format", "json"]);
        let out = run_on(&game, &args);
        assert_eq!(out.code, 0, "{}", out.stdout);
        document(&out)
    };
    run(&[
        "run",
        "--headless",
        "--ticks",
        &(tick + 1).to_string(),
        "--seed",
        &SEED.to_string(),
        "--replay-out",
        text(&file),
    ]);
    let explained = run(&[
        "explain",
        text(&file),
        "--actor",
        &format!("country={}", country.index()),
        "--tick",
        &tick.to_string(),
    ]);
    let target = format!("country {}:0", rival.index());
    let decisions = &explained["result"]["explanation"]["decisions"];
    let known = decisions
        .as_array()
        .expect("decisions")
        .iter()
        .filter(|decision| decision["system"] == "ai.strategy")
        .flat_map(|decision| decision["turns"].as_array().expect("turns"))
        .flat_map(|turn| {
            ["chosen", "eliminated"]
                .into_iter()
                .flat_map(|list| turn[list].as_array().expect("candidates"))
        })
        .filter(|candidate| candidate["target"] == target.as_str())
        .flat_map(|candidate| candidate["knowledge"].as_array().expect("knowledge"))
        .find(|known| known["column"] == column && known["row"] == row)
        .unwrap_or_else(|| panic!("`{column}` was not weighed: {explained}"));
    (
        known["value"].as_str().unwrap_or("none").to_owned(),
        known["source"].as_str().expect("a source").to_owned(),
        known["age"].as_u64().expect("an age"),
    )
}

/// What the watching country read about the owner of the capital when it
/// reviewed its goals in `tick`, in a game where the capital goes to the taker
/// in tick `ceded`: `(value, source, age)`.
fn read_of_capital(
    layer: &std::path::Path,
    watch: Watch,
    tick: u64,
    ceded: u64,
) -> (String, String, u64) {
    read_at_review(
        layer,
        Script(vec![(ceded, Deed::Cede(watch.capital, watch.taker))]),
        &format!("ceded_{}_{tick}_{ceded}", watch.country.index()),
        (watch.country, watch.rival),
        ("province.owner", watch.capital.index()),
        tick,
    )
}

/// S1: a distant province changes hands. A country far off decides on the old
/// owner and how old that news is until the news has travelled, and on the new
/// one at most one frame interval (4 days) later; a country on the border sees
/// it the next day.
#[test]
fn news_of_a_province_that_changed_hands_arrives_after_its_delay() {
    let layer = capital_watching_layer();
    let db = build_db(&[base_layer(), layer.clone()]);
    let (far, delay, near) = watches(&db);
    let interval = FRAME_INTERVAL;
    assert!(delay >= 2 * interval, "the news takes {delay} day(s) only");
    let owner = |country: CountryId| format!("#{}", country.to_raw());

    let review = second_review(&db, far.country);
    assert!(review > delay + interval, "reviewed in tick {review}");
    // It changed hands as long ago as the news takes: not heard yet.
    let (value, source, age) = read_of_capital(&layer, far, review, review - delay);
    assert_eq!((value, source.as_str()), (owner(far.rival), "report"));
    assert!((delay..delay + interval).contains(&age), "{age} of {delay}");
    // One frame interval longer ago: heard.
    let ceded = review - delay - interval;
    let (value, source, age) = read_of_capital(&layer, far, review, ceded);
    assert_eq!((value, source.as_str()), (owner(far.taker), "report"));
    assert!((delay..delay + interval).contains(&age), "{age} of {delay}");
    // On the border it is seen as it is, the day after.
    let review = second_review(&db, near.country);
    let (value, source, age) = read_of_capital(&layer, near, review, review - 1);
    assert_eq!(
        (value, source.as_str(), age),
        (owner(near.taker), "live", 0)
    );
}

/// What the policy of a country says, asked of it directly.
#[test]
fn a_country_owns_its_land_sees_its_borders_and_hears_of_the_rest() {
    let db = base_db();
    let (far, _, near) = watches(&db);
    let sim = new_sim(&db, SEED);
    let snapshot = sim.snapshot();
    let routes = MapRoutes::new();
    let countries = snapshot.table::<CountryTable>().expect("countries");
    let capital_of = |id: CountryId| countries.get_capital(id).expect("a capital");

    let knows = knowledge_of(&snapshot, &routes, far.country);
    let me = observer(far.country);
    let home = capital_of(far.country).index();
    let row = far.capital.index();
    assert!(knows.owns(me, "province", home));
    assert!(!knows.owns(me, "province", row));
    assert!(!knows.sees(me, "province", row));
    assert_eq!(
        knows.delay(me, "province", row),
        routes.news_days(home, row)
    );
    // News of a country comes from its capital.
    assert_eq!(
        knows.delay(me, "country", far.rival.index()),
        routes.news_days(home, row)
    );
    assert_eq!(knows.delay(me, "army", 0), None);
    for (table, column) in [
        ("country", "tag"),
        ("country", "capital"),
        ("country", "truce_until"),
        ("province", "kind"),
    ] {
        assert!(knows.public(table, column), "{table}.{column}");
    }
    for (table, column) in [
        ("country", "treasury"),
        ("country", "at_war"),
        ("country", "army_strength"),
        ("province", "owner"),
        ("province", "development"),
        ("province", "garrison_strength"),
    ] {
        assert!(!knows.public(table, column), "{table}.{column}");
    }

    let knows = knowledge_of(&snapshot, &routes, near.country);
    let me = observer(near.country);
    assert!(!knows.owns(me, "province", near.capital.index()));
    assert!(knows.sees(me, "province", near.capital.index()));
    assert!(knows.sees(me, "country", near.rival.index()));
}

/// The first army of `country` in a new game.
fn an_army_of(db: &ContentDb, country: CountryId) -> ArmyId {
    new_sim(db, SEED)
        .snapshot()
        .table::<ArmyTable>()
        .and_then(|armies| armies.by_owner(country).first().copied())
        .expect("an army")
}

/// The game going by `script`, at its start.
fn meddled_sim(db: &ContentDb, script: Script) -> Sim {
    let start = SimStart::New {
        scenario: parva_cli::DEFAULT_SCENARIO,
    };
    Meddling(script)
        .build_sim(db, SEED, start)
        .expect("the simulation builds")
}

/// What a country reads of the capital it watches: how old the news of its owner
/// is, its people and its besieger where it may read them, and the tax rate of
/// the rival where it may read that.
struct OfCapital {
    owner_age: Option<u64>,
    population: Option<Fx>,
    besieger: Option<CountryId>,
    rival_tax_rate: Option<Fx>,
}

fn of_capital(snapshot: &Snapshot, watch: Watch, country: CountryId) -> OfCapital {
    let routes = MapRoutes::new();
    let knows = knowledge_of(snapshot, &routes, country);
    let view = PlayerView::new(snapshot, observer(country), &knows);
    let owner = view.known(ProvinceTable::OWNER, watch.capital);
    OfCapital {
        owner_age: owner.expect("readable").age(),
        population: view
            .read(ProvinceTable::POPULATION, watch.capital)
            .expect("readable"),
        besieger: view
            .read(ProvinceTable::BESIEGER, watch.capital)
            .expect("readable"),
        rival_tax_rate: view
            .read(CountryTable::TAX_RATE, watch.rival)
            .expect("readable"),
    }
}

/// The province an army of a country stands in is known to that country as it
/// is, and to it alone; once the army has set out or gone, it is not.
#[test]
fn a_province_an_army_stands_in_is_known_as_it_is() {
    const THERE: u64 = 40;
    const OFF: u64 = 44;
    const HOME: u64 = 48;
    let db = base_db();
    let (far, delay, _) = watches(&db);
    assert!(delay > 0);
    let army = an_army_of(&db, far.country);
    let start = new_sim(&db, SEED).snapshot();
    let home = start
        .table::<CountryTable>()
        .and_then(|countries| countries.get_capital(far.country))
        .expect("a capital");
    let script = Script(vec![
        (THERE, Deed::Post(army, far.capital)),
        (OFF, Deed::SetOut(army, home)),
        (HOME, Deed::Post(army, home)),
    ]);
    let mut sim = meddled_sim(&db, script);

    sim.run_until(THERE + 1).expect("the run");
    let snapshot = sim.snapshot();
    // The people are born and die with the turns of their market.
    let people = snapshot
        .table::<ProvinceTable>()
        .and_then(|provinces| provinces.get_population(far.capital))
        .expect("a population");
    let there = of_capital(&snapshot, far, far.country);
    assert_eq!(there.owner_age, Some(0));
    assert_eq!(there.population, Some(people));
    assert_eq!(there.besieger, Some(CountryId::NONE));
    // What is not observed of the country that owns it stays closed.
    assert_eq!(there.rival_tax_rate, None);
    // Nobody else learns of it from that army.
    let other = of_capital(&snapshot, far, far.taker);
    assert_eq!((other.population, other.besieger), (None, None));

    // On the march it stands nowhere: what is not observed closes at once. The
    // people of the province are observed, and it has only just left them.
    sim.run_until(OFF + 1).expect("the run");
    let off = of_capital(&sim.snapshot(), far, far.country);
    assert_eq!((off.population, off.besieger), (Some(people), None));

    // Gone, the province is news again, as old as it takes to reach the capital.
    sim.run_until(HOME + 1).expect("the run");
    let gone = of_capital(&sim.snapshot(), far, far.country);
    assert!(
        gone.owner_age.is_some_and(|age| age >= delay),
        "{:?} of {delay}",
        gone.owner_age
    );
    assert_eq!((gone.population, gone.besieger), (None, None));
}

/// The lines of a treasury and the cohorts of a province are their own country's to read, and
/// nobody else's: not a neighbour's, and not those of a province an army of its stands in. A
/// view made without the accounts, as the AI's is, reads none of them.
#[test]
fn a_country_reads_its_own_lines_and_cohorts_and_no_others() {
    // Past the first month, so that treasuries have lines.
    const THERE: u64 = 40;
    let db = base_db();
    let (far, _, _) = watches(&db);
    let army = an_army_of(&db, far.country);
    let mut sim = meddled_sim(&db, Script(vec![(THERE, Deed::Post(army, far.capital))]));
    sim.run_until(THERE + 1).expect("the run");
    let snapshot = sim.snapshot();
    let countries = snapshot.table::<CountryTable>().expect("countries");
    let provinces = snapshot.table::<ProvinceTable>().expect("provinces");
    let lines = snapshot.table::<LedgerLineTable>().expect("ledger lines");
    let cohorts = snapshot.table::<CohortTable>().expect("cohorts");
    let of_countries = TableTag::of_table::<CountryTable>().0;
    let routes = MapRoutes::new();

    // The army stands in a province of another country, whose people it does not open.
    assert_ne!(provinces.get_owner(far.capital), Some(far.country));
    assert!(!cohorts.by_home(far.capital).is_empty());

    for country in countries.ids() {
        let knows = knowledge_of(&snapshot, &routes, country).with_accounts(lines, cohorts);
        let view = PlayerView::new(&snapshot, observer(country), &knows);
        let mut own_lines = 0;
        for line in lines.ids() {
            let own = lines.get_table(line) == Some(of_countries)
                && lines
                    .get_owner(line)
                    .is_some_and(|owner| owner.raw() == country.to_raw());
            let current = view.read(LedgerLineTable::CURRENT, line).expect("readable");
            let previous = view
                .read(LedgerLineTable::PREVIOUS, line)
                .expect("readable");
            assert_eq!((current.is_some(), previous.is_some()), (own, own));
            own_lines += usize::from(own);
        }
        let mut own_cohorts = 0;
        for cohort in cohorts.ids() {
            let home = cohorts.get_home(cohort).expect("a home");
            let own = provinces.get_owner(home) == Some(country);
            let size = view.read(CohortTable::SIZE, cohort).expect("readable");
            let wealth = view.read(CohortTable::WEALTH, cohort).expect("readable");
            assert_eq!((size.is_some(), wealth.is_some()), (own, own));
            own_cohorts += usize::from(own);
        }
        assert!(own_lines > 0 && own_cohorts > 0, "{country:?}");

        let without = knowledge_of(&snapshot, &routes, country);
        let view = PlayerView::new(&snapshot, observer(country), &without);
        assert!(
            view.owned::<LedgerLineTable>()
                .expect("readable")
                .is_empty()
        );
        assert!(view.owned::<CohortTable>().expect("readable").is_empty());
    }
}

/// A layer whose conquering profiles weigh a goal by the people of the capital of
/// the rival, which only its owner and an army standing there can count.
fn capital_counting_layer() -> PathBuf {
    let dir = scratch("capital_counting");
    let patches: Vec<String> = ["balanced", "expansionist"]
        .iter()
        .map(|profile| {
            format!(
                r#"{{ "op": "patch", "kind": "ai_profile", "id": "{profile}",
                     "patch": {{ "goals": {{ "conquer": {{
                         "priority": "if(rival.capital.population > 0, 100, 101)" }} }} }} }}"#
            )
        })
        .collect();
    fs::write(
        dir.join("count.jsonc"),
        format!("{{ \"definitions\": [ {} ] }}", patches.join(",")),
    )
    .expect("the layer is written");
    dir
}

/// `explain --actor` reads a province an army stands in as the turn it explains
/// did: live, with the value of that day. From home it is news of it.
#[test]
fn the_explanation_reads_a_province_an_army_stands_in_as_the_turn_did() {
    let layer = capital_counting_layer();
    let db = build_db(&[base_layer(), layer.clone()]);
    let (far, _, _) = watches(&db);
    let army = an_army_of(&db, far.country);
    let review = second_review(&db, far.country);
    let read = |script: Script, name: &str| {
        read_at_review(
            &layer,
            script,
            name,
            (far.country, far.rival),
            ("province.population", far.capital.index()),
            review,
        )
    };

    let (value, source, age) = read(Script(Vec::new()), "counted_from_home");
    assert_eq!(source.as_str(), "report", "{value}");
    assert!(age > 0, "{value}");

    let posted = Script(vec![(review - 1, Deed::Post(army, far.capital))]);
    let mut sim = meddled_sim(&db, posted.clone());
    // The state the deciding of the reviewing tick reads.
    sim.run_until(review).expect("the run");
    let people = sim
        .snapshot()
        .table::<ProvinceTable>()
        .and_then(|provinces| provinces.get_population(far.capital))
        .expect("a population");
    let (value, source, age) = read(posted, "counted_on_the_spot");
    assert_eq!(
        (value, source.as_str(), age),
        (people.to_string(), "live", 0)
    );
}

/// Steps until the AI remembers an order it has not yet heard of.
fn until_remembering(sim: &mut Sim) {
    let remembers = |sim: &Sim| {
        sim.snapshot()
            .table::<AiMemoryTable>()
            .expect("the memory table")
            .ids()
            .next()
            .is_some()
    };
    while !remembers(sim) {
        sim.step().expect("a day runs");
        assert!(sim.tick() < ticks_for_years(3), "nothing was remembered");
    }
}

/// How many rows the AI tables and the frames of a game hold.
fn kept(sim: &Sim) -> BTreeMap<&'static str, usize> {
    let snapshot = sim.snapshot();
    BTreeMap::from([
        (
            "ai_goal",
            snapshot
                .table::<AiGoalTable>()
                .expect("goals")
                .ids()
                .count(),
        ),
        (
            "ai_memory",
            snapshot
                .table::<AiMemoryTable>()
                .expect("memory")
                .ids()
                .count(),
        ),
        (
            "province_frames",
            snapshot
                .table::<ProvinceFrameTable>()
                .expect("province frames")
                .ids()
                .count(),
        ),
        (
            "country_frames",
            snapshot
                .table::<CountryFrameTable>()
                .expect("country frames")
                .ids()
                .count(),
        ),
    ])
}

#[test]
fn a_world_with_ai_tables_saved_and_loaded_plays_on_the_same() {
    let db = base_db();
    let mut original = new_sim(&db, SEED);
    original.run_until(ticks_for_years(1)).expect("a year runs");
    until_remembering(&mut original);
    let held = kept(&original);
    assert!(held.values().all(|rows| *rows > 0), "{held:?}");

    let mut resumed = load(save(&original, &db), &db);
    assert_eq!(resumed.world().hash(), original.world().hash());
    assert_eq!(kept(&resumed), held);
    original
        .run_until(ticks_for_years(5))
        .expect("the original plays on");
    resumed
        .run_until(ticks_for_years(5))
        .expect("the resumed game plays on");
    assert_eq!(resumed.world().hash(), original.world().hash());
    assert_eq!(
        resumed.world().table_hashes(),
        original.world().table_hashes()
    );
}

/// The orders the AI asked for that have run, and how each went.
fn ai_outcomes(sim: &Sim) -> Vec<(String, CommandOutcome)> {
    sim.command_log()
        .sourced()
        .filter(|(_, source)| *source != CommandSource::External)
        .map(|(record, _)| (record.kind.clone(), record.outcome.clone()))
        .collect()
}

/// S3: orders that wait in a save run after the content changed under it: the
/// save names the AI's goals and memory keys, and the new content has one more
/// profile, ahead of the others.
#[test]
fn a_save_with_waiting_ai_orders_plays_on_under_changed_content() {
    let db = base_db();
    let mut original = new_sim(&db, SEED);
    original.run_until(ticks_for_years(1)).expect("a year runs");
    until_remembering(&mut original);
    let bytes = save(&original, &db);
    // What the waiting orders do where nothing changed: the next day runs them.
    let ran = ai_outcomes(&original).len();
    original.step().expect("the waiting orders run");
    let waiting = ai_outcomes(&original).split_off(ran);
    assert!(!waiting.is_empty(), "no order was waiting");
    assert!(
        waiting
            .iter()
            .all(|(_, outcome)| *outcome == CommandOutcome::Applied),
        "{waiting:?}"
    );

    let dir = scratch("one_more_profile");
    fs::write(
        dir.join("profile.jsonc"),
        r#"{ "definitions": [ { "kind": "ai_profile", "id": "a_sleeper", "data": {} } ] }"#,
    )
    .expect("the layer is written");
    let changed = build_db(&[base_layer(), dir]);
    assert_ne!(changed.fingerprint(), db.fingerprint());
    let mut resumed = load(bytes, &changed);
    resumed.step().expect("the waiting orders run");
    assert_eq!(ai_outcomes(&resumed), waiting);
    resumed
        .run_until(ticks_for_years(3))
        .expect("the resumed game plays on");
}

/// The diagnostics of `validate` of the base content and `layer`.
fn diagnostics(name: &str, definitions: &str) -> Vec<Value> {
    let dir = scratch(name);
    fs::write(
        dir.join("extra.jsonc"),
        format!("{{ \"definitions\": [ {definitions} ] }}"),
    )
    .expect("the layer is written");
    let base = base_layer();
    let out = sandbox(&[
        "validate",
        "--content",
        text(&base),
        "--content",
        text(&dir),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, parva_cli::exit::CONTENT, "{}", out.stdout);
    let found = document(&out)["result"]["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .clone();
    assert!(!found.is_empty());
    for diagnostic in &found {
        assert!(diagnostic["file"].is_string(), "{diagnostic}");
        assert!(diagnostic["line"].is_u64(), "{diagnostic}");
        assert!(diagnostic["column"].is_u64(), "{diagnostic}");
    }
    found
}

fn mentions(diagnostics: &[Value], needle: &str) -> bool {
    diagnostics.iter().any(|diagnostic| {
        diagnostic["message"]
            .as_str()
            .is_some_and(|message| message.contains(needle))
    })
}

/// S4: a profile that does not compile, or reads what nothing is bound to, is
/// refused where it is written.
#[test]
fn validate_refuses_a_profile_that_cannot_be_worked_out() {
    diagnostics(
        "profile_syntax",
        r#"{ "kind": "ai_profile", "id": "broken",
             "data": { "actions": { "build": { "score": "16 - site.develpment" } } } }"#,
    );
    let unbound = diagnostics(
        "profile_unbound",
        r#"{ "kind": "ai_profile", "id": "nosy",
             "data": { "actions": { "raise_tax": { "score": "rival.treasury" } } } }"#,
    );
    assert!(mentions(&unbound, "ai_profile `nosy`"), "{unbound:?}");
}

#[test]
fn validate_refuses_an_expression_outside_the_ai_that_reads_a_scope_of_the_ai() {
    let found = diagnostics(
        "modifier_scope",
        r#"{ "kind": "modifier", "id": "spy",
             "data": { "name": "modifier.orderly_realm.name", "amount": "rival.treasury" } }"#,
    );
    assert!(mentions(&found, "may read `actor` only"), "{found:?}");

    let event = |patch: &str| {
        format!(
            r#"{{ "op": "patch", "kind": "event", "id": "harvest_failure",
                 "patch": {{ {patch} }} }}"#
        )
    };
    let immediate = |effect: &str| event(&format!(r#""immediate": [ {effect} ]"#));
    let option = |fields: &str| {
        event(&format!(
            r#""options": [ {{ "id": "a", "label": "event.peasant_demands.concede", {fields} }} ]"#
        ))
    };
    let recurring = |fields: &str| {
        format!(
            r#"{{ "kind": "recurring_action", "id": "tithe",
                 "data": {{ "scope": "actor", "every_days": 30, {fields} }} }}"#
        )
    };
    let set = |target: &str, value: &str| {
        format!(r#"{{ "op": "set", "target": "{target}", "value": "{value}" }}"#)
    };
    let cases = [
        ("trigger", event(r#""trigger": "rival.treasury > 0""#)),
        (
            "nested_trigger",
            event(r#""trigger": { "all": [ "true", { "not": "site.development > 1" } ] }"#),
        ),
        ("read", immediate(&set("actor.treasury", "rival.treasury"))),
        ("write", immediate(&set("site.development", "1"))),
        ("sense", immediate(&set("actor.treasury", "sense.roll"))),
        (
            "condition",
            immediate(&format!(
                r#"{{ "op": "if", "condition": "sense.roll > 1", "then": [ {} ] }}"#,
                set("actor.treasury", "1")
            )),
        ),
        (
            "option_effects",
            option(&format!(
                r#""effects": [ {} ]"#,
                set("actor.stability", "rival.stability")
            )),
        ),
        ("option_trigger", option(r#""trigger": "site.kind == 0""#)),
        ("scope", event(r#""scope": "rival""#)),
        (
            "recurring_effects",
            recurring(&format!(
                r#""effects": [ {} ]"#,
                set("actor.treasury", "rival.treasury")
            )),
        ),
        (
            "recurring_trigger",
            recurring(&format!(
                r#""trigger": "sense.roll > 1", "effects": [ {} ]"#,
                set("actor.treasury", "1")
            )),
        ),
    ];
    for (name, definition) in cases {
        let found = diagnostics(&format!("ai_scope_{name}"), &definition);
        let subject = if name.starts_with("recurring") {
            "recurring_action `tithe`"
        } else {
            "event `harvest_failure`"
        };
        assert!(
            mentions(&found, subject) && mentions(&found, "may read `actor` only"),
            "{name}: {found:?}"
        );
    }
}

/// The same shapes on `actor` are content like any other.
#[test]
fn validate_accepts_effects_and_triggers_that_name_actor_only() {
    let dir = scratch("actor_effects");
    fs::write(
        dir.join("extra.jsonc"),
        r#"{ "definitions": [
  { "op": "patch", "kind": "event", "id": "harvest_failure", "patch": {
      "trigger": { "all": [ "actor.treasury > -100", { "not": "actor.capital.development > 99" } ] },
      "immediate": [ { "op": "if", "condition": "actor.at_war",
                       "then": [ { "op": "add", "target": "actor.capital.development", "value": "1" } ],
                       "otherwise": [ { "op": "set", "target": "actor.treasury", "value": "actor.treasury - 1" } ] },
                     { "op": "trigger_event", "id": "bread_riots", "delay_days": 1 } ] } },
  { "kind": "recurring_action", "id": "tithe", "data": {
      "scope": "actor", "every_days": 30, "trigger": "actor.stability > 1",
      "effects": [ { "op": "add", "target": "actor.treasury", "value": "actor.capital.population / 1000" } ] } }
] }"#,
    )
    .expect("the layer is written");
    let base = base_layer();
    let out = sandbox(&[
        "validate",
        "--content",
        text(&base),
        "--content",
        text(&dir),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_eq!(document(&out)["result"]["errors"], 0, "{}", out.stdout);
    let db = build_db(&[base, dir]);
    let mut sim = new_sim(&db, SEED);
    sim.set_strict(true);
    sim.run_until(ticks_for_years(2)).expect("the content runs");
}

// --- the economy: what is known of the markets and where the AI invests --------

/// The goods of the market in row `market`, by their rows of `market_good`.
fn goods_of(goods: &MarketGoodTable, market: u32) -> Vec<MarketGoodId> {
    goods.by_market(MarketId::new(market, 0)).to_vec()
}

/// The price of the row `good` in the state the deciding of `tick` reads.
fn price_at(db: &ContentDb, good: MarketGoodId, tick: u64) -> Fx {
    let mut sim = new_sim(db, SEED);
    sim.run_until(tick).expect("the run");
    sim.snapshot()
        .table::<MarketGoodTable>()
        .and_then(|goods| goods.get_price(good))
        .expect("a price")
}

/// A country reads the market its land lies in as it is, and the price of a
/// distant one as it was when the news of it left.
#[test]
fn a_country_reads_its_own_market_live_and_a_distant_price_with_its_age() {
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    let map = MarketMap::new().expect("the map lays out markets");
    let routes = MapRoutes::new();
    let start = sim.snapshot();
    let ita = country(&start, "ita");
    let provinces = start.table::<ProvinceTable>().expect("provinces");
    let home = start
        .table::<CountryTable>()
        .and_then(|countries| countries.get_capital(ita))
        .expect("a capital");
    let own: BTreeSet<u32> = provinces
        .by_owner(ita)
        .iter()
        .map(|province| map.market_of[province.index() as usize])
        .collect();
    let (far, delay) = (0u32..)
        .zip(&map.provinces)
        .filter(|(market, _)| !own.contains(market))
        .map(|(market, rows)| {
            let days = routes.news_days(home.index(), rows[0]).expect("news");
            (market, u64::from(days))
        })
        .max_by_key(|(_, days)| *days)
        .expect("a market it has no land in");
    assert!(
        delay >= FRAME_INTERVAL,
        "the news takes {delay} day(s) only"
    );
    let near = map.market_of[home.index() as usize];

    // Day by day until a distant price has moved and the news has not arrived.
    sim.run_until(delay + FRAME_INTERVAL).expect("the run");
    let (stale, value, as_of, truth) = loop {
        sim.step().expect("a day runs");
        assert!(sim.tick() < ticks_for_years(3), "no distant price moved");
        let snapshot = sim.snapshot();
        let goods = snapshot.table::<MarketGoodTable>().expect("goods");
        let knows = knowledge_of(&snapshot, &routes, ita).with_economy(
            &map,
            goods,
            snapshot.table::<WorkplaceTable>().expect("workplaces"),
        );
        let view = PlayerView::new(&snapshot, observer(ita), &knows);

        for row in goods_of(goods, near) {
            let price = view.known(MarketGoodTable::PRICE, row).expect("readable");
            assert_eq!(
                (price.value(), price.age(), price.source()),
                (goods.get_price(row), Some(0), Source::Live)
            );
            let demand: Option<Fx> = view.read(MarketGoodTable::DEMAND, row).expect("readable");
            assert_eq!(demand, goods.get_demand(row));
        }
        let mut moved = None;
        for row in goods_of(goods, far) {
            let price = view.known(MarketGoodTable::PRICE, row).expect("readable");
            assert_eq!(price.source(), Source::Report);
            let age = price.age().expect("news has an age");
            assert!(
                (delay..delay + FRAME_INTERVAL).contains(&age),
                "{age} of {delay}"
            );
            // What is not observed of a distant market stays closed.
            let demand: Option<Fx> = view.read(MarketGoodTable::DEMAND, row).expect("readable");
            assert_eq!(demand, None);
            let truth = goods.get_price(row).expect("a price");
            let value = price.value().expect("a value");
            if value != truth {
                moved = Some((row, value, price.as_of().expect("a day"), truth));
            }
        }
        if let Some(found) = moved {
            break found;
        }
    };
    // The frame of a day holds the state after it.
    assert_eq!(value, price_at(&db, stale, as_of + 1), "as it was then");
    assert_ne!(value, truth);
}

/// Where the computer put its money in ten years, when every country plays as
/// `profile`: how often each workplace was invested in.
#[cfg(feature = "market")]
fn investments(profile: &str) -> BTreeMap<u64, u32> {
    let db = build_db(&[base_layer(), all_play_as(profile)]);
    let mut sim = new_sim(&db, SEED);
    sim.set_strict(true);
    sim.run_until(ticks_for_years(10)).expect("ten years");
    let mut found = BTreeMap::new();
    for record in sim.command_log().records() {
        if record.kind == "sandbox.invest" && record.outcome == CommandOutcome::Applied {
            let workplace = Invest::decode(&mut ByteReader::new(&record.payload))
                .expect("its payload")
                .workplace;
            *found.entry(workplace.to_raw()).or_insert(0) += 1;
        }
    }
    found
}

/// How many of `investments` went into each recipe.
#[cfg(feature = "market")]
fn by_recipe(investments: &BTreeMap<u64, u32>) -> BTreeMap<u32, u32> {
    let sim = new_sim(&base_db(), SEED);
    let snapshot = sim.snapshot();
    let workplaces = snapshot.table::<WorkplaceTable>().expect("workplaces");
    let mut found = BTreeMap::new();
    for (raw, times) in investments {
        let recipe = workplaces
            .get_recipe(id_from_raw(*raw))
            .expect("a workplace");
        *found.entry(recipe).or_insert(0) += times;
    }
    found
}

#[cfg(feature = "market")]
#[test]
fn two_profiles_in_the_same_world_invest_differently() {
    let (builder, expansionist) = (investments("builder"), investments("expansionist"));
    let total = |found: &BTreeMap<u64, u32>| found.values().sum::<u32>();
    assert!(total(&expansionist) > 0, "the expansionist never invested");
    assert!(
        total(&builder) > total(&expansionist),
        "investments: builder {}, expansionist {}",
        total(&builder),
        total(&expansionist)
    );
    assert_ne!(by_recipe(&builder), by_recipe(&expansionist));
}

/// `explain --actor` shows the investment with the score of the live turn and
/// what it was weighed on.
#[cfg(feature = "market")]
#[test]
fn the_explanation_shows_an_investment_with_its_score() {
    const YEARS: i32 = 4;
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    let live = decisions(&mut sim, YEARS);
    let record = live
        .iter()
        .find(|record| {
            record
                .decision
                .chosen
                .iter()
                .any(|option| option.name == "invest")
        })
        .expect("an investment in four years");
    let score = record
        .decision
        .chosen
        .iter()
        .find(|option| option.name == "invest")
        .expect("chosen")
        .score
        .to_string();
    let replay = replay_of("explained_investment", YEARS);
    let row = record.decision.actor & u64::from(u32::MAX);
    let explained = explain(&replay, row, record.tick);
    let invest = explained["decisions"]
        .as_array()
        .expect("decisions")
        .iter()
        .filter(|decision| decision["system"] == "ai")
        .flat_map(|decision| decision["turns"].as_array().expect("turns"))
        .flat_map(|turn| turn["chosen"].as_array().expect("chosen"))
        .find(|candidate| candidate["name"] == "invest")
        .unwrap_or_else(|| panic!("no investment: {explained}"));
    assert_eq!(invest["score"], score.as_str(), "{invest}");
    let features: Vec<&str> = invest["features"]
        .as_array()
        .expect("features")
        .iter()
        .filter_map(|feature| feature["name"].as_str())
        .collect();
    for name in ["price", "shortage"] {
        assert!(features.contains(&name), "{invest}");
    }
    assert!(
        invest["knowledge"].as_array().is_some(),
        "what it read is told: {invest}"
    );
}

/// The room of a workplace.
fn capacity(sim: &Sim, workplace: WorkplaceId) -> Fx {
    sim.snapshot()
        .table::<WorkplaceTable>()
        .and_then(|workplaces| workplaces.get_capacity(workplace))
        .expect("a workplace")
}

/// How developed `province` is.
fn development(sim: &Sim, province: ProvinceId) -> Fx {
    sim.snapshot()
        .table::<ProvinceTable>()
        .and_then(|provinces| provinces.get_development(province))
        .expect("a province")
}

/// The most developed province of `country` that is not its capital, and the
/// first workplace of it (its fields, which every province has).
fn a_workplace_of(snapshot: &Snapshot, country: CountryId) -> (ProvinceId, WorkplaceId) {
    let capital = snapshot
        .table::<CountryTable>()
        .and_then(|countries| countries.get_capital(country))
        .expect("a capital");
    let provinces = snapshot.table::<ProvinceTable>().expect("provinces");
    let province = provinces
        .by_owner(country)
        .iter()
        .copied()
        .filter(|province| *province != capital)
        .max_by_key(|province| provinces.get_development(*province))
        .expect("a province");
    let workplace = snapshot
        .table::<WorkplaceTable>()
        .map(|workplaces| workplaces.by_province(province)[0])
        .expect("a workplace");
    (province, workplace)
}

/// The money the people of `province` hold.
fn wealth_of(sim: &Sim, province: ProvinceId) -> Fx {
    let snapshot = sim.snapshot();
    let cohorts = snapshot.table::<CohortTable>().expect("cohorts");
    cohorts
        .by_home(province)
        .iter()
        .map(|cohort| cohorts.get_wealth(*cohort).expect("a cohort"))
        .sum()
}

/// Hands `country` to a player, so that the AI leaves it alone.
fn take_over(sim: &mut Sim, country: CountryId) {
    let player = SetController { country, ai: false };
    sim.submit(issuer_of(country), 1, player).expect("accepted");
    sim.step().expect("a day runs");
}

/// An investment is paid to the people of the province, takes months, gives the
/// workplace more room and rests it; a save in between goes on the same.
#[test]
fn an_investment_grows_a_workplace_after_months_of_work() {
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    sim.set_strict(true);
    let snapshot = sim.snapshot();
    let ita = country(&snapshot, "ita");
    let fra = country(&snapshot, "fra");
    let (province, workplace) = a_workplace_of(&snapshot, ita);
    let command = Invest { workplace };
    let denial = |sim: &Sim, issuer| {
        sim.can_submit(issuer, &command)
            .map_err(|denial| denial.key)
    };
    assert_eq!(
        denial(&sim, issuer_of(fra)),
        Err("command.not_your_province".to_owned())
    );
    assert_eq!(
        sim.can_submit(
            issuer_of(ita),
            &Invest {
                workplace: WorkplaceId::new(u32::MAX - 1, 0)
            }
        )
        .map_err(|denial| denial.key),
        Err("invest.unknown_workplace".to_owned())
    );

    take_over(&mut sim, ita);
    let before = capacity(&sim, workplace);
    // The same day without the order, to tell what the order alone moved.
    let mut idle = load(save(&sim, &db), &db);
    sim.submit(issuer_of(ita), 2, command).expect("accepted");
    sim.step().expect("a day runs");
    idle.step().expect("a day runs");
    let spent = |sim: &Sim| {
        let cell = CountryTable::treasury_cell(ita);
        ledger::line(sim.world(), cell, CONSTRUCTION).map_or(Fx::ZERO, |line| line.current)
    };
    assert_eq!(
        spent(&sim) - spent(&idle),
        -INVEST_COST,
        "the treasury pays"
    );
    assert_eq!(
        wealth_of(&sim, province) - wealth_of(&idle, province),
        INVEST_COST,
        "the people of the province are paid"
    );
    assert_eq!(capacity(&sim, workplace), before, "it takes months");
    assert_eq!(
        denial(&sim, issuer_of(ita)),
        Err("invest.already_investing".to_owned())
    );
    let snapshot = sim.snapshot();
    let processes = snapshot.table::<ProcessTable>().expect("processes");
    assert!(investment_under_way(processes, workplace).is_some());

    let mut resumed = load(save(&sim, &db), &db);
    assert_eq!(resumed.world().hash(), sim.world().hash());
    sim.run_until(sim.tick() + 300).expect("the work is done");
    resumed
        .run_until(sim.tick())
        .expect("the resumed game plays on");
    assert_eq!(resumed.world().hash(), sim.world().hash());

    assert!(capacity(&sim, workplace) > before);
    assert_eq!(
        denial(&sim, issuer_of(ita)),
        Err("invest.cooldown".to_owned())
    );
}

/// A layer with `definitions` over the base content.
fn layered(name: &str, definitions: &[String]) -> ContentDb {
    let dir = scratch(name);
    fs::write(
        dir.join("patch.jsonc"),
        format!("{{ \"definitions\": [ {} ] }}", definitions.join(",")),
    )
    .expect("the layer is written");
    build_db(&[base_layer(), dir])
}

#[test]
fn an_investment_the_rules_refuse_says_why() {
    let denial = |sim: &Sim, country, workplace| {
        sim.can_submit(issuer_of(country), &Invest { workplace })
            .map_err(|denial| denial.key)
    };
    // A treasury of one gold less than the price, and of the price.
    let price = INVEST_COST.to_int();
    for (treasury, expected) in [
        (price - 1, Err("invest.no_funds".to_owned())),
        (price, Ok(())),
    ] {
        let patch = format!(
            r#"{{ "op": "patch", "kind": "country", "id": "ita", "patch": {{ "treasury": {treasury} }} }}"#
        );
        let db = layered(&format!("treasury_{treasury}"), &[patch]);
        let sim = new_sim(&db, SEED);
        let ita = country(&sim.snapshot(), "ita");
        let (_, workplace) = a_workplace_of(&sim.snapshot(), ita);
        assert_eq!(denial(&sim, ita, workplace), expected, "{treasury}");
    }

    // A workplace as large as its province's development allows.
    let db = base_db();
    let (builder, mut world) = assemble(
        &db,
        SEED,
        SimStart::New {
            scenario: parva_cli::DEFAULT_SCENARIO,
        },
    )
    .expect("the world is built");
    let start = new_sim(&db, SEED).snapshot();
    let ita = country(&start, "ita");
    let (province, workplace) = a_workplace_of(&start, ita);
    let most = start
        .table::<ProvinceTable>()
        .and_then(|provinces| provinces.get_development(province))
        .expect("a province")
        * MAX_POSTS_PER_DEVELOPMENT;
    world
        .table_mut::<WorkplaceTable>()
        .expect("workplaces")
        .set_capacity(workplace, most);
    let sim = builder.build(world).expect("the simulation builds");
    assert_eq!(
        denial(&sim, ita, workplace),
        Err("invest.fully_grown".to_owned())
    );

    // A workplace of a province nobody owns.
    let sim = new_sim(&db, SEED);
    let snapshot = sim.snapshot();
    let provinces = snapshot.table::<ProvinceTable>().expect("provinces");
    let workplaces = snapshot.table::<WorkplaceTable>().expect("workplaces");
    let unowned = workplaces
        .ids()
        .find(|workplace| {
            workplaces
                .get_province(*workplace)
                .and_then(|province| provinces.get_owner(province))
                .is_some_and(|owner: CountryId| owner.is_none())
        })
        .expect("a workplace on unowned land");
    assert_eq!(denial(&sim, ita, unowned), Err("invest.unowned".to_owned()));
}

/// The computer does not ask for what its treasury cannot pay for, even when its
/// profile would.
#[test]
fn the_ai_offers_no_investment_it_cannot_pay_for() {
    let patches: Vec<String> = base_db()
        .kind("country")
        .expect("countries")
        .iter()
        .map(|definition| {
            format!(
                r#"{{ "op": "patch", "kind": "country", "id": "{}", "patch": {{ "treasury": 0 }} }}"#,
                definition.id()
            )
        })
        .chain(["balanced", "expansionist", "builder"].iter().map(|profile| {
            format!(
                r#"{{ "op": "patch", "kind": "ai_profile", "id": "{profile}",
                     "patch": {{ "actions": {{ "invest": {{ "when": "true", "score": "1" }} }} }} }}"#
            )
        }))
        .collect();
    let db = layered("penniless", &patches);
    let mut sim = new_sim(&db, SEED);
    sim.set_strict(true);
    // The first turn of every country.
    sim.run_until(40).expect("the run");
    let refused: Vec<&CommandOutcome> = sim
        .command_log()
        .records()
        .iter()
        .filter(|record| {
            record.kind == "sandbox.invest" && record.outcome != CommandOutcome::Applied
        })
        .map(|record| &record.outcome)
        .collect();
    assert!(refused.is_empty(), "{refused:?}");
}

/// An investment adds room for as long as the development of the province
/// allows.
#[test]
fn a_workplace_takes_no_more_than_the_development_allows() {
    let development = Fx::from_int(2);
    let step = development * INVEST_POSTS_PER_DEVELOPMENT;
    let most = development * MAX_POSTS_PER_DEVELOPMENT;
    assert_eq!(grown_capacity(most - step, development), Some(most));
    assert_eq!(grown_capacity(most, development), None);
    assert_eq!(grown_capacity(Fx::ZERO, Fx::ZERO), None);
    // Finished, it fills what is left and never takes room away.
    let one = Fx::from_int(1);
    assert_eq!(finished_capacity(most - step, development), most);
    assert_eq!(finished_capacity(most - one, development), most);
    assert_eq!(finished_capacity(most + one, development), most + one);
}

/// The development of a province falls while an investment that filled it to the
/// ceiling is under way: it still adds what the ceiling then leaves room for.
#[test]
fn an_investment_finished_after_the_development_fell_fills_what_is_left() {
    const FALLS: u64 = 20;
    let db = base_db();
    let start = new_sim(&db, SEED).snapshot();
    let ita = country(&start, "ita");
    let (province, workplace) = a_workplace_of(&start, ita);
    let room = start
        .table::<WorkplaceTable>()
        .and_then(|workplaces| workplaces.get_capacity(workplace))
        .expect("a workplace");
    // Fields of 9000 posts a point under a ceiling of 18000: a little over half
    // the development leaves less room than an investment adds.
    let level = start
        .table::<ProvinceTable>()
        .and_then(|provinces| provinces.get_development(province))
        .expect("a province")
        * Fx::from_ratio(52, 100);
    let mut sim = meddled_sim(&db, Script(vec![(FALLS, Deed::Develop(province, level))]));
    sim.set_strict(true);
    take_over(&mut sim, ita);
    sim.submit(issuer_of(ita), 2, Invest { workplace })
        .expect("accepted");
    sim.run_until(300).expect("the work is done");

    let now = development(&sim, province);
    let after = capacity(&sim, workplace);
    assert!(after > room, "{after} of {room}");
    assert!(
        after < room + level * INVEST_POSTS_PER_DEVELOPMENT,
        "{after}"
    );
    assert!(after <= now * MAX_POSTS_PER_DEVELOPMENT, "{after} at {now}");
}
