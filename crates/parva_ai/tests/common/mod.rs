//! A small game wired to the framework: gardeners keep beds moist.
//!
//! Every gardener may water any bed. It knows its own beds as they are and the
//! others by news that takes days, so some of its orders are refused: the bed
//! was already wet, or its gate is shut.

#![allow(dead_code, missing_docs)]

use std::sync::{Arc, Mutex};

use parva_ai::{
    ActionKind, ActionOffer, ActionOffers, Budget, Choice, Confirm, FeatureTable, Goal, GoalKind,
    GoalOffer, GoalOffers, Limits, Operator, Profiles, Progress, Remember, Stage, Strategist, Turn,
    TurnReport, Vocabulary, access, add_tables, confirm, forget_actor, operation,
    register_profiles, strategy,
};
use parva_content::{Build, ContentCompiler, ContentError, KindRegistry, MemorySource, Vfs};
use parva_rules::{ColumnRef, DataSource, Moment, Schema, Value};
use parva_sim::{
    Access, ActorView, ApplyCtx, ByteReader, CanonWriter, Command, DayCalendar, DecideCtx,
    DecodeError, Denial, EffectSink, Fx, Issuer, KnowledgePolicy, Observer, Reflect, Schedule, Sim,
    SimBuilder, SimConfig, Snapshot, SystemError, SystemSpec, TaggedRow, WorkBudget, World,
    ensure_frames, knowledge_system,
};

#[derive(parva_sim::Table)]
#[table(name = "gardener", id = GardenerId, kind = Static)]
pub struct Gardener {
    pub water: Fx,
    /// Dense index of its `ai_profile`.
    pub profile: u32,
}

#[derive(parva_sim::Table)]
#[table(name = "bed", id = BedId, kind = Static)]
pub struct Bed {
    #[relation]
    pub keeper: GardenerId,
    #[observed]
    pub moisture: Fx,
    /// A shut gate refuses every watering; only the keeper sees it.
    pub shut: bool,
}

/// The features of a candidate. Never in the world.
#[derive(parva_sim::Table)]
#[table(name = "sense", id = SenseId, kind = Static)]
pub struct Sense {
    pub dryness: Fx,
    pub distance: Fx,
}

pub const KEEP_GREEN: u32 = 0;
pub const WATER: u32 = 0;
pub const FETCH: u32 = 1;

pub const VOCABULARY: Vocabulary = Vocabulary {
    actor_scope: "actor",
    features: Some(FeatureTable {
        scope: "sense",
        table: SenseTable::table_meta,
    }),
    goals: &[GoalKind {
        name: "keep_green",
        target: Some("bed"),
    }],
    actions: &[
        ActionKind {
            name: "water",
            target: Some("bed"),
            confirm: Confirm::ByCommand,
        },
        ActionKind {
            name: "fetch",
            target: None,
            confirm: Confirm::ByCommand,
        },
    ],
    notes: &["fetched"],
};

pub fn schema() -> Schema {
    Schema::new(&[
        GardenerTable::table_meta(),
        BedTable::table_meta(),
        SenseTable::table_meta(),
    ])
    .unwrap()
    .with_scope("actor", "gardener")
    .unwrap()
    .with_scope("bed", "bed")
    .unwrap()
    .with_scope("sense", "sense")
    .unwrap()
}

/// Profile 0 waters what is rather dry; profile 1 only what is parched.
pub const PROFILES: &str = r#"{
  "definitions": [
    {
      "kind": "ai_profile",
      "id": "diligent",
      "data": {
        "backoff": { "first_days": 8, "max_days": 32 },
        "goals": {
          "keep_green": { "priority": "100 - bed.moisture", "when": "bed.moisture < 60", "lifetime_days": 40 }
        },
        "actions": {
          "water": { "score": "sense.dryness + 10", "when": "actor.water >= 1" },
          "fetch": { "score": "20", "when": "actor.water < 2", "weight": 200 }
        }
      }
    },
    {
      "kind": "ai_profile",
      "id": "sleepy",
      "data": {
        "budget": { "orders": 1 },
        "goals": {
          "keep_green": { "priority": "100 - bed.moisture", "when": "bed.moisture < 20" }
        },
        "actions": {
          "water": { "score": "sense.dryness", "when": "actor.water >= 1" },
          "fetch": { "score": "1", "when": "actor.water < 1" }
        }
      }
    }
  ]
}"#;

