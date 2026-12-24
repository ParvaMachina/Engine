//! The canonical source bundle.

mod common;

use common::*;
use parva_content::{BundleError, ContentBundle, Limits};
use parva_det::CanonWriter;

fn disk() -> parva_content::Vfs {
    disk_vfs(&[("base", "base"), ("test_mod", "mods/test_mod")])
}

#[test]
fn a_bundle_rebuilds_the_content_it_was_taken_from() {
    let vfs = disk();
    let original = build(&vfs).unwrap();
    let bundle = ContentBundle::from_vfs(&vfs).unwrap();

    assert_eq!(bundle.layers().len(), 2);
    assert_eq!(bundle.layers()[0].name, "base");
    assert!(bundle.file_count() >= 4 && bundle.byte_count() > 0);
    assert_eq!(
        bundle.source_fingerprint(),
        original.db.source_fingerprint()
    );

    // Through bytes and back.
    let bytes = bundle.encode();
    let decoded = ContentBundle::decode(&bytes, &Limits::default()).unwrap();
    assert_eq!(decoded, bundle);
    let rebuilt = compiler()
        .build_bundle(&decoded, &Limits::default())
        .unwrap();
    assert_eq!(rebuilt.db.fingerprint(), original.db.fingerprint());
    assert_eq!(
        rebuilt.db.source_fingerprint(),
        original.db.source_fingerprint()
    );
    assert_eq!(rebuilt.db.layers(), original.db.layers());
    assert_eq!(rebuilt.db.conflicts().len(), original.db.conflicts().len());
}

#[test]
fn the_bytes_are_canonical() {
    let first = ContentBundle::from_vfs(&disk()).unwrap().encode();
    let second = ContentBundle::from_vfs(&disk()).unwrap().encode();
    assert_eq!(first, second);
    assert_eq!(&first[..4], b"PCBN");
}

#[test]
fn manifests_travel_with_the_bundle() {
    let base = file(&[
        r#"    { "kind": "country", "id": "freedonia", "data": { "name": "F", "start_treasury": 1 } }"#,
    ]);
    let adds = file(&[
        r#"    { "kind": "country", "id": "realm", "data": { "name": "R", "start_treasury": 1 } }"#,
    ]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        (
            "mod_a",
            &[
                ("layer.jsonc", "{ \"namespace\": \"alpha\" }"),
                ("c.jsonc", &adds),
            ],
        ),
    ]);
    let original = build(&vfs).unwrap();
    let bundle = ContentBundle::from_vfs(&vfs).unwrap();
    assert!(
        bundle.layers()[1]
            .files
            .iter()
            .any(|file| file.path.as_str() == "layer.jsonc")
    );
    let rebuilt = compiler()
        .build_bundle(&bundle, &Limits::default())
        .unwrap();
    assert_eq!(rebuilt.db.fingerprint(), original.db.fingerprint());
    assert!(
        rebuilt
            .db
            .kind("country")
            .unwrap()
            .by_id("alpha:realm")
            .is_some()
    );
}

#[test]
fn an_empty_layer_keeps_its_place() {
    let vfs = mem_vfs(&[("base", &[]), ("later", &[])]);
    let bundle = ContentBundle::from_vfs(&vfs).unwrap();
    assert_eq!(
        bundle
            .layers()
            .iter()
            .map(|layer| layer.name.as_str())
            .collect::<Vec<_>>(),
        ["base", "later"]
    );
    let decoded = ContentBundle::decode(&bundle.encode(), &Limits::default()).unwrap();
    assert_eq!(decoded, bundle);
}

#[test]
fn damaged_bytes_are_refused() {
    let bytes = ContentBundle::from_vfs(&disk()).unwrap().encode();
    let limits = Limits::default();

    let mut wrong_magic = bytes.clone();
    wrong_magic[0] = b'X';
    assert_eq!(
        ContentBundle::decode(&wrong_magic, &limits),
        Err(BundleError::BadMagic)
    );

    let mut future = bytes.clone();
    future[4] = 9;
    assert_eq!(
        ContentBundle::decode(&future, &limits),
        Err(BundleError::UnsupportedFormat(9))
    );

    // Every cut shorter than the whole is a clean error, never a panic.
    for cut in 0..bytes.len() {
        assert!(
            ContentBundle::decode(&bytes[..cut], &limits).is_err(),
            "cut at {cut}"
        );
    }

    let mut trailing = bytes.clone();
    trailing.push(0);
    assert_eq!(
        ContentBundle::decode(&trailing, &limits),
        Err(BundleError::TrailingBytes)
    );

    // A flipped byte inside a file: the fingerprint no longer matches.
    let mut flipped = bytes.clone();
    let last = flipped.len() - 1;
    flipped[last] ^= 1;
    assert_eq!(
        ContentBundle::decode(&flipped, &limits),
        Err(BundleError::FingerprintMismatch)
    );
}

