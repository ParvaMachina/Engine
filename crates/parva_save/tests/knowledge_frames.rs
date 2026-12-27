//! The frames of observed columns (`parva_sim::knowledge`) through a real save:
//! written to a file, loaded again, they are the same state, a view of the
//! loaded world knows what it knew, and a resumed run goes on as the
//! uninterrupted one does.

use std::sync::Arc;

use parva_save::{
    Expect, Limits, LoadedSave, SaveIdentity, SaveOptions, TableRegistry, encode_sim, load_save,
    write_save_file,
};
use parva_sim::{
    Access, AnyTable, ApplyCtx, CellValue, DayCalendar, Fx, KnowledgePolicy, Known, Observer,
    PlayerView, RawRef, RowId, Schedule, Sim, SimBuilder, Snapshot, Source, SystemError,
    SystemSpec, Table, World, ensure_frames, knowledge_system,
};

#[derive(Table)]
#[table(name = "nation", id = NationId, kind = Static)]
struct Nation {
    #[observed]
    treasury: Fx,
}

#[derive(Table)]
#[table(name = "army", id = ArmyId, kind = Dynamic)]
struct Army {
    strength: Fx,
}

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
struct Province {
    /// A target that keeps generation 0.
    #[relation]
    #[observed]
    owner: NationId,
    /// A target whose slots are reused.
    #[relation]
    #[observed]
    commander: ArmyId,
    #[observed]
    development: Fx,
    #[observed]
    kind: u8,
}

const NATIONS: u32 = 3;
const PROVINCES: u32 = 6;
const ARMIES: u32 = 4;
/// The tick a province is added: older frames have not recorded it.
const SETTLED: u64 = 30;

fn number(value: u64) -> i64 {
    i64::try_from(value).unwrap()
}

/// Every tick the armies turn over and every observed cell moves; some owners
/// and commanders are none.
fn churn(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let tick = ctx.tick();
    let armies = ctx.table_mut::<ArmyTable>()?;
    let oldest = armies.ids().nth((tick % u64::from(ARMIES)) as usize);
    armies.remove(oldest.unwrap());
    let _ = armies.insert(Army {
        strength: Fx::from_int(number(tick)),
    });
    let standing: Vec<ArmyId> = armies.ids().collect();

    let provinces = ctx.table_mut::<ProvinceTable>()?;
    if tick == SETTLED {
        let _ = provinces.insert(Province {
            owner: NationId::new(1, 0),
            commander: ArmyId::NONE,
            development: Fx::from_int(7),
            kind: 1,
        });
    }
    for id in provinces.ids().collect::<Vec<_>>() {
        let turn = tick + u64::from(id.index());
        let owner = match turn % u64::from(NATIONS + 1) {
            none if none == u64::from(NATIONS) => NationId::NONE,
            slot => NationId::new(u32::try_from(slot).unwrap(), 0),
        };
        provinces.set_owner(id, owner);
        let commander = match turn % 5 {
            0 => ArmyId::NONE,
            _ => standing[(turn % u64::from(ARMIES)) as usize],
        };
        provinces.set_commander(id, commander);
        provinces.set_development(id, Fx::from_int(number(tick * 100 + u64::from(id.index()))));
        provinces.set_kind(id, u8::try_from(turn % 200).unwrap());
    }

    let nations = ctx.table_mut::<NationTable>()?;
    for id in nations.ids().collect::<Vec<_>>() {
        nations.set_treasury(id, Fx::from_int(number(tick * 10 + u64::from(id.index()))));
    }
    Ok(())
}