pub fn build_content(text: &str) -> Result<Build, ContentError> {
    let mut source = MemorySource::new();
    source
        .insert_file("profiles.jsonc", text.as_bytes().to_vec())
        .unwrap();
    let mut vfs = Vfs::new();
    vfs.add_layer("base", source).unwrap();
    let kinds = register_profiles(KindRegistry::new(), &VOCABULARY).unwrap();
    ContentCompiler::new(kinds, schema()).unwrap().build(&vfs)
}

pub fn profiles(text: &str) -> Profiles {
    let build = build_content(text).unwrap();
    Profiles::compile(&build.db, &VOCABULARY, &schema()).unwrap()
}

/// The truth, as the rule language reads it.
struct Truth<'a>(&'a DecideCtx<'a>);

impl DataSource for Truth<'_> {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        match (column.table, column.column) {
            ("gardener", "water") => {
                let table = self.0.table::<GardenerTable>().ok()?;
                table.get_water(GardenerId::new(row, 0)).map(Value::Fx)
            }
            ("bed", "moisture") => {
                let table = self.0.table::<BedTable>().ok()?;
                table.get_moisture(BedId::new(row, 0)).map(Value::Fx)
            }
            _ => None,
        }
    }

    fn moment(&self) -> Moment {
        Moment {
            tick: self.0.tick(),
            ..Moment::default()
        }
    }
}

/// A gardener owns the beds it keeps; news of another takes `delay` days.
struct Fences<'a> {
    beds: &'a BedTable,
    delay: u32,
}

impl KnowledgePolicy for Fences<'_> {
    fn owns(&self, observer: Observer, table: &str, row: u32) -> bool {
        table == "bed"
            && self
                .beds
                .get_keeper(BedId::new(row, 0))
                .is_some_and(|keeper| keeper.index() == observer.row)
    }

    fn delay(&self, _: Observer, _: &str, _: u32) -> Option<u32> {
        Some(self.delay)
    }
}

/// What a test can set of the game.
#[derive(Clone, Copy)]
pub struct Knobs {
    /// Days news of another's bed takes.
    pub delay: u32,
    /// The walk over the beds starts one bed further on every eight days.
    pub turning_walk: bool,
    /// Candidates are offered against the order they should be ranked in.
    pub contrary: bool,
    /// The waterings share one can: of all beds, one is watered a turn.
    pub one_can: bool,
    /// A bed that is gone is offered too: the slot of bed 0, another generation.
    pub ghost: bool,
    /// The game's ceilings, when not [`Limits::DEFAULT`].
    pub limits: Option<Limits>,
    /// The row function opens the gate of bed 0 itself, after its operation
    /// turn: an order no candidate gave.
    pub nudge: bool,
}

impl parva_sim::Resource for Knobs {
    const NAME: &'static str = "knobs";

    fn fingerprint(&self) -> [u8; 32] {
        [0; 32]
    }
}

/// What the turns reported, in the order they ran; installed as the probe.
#[derive(Default)]
pub struct Journal(pub Mutex<Vec<Entry>>);

#[derive(Clone, Debug)]
pub struct Entry {
    pub tick: u64,
    pub strategy: bool,
    pub gardener: u32,
    pub report: TurnReport,
    /// [`Turn::goals`] as the turn found it.
    pub held: Vec<Goal>,
    /// The note `fetched`, by [`Turn::recall`].
    pub noted: Option<Fx>,
    /// The first draw of [`Turn::rng`].
    pub draw: u64,
}

/// A bed that is not there, in the slot of bed 0.
pub fn ghost_bed() -> TaggedRow {
    TaggedRow::of(BedId::new(0, 5))
}

fn known_moisture(turn: &Turn<'_>, bed: BedId) -> Result<Option<Fx>, SystemError> {
    Ok(turn.view().known(BedTable::MOISTURE, bed)?.value())
}

fn bed_of(row: TaggedRow) -> BedId {
    BedId::new((row.raw & 0xFFFF_FFFF) as u32, (row.raw >> 32) as u32)
}

fn gardener_of(row: TaggedRow) -> GardenerId {
    GardenerId::new((row.raw & 0xFFFF_FFFF) as u32, (row.raw >> 32) as u32)
}

fn dryness(turn: &Turn<'_>, bed: BedId) -> Result<Fx, SystemError> {
    Ok(known_moisture(turn, bed)?.map_or(Fx::ZERO, |moisture| Fx::from_int(100) - moisture))
}

struct Keeper;

