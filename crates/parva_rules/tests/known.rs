//! [`KnownData`]: a rule that reads what an actor knows.

// The fixture tables are public for the generated types; their fields speak for themselves.
#![allow(missing_docs)]

use std::sync::Arc;

use parva_rules::{
    ColumnRef, Ctx, DataSource, KnownData, MemorySource, Moment, Quantifier, Schema, ScopeScanSpec,
    TriggerSpec, Value, compile, compile_trigger,
};
use parva_sim::{
    Access, ActorView, DayCalendar, DecideCtx, EffectSink, Fx, KnowledgePolicy, Observer,
    PlayerView, Reflect, Schedule, SimBuilder, SystemError, SystemSpec, Table, World,
    ensure_frames,
};

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Static)]
pub struct Country {
    #[observed]
    pub strength: Fx,
    #[observed]
    pub at_war: bool,
    pub stability: Fx,
    pub tag: u32,
}

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
pub struct Province {
    #[relation]
    #[observed]
    pub owner: CountryId,
    #[observed]
    pub level: u32,
    #[relation]
    #[observed]
    pub governor: GovernorId,
}

#[derive(Table)]
#[table(name = "governor", id = GovernorId, kind = Dynamic)]
pub struct Governor {
    pub skill: Fx,
}

#[derive(Table)]
#[table(name = "plot", id = PlotId, kind = Static)]
pub struct Plot {
    pub depth: u32,
}

/// Country 0 is the observer; it owns province 0 and plot 1.
struct Home;

impl KnowledgePolicy for Home {
    fn owns(&self, _: Observer, table: &str, row: u32) -> bool {
        (table == "province" && row == 0) || (table == "plot" && row == 1)
    }

    fn public(&self, table: &str, column: &str) -> bool {
        (table, column) == ("country", "tag")
    }

    fn delay(&self, _: Observer, _: &str, row: u32) -> Option<u32> {
        (row != 2).then_some(3)
    }
}

/// The frames of this world: what the reports say.
fn world() -> World {
    let mut countries = CountryTable::new();
    for slot in 0..3 {
        countries
            .insert(Country {
                strength: Fx::from_int(10 + i64::from(slot)),
                at_war: slot == 1,
                stability: Fx::from_int(50),
                tag: slot + 1,
            })
            .unwrap();
    }
    let mut governors = GovernorTable::new();
    let governor = governors.insert(Governor { skill: Fx::ONE }).unwrap();
    let mut provinces = ProvinceTable::new();
    for slot in 0..3 {
        provinces
            .insert(Province {
                owner: CountryId::new(slot, 0),
                level: slot + 4,
                governor: if slot == 2 {
                    GovernorId::NONE
                } else {
                    governor
                },
            })
            .unwrap();
    }
    let mut plots = PlotTable::new();
    for _ in 0..3 {
        plots.insert(Plot { depth: 1 }).unwrap();
    }
    let mut world = World::new();
    world.insert(countries).unwrap();
    world.insert(governors).unwrap();
    world.insert(provinces).unwrap();
    world.insert(plots).unwrap();
    ensure_frames::<CountryTable>(&mut world).unwrap();
    ensure_frames::<ProvinceTable>(&mut world).unwrap();
    world
}

/// The truth, which differs from the reports in every cell, so that a test can
/// tell which one was read.
struct Truth(MemorySource);

impl DataSource for Truth {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        self.0.read(column, row)
    }

    fn moment(&self) -> Moment {
        Moment {
            tick: 9,
            ..Moment::default()
        }
    }

    fn event_age(&self, _: &str, _: &'static str, _: u32) -> Option<u64> {
        Some(1)
    }

    fn rows(&self, _: &'static str, limit: usize) -> Vec<u32> {
        (0..3).take(limit).collect()
    }
}

fn truth() -> Truth {
    let mut data = MemorySource::new();
    for row in 0..3 {
        data.set_fx("country", "strength", row, Fx::from_int(900));
        data.set_bool("country", "at_war", row, true);
        data.set_fx("country", "stability", row, Fx::from_int(901));
        data.set_fx("country", "tag", row, Fx::from_int(902));
        data.set_row("province", "owner", row, Some(0));
        data.set_fx("province", "level", row, Fx::from_int(903));
        data.set_fx("plot", "depth", row, Fx::from_int(904));
    }
    Truth(data)
}

fn column(table: &'static str, column: &'static str) -> ColumnRef {
    ColumnRef { table, column }
}

fn with_known(run: impl FnOnce(&KnownData<'_, '_>)) {
    let snapshot = world().snapshot();
    let policy = Home;
    let observer = Observer::new::<CountryTable>(CountryId::new(0, 0));
    let view = PlayerView::new(&snapshot, observer, &policy);
    let truth = truth();
    run(&KnownData::new(&view, &truth).unwrap());
}

