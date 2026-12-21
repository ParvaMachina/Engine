//! Hostile and damaged input: every failure is a distinct error, none panics,
//! and a failed write leaves the previous file alone.

mod common;

use std::io::Write;

use parva_save::{
    Codec, Container, ContainerKind, Expect, Header, Limits, SaveError, Section, SectionEntry,
    encode_container, load_save, write_atomic_with, write_save_file,
};

use common::*;

// The allocator's link encoding, as `parva_sim` defines it (the saves under test pin it).
const LINK_ALIVE: u32 = u32::MAX - 1;
const LINK_NIL: u32 = u32::MAX;

fn load(bytes: Vec<u8>) -> Result<parva_save::LoadedSave, SaveError> {
    load_save(bytes, &registry(), &Expect::default(), &Limits::default())
}

/// Reads every section of `bytes`, lets `edit` change them, and writes a new
/// container whose checksums are valid again: input that is well-formed on the
/// outside and wrong on the inside.
fn rewrite(bytes: &[u8], edit: impl FnOnce(&mut Vec<Section>, &mut Header)) -> Vec<u8> {
    let limits = Limits::default();
    let container = Container::parse(bytes.to_vec(), ContainerKind::Save, &limits).unwrap();
    let mut header = container.header().clone();
    let mut sections: Vec<Section> = header
        .sections
        .iter()
        .map(|entry| {
            Section::new(
                entry.name.clone(),
                Codec::Zstd,
                container.reader().bytes(&entry.name, u64::MAX).unwrap(),
            )
        })
        .collect();
    edit(&mut sections, &mut header);
    encode_container(header, sections, &limits).unwrap()
}

fn section_mut<'a>(sections: &'a mut [Section], name: &str) -> &'a mut Section {
    sections
        .iter_mut()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no section {name}"))
}

#[test]
fn truncated_files_are_truncation_errors_at_every_cut() {
    let bytes = aged_save();
    let mut cuts: Vec<usize> = (0..200).collect();
    cuts.extend((200..bytes.len()).step_by(97));
    cuts.extend([bytes.len() - 2, bytes.len() - 1]);
    for cut in cuts {
        let error = load(bytes[..cut].to_vec()).unwrap_err();
        assert!(
            matches!(error, SaveError::Truncated { .. }),
            "cut {cut}: {error}"
        );
    }
}

#[test]
fn trailing_bytes_are_refused() {
    let mut bytes = aged_save();
    bytes.extend_from_slice(b"junk");
    let error = load(bytes).unwrap_err();
    assert!(
        matches!(error, SaveError::TrailingBytes { extra: 4 }),
        "{error}"
    );
}

#[test]
fn a_corrupted_section_fails_its_checksum_and_names_the_section() {
    let bytes = aged_save();
    let container =
        Container::parse(bytes.clone(), ContainerKind::Save, &Limits::default()).unwrap();
    let entry = container
        .header()
        .section("table/agent/col/gold")
        .unwrap()
        .clone();
    let mut copy = bytes;
    copy[(entry.offset + entry.stored_len / 2) as usize] ^= 0x40;
    let error = load(copy).unwrap_err();
    assert!(
        matches!(error, SaveError::SectionCrcMismatch { ref name } if name == "table/agent/col/gold"),
        "{error}"
    );
}

#[test]
fn no_single_byte_flip_goes_unnoticed_and_none_panics() {
    let bytes = aged_save();
    let mut checked = 0;
    for position in (0..bytes.len()).step_by(5) {
        let mut copy = bytes.clone();
        copy[position] ^= 0x10;
        assert!(load(copy).is_err(), "flip at {position} loaded");
        checked += 1;
    }
    assert!(checked > 100);
}

#[test]
fn garbage_never_panics() {
    // A small deterministic generator: no dependency, reproducible failures.
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let valid = aged_save();
    for round in 0..300 {
        let len = (next() % 2000) as usize;
        let mut junk: Vec<u8> = (0..len).map(|_| next() as u8).collect();
        // Half the rounds start like a real file, so parsing goes deeper.
        if round % 2 == 0 {
            let keep = junk.len().min(valid.len()).min(64);
            junk[..keep].copy_from_slice(&valid[..keep]);
        }
        assert!(load(junk).is_err());
    }
}