impl Strategist for Keeper {
    fn goals(&mut self, turn: &Turn<'_>, offers: &mut GoalOffers<'_>) -> Result<(), SystemError> {
        let mut beds = turn.view().subjects::<BedTable>()?;
        if turn.view().resource::<Knobs>()?.turning_walk && !beds.is_empty() {
            let start = usize::try_from(turn.now() / 8).unwrap_or(0) % beds.len();
            beds.rotate_left(start);
        }
        let knobs = *turn.view().resource::<Knobs>()?;
        if knobs.contrary {
            beds.reverse();
        }
        if knobs.ghost {
            offers.offer(GoalOffer::new(KEEP_GREEN).at(ghost_bed()))?;
        }
        for bed in beds {
            if !offers.budget().node(1) {
                break;
            }
            let offer = GoalOffer::new(KEEP_GREEN)
                .at(TaggedRow::of(bed))
                .feature("dryness", dryness(turn, bed)?);
            if !offers.offer(offer)? {
                break;
            }
        }
        Ok(())
    }
}

impl Operator for Keeper {
    fn progress(
        &mut self,
        turn: &Turn<'_>,
        goal: &Goal,
        _: &mut Budget,
    ) -> Result<Progress, SystemError> {
        let Some(target) = goal.target else {
            return Ok(Progress::Done);
        };
        let moisture = known_moisture(turn, bed_of(target))?;
        if moisture.is_some_and(|moisture| moisture >= Fx::from_int(80)) {
            return Ok(Progress::Done);
        }
        let water = turn
            .view()
            .read(GardenerTable::WATER, gardener_of(turn.actor()))?;
        Ok(Progress::At(
            if water.is_some_and(|water| water >= Fx::ONE) {
                Stage::Execute
            } else {
                Stage::Gather
            },
        ))
    }

    fn actions(
        &mut self,
        turn: &Turn<'_>,
        goals: &[Goal],
        offers: &mut ActionOffers<'_>,
    ) -> Result<(), SystemError> {
        let knobs = *turn.view().resource::<Knobs>()?;
        let mut waterings = Vec::new();
        if knobs.ghost {
            waterings.push(ActionOffer::new(WATER).at(ghost_bed()));
        }
        for goal in goals {
            let Some(target) = goal.target else {
                continue;
            };
            let dryness = dryness(turn, bed_of(target))?;
            waterings.push(
                ActionOffer::new(WATER)
                    .at(target)
                    .feature("dryness", dryness),
            );
        }
        if knobs.one_can {
            waterings = waterings.into_iter().map(|one| one.exclusive(7)).collect();
        }
        let fetch = ActionOffer::new(FETCH);
        let all: Vec<ActionOffer> = if knobs.contrary {
            waterings.into_iter().rev().chain([fetch]).collect()
        } else {
            [fetch].into_iter().chain(waterings).collect()
        };
        for offer in all {
            if !offers.offer(offer)? {
                break;
            }
        }
        Ok(())
    }

