//! A second small game, for what the garden cannot show: goals aimed at rows
//! that are removed, since beds never are, and ties in which the order of names
//! and the order of target rows disagree.

use std::sync::{Arc, Mutex};

use parva_ai::{
    ActionKind, ActionOffer, ActionOffers, AiGoalTable, Budget, Choice, Confirm, GoalKind,
    GoalOffer, GoalOffers, Operator, Profiles, Strategist, Turn, TurnReport, Vocabulary, access,
    add_tables, operation, register_profiles, strategy,
};
use parva_content::{ContentCompiler, KindRegistry, MemorySource, Vfs};
use parva_rules::{ColumnRef, DataSource, Moment, Schema, Value};
use parva_sim::{
    Access, ActorView, ApplyCtx, ByteReader, CanonWriter, Command, DayCalendar, DecideCtx,
    DecodeError, Denial, EffectSink, Fx, Issuer, KnowledgePolicy, Observer, Reflect, Schedule, Sim,
    SimBuilder, Snapshot, SystemError, SystemSpec, TaggedRow, WorkBudget, World,
};

#[derive(parva_sim::Table)]
#[table(name = "idler", id = IdlerId, kind = Static)]
/// The actor.
pub struct Idler {
    /// Unused; a table needs a column.
    pub pulled: u32,
}

#[derive(parva_sim::Table)]
#[table(name = "weed", id = WeedId, kind = Dynamic)]
/// What can be removed.
pub struct Weed {
    /// Its priority.
    pub height: Fx,
}

const PULL: u32 = 0;
const MOW: u32 = 1;
const MULCH: u32 = 1;
const GREET: u32 = 2;

const VOCABULARY: Vocabulary = Vocabulary {
    actor_scope: "actor",
    features: None,
    goals: &[
        GoalKind {
            name: "pull",
            target: Some("weed"),
        },
        GoalKind {
            name: "mow",
            target: Some("weed"),
        },
    ],
    actions: &[
        ActionKind {
            name: "pull",
            target: Some("weed"),
            confirm: Confirm::Never,
        },
        ActionKind {
            name: "mulch",
            target: Some("weed"),
            confirm: Confirm::Never,
        },
        // Aimed at another table than the rest.
        ActionKind {
            name: "greet",
            target: Some("neighbour"),
            confirm: Confirm::Never,
        },
    ],
    notes: &[],
};

/// Looks at one weed a strategy turn.
const NARROW: &str = r#"{ "definitions": [ {
  "kind": "ai_profile",
  "id": "idler",
  "data": {
    "budget": { "candidates": 1 },
    "goals": { "pull": { "priority": "weed.height" } }
  }
} ] }"#;

/// Everything is worth the same.
const EVEN: &str = r#"{ "definitions": [ {
  "kind": "ai_profile",
  "id": "idler",
  "data": {
    "goals": { "pull": { "priority": "1" }, "mow": { "priority": "1" } },
    "actions": { "pull": { "score": "1" }, "mulch": { "score": "1" } }
  }
} ] }"#;

/// Takes actions on rows of two tables; its turns are [`Mixer`]'s.
const MIXED: &str = r#"{ "definitions": [ {
  "kind": "ai_profile",
  "id": "mixer",
  "data": {
    "actions": { "pull": { "score": "weed.height" }, "greet": { "score": "10" } }
  }
} ] }"#;

fn schema() -> Schema {
    Schema::new(&[IdlerTable::table_meta(), WeedTable::table_meta()])
        .unwrap()
        .with_scope("actor", "idler")
        .unwrap()
        .with_scope("weed", "weed")
        .unwrap()
        .with_scope("neighbour", "idler")
        .unwrap()
}

fn profiles(text: &str) -> Profiles {
    let mut source = MemorySource::new();
    source.insert_file("profiles.jsonc", text).unwrap();
    let mut vfs = Vfs::new();
    vfs.add_layer("base", source).unwrap();
    let kinds = register_profiles(KindRegistry::new(), &VOCABULARY).unwrap();
    let build = ContentCompiler::new(kinds, schema())
        .unwrap()
        .build(&vfs)
        .unwrap();
    Profiles::compile(&build.db, &VOCABULARY, &schema()).unwrap()
}

struct Truth<'a>(&'a DecideCtx<'a>);

impl DataSource for Truth<'_> {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        let weeds = self.0.table::<WeedTable>().ok()?;
        let id = weeds.ids().find(|id| id.index() == row)?;
        (column.column == "height")
            .then(|| weeds.get_height(id).map(Value::Fx))
            .flatten()
    }

    fn moment(&self) -> Moment {
        Moment {
            tick: self.0.tick(),
            ..Moment::default()
        }
    }
}

/// Everything is in plain sight.
struct Sight;

impl KnowledgePolicy for Sight {
    fn owns(&self, _: Observer, _: &str, _: u32) -> bool {
        true
    }

    fn delay(&self, _: Observer, _: &str, _: u32) -> Option<u32> {
        None
    }
}

struct Puller;

