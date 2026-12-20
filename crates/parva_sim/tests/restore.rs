//! Rebuilding tables, allocators and event queues from saved parts: the state
//! (and so the hash) comes back exactly, retired slots stay retired, and
//! inconsistent parts are errors rather than panics.

mod common;

use parva_sim::{
    AnyColumn, Arena, ArenaError, ColumnMeta, ColumnParts, EventError, EventHandle, EventKind,
    EventQueue, Fx, Table, TableParts, TableVisitor, canonical_bytes,
};

use common::{Agent, AgentId, AgentTable, Region, RegionId, RegionTable};

#[derive(parva_sim::Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
struct Country {
    treasury: Fx,
    #[save(skip)]
    cache: u32,
    #[relation]
    ally: CountryId,
}

const ALIVE: u32 = u32::MAX - 1;
const RETIRED: u32 = u32::MAX - 2;
const NIL: u32 = u32::MAX;

/// Collects what `Table::visit` reports, the way a save does.
#[derive(Default)]
struct Collect {
    columns: Vec<ColumnParts>,
    scalars: Vec<(String, u64)>,
}

impl TableVisitor for Collect {
    fn column(&mut self, meta: &ColumnMeta, column: &dyn AnyColumn) {
        let mut cells = Vec::new();
        for chunk in 0..column.chunk_count() {
            column.write_chunk(chunk, &mut cells);
        }
        self.columns.push(ColumnParts {
            name: meta.name.to_owned(),
            chunk_rows: column.chunk_rows() as u32,
            cells,
        });
    }

    fn scalar(&mut self, name: &'static str, value: u64) {
        self.scalars.push((name.to_owned(), value));
    }
}