    fn order(
        &mut self,
        turn: &Turn<'_>,
        choice: &Choice,
        budget: &mut Budget,
        out: &mut EffectSink,
    ) -> Result<bool, SystemError> {
        let gardener = gardener_of(turn.actor()).index();
        match (choice.action, choice.target) {
            (WATER, Some(target)) => {
                // The walk to the bed.
                if !budget.route() {
                    return Ok(false);
                }
                out.command(
                    Issuer(gardener),
                    Water {
                        gardener,
                        bed: bed_of(target).index(),
                    },
                );
            }
            (FETCH, None) => {
                out.command(Issuer(gardener), Fetch { gardener });
                out.emit(
                    turn.actor().raw,
                    Remember {
                        actor: turn.actor(),
                        key: VOCABULARY.note("fetched").unwrap(),
                        subject: None,
                        value: Fx::ONE,
                        lifetime: 100,
                    },
                );
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

fn turn_of(
    ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
    strategic: bool,
) -> Result<(), SystemError> {
    let gardeners = ctx.table::<GardenerTable>()?;
    let id = GardenerId::new(row, 0);
    let profiles = ctx.resource::<Profiles>()?;
    let Some(profile) = gardeners
        .get_profile(id)
        .and_then(|profile| profiles.get(profile))
    else {
        return Ok(());
    };
    let policy = Fences {
        beds: ctx.table::<BedTable>()?,
        delay: ctx.resource::<Knobs>()?.delay,
    };
    let view = ActorView::new(ctx, Observer::new::<GardenerTable>(id), &policy);
    let truth = Truth(ctx);
    let mut turn = Turn::new(ctx, &view, &truth, profile)?;
    if let Some(limits) = ctx.resource::<Knobs>()?.limits {
        turn = turn.with_limits(limits);
    }
    let held = turn.goals()?;
    let noted = turn
        .recall(VOCABULARY.note("fetched").unwrap(), None)?
        .map(|entry| entry.value);
    let draw = turn.rng(3).next_u64();
    let report = if strategic {
        strategy(&turn, &mut Keeper, work, out)?
    } else {
        operation(&turn, &mut Keeper, work, out)?
    };
    if let Some(journal) = ctx.probe::<Journal>() {
        journal.0.lock().unwrap().push(Entry {
            tick: ctx.tick(),
            strategy: strategic,
            gardener: row,
            report,
            held,
            noted,
            draw,
        });
    }
    Ok(())
}

fn strategy_row(
    ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    turn_of(ctx, row, work, out, true)
}

fn operation_row(
    ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    turn_of(ctx, row, work, out, false)?;
    if ctx.resource::<Knobs>()?.nudge {
        out.command(Issuer(row), Open { bed: 0 });
    }
    Ok(())
}

/// Every bed dries by five each tick.
fn dry(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let beds = ctx.table_mut::<BedTable>()?;
    for bed in beds.ids().collect::<Vec<_>>() {
        if let Some(moisture) = beds.get_moisture(bed) {
            beds.set_moisture(bed, (moisture - Fx::from_int(5)).max(Fx::ZERO));
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Water {
    pub gardener: u32,
    pub bed: u32,
}

impl Command for Water {
    const KIND: &'static str = "garden.water";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u32(self.gardener).write_u32(self.bed);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Water {
            gardener: input.read_u32()?,
            bed: input.read_u32()?,
        })
    }

    fn validate(&self, view: &Snapshot, _: Issuer) -> Result<(), Denial> {
        let gardeners = view
            .table::<GardenerTable>()
            .ok_or_else(|| Denial::new("garden.no_table"))?;
        let beds = view
            .table::<BedTable>()
            .ok_or_else(|| Denial::new("garden.no_table"))?;
        let bed = BedId::new(self.bed, 0);
        if gardeners
            .get_water(GardenerId::new(self.gardener, 0))
            .is_none_or(|water| water < Fx::ONE)
        {
            return Err(Denial::new("garden.no_water"));
        }
        if beds.get_shut(bed) != Some(false) {
            return Err(Denial::new("garden.gate_shut"));
        }
        if beds
            .get_moisture(bed)
            .is_none_or(|moisture| moisture >= Fx::from_int(80))
        {
            return Err(Denial::new("garden.wet_enough"));
        }
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let failed = |_| Denial::new("garden.access");
        let gardener = GardenerId::new(self.gardener, 0);
        let bed = BedId::new(self.bed, 0);
        let gardeners = ctx.table_mut::<GardenerTable>().map_err(failed)?;
        let water = gardeners.get_water(gardener).unwrap_or(Fx::ZERO);
        gardeners.set_water(gardener, water - Fx::ONE);
        let beds = ctx.table_mut::<BedTable>().map_err(failed)?;
        let moisture = beds.get_moisture(bed).unwrap_or(Fx::ZERO);
        beds.set_moisture(bed, moisture + Fx::from_int(40));
        confirm(
            ctx,
            TaggedRow::of(gardener),
            WATER,
            Some(TaggedRow::of(bed)),
        )
        .map_err(|_| Denial::new("garden.access"))?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Fetch {
    pub gardener: u32,
}

impl Command for Fetch {
    const KIND: &'static str = "garden.fetch";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u32(self.gardener);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Fetch {
            gardener: input.read_u32()?,
        })
    }

    fn validate(&self, _: &Snapshot, _: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let failed = |_| Denial::new("garden.access");
        let gardener = GardenerId::new(self.gardener, 0);
        let gardeners = ctx.table_mut::<GardenerTable>().map_err(failed)?;
        let water = gardeners.get_water(gardener).unwrap_or(Fx::ZERO);
        gardeners.set_water(gardener, water + Fx::from_int(3));
        confirm(ctx, TaggedRow::of(gardener), FETCH, None)
            .map_err(|_| Denial::new("garden.access"))?;
        Ok(())
    }
}

/// Opens the gate of a bed: what a player would do.
#[derive(Clone, Debug)]
pub struct Open {
    pub bed: u32,
}

impl Command for Open {
    const KIND: &'static str = "garden.open";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u32(self.bed);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Open {
            bed: input.read_u32()?,
        })
    }

    fn validate(&self, _: &Snapshot, _: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        ctx.table_mut::<BedTable>()
            .map_err(|_| Denial::new("garden.access"))?
            .set_shut(BedId::new(self.bed, 0), false);
        Ok(())
    }
}

/// The computer stops playing a gardener.
#[derive(Clone, Debug)]
pub struct Retire {
    pub gardener: u32,
}

