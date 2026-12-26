//! Memory accounting and the command log bound: the count of a table of a known
//! size, of the queue and of the logs; a bounded log that does not grow over a
//! long run; and neither changing what the simulation computes.

mod common;

use std::mem::size_of;

use parva_sim::{
    CanonWriter, CommandLog, CommandOutcome, CommandRecord, CommandSource, EventKind, Fx,
    IndexMemory, Issuer, Ring, SimConfig, Table, TableMemory, World,
};

use common::*;

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
struct Country {
    treasury: Fx,
    #[save(skip)]
    rank: u32,
}

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
struct Province {
    #[relation]
    owner: CountryId,
    #[history(len = 3, every = "daily")]
    population: u32,
}

#[derive(Table)]
#[table(name = "border", id = BorderId, kind = Pair, key = (a, b), symmetric)]
struct Border {
    #[relation]
    a: CountryId,
    #[relation]
    b: CountryId,
    length: u32,
}

const COUNTRIES: usize = 10;
const PROVINCES: usize = 1500;
/// Key, list pointer, two reference counts and the list header.
const PER_TARGET: usize = 8 + size_of::<usize>() * 3 + size_of::<Vec<u64>>();
const PER_PAIR_KEY: usize =
    8 + size_of::<usize>() * 3 + size_of::<std::collections::BTreeMap<u64, u64>>();

