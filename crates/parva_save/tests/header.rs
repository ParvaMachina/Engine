//! The header is readable alone, and bad headers are refused with their own errors.

mod common;

use parva_save::{ContainerKind, Header, Limits, SaveError};

use common::*;

fn header_end(bytes: &[u8]) -> usize {
    let (header, body_start) =
        Header::read(&mut &bytes[..], ContainerKind::Save, &Limits::default()).unwrap();
    assert_eq!(header.sections[0].offset, body_start);
    body_start as usize
}

#[test]
fn the_header_reads_from_a_prefix_without_any_section() {
    let bytes = aged_save();
    let end = header_end(&bytes);
    let limits = Limits::default();
    let (alone, offset) = Header::read(&mut &bytes[..end], ContainerKind::Save, &limits).unwrap();
    let (full, _) = Header::read(&mut &bytes[..], ContainerKind::Save, &limits).unwrap();
    assert_eq!(alone, full);
    assert_eq!(offset as usize, end);
    assert_eq!(alone.game_id, "test-game");
    assert_eq!(alone.tick, AGED_TICK);
    assert!(alone.sections.len() > 10);
    // 3 tables with a meta and their columns, plus events and sim state.
    assert!(alone.section("table/agent/col/$generations").is_some());
    assert!(alone.section("sim/events").is_some());
}

#[test]
fn header_encoding_round_trips() {
    let bytes = aged_save();
    let limits = Limits::default();
    let (header, _) = Header::read(&mut &bytes[..], ContainerKind::Save, &limits).unwrap();
    let again = header.encode(&limits).unwrap();
    assert_eq!(again, bytes[..again.len()]);
}

#[test]
fn bad_magic_is_refused() {
    let mut bytes = aged_save();
    bytes[0] ^= 0xFF;
    let error = Header::read(&mut &bytes[..], ContainerKind::Save, &Limits::default()).unwrap_err();
    assert!(
        matches!(error, SaveError::BadMagic { expected: "save" }),
        "{error}"
    );
    // A save is not a replay.
    let error = Header::read(
        &mut &aged_save()[..],
        ContainerKind::Replay,
        &Limits::default(),
    )
    .unwrap_err();
    assert!(
        matches!(error, SaveError::BadMagic { expected: "replay" }),
        "{error}"
    );
}

#[test]
fn unsupported_versions_are_refused() {
    for version in [0u16, 3, 9, u16::MAX] {
        let mut bytes = aged_save();
        bytes[4..6].copy_from_slice(&version.to_le_bytes());
        let error =
            Header::read(&mut &bytes[..], ContainerKind::Save, &Limits::default()).unwrap_err();
        assert!(
            matches!(&error, SaveError::UnsupportedVersion { what, found, supported: 2 }
                if what == "container" && *found == u32::from(version)),
            "{error}"
        );
    }
}

#[test]
fn a_flipped_header_byte_fails_the_header_checksum() {
    let bytes = aged_save();
    let end = header_end(&bytes);
    // Everything between the version and the CRC itself.
    for position in (6..end).step_by(3) {
        let mut copy = bytes.clone();
        copy[position] ^= 0x01;
        let result = Header::read(&mut &copy[..], ContainerKind::Save, &Limits::default());
        assert!(result.is_err(), "flip at {position} went unnoticed");
    }
    let mut copy = bytes.clone();
    copy[20] ^= 0x01;
    assert!(matches!(
        Header::read(&mut &copy[..], ContainerKind::Save, &Limits::default()),
        Err(SaveError::HeaderCrcMismatch)
    ));
}

#[test]
fn truncated_headers_are_truncation_errors() {
    let bytes = aged_save();
    let end = header_end(&bytes);
    for cut in [0, 1, 4, 9, 10, 11, 40, end - 5, end - 1] {
        let error =
            Header::read(&mut &bytes[..cut], ContainerKind::Save, &Limits::default()).unwrap_err();
        assert!(
            matches!(error, SaveError::Truncated { .. }),
            "cut {cut}: {error}"
        );
    }
}

#[test]
fn header_ceilings_are_enforced_before_allocation() {
    let bytes = aged_save();
    let tiny_header = Limits {
        max_header_len: 64,
        ..Limits::default()
    };
    let error = Header::read(&mut &bytes[..], ContainerKind::Save, &tiny_header).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    // A header that claims four gigabytes is refused without reading them.
    let mut huge = bytes.clone();
    huge[6..10].copy_from_slice(&u32::MAX.to_le_bytes());
    let error = Header::read(&mut &huge[..], ContainerKind::Save, &Limits::default()).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    let few_sections = Limits {
        max_sections: 3,
        ..Limits::default()
    };
    let error = Header::read(&mut &bytes[..], ContainerKind::Save, &few_sections).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");

    let short_names = Limits {
        max_name_len: 5,
        ..Limits::default()
    };
    let error = Header::read(&mut &bytes[..], ContainerKind::Save, &short_names).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");
}

#[test]
fn the_save_schema_is_in_the_header_and_round_trips() {
    let bytes = aged_save();
    let limits = Limits::default();
    let (mut header, _) = Header::read(&mut &bytes[..], ContainerKind::Save, &limits).unwrap();
    assert_eq!(header.format_version, 2);
    assert_eq!(header.save_schema, 1, "the first schema");

    header.save_schema = 7;
    let encoded = header.encode(&limits).unwrap();
    let (again, _) = Header::read(&mut &encoded[..], ContainerKind::Save, &limits).unwrap();
    assert_eq!(again.save_schema, 7);
    assert_eq!(again, header);
}

#[test]
fn a_container_version_1_header_has_no_save_schema_and_reads_as_schema_1() {
    let bytes = aged_save();
    let limits = Limits::default();
    let (mut header, _) = Header::read(&mut &bytes[..], ContainerKind::Save, &limits).unwrap();
    let current = header.encode(&limits).unwrap();

    header.format_version = 1;
    let old = header.encode(&limits).unwrap();
    assert_eq!(old.len() + 4, current.len(), "one u32 shorter");
    let (read, _) = Header::read(&mut &old[..], ContainerKind::Save, &limits).unwrap();
    assert_eq!((read.format_version, read.save_schema), (1, 1));

    // A version 1 header cannot say anything else.
    header.save_schema = 2;
    assert!(matches!(
        header.encode(&limits),
        Err(SaveError::InvalidHeader(_))
    ));
}

#[test]
fn save_schema_zero_does_not_exist() {
    let bytes = aged_save();
    let limits = Limits::default();
    let (mut header, _) = Header::read(&mut &bytes[..], ContainerKind::Save, &limits).unwrap();
    header.save_schema = 0;
    let encoded = header.encode(&limits).unwrap();
    let error = Header::read(&mut &encoded[..], ContainerKind::Save, &limits).unwrap_err();
    assert!(matches!(error, SaveError::InvalidHeader(_)), "{error}");
}
