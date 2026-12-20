//! History rings: `#[history]` columns are state (hashed, saved, snapshotted),
//! sampled by an engine system on the schedule the attribute names.

mod common;

use std::sync::Arc;

use parva_sim::{
    Access, AnyTable, ApplyCtx, ByteReader, CanonWriter, Cell, CellValue, DecodeError, Fx,
    HistoryEvery, HistoryTable, Reflect, Ring, Schedule, Sim, SimBuilder, SystemError, SystemSpec,
    Table, UniformCalendar, ValueKind, World, canonical_bytes, history_systems,
};

use common::parts_of;

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
struct Country {
    #[history(len = 4, every = "monthly")]
    treasury: Fx,
    #[history(len = 3, every = "daily")]
    stability: u32,
    #[history(len = 2, every = "monthly")]
    manpower: u32,
    name_len: u32,
}

fn country(treasury: i64) -> Country {
    Country {
        treasury: Fx::from_int(treasury),
        stability: 0,
        manpower: 0,
        name_len: 1,
    }
}

/// The ring `Ring<Fx, 4>` of a row, newest last.
fn series(ring: &Ring<Fx, 4>) -> Vec<i64> {
    ring.iter().map(|value| value.to_int()).collect()
}

fn count_up(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let countries = ctx.table_mut::<CountryTable>()?;
    let ids: Vec<CountryId> = countries.ids().collect();
    for id in ids {
        let treasury = countries.get_treasury(id).unwrap();
        countries.set_treasury(id, treasury + Fx::ONE);
        let stability = countries.get_stability(id).unwrap();
        countries.set_stability(id, stability + 1);
    }
    Ok(())
}

/// Months of 10 days: monthly samplers run on ticks 0, 10, 20, ...
fn sim_with(world: World) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(UniformCalendar::new(12, 10).unwrap()));
    builder
        .add_system(SystemSpec::exclusive(
            "count_up",
            Schedule::daily(),
            Access::new().write::<CountryTable>(),
            count_up,
        ))
        .unwrap();
    for spec in history_systems::<CountryTable>() {
        builder.add_system(spec).unwrap();
    }
    builder.build(world).unwrap()
}

fn world_of(table: CountryTable) -> World {
    let mut world = World::new();
    world.insert(table).unwrap();
    world
}

#[test]
fn a_ring_overwrites_the_oldest_sample() {
    let mut ring: Ring<u32, 3> = Ring::new();
    assert_eq!(ring.capacity(), 3);
    assert_eq!(ring.iter().copied().collect::<Vec<_>>(), [0, 0, 0]);
    assert_eq!(ring.latest(), &0);

    for value in 1..=4 {
        ring.push(value);
    }
    // 1 was overwritten by 4; the head moved past slot 0.
    assert_eq!(ring.iter().copied().collect::<Vec<_>>(), [2, 3, 4]);
    assert_eq!(ring.latest(), &4);
    assert_eq!(ring.back(1), Some(&3));
    assert_eq!(ring.back(2), Some(&2));
    assert_eq!(ring.back(3), None);
    assert_eq!(ring.head(), 1);
}

#[test]
fn a_ring_is_a_fixed_width_cell() {
    let mut ring: Ring<u32, 3> = Ring::new();
    ring.push(7);
    ring.push(9);

    let mut writer = CanonWriter::new_vec();
    ring.write_canon(&mut writer);
    let bytes = writer.into_inner();
    // 3 slots of 4 bytes, then the head as a u16.
    assert_eq!(bytes.len(), 3 * 4 + 2);

    let mut reader = ByteReader::new(&bytes);
    assert_eq!(Ring::<u32, 3>::read_canon(&mut reader).unwrap(), ring);
    assert!(reader.is_empty());

    // The default ring has the same width: a column of rings is a plain column.
    let mut empty = CanonWriter::new_vec();
    Ring::<u32, 3>::default().write_canon(&mut empty);
    assert_eq!(empty.into_inner().len(), bytes.len());

    assert_eq!(
        ring.to_value(),
        CellValue::Series(vec![
            CellValue::Unsigned(0),
            CellValue::Unsigned(7),
            CellValue::Unsigned(9)
        ])
    );
}

