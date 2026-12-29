//! The knowledge layer: frames of `#[observed]` columns, what a view answers for
//! them, and what a view cannot be made to answer.

// The fixture tables are public for the generated types; their fields speak for themselves.
#![allow(missing_docs)]

use std::sync::Arc;

use parva_sim::{
    Access, ActorView, AnyColumn, AnyTable, ApplyCtx, CellValue, ColumnMeta, ColumnParts,
    DayCalendar, DecideCtx, Effect, EffectSink, FRAME_COUNT, FRAME_INTERVAL, Fx, KnowledgePolicy,
    KnowledgeView, Known, Observer, PlayerView, RowId, Schedule, Sim, SimBuilder, Snapshot, Source,
    SystemError, SystemSpec, Table, TableAccessError, TableParts, TableVisitor, TruthView,
    ViewCell, World, ensure_frames, knowledge_system,
};

#[derive(parva_sim::Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
pub struct Province {
    #[relation]
    #[observed]
    pub owner: NationId,
    #[observed]
    pub development: Fx,
    pub kind: u8,
    pub population: Fx,
}

#[derive(parva_sim::Table)]
#[table(name = "nation", id = NationId, kind = Static)]
pub struct Nation {
    #[observed]
    pub treasury: Fx,
    #[observed]
    pub at_war: bool,
    pub tax: Fx,
}

#[derive(parva_sim::Table)]
#[table(name = "army", id = ArmyId, kind = Dynamic)]
pub struct Army {
    #[relation]
    pub owner: NationId,
    pub strength: Fx,
}

#[derive(parva_sim::Table)]
#[table(name = "depot", id = DepotId, kind = Static)]
pub struct Depot {
    #[observed]
    pub level: Fx,
}

#[derive(parva_sim::Table)]
#[table(name = "port", id = PortId, kind = Static)]
pub struct Port {
    #[observed]
    pub level: Fx,
}

#[derive(parva_sim::Table)]
#[table(name = "road", id = RoadId, kind = Static)]
pub struct Road {
    #[observed]
    pub level: Fx,
}

/// What a decide system's actor knew, written down.
#[derive(parva_sim::Table)]
#[table(name = "report", id = ReportId, kind = Static)]
pub struct Report {
    pub tick: u64,
    pub owner: u64,
    pub as_of: u64,
}

const NATIONS: u32 = 4;
const PROVINCES: u32 = 12;

fn nation(slot: u32) -> NationId {
    NationId::new(slot, 0)
}

fn province(slot: u32) -> ProvinceId {
    ProvinceId::new(slot, 0)
}

/// Every observed cell changes every tick, so a frame can only hold the values
/// of its own tick.
fn churn(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let tick = i64::try_from(ctx.tick()).unwrap_or(0);
    let provinces = ctx.table_mut::<ProvinceTable>()?;
    for id in provinces.ids().collect::<Vec<_>>() {
        let slot = i64::from(id.index());
        let owner = nation(u32::try_from((tick + slot) % i64::from(NATIONS)).unwrap_or(0));
        provinces.set_owner(id, owner);
        provinces.set_development(id, Fx::from_int(tick * 10_000 + slot));
    }
    let nations = ctx.table_mut::<NationTable>()?;
    for id in nations.ids().collect::<Vec<_>>() {
        let slot = i64::from(id.index());
        nations.set_treasury(id, Fx::from_int(tick * 100 + slot));
        nations.set_at_war(id, (tick / 3 + slot) % 2 == 0);
    }
    Ok(())
}