#[test]
fn a_relation_id_past_its_target_table_is_refused() {
    let bytes = rewrite(&aged_save(), |sections, _| {
        let column = section_mut(sections, "table/agent/col/home");
        // Row 3 now points at region slot 9999; the region table has 8 slots.
        let bogus = u64::from(9999u32);
        column.raw[3 * 8..4 * 8].copy_from_slice(&bogus.to_le_bytes());
    });
    let error = load(bytes).unwrap_err();
    assert!(
        matches!(
            error,
            SaveError::IdOutOfRange { ref table, ref column, row: 3, index: 9999, ref target, slots: 8 }
                if table == "agent" && column == "home" && target == "region"
        ),
        "{error}"
    );
}

#[test]
fn inconsistent_allocator_state_is_refused() {
    let word = |bytes: &[u8], slot: usize| {
        u32::from_le_bytes(bytes[slot * 4..slot * 4 + 4].try_into().unwrap())
    };

    // A live slot that claims to be the end of the free list: the live count no longer adds up.
    let bytes = rewrite(&aged_save(), |sections, _| {
        let links = section_mut(sections, "table/agent/col/$links");
        let alive = (0..links.raw.len() / 4)
            .find(|slot| word(&links.raw, *slot) == LINK_ALIVE)
            .unwrap();
        links.raw[alive * 4..alive * 4 + 4].copy_from_slice(&LINK_NIL.to_le_bytes());
    });
    assert!(matches!(
        load(bytes).unwrap_err(),
        SaveError::InvalidArena { .. }
    ));

    // A free slot that links past the table.
    let bytes = rewrite(&aged_save(), |sections, _| {
        let links = section_mut(sections, "table/agent/col/$links");
        let free = (0..links.raw.len() / 4)
            .find(|slot| word(&links.raw, *slot) != LINK_ALIVE)
            .unwrap();
        links.raw[free * 4..free * 4 + 4].copy_from_slice(&1_000_000u32.to_le_bytes());
    });
    let error = load(bytes).unwrap_err();
    assert!(
        matches!(error, SaveError::InvalidArena { ref table, .. } if table == "agent"),
        "{error}"
    );

    // A free list that loops back on itself.
    let bytes = rewrite(&aged_save(), |sections, _| {
        let links = section_mut(sections, "table/agent/col/$links");
        let free: Vec<usize> = (0..links.raw.len() / 4)
            .filter(|slot| word(&links.raw, *slot) != LINK_ALIVE)
            .collect();
        assert!(free.len() >= 2, "the script frees several agents");
        // Every free slot points at the first one.
        for slot in &free {
            links.raw[slot * 4..slot * 4 + 4].copy_from_slice(&(free[0] as u32).to_le_bytes());
        }
    });
    assert!(matches!(
        load(bytes).unwrap_err(),
        SaveError::InvalidArena { .. }
    ));

    // A free slot that never had a generation bump.
    let bytes = rewrite(&aged_save(), |sections, _| {
        let links = section_mut(sections, "table/agent/col/$links").raw.clone();
        let free = (0..links.len() / 4)
            .find(|slot| word(&links, *slot) != LINK_ALIVE)
            .unwrap();
        let generations = section_mut(sections, "table/agent/col/$generations");
        generations.raw[free * 4..free * 4 + 4].copy_from_slice(&0u32.to_le_bytes());
    });
    assert!(matches!(
        load(bytes).unwrap_err(),
        SaveError::InvalidArena { .. }
    ));
}