#[test]
fn a_saved_ring_with_a_bad_head_is_refused() {
    let mut writer = CanonWriter::new_vec();
    for _ in 0..3 {
        writer.write_u32(1);
    }
    writer.write_u16(3); // head must be < 3
    let bytes = writer.into_inner();
    assert_eq!(
        Ring::<u32, 3>::read_canon(&mut ByteReader::new(&bytes)),
        Err(DecodeError::Invalid)
    );
    // And a short one.
    assert_eq!(
        Ring::<u32, 3>::read_canon(&mut ByteReader::new(&bytes[..5])),
        Err(DecodeError::UnexpectedEnd)
    );
}

#[test]
fn the_derive_adds_a_ring_column_and_describes_it() {
    let meta = CountryTable::table_meta();
    let names: Vec<_> = meta.columns.iter().map(|column| column.name).collect();
    assert_eq!(
        names,
        [
            "treasury",
            "stability",
            "manpower",
            "name_len",
            "treasury_history",
            "stability_history",
            "manpower_history",
        ]
    );
    let ring = meta.column("treasury_history").unwrap();
    assert_eq!(ring.ty, "Ring");
    assert!(ring.canonical && !ring.derived && ring.relation.is_none());
    assert_eq!(ValueKind::of_column(ring), Some(ValueKind::Series));

    let histories: Vec<_> = meta
        .histories
        .iter()
        .map(|h| (h.column, h.source, h.value_ty, h.len, h.every))
        .collect();
    assert_eq!(
        histories,
        [
            (
                "treasury_history",
                "treasury",
                "Fx",
                4,
                HistoryEvery::Monthly
            ),
            (
                "stability_history",
                "stability",
                "u32",
                3,
                HistoryEvery::Daily
            ),
            (
                "manpower_history",
                "manpower",
                "u32",
                2,
                HistoryEvery::Monthly
            ),
        ]
    );
    // One sampler per distinct frequency, named after the table.
    let samplers: Vec<_> = CountryTable::SAMPLERS
        .iter()
        .map(|sampler| (sampler.every, sampler.system))
        .collect();
    assert_eq!(
        samplers,
        [
            (HistoryEvery::Daily, "history:country:daily"),
            (HistoryEvery::Monthly, "history:country:monthly"),
        ]
    );
    // A table without history declares none.
    assert!(common::RegionTable::table_meta().histories.is_empty());
}

#[test]
fn rows_start_with_an_empty_ring_and_the_row_struct_does_not_carry_it() {
    let mut table = CountryTable::new();
    let id = table.insert(country(5)).unwrap();
    assert_eq!(
        table.get_treasury_history(id),
        Some(Ring::<Fx, 4>::default())
    );
    // The row struct holds only the declared columns.
    let row = table.get(id).unwrap();
    assert_eq!(row.treasury, Fx::from_int(5));
    // The ring is written by sampling only: there is no setter.
    assert_eq!(table.treasury_history_column().len(), 1);
}

#[test]
fn the_sampling_systems_record_on_their_schedule() {
    let mut table = CountryTable::new();
    let id = table.insert(country(100)).unwrap();
    let mut sim = sim_with(world_of(table));

    // Ticks 0..=34: monthly samples on ticks 0, 10, 20 and 30, taken after
    // `count_up` ran that tick (registration order).
    sim.run(35).unwrap();
    let countries = sim.world().table::<CountryTable>().unwrap();
    let ring = countries.get_treasury_history(id).unwrap();
    assert_eq!(series(&ring), [101, 111, 121, 131]);
    assert_eq!(ring.latest(), &Fx::from_int(131));

    // Five more months overwrite the two oldest samples.
    sim.run(20).unwrap();
    let countries = sim.world().table::<CountryTable>().unwrap();
    let ring = countries.get_treasury_history(id).unwrap();
    assert_eq!(series(&ring), [121, 131, 141, 151]);
    assert_eq!(ring.back(2), Some(&Fx::from_int(131)));

    // The daily ring has seen every tick: 55 ticks, 3 slots.
    let daily = countries.get_stability_history(id).unwrap();
    assert_eq!(
        daily.iter().copied().collect::<Vec<_>>(),
        [53, 54, 55],
        "the three latest daily samples"
    );
    // The second monthly column rides the same system.
    let manpower = countries.get_manpower_history(id).unwrap();
    assert_eq!(manpower.iter().count(), 2);
}