impl Strategist for Puller {
    fn goals(&mut self, turn: &Turn<'_>, offers: &mut GoalOffers<'_>) -> Result<(), SystemError> {
        let weeds = turn.view().owned::<WeedTable>()?;
        // One further on every tick, so that the cut walk reaches them all.
        let start = usize::try_from(turn.now()).unwrap_or(0) % weeds.len().max(1);
        for weed in weeds.iter().cycle().skip(start).take(weeds.len()) {
            if !offers.offer(GoalOffer::new(PULL).at(TaggedRow::of(*weed)))? {
                break;
            }
        }
        // Offered last: only its name puts it first.
        if let Some(last) = weeds.last() {
            offers.offer(GoalOffer::new(MOW).at(TaggedRow::of(*last)))?;
        }
        Ok(())
    }
}

impl Operator for Puller {
    fn actions(
        &mut self,
        turn: &Turn<'_>,
        _: &[parva_ai::Goal],
        offers: &mut ActionOffers<'_>,
    ) -> Result<(), SystemError> {
        let weeds = turn.view().owned::<WeedTable>()?;
        let (Some(first), Some(last)) = (weeds.first(), weeds.last()) else {
            return Ok(());
        };
        offers.offer(ActionOffer::new(PULL).at(TaggedRow::of(*first)))?;
        for key in [2, 1] {
            let offer = ActionOffer::new(MULCH).at(TaggedRow::of(*last));
            offers.offer(offer.exclusive(key))?;
        }
        Ok(())
    }

    fn order(
        &mut self,
        _: &Turn<'_>,
        _: &Choice,
        _: &mut Budget,
        _: &mut EffectSink,
    ) -> Result<bool, SystemError> {
        Ok(false)
    }
}

/// Offers rows of two tables by turns: the idler table has one row, so a weed of a later
/// slot is only found in its own table.
struct Mixer;

impl Operator for Mixer {
    fn actions(
        &mut self,
        turn: &Turn<'_>,
        _: &[parva_ai::Goal],
        offers: &mut ActionOffers<'_>,
    ) -> Result<(), SystemError> {
        let weeds = turn.view().owned::<WeedTable>()?;
        let neighbour = TaggedRow::of(IdlerId::new(0, 0));
        let stale = TaggedRow::of(WeedId::new(1, 7));
        for target in [weeds[1], weeds[2]] {
            offers.offer(ActionOffer::new(GREET).at(neighbour))?;
            offers.offer(ActionOffer::new(PULL).at(TaggedRow::of(target)))?;
        }
        offers.offer(ActionOffer::new(PULL).at(stale))?;
        Ok(())
    }

    fn order(
        &mut self,
        _: &Turn<'_>,
        _: &Choice,
        _: &mut Budget,
        _: &mut EffectSink,
    ) -> Result<bool, SystemError> {
        Ok(false)
    }
}

/// `(strategy turn, report)` of every turn; installed as the probe.
#[derive(Default)]
struct Journal(Mutex<Vec<(bool, TurnReport)>>);

fn row(
    ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
    strategic: bool,
) -> Result<(), SystemError> {
    let profiles = ctx.resource::<Profiles>()?;
    let Some(profile) = profiles.get(0) else {
        return Ok(());
    };
    let observer = Observer::new::<IdlerTable>(IdlerId::new(row, 0));
    let view = ActorView::new(ctx, observer, &Sight);
    let truth = Truth(ctx);
    let turn = Turn::new(ctx, &view, &truth, profile)?;
    let report = if strategic {
        strategy(&turn, &mut Puller, work, out)?
    } else {
        if profile.id() == "mixer" {
            operation(&turn, &mut Mixer, work, out)?
        } else {
            operation(&turn, &mut Puller, work, out)?
        }
    };
    if let Some(journal) = ctx.probe::<Journal>() {
        journal.0.lock().unwrap().push((strategic, report));
    }
    Ok(())
}

fn strategy_row(
    ctx: &DecideCtx<'_>,
    index: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    row(ctx, index, work, out, true)
}

fn operation_row(
    ctx: &DecideCtx<'_>,
    index: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    row(ctx, index, work, out, false)
}

/// Removes the weed in slot 0 and sows another, which takes the slot.
#[derive(Clone, Debug)]
pub struct Resow;

impl Command for Resow {
    const KIND: &'static str = "weeds.resow";

    fn encode(&self, _: &mut CanonWriter<Vec<u8>>) {}

    fn decode(_: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Resow)
    }

    fn validate(&self, _: &Snapshot, _: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let weeds = ctx
            .table_mut::<WeedTable>()
            .map_err(|_| Denial::new("weeds.access"))?;
        let gone = weeds
            .ids()
            .find(|id| id.index() == 0)
            .ok_or_else(|| Denial::new("weeds.none"))?;
        weeds.remove(gone);
        weeds
            .insert(Weed { height: Fx::ONE })
            .ok_or_else(|| Denial::new("weeds.full"))?;
        Ok(())
    }
}

