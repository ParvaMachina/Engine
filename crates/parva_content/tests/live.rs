//! Rebuilding content for a swap.

mod common;

use std::sync::Arc;

use common::*;
use parva_content::{ContentDiff, LiveContent};

fn countries(entries: &[(&str, u32)]) -> String {
    let definitions: Vec<String> = entries
        .iter()
        .map(|(id, treasury)| {
            format!(
                r#"    {{ "kind": "country", "id": "{id}", "data": {{ "name": "{id}", "start_treasury": {treasury} }} }}"#
            )
        })
        .collect();
    let refs: Vec<&str> = definitions.iter().map(String::as_str).collect();
    file(&refs)
}

fn vfs_of(text: &str) -> parva_content::Vfs {
    mem_vfs(&[("base", &[("c.jsonc", text)])])
}

fn live(text: &str, history: usize) -> LiveContent {
    LiveContent::new(build(&vfs_of(text)).unwrap().db, history)
}

#[test]
fn a_good_rebuild_becomes_current_and_the_old_one_stays_findable() {
    let before = countries(&[("a", 1), ("b", 2)]);
    let after = countries(&[("a", 1), ("b", 3)]);
    let live = live(&before, 4);
    let old = live.current();
    let compiler = compiler();

    let outcome = live.rebuild(&compiler, &vfs_of(&after), None).unwrap();
    assert!(outcome.changed);
    assert!(Arc::ptr_eq(&outcome.db, &live.current()));
    assert_ne!(live.current().fingerprint(), old.fingerprint());

    // Same shape, one definition changed.
    assert!(!outcome.diff.changes_shape());
    assert_eq!(outcome.diff.kind("country").unwrap().changed, ["b"]);

    // The previous content is still reachable by its fingerprint (a replay
    // recorded against it asks for it this way).
    assert!(Arc::ptr_eq(&live.find(&old.fingerprint()).unwrap(), &old));
    assert!(live.find(&outcome.db.fingerprint()).is_some());
}

#[test]
fn a_broken_rebuild_leaves_the_old_database_current() {
    let good = countries(&[("a", 1)]);
    let live = live(&good, 4);
    let before = live.current();
    let compiler = compiler();

    let broken =
        countries(&[("a", 1)]).replace("\"start_treasury\": 1", "\"start_treasury\": \"x\"");
    let error = live.rebuild(&compiler, &vfs_of(&broken), None).unwrap_err();
    assert_eq!(error.diagnostics().error_count(), 1);

    assert!(Arc::ptr_eq(&live.current(), &before));
    assert_eq!(live.current().fingerprint(), before.fingerprint());
    assert_eq!(live.history().len(), 1);

    // `prepare` fails the same way and also changes nothing.
    assert!(live.prepare(&compiler, &vfs_of(&broken), None).is_err());
    assert!(Arc::ptr_eq(&live.current(), &before));

    // And a good rebuild afterwards works.
    let fixed = countries(&[("a", 7)]);
    assert!(
        live.rebuild(&compiler, &vfs_of(&fixed), None)
            .unwrap()
            .changed
    );
}

#[test]
fn a_candidate_can_be_inspected_and_dropped_before_it_is_installed() {
    let before = countries(&[("a", 1)]);
    let after = countries(&[("a", 1), ("b", 2)]);
    let live = live(&before, 4);
    let current = live.current();

    let prepared = live.prepare(&compiler(), &vfs_of(&after), None).unwrap();
    // A game that cannot take new rows refuses the swap here.
    assert!(prepared.diff().changes_shape());
    assert_eq!(prepared.diff().kind("country").unwrap().added, ["b"]);
    assert!(!prepared.is_unchanged());
    drop(prepared);
    assert!(Arc::ptr_eq(&live.current(), &current));

    let prepared = live.prepare(&compiler(), &vfs_of(&after), None).unwrap();
    live.commit(prepared).unwrap();
    assert_eq!(live.current().kind("country").unwrap().len(), 2);
}

#[test]
fn rebuilding_unchanged_content_changes_nothing() {
    let text = countries(&[("a", 1)]);
    let live = live(&text, 4);
    let current = live.current();
    let outcome = live.rebuild(&compiler(), &vfs_of(&text), None).unwrap();
    assert!(!outcome.changed);
    assert!(outcome.diff.is_empty());
    assert!(Arc::ptr_eq(&live.current(), &current));
    assert_eq!(live.history().len(), 1);
}

#[test]
fn the_history_is_bounded() {
    let live = live(&countries(&[("a", 0)]), 2);
    let first = live.current().fingerprint();
    for value in 1..=3 {
        live.rebuild(&compiler(), &vfs_of(&countries(&[("a", value)])), None)
            .unwrap();
    }
    assert_eq!(live.history().len(), 2);
    assert!(
        live.find(&first).is_none(),
        "the oldest database was dropped"
    );
    assert!(live.find(&live.current().fingerprint()).is_some());
}

#[test]
fn the_build_cache_serves_a_rebuild() {
    let text = countries(&[("a", 1)]);
    let live = live(&text, 2);
    let store = parva_content::MemoryStore::new();
    let compiler = compiler();
    let changed = countries(&[("a", 2)]);
    let first = live
        .rebuild(&compiler, &vfs_of(&changed), Some(&store))
        .unwrap();
    assert!(!first.from_cache);
    let again = live
        .prepare(&compiler, &vfs_of(&changed), Some(&store))
        .unwrap();
    assert!(again.from_cache() && again.is_unchanged());
}

#[test]
fn the_diff_sees_order_and_removals() {
    let one = build(&vfs_of(&countries(&[("a", 1), ("b", 1), ("c", 1)])))
        .unwrap()
        .db;
    let two = build(&vfs_of(&countries(&[("c", 1), ("a", 1)])))
        .unwrap()
        .db;
    let diff = ContentDiff::between(&one, &two);
    let country = diff.kind("country").unwrap();
    assert_eq!(country.removed, ["b"]);
    assert!(country.added.is_empty());
    assert!(country.reordered, "`c` moved before `a`");
    assert!(diff.changes_shape());
    assert!(ContentDiff::between(&one, &one).is_empty());
}

#[test]
fn a_candidate_prepared_before_another_swap_is_refused() {
    let live = live(&countries(&[("a", 1), ("b", 1)]), 4);
    let compiler = compiler();
    // Two candidates, both compared with the same current database: `grows`
    // adds a row, `shrinks` drops one, so against the first it is a shape change.
    let grows = live
        .prepare(
            &compiler,
            &vfs_of(&countries(&[("a", 1), ("b", 1), ("c", 1)])),
            None,
        )
        .unwrap();
    let shrinks = live
        .prepare(&compiler, &vfs_of(&countries(&[("a", 1)])), None)
        .unwrap();
    live.commit(grows).unwrap();
    let after_first = live.current();

    let stale = live.commit(shrinks).unwrap_err();
    assert_eq!(stale.current, after_first.fingerprint());
    assert_ne!(stale.prepared_against, stale.current);
    // Nothing was installed.
    assert!(Arc::ptr_eq(&live.current(), &after_first));
    assert_eq!(live.current().kind("country").unwrap().len(), 3);
}
