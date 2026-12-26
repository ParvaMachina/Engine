//! A ceiling on an outer list says nothing about the lists inside its elements: a
//! section of a few bytes, inflated, can declare millions of names. They are held to
//! a ceiling together, before anything is allocated for them.
//!
//! The ceilings are lowered here, so a reader that does not apply them fails these
//! tests without allocating anything large.

use parva_save::{
    Codec, Container, ContainerKind, Header, Limits, SaveDoc, SaveError, Section, decode_replay,
    dump_json, encode_container, names,
};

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
