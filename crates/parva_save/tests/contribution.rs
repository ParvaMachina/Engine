//! Contributions in a save: they round trip, and they follow the rows they are
//! on when a load renumbers those rows, with their pair index rebuilt.

use std::sync::Arc;

use parva_save::{
    Expect, Limits, LoadedSave, MigrationOp, MigrationStep, SaveIdentity, SaveOptions, SimResume,
    TableRegistry, encode_snapshot, load_save,
};
use parva_sim::{
    ApplyCtx, ByteReader, CanonWriter, Command, ContributionSpec, ContributionTable, DayCalendar,
    DecodeError, Denial, Fx, Issuer, Layer, RowId, SimBuilder, Snapshot, Table, TableTag,
    TaggedRow, World, contribution, contribution_invariant,
};

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
struct Province {
    key: u32,
}

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Static)]
struct Country {
    key: u32,
}

/// A table that is not renumbered, whose row has been replaced once.
#[derive(Table)]
#[table(name = "army", id = ArmyId, kind = Dynamic)]
struct Army {
    strength: u32,
}

/// The keys say which row is which, in slot order.
#[derive(Clone, Copy)]
struct Setup {
    provinces: [u32; 3],
    countries: [u32; 3],
}

const OLD: Setup = Setup {
    provinces: [10, 20, 30],
    countries: [1, 2, 3],
};
const NEW: Setup = Setup {
    provinces: [30, 10, 20],
    countries: [2, 3, 1],
};

const STABILITY: u32 = 100;
const OPINION: u32 = 200;
const BASE: Fx = Fx::from_int(50);

impl Setup {
    fn province(&self, key: u32) -> TaggedRow {
        let slot = self.provinces.iter().position(|k| *k == key).unwrap();
        TaggedRow::of(ProvinceId::new(u32::try_from(slot).unwrap(), 0))
    }

    fn country(&self, key: u32) -> TaggedRow {
        let slot = self.countries.iter().position(|k| *k == key).unwrap();
        TaggedRow::of(CountryId::new(u32::try_from(slot).unwrap(), 0))
    }

    /// Every subject the test writes on, named by its key, in the same order
    /// whatever the numbering.
    fn subjects(&self) -> Vec<TaggedRow> {
        vec![
            self.province(10),
            self.province(20),
            self.province(30),
            self.country(1),
            self.country(3),
            TaggedRow::of(ArmyId::new(0, 1)),
        ]
    }

    fn reorder(&self) -> MigrationStep {
        let keys = |keys: &[u32]| keys.iter().map(|key| u64::from(*key)).collect();
        MigrationStep {
            from: 1,
            to: 2,
            ops: vec![
                MigrationOp::RemapRows {
                    table: "province".into(),
                    key_column: "key".into(),
                    keys: keys(&self.provinces),
                },
                MigrationOp::RemapRows {
                    table: "country".into(),
                    key_column: "key".into(),
                    keys: keys(&self.countries),
                },
            ],
        }
    }
}

struct Put {
    subject: TaggedRow,
    key: u32,
    source: u32,
    layer: Layer,
    amount: Fx,
    fade: Fx,
}

impl Command for Put {
    const KIND: &'static str = "test.put";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u32(self.subject.table.0)
            .write_u64(self.subject.raw)
            .write_u32(self.key)
            .write_u32(self.source)
            .write_u32(self.layer.code())
            .write_fx(self.amount)
            .write_fx(self.fade);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Put {
            subject: TaggedRow::new(TableTag(input.read_u32()?), input.read_u64()?),
            key: input.read_u32()?,
            source: input.read_u32()?,
            layer: Layer::from_code(input.read_u32()?).unwrap_or_default(),
            amount: input.read_fx()?,
            fade: input.read_fx()?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let spec = ContributionSpec::new(self.subject, self.key, self.source, self.amount)
            .layer(self.layer)
            .fading(self.fade);
        ctx.add_contribution(spec, 1000)
            .map(|_| ())
            .map_err(|_| Denial::new("put.failed"))
    }
}

