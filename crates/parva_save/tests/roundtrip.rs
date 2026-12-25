//! Save -> load gives back the same world, and a resumed run is
//! indistinguishable from one that never stopped.

mod common;

use parva_save::{
    Codec, Expect, Limits, SaveError, SaveOptions, SimResume, TableRegistry, dump_json, encode_sim,
    encode_snapshot, load_save, load_save_file, read_doc, read_save_header, write_save_file,
};
use parva_sim::{
    Fx, HistoryEvery, HistoryTable, Issuer, Reflect, Ring, SubmitError, Table, TableKind, World,
};

use common::*;

fn load(bytes: Vec<u8>) -> parva_save::LoadedSave {
    load_save(bytes, &registry(), &Expect::default(), &Limits::default()).unwrap()
}

#[test]
fn loaded_world_has_the_same_hash_and_bytes() {
    let sim = aged_sim();
    let world = sim.world();
    assert!(
        world.table::<AgentTable>().unwrap().slot_count()
            > world.table::<AgentTable>().unwrap().len(),
        "the script must have freed agent slots"
    );

    let loaded = load(encode_sim(&sim, &identity(), &registry(), &options()).unwrap());

    assert_eq!(loaded.world.hash(), world.hash());
    assert_eq!(loaded.world.hash_from_scratch(), world.hash_from_scratch());
    assert_eq!(loaded.world.canonical_bytes(), world.canonical_bytes());
    assert_eq!(loaded.world.table_hashes(), world.table_hashes());
    assert_eq!(loaded.world.tick(), AGED_TICK);
    assert_eq!(loaded.header.tick, AGED_TICK);
    assert_eq!(loaded.header.world_hash, world.hash());
    assert_eq!(loaded.header.seed, SEED);
    assert_eq!(loaded.resume.seed, SEED);
    assert_eq!(loaded.resume.applied_seqs, sim.applied_seqs());
    assert!(!loaded.resume.applied_seqs.is_empty());

    // The queue came back as it was, sequence numbers included.
    let before: Vec<_> = world
        .events()
        .iter()
        .map(|e| (e.handle, e.kind, e.payload.to_vec()))
        .collect();
    let after: Vec<_> = loaded
        .world
        .events()
        .iter()
        .map(|e| (e.handle, e.kind, e.payload.to_vec()))
        .collect();
    assert_eq!(before, after);
    assert!(!before.is_empty());

    // Derived data is rebuilt: the reverse relation index answers like the original's.
    let (old, new) = (
        world.table::<RegionTable>().unwrap(),
        loaded.world.table::<RegionTable>().unwrap(),
    );
    let (old_agents, new_agents) = (
        world.table::<AgentTable>().unwrap(),
        loaded.world.table::<AgentTable>().unwrap(),
    );
    for region in old.ids() {
        assert_eq!(new_agents.by_home(region), old_agents.by_home(region));
    }
    assert_eq!(new.len(), old.len());
}

#[test]
fn resumed_run_reaches_the_same_hashes_as_the_uninterrupted_run() {
    let mut straight = full_sim(SEED);
    run_script(&mut straight, 0, 1500);

    let mut first_half = full_sim(SEED);
    run_script(&mut first_half, 0, 700);
    let bytes = encode_sim(&first_half, &identity(), &registry(), &options()).unwrap();
    drop(first_half);

    let loaded = load(bytes);
    let mut resumed = sim_around(loaded.world, loaded.resume.seed);
    loaded.resume.apply_to(&mut resumed);
    run_script(&mut resumed, 700, 1500);

    assert_eq!(resumed.world().hash(), straight.world().hash());
    assert_eq!(
        resumed.world().canonical_bytes(),
        straight.world().canonical_bytes()
    );
    for entry in resumed.hash_log().entries() {
        assert_eq!(
            straight.hash_log().hash_at(entry.tick),
            Some(entry.hash),
            "tick {}",
            entry.tick
        );
    }
    assert_eq!(resumed.hash_log().entries().first().unwrap().tick, 700);
    assert_eq!(resumed.hash_log().len(), 800);
}

