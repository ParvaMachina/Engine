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