fn test_world() -> World {
    let mut nations = NationTable::new();
    for _ in 0..NATIONS {
        nations.insert(Nation { treasury: Fx::ZERO }).unwrap();
    }
    let mut armies = ArmyTable::new();
    for _ in 0..ARMIES {
        armies.insert(Army { strength: Fx::ONE }).unwrap();
    }
    let mut provinces = ProvinceTable::new();
    for slot in 0..PROVINCES {
        provinces
            .insert(Province {
                owner: NationId::new(slot % NATIONS, 0),
                commander: ArmyId::NONE,
                development: Fx::ZERO,
                kind: 0,
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(nations).unwrap();
    world.insert(armies).unwrap();
    world.insert(provinces).unwrap();
    ensure_frames::<NationTable>(&mut world).unwrap();
    ensure_frames::<ProvinceTable>(&mut world).unwrap();
    world
}

fn sim_around(world: World) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::exclusive(
            "churn",
            Schedule::daily(),
            Access::new()
                .write::<NationTable>()
                .write::<ArmyTable>()
                .write::<ProvinceTable>(),
            churn,
        ))
        .unwrap()
        .add_system(knowledge_system::<NationTable>())
        .unwrap()
        .add_system(knowledge_system::<ProvinceTable>())
        .unwrap();
    builder.build(world).unwrap()
}

fn registry() -> TableRegistry {
    let mut registry = TableRegistry::new();
    registry
        .register::<NationTable>()
        .unwrap()
        .register::<ArmyTable>()
        .unwrap()
        .register::<ProvinceTable>()
        .unwrap()
        .register::<NationFrameTable>()
        .unwrap()
        .register::<ProvinceFrameTable>()
        .unwrap();
    registry
}

/// Writes the save of `sim` to a file and loads what the file holds.
fn save_and_load(sim: &Sim, name: &str) -> LoadedSave {
    let identity = SaveIdentity {
        game_id: "test-game".into(),
        game_version: "0.1.0".into(),
        content_fingerprint: [7; 32],
        map_fingerprint: [9; 32],
    };
    let bytes = encode_sim(sim, &identity, &registry(), &SaveOptions::default()).unwrap();
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    write_save_file(&path, &bytes).unwrap();
    let read = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    load_save(read, &registry(), &Expect::default(), &Limits::default()).unwrap()
}

/// News of every row takes this long; the observer owns nothing.
struct Delayed(Option<u32>);

impl KnowledgePolicy for Delayed {
    fn delay(&self, _: Observer, _: &str, _: u32) -> Option<u32> {
        self.0
    }
}

/// An observer that is none of the nations, so that every value is a report.
fn outsider() -> Observer {
    Observer {
        table: "nation",
        row: 100,
    }
}

#[derive(Debug, PartialEq)]
struct Report {
    owner: Known<NationId>,
    commander: Known<ArmyId>,
    development: Known<Fx>,
    kind: Known<u8>,
}

fn everything_known(snapshot: &Snapshot) -> (Vec<Report>, Vec<Known<Fx>>) {
    let (mut provinces, mut nations) = (Vec::new(), Vec::new());
    for delay in [Some(0), Some(5), Some(63), Some(120), None] {
        let policy = Delayed(delay);
        let view = PlayerView::new(snapshot, outsider(), &policy);
        for id in view.subjects::<ProvinceTable>().unwrap() {
            provinces.push(Report {
                owner: view.known(ProvinceTable::OWNER, id).unwrap(),
                commander: view.known(ProvinceTable::COMMANDER, id).unwrap(),
                development: view.known(ProvinceTable::DEVELOPMENT, id).unwrap(),
                kind: view.known(ProvinceTable::KIND, id).unwrap(),
            });
        }
        for id in view.subjects::<NationTable>().unwrap() {
            nations.push(view.known(NationTable::TREASURY, id).unwrap());
        }
    }
    (provinces, nations)
}

#[test]
fn a_saved_world_loads_with_its_frames_and_goes_on_as_it_would_have() {
    // Before the first wrap, around the added province, and with the ring of
    // frames (128 ticks) turned over more than once.
    for saved_at in [1, 31, 127, 129, 301] {
        let mut straight = sim_around(test_world());
        straight.run(saved_at).unwrap();
        let loaded = save_and_load(&straight, &format!("knowledge-{saved_at}.prvs"));
        assert!(loaded.migration.is_none());
        assert_eq!(loaded.world.hash(), straight.world().hash());
        assert_eq!(
            loaded.world.canonical_bytes(),
            straight.world().canonical_bytes()
        );
        let mut resumed = sim_around(loaded.world);
        loaded.resume.apply_to(&mut resumed);
        assert_eq!(
            everything_known(&resumed.snapshot()),
            everything_known(&straight.snapshot()),
            "saved at {saved_at}"
        );
        for _ in 0..10 {
            straight.run(17).unwrap();
            resumed.run(17).unwrap();
            assert_eq!(resumed.world().hash(), straight.world().hash());
            assert_eq!(
                everything_known(&resumed.snapshot()),
                everything_known(&straight.snapshot()),
                "saved at {saved_at}"
            );
        }
        assert_eq!(resumed.world().hash(), resumed.world().hash_from_scratch());
    }
}

/// The save holds what the test above is about: reused slots, empty relations
/// and rows a frame has not recorded.
#[test]
fn the_saved_frames_hold_generations_empty_relations_and_unrecorded_rows() {
    let mut sim = sim_around(test_world());
    sim.run(40).unwrap();
    let loaded = save_and_load(&sim, "knowledge-cells.prvs");
    let frames = loaded.world.table::<ProvinceFrameTable>().unwrap();
    // An id cell of a frame is the raw id, whatever table it points at.
    let column = frames.column_by_name("commander").unwrap();
    let commanders: Vec<RawRef> = (0..frames.len())
        .map(|row| match column.cell_value(row) {
            Some(CellValue::Id(raw)) => RawRef::from_raw(raw),
            other => panic!("{other:?}"),
        })
        .collect();
    assert!(
        commanders
            .iter()
            .any(|c| !c.is_none() && c.generation() > 0)
    );
    assert!(commanders.contains(&RawRef::NONE));
    let recorded = frames
        .ids()
        .filter(|id| frames.get_recorded(*id) == Some(true))
        .count();
    assert!(recorded > 0 && recorded < frames.len());

    let snapshot = loaded.world.snapshot();
    let policy = Delayed(Some(20));
    let view = PlayerView::new(&snapshot, outsider(), &policy);
    let added = ProvinceId::new(PROVINCES, 0);
    let unknown = view.known(ProvinceTable::OWNER, added).unwrap();
    assert_eq!(unknown.source(), Source::Unknown);
}