impl Command for Retire {
    const KIND: &'static str = "garden.retire";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u32(self.gardener);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Retire {
            gardener: input.read_u32()?,
        })
    }

    fn validate(&self, _: &Snapshot, _: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let failed = |_| Denial::new("garden.access");
        let gardener = GardenerId::new(self.gardener, 0);
        ctx.table_mut::<GardenerTable>()
            .map_err(failed)?
            .set_profile(gardener, u32::MAX);
        forget_actor(ctx, TaggedRow::of(gardener)).map_err(|_| Denial::new("garden.access"))
    }
}

/// A garden to run.
pub struct Garden {
    /// Profile of each gardener; an index past the profiles is a gardener the
    /// computer does not play.
    pub gardeners: Vec<u32>,
    /// Moisture, keeper and whether the gate is shut, of each bed.
    pub beds: Vec<(i64, u32, bool)>,
    pub profiles: String,
    pub knobs: Knobs,
    pub strategy: Schedule,
    pub operation: Schedule,
}

impl Garden {
    /// `gardeners` diligent and sleepy by turns, `beds` beds kept by turns.
    pub fn new(gardeners: u32, beds: u32) -> Garden {
        Garden {
            gardeners: (0..gardeners).map(|gardener| gardener % 2).collect(),
            beds: (0..beds)
                .map(|bed| (i64::from((bed * 37) % 100), bed % gardeners, false))
                .collect(),
            profiles: PROFILES.to_owned(),
            knobs: Knobs {
                delay: 8,
                turning_walk: false,
                contrary: false,
                one_can: false,
                ghost: false,
                limits: None,
                nudge: false,
            },
            strategy: Schedule::every(8).staggered().starting_after(1),
            operation: Schedule::every(4).staggered().starting_after(1),
        }
    }

    pub fn world(&self) -> World {
        let mut gardeners = GardenerTable::new();
        for profile in &self.gardeners {
            gardeners
                .insert(Gardener {
                    water: Fx::from_int(2),
                    profile: *profile,
                })
                .unwrap();
        }
        let mut beds = BedTable::new();
        for (moisture, keeper, shut) in &self.beds {
            beds.insert(Bed {
                keeper: GardenerId::new(*keeper, 0),
                moisture: Fx::from_int(*moisture),
                shut: *shut,
            })
            .unwrap();
        }
        let mut world = World::new();
        world.insert(gardeners).unwrap();
        world.insert(beds).unwrap();
        ensure_frames::<BedTable>(&mut world).unwrap();
        add_tables(&mut world).unwrap();
        world
    }

    pub fn sim(&self) -> Sim {
        self.builder().build(self.world()).unwrap()
    }

    /// The game without its world.
    pub fn builder(&self) -> SimBuilder {
        let mut builder = SimBuilder::new(Arc::new(DayCalendar)).config(SimConfig {
            strict: true,
            ..SimConfig::default()
        });
        let reads = || {
            access(
                Access::new()
                    .read::<GardenerTable>()
                    .read::<BedTable>()
                    .read::<BedFrameTable>()
                    .resource::<Profiles>()
                    .resource::<Knobs>(),
            )
        };
        builder
            .resource(Arc::new(profiles(&self.profiles)))
            .unwrap()
            .resource(Arc::new(self.knobs))
            .unwrap();
        builder
            .add_system(SystemSpec::exclusive(
                "dry",
                Schedule::daily(),
                Access::new().write::<BedTable>(),
                dry,
            ))
            .unwrap()
            .add_system(knowledge_system::<BedTable>())
            .unwrap()
            .add_system(SystemSpec::decide_each::<GardenerTable>(
                "ai.strategy",
                self.strategy,
                reads(),
                0,
                strategy_row,
            ))
            .unwrap()
            .add_system(SystemSpec::decide_each::<GardenerTable>(
                "ai.operation",
                self.operation,
                reads(),
                0,
                operation_row,
            ))
            .unwrap()
            .register_command::<Water>()
            .unwrap()
            .register_command::<Fetch>()
            .unwrap()
            .register_command::<Open>()
            .unwrap()
            .register_command::<Retire>()
            .unwrap();
        builder
    }

    /// A simulation with a journal of its turns.
    pub fn journalled(&self) -> (Sim, Arc<Journal>) {
        let mut sim = self.sim();
        let journal = Arc::new(Journal::default());
        sim.set_probe(Some(journal.clone()));
        (sim, journal)
    }
}

pub fn entries(journal: &Journal) -> Vec<Entry> {
    journal.0.lock().unwrap().clone()
}