#[test]
fn column_shape_errors_are_refused() {
    // One cell short.
    let bytes = rewrite(&aged_save(), |sections, _| {
        let column = section_mut(sections, "table/agent/col/gold");
        column.raw.truncate(column.raw.len() - 8);
    });
    let error = load(bytes).unwrap_err();
    assert!(
        matches!(error, SaveError::ColumnMismatch { ref table, ref column, .. } if table == "agent" && column == "gold"),
        "{error}"
    );

    // A column section is missing.
    let bytes = rewrite(&aged_save(), |sections, _| {
        sections.retain(|section| section.name != "table/agent/col/age");
    });
    assert!(
        matches!(load(bytes).unwrap_err(), SaveError::MissingSection(ref name) if name == "table/agent/col/age")
    );

    // A whole table is missing.
    let bytes = rewrite(&aged_save(), |sections, _| {
        sections.retain(|section| !section.name.starts_with("table/ledger/"));
    });
    assert!(
        matches!(load(bytes).unwrap_err(), SaveError::TableMismatch(ref name) if name == "ledger")
    );

    // A section nobody asked for.
    let bytes = rewrite(&aged_save(), |sections, _| {
        sections.push(Section::new("bogus/extra", Codec::Raw, vec![1, 2, 3]));
    });
    assert!(
        matches!(load(bytes).unwrap_err(), SaveError::UnknownSection(ref name) if name == "bogus/extra")
    );

    // A duplicate section name cannot even be written.
    let limits = Limits::default();
    let container = Container::parse(aged_save(), ContainerKind::Save, &limits).unwrap();
    let error = encode_container(
        container.header().clone(),
        vec![
            Section::new("a", Codec::Raw, vec![]),
            Section::new("a", Codec::Raw, vec![]),
        ],
        &limits,
    )
    .unwrap_err();
    assert!(matches!(error, SaveError::DuplicateSection(_)));
}

#[test]
fn damaged_event_queues_are_refused() {
    // The sequence counter is the first eight bytes; an event's seq must stay below it.
    let bytes = rewrite(&aged_save(), |sections, _| {
        let events = section_mut(sections, "sim/events");
        events.raw[..8].copy_from_slice(&0u64.to_le_bytes());
    });
    assert!(
        matches!(load(bytes).unwrap_err(), SaveError::MalformedSection { ref section, .. } if section == "sim/events")
    );

    // An absurd event count does not allocate: it is measured against the section.
    let bytes = rewrite(&aged_save(), |sections, _| {
        let events = section_mut(sections, "sim/events");
        events.raw[8..16].copy_from_slice(&(u64::MAX / 2).to_le_bytes());
    });
    assert!(matches!(
        load(bytes).unwrap_err(),
        SaveError::LimitExceeded { .. }
    ));

    // Bytes after the queue.
    let bytes = rewrite(&aged_save(), |sections, _| {
        section_mut(sections, "sim/events").raw.push(0);
    });
    assert!(matches!(
        load(bytes).unwrap_err(),
        SaveError::MalformedSection { .. }
    ));
}

#[test]
fn a_header_hash_that_the_world_does_not_reach_is_refused() {
    let bytes = rewrite(&aged_save(), |_, header| header.world_hash ^= 1);
    let error = load(bytes).unwrap_err();
    assert!(
        matches!(error, SaveError::WorldHashMismatch { .. }),
        "{error}"
    );
}

#[test]
fn cell_data_that_changes_the_state_is_caught_by_the_world_hash() {
    // Valid in every structural way, but the numbers are not the saved ones.
    let bytes = rewrite(&aged_save(), |sections, _| {
        let gold = section_mut(sections, "table/agent/col/gold");
        gold.raw[0] ^= 0x01;
    });
    assert!(matches!(
        load(bytes).unwrap_err(),
        SaveError::WorldHashMismatch { .. }
    ));
}