fn known_world() -> (World, Vec<CountryId>) {
    let mut countries = CountryTable::new();
    let ids: Vec<CountryId> = (0..COUNTRIES)
        .map(|n| {
            countries
                .insert(Country {
                    treasury: Fx::from_int(n as i64),
                    rank: 0,
                })
                .unwrap()
        })
        .collect();
    let mut provinces = ProvinceTable::new();
    for n in 0..PROVINCES {
        // Every third province has no owner and is in no index.
        let owner = if n % 3 == 0 {
            CountryId::NONE
        } else {
            ids[n % COUNTRIES]
        };
        provinces
            .insert(Province {
                owner,
                population: 1,
            })
            .unwrap();
    }
    let mut borders = BorderTable::new();
    for pair in ids.windows(2).take(4) {
        borders
            .upsert(Border {
                a: pair[0],
                b: pair[1],
                length: 1,
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(countries).unwrap();
    world.insert(provinces).unwrap();
    world.insert(borders).unwrap();
    (world, ids)
}

fn table<'a>(tables: &'a [TableMemory], name: &str) -> &'a TableMemory {
    tables.iter().find(|table| table.table == name).unwrap()
}

#[test]
fn a_table_of_a_known_size_is_counted_exactly() {
    let (world, ids) = known_world();
    let memory = world.memory();
    let names: Vec<&str> = memory.tables.iter().map(|table| table.table).collect();
    assert_eq!(names, ["border", "country", "province"]);

    // The allocator is two `u32` columns in every table. Cells are counted per
    // row, not per chunk of room set aside for them.
    let allocator = 2 * COUNTRIES * size_of::<u32>();
    let country = table(&memory.tables, "country");
    assert_eq!(country.rows, COUNTRIES as u64);
    assert_eq!(
        country.column_bytes,
        // treasury, and `rank`, which is not saved but is memory all the same.
        (allocator + COUNTRIES * size_of::<Fx>() + COUNTRIES * size_of::<u32>()) as u64
    );
    assert!(country.indexes.is_empty());

    let province = table(&memory.tables, "province");
    assert_eq!(province.rows, PROVINCES as u64);
    // A ring keeps its three samples on the heap, beside its own size.
    let history = PROVINCES * (size_of::<Ring<u32, 3>>() + 3 * size_of::<u32>());
    assert_eq!(
        province.column_bytes,
        (2 * PROVINCES * size_of::<u32>()
            + PROVINCES * size_of::<CountryId>()
            + PROVINCES * size_of::<u32>()
            + history) as u64
    );
    let owned: usize = {
        let provinces = world.table::<ProvinceTable>().unwrap();
        ids.iter().map(|id| provinces.by_owner(*id).len()).sum()
    };
    assert_eq!(owned, PROVINCES - PROVINCES.div_ceil(3));
    assert_eq!(
        province.indexes,
        [IndexMemory {
            name: "owner",
            entries: owned as u64,
            bytes: (COUNTRIES * PER_TARGET + owned * size_of::<CountryId>()) as u64,
        }]
    );

    // Four symmetric borders of a chain of five countries: eight entries under
    // five keys, and each relation column has its own reverse index.
    let border = table(&memory.tables, "border");
    let pairs = border.indexes.iter().find(|i| i.name == "$pair").unwrap();
    assert_eq!(pairs.entries, 8);
    assert_eq!(pairs.bytes, (5 * PER_PAIR_KEY + 8 * 16) as u64);
    assert_eq!(border.indexes.len(), 3);
    assert_eq!(border.index_bytes(), {
        let columns = 2 * (4 * PER_TARGET + 4 * 8);
        (columns + 5 * PER_PAIR_KEY + 8 * 16) as u64
    });

    assert_eq!(
        memory.total_bytes(),
        memory
            .tables
            .iter()
            .map(|t| t.column_bytes + t.index_bytes())
            .sum::<u64>()
    );
}

#[test]
fn removing_and_moving_rows_moves_the_index_count() {
    let (mut world, ids) = known_world();
    let provinces = world.table_mut::<ProvinceTable>().unwrap();
    let moved = provinces.by_owner(ids[1]).to_vec();
    for id in &moved {
        provinces.set_owner(*id, ids[2]);
    }
    let memory = world.memory();
    let index = table(&memory.tables, "province").indexes[0];
    let provinces = world.table::<ProvinceTable>().unwrap();
    let entries: usize = ids.iter().map(|id| provinces.by_owner(*id).len()).sum();
    assert_eq!(index.entries, entries as u64);
    assert_eq!(
        index.bytes,
        ((COUNTRIES - 1) * PER_TARGET + entries * 8) as u64
    );
}

#[test]
fn queued_events_are_counted_with_their_payloads() {
    let mut world = World::new();
    assert_eq!(world.memory().queue.bytes, 0);
    world.schedule_event(1, 0, EventKind(1), Vec::new());
    let entry = world.memory().queue.bytes;
    assert!(entry > 0);
    world.schedule_event(2, 0, EventKind(1), vec![0; 4]);
    world.schedule_event(3, 0, EventKind(1), vec![0; 16]);
    let memory = world.memory();
    assert_eq!(memory.queue.events, 3);
    assert_eq!(memory.queue.bytes, 3 * entry + 20);
    assert_eq!(memory.total_bytes(), memory.queue.bytes);
}

/// A gift to an agent that never exists: every record of it is refused, and so
/// takes the same room, however long the run.
fn gift(seq: u64) -> Gift {
    Gift {
        agent: agent_from_raw(1_000_000),
        amount: Fx::from_int(seq as i64),
    }
}

/// Runs `ticks` ticks with one command each, calling `after` after every tick.
fn run_with_gifts(sim: &mut parva_sim::Sim, ticks: u64, mut after: impl FnMut(&parva_sim::Sim)) {
    for _ in 0..ticks {
        // Goes up across calls, as the issuer's sequence numbers must.
        let seq = sim.tick() + 1;
        let mut payload = CanonWriter::new_vec();
        parva_sim::Command::encode(&gift(seq), &mut payload);
        sim.submit_record(&CommandRecord {
            tick: sim.tick(),
            issuer: Issuer(1),
            seq,
            kind: "test.gift".to_owned(),
            payload: payload.into_inner(),
            outcome: CommandOutcome::Applied,
        })
        .unwrap();
        sim.step().unwrap();
        after(sim);
    }
}

#[test]
fn a_bounded_command_log_does_not_grow_over_a_long_run() {
    const LIMIT: u32 = 64;
    let mut unbounded = full_sim(3);
    run_with_gifts(&mut unbounded, 3000, |_| {});

    let mut bounded = full_builder(3)
        .config(SimConfig {
            seed: 3,
            command_log_limit: Some(LIMIT),
            ..SimConfig::default()
        })
        .build(world_with_plague())
        .unwrap();
    let (mut early, mut late) = (0u64, 0u64);
    run_with_gifts(&mut bounded, 3000, |sim| {
        let bytes = sim.memory().logs.command_bytes;
        if sim.tick() <= 500 {
            early = early.max(bytes);
        } else {
            late = late.max(bytes);
        }
    });

    // The bound changes neither the state nor any hash.
    assert_eq!(bounded.hash_log().entries(), unbounded.hash_log().entries());
    assert_eq!(
        bounded.world().canonical_bytes(),
        unbounded.world().canonical_bytes()
    );

    assert!(late <= early, "the log grew: {early} then {late} bytes");
    let all = unbounded.command_log();
    let kept = bounded.command_log();
    assert_eq!(kept.len(), LIMIT as usize);
    assert_eq!(kept.dropped(), 3000 - u64::from(LIMIT));
    assert_eq!(kept.records(), &all.records()[all.len() - LIMIT as usize..]);
    let logs = bounded.memory().logs;
    assert_eq!(logs.command_records, u64::from(LIMIT));
    assert_eq!(logs.command_records_dropped, 3000 - u64::from(LIMIT));
    assert!(logs.command_bytes * 8 < unbounded.memory().logs.command_bytes);
    assert_eq!(logs.tick_hashes, 3000);
    assert!(logs.tick_hash_bytes >= 3000 * 16);
}

#[test]
fn the_log_limit_can_be_set_on_a_running_simulation() {
    let mut sim = full_sim(5);
    run_with_gifts(&mut sim, 20, |_| {});
    let last: Vec<_> = sim.command_log().records()[15..].to_vec();
    let bytes = sim.memory().logs.command_bytes;

    sim.set_command_log_limit(Some(5));
    assert_eq!(sim.config().command_log_limit, Some(5));
    assert_eq!(sim.command_log().records(), last);
    assert_eq!(sim.command_log().dropped(), 15);
    assert!(sim.memory().logs.command_bytes < bytes);

    // Lifting the limit does not bring records back.
    sim.set_command_log_limit(None);
    assert_eq!(sim.command_log().len(), 5);
    assert_eq!(sim.command_log().dropped(), 15);

    sim.set_command_log_limit(Some(0));
    assert!(sim.command_log().is_empty());
    assert_eq!(sim.command_log().dropped(), 20);
}

/// A state as a timeline holds it, with the records the log showed then.
struct Held {
    world: World,
    seqs: Vec<(Issuer, u64)>,
    records: Vec<(CommandRecord, CommandSource)>,
    hashes: Vec<parva_sim::TickHash>,
}

fn hold(sim: &parva_sim::Sim) -> Held {
    Held {
        world: sim.world().clone(),
        seqs: sim.applied_seqs(),
        records: sim
            .command_log()
            .sourced()
            .map(|(record, source)| (record.clone(), source))
            .collect(),
        hashes: sim.hash_log().entries().to_vec(),
    }
}

/// Rewinds to `state` with `records` and returns how many the log then misses.
fn rewind(
    sim: &mut parva_sim::Sim,
    state: &Held,
    records: &[(CommandRecord, CommandSource)],
) -> u64 {
    sim.rewind_to(&state.world, &state.seqs, records, &state.hashes)
        .unwrap();
    let dropped = sim.command_log().dropped();
    assert_eq!(sim.memory().logs.command_records_dropped, dropped);
    dropped
}

#[test]
fn after_a_rewind_dropped_counts_what_the_history_of_that_state_misses() {
    // One record per tick, so the history of the state at tick `n` has `n`.
    let mut whole = full_sim(5);
    run_with_gifts(&mut whole, 20, |_| {});
    let all = hold(&whole);

    let mut sim = full_sim(5);
    sim.set_command_log_limit(Some(5));
    run_with_gifts(&mut sim, 3, |_| {});
    let early = hold(&sim);
    run_with_gifts(&mut sim, 7, |_| {});
    let middle = hold(&sim);
    run_with_gifts(&mut sim, 10, |_| {});
    let end = hold(&sim);
    assert_eq!(sim.command_log().dropped(), 15);

    // Ten records behind the state, five of them held, whether the caller
    // gives what the bounded log showed then or the whole history.
    assert_eq!(rewind(&mut sim, &middle, &middle.records), 5);
    assert_eq!(rewind(&mut sim, &middle, &all.records), 5);
    // Forward again, and again: nothing is counted twice.
    for _ in 0..3 {
        assert_eq!(rewind(&mut sim, &end, &all.records), 15);
        assert_eq!(rewind(&mut sim, &end, &end.records), 15);
    }
    // Older than every drop: the history fits the limit.
    assert_eq!(rewind(&mut sim, &early, &all.records), 0);
    assert_eq!(rewind(&mut sim, &early, &early.records), 0);
    // Records the caller no longer has are missing all the same.
    assert_eq!(rewind(&mut sim, &middle, &[]), 10);

    // The count goes on from there.
    assert_eq!(rewind(&mut sim, &middle, &middle.records), 5);
    run_with_gifts(&mut sim, 10, |_| {});
    assert_eq!(sim.command_log().dropped(), 15);

    // Lifting the limit brings nothing back.
    sim.set_command_log_limit(None);
    assert_eq!(rewind(&mut sim, &end, &end.records), 15);
    assert_eq!(rewind(&mut sim, &end, &all.records), 0);

    // A simulation built on a copied world starts a history of its own.
    let mut rebuilt = full_builder(5).build(end.world.clone()).unwrap();
    let fresh = hold(&rebuilt);
    assert_eq!(rewind(&mut rebuilt, &fresh, &[]), 0);
}

#[test]
fn counting_memory_changes_nothing() {
    let mut plain = full_sim(0xFEED);
    plain.run(400).unwrap();

    let mut counted = full_sim(0xFEED);
    for _ in 0..400 {
        counted.step().unwrap();
        assert!(counted.memory().total_bytes() > 0);
    }
    assert_eq!(counted.hash_log().entries(), plain.hash_log().entries());
    assert_eq!(
        counted.world().canonical_bytes(),
        plain.world().canonical_bytes()
    );
}

#[test]
fn a_write_after_a_snapshot_does_not_move_the_count() {
    let (mut world, ids) = known_world();
    let before = world.memory();
    // A write while the chunk is shared copies it, and the copy sets aside room
    // for its rows only, not for a whole chunk.
    let snapshot = world.clone();
    let countries = world.table_mut::<CountryTable>().unwrap();
    countries.set_treasury(ids[0], Fx::from_int(7));
    let provinces = world.table_mut::<ProvinceTable>().unwrap();
    let province = provinces.by_owner(ids[1])[0];
    provinces.set_population(province, 9);
    assert_eq!(world.memory(), before);
    assert_eq!(snapshot.memory(), before);
}

#[test]
fn spare_room_is_not_counted() {
    let roomy = |bytes: &[u8]| {
        let mut spare = Vec::with_capacity(4096);
        spare.extend_from_slice(bytes);
        spare
    };
    let text = |value: &str| {
        let mut spare = String::with_capacity(4096);
        spare.push_str(value);
        spare
    };

    let (mut exact, mut spare) = (World::new(), World::new());
    exact.schedule_event(1, 0, EventKind(1), vec![3; 4]);
    spare.schedule_event(1, 0, EventKind(1), roomy(&[3; 4]));
    assert_eq!(exact.memory().queue, spare.memory().queue);

    let record = |kind: String, payload: Vec<u8>, key: String| CommandRecord {
        tick: 1,
        issuer: Issuer(1),
        seq: 1,
        kind,
        payload,
        outcome: CommandOutcome::Rejected { key },
    };
    let exact =
        CommandLog::from_records(vec![record("kind".to_owned(), vec![3; 4], "no".to_owned())]);
    let mut records = Vec::with_capacity(64);
    records.push(record(text("kind"), roomy(&[3; 4]), text("no")));
    let spare = CommandLog::from_records(records);
    assert_eq!(exact.memory_bytes(), spare.memory_bytes());
    assert_eq!(
        exact.memory_bytes(),
        (size_of::<CommandRecord>() + size_of::<CommandSource>() + 4 + 4 + 2) as u64
    );
}