#[test]
fn history_is_part_of_the_state_hash() {
    let mut a = CountryTable::new();
    a.insert(country(1)).unwrap();
    let mut b = a.clone();
    let reference = world_of(a.clone()).hash();
    assert_eq!(world_of(b.clone()).hash(), reference);

    // The same source values, a different history: a different state.
    let id = b.ids().next().unwrap();
    b.sample_history(HistoryEvery::Monthly);
    assert_eq!(b.get_treasury(id), a.get_treasury(id));
    let sampled = world_of(b.clone());
    assert_ne!(sampled.hash(), reference);
    assert_eq!(sampled.hash(), sampled.hash_from_scratch());
    assert_ne!(canonical_bytes(&a), canonical_bytes(&b));
}

#[test]
fn free_slots_are_not_sampled_and_a_recycled_slot_starts_empty() {
    let mut table = CountryTable::new();
    let first = table.insert(country(1)).unwrap();
    let second = table.insert(country(2)).unwrap();
    table.sample_history(HistoryEvery::Monthly);
    assert_eq!(
        series(&table.get_treasury_history(second).unwrap()),
        [0, 0, 0, 2]
    );

    table.remove(second).unwrap();
    table.sample_history(HistoryEvery::Monthly);
    // The free slot kept the default ring; nothing was pushed into it.
    assert_eq!(
        table.treasury_history_column().get(1),
        Some(&Ring::<Fx, 4>::default())
    );
    assert_eq!(
        series(&table.get_treasury_history(first).unwrap()),
        [0, 0, 1, 1]
    );

    let reused = table.insert(country(9)).unwrap();
    assert_eq!(reused.index(), second.index());
    assert_eq!(
        table.get_treasury_history(reused),
        Some(Ring::<Fx, 4>::default())
    );
}

#[test]
fn history_survives_a_save_and_a_load() {
    let mut table = CountryTable::new();
    let id = table.insert(country(3)).unwrap();
    for step in 0..6 {
        table.set_treasury(id, Fx::from_int(10 + step));
        table.sample_history(HistoryEvery::Monthly);
    }
    let restored = CountryTable::restore(&parts_of(&table)).unwrap();
    assert_eq!(canonical_bytes(&restored), canonical_bytes(&table));
    assert_eq!(
        AnyTable::state_hash(&restored, false),
        AnyTable::state_hash(&table, true)
    );
    assert_eq!(
        series(&restored.get_treasury_history(id).unwrap()),
        [12, 13, 14, 15]
    );
}

#[test]
fn a_snapshot_keeps_the_history_it_was_taken_with() {
    let mut table = CountryTable::new();
    let id = table.insert(country(1)).unwrap();
    let mut world = world_of(table);
    world
        .table_mut::<CountryTable>()
        .unwrap()
        .sample_history(HistoryEvery::Monthly);
    let before = world.snapshot();
    let before_hash = before.hash();

    world
        .table_mut::<CountryTable>()
        .unwrap()
        .sample_history(HistoryEvery::Monthly);
    let ring = |snapshot: &parva_sim::Snapshot| {
        series(
            &snapshot
                .table::<CountryTable>()
                .unwrap()
                .get_treasury_history(id)
                .unwrap(),
        )
    };
    assert_eq!(ring(&before), [0, 0, 0, 1]);
    assert_eq!(ring(&world.snapshot()), [0, 0, 1, 1]);
    assert_eq!(before.hash(), before_hash);
}

#[test]
fn rings_are_values_to_reflection() {
    let mut table = CountryTable::new();
    let id = table.insert(country(8)).unwrap();
    table.sample_history(HistoryEvery::Monthly);
    let column = table.column_dyn("treasury_history").unwrap();
    assert_eq!(
        column.cell_value(id.index() as usize),
        Some(CellValue::Series(vec![
            CellValue::Fx(Fx::ZERO),
            CellValue::Fx(Fx::ZERO),
            CellValue::Fx(Fx::ZERO),
            CellValue::Fx(Fx::from_int(8)),
        ]))
    );
}

/// The sampling systems are exclusive systems that write their table, on the
/// schedule of the attribute.
#[test]
fn history_systems_declare_a_write_of_their_table() {
    let sim = sim_with(world_of(CountryTable::new()));
    let samplers: Vec<_> = sim
        .systems()
        .iter()
        .filter(|system| system.name().starts_with("history:"))
        .map(|system| {
            (
                system.name(),
                system.schedule(),
                system.access().writes().to_vec(),
            )
        })
        .collect();
    assert_eq!(
        samplers,
        [
            ("history:country:daily", Schedule::daily(), vec!["country"]),
            (
                "history:country:monthly",
                Schedule::monthly(),
                vec!["country"]
            ),
        ]
    );
}
