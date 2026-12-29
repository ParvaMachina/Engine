//! The ceilings of the two tables, and what a save is told about them.

mod common;

use std::sync::Arc;

use common::{BedId, Garden, GardenerId, VOCABULARY, entries};
use parva_ai::{
    AiGoalTable, AiMemoryTable, Forget, MAX_GOALS, MAX_MEMORIES, Remember, Verdict, access,
    add_tables, row_ref_columns,
};
use parva_sim::{
    DayCalendar, DecideCtx, EffectSink, Fx, Reflect, Schedule, Sim, SimBuilder, SystemError,
    SystemSpec, TagSource, TaggedRow, World,
};

fn gardener(slot: u32) -> TaggedRow {
    TaggedRow::of(GardenerId::new(slot, 0))
}

#[test]
fn an_actor_holds_the_goals_that_matter_most_and_no_more() {
    let mut garden = Garden::new(1, 20);
    // Bed `n` is the `n`th driest.
    garden.beds = (0..20).map(|bed| (30 + i64::from(bed), 0, false)).collect();
    let (mut sim, journal) = garden.journalled();
    sim.run(100).unwrap();
    let entries = entries(&journal);
    let first = entries.iter().find(|entry| entry.strategy).unwrap();
    let chosen: Vec<u64> = first
        .report
        .ranked
        .iter()
        .filter(|ranked| ranked.verdict == Verdict::Chosen)
        .map(|ranked| ranked.target.unwrap().raw)
        .collect();
    assert_eq!(chosen, [0, 1, 2, 3, 4, 5, 6, 7]);
    let goals = sim.world().table::<AiGoalTable>().unwrap();
    assert_eq!(goals.len(), MAX_GOALS as usize);
    assert_eq!(goals.of(gardener(0)).len(), MAX_GOALS as usize);
}

/// At tick 0 one actor of each of two tables is told to remember 40 subjects,
/// each a little longer than the one before; at tick 1 one of them is written
/// again and one forgotten.
fn remember(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let actors = [gardener(0), TaggedRow::of(BedId::new(0, 0))];
    let entry = |actor, subject: u32, value: i64, lifetime: u64| Remember {
        actor,
        key: 0,
        subject: Some(TaggedRow::of(BedId::new(subject, 0))),
        value: Fx::from_int(value),
        lifetime,
    };
    match ctx.tick() {
        0 => {
            for actor in actors {
                for subject in 0..40 {
                    out.emit(
                        actor.raw,
                        entry(actor, subject, 1, 100 + u64::from(subject)),
                    );
                }
            }
        }
        1 => {
            out.emit(actors[0].raw, entry(actors[0], 20, 7, 500));
            out.emit(
                actors[0].raw,
                Forget {
                    actor: actors[0],
                    key: 0,
                    subject: Some(TaggedRow::of(BedId::new(21, 0))),
                },
            );
        }
        _ => {}
    }
    Ok(())
}

fn remembering() -> Sim {
    let mut world = World::new();
    add_tables(&mut world).unwrap();
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::decide(
            "remember",
            Schedule::daily(),
            access(parva_sim::Access::new()),
            remember,
        ))
        .unwrap();
    builder.build(world).unwrap()
}

#[test]
fn a_full_memory_drops_what_expires_soonest() {
    let mut sim = remembering();
    sim.run(1).unwrap();
    let subjects = |sim: &Sim, actor| {
        let memory = sim.world().table::<AiMemoryTable>().unwrap();
        let mut subjects: Vec<u64> = memory
            .of(actor)
            .iter()
            .map(|entry| entry.subject.unwrap().raw)
            .collect();
        subjects.sort_unstable();
        subjects
    };
    // Two tables, one raw id: each actor its own memory, both full.
    let bed = TaggedRow::of(BedId::new(0, 0));
    for actor in [gardener(0), bed] {
        assert_eq!(subjects(&sim, actor), (8..40).collect::<Vec<u64>>());
    }
    assert_eq!(
        sim.world().table::<AiMemoryTable>().unwrap().len(),
        2 * MAX_MEMORIES as usize
    );

    sim.run(1).unwrap();
    let memory = sim.world().table::<AiMemoryTable>().unwrap();
    let entry = memory
        .recall(gardener(0), 0, Some(TaggedRow::of(BedId::new(20, 0))), 2)
        .unwrap();
    // Written over, not added.
    assert_eq!((entry.value, entry.updated_at), (Fx::from_int(7), 1));
    assert_eq!(memory.of(gardener(0)).len(), MAX_MEMORIES as usize - 1);
    assert_eq!(memory.of(bed).len(), MAX_MEMORIES as usize);
}

#[test]
fn a_save_is_told_of_every_row_reference_and_index_column() {
    let metas = [AiGoalTable::table_meta(), AiMemoryTable::table_meta()];
    let column = |table: &str, name: &str| {
        metas
            .iter()
            .find(|meta| meta.name == table)
            .and_then(|meta| meta.column(name))
            .unwrap_or_else(|| panic!("{table}.{name}"))
    };
    for declared in row_ref_columns() {
        assert!(["u64", "RawRef"].contains(&column(declared.table, declared.column).ty));
        match declared.source {
            TagSource::Column(name) => assert_eq!(column(declared.table, name).ty, "u32"),
            TagSource::KeyGeneration(name) => {
                assert_eq!(column(declared.table, name).ty, "RawRef");
            }
            TagSource::Related { .. } => panic!("no related source"),
        }
    }
    for (table, name, kind, ids) in VOCABULARY.content_columns() {
        assert_eq!(column(table, name).ty, "u32");
        match kind {
            "ai_goal_kind" => assert_eq!(ids, ["keep_green"]),
            "ai_memory_key" => assert_eq!(ids, ["water", "fetch", "fetched"]),
            other => panic!("{other}"),
        }
    }
}