#[test]
fn sections_above_the_ceilings_are_refused_before_inflating() {
    let bytes = aged_save();
    let registry = registry();
    let expect = Expect::default();

    let small_sections = Limits {
        max_section_len: 100,
        ..Limits::default()
    };
    let error = load_save(bytes.clone(), &registry, &expect, &small_sections).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    let small_total = Limits {
        max_total_len: 1000,
        ..Limits::default()
    };
    let error = load_save(bytes.clone(), &registry, &expect, &small_total).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    let small_stored = Limits {
        max_stored_section_len: 50,
        ..Limits::default()
    };
    let error = load_save(bytes.clone(), &registry, &expect, &small_stored).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    let small_file = Limits {
        max_file_len: 1000,
        ..Limits::default()
    };
    let error = load_save(bytes.clone(), &registry, &expect, &small_file).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    let few_rows = Limits {
        max_rows: 4,
        ..Limits::default()
    };
    let error = load_save(bytes.clone(), &registry, &expect, &few_rows).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    let low_sequence = Limits {
        max_event_seq: 0,
        ..Limits::default()
    };
    let error = load_save(bytes, &registry, &expect, &low_sequence).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    // The writer holds itself to the same ceilings.
    let error = parva_save::encode_sim(
        &aged_sim(),
        &identity(),
        &registry,
        &parva_save::SaveOptions {
            codec: Codec::Zstd,
            limits: small_sections,
        },
    )
    .unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");
}

/// A container with one hand-made section, for input the writer would never produce.
fn forged(name: &str, codec: Codec, stored: &[u8], raw_len: u64) -> Vec<u8> {
    let limits = Limits::default();
    let mut header = Header::new(ContainerKind::Save, "g", "1");
    let entry = |offset| SectionEntry {
        name: name.to_owned(),
        schema_version: 1,
        codec,
        offset,
        stored_len: stored.len() as u64,
        raw_len,
        crc32: crc32fast::hash(stored),
    };
    header.sections = vec![entry(0)];
    let start = header.encode(&limits).unwrap().len() as u64;
    header.sections = vec![entry(start)];
    let mut out = header.encode(&limits).unwrap();
    out.extend_from_slice(stored);
    out
}

#[test]
fn a_compressed_bomb_cannot_inflate_past_its_declared_length() {
    let limits = Limits::default();
    let zeros = vec![0u8; 8 << 20];

    // Declares 64 bytes, would inflate to 8 MiB: refused, not inflated.
    for (codec, stored) in [
        (Codec::Zstd, zstd::bulk::compress(&zeros, 3).unwrap()),
        (Codec::Lz4, lz4_flex::block::compress(&zeros)),
    ] {
        let bytes = forged("sim/state", codec, &stored, 64);
        let container = Container::parse(bytes, ContainerKind::Save, &limits).unwrap();
        let error = container.reader().bytes("sim/state", u64::MAX).unwrap_err();
        assert!(
            matches!(
                error,
                SaveError::Decompress { .. } | SaveError::InflatedSizeMismatch { .. }
            ),
            "{codec:?}: {error}"
        );
    }

    // Declares more than it holds.
    let stored = zstd::bulk::compress(&[1u8; 100], 3).unwrap();
    let bytes = forged("sim/state", Codec::Zstd, &stored, 5000);
    let container = Container::parse(bytes, ContainerKind::Save, &limits).unwrap();
    assert!(matches!(
        container.reader().bytes("sim/state", u64::MAX).unwrap_err(),
        SaveError::Decompress { .. } | SaveError::InflatedSizeMismatch { .. }
    ));

    // Declares more than the ceiling allows: refused when the file is opened.
    let bytes = forged(
        "sim/state",
        Codec::Zstd,
        &stored,
        limits.max_section_len + 1,
    );
    let error = Container::parse(bytes, ContainerKind::Save, &limits).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    // A raw section whose lengths disagree.
    let bytes = forged("sim/state", Codec::Raw, &[1, 2, 3], 10);
    let error = Container::parse(bytes, ContainerKind::Save, &limits).unwrap_err();
    assert!(
        matches!(error, SaveError::InvalidSectionTable(_)),
        "{error}"
    );

    // An unknown codec byte.
    let mut bytes = forged("sim/state", Codec::Raw, &[1], 1);
    // Magic, version, length, two strings, fingerprints, tick, seed, hash, save schema,
    // section count, the name (length and bytes) and the schema version: the codec byte follows.
    let position = 4 + 2 + 4 + 2 + 1 + 2 + 1 + 32 + 32 + 8 + 8 + 8 + 4 + 4 + 2 + 9 + 2;
    bytes[position] = 77;
    // The header checksum now fails first; recompute it to reach the codec check.
    let body_len = u32::from_le_bytes(bytes[6..10].try_into().unwrap()) as usize;
    let crc = crc32fast::hash(&bytes[..10 + body_len]);
    bytes[10 + body_len..14 + body_len].copy_from_slice(&crc.to_le_bytes());
    let error = Container::parse(bytes, ContainerKind::Save, &limits).unwrap_err();
    assert!(
        matches!(error, SaveError::UnknownCodec { codec: 77, .. }),
        "{error}"
    );
}