/// The world a game with `setup` has after the same orders, given by key.
fn world(setup: &Setup) -> World {
    let mut world = World::new();
    let mut provinces = ProvinceTable::new();
    for key in setup.provinces {
        provinces.insert(Province { key }).unwrap();
    }
    let mut countries = CountryTable::new();
    for key in setup.countries {
        countries.insert(Country { key }).unwrap();
    }
    let mut armies = ArmyTable::new();
    let first = armies.insert(Army { strength: 1 }).unwrap();
    armies.remove(first);
    armies.insert(Army { strength: 2 }).unwrap();
    world.insert(provinces).unwrap();
    world.insert(countries).unwrap();
    world.insert(armies).unwrap();
    contribution::add_tables(&mut world).unwrap();

    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder
        .register_command::<Put>()
        .unwrap()
        .add_invariant(contribution_invariant())
        .unwrap();
    let mut sim = builder.build(world).unwrap();
    // Every subject gets several lines: two keys, three layers, one fading.
    let mut seq = 0;
    for (n, subject) in (1..).zip(setup.subjects()) {
        for (key, source, layer, amount, fade) in [
            (STABILITY, 1, Layer::Flat, Fx::from_int(n), Fx::ZERO),
            (STABILITY, 2, Layer::Flat, Fx::from_int(-2 * n), Fx::ONE),
            (STABILITY, 3, Layer::Increase, Fx::from_raw(1_000), Fx::ZERO),
            (OPINION, 1, Layer::Multiply, Fx::from_raw(12_000), Fx::ZERO),
        ] {
            seq += 1;
            let put = Put {
                subject,
                key,
                source,
                layer,
                amount,
                fade,
            };
            sim.submit(Issuer(1), seq, put).unwrap();
        }
    }
    sim.step().unwrap();
    sim.into_world()
}

fn registry(step: Option<MigrationStep>) -> TableRegistry {
    let mut registry = TableRegistry::new();
    registry
        .register::<ProvinceTable>()
        .unwrap()
        .register::<CountryTable>()
        .unwrap()
        .register::<ArmyTable>()
        .unwrap()
        .register::<ContributionTable>()
        .unwrap();
    if let Some(step) = step {
        registry
            .set_save_schema(2)
            .unwrap()
            .add_migration(step)
            .unwrap();
    }
    registry
}

fn save(world: &World) -> Vec<u8> {
    let identity = SaveIdentity {
        game_id: "test-game".into(),
        game_version: "0.1.0".into(),
        content_fingerprint: [7; 32],
        map_fingerprint: [9; 32],
    };
    encode_snapshot(
        &world.snapshot(),
        &SimResume::default(),
        &identity,
        &registry(None),
        &SaveOptions::default(),
    )
    .unwrap()
}

fn load(bytes: Vec<u8>, registry: &TableRegistry) -> LoadedSave {
    load_save(bytes, registry, &Expect::default(), &Limits::default()).unwrap()
}

/// What explains one subject: its lines and the totals of both keys.
#[derive(Debug, PartialEq)]
struct Explained {
    lines: Vec<(u32, u32, Fx)>,
    stability: Fx,
    opinion: Fx,
}

/// Subject by subject, in the order of their keys.
fn explained(world: &World, setup: &Setup, tick: u64) -> Vec<Explained> {
    let table = world.table::<ContributionTable>().unwrap();
    setup
        .subjects()
        .into_iter()
        .map(|subject| Explained {
            lines: table
                .all_at(subject, tick)
                .map(|item| (item.key, item.source, item.amount))
                .collect(),
            stability: table.total_at(subject, STABILITY, BASE, tick),
            opinion: table.total_at(subject, OPINION, BASE, tick),
        })
        .collect()
}

#[test]
fn contributions_round_trip() {
    let original = world(&OLD);
    let loaded = load(save(&original), &registry(None));
    assert!(loaded.migration.is_none());
    assert_eq!(loaded.world.hash(), original.hash());
    assert_eq!(
        explained(&loaded.world, &OLD, 45),
        explained(&original, &OLD, 45)
    );
}

#[test]
fn contributions_follow_the_rows_that_moved() {
    let original = world(&OLD);
    let loaded = load(save(&original), &registry(Some(NEW.reorder())));
    let native = world(&NEW);
    assert!(
        loaded.world.canonical_bytes() == native.canonical_bytes(),
        "the loaded world differs from the native one"
    );
    assert_eq!(loaded.world.hash(), native.hash());

    // Each subject keeps its lines and totals under its new number, through the
    // rebuilt pair index.
    let before = explained(&original, &OLD, 45);
    assert_eq!(explained(&loaded.world, &NEW, 45), before);
    assert!(before.iter().all(|subject| subject.lines.len() == 4));
    assert_ne!(OLD.province(10), NEW.province(10));
    let table = loaded.world.table::<ContributionTable>().unwrap();
    assert_eq!(table.count_of(NEW.province(10)), 4);
    assert_eq!(
        table
            .ids()
            .filter_map(|id| table.subject_of(id))
            .filter(|subject| *subject == TaggedRow::of(ArmyId::new(0, 1)))
            .count(),
        4,
        "the generation of a subject is kept"
    );
    assert_eq!(ArmyId::new(0, 1).to_raw() >> 32, 1);

    let report = loaded.migration.unwrap();
    assert_eq!(report.unlisted_changes(), Vec::<(String, String)>::new());
}
