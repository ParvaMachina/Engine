//! Content fingerprints and the hash-addressed build cache.

mod common;

use std::sync::Arc;

use common::*;
use parva_content::{BuildStore, DbCache, DiskStore, Fingerprint, MemoryStore, Vfs};

fn countries(treasury: &str) -> String {
    file(&[&format!(
        r#"    {{ "kind": "country", "id": "freedonia", "data": {{ "name": "Freedonia", "start_treasury": {treasury} }} }}"#
    )])
}

fn one(text: &str) -> Vfs {
    mem_vfs(&[("base", &[("c.jsonc", text)])])
}

#[test]
fn same_content_same_fingerprint_and_one_changed_byte_a_different_one() {
    let a = build(&one(&countries("100"))).unwrap().db;
    let b = build(&one(&countries("100"))).unwrap().db;
    assert_eq!(a.fingerprint(), b.fingerprint());
    assert_eq!(a.source_fingerprint(), b.source_fingerprint());

    // One byte of one value.
    let c = build(&one(&countries("101"))).unwrap().db;
    assert_ne!(a.fingerprint(), c.fingerprint());
    assert_ne!(a.source_fingerprint(), c.source_fingerprint());

    // One byte of a string.
    let renamed = countries("100").replace("Freedonia", "Freedonib");
    let d = build(&one(&renamed)).unwrap().db;
    assert_ne!(a.fingerprint(), d.fingerprint());
}

#[test]
fn the_fingerprint_follows_the_content_not_the_text() {
    let plain = countries("100");
    let commented = format!(
        "// a comment\n{}",
        plain
            .replace("\"name\"", "\"name\" /* inline */")
            .replace('}', " }")
    );
    let a = build(&one(&plain)).unwrap().db;
    let b = build(&one(&commented)).unwrap().db;
    // Comments and spacing do not change what the content means...
    assert_eq!(a.fingerprint(), b.fingerprint());
    // ...but they do change the bytes the build cache is addressed by.
    assert_ne!(a.source_fingerprint(), b.source_fingerprint());

    // Key order inside an object is not content either.
    let reordered = file(&[
        r#"    { "kind": "country", "id": "freedonia", "data": { "start_treasury": 100, "name": "Freedonia" } }"#,
    ]);
    assert_eq!(
        a.fingerprint(),
        build(&one(&reordered)).unwrap().db.fingerprint()
    );
}

#[test]
fn layering_changes_the_fingerprint_through_the_merged_result() {
    let base = countries("100");
    let patch = file(&[
        r#"    { "op": "patch", "kind": "country", "id": "freedonia", "patch": { "start_treasury": 250 } }"#,
    ]);
    let plain = build(&one(&base)).unwrap().db;
    let modded = build(&mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod", &[("p.jsonc", &patch)]),
    ]))
    .unwrap()
    .db;
    assert_ne!(plain.fingerprint(), modded.fingerprint());
    // Patching to the same value as the base text yields the same content.
    let same = file(&[
        r#"    { "op": "patch", "kind": "country", "id": "freedonia", "patch": { "start_treasury": 100 } }"#,
    ]);
    let noop = build(&mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("mod", &[("p.jsonc", &same)]),
    ]))
    .unwrap()
    .db;
    assert_eq!(plain.fingerprint(), noop.fingerprint());
    assert_eq!(modded.layers(), ["base", "mod"]);
}

#[test]
fn aliases_and_ids_are_part_of_the_identity() {
    let with_alias = file(&[
        r#"    { "kind": "country", "id": "freedonia", "aliases": ["old_name"], "data": { "name": "F", "start_treasury": 1 } }"#,
    ]);
    let without = file(&[
        r#"    { "kind": "country", "id": "freedonia", "data": { "name": "F", "start_treasury": 1 } }"#,
    ]);
    let renamed = file(&[
        r#"    { "kind": "country", "id": "freedonya", "data": { "name": "F", "start_treasury": 1 } }"#,
    ]);
    let fp = |text: &str| build(&one(text)).unwrap().db.fingerprint();
    assert_ne!(fp(&with_alias), fp(&without));
    assert_ne!(fp(&without), fp(&renamed));
}