#[test]
fn section_layout_must_be_contiguous() {
    let limits = Limits::default();
    let mut header = Header::new(ContainerKind::Save, "g", "1");
    header.sections = vec![SectionEntry {
        name: "a".into(),
        schema_version: 1,
        codec: Codec::Raw,
        offset: 5, // inside the header
        stored_len: 1,
        raw_len: 1,
        crc32: crc32fast::hash(&[0]),
    }];
    let mut bytes = header.encode(&limits).unwrap();
    bytes.push(0);
    let error = Container::parse(bytes, ContainerKind::Save, &limits).unwrap_err();
    assert!(
        matches!(error, SaveError::InvalidSectionTable(_)),
        "{error}"
    );
}

#[test]
fn a_failed_write_leaves_the_previous_save_intact() {
    let dir = TempDir::new("atomic");
    let path = dir.path("slot.save");
    let good = aged_save();
    write_save_file(&path, &good).unwrap();

    // The write dies half way.
    let error = write_atomic_with(&path, |file| {
        file.write_all(b"half a sav")?;
        Err(std::io::Error::other("disk full"))
    })
    .unwrap_err();
    assert!(matches!(error, SaveError::Io(_)), "{error}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        good,
        "the old save must survive"
    );
    assert_eq!(
        std::fs::read_dir(&dir.0).unwrap().count(),
        1,
        "the temporary file must be removed"
    );

    // The rename fails (the destination is a non-empty directory).
    let blocked = dir.path("blocked.save");
    std::fs::create_dir(&blocked).unwrap();
    std::fs::write(blocked.join("keep"), b"x").unwrap();
    assert!(write_save_file(&blocked, &good).is_err());
    assert!(blocked.join("keep").exists());
    assert_eq!(
        std::fs::read_dir(&dir.0).unwrap().count(),
        2,
        "no temporary file left behind"
    );

    // The directory is missing.
    assert!(write_save_file(&dir.path("nowhere/slot.save"), &good).is_err());

    // And a good write after all that still works and still replaces whole.
    let newer = rewrite(&good, |_, header| header.game_version = "0.2.0".into());
    write_save_file(&path, &newer).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), newer);
}

#[test]
fn the_writer_refuses_what_the_reader_would_refuse() {
    let sim = aged_sim();
    let registry = registry();
    let write_with = |limits: Limits| {
        parva_save::encode_sim(
            &sim,
            &identity(),
            &registry,
            &parva_save::SaveOptions {
                codec: Codec::Zstd,
                limits,
            },
        )
    };

    // A save written under limits loads under the same limits.
    let snug = Limits {
        max_event_seq: 2,
        max_events: 1,
        max_payload_len: 8,
        max_rows: 4096,
        ..Limits::default()
    };
    let bytes = write_with(snug.clone()).unwrap();
    assert!(load_save(bytes, &registry, &Expect::default(), &snug).is_ok());

    // One notch tighter on each semantic ceiling and the write is refused.
    for (what, tight) in [
        (
            "event sequence counter",
            Limits {
                max_event_seq: 1,
                ..snug.clone()
            },
        ),
        (
            "queued events",
            Limits {
                max_events: 0,
                ..snug.clone()
            },
        ),
        (
            "event payload length",
            Limits {
                max_payload_len: 7,
                ..snug.clone()
            },
        ),
        (
            "rows",
            Limits {
                max_rows: 40,
                ..snug.clone()
            },
        ),
    ] {
        let error = write_with(tight).unwrap_err();
        assert!(
            matches!(&error, SaveError::LimitExceeded { what: found, .. } if found.contains(what)),
            "{what}: {error}"
        );
    }
}

