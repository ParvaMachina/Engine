//! A ceiling on an outer list says nothing about the lists inside its elements: a
//! section of a few bytes, inflated, can declare millions of names. They are held to
//! a ceiling together, before anything is allocated for them.
//!
//! The ceilings are lowered here, so a reader that does not apply them fails these
//! tests without allocating anything large.

mod common;

use parva_save::{
    Codec, Container, ContainerKind, Header, Limits, SaveDoc, SaveError, SaveOptions, Section,
    SimResume, decode_replay, dump_json, encode_container, encode_snapshot, names,
};
use parva_sim::Issuer;

fn container(sections: Vec<(String, Vec<u8>)>, limits: &Limits) -> Vec<u8> {
    let header = Header::new(ContainerKind::Save, "g", "1");
    let sections = sections
        .into_iter()
        .map(|(name, payload)| Section::new(name, Codec::Zstd, payload))
        .collect();
    encode_container(header, sections, limits).unwrap()
}

fn dump(name: String, payload: Vec<u8>, limits: &Limits) -> Result<serde_json::Value, SaveError> {
    dump_json(container(vec![(name, payload)], limits), limits)
}

/// A payload that declares `count` elements and holds none of them.
fn claim(count: u64) -> Vec<u8> {
    postcard::to_allocvec(&count).unwrap()
}

/// `kinds` id tables of two ids each.
fn id_sections(kinds: usize) -> Vec<(String, Vec<u8>)> {
    let ids = postcard::to_allocvec(&vec!["a", "b"]).unwrap();
    (0..kinds)
        .map(|at| (names::content_ids(&format!("k{at}")), ids.clone()))
        .collect()
}

/// A `scope_tables` payload: declarations of so many tables each.
fn scope_payload(sizes: &[usize]) -> Vec<u8> {
    let columns: Vec<(String, Vec<String>)> = sizes
        .iter()
        .enumerate()
        .map(|(at, size)| (at.to_string(), vec![String::new(); *size]))
        .collect();
    postcard::to_allocvec(&columns).unwrap()
}

#[test]
fn the_scope_tables_of_all_declarations_share_one_ceiling() {
    // The names counted together get eight times the ceiling of one list.
    let limits = Limits {
        max_list_names: 125,
        ..Limits::default()
    };
    let name = names::scope_tables("k");
    let dumped = dump(name.clone(), scope_payload(&[500, 500]), &limits).unwrap();
    assert_eq!(
        dumped["scope_tables"]["k"][1]["tables"]
            .as_array()
            .unwrap()
            .len(),
        500
    );

    for sizes in [&[1001][..], &[500, 501], &[600, 0, 600]] {
        let error = dump(name.clone(), scope_payload(sizes), &limits).unwrap_err();
        assert!(
            matches!(error, SaveError::LimitExceeded { limit: 1000, .. }),
            "{sizes:?}: {error}"
        );
        assert!(error.to_string().contains(&name), "{error}");
    }

    // The declared count is enough: the names need not be there.
    let mut huge = vec![1, 0];
    huge.extend_from_slice(&claim(1 << 40));
    let error = dump(name, huge, &limits).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");
}

/// A table has two scalars, and their section is small; a dump renders every table,
/// so the ones beyond two are charged to its budget.
#[test]
fn a_dump_pays_for_the_scalars_of_a_table() {
    let meta = |scalars: usize| {
        let columns: Vec<()> = Vec::new();
        let scalars: Vec<(String, u64)> = (0..scalars).map(|at| (at.to_string(), 0)).collect();
        postcard::to_allocvec(&(columns, scalars)).unwrap()
    };
    let limits = Limits {
        max_dump_cells: 100,
        ..Limits::default()
    };
    dump(names::table_meta("t"), meta(2), &limits).unwrap();
    let error = dump(names::table_meta("t"), meta(150), &limits).unwrap_err();
    assert!(error.to_string().contains("values in the dump"), "{error}");
}