fn sim(text: &str, strategic: Schedule, operational: Schedule) -> Sim {
    let mut idlers = IdlerTable::new();
    idlers.insert(Idler { pulled: 0 }).unwrap();
    let mut weeds = WeedTable::new();
    for height in [3, 2, 1] {
        weeds
            .insert(Weed {
                height: Fx::from_int(height),
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(idlers).unwrap();
    world.insert(weeds).unwrap();
    add_tables(&mut world).unwrap();

    let reads = || {
        access(
            Access::new()
                .read::<IdlerTable>()
                .read::<WeedTable>()
                .resource::<Profiles>(),
        )
    };
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder.resource(Arc::new(profiles(text))).unwrap();
    builder
        .add_system(SystemSpec::decide_each::<IdlerTable>(
            "ai.strategy",
            strategic,
            reads(),
            0,
            strategy_row,
        ))
        .unwrap()
        .add_system(SystemSpec::decide_each::<IdlerTable>(
            "ai.operation",
            operational,
            reads(),
            0,
            operation_row,
        ))
        .unwrap()
        .register_command::<Resow>()
        .unwrap();
    builder.build(world).unwrap()
}

/// `(slot, generation)` of every held goal's target, by slot.
fn targets(sim: &Sim) -> Vec<(u64, u64)> {
    let actor = TaggedRow::of(IdlerId::new(0, 0));
    let mut targets: Vec<(u64, u64)> = sim
        .world()
        .table::<AiGoalTable>()
        .unwrap()
        .of(actor)
        .iter()
        .map(|goal| {
            let raw = goal.target.unwrap().raw;
            (raw & 0xFFFF_FFFF, raw >> 32)
        })
        .collect();
    targets.sort_unstable();
    targets
}

#[test]
fn a_cut_walk_does_not_carry_over_a_goal_whose_row_is_gone() {
    let never = Schedule::every(1_000).staggered().starting_after(500);
    let mut sim = sim(NARROW, Schedule::daily(), never);
    sim.run(3).unwrap();
    assert_eq!(targets(&sim), [(0, 0), (1, 0), (2, 0)]);
    sim.submit(Issuer(0), 0, Resow).unwrap();
    // Tick 3 looks at slot 0 again: the new weed.
    sim.step().unwrap();
    assert_eq!(targets(&sim), [(0, 1), (1, 0), (2, 0)]);
}

#[test]
fn an_operation_turn_closes_a_goal_whose_row_is_gone() {
    let once = Schedule::every(1_000);
    let mut sim = sim(NARROW, once, Schedule::daily());
    sim.run(2).unwrap();
    assert_eq!(targets(&sim), [(0, 0)]);
    sim.submit(Issuer(0), 0, Resow).unwrap();
    sim.step().unwrap();
    assert_eq!(targets(&sim), []);
}

#[test]
fn a_tie_goes_by_name_before_the_target_row_and_then_by_exclusive_key() {
    let mut sim = sim(EVEN, Schedule::daily(), Schedule::daily());
    let journal = Arc::new(Journal::default());
    sim.set_probe(Some(journal.clone()));
    sim.run(1).unwrap();
    let turns = journal.0.lock().unwrap();
    let ranking = |strategic: bool| -> Vec<(u32, u64, Option<u64>)> {
        let report = &turns.iter().find(|turn| turn.0 == strategic).unwrap().1;
        report
            .ranked
            .iter()
            .map(|one| {
                let slot = one.target.unwrap().raw & 0xFFFF_FFFF;
                (one.key, slot, one.exclusive)
            })
            .collect()
    };
    // `mow` before `pull`, though its weed comes last.
    assert_eq!(
        ranking(true),
        [
            (MOW, 2, None),
            (PULL, 0, None),
            (PULL, 1, None),
            (PULL, 2, None),
        ]
    );
    // `mulch` before `pull`, though its weed comes last.
    assert_eq!(
        ranking(false),
        [(MULCH, 2, Some(1)), (MULCH, 2, Some(2)), (PULL, 0, None)]
    );
}

#[test]
fn each_target_is_looked_for_in_its_own_table_however_they_alternate() {
    let mut sim = sim(MIXED, Schedule::daily(), Schedule::daily());
    let journal = Arc::new(Journal::default());
    sim.set_probe(Some(journal.clone()));
    sim.run(1).unwrap();
    let turns = journal.0.lock().unwrap();
    let report = &turns.iter().find(|turn| !turn.0).unwrap().1;
    let ranking: Vec<(u32, u64, Option<Fx>)> = report
        .ranked
        .iter()
        .map(|one| {
            let slot = one.target.unwrap().raw & 0xFFFF_FFFF;
            (one.key, slot, one.score)
        })
        .collect();
    let score = |value| Some(Fx::from_int(value));
    assert_eq!(
        ranking,
        [
            (GREET, 0, score(10)),
            (GREET, 0, score(10)),
            (PULL, 1, score(2)),
            (PULL, 2, score(1)),
            // The row that slot held is gone.
            (PULL, 1, None),
        ]
    );
}