fn test_world(provinces: u32) -> World {
    let mut lands = ProvinceTable::new();
    for slot in 0..provinces {
        lands
            .insert(Province {
                owner: nation(slot % NATIONS),
                development: Fx::from_int(-i64::from(slot) - 1),
                kind: u8::try_from(slot % 3).unwrap(),
                population: Fx::from_int(i64::from(slot) * 7),
            })
            .unwrap();
    }
    let mut nations = NationTable::new();
    for slot in 0..NATIONS {
        nations
            .insert(Nation {
                treasury: Fx::from_int(-i64::from(slot) - 1),
                at_war: false,
                tax: Fx::from_int(i64::from(slot)),
            })
            .unwrap();
    }
    let mut armies = ArmyTable::new();
    for slot in 0..8 {
        armies
            .insert(Army {
                owner: nation(slot % NATIONS),
                strength: Fx::from_int(i64::from(slot)),
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(lands).unwrap();
    world.insert(nations).unwrap();
    world.insert(armies).unwrap();
    ensure_frames::<ProvinceTable>(&mut world).unwrap();
    ensure_frames::<NationTable>(&mut world).unwrap();
    world
}

fn churn_system() -> SystemSpec {
    SystemSpec::exclusive(
        "churn",
        Schedule::daily(),
        Access::new()
            .write::<ProvinceTable>()
            .write::<NationTable>(),
        churn,
    )
}

fn builder() -> SimBuilder {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(churn_system())
        .unwrap()
        .add_system(knowledge_system::<ProvinceTable>())
        .unwrap()
        .add_system(knowledge_system::<NationTable>())
        .unwrap();
    builder
}

fn test_sim(world: World) -> Sim {
    builder().build(world).unwrap()
}

/// News of every foreign row takes `delay` days.
struct Delayed(Option<u32>);

impl KnowledgePolicy for Delayed {
    fn delay(&self, _: Observer, _: &str, _: u32) -> Option<u32> {
        self.0
    }
}

/// Province 1 is a neighbour, province 2 and army rows 0 and 4 are owned, and
/// the kind of terrain is no secret; everything else takes five days.
struct Borders;

impl KnowledgePolicy for Borders {
    fn owns(&self, observer: Observer, table: &str, row: u32) -> bool {
        observer.row == 0
            && match table {
                "province" => row == 2,
                "army" => row.is_multiple_of(NATIONS),
                _ => false,
            }
    }

    fn sees(&self, _: Observer, table: &str, row: u32) -> bool {
        table == "province" && row == 1
    }

    fn public(&self, table: &str, column: &str) -> bool {
        (table, column) == ("province", "kind")
    }

    fn delay(&self, _: Observer, _: &str, _: u32) -> Option<u32> {
        Some(5)
    }
}

fn me() -> Observer {
    Observer::new::<NationTable>(nation(0))
}

/// The truth at the end of every tick run so far; `0` is the world before them.
struct History {
    initial: Snapshot,
    ticks: Vec<Snapshot>,
}

impl History {
    fn run(sim: &mut Sim, ticks: u64) -> History {
        let initial = sim.snapshot();
        let mut history = History {
            initial,
            ticks: Vec::new(),
        };
        for _ in 0..ticks {
            sim.step().unwrap();
            history.ticks.push(sim.snapshot());
        }
        history
    }

    /// The state a reader at tick `now` reads.
    fn at(&self, now: u64) -> &Snapshot {
        match now {
            0 => &self.initial,
            _ => &self.ticks[usize::try_from(now - 1).unwrap()],
        }
    }

    /// The state the frame of tick `sample` holds; before tick 0, the one the
    /// world was created with.
    fn frame(&self, sample: i64) -> &Snapshot {
        match u64::try_from(sample) {
            Ok(tick) => self.at(tick + 1),
            Err(_) => &self.initial,
        }
    }
}

/// The sample a report of `delay` read at `now` must be of.
fn expected_sample(now: u64, delay: Option<u32>) -> i64 {
    let every = i64::try_from(FRAME_INTERVAL).unwrap();
    let now = i64::try_from(now).unwrap();
    let newest = (now - 1).div_euclid(every) * every;
    let oldest = newest - (i64::from(FRAME_COUNT) - 1) * every;
    delay.map_or(oldest, |delay| {
        (((now - i64::from(delay)).div_euclid(every)) * every).clamp(oldest, newest)
    })
}

fn truth_of<T: Table>(snapshot: &Snapshot) -> &T {
    TruthView::for_devtools(snapshot).table::<T>().unwrap()
}

#[test]
fn a_known_value_is_the_truth_of_its_frame_and_its_age_is_the_delay() {
    let mut sim = test_sim(test_world(PROVINCES));
    let history = History::run(&mut sim, 300);
    let delays = [
        Some(0),
        Some(1),
        Some(2),
        Some(3),
        Some(4),
        Some(5),
        Some(8),
        Some(13),
        Some(64),
        Some(124),
        Some(127),
        Some(128),
        Some(10_000),
        None,
    ];
    let nows = [1, 2, 4, 5, 8, 9, 40, 127, 128, 129, 130, 131, 200, 299, 300];
    let mut exact = 0;
    for now in nows {
        for delay in delays {
            let policy = Delayed(delay);
            let view = PlayerView::new(history.at(now), me(), &policy);
            let sample = expected_sample(now, delay);
            let frame = history.frame(sample);
            let as_of = u64::try_from(sample).unwrap_or(0);
            let age = now - as_of;
            // The age is the delay, up to one frame interval more; news that
            // old or older than the kept frames reads as the oldest frame.
            if let Some(delay) = delay.map(u64::from)
                && sample >= 0
                && (1..=124).contains(&delay)
            {
                assert!(
                    (delay..delay + FRAME_INTERVAL).contains(&age),
                    "now {now} delay {delay}: age {age}"
                );
                if (now - delay).is_multiple_of(FRAME_INTERVAL) {
                    assert_eq!(age, delay);
                    exact += 1;
                }
            }
            for slot in 0..PROVINCES {
                let id = province(slot);
                let owner = view.known(ProvinceTable::OWNER, id).unwrap();
                assert_eq!(owner.source(), Source::Report);
                assert_eq!(owner.as_of(), Some(as_of), "now {now} delay {delay:?}");
                assert_eq!(owner.age(), Some(age));
                assert_eq!(
                    owner.value(),
                    truth_of::<ProvinceTable>(frame).get_owner(id)
                );
                assert_eq!(
                    view.known(ProvinceTable::DEVELOPMENT, id).unwrap().value(),
                    truth_of::<ProvinceTable>(frame).get_development(id)
                );
            }
            for slot in 1..NATIONS {
                let id = nation(slot);
                assert_eq!(
                    view.known(NationTable::TREASURY, id).unwrap().value(),
                    truth_of::<NationTable>(frame).get_treasury(id)
                );
                assert_eq!(
                    view.known(NationTable::AT_WAR, id).unwrap().value(),
                    truth_of::<NationTable>(frame).get_at_war(id)
                );
            }
        }
    }
    assert!(exact > 10, "the exact case was exercised: {exact}");
}

#[test]
fn own_rows_seen_rows_and_public_columns_are_read_as_they_are() {
    let mut sim = test_sim(test_world(PROVINCES));
    let history = History::run(&mut sim, 30);
    let now = history.at(30);
    let policy = Borders;
    let view = PlayerView::new(now, me(), &policy);
    let provinces = truth_of::<ProvinceTable>(now);
    let nations = truth_of::<NationTable>(now);

    // The observer's own row, and rows the policy says it owns.
    let mine = view.known(NationTable::TREASURY, nation(0)).unwrap();
    assert_eq!(mine.source(), Source::Live);
    assert_eq!((mine.age(), mine.as_of()), (Some(0), Some(30)));
    assert_eq!(mine.value(), nations.get_treasury(nation(0)));
    assert_eq!(
        view.read(NationTable::TAX, nation(0)).unwrap(),
        nations.get_tax(nation(0))
    );
    assert_eq!(view.read(NationTable::TAX, nation(1)).unwrap(), None);
    assert_eq!(
        view.read(ProvinceTable::POPULATION, province(2)).unwrap(),
        provinces.get_population(province(2))
    );

    // A neighbour: its observed columns only.
    let seen = view.known(ProvinceTable::OWNER, province(1)).unwrap();
    assert_eq!(seen.source(), Source::Live);
    assert_eq!(seen.value(), provinces.get_owner(province(1)));
    assert_eq!(
        view.read(ProvinceTable::DEVELOPMENT, province(1)).unwrap(),
        provinces.get_development(province(1))
    );
    assert_eq!(
        view.read(ProvinceTable::POPULATION, province(1)).unwrap(),
        None
    );

    // A foreign row: a report, and no live cell but the public ones.
    let far = view.known(ProvinceTable::OWNER, province(3)).unwrap();
    assert_eq!(far.source(), Source::Report);
    assert!(far.age().unwrap() >= 5);
    assert_eq!(
        view.read(ProvinceTable::DEVELOPMENT, province(3)).unwrap(),
        None
    );
    assert_eq!(
        view.read(ProvinceTable::KIND, province(3)).unwrap(),
        provinces.get_kind(province(3))
    );

    // The observer's rows, and the rows there are to ask about.
    assert!(view.owns::<NationTable>(nation(0)));
    assert!(!view.owns::<NationTable>(nation(1)));
    assert_eq!(view.owned::<ProvinceTable>().unwrap(), [province(2)]);
    let armies = view.owned_by(ArmyTable::BY_OWNER, nation(0)).unwrap();
    assert_eq!(armies, [ArmyId::new(0, 0), ArmyId::new(4, 0)]);
    assert_eq!(view.owned::<ArmyTable>().unwrap(), armies);
    assert!(
        view.owned_by(ArmyTable::BY_OWNER, nation(1))
            .unwrap()
            .is_empty(),
        "another nation's armies are not listed"
    );
    assert_eq!(
        view.read(ArmyTable::STRENGTH, ArmyId::new(4, 0)).unwrap(),
        Some(Fx::from_int(4))
    );
    assert_eq!(
        view.read(ArmyTable::STRENGTH, ArmyId::new(1, 0)).unwrap(),
        None
    );
    assert_eq!(
        view.read(ArmyTable::STRENGTH, ArmyId::new(4, 9)).unwrap(),
        None,
        "a stale id reads nothing"
    );
    assert_eq!(
        view.subjects::<ProvinceTable>().unwrap().len(),
        PROVINCES as usize
    );
}

/// What the actor of nation 0 knows of province 3, written to the report row.
fn scout(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let policy = Delayed(Some(6));
    let view = ActorView::new(ctx, me(), &policy);
    let owner = view.known(ProvinceTable::OWNER, province(3))?;
    out.emit(
        0,
        WriteReport {
            tick: ctx.tick(),
            owner: owner.value().map_or(u64::MAX, |id| id.to_raw()),
            as_of: owner.as_of().unwrap_or(u64::MAX),
        },
    );
    Ok(())
}

struct WriteReport {
    tick: u64,
    owner: u64,
    as_of: u64,
}

impl Effect for WriteReport {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let _ = ctx.table_mut::<ReportTable>()?.insert(Report {
            tick: self.tick,
            owner: self.owner,
            as_of: self.as_of,
        });
        Ok(())
    }
}

#[test]
fn an_actor_in_a_decide_system_knows_what_the_published_snapshot_shows() {
    let mut world = test_world(PROVINCES);
    world.insert(ReportTable::new()).unwrap();
    let mut builder = builder();
    builder
        .add_system(SystemSpec::decide(
            "scout",
            Schedule::daily(),
            Access::new()
                .read::<ProvinceTable>()
                .read::<ProvinceFrameTable>()
                .write::<ReportTable>(),
            scout,
        ))
        .unwrap();
    let mut sim = builder.build(world).unwrap();
    let history = History::run(&mut sim, 60);
    let reports = truth_of::<ReportTable>(history.at(60));
    assert_eq!(reports.len(), 60);
    for id in reports.ids() {
        let report = reports.get(id).unwrap();
        let policy = Delayed(Some(6));
        let view = PlayerView::new(history.at(report.tick), me(), &policy);
        let owner = view.known(ProvinceTable::OWNER, province(3)).unwrap();
        assert_eq!(
            (report.owner, report.as_of),
            (owner.value().unwrap().to_raw(), owner.as_of().unwrap()),
            "tick {}",
            report.tick
        );
    }
}

fn undeclared(ctx: &DecideCtx<'_>, _: &mut EffectSink) -> Result<(), SystemError> {
    // Which cells are read as they are does not depend on what was declared.
    let borders = Borders;
    let view = ActorView::new(ctx, me(), &borders);
    assert!(view.reads_live("province", "owner", 1));
    assert!(!view.reads_live("province", "owner", 3));
    assert!(view.is_observed("province"));
    assert!(view.require_reports().is_err());

    let policy = Delayed(Some(6));
    let view = ActorView::new(ctx, me(), &policy);
    view.known(ProvinceTable::OWNER, province(3))?;
    Ok(())
}

#[test]
fn an_actor_view_reads_only_the_declared_tables() {
    let mut builder = builder();
    builder
        .add_system(SystemSpec::decide(
            "undeclared",
            Schedule::daily(),
            Access::new().read::<ProvinceTable>(),
            undeclared,
        ))
        .unwrap();
    let mut sim = builder.build(test_world(PROVINCES)).unwrap();
    let error = sim.step().unwrap_err().to_string();
    assert!(error.contains("province_frames"), "{error}");

    // The same through a snapshot of a world without frames.
    let mut world = World::new();
    world.insert(ProvinceTable::new()).unwrap();
    let snapshot = world.snapshot();
    let policy = Delayed(Some(6));
    let view = PlayerView::new(&snapshot, me(), &policy);
    assert_eq!(
        view.known(ProvinceTable::OWNER, province(3)).unwrap_err(),
        TableAccessError::Missing {
            table: "province_frames"
        }
    );
}

/// What a save of `table` holds, the way the engine visits it.
fn parts_of<T: Table>(table: &T) -> TableParts {
    #[derive(Default)]
    struct Collect {
        columns: Vec<ColumnParts>,
        scalars: Vec<(&'static str, u64)>,
    }
    impl TableVisitor for Collect {
        fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
            let mut cells = Vec::new();
            for chunk in 0..column.chunk_count() {
                column.write_chunk(chunk, &mut cells);
            }
            self.columns.push(ColumnParts {
                name: meta.name.to_owned(),
                chunk_rows: u32::try_from(column.chunk_rows()).unwrap(),
                cells,
            });
        }

        fn scalar(&mut self, name: &'static str, value: u64) {
            self.scalars.push((name, value));
        }
    }
    let mut collect = Collect::default();
    table.visit(&mut collect);
    let scalar = |wanted: &str| {
        collect
            .scalars
            .iter()
            .find(|(name, _)| *name == wanted)
            .map(|(_, value)| u32::try_from(*value).unwrap())
            .unwrap()
    };
    let mut columns = collect.columns.clone().into_iter();
    TableParts {
        generations: columns.next().unwrap(),
        links: columns.next().unwrap(),
        free_head: scalar("$free_head"),
        live: scalar("$live"),
        columns: columns.collect(),
    }
}

/// The world a save of `snapshot` would load into.
fn reload(snapshot: &Snapshot) -> World {
    fn copy<T: Table>(snapshot: &Snapshot, world: &mut World) {
        let table = T::restore(&parts_of(snapshot.table::<T>().unwrap())).unwrap();
        world.insert(table).unwrap();
    }
    let mut world = World::new();
    copy::<ProvinceTable>(snapshot, &mut world);
    copy::<NationTable>(snapshot, &mut world);
    copy::<ArmyTable>(snapshot, &mut world);
    copy::<ProvinceFrameTable>(snapshot, &mut world);
    copy::<NationFrameTable>(snapshot, &mut world);
    world.set_tick(snapshot.tick());
    world
}

/// Everything nation 0 knows, for a few delays.
fn everything_known(snapshot: &Snapshot) -> Vec<(Known<NationId>, Known<Fx>, Known<Fx>)> {
    let mut known = Vec::new();
    for delay in [Some(0), Some(7), Some(50), Some(127), None] {
        let policy = Delayed(delay);
        let view = PlayerView::new(snapshot, me(), &policy);
        for id in view.subjects::<ProvinceTable>().unwrap() {
            let owner = view.known(ProvinceTable::OWNER, id).unwrap();
            let treasury = view
                .known(NationTable::TREASURY, nation(id.index() % NATIONS))
                .unwrap();
            let development = view.known(ProvinceTable::DEVELOPMENT, id).unwrap();
            known.push((owner, development, treasury));
        }
    }
    known
}

#[test]
fn a_world_back_from_a_save_knows_the_same() {
    for saved_at in [3, 150, 201] {
        let mut sim = test_sim(test_world(PROVINCES));
        sim.run(saved_at).unwrap();
        let saved = sim.snapshot();
        let loaded = reload(&saved);
        assert_eq!(loaded.hash(), saved.hash());
        let mut resumed = test_sim(loaded);
        assert_eq!(
            everything_known(&resumed.snapshot()),
            everything_known(&saved)
        );
        for _ in 0..150 {
            sim.step().unwrap();
            resumed.step().unwrap();
        }
        assert_eq!(resumed.world().hash(), sim.world().hash());
        assert_eq!(
            everything_known(&resumed.snapshot()),
            everything_known(&sim.snapshot())
        );
        assert_eq!(sim.world().hash(), sim.world().hash_from_scratch());
    }
}

#[test]
fn a_world_without_frames_gets_them_filled_with_what_it_holds() {
    let mut world = test_world(PROVINCES);
    // As a migration step leaves it: the tables are there and hold nothing.
    *world.table_mut::<ProvinceFrameTable>().unwrap() = ProvinceFrameTable::new();
    world.set_tick(1001);
    let policy = Delayed(Some(20));
    let snapshot = world.snapshot();
    let view = PlayerView::new(&snapshot, me(), &policy);
    let unknown = view.known(ProvinceTable::OWNER, province(3)).unwrap();
    assert_eq!(unknown.source(), Source::Unknown);
    assert_eq!(
        (unknown.value(), unknown.age(), unknown.as_of()),
        (None, None, None)
    );

    // Tick 1001 is no sample tick: the frames are filled all the same, with the
    // state at its end.
    let mut sim = test_sim(world);
    sim.step().unwrap();
    let filled = sim.snapshot();
    let view = PlayerView::new(&filled, me(), &policy);
    let owner = view.known(ProvinceTable::OWNER, province(3)).unwrap();
    assert_eq!(
        owner.value(),
        truth_of::<ProvinceTable>(&filled).get_owner(province(3))
    );
    assert_eq!(
        owner.age(),
        Some(22),
        "the report says it is as old as the news"
    );
}

#[test]
fn ensure_frames_keeps_a_history_that_is_there() {
    let mut sim = test_sim(test_world(PROVINCES));
    sim.run(40).unwrap();
    let mut world = sim.into_world();
    let hash = world.hash();
    ensure_frames::<ProvinceTable>(&mut world).unwrap();
    ensure_frames::<NationTable>(&mut world).unwrap();
    assert_eq!(world.hash(), hash);

    let mut empty = World::new();
    let error = ensure_frames::<ProvinceTable>(&mut empty).unwrap_err();
    assert_eq!(
        error.to_string(),
        "table `province` is not registered in the world"
    );
}

/// Adds provinces on tick 10, and one more on tick 22.
fn settle(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let count = match ctx.tick() {
        10 => 1,
        22 => 1100,
        _ => return Ok(()),
    };
    let provinces = ctx.table_mut::<ProvinceTable>()?;
    for _ in 0..count {
        let _ = provinces.insert(Province {
            owner: nation(1),
            development: Fx::from_int(5),
            kind: 0,
            population: Fx::ZERO,
        });
    }
    Ok(())
}

#[test]
fn a_row_added_later_is_unknown_in_older_frames_and_wide_tables_widen() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::exclusive(
            "settle",
            Schedule::daily(),
            Access::new().write::<ProvinceTable>(),
            settle,
        ))
        .unwrap()
        .add_system(churn_system())
        .unwrap()
        .add_system(knowledge_system::<ProvinceTable>())
        .unwrap();
    let mut sim = builder.build(test_world(PROVINCES)).unwrap();
    let history = History::run(&mut sim, 40);
    let added = province(PROVINCES);
    let known = |now: u64, delay: u32, id: ProvinceId| {
        let policy = Delayed(Some(delay));
        PlayerView::new(history.at(now), me(), &policy)
            .known(ProvinceTable::DEVELOPMENT, id)
            .unwrap()
    };
    // Added on tick 10, first framed on tick 12.
    assert_eq!(known(12, 0, added).source(), Source::Unknown);
    assert_eq!(known(13, 0, added).source(), Source::Report);
    assert_eq!(known(21, 8, added).as_of(), Some(12));
    assert_eq!(known(21, 12, added).source(), Source::Unknown);

    // Tick 22 takes the table past one chunk: the frames are laid out anew and
    // keep what they held.
    assert_eq!(
        history.at(22).table::<ProvinceFrameTable>().unwrap().len(),
        32 * 1024
    );
    assert_eq!(
        history.at(23).table::<ProvinceFrameTable>().unwrap().len(),
        32 * 2048
    );
    for delay in [0, 4, 9, 17, 40] {
        let old = known(22, delay, province(3));
        let new = known(23, delay + 1, province(3));
        assert_eq!(
            (new.value(), new.as_of()),
            (old.value(), old.as_of()),
            "delay {delay}"
        );
    }
    let late = province(1100);
    assert_eq!(known(24, 0, late).source(), Source::Unknown);
    assert_eq!(known(25, 0, late).source(), Source::Report);
    assert_eq!(known(40, 20, late).source(), Source::Unknown);
    assert_eq!(known(40, 0, province(5000)).source(), Source::Unknown);
}