#[test]
fn own_and_public_cells_are_true_the_rest_is_the_report_or_nothing() {
    with_known(|data| {
        let fx = |value: i64| Some(Value::Fx(Fx::from_int(value)));
        // Own rows.
        assert_eq!(data.read(column("country", "strength"), 0), fx(900));
        assert_eq!(data.read(column("country", "stability"), 0), fx(901));
        assert_eq!(data.read(column("province", "level"), 0), fx(903));
        assert_eq!(data.read(column("plot", "depth"), 1), fx(904));
        // A public column of a foreign row.
        assert_eq!(data.read(column("country", "tag"), 1), fx(902));
        // Reports of observed columns, of every kind.
        assert_eq!(data.read(column("country", "strength"), 1), fx(11));
        assert_eq!(
            data.read(column("country", "at_war"), 1),
            Some(Value::Bool(true))
        );
        assert_eq!(
            data.read(column("province", "owner"), 1),
            Some(Value::Row(Some(1)))
        );
        assert_eq!(data.read(column("province", "level"), 2), fx(6));
        // Not known at all.
        assert_eq!(data.read(column("country", "stability"), 1), None);
        assert_eq!(data.read(column("plot", "depth"), 0), None);
        assert_eq!(data.read(column("country", "recorded"), 1), None);
        assert_eq!(data.read(column("country", "strength"), 5_000), None);

        assert_eq!(data.moment().tick, 9);
        assert_eq!(data.event_age("e", "province", 0), Some(1));
        assert_eq!(data.event_age("e", "province", 1), None);
        assert_eq!(data.rows("province", 2), [0, 1]);
        assert_eq!(data.rows("plot", 8), [1]);
    });
}

#[test]
fn a_program_follows_relations_through_what_is_known() {
    let schema = Schema::new(&[
        CountryTable::table_meta(),
        ProvinceTable::table_meta(),
        PlotTable::table_meta(),
        GovernorTable::table_meta(),
    ])
    .unwrap()
    .with_scope("province", "province")
    .unwrap();
    with_known(|data| {
        let scopes = [Some(1)];
        let ctx = Ctx::new(data, &scopes);
        // The owner as reported is country 1, whose strength is a report too.
        let strength = compile("province.owner.strength", &schema).unwrap();
        assert_eq!(strength.eval(&ctx), Value::Fx(Fx::from_int(11)));
        // Its stability is not observed: the default.
        let stability = compile("province.owner.stability", &schema).unwrap();
        assert_eq!(stability.eval(&ctx), Value::Fx(Fx::ZERO));

        let any_at_war = compile_trigger(
            &TriggerSpec::Scan {
                scan: ScopeScanSpec {
                    scope: "province".to_string(),
                    filter: None,
                    quantifier: Quantifier::Any,
                },
                then: Box::new(TriggerSpec::condition("province.owner.at_war")),
            },
            &schema,
        )
        .unwrap();
        assert!(any_at_war.eval(&ctx));
    });
}

#[test]
fn a_reported_id_of_a_row_that_is_gone_reads_as_no_row() {
    let mut world = world();
    let policy = Home;
    let observer = Observer::new::<CountryTable>(CountryId::new(0, 0));
    let truth = truth();
    let governor = |world: &World| {
        let snapshot = world.snapshot();
        let view = PlayerView::new(&snapshot, observer, &policy);
        let data = KnownData::new(&view, &truth).unwrap();
        data.read(column("province", "governor"), 1)
    };
    assert_eq!(governor(&world), Some(Value::Row(Some(0))));

    // Another governor takes the slot: the report still names the old one.
    let governors = world.table_mut::<GovernorTable>().unwrap();
    governors.remove(GovernorId::new(0, 0));
    let successor = governors.insert(Governor { skill: Fx::ONE }).unwrap();
    assert_eq!((successor.index(), successor.generation()), (0, 1));
    assert_eq!(governor(&world), Some(Value::Row(None)));

    // A report of no governor is no row as well.
    let snapshot = world.snapshot();
    let view = PlayerView::new(&snapshot, observer, &Home);
    let data = KnownData::new(&view, &truth).unwrap();
    assert_eq!(
        data.read(column("province", "governor"), 2),
        Some(Value::Row(None))
    );
}

/// Declares the observed tables and the frames of one of them only.
fn forgets_a_frames_table(ctx: &DecideCtx<'_>, _: &mut EffectSink) -> Result<(), SystemError> {
    let policy = Home;
    let observer = Observer::new::<CountryTable>(CountryId::new(0, 0));
    let view = ActorView::new(ctx, observer, &policy);
    let truth = truth();
    KnownData::new(&view, &truth)?;
    Ok(())
}

#[test]
fn a_system_that_forgets_a_frames_table_fails_instead_of_reading_defaults() {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .add_system(SystemSpec::decide(
            "forgets",
            Schedule::daily(),
            Access::new()
                .read::<CountryTable>()
                .read::<ProvinceTable>()
                .read::<ProvinceFrameTable>(),
            forgets_a_frames_table,
        ))
        .unwrap();
    let mut sim = builder.build(world()).unwrap();
    let error = sim.step().unwrap_err().to_string();
    assert!(error.contains("country_frames"), "{error}");
}