#[test]
fn every_codec_round_trips() {
    let sim = aged_sim();
    let mut sizes = Vec::new();
    for codec in [Codec::Raw, Codec::Zstd, Codec::Lz4] {
        let options = SaveOptions {
            codec,
            ..SaveOptions::default()
        };
        let bytes = encode_sim(&sim, &identity(), &registry(), &options).unwrap();
        sizes.push(bytes.len());
        let loaded = load(bytes);
        assert_eq!(loaded.world.hash(), sim.world().hash(), "{codec:?}");
    }
    assert!(sizes[1] < sizes[0], "zstd must beat raw: {sizes:?}");
    assert!(sizes[2] < sizes[0], "lz4 must beat raw: {sizes:?}");
}

#[test]
fn saving_is_deterministic_and_does_not_disturb_the_run() {
    let mut sim = aged_sim();
    let first = encode_sim(&sim, &identity(), &registry(), &options()).unwrap();
    let second = encode_sim(&sim, &identity(), &registry(), &options()).unwrap();
    assert_eq!(first, second);
    let hash = sim.world().hash();
    assert_eq!(sim.world().hash_from_scratch(), hash);
    sim.step().unwrap();
    assert_ne!(sim.world().hash(), hash);
}

#[test]
fn a_snapshot_saves_the_state_it_was_taken_at_while_the_run_goes_on() {
    let mut sim = aged_sim();
    let snapshot = sim.snapshot();
    let resume = SimResume::of(&sim);
    let at_snapshot = sim.world().hash();
    run_script(&mut sim, AGED_TICK, AGED_TICK + 100);
    assert_ne!(sim.world().hash(), at_snapshot);

    let bytes = encode_snapshot(&snapshot, &resume, &identity(), &registry(), &options()).unwrap();
    let loaded = load(bytes);
    assert_eq!(loaded.world.hash(), at_snapshot);
    assert_eq!(loaded.world.tick(), AGED_TICK);
}

#[test]
fn issuer_marks_survive_so_old_commands_stay_stale() {
    let sim = aged_sim();
    let (issuer, seq) = *sim.applied_seqs().first().unwrap();
    let loaded = load(encode_sim(&sim, &identity(), &registry(), &options()).unwrap());
    let command = Gift {
        agent: AgentId::new(25, 0),
        amount: Fx::ONE,
    };

    // Without the marks the replayed command would be accepted a second time.
    let mut without = sim_around(loaded.world.clone(), loaded.resume.seed);
    assert!(without.submit(issuer, seq, command.clone()).is_ok());

    let mut guarded = sim_around(loaded.world.clone(), loaded.resume.seed);
    loaded.resume.apply_to(&mut guarded);
    assert!(matches!(
        guarded.submit(issuer, seq, command.clone()),
        Err(SubmitError::Stale { .. })
    ));
    assert!(guarded.submit(issuer, seq + 1, command).is_ok());
}

#[test]
fn a_simulation_with_queued_commands_is_not_saved() {
    let mut sim = aged_sim();
    sim.submit(
        Issuer(9),
        1,
        Gift {
            agent: AgentId::new(25, 0),
            amount: Fx::ONE,
        },
    )
    .unwrap();
    let error = encode_sim(&sim, &identity(), &registry(), &options()).unwrap_err();
    assert!(matches!(error, SaveError::PendingCommands(1)), "{error}");
}