#[test]
fn fingerprints_round_trip_through_hex_and_bytes() {
    let fingerprint = build(&one(&countries("1"))).unwrap().db.fingerprint();
    let hex = fingerprint.to_hex();
    assert_eq!(hex.len(), 64);
    assert_eq!(Fingerprint::from_hex(&hex), Some(fingerprint));
    assert_eq!(
        Fingerprint::from_bytes(*fingerprint.as_bytes()),
        fingerprint
    );
    assert_eq!(fingerprint.to_string(), hex);
}

#[test]
fn the_build_cache_skips_parsing_when_the_sources_are_unchanged() {
    let compiler = compiler();
    let store = MemoryStore::new();
    let vfs = disk_vfs(&[("base", "base"), ("test_mod", "mods/test_mod")]);

    let first = compiler.build_cached(&vfs, &store).unwrap();
    assert!(!first.from_cache);
    assert_eq!(store.len(), 1);

    let second = compiler.build_cached(&vfs, &store).unwrap();
    assert!(second.from_cache);
    assert_eq!(store.len(), 1);
    assert_eq!(first.db.fingerprint(), second.db.fingerprint());
    assert_eq!(
        first.db.source_fingerprint(),
        second.db.source_fingerprint()
    );

    // The cached build is complete: data, references, programs, text keys.
    let famine = second.db.kind("event").unwrap().by_id("famine").unwrap();
    assert_eq!(
        famine.reference("/owner"),
        first
            .db
            .kind("event")
            .unwrap()
            .by_id("famine")
            .unwrap()
            .reference("/owner")
    );
    assert!(famine.expr("/trigger").is_some());
    assert!(famine.effects("/options/0/effects").is_some());
    assert_eq!(first.db.text_keys(), second.db.text_keys());
    assert_eq!(
        first
            .db
            .kind("country")
            .unwrap()
            .by_id("freedonia")
            .unwrap()
            .data(),
        second
            .db
            .kind("country")
            .unwrap()
            .by_id("freedonia")
            .unwrap()
            .data()
    );

    // Changed sources miss the cache and write a second entry.
    let changed = one(&countries("1"));
    let third = compiler.build_cached(&changed, &store).unwrap();
    assert!(!third.from_cache);
    assert_eq!(store.len(), 2);
}

#[test]
fn cached_conflicts_survive_the_round_trip() {
    let base = countries("1");
    let a = file(&[
        r#"    { "op": "replace", "kind": "country", "id": "freedonia", "data": { "name": "A", "start_treasury": 1 } }"#,
    ]);
    let b = file(&[
        r#"    { "op": "replace", "kind": "country", "id": "freedonia", "data": { "name": "B", "start_treasury": 1 } }"#,
    ]);
    let vfs = mem_vfs(&[
        ("base", &[("c.jsonc", &base)]),
        ("a", &[("c.jsonc", &a)]),
        ("b", &[("c.jsonc", &b)]),
    ]);
    let compiler = compiler();
    let store = MemoryStore::new();
    let first = compiler.build_cached(&vfs, &store).unwrap();
    let second = compiler.build_cached(&vfs, &store).unwrap();
    assert!(second.from_cache);
    assert_eq!(first.db.conflicts(), second.db.conflicts());
    assert_eq!(second.db.conflicts().len(), 1);
    // The cached build reports the same warnings as the fresh one.
    assert_eq!(first.warnings.items(), second.warnings.items());
    assert_eq!(second.warnings.warnings().count(), 1);
}

#[test]
fn a_damaged_cache_entry_is_a_warning_not_a_failure() {
    let compiler = compiler();
    let store = MemoryStore::new();
    let vfs = disk_vfs(&[("base", "base")]);
    let first = compiler.build_cached(&vfs, &store).unwrap();

    // Damage the entry three ways: garbage, a wrong fingerprint, a wrong format.
    for damage in [
        b"not json".to_vec(),
        br#"{"format":1,"fingerprint":"00","defs":[],"conflicts":[]}"#.to_vec(),
        br#"{"format":2}"#.to_vec(),
    ] {
        let store = MemoryStore::new();
        compiler.build_cached(&vfs, &store).unwrap();
        // Overwrite every entry (there is one) with the damaged bytes.
        for key in store.keys() {
            store.put(&key, &damage).unwrap();
        }
        let rebuilt = compiler.build_cached(&vfs, &store).unwrap();
        assert!(!rebuilt.from_cache);
        assert_eq!(rebuilt.db.fingerprint(), first.db.fingerprint());
        assert_eq!(
            rebuilt.warnings.warnings().next().unwrap().code.as_str(),
            "content.cache"
        );
        // The rebuild repaired the entry.
        assert!(compiler.build_cached(&vfs, &store).unwrap().from_cache);
    }
}