#[test]
fn a_refused_write_never_replaces_the_last_loadable_save() {
    let dir = TempDir::new("never_replace");
    let path = dir.path("slot.save");
    let good = aged_save();
    write_save_file(&path, &good).unwrap();

    // The save-then-write sequence a game runs: encode first, write only what encoded.
    let sim = aged_sim();
    let tight = parva_save::SaveOptions {
        codec: Codec::Zstd,
        limits: Limits {
            max_event_seq: 1,
            ..Limits::default()
        },
    };
    let result = parva_save::encode_sim(&sim, &identity(), &registry(), &tight)
        .and_then(|bytes| write_save_file(&path, &bytes));
    assert!(matches!(result, Err(SaveError::LimitExceeded { .. })));
    assert_eq!(std::fs::read(&path).unwrap(), good);
    assert!(
        parva_save::load_save_file(&path, &registry(), &Expect::default(), &Limits::default())
            .is_ok()
    );
}

#[derive(serde::Serialize)]
struct ForgedColumn {
    name: String,
    ty: String,
    relation: Option<String>,
    rows: u64,
    chunk_rows: u32,
}

#[derive(serde::Serialize)]
struct ForgedMeta {
    columns: Vec<ForgedColumn>,
    scalars: Vec<(String, u64)>,
}

#[test]
fn the_json_dump_enforces_the_row_ceiling_before_inflating() {
    // A column of four million zero bytes: a few dozen bytes of zstd, but
    // millions of JSON values if the dump believed the row count.
    const ROWS: u64 = 1 << 22;
    let bomb = rewrite(&aged_save(), |sections, _| {
        let meta = ForgedMeta {
            columns: vec![ForgedColumn {
                name: "flags".into(),
                ty: "u8".into(),
                relation: None,
                rows: ROWS,
                chunk_rows: 1024,
            }],
            scalars: vec![],
        };
        section_mut(sections, "table/region/meta").raw = postcard::to_allocvec(&meta).unwrap();
        section_mut(sections, "table/region/col/flags").raw = vec![0; ROWS as usize];
    });
    assert!(
        bomb.len() < 100_000,
        "the forged file must stay small: {}",
        bomb.len()
    );

    let limits = Limits {
        max_rows: 1 << 16,
        ..Limits::default()
    };
    let error = parva_save::dump_json(bomb, &limits).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");
}

#[test]
fn the_json_dump_has_a_cell_budget_and_checks_column_shape() {
    let bytes = aged_save();
    let budget = Limits {
        max_dump_cells: 10,
        ..Limits::default()
    };
    assert!(matches!(
        parva_save::dump_json(bytes.clone(), &budget).unwrap_err(),
        SaveError::LimitExceeded { .. }
    ));
    let few_rows = Limits {
        max_rows: 4,
        ..Limits::default()
    };
    assert!(matches!(
        parva_save::dump_json(bytes.clone(), &few_rows).unwrap_err(),
        SaveError::LimitExceeded { .. }
    ));

    // Columns of one table that disagree on their row count.
    let ragged = rewrite(&bytes, |sections, _| {
        let meta = ForgedMeta {
            columns: vec![
                ForgedColumn {
                    name: "flags".into(),
                    ty: "u8".into(),
                    relation: None,
                    rows: 2,
                    chunk_rows: 1024,
                },
                ForgedColumn {
                    name: "open".into(),
                    ty: "bool".into(),
                    relation: None,
                    rows: 3,
                    chunk_rows: 1024,
                },
            ],
            scalars: vec![],
        };
        section_mut(sections, "table/region/meta").raw = postcard::to_allocvec(&meta).unwrap();
    });
    assert!(matches!(
        parva_save::dump_json(ragged, &Limits::default()).unwrap_err(),
        SaveError::ColumnMismatch { .. }
    ));

    // The ordinary dump still works.
    assert!(parva_save::dump_json(bytes, &Limits::default()).is_ok());
}