#[test]
fn identity_mismatches_are_refused_before_any_section_is_read() {
    let bytes = aged_save();
    let limits = Limits::default();
    let wrong_game = Expect {
        game_id: Some("other".into()),
        ..Expect::default()
    };
    assert!(matches!(
        load_save(bytes.clone(), &registry(), &wrong_game, &limits),
        Err(SaveError::GameMismatch { .. })
    ));
    let wrong_content = Expect {
        content_fingerprint: Some([1; 32]),
        ..Expect::default()
    };
    assert!(matches!(
        load_save(bytes.clone(), &registry(), &wrong_content, &limits),
        Err(SaveError::ContentMismatch)
    ));
    let wrong_map = Expect {
        map_fingerprint: Some([1; 32]),
        ..Expect::default()
    };
    assert!(matches!(
        load_save(bytes.clone(), &registry(), &wrong_map, &limits),
        Err(SaveError::MapMismatch)
    ));
    let right = Expect {
        game_id: Some("test-game".into()),
        content_fingerprint: Some([7; 32]),
        map_fingerprint: Some([9; 32]),
    };
    assert!(load_save(bytes, &registry(), &right, &limits).is_ok());
}

#[test]
fn the_registry_must_match_the_tables() {
    let sim = aged_sim();
    let mut partial = parva_save::TableRegistry::new();
    partial.register::<RegionTable>().unwrap();
    partial.register::<AgentTable>().unwrap();
    let error = encode_sim(&sim, &identity(), &partial, &options()).unwrap_err();
    assert!(
        matches!(error, SaveError::TableMismatch(ref name) if name == "ledger"),
        "{error}"
    );

    let error = load_save(
        aged_save(),
        &partial,
        &Expect::default(),
        &Limits::default(),
    )
    .unwrap_err();
    assert!(
        matches!(error, SaveError::TableMismatch(ref name) if name == "ledger"),
        "{error}"
    );

    let mut twice = parva_save::TableRegistry::new();
    twice.register::<RegionTable>().unwrap();
    assert!(matches!(
        twice.register::<RegionTable>(),
        Err(SaveError::DuplicateTable(_))
    ));
}