#[test]
fn oversized_cache_entries_are_refused() {
    let compiler = compiler();
    let store = MemoryStore::new();
    let mut vfs = Vfs::with_limits(parva_content::Limits {
        max_cache_bytes: 16,
        ..Default::default()
    });
    let mut source = parva_content::MemorySource::new();
    source
        .insert_file("c.jsonc", countries("1").into_bytes())
        .unwrap();
    vfs.add_layer("base", source).unwrap();
    compiler.build_cached(&vfs, &store).unwrap();
    let second = compiler.build_cached(&vfs, &store).unwrap();
    assert!(!second.from_cache);
    assert_eq!(
        second.warnings.warnings().next().unwrap().code.as_str(),
        "content.cache"
    );
}

#[test]
fn the_disk_store_round_trips() {
    let dir = std::env::temp_dir().join(format!("parva_content_cache_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = DiskStore::new(&dir);
    let compiler = compiler();
    let vfs = disk_vfs(&[("base", "base")]);

    let first = compiler.build_cached(&vfs, &store).unwrap();
    assert!(!first.from_cache);
    let entries: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert!(entries[0].to_string_lossy().ends_with(".pcc"));

    let second = compiler.build_cached(&vfs, &store).unwrap();
    assert!(second.from_cache);
    assert_eq!(first.db.fingerprint(), second.db.fingerprint());

    // An unwritable cache directory is only a warning.
    let blocked = DiskStore::new(dir.join("not_a_dir.pcc").join("inside"));
    std::fs::write(dir.join("not_a_dir.pcc"), b"x").unwrap();
    let result = compiler.build_cached(&vfs, &blocked).unwrap();
    assert_eq!(
        result.warnings.warnings().next().unwrap().code.as_str(),
        "content.cache"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_database_cache_returns_the_database_a_fingerprint_names() {
    let cache = DbCache::new(2);
    let db = |treasury: &str| build(&one(&countries(treasury))).unwrap().db;
    let (a, b, c) = (db("1"), db("2"), db("3"));
    let (fa, fb, fc) = (a.fingerprint(), b.fingerprint(), c.fingerprint());

    let first = cache.insert(a);
    assert!(Arc::ptr_eq(&first, &cache.get(&fa).unwrap()));
    // Inserting an equal database returns the cached one.
    assert!(Arc::ptr_eq(&first, &cache.insert(db("1"))));
    cache.insert(b);
    cache.insert(c);
    assert_eq!(cache.len(), 2);
    assert!(cache.get(&fa).is_none(), "the oldest entry is dropped");
    assert!(cache.get(&fb).is_some() && cache.get(&fc).is_some());
}

/// `ui/` at the root of a layer is the interface of that layer: the content loader does not read
/// it, so it changes neither the database nor the fingerprints, whatever it holds.
#[test]
fn the_interface_of_a_layer_is_not_content() {
    let text = countries("100");
    let plain = build(&one(&text)).unwrap().db;
    let with_ui = build(&mem_vfs(&[(
        "base",
        &[
            ("c.jsonc", text.as_str()),
            ("ui/layer.jsonc", r#"{ "namespace": "my_mod" }"#),
            (
                "ui/main.jsonc",
                r#"{ "definitions": [ { "kind": "ui_screen", "id": "main" } ] }"#,
            ),
            ("ui/broken.jsonc", "{ not a definition"),
        ],
    )]))
    .unwrap();
    assert_eq!(with_ui.db.fingerprint(), plain.fingerprint());
    assert_eq!(with_ui.db.source_fingerprint(), plain.source_fingerprint());
    assert!(with_ui.warnings.is_empty(), "{}", with_ui.warnings);

    // Only the directory at the root: a deeper `ui` directory is content like any other.
    let deeper = build(&mem_vfs(&[(
        "base",
        &[("c.jsonc", text.as_str()), ("rules/ui/broken.jsonc", "{")],
    )]));
    assert!(deeper.is_err());
}