/// By default too, and far below the row ceiling: a section of a few hundred bytes
/// could otherwise ask for more than a gigabyte. A declared count is enough to be
/// refused.
#[test]
fn the_default_ceilings_on_listed_names_are_low() {
    let limits = Limits::default();
    assert_eq!(limits.max_list_names, 262_144);

    let name = names::content_ids("k");
    let error = dump(name.clone(), claim(262_145), &limits).unwrap_err();
    assert!(
        matches!(error, SaveError::LimitExceeded { limit: 262_144, .. }),
        "{error}"
    );
    // At the ceiling the count passes, and the missing ids are what is wrong.
    let error = dump(name, claim(262_144), &limits).unwrap_err();
    assert!(!matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    // One declaration of one label, then the count of its tables.
    let tables = |count| {
        let mut payload = vec![1, 0];
        payload.extend_from_slice(&claim(count));
        payload
    };
    let name = names::scope_tables("k");
    let error = dump(name.clone(), tables(2_097_153), &limits).unwrap_err();
    assert!(
        matches!(
            error,
            SaveError::LimitExceeded {
                limit: 2_097_152,
                ..
            }
        ),
        "{error}"
    );
    let error = dump(name, tables(2_097_152), &limits).unwrap_err();
    assert!(!matches!(error, SaveError::LimitExceeded { .. }), "{error}");
}

/// Each `content_ids` section being short does not bound a file that carries any
/// number of them, and a document and a dump keep them all.
#[test]
fn the_ids_of_all_content_kinds_share_one_ceiling() {
    let limits = Limits {
        max_list_names: 2,
        ..Limits::default()
    };
    let read = |kinds| {
        let bytes = container(id_sections(kinds), &limits);
        let dumped = dump_json(bytes.clone(), &limits).map(|_| ());
        let parsed = Container::parse(bytes, ContainerKind::Save, &limits).unwrap();
        (dumped, SaveDoc::read(&parsed).map(|_| ()))
    };
    // Sixteen ids pass both readers (the document then misses its other sections).
    let (dumped, doc) = read(8);
    dumped.unwrap();
    assert!(
        !matches!(doc, Err(SaveError::LimitExceeded { .. })),
        "{doc:?}"
    );

    let (dumped, doc) = read(9);
    for error in [dumped.unwrap_err(), doc.unwrap_err()] {
        assert!(
            matches!(error, SaveError::LimitExceeded { limit: 16, .. }),
            "{error}"
        );
    }
}

/// The two lanes of a replay share the record ceiling, so the second is refused on
/// its count before it is read when the first has used it up.
#[test]
fn the_second_command_lane_gets_what_the_first_left() {
    let limits = Limits {
        max_records: 4,
        ..Limits::default()
    };
    // Three commands of six zero bytes each, and a second lane that declares two.
    let mut commands = claim(3);
    commands.resize(commands.len() + 3 * 6, 0);
    let meta = postcard::to_allocvec(&(Some("s"), 0u64, 1u64)).unwrap();
    let sections = [
        (names::REPLAY_META, meta),
        (names::REPLAY_COMMANDS, commands),
        ("replay/derived", claim(2)),
        (names::REPLAY_HASHES, 0u64.to_le_bytes().to_vec()),
    ]
    .map(|(name, payload)| Section::new(name, Codec::Zstd, payload));
    let header = Header::new(ContainerKind::Replay, "g", "1");
    let bytes = encode_container(header, sections.into(), &limits).unwrap();
    let error = decode_replay(bytes, &limits).unwrap_err();
    assert!(
        matches!(error, SaveError::LimitExceeded { limit: 1, .. }),
        "{error}"
    );
    assert!(error.to_string().contains("replay/derived"), "{error}");
}

/// Nor does a ceiling on each `scope_tables` section bound a file that carries many,
/// all of which a dump keeps.
#[test]
fn the_scope_tables_of_all_content_kinds_share_one_ceiling() {
    let limits = Limits {
        max_list_names: 125,
        ..Limits::default()
    };
    let read = |sizes: &[usize]| {
        let sections = sizes
            .iter()
            .enumerate()
            .map(|(at, size)| {
                (
                    names::scope_tables(&format!("k{at}")),
                    scope_payload(&[*size]),
                )
            })
            .collect();
        dump_json(container(sections, &limits), &limits)
    };
    read(&[500, 500]).unwrap();
    let error = read(&[500, 500, 1]).unwrap_err();
    assert!(
        matches!(error, SaveError::LimitExceeded { limit: 1000, .. }),
        "{error}"
    );
    assert!(error.to_string().contains("all content kinds"), "{error}");
}

/// A replay holding `sections` beside a meta section and no tick hash.
fn replay_container(sections: Vec<(&str, Vec<u8>)>) -> Vec<u8> {
    let meta = postcard::to_allocvec(&(Some("s"), 0u64, 1u64)).unwrap();
    let sections = [(names::REPLAY_META, meta)]
        .into_iter()
        .chain(sections)
        .chain([(names::REPLAY_HASHES, 0u64.to_le_bytes().to_vec())])
        .map(|(name, payload)| Section::new(name, Codec::Zstd, payload))
        .collect();
    let header = Header::new(ContainerKind::Replay, "g", "1");
    encode_container(header, sections, &Limits::default()).unwrap()
}

#[test]
fn content_swaps_have_a_low_ceiling_of_their_own() {
    let limits = Limits::default();
    assert_eq!(limits.max_swaps, 65_536);
    let no_commands = || (names::REPLAY_COMMANDS, claim(0));

    // The declared count is enough.
    let bytes = replay_container(vec![no_commands(), ("replay/swaps", claim(65_537))]);
    let error = decode_replay(bytes, &limits).unwrap_err();
    assert!(
        matches!(error, SaveError::LimitExceeded { limit: 65_536, .. }),
        "{error}"
    );

    // Contents belong to swaps, one each, and share the ceiling.
    let bytes = replay_container(vec![no_commands(), ("replay/content", claim(65_537))]);
    let error = decode_replay(bytes, &limits).unwrap_err();
    assert!(
        matches!(error, SaveError::LimitExceeded { limit: 65_536, .. }),
        "{error}"
    );

    // A section longer than the most swaps can take is refused on its declared
    // length, before it is inflated.
    let mut long = claim(16_777_216);
    long.resize(long.len() + 65_536 * 43, 0);
    let bytes = replay_container(vec![no_commands(), ("replay/swaps", long)]);
    let error = decode_replay(bytes, &limits).unwrap_err();
    assert!(error.to_string().contains("inflated section"), "{error}");
}

#[test]
fn a_command_lane_is_checked_record_by_record() {
    let limits = Limits::default();
    let decode = |commands: Vec<u8>| {
        decode_replay(
            replay_container(vec![(names::REPLAY_COMMANDS, commands)]),
            &limits,
        )
    };
    // Three commands of six zero bytes each.
    let mut commands = claim(3);
    commands.resize(commands.len() + 3 * 6, 0);
    let replay = decode(commands.clone()).unwrap();
    assert_eq!(replay.commands.len(), 3);

    let mut short = commands.clone();
    short.pop();
    let mut trailing = commands.clone();
    trailing.push(0);
    // The kind of the first command is not text.
    let mut not_text = claim(1);
    not_text.extend_from_slice(&[0, 0, 0, 1, 0xFF, 0, 0]);
    // A count the bytes cannot hold ends early instead of being believed.
    for bad in [short, trailing, not_text, claim(16_000_000)] {
        let error = decode(bad).unwrap_err();
        assert!(
            matches!(error, SaveError::MalformedSection { .. }),
            "{error}"
        );
    }
}

/// What refuses `bytes` when its dump may build no more than 64 values: a
/// section that is inflated pays for its length, so a refusal that names
/// something else came before the inflation.
fn refusal_before_inflation(bytes: Vec<u8>) -> String {
    let limits = Limits {
        max_dump_cells: 64,
        ..Limits::default()
    };
    dump_json(bytes, &limits).unwrap_err().to_string()
}

/// `payload`, followed by enough bytes to be worth not inflating.
fn padded(mut payload: Vec<u8>) -> Vec<u8> {
    payload.resize(payload.len() + 4096, 0);
    payload
}

#[test]
fn a_count_above_its_ceiling_is_refused_before_the_section_is_inflated() {
    let marks = container(
        vec![(names::SIM_STATE.to_owned(), padded(claim(65_537)))],
        &Limits::default(),
    );
    assert_eq!(
        refusal_before_inflation(marks),
        "elements in section `sim/state` is 65537, above the limit of 65536"
    );

    let no_commands = || (names::REPLAY_COMMANDS, claim(0));
    for name in ["replay/swaps", "replay/content"] {
        let replay = replay_container(vec![no_commands(), (name, padded(claim(65_537)))]);
        assert_eq!(
            refusal_before_inflation(replay),
            format!("elements in section `{name}` is 65537, above the limit of 65536")
        );
    }

    let replay = replay_container(vec![(names::REPLAY_COMMANDS, padded(claim(1 << 40)))]);
    assert!(refusal_before_inflation(replay).starts_with("elements in section `replay/commands`"),);
}

/// A run has at most one hash a tick.
#[test]
fn more_tick_hashes_than_the_run_has_ticks_are_refused_before_inflation() {
    let replay = |count: u64| {
        let meta = postcard::to_allocvec(&(Some("s"), 2u64, 6u64)).unwrap();
        let mut hashes = count.to_le_bytes().to_vec();
        hashes.resize(8 + 16 * usize::try_from(count).unwrap(), 0);
        let sections = [
            (names::REPLAY_META, meta),
            (names::REPLAY_COMMANDS, claim(0)),
            (names::REPLAY_HASHES, hashes),
        ]
        .map(|(name, payload)| Section::new(name, Codec::Zstd, payload));
        let mut header = Header::new(ContainerKind::Replay, "g", "1");
        header.tick = 2;
        encode_container(header, sections.into(), &Limits::default()).unwrap()
    };
    let refused = "tick hashes is 1000, above the limit of 4";
    assert_eq!(refusal_before_inflation(replay(1000)), refused);
    assert_eq!(
        decode_replay(replay(1000), &Limits::default())
            .unwrap_err()
            .to_string(),
        refused
    );

    // Four hashes fit the four ticks; that their ticks are not is another error.
    let error = decode_replay(replay(4), &Limits::default()).unwrap_err();
    assert!(matches!(error, SaveError::Replay(_)), "{error}");
}

#[test]
fn issuer_marks_have_a_ceiling_of_their_own() {
    let limits = Limits::default();
    assert_eq!(limits.max_issuer_marks, 65_536);

    let sim = common::aged_sim();
    let resume = SimResume {
        seed: common::SEED,
        applied_seqs: (0..3).map(|issuer| (Issuer(issuer), 1)).collect(),
    };
    let write = |max_issuer_marks| {
        let options = SaveOptions {
            codec: Codec::Zstd,
            limits: Limits {
                max_issuer_marks,
                ..Limits::default()
            },
        };
        encode_snapshot(
            &sim.snapshot(),
            &resume,
            &common::identity(),
            &common::registry(),
            &options,
        )
    };
    let error = write(2).unwrap_err();
    assert_eq!(error.to_string(), "issuer marks is 3, above the limit of 2");

    // What the writer allows, a reader with the same ceiling takes; a lower one
    // does not.
    let bytes = write(3).unwrap();
    let read = |max_issuer_marks| {
        let limits = Limits {
            max_issuer_marks,
            ..Limits::default()
        };
        parva_save::load_save(
            bytes.clone(),
            &common::registry(),
            &parva_save::Expect::default(),
            &limits,
        )
    };
    assert_eq!(read(3).unwrap().resume.applied_seqs.len(), 3);
    let error = read(2).unwrap_err();
    assert_eq!(
        error.to_string(),
        "elements in section `sim/state` is 3, above the limit of 2"
    );
}

/// An event of a dump is an object, which takes many times the memory of a
/// value in a list, and is charged for it.
#[test]
fn a_queued_event_costs_a_dump_more_than_its_values() {
    let queue = |count: u64| {
        let mut payload = count.to_le_bytes().to_vec();
        payload.extend_from_slice(&count.to_le_bytes());
        container(
            vec![(names::EVENTS.to_owned(), payload)],
            &Limits::default(),
        )
    };
    // As many events as a save may queue are more than a dump builds by default,
    // and the count alone says so.
    let error = dump_json(queue(1 << 20), &Limits::default()).unwrap_err();
    assert!(
        matches!(
            error,
            SaveError::LimitExceeded {
                limit: 33_554_432,
                ..
            }
        ),
        "{error}"
    );
    // A few pass the budget, and the events missing from the section are what is
    // wrong.
    let error = dump_json(queue(1000), &Limits::default()).unwrap_err();
    assert!(
        matches!(error, SaveError::MalformedSection { .. }),
        "{error}"
    );
}

/// A replay of the ticks `0..end` with these commands and hash records, in
/// `codec`.
fn run_of(end: u64, commands: Vec<u8>, ticks: &[u64], codec: Codec) -> Vec<u8> {
    let meta = postcard::to_allocvec(&(Some("s"), 0u64, end)).unwrap();
    let mut hashes = (ticks.len() as u64).to_le_bytes().to_vec();
    for tick in ticks {
        hashes.extend_from_slice(&tick.to_le_bytes());
        hashes.extend_from_slice(&0u64.to_le_bytes());
    }
    let sections = [
        (names::REPLAY_META, meta),
        (names::REPLAY_COMMANDS, commands),
        (names::REPLAY_HASHES, hashes),
    ]
    .map(|(name, payload)| Section::new(name, codec, payload));
    let header = Header::new(ContainerKind::Replay, "g", "1");
    encode_container(header, sections.into(), &Limits::default()).unwrap()
}

/// The length of the run is the file's own claim, so it bounds nothing by
/// itself: the records are checked as they stream by.
#[test]
fn hashes_out_of_order_are_refused_without_being_held() {
    // Enough records that several pieces of the stream split some of them.
    let good: Vec<u64> = (0..20_000).collect();
    let mut repeated = good.clone();
    repeated[19_999] = 19_998;
    let zeros = vec![0; 20_000];
    for codec in [Codec::Raw, Codec::Zstd, Codec::Lz4] {
        for (ticks, wrong) in [(&zeros, 0), (&repeated, 19_998)] {
            let bytes = run_of(1 << 40, claim(0), ticks, codec);
            let refused = format!("replay: tick hash for tick {wrong} is out of order or range");
            // The dump pays 1 000 000 for the records and 20 000 more once the
            // section is inflated: refused for the ticks, it never was.
            let limits = Limits {
                max_dump_cells: 1_010_000,
                ..Limits::default()
            };
            let error = dump_json(bytes.clone(), &limits).unwrap_err();
            assert_eq!(error.to_string(), refused, "{codec:?}");
            let error = decode_replay(bytes, &Limits::default()).unwrap_err();
            assert_eq!(error.to_string(), refused, "{codec:?}");
        }
        let replay =
            decode_replay(run_of(1 << 40, claim(0), &good, codec), &Limits::default()).unwrap();
        assert_eq!(replay.tick_hashes.len(), good.len());
        assert_eq!(replay.tick_hashes.last(), Some((19_999, 0)));
    }
}

#[test]
fn a_replay_refused_for_its_commands_never_reads_its_hashes() {
    // One command at tick 9 of a run of four; the hashes are wrong too.
    let commands = vec![1, 9, 0, 0, 0, 0, 0];
    let error = decode_replay(
        run_of(4, commands, &[0, 0], Codec::Zstd),
        &Limits::default(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("command 0 is at tick 9"),
        "{error}"
    );
}

/// `count` commands of no bytes, applied or refused.
fn commands(count: u64, refused: bool) -> Vec<u8> {
    let record: &[u8] = if refused {
        &[0, 0, 0, 0, 0, 1, 0]
    } else {
        &[0, 0, 0, 0, 0, 0]
    };
    let mut payload = claim(count);
    for _ in 0..count {
        payload.extend_from_slice(record);
    }
    payload
}

/// A command of a dump is an object, as an event is, and a refused one holds a
/// second: each is charged for what it takes. Loading the replay costs nothing.
#[test]
fn a_dump_pays_for_every_command_it_prints() {
    let replay = |count, refused| run_of(1, commands(count, refused), &[], Codec::Zstd);
    let dumps = |count, refused, max_dump_cells| {
        let limits = Limits {
            max_dump_cells,
            ..Limits::default()
        };
        dump_json(replay(count, refused), &limits)
    };
    dumps(1000, false, 66_000).unwrap();
    dumps(1000, false, 63_000).unwrap_err();
    dumps(1000, true, 114_000).unwrap();
    dumps(1000, true, 111_000).unwrap_err();

    // By default a dump takes about half a million commands.
    let many = replay(600_000, false);
    let error = dump_json(many.clone(), &Limits::default()).unwrap_err();
    assert!(
        matches!(
            error,
            SaveError::LimitExceeded {
                limit: 33_554_432,
                ..
            }
        ),
        "{error}"
    );
    let loaded = decode_replay(many, &Limits::default()).unwrap();
    assert_eq!(loaded.commands.len(), 600_000);
}

/// The derived commands are read and not printed.
#[test]
fn a_dump_does_not_charge_derived_commands_as_printed_ones() {
    let meta = postcard::to_allocvec(&(Some("s"), 0u64, 1u64)).unwrap();
    // System, tick, issuer, seq, kind, payload, outcome.
    let mut derived = claim(1000);
    derived.resize(derived.len() + 1000 * 7, 0);
    let sections = [
        (names::REPLAY_META, meta),
        (names::REPLAY_COMMANDS, claim(0)),
        ("replay/derived", derived),
        (names::REPLAY_HASHES, 0u64.to_le_bytes().to_vec()),
    ]
    .map(|(name, payload)| Section::new(name, Codec::Zstd, payload));
    let header = Header::new(ContainerKind::Replay, "g", "1");
    let bytes = encode_container(header, sections.into(), &Limits::default()).unwrap();
    let limits = Limits {
        max_dump_cells: 20_000,
        ..Limits::default()
    };
    dump_json(bytes, &limits).unwrap();
}

/// A tick hash of a dump is an object, and is charged as one. Loading the
/// replay costs nothing.
#[test]
fn a_dump_pays_for_every_tick_hash_it_prints() {
    let replay = |count: u64| {
        let ticks: Vec<u64> = (0..count).collect();
        run_of(count, claim(0), &ticks, Codec::Zstd)
    };
    let dumps = |max_dump_cells| {
        let limits = Limits {
            max_dump_cells,
            ..Limits::default()
        };
        dump_json(replay(1000), &limits)
    };
    dumps(52_000).unwrap();
    dumps(50_000).unwrap_err();

    // By default a dump takes a run of about 650 000 ticks.
    let long = replay(660_000);
    let error = dump_json(long.clone(), &Limits::default()).unwrap_err();
    assert!(
        matches!(
            error,
            SaveError::LimitExceeded {
                limit: 33_554_432,
                ..
            }
        ),
        "{error}"
    );
    let loaded = decode_replay(long, &Limits::default()).unwrap();
    assert_eq!(loaded.tick_hashes.len(), 660_000);
}