#[test]
fn files_are_written_atomically_and_the_header_reads_alone() {
    let dir = TempDir::new("files");
    let path = dir.path("slot1.save");
    let sim = aged_sim();
    let bytes = encode_sim(&sim, &identity(), &registry(), &options()).unwrap();
    write_save_file(&path, &bytes).unwrap();
    assert_eq!(
        std::fs::read_dir(&dir.0).unwrap().count(),
        1,
        "no temporary file may remain"
    );

    let limits = Limits::default();
    let header = read_save_header(&path, &limits).unwrap();
    assert_eq!(header.game_id, "test-game");
    assert_eq!(header.game_version, "0.1.0");
    assert_eq!(header.tick, AGED_TICK);
    assert_eq!(header.seed, SEED);
    assert_eq!(header.content_fingerprint, [7; 32]);
    assert_eq!(header.map_fingerprint, [9; 32]);
    assert_eq!(header.world_hash, sim.world().hash());

    let loaded = load_save_file(&path, &registry(), &Expect::default(), &limits).unwrap();
    assert_eq!(loaded.world.hash(), sim.world().hash());

    // Overwriting replaces the file whole.
    write_save_file(&path, &bytes).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn json_dump_describes_the_save_without_a_registry() {
    let sim = aged_sim();
    let bytes = encode_sim(&sim, &identity(), &registry(), &options()).unwrap();
    let dump = dump_json(bytes, &Limits::default()).unwrap();

    assert_eq!(dump["header"]["kind"], "save");
    assert_eq!(dump["header"]["game_id"], "test-game");
    assert_eq!(dump["header"]["tick"], AGED_TICK);
    assert_eq!(dump["header"]["content_fingerprint"], "07".repeat(32));
    let region = &dump["tables"]["region"];
    let wealth = region["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "wealth")
        .unwrap();
    assert_eq!(wealth["ty"], "Fx");
    assert_eq!(wealth["fx_scale"], 10_000);
    assert_eq!(wealth["rows"], 8);
    let open = region["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "open")
        .unwrap();
    assert_eq!(open["values"][0], true);
    assert_eq!(open["values"][1], false);
    let homes = dump["tables"]["agent"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "home")
        .unwrap();
    assert_eq!(homes["relation"], "region");
    assert!(
        dump["tables"]["agent"]["scalars"]["$live"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(dump["events"]["next_seq"].as_u64().unwrap() >= 1);
    assert_eq!(dump["events"]["queue"][0]["kind"], 1);
    assert!(dump["applied_seqs"].as_array().unwrap().len() >= 2);
    // The dump is plain JSON text.
    assert!(serde_json::to_string(&dump).unwrap().len() > 1000);
}

// --- history rings and pair tables ----------------------------------------------------

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
struct Country {
    #[history(len = 4, every = "monthly")]
    treasury: Fx,
    #[history(len = 3, every = "daily")]
    stability: u32,
    flags: u8,
}

#[derive(Table)]
#[table(name = "opinion", id = OpinionId, kind = Pair, key = (from, to))]
struct Opinion {
    #[relation]
    from: CountryId,
    #[relation]
    to: CountryId,
    value: Fx,
}

fn history_registry() -> TableRegistry {
    let mut registry = TableRegistry::new();
    registry
        .register::<CountryTable>()
        .unwrap()
        .register::<OpinionTable>()
        .unwrap();
    registry
}

/// Countries whose rings have wrapped (one more sample than they hold), a freed
/// slot, and opinions between them.
fn history_world() -> World {
    let mut countries = CountryTable::new();
    let ids: Vec<CountryId> = (0..6)
        .map(|n| {
            countries
                .insert(Country {
                    treasury: Fx::from_int(10 * i64::from(n)),
                    stability: n,
                    flags: n as u8,
                })
                .unwrap()
        })
        .collect();
    for round in 0..6 {
        for id in &ids {
            let treasury = countries.get_treasury(*id).unwrap();
            countries.set_treasury(*id, treasury + Fx::from_int(round));
            let stability = countries.get_stability(*id).unwrap();
            countries.set_stability(*id, stability + 1);
        }
        countries.sample_history(HistoryEvery::Monthly);
        if round % 2 == 0 {
            countries.sample_history(HistoryEvery::Daily);
        }
    }
    countries.remove(ids[2]).unwrap();

    let mut opinions = OpinionTable::new();
    for (a, b, value) in [(0, 1, 5), (1, 0, -3), (0, 3, 8), (4, 5, 1)] {
        opinions
            .upsert(Opinion {
                from: ids[a],
                to: ids[b],
                value: Fx::from_int(value),
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(countries).unwrap();
    world.insert(opinions).unwrap();
    world.set_tick(77);
    world
}

fn save_world(world: &World, registry: &TableRegistry, options: &SaveOptions) -> Vec<u8> {
    encode_snapshot(
        &world.snapshot(),
        &SimResume::default(),
        &identity(),
        registry,
        options,
    )
    .unwrap()
}

#[test]
fn rings_and_pair_tables_round_trip_with_every_codec() {
    let world = history_world();
    let registry = history_registry();
    assert_eq!(CountryTable::table_meta().histories.len(), 2);
    assert_eq!(OpinionTable::table_meta().kind, TableKind::Pair);
    // The first ring has wrapped, so its head is not at slot 0.
    let wrapped: Ring<Fx, 4> = world
        .table::<CountryTable>()
        .unwrap()
        .get_treasury_history(CountryId::new(0, 0))
        .unwrap();
    assert_ne!(wrapped.head(), 0);

    for codec in [Codec::Raw, Codec::Zstd, Codec::Lz4] {
        let options = SaveOptions {
            codec,
            ..SaveOptions::default()
        };
        let bytes = save_world(&world, &registry, &options);
        let loaded = load_save(bytes, &registry, &Expect::default(), &Limits::default()).unwrap();
        assert_eq!(loaded.world.hash(), world.hash(), "{codec:?}");
        assert_eq!(
            loaded.world.canonical_bytes(),
            world.canonical_bytes(),
            "{codec:?}"
        );
        assert!(loaded.migration.is_none());

        let (old, new) = (
            world.table::<CountryTable>().unwrap(),
            loaded.world.table::<CountryTable>().unwrap(),
        );
        for id in old.ids() {
            assert_eq!(new.get_treasury_history(id), old.get_treasury_history(id));
            assert_eq!(new.get_stability_history(id), old.get_stability_history(id));
        }
        // The pair index is derived data: rebuilt on load, it finds the same rows.
        let (old, new) = (
            world.table::<OpinionTable>().unwrap(),
            loaded.world.table::<OpinionTable>().unwrap(),
        );
        for (a, b) in [(0, 1), (1, 0), (0, 3), (4, 5), (3, 0)] {
            let (a, b) = (CountryId::new(a, 0), CountryId::new(b, 0));
            assert_eq!(new.find(a, b), old.find(a, b), "{a:?} -> {b:?}");
        }
        assert_eq!(new.iter_from(CountryId::new(0, 0)).count(), 2);
    }
}

#[test]
fn a_ring_with_a_bad_head_is_refused_not_guessed() {
    let world = history_world();
    let registry = history_registry();
    let bytes = save_world(&world, &registry, &SaveOptions::default());
    // Point the first ring's head past its four slots (4 * 8 bytes of slots, then the head).
    let broken = rewrite_save(&bytes, |sections, _| {
        let column = section_named(sections, "table/country/col/treasury_history");
        column.raw[32] = 9;
    });
    let error = load_save(broken, &registry, &Expect::default(), &Limits::default()).unwrap_err();
    // The restore refuses it; if it got past, the hash would not match either.
    assert!(
        matches!(
            error,
            SaveError::Restore { .. } | SaveError::WorldHashMismatch { .. }
        ),
        "{error}"
    );
}

#[test]
fn a_ring_with_another_length_is_a_column_mismatch() {
    let world = history_world();
    let bytes = save_world(&world, &history_registry(), &SaveOptions::default());

    // The same table with a longer ring on `treasury`.
    #[allow(dead_code)]
    mod longer {
        use parva_sim::{Fx, Table};
        #[derive(Table)]
        #[table(name = "country", id = CountryId, kind = Dynamic)]
        pub struct Country {
            #[history(len = 5, every = "monthly")]
            pub treasury: Fx,
            #[history(len = 3, every = "daily")]
            pub stability: u32,
            pub flags: u8,
        }
        #[derive(Table)]
        #[table(name = "opinion", id = OpinionId, kind = Pair, key = (from, to))]
        pub struct Opinion {
            #[relation]
            pub from: CountryId,
            #[relation]
            pub to: CountryId,
            pub value: Fx,
        }
    }
    let mut registry = TableRegistry::new();
    registry
        .register::<longer::CountryTable>()
        .unwrap()
        .register::<longer::OpinionTable>()
        .unwrap();
    let error = load_save(bytes, &registry, &Expect::default(), &Limits::default()).unwrap_err();
    assert!(
        matches!(&error, SaveError::ColumnMismatch { table, column, reason }
            if table == "country" && column == "treasury_history" && reason.contains("Ring<Fx,4>")),
        "{error}"
    );
}

#[test]
fn the_json_dump_shows_rings_and_the_save_schema() {
    let world = history_world();
    let bytes = save_world(&world, &history_registry(), &SaveOptions::default());
    let dump = dump_json(bytes, &Limits::default()).unwrap();
    assert_eq!(dump["header"]["format_version"], 2);
    assert_eq!(dump["header"]["save_schema"], 1);
    let ring = dump["tables"]["country"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "treasury_history")
        .unwrap();
    assert_eq!(ring["ty"], "Ring<Fx,4>");
    let first = &ring["values"][0];
    assert_eq!(first["slots"].as_array().unwrap().len(), 4);
    assert!(first["head"].as_u64().unwrap() < 4);
    assert!(first["slots"][0].is_i64());
}

#[test]
fn the_raw_document_hashes_exactly_like_the_world() {
    // Tables with freed slots, a queue and issuer marks; then rings and pairs.
    for bytes in [
        aged_save(),
        save_world(
            &history_world(),
            &history_registry(),
            &SaveOptions::default(),
        ),
    ] {
        let doc = read_doc(bytes.clone(), &Limits::default()).unwrap();
        let header = parva_save::Container::parse(
            bytes,
            parva_save::ContainerKind::Save,
            &Limits::default(),
        )
        .unwrap()
        .header()
        .clone();
        assert_eq!(doc.world_hash().unwrap(), header.world_hash);
        assert_eq!(doc.tick, header.tick);
    }
    // The document keeps the queue (the aged world has the next plague in it).
    let doc = read_doc(aged_save(), &Limits::default()).unwrap();
    assert!(!doc.events.is_empty());
}

#[test]
fn autosaves_use_lz4_and_load_like_any_other_save() {
    let sim = aged_sim();
    let autosave = encode_sim(&sim, &identity(), &registry(), &SaveOptions::autosave()).unwrap();
    let manual = encode_sim(&sim, &identity(), &registry(), &SaveOptions::default()).unwrap();

    let header = parva_save::Container::parse(
        autosave.clone(),
        parva_save::ContainerKind::Save,
        &Limits::default(),
    )
    .unwrap()
    .header()
    .clone();
    let codecs: std::collections::BTreeSet<String> = header
        .sections
        .iter()
        .map(|entry| format!("{:?}", entry.codec))
        .collect();
    assert!(codecs.contains("Lz4"), "{codecs:?}");
    assert!(!codecs.contains("Zstd"), "{codecs:?}");

    let (fast, slow) = (load(autosave), load(manual));
    assert_eq!(fast.world.hash(), slow.world.hash());
    assert_eq!(fast.world.canonical_bytes(), sim.world().canonical_bytes());
    assert_eq!(fast.resume, slow.resume);
}

/// A world with `count` queued events.
fn world_with_queue(count: u64) -> World {
    let mut world = test_world();
    for at in 0..count {
        world.schedule_event(PLAGUE_PERIOD + at % 7, at % 3, PLAGUE, Vec::new());
    }
    world
}

#[test]
fn the_event_queue_has_the_same_ceiling_written_and_read() {
    let ceiling = Limits::default().max_events;
    assert_eq!(ceiling, 1_048_576);
    let refused = |error: SaveError| {
        assert!(
            matches!(
                error,
                SaveError::LimitExceeded { limit, actual, .. }
                    if limit == ceiling && actual == ceiling + 1
            ),
            "{error}"
        );
        assert!(error.to_string().contains("queued events"), "{error}");
    };

    let most = sim_around(world_with_queue(ceiling), 1);
    let bytes = encode_sim(&most, &identity(), &registry(), &options()).unwrap();
    assert_eq!(load(bytes).world.hash(), most.world().hash());

    let over = sim_around(world_with_queue(ceiling + 1), 1);
    refused(encode_sim(&over, &identity(), &registry(), &options()).unwrap_err());

    // A file written under a higher ceiling, in each codec, is refused by every
    // reader of the default one.
    for codec in [Codec::Raw, Codec::Zstd, Codec::Lz4] {
        let higher = SaveOptions {
            codec,
            limits: Limits {
                max_events: ceiling + 1,
                ..Limits::default()
            },
        };
        let bytes = encode_sim(&over, &identity(), &registry(), &higher).unwrap();
        let limits = Limits::default();
        refused(load_save(bytes.clone(), &registry(), &Expect::default(), &limits).unwrap_err());
        refused(read_doc(bytes.clone(), &limits).unwrap_err());
        refused(dump_json(bytes, &limits).unwrap_err());
    }
}