#[test]
fn an_unchanged_value_leaves_its_frame_chunk_alone() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(knowledge_system::<ProvinceTable>())
        .unwrap();
    let mut sim = builder.build(test_world(PROVINCES)).unwrap();
    let before = sim.snapshot();
    let hash = before.hash();
    sim.run(200).unwrap();
    let after = sim.snapshot();
    let column = |snapshot: &Snapshot, name: &str| {
        let frames = snapshot.table::<ProvinceFrameTable>().unwrap();
        frames.column_by_name(name).unwrap().storage_addr()
    };
    for name in ["owner", "development", "recorded"] {
        assert_eq!(column(&before, name), column(&after, name), "{name}");
    }
    assert_eq!(before.hash(), hash);
}

#[test]
fn a_view_of_a_truth_does_not_compile() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/knowledge/*.rs");
}

/// What sampling costs, measured on demand:
///
/// ```text
/// cargo test --release -p parva_sim --test knowledge -- --ignored --nocapture
/// ```
///
/// 30 000 subjects, every observed cell changed before every sample (the worst
/// case: every chunk of the frame is written and hashed again), a snapshot held
/// across the tick (so the write copies its chunks first).
mod sampling_cost {
    #![allow(clippy::disallowed_types)]

    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use parva_sim::{
        Access, ApplyCtx, Boundary, DayCalendar, ExclusiveFn, Fx, Observed, Schedule, SimBuilder,
        SimConfig, Stage, SystemError, SystemSpec, TickObserver, TickPhase, World, ensure_frames,
        knowledge_system,
    };

    const SUBJECTS: u32 = 30_000;
    const SAMPLES: usize = 320;

    macro_rules! subject {
        ($module:ident, $($column:ident => $column_mut:ident),+) => {
            mod $module {
                use super::*;

                #[derive(parva_sim::Table)]
                #[table(name = "subject", id = SubjectId, kind = Static)]
                pub struct Subject {
                    $(#[observed] pub $column: Fx,)+
                }

                pub const COLUMNS: u32 = [$(stringify!($column)),+].len() as u32;

                /// Gives every observed cell a new value.
                pub fn churn(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
                    let value = Fx::from_int(i64::try_from(ctx.tick()).unwrap_or(0) + 1);
                    let table = ctx.table_mut::<SubjectTable>()?;
                    $({
                        let mut column = table.$column_mut();
                        for chunk in 0..column.chunk_count() {
                            column.chunk_mut(chunk).unwrap().fill(value);
                        }
                    })+
                    Ok(())
                }

                pub fn table() -> SubjectTable {
                    let mut table = SubjectTable::new();
                    for _ in 0..SUBJECTS {
                        table.insert(Subject { $($column: Fx::ZERO,)+ }).unwrap();
                    }
                    table
                }
            }
        };
    }

    subject!(one, a => a_column_mut);
    subject!(three, a => a_column_mut, b => b_column_mut, c => c_column_mut);
    subject!(
        six,
        a => a_column_mut,
        b => b_column_mut,
        c => c_column_mut,
        d => d_column_mut,
        e => e_column_mut,
        f => f_column_mut
    );

    /// A relation column: its frame cells are converted to raw ids.
    mod link {
        use super::*;

        #[derive(parva_sim::Table)]
        #[table(name = "subject", id = SubjectId, kind = Static)]
        pub struct Subject {
            #[relation]
            #[observed]
            pub next: SubjectId,
        }

        pub fn table() -> SubjectTable {
            let mut table = SubjectTable::new();
            for slot in 0..SUBJECTS {
                let next = SubjectId::new(slot, 0);
                table.insert(Subject { next }).unwrap();
            }
            table
        }

        /// Every row points one row further.
        pub fn churn(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
            let shift = u32::try_from((ctx.tick() + 1) % u64::from(SUBJECTS)).unwrap();
            let table = ctx.table_mut::<SubjectTable>()?;
            for slot in 0..SUBJECTS {
                let next = SubjectId::new((slot + shift) % SUBJECTS, 0);
                table.set_next(SubjectId::new(slot, 0), next);
            }
            Ok(())
        }
    }

    /// What one tick spent, in the sampling system and in the hash phase.
    #[derive(Clone, Copy, Default)]
    struct Spent {
        sample: Duration,
        hash: Duration,
    }

    struct Timer {
        system: Instant,
        phase: Instant,
        spent: Arc<Mutex<Spent>>,
    }

    impl TickObserver for Timer {
        fn system(&mut self, _: u32, name: &'static str, _: Stage, boundary: Boundary) {
            if name != "knowledge:subject" {
                return;
            }
            match boundary {
                Boundary::Begin => self.system = Instant::now(),
                Boundary::End => self.spent.lock().unwrap().sample = self.system.elapsed(),
            }
        }

        fn phase(&mut self, phase: TickPhase, boundary: Boundary) {
            if phase != TickPhase::Hash {
                return;
            }
            match boundary {
                Boundary::Begin => self.phase = Instant::now(),
                Boundary::End => self.spent.lock().unwrap().hash = self.phase.elapsed(),
            }
        }
    }

    fn median(mut times: Vec<Duration>) -> f64 {
        times.sort_unstable();
        times[times.len() / 2].as_secs_f64() * 1000.0
    }

    /// Median milliseconds of a sample tick: the system, and what writing the
    /// frame adds to the hash phase (sample ticks against the other ticks, whose
    /// hash phase has the subjects alone).
    fn measure<T: Observed>(table: T, churn: Option<ExclusiveFn>) -> (f64, f64) {
        let mut world = World::new();
        world.insert(table).unwrap();
        ensure_frames::<T>(&mut world).unwrap();
        let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(SimConfig {
            record_hashes: false,
            invariant_interval: 0,
            strict: false,
            ..SimConfig::default()
        });
        if let Some(churn) = churn {
            builder
                .add_system(SystemSpec::exclusive(
                    "churn",
                    Schedule::daily(),
                    Access::new().write::<T>(),
                    churn,
                ))
                .unwrap();
        }
        builder.add_system(knowledge_system::<T>()).unwrap();
        let mut sim = builder.build(world).unwrap();
        let spent = Arc::new(Mutex::new(Spent::default()));
        sim.set_observer(Box::new(Timer {
            system: Instant::now(),
            phase: Instant::now(),
            spent: Arc::clone(&spent),
        }));
        sim.world().hash();
        let (mut sampled, mut with_frame, mut without) = (Vec::new(), Vec::new(), Vec::new());
        while sampled.len() < SAMPLES {
            let tick = sim.tick();
            let held = sim.snapshot();
            sim.step().unwrap();
            drop(held);
            let spent = *spent.lock().unwrap();
            if tick.is_multiple_of(parva_sim::FRAME_INTERVAL) {
                sampled.push(spent.sample);
                with_frame.push(spent.hash);
            } else {
                without.push(spent.hash);
            }
        }
        (
            median(sampled),
            (median(with_frame) - median(without)).max(0.0),
        )
    }

    fn report<T: Observed>(table: fn() -> T, columns: u32, churn: ExclusiveFn) {
        for (name, churn) in [("changing", Some(churn)), ("unchanged", None)] {
            let (system, hash) = measure(table(), churn);
            println!(
                "{columns} column(s), {name}: sample {system:.4} ms + hash {hash:.4} ms = {:.4} ms, \
                 {:.4} ms per column",
                system + hash,
                (system + hash) / f64::from(columns),
            );
        }
    }

    #[test]
    #[ignore = "a measurement, run in release on demand"]
    fn a_sample_of_thirty_thousand_rows() {
        report(one::table, one::COLUMNS, one::churn);
        report(three::table, three::COLUMNS, three::churn);
        report(six::table, six::COLUMNS, six::churn);
        println!("relation:");
        report(link::table, 1, link::churn);
    }
}

/// `test_world` with three more observed tables, five in all: more than a view keeps at hand.
/// They are added so that the order of their names is not the order they were added in.
fn world_of_five_observed_tables() -> World {
    let mut world = test_world(PROVINCES);
    let mut roads = RoadTable::new();
    let mut ports = PortTable::new();
    let mut depots = DepotTable::new();
    for slot in 0..2 {
        let level = i64::from(slot);
        roads
            .insert(Road {
                level: Fx::from_int(30 + level),
            })
            .unwrap();
        ports
            .insert(Port {
                level: Fx::from_int(20 + level),
            })
            .unwrap();
        depots
            .insert(Depot {
                level: Fx::from_int(10 + level),
            })
            .unwrap();
    }
    world.insert(roads).unwrap();
    world.insert(ports).unwrap();
    world.insert(depots).unwrap();
    ensure_frames::<RoadTable>(&mut world).unwrap();
    ensure_frames::<PortTable>(&mut world).unwrap();
    ensure_frames::<DepotTable>(&mut world).unwrap();
    world
}

/// `cell` says in one look what `reads_live` and `known_cell` say in two.
fn assert_cells_agree(view: &KnowledgeView<'_>) {
    let columns = [
        ("province", "owner"),
        ("province", "development"),
        ("province", "kind"),
        ("province", "recorded"),
        ("province", "nothing"),
        ("nation", "treasury"),
        ("army", "strength"),
        ("depot", "level"),
        ("port", "level"),
        ("road", "level"),
        ("road", "owner"),
        ("nothing", "level"),
    ];
    for (table, column) in columns {
        for row in [0, 1, 2, 3, PROVINCES, u32::MAX] {
            let expected = if view.reads_live(table, column, row) {
                ViewCell::Live
            } else {
                view.known_cell(table, column, row)
                    .map_or(ViewCell::Unknown, |(cell, as_of)| {
                        ViewCell::Report(cell, as_of)
                    })
            };
            assert_eq!(
                view.cell(table, column, row),
                expected,
                "{table}.{column}[{row}]"
            );
        }
    }
}

#[test]
fn a_view_answers_for_more_observed_tables_than_it_keeps_at_hand() {
    let snapshot = world_of_five_observed_tables().snapshot();
    for policy in [&Borders as &dyn KnowledgePolicy, &Delayed(Some(6))] {
        let view = PlayerView::new(&snapshot, me(), policy);
        assert_cells_agree(&view);
        for table in ["depot", "nation", "port", "province", "road"] {
            assert!(view.is_observed(table), "{table}");
        }
        assert!(!view.is_observed("army"));
        view.require_reports().unwrap();
        // The first and the last by name: one at hand, one looked up.
        let depot = view.known(DepotTable::LEVEL, DepotId::new(1, 0)).unwrap();
        let road = view.known(RoadTable::LEVEL, RoadId::new(1, 0)).unwrap();
        assert_eq!(
            (depot.source(), depot.value()),
            (Source::Report, Some(Fx::from_int(11)))
        );
        assert_eq!(
            (road.source(), road.value()),
            (Source::Report, Some(Fx::from_int(31)))
        );
        let road_cell = view.cell("road", "level", 1);
        assert_eq!(
            road_cell,
            ViewCell::Report(CellValue::Fx(Fx::from_int(31)), 0)
        );
    }
}

/// An actor that declared the frames of the provinces and of no other table.
fn partly_declared(ctx: &DecideCtx<'_>, _: &mut EffectSink) -> Result<(), SystemError> {
    let policy = Delayed(Some(6));
    let view = ActorView::new(ctx, me(), &policy);
    assert_cells_agree(&view);
    // Row 1 of each: not the observer's own, which would be read as it is.
    for (table, column) in [
        ("depot", "level"),
        ("nation", "treasury"),
        ("port", "level"),
        ("road", "level"),
    ] {
        assert!(view.is_observed(table), "{table}");
        assert_eq!(view.cell(table, column, 1), ViewCell::Unknown, "{table}");
    }
    assert!(matches!(
        view.cell("province", "owner", 3),
        ViewCell::Report(..)
    ));
    // The first frames by name that may not be read, whatever order they were added in.
    assert!(matches!(
        view.require_reports(),
        Err(TableAccessError::Undeclared {
            table: "depot_frames",
            ..
        })
    ));
    for (table, known) in [
        (
            "depot_frames",
            view.known(DepotTable::LEVEL, DepotId::new(0, 0)).map(drop),
        ),
        (
            "road_frames",
            view.known(RoadTable::LEVEL, RoadId::new(0, 0)).map(drop),
        ),
    ] {
        assert!(
            matches!(known, Err(TableAccessError::Undeclared { table: named, .. }) if named == table),
            "{table}: {known:?}"
        );
    }
    Ok(())
}

#[test]
fn what_is_kept_at_hand_is_no_more_readable_than_what_is_looked_up() {
    let mut builder = builder();
    builder
        .add_system(SystemSpec::decide(
            "partly",
            Schedule::daily(),
            Access::new()
                .read::<ProvinceTable>()
                .read::<ProvinceFrameTable>(),
            partly_declared,
        ))
        .unwrap();
    builder
        .build(world_of_five_observed_tables())
        .unwrap()
        .step()
        .unwrap();
}