/// `(layer name, [(path, contents)])`.
type Layers<'a> = &'a [(&'a str, &'a [(&'a str, &'a [u8])])];

fn forged(layers: Layers<'_>) -> Vec<u8> {
    let mut writer = CanonWriter::new_vec();
    writer.write_raw(b"PCBN");
    writer.write_u32(1);
    writer.write_raw(&[0u8; 32]);
    writer.write_len(layers.len());
    for (name, files) in layers {
        writer.write_str(name);
        writer.write_len(files.len());
        for (path, bytes) in *files {
            writer.write_str(path);
            writer.write_bytes_prefixed(bytes);
        }
    }
    writer.into_inner()
}

#[test]
fn hostile_bundles_are_refused_before_anything_is_built() {
    let limits = Limits::default();
    let decode = |layers: Layers<'_>| ContentBundle::decode(&forged(layers), &limits);

    assert!(matches!(
        decode(&[("base", &[("../escape.jsonc", b"{}")])]),
        Err(BundleError::BadPath(_))
    ));
    assert!(matches!(
        decode(&[("base", &[("/abs.jsonc", b"{}")])]),
        Err(BundleError::BadPath(_))
    ));
    assert_eq!(
        decode(&[("base", &[("a.jsonc", b"{}"), ("a.jsonc", b"{}")])]),
        Err(BundleError::DuplicatePath("a.jsonc".to_string()))
    );
    assert!(matches!(
        decode(&[("base", &[("", b"{}")])]),
        Err(BundleError::BadPath(_))
    ));
    assert_eq!(
        decode(&[(".hidden", &[])]),
        Err(BundleError::BadLayerName(".hidden".to_string()))
    );
    assert_eq!(
        decode(&[("base", &[]), ("base", &[])]),
        Err(BundleError::DuplicateLayer("base".to_string()))
    );
    // A made-up fingerprint does not pass.
    assert_eq!(
        decode(&[("base", &[("a.jsonc", b"{}")])]),
        Err(BundleError::FingerprintMismatch)
    );

    // Declared sizes larger than the bytes present are truncation, not an allocation.
    let mut writer = CanonWriter::new_vec();
    writer.write_raw(b"PCBN");
    writer.write_u32(1);
    writer.write_raw(&[0u8; 32]);
    writer.write_u64(u64::MAX);
    assert_eq!(
        ContentBundle::decode(&writer.into_inner(), &limits),
        Err(BundleError::Truncated)
    );
}

#[test]
fn the_limits_apply_to_a_decoded_bundle() {
    let bundle = ContentBundle::from_vfs(&disk()).unwrap();
    let bytes = bundle.encode();
    let tight = |limits: Limits| ContentBundle::decode(&bytes, &limits);
    assert!(matches!(
        tight(Limits {
            max_layers: 1,
            ..Limits::default()
        }),
        Err(BundleError::Limit(_))
    ));
    assert!(matches!(
        tight(Limits {
            max_total_bytes: 10,
            ..Limits::default()
        }),
        Err(BundleError::Limit(_))
    ));
    assert!(matches!(
        tight(Limits {
            max_file_bytes: 10,
            ..Limits::default()
        }),
        Err(BundleError::Limit(_))
    ));
    assert!(matches!(
        tight(Limits {
            max_files_per_layer: 1,
            ..Limits::default()
        }),
        Err(BundleError::Limit(_))
    ));
}

#[test]
fn a_bundle_that_does_not_fit_the_build_limits_is_a_build_error() {
    let bundle = ContentBundle::from_vfs(&disk()).unwrap();
    let error = compiler()
        .build_bundle(
            &bundle,
            &Limits {
                max_layers: 1,
                ..Limits::default()
            },
        )
        .unwrap_err();
    assert_eq!(
        error.diagnostics().errors().next().unwrap().code.as_str(),
        "content.io"
    );
}