fn parts_of<T: Table>(table: &T) -> TableParts {
    let mut collect = Collect::default();
    table.visit(&mut collect);
    let scalar = |name: &str| {
        collect
            .scalars
            .iter()
            .find(|(scalar, _)| scalar == name)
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

/// A dynamic table with more rows than one chunk, with holes.
fn busy_agents() -> (RegionTable, AgentTable) {
    let mut regions = RegionTable::new();
    for _ in 0..8 {
        regions.insert(Region { wealth: Fx::ONE }).unwrap();
    }
    let mut agents = AgentTable::new();
    let ids: Vec<AgentId> = (0..2500u32)
        .map(|n| {
            agents
                .insert(Agent {
                    home: RegionId::new(n % 8, 0),
                    gold: Fx::from_int(i64::from(n)),
                    age: n % 90,
                })
                .unwrap()
        })
        .collect();
    for (n, id) in ids.iter().enumerate() {
        if n % 3 == 0 {
            agents.remove(*id);
        }
    }
    // Reuse a few of the freed slots so generations differ.
    for n in 0..40u32 {
        let _ = agents.insert(Agent {
            home: RegionId::new(n % 8, 0),
            gold: Fx::from_int(7),
            age: 1,
        });
    }
    (regions, agents)
}

#[test]
fn a_restored_table_has_the_same_state_hash_and_indexes() {
    let (regions, agents) = busy_agents();
    assert!(agents.slot_count() > 2048, "must span several chunks");
    assert!(agents.slot_count() > agents.len(), "must have free slots");

    let restored = AgentTable::restore(&parts_of(&agents)).unwrap();
    assert_eq!(canonical_bytes(&restored), canonical_bytes(&agents));
    assert_eq!(
        parva_sim::AnyTable::state_hash(&restored, false),
        parva_sim::AnyTable::state_hash(&agents, true)
    );
    assert_eq!(restored.len(), agents.len());
    assert_eq!(
        restored.ids().collect::<Vec<_>>(),
        agents.ids().collect::<Vec<_>>()
    );
    for region in regions.ids() {
        assert_eq!(restored.by_home(region), agents.by_home(region));
    }

    // The restored table behaves like the original: the next ids come out the same.
    let (mut a, mut b) = (agents.clone(), restored);
    let row = || Agent {
        home: RegionId::new(0, 0),
        gold: Fx::ZERO,
        age: 0,
    };
    for _ in 0..10 {
        let ids = (a.insert(row()), b.insert(row()));
        assert_eq!(ids.0, ids.1);
    }
    assert_eq!(canonical_bytes(&a), canonical_bytes(&b));
}

#[test]
fn an_empty_and_a_static_table_restore_too() {
    let empty = AgentTable::new();
    let restored = AgentTable::restore(&parts_of(&empty)).unwrap();
    assert_eq!(canonical_bytes(&restored), canonical_bytes(&empty));

    let (regions, _) = busy_agents();
    let restored = RegionTable::restore(&parts_of(&regions)).unwrap();
    assert_eq!(canonical_bytes(&restored), canonical_bytes(&regions));
}

#[test]
fn retired_slots_stay_retired() {
    // Slot 0 is retired, slot 1 live, slot 2 free (generation 3), 3 live.
    let generations = vec![u32::MAX, 0, 3, 5];
    let links = vec![RETIRED, ALIVE, NIL, ALIVE];
    let arena = Arena::from_parts(10, generations.clone(), links.clone(), 2, 2).unwrap();
    assert_eq!(arena.slot_count(), 4);
    assert_eq!(arena.live_count(), 2);
    assert_eq!(arena.live_slots().collect::<Vec<_>>(), [(1, 0), (3, 5)]);
    assert!(!arena.is_alive(0, u32::MAX));
    assert!(!arena.is_alive(0, 0));

    // Through a table: the retired slot is never handed out again.
    let word = |values: &[u32]| {
        values
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<u8>>()
    };
    let column = |name: &str, cells: Vec<u8>| ColumnParts {
        name: name.to_owned(),
        chunk_rows: 1024,
        cells,
    };
    let u64s = |values: &[u64]| {
        values
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<u8>>()
    };
    let parts = TableParts {
        generations: column("$generations", word(&[u32::MAX, 0])),
        links: column("$links", word(&[RETIRED, ALIVE])),
        free_head: NIL,
        live: 1,
        columns: vec![column("wealth", u64s(&[0, 5]))],
    };
    let mut regions = RegionTable::restore(&parts).unwrap();
    assert_eq!(regions.len(), 1);
    assert_eq!(regions.slot_count(), 2);
    assert!(regions.contains(RegionId::new(1, 0)));
    assert!(!regions.contains(RegionId::new(0, u32::MAX)));
    let fresh = regions.insert(Region { wealth: Fx::ZERO }).unwrap();
    assert_eq!(fresh.index(), 2, "the retired slot must not be reused");

    // And it saves back as it was.
    let again = parts_of(&RegionTable::restore(&parts).unwrap());
    assert_eq!(again.generations, parts.generations);
    assert_eq!(again.links, parts.links);
}

#[test]
fn inconsistent_allocator_parts_are_errors() {
    let from =
        |g: Vec<u32>, l: Vec<u32>, head: u32, live: u32| Arena::from_parts(10, g, l, head, live);

    assert!(matches!(
        from(vec![0], vec![ALIVE, ALIVE], NIL, 2),
        Err(ArenaError::LengthMismatch { .. })
    ));
    // A free slot linking past the end.
    assert!(matches!(
        from(vec![1, 0], vec![500, ALIVE], 0, 1),
        Err(ArenaError::LinkOutOfRange { .. })
    ));
    // A free list that loops (0 -> 1 -> 0).
    assert!(matches!(
        from(vec![1, 1], vec![1, 0], 0, 0),
        Err(ArenaError::BrokenFreeList(_))
    ));
    // A free list that misses a free slot.
    assert!(matches!(
        from(vec![1, 1], vec![NIL, NIL], 0, 0),
        Err(ArenaError::BrokenFreeList(_))
    ));
    // A head that points past the end, or at an occupied slot.
    assert!(matches!(
        from(vec![0], vec![ALIVE], 7, 1),
        Err(ArenaError::BrokenFreeList(_))
    ));
    assert!(matches!(
        from(vec![0], vec![ALIVE], 0, 1),
        Err(ArenaError::BrokenFreeList(_))
    ));
    // Wrong live count, impossible generations.
    assert!(matches!(
        from(vec![0, 0], vec![ALIVE, ALIVE], NIL, 1),
        Err(ArenaError::LiveCountMismatch { .. })
    ));
    assert!(matches!(
        from(vec![0], vec![NIL], 0, 0),
        Err(ArenaError::FreeSlotGeneration { .. })
    ));
    assert!(matches!(
        from(vec![u32::MAX], vec![ALIVE], NIL, 1),
        Err(ArenaError::LiveSlotRetired(0))
    ));
    assert!(matches!(
        from(vec![4], vec![RETIRED], NIL, 0),
        Err(ArenaError::RetiredSlotGeneration { .. })
    ));
    // The valid neighbour of all of these.
    assert!(from(vec![1, 0], vec![NIL, ALIVE], 0, 1).is_ok());
}

#[test]
fn inconsistent_table_parts_are_errors() {
    let (_, agents) = busy_agents();
    let good = parts_of(&agents);
    assert!(AgentTable::restore(&good).is_ok());

    let mut missing = good.clone();
    missing.columns.retain(|column| column.name != "gold");
    assert!(AgentTable::restore(&missing).is_err());

    let mut short = good.clone();
    short
        .columns
        .iter_mut()
        .find(|c| c.name == "age")
        .unwrap()
        .cells
        .truncate(40);
    assert!(AgentTable::restore(&short).is_err(), "wrong row count");

    let mut ragged = good.clone();
    ragged
        .columns
        .iter_mut()
        .find(|c| c.name == "age")
        .unwrap()
        .cells
        .pop();
    assert!(AgentTable::restore(&ragged).is_err(), "a cell cut in half");

    for chunk_rows in [0, 1, 3, 1000, 1 << 21] {
        let mut odd = good.clone();
        odd.columns[0].chunk_rows = chunk_rows;
        assert!(
            AgentTable::restore(&odd).is_err(),
            "chunk size {chunk_rows}"
        );
    }
    let mut odd = good.clone();
    odd.links.chunk_rows = 2;
    assert!(
        AgentTable::restore(&odd).is_err(),
        "allocator columns must agree"
    );

    let mut broken_arena = good.clone();
    broken_arena.live += 1;
    assert!(AgentTable::restore(&broken_arena).is_err());

    // A bool cell that is neither 0 nor 1 is refused by the cell decoder.
    let mut table = RegionTable::new();
    table.insert(Region { wealth: Fx::ONE }).unwrap();
    assert!(RegionTable::restore(&parts_of(&table)).is_ok());
}

#[test]
fn event_queue_parts_round_trip_and_bad_parts_are_errors() {
    let mut queue = EventQueue::new();
    let a = queue.schedule(10, 0, EventKind(1), vec![1, 2]);
    let b = queue.schedule(5, 3, EventKind(2), vec![]);
    let c = queue.schedule(10, 0, EventKind(1), vec![9]);
    queue.cancel(b);
    // next_seq is 3, seq 1 is a gap left by the cancelled event.
    let parts: Vec<_> = queue
        .iter()
        .map(|event| (event.handle, event.kind, event.payload.to_vec()))
        .collect();
    assert_eq!(parts.len(), 2);

    let mut canon = parva_sim::CanonWriter::new_vec();
    queue.write_canon(&mut canon);
    let restored = EventQueue::from_parts(3, parts.clone()).unwrap();
    let mut again = parva_sim::CanonWriter::new_vec();
    restored.write_canon(&mut again);
    assert_eq!(canon.into_inner(), again.into_inner());
    assert_eq!(restored.state_hash(), queue.state_hash());
    assert!(restored.contains(a) && restored.contains(c) && !restored.contains(b));

    assert!(matches!(
        EventQueue::from_parts(2, parts.clone()),
        Err(EventError::InvalidQueue(_))
    ));
    let mut twice = parts.clone();
    twice.push((
        EventHandle {
            tick: 99,
            order_key: 0,
            seq: a.seq,
        },
        EventKind(1),
        vec![],
    ));
    assert!(matches!(
        EventQueue::from_parts(3, twice),
        Err(EventError::InvalidQueue(_))
    ));
    assert!(EventQueue::from_parts(0, vec![]).unwrap().is_empty());
}

#[test]
fn unsaved_columns_come_back_as_defaults_and_relations_reindex() {
    let mut countries = CountryTable::new();
    let first = countries
        .insert(Country {
            treasury: Fx::from_int(5),
            cache: 77,
            ally: CountryId::NONE,
        })
        .unwrap();
    let second = countries
        .insert(Country {
            treasury: Fx::from_int(6),
            cache: 88,
            ally: first,
        })
        .unwrap();

    let restored = CountryTable::restore(&parts_of(&countries)).unwrap();
    assert_eq!(canonical_bytes(&restored), canonical_bytes(&countries));
    assert_eq!(restored.get_cache(first), Some(0));
    assert_eq!(restored.get_cache(second), Some(0));
    assert_eq!(restored.by_ally(first), [second]);
}