fn varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

#[test]
fn the_json_dump_budget_covers_the_event_queue() {
    // 200 000 queued events, a few hundred KB once compressed, each one a JSON
    // object if the dump simply believed the queue.
    const EVENTS: u64 = 200_000;
    let mut queue = Vec::new();
    queue.extend_from_slice(&EVENTS.to_le_bytes()); // next_seq
    queue.extend_from_slice(&EVENTS.to_le_bytes()); // count
    for n in 0..EVENTS {
        for word in [n, 0, n] {
            queue.extend_from_slice(&word.to_le_bytes()); // tick, order_key, seq
        }
        queue.extend_from_slice(&1u32.to_le_bytes()); // kind
        queue.extend_from_slice(&0u64.to_le_bytes()); // empty payload
    }
    let bomb = rewrite(&aged_save(), |sections, _| {
        section_mut(sections, "sim/events").raw = queue;
    });
    assert!(bomb.len() < 2_000_000, "{}", bomb.len());

    // Loading it is fine (the loader's own ceilings are not exceeded); dumping it is not.
    let budget = Limits {
        max_dump_cells: 100_000,
        ..Limits::default()
    };
    let error = parva_save::dump_json(bomb.clone(), &budget).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");
    assert!(parva_save::dump_json(bomb, &Limits::default()).is_ok());
}

#[test]
fn payload_bytes_count_against_the_dump_budget_too() {
    let mut queue = Vec::new();
    queue.extend_from_slice(&1u64.to_le_bytes());
    queue.extend_from_slice(&1u64.to_le_bytes());
    for word in [1u64, 0, 0] {
        queue.extend_from_slice(&word.to_le_bytes());
    }
    queue.extend_from_slice(&1u32.to_le_bytes());
    let payload = vec![7u8; 1 << 20];
    queue.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    queue.extend_from_slice(&payload);
    let heavy = rewrite(&aged_save(), |sections, _| {
        section_mut(sections, "sim/events").raw = queue;
    });
    let budget = Limits {
        max_dump_cells: 10_000,
        ..Limits::default()
    };
    assert!(matches!(
        parva_save::dump_json(heavy, &budget).unwrap_err(),
        SaveError::LimitExceeded { .. }
    ));
}

#[test]
fn element_counts_are_checked_before_the_deserialiser_allocates() {
    // A bookkeeping section that declares 2^40 elements and holds none.
    let absurd = varint(1 << 40);

    let bytes = rewrite(&aged_save(), |sections, _| {
        section_mut(sections, "sim/state").raw = absurd.clone();
    });
    let error = load(bytes).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    let bytes = rewrite(&aged_save(), |sections, _| {
        section_mut(sections, "table/agent/meta").raw = absurd.clone();
    });
    let error = load(bytes).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    // A bookkeeping section that is itself far too long.
    let bytes = rewrite(&aged_save(), |sections, _| {
        section_mut(sections, "table/agent/meta").raw = vec![0; 1 << 20];
    });
    let tight = Limits {
        max_meta_len: 4096,
        ..Limits::default()
    };
    let error = load_save(bytes, &registry(), &Expect::default(), &tight).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");
}

#[test]
fn the_dump_bounds_a_tables_meta_section_like_every_other_section() {
    // A meta section that declares 2^40 columns and holds none: refused before
    // the deserialiser reserves anything.
    let absurd = rewrite(&aged_save(), |sections, _| {
        section_mut(sections, "table/region/meta").raw = varint(1 << 40);
    });
    let error = parva_save::dump_json(absurd, &Limits::default()).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    // A meta section far longer than any real one: refused before it is inflated.
    let long = rewrite(&aged_save(), |sections, _| {
        section_mut(sections, "table/region/meta").raw = vec![0; 8 << 20];
    });
    let error = parva_save::dump_json(long.clone(), &Limits::default()).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");
    let error = load(long).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");
}
