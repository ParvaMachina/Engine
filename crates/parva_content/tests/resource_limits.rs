//! Resource-exhaustion regressions: untrusted content that stays inside the
//! file-size ceilings must not make loading take quadratic time or memory.
//!
//! Each timing test is sized so that the quadratic algorithm it replaced would
//! need minutes in a debug build, while the bound asserted here is generous for
//! a slow CI machine. The deterministic counters (limits, suggestion work) carry
//! the exact assertions.

mod common;

use std::time::Duration;

// Wall-clock time is banned in simulation code (ADR-010); these are tests of a
// tool-side loader, and the clock only bounds how long a test may run.
#[allow(clippy::disallowed_types)]
use std::time::Instant;

use common::*;
use parva_content::{
    Build, ConflictReason, ContentCompiler, ContentError, KindRegistry, Limits, MemorySource, Vfs,
};
use serde_json::json;

const BUDGET: Duration = Duration::from_secs(15);

fn blob_compiler() -> ContentCompiler {
    let kinds = KindRegistry::new()
        .register_schema("blob", json!({ "type": "object" }))
        .unwrap();
    ContentCompiler::new(kinds, rules_schema()).unwrap()
}

fn vfs_with(limits: Limits, layers: &[(&str, &[(&str, String)])]) -> Vfs {
    let mut vfs = Vfs::with_limits(limits);
    for (name, files) in layers {
        let mut source = MemorySource::new();
        for (path, text) in *files {
            source.insert_file(path, text.clone().into_bytes()).unwrap();
        }
        vfs.add_layer(*name, source).unwrap();
    }
    vfs
}

fn roomy() -> Limits {
    Limits {
        max_object_members: 500_000,
        ..Limits::default()
    }
}

fn blob_file(op: &str, body_key: &str, members: impl Iterator<Item = String>) -> String {
    let body: Vec<String> = members.collect();
    format!(
        r#"{{"definitions":[{{"op":"{op}","kind":"blob","id":"big","{body_key}":{{{}}}}}]}}"#,
        body.join(",")
    )
}

fn keys(count: usize, value: &str) -> impl Iterator<Item = String> + '_ {
    (0..count).map(move |index| format!(r#""k{index:07}":{value}"#))
}

#[allow(clippy::disallowed_types)]
fn timed<T>(work: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let result = work();
    (result, start.elapsed())
}

fn must_build(result: Result<Build, ContentError>) -> Build {
    match result {
        Ok(build) => build,
        Err(error) => panic!("{error}"),
    }
}

#[test]
fn an_object_with_very_many_keys_loads_in_near_linear_time() {
    // 120 000 keys is about 1.7 MB, far below the file-size ceiling; a duplicate
    // check that compared every key with all earlier ones needs ~7e9 comparisons.
    let text = blob_file("add", "data", keys(120_000, "0"));
    let vfs = vfs_with(roomy(), &[("base", &[("b.jsonc", text)])]);
    let (build, elapsed) = timed(|| must_build(blob_compiler().build(&vfs)));
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    let data = build.db.kind("blob").unwrap().by_id("big").unwrap().data();
    assert_eq!(data.as_object().unwrap().len(), 120_000);
}

#[test]
fn duplicate_keys_are_still_found_in_a_huge_object() {
    let members = keys(100_000, "0").chain(std::iter::once(r#""k0000042":1"#.to_string()));
    let text = blob_file("add", "data", members);
    let vfs = vfs_with(roomy(), &[("base", &[("b.jsonc", text)])]);
    let (errors, elapsed) = timed(|| failure(blob_compiler().build(&vfs)));
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    assert_eq!(codes(&errors), ["content.duplicate_key"]);
}

#[test]
fn the_member_ceiling_is_a_deterministic_limit() {
    let text = blob_file("add", "data", keys(1_000, "0"));
    let limits = Limits {
        max_object_members: 999,
        ..Limits::default()
    };
    let vfs = vfs_with(limits, &[("base", &[("b.jsonc", text.clone())])]);
    let errors = failure(blob_compiler().build(&vfs));
    assert_eq!(codes(&errors), ["content.limit"]);
    assert!(errors[0].message.contains("more than 999 members"));

    let limits = Limits {
        max_object_members: 1_000,
        ..Limits::default()
    };
    let vfs = vfs_with(limits, &[("base", &[("b.jsonc", text)])]);
    assert!(blob_compiler().build(&vfs).is_ok());

    // The default ceiling already stops a 70 000-key object.
    let text = blob_file("add", "data", keys(70_000, "0"));
    let vfs = vfs_with(Limits::default(), &[("base", &[("b.jsonc", text)])]);
    assert_eq!(
        codes(&failure(blob_compiler().build(&vfs))),
        ["content.limit"]
    );
}

#[test]
fn patching_a_huge_object_with_many_keys_is_near_linear() {
    let base = blob_file("add", "data", keys(100_000, "0"));
    // Change every key, delete every tenth one and add new ones.
    let changes = keys(100_000, "1")
        .enumerate()
        .map(|(index, member)| {
            if index % 10 == 0 {
                format!(r#""k{index:07}":null"#)
            } else {
                member
            }
        })
        .chain((0..10_000).map(|index| format!(r#""n{index:07}":2"#)));
    let patch = blob_file("patch", "patch", changes);
    let vfs = vfs_with(
        roomy(),
        &[
            ("base", &[("b.jsonc", base)]),
            ("mod", &[("p.jsonc", patch)]),
        ],
    );
    let (build, elapsed) = timed(|| must_build(blob_compiler().build(&vfs)));
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    let data = build.db.kind("blob").unwrap().by_id("big").unwrap().data();
    assert_eq!(data.as_object().unwrap().len(), 90_000 + 10_000);
    assert_eq!(data["k0000001"], json!(1));
    assert!(data.get("k0000010").is_none());
}

fn many_patches(base_keys: usize, patches: usize) -> Vfs {
    let base = blob_file("add", "data", keys(base_keys, "0"));
    let ops: Vec<String> = (0..patches)
        .map(|index| {
            format!(r#"{{"op":"patch","kind":"blob","id":"big","patch":{{"k{index:07}":7}}}}"#)
        })
        .collect();
    let patch_file = format!(r#"{{"definitions":[{}]}}"#, ops.join(","));
    vfs_with(
        roomy(),
        &[
            ("base", &[("b.jsonc", base)]),
            ("mod", &[("p.jsonc", patch_file)]),
        ],
    )
}

#[test]
fn a_moderate_number_of_patches_on_a_big_object_applies() {
    // 200 patches x 40 000 members = 8e6 units of work, well inside the ceiling;
    // copying the definition per patch would also be 8e6 node copies.
    let vfs = many_patches(40_000, 200);
    let (build, elapsed) = timed(|| must_build(blob_compiler().build(&vfs)));
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    let data = build.db.kind("blob").unwrap().by_id("big").unwrap().data();
    assert_eq!(data["k0000199"], json!(7));
    assert_eq!(data["k0000200"], json!(0));
}

#[test]
fn a_flood_of_patches_on_a_big_object_hits_the_work_ceiling_quickly() {
    // 8 000 patches x 40 000 members = 3.2e8 units: over the 5e7 ceiling. Without
    // the ceiling (or with a copy of the definition per patch) this takes minutes.
    let vfs = many_patches(40_000, 8_000);
    let (errors, elapsed) = timed(|| failure(blob_compiler().build(&vfs)));
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    assert!(
        errors
            .iter()
            .all(|error| error.code.as_str() == "content.limit")
    );
    assert!(
        errors[0]
            .message
            .contains("do more work than the limit allows")
    );
    // The ceiling is a number in `Limits`, so a pack can be loaded when it is raised.
    let limits = Limits {
        max_patch_work: 5_000_000_000,
        max_object_members: 500_000,
        ..Limits::default()
    };
    let mut vfs = Vfs::with_limits(limits);
    let base = blob_file("add", "data", keys(2_000, "0"));
    let mut source = MemorySource::new();
    source.insert_file("b.jsonc", base.into_bytes()).unwrap();
    vfs.add_layer("base", source).unwrap();
    assert!(blob_compiler().build(&vfs).is_ok());
}

#[test]
fn overlapping_patches_from_many_layers_stay_cheap_and_bounded() {
    let base = blob_file("add", "data", keys(60_000, "0"));
    let patch = |value: &str| blob_file("patch", "patch", keys(60_000, value));
    let vfs = vfs_with(
        roomy(),
        &[
            ("base", &[("b.jsonc", base)]),
            ("mod_a", &[("p.jsonc", patch("1"))]),
            ("mod_b", &[("p.jsonc", patch("2"))]),
        ],
    );
    let (build, elapsed) = timed(|| must_build(blob_compiler().build(&vfs)));
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    // Every path conflicts, but only a bounded number of conflicts is kept.
    let conflicts = build.db.conflicts();
    assert_eq!(conflicts.len(), 4096);
    assert!(
        conflicts
            .iter()
            .all(|c| c.reason == ConflictReason::PatchedTwice)
    );
    assert_eq!(
        build.db.kind("blob").unwrap().by_id("big").unwrap().data()["k0000000"],
        json!(2)
    );
}

fn tech_pack(defined: usize, dangling: usize) -> String {
    let defs = (0..defined).map(|index| {
        format!(
            r#"{{"kind":"technology","id":"tech_{index:05}","data":{{"label":"tech.t","cost":1}}}}"#
        )
    });
    // References that nearly match nothing: same length, same prefix.
    let refs = (0..dangling).map(|index| {
        format!(
            r#"{{"kind":"technology","id":"user_{index:05}","data":{{"label":"tech.u","cost":1,"requires":["tech_9{index:04}"]}}}}"#
        )
    });
    format!(
        r#"{{"definitions":[{}]}}"#,
        defs.chain(refs).collect::<Vec<_>>().join(",")
    )
}

#[test]
fn suggestion_work_is_bounded_however_many_references_dangle() {
    // 5 000 candidates x 3 000 unresolved references would be 1.5e7 comparisons
    // (about 1.8e9 table cells) if every miss searched all of them.
    let vfs = vfs_with(
        Limits::default(),
        &[("base", &[("t.jsonc", tech_pack(5_000, 3_000))])],
    );
    let (error, elapsed) = timed(|| blob_or_tech().build(&vfs).unwrap_err());
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    let diagnostics = error.diagnostics();
    assert_eq!(diagnostics.error_count(), 3_000);
    let spent = diagnostics.suggestion_work();
    assert!(spent > 0, "early misses still get suggestions");
    assert!(
        spent <= Limits::default().max_suggestion_work,
        "spent {spent}"
    );
    // After the budget is gone the errors stay, without a suggestion.
    assert!(diagnostics.errors().any(|d| {
        d.help
            .as_deref()
            .is_some_and(|help| help.starts_with("define it with"))
    }));
}

#[test]
fn a_tighter_budget_means_fewer_suggestions_not_slower_builds() {
    let limits = Limits {
        max_suggestion_work: 0,
        ..Limits::default()
    };
    let vfs = vfs_with(limits, &[("base", &[("t.jsonc", tech_pack(300, 50))])]);
    let error = blob_or_tech().build(&vfs).unwrap_err();
    assert_eq!(error.diagnostics().suggestion_work(), 0);
    assert!(error.diagnostics().errors().all(|d| {
        !d.help
            .as_deref()
            .unwrap_or_default()
            .contains("did you mean")
    }));
}

#[test]
fn a_huge_reference_string_is_rejected_by_the_schema_and_never_compared() {
    let long = "a".repeat(1 << 20);
    let text = format!(
        r#"{{"definitions":[{{"kind":"technology","id":"t","data":{{"label":"tech.t","cost":1,"requires":["{long}"]}}}}]}}"#
    );
    let vfs = vfs_with(Limits::default(), &[("base", &[("t.jsonc", text)])]);
    let (errors, elapsed) = timed(|| failure(blob_or_tech().build(&vfs)));
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    assert_eq!(codes(&errors), ["content.invalid_value"]);
    assert!(
        errors[0].message.len() < 1_000,
        "the message must not echo the value"
    );
}

#[test]
fn long_unknown_ids_in_operations_get_no_comparison_work() {
    // 20 000 `patch` operations on unknown ids against a kind with 5 000 ids.
    let defs: Vec<String> = (0..5_000)
        .map(|index| {
            format!(r#"{{"kind":"technology","id":"tech_{index:05}","data":{{"label":"tech.t","cost":1}}}}"#)
        })
        .collect();
    let ops: Vec<String> = (0..20_000)
        .map(|index| {
            format!(r#"{{"op":"patch","kind":"technology","id":"tech_x{index:05}","patch":{{"cost":2}}}}"#)
        })
        .collect();
    let text = format!(
        r#"{{"definitions":[{}]}}"#,
        defs.into_iter().chain(ops).collect::<Vec<_>>().join(",")
    );
    let vfs = vfs_with(roomy(), &[("base", &[("t.jsonc", text)])]);
    let (error, elapsed) = timed(|| blob_or_tech().build(&vfs).unwrap_err());
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    assert_eq!(error.diagnostics().error_count(), 20_000);
    assert!(error.diagnostics().suggestion_work() <= Limits::default().max_suggestion_work);
}

fn blob_or_tech() -> ContentCompiler {
    compiler()
}

#[test]
fn a_full_diagnostic_list_still_shows_the_errors() {
    // 300 conflicts (warnings) and one error: the error must be visible.
    let count = 300;
    let defs: Vec<String> = (0..count)
        .map(|index| {
            format!(r#"{{"kind":"country","id":"c{index:03}","data":{{"name":"C","start_treasury":1}}}}"#)
        })
        .collect();
    let replace = |name: &str| -> String {
        let ops: Vec<String> = (0..count)
            .map(|index| {
                format!(
                    r#"{{"op":"replace","kind":"country","id":"c{index:03}","data":{{"name":"{name}","start_treasury":1}}}}"#
                )
            })
            .collect();
        format!(r#"{{"definitions":[{}]}}"#, ops.join(","))
    };
    let broken =
        r#"{"definitions":[{"kind":"country","id":"broken","data":{"start_treasury":1}}]}"#;
    let base = format!(r#"{{"definitions":[{}]}}"#, defs.join(","));
    let vfs = vfs_with(
        Limits::default(),
        &[
            (
                "base",
                &[("a.jsonc", base), ("z.jsonc", broken.to_string())],
            ),
            ("mod_a", &[("r.jsonc", replace("A"))]),
            ("mod_b", &[("r.jsonc", replace("B"))]),
        ],
    );
    let error = compiler().build(&vfs).unwrap_err();
    let diagnostics = error.diagnostics();
    assert_eq!(diagnostics.error_count(), 1);
    assert_eq!(diagnostics.len(), 200);
    assert_eq!(
        diagnostics.errors().count(),
        1,
        "the error replaced a warning"
    );
    assert_eq!(
        diagnostics.errors().next().unwrap().code.as_str(),
        "content.missing_field"
    );
}

// --- second review round: quadratic paths found by measurement ---------------

fn one_line_definitions(count: usize, prefix: &str) -> String {
    let defs: Vec<String> = (0..count)
        .map(|index| format!(r#"{{"kind":"blob","id":"d{index}","data":{{}}}}"#))
        .collect();
    format!(r#"{prefix}{{"definitions":[{}]}}"#, defs.join(","))
}

#[test]
fn a_minified_file_with_many_definitions_loads_in_near_linear_time() {
    // 100 000 definitions on ONE line (4 MB, under the file ceiling). Counting a
    // column from the start of the line for every definition is ~5e9 steps.
    for prefix in ["", "/* é, 漢, 𝄞 */"] {
        let text = one_line_definitions(100_000, prefix);
        assert!(text.len() < 4 * 1024 * 1024);
        let vfs = vfs_with(Limits::default(), &[("base", &[("one.jsonc", text)])]);
        let (build, elapsed) = timed(|| must_build(blob_compiler().build(&vfs)));
        assert!(elapsed < BUDGET, "prefix {prefix:?} took {elapsed:?}");
        assert_eq!(build.db.kind("blob").unwrap().len(), 100_000);
        // The positions are still right on that single line.
        let origin = build
            .db
            .kind("blob")
            .unwrap()
            .by_id("d99999")
            .unwrap()
            .origin()
            .unwrap();
        assert_eq!(origin.line, 1);
        let text = one_line_definitions(100_000, prefix);
        let expected = text.find(r#""d99999""#).unwrap();
        let columns = text[..expected].chars().count() as u32 + 1;
        assert_eq!(origin.column, columns);
    }
}

#[test]
fn a_minified_definition_with_very_many_aliases_loads_in_near_linear_time() {
    // Every alias gets a position. 400 000 of them on one line (3 MB): counting
    // each column from the start of the line is ~6e11 character reads.
    let letters = |mut index: usize| -> String {
        (0..4)
            .map(|_| {
                let letter = char::from(b'a' + (index % 26) as u8);
                index /= 26;
                letter
            })
            .collect()
    };
    let aliases: Vec<String> = (0..400_000)
        .map(|index| format!(r#""{}""#, letters(index)))
        .collect();
    let text = format!(
        r#"{{"definitions":[{{"kind":"blob","id":"x","aliases":[{}],"data":{{}}}}]}}"#,
        aliases.join(",")
    );
    let vfs = vfs_with(Limits::default(), &[("base", &[("one.jsonc", text)])]);
    let (build, elapsed) = timed(|| must_build(blob_compiler().build(&vfs)));
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    assert_eq!(
        build
            .db
            .kind("blob")
            .unwrap()
            .by_id("x")
            .unwrap()
            .aliases()
            .len(),
        400_000
    );
}

#[test]
fn patch_floods_at_one_path_do_not_rescan_its_old_descendants() {
    // One patch records 60 000 changed paths under `/a`; then 20 000 patches
    // replace `/a` wholesale. Walking all 60 000 recorded paths for each of them
    // (and never forgetting them) is 1.2e9 steps.
    let base = r#"{"definitions":[{"kind":"blob","id":"big","data":{"a":{}}}]}"#.to_string();
    let wide = blob_file(
        "patch",
        "patch",
        std::iter::once(format!(
            r#""a":{{{}}}"#,
            keys(60_000, "0").collect::<Vec<_>>().join(",")
        )),
    );
    let flood: Vec<String> = (0..20_000)
        .map(|_| r#"{"op":"patch","kind":"blob","id":"big","patch":{"a":{"$set":1}}}"#.to_string())
        .collect();
    let flood = format!(r#"{{"definitions":[{}]}}"#, flood.join(","));
    let vfs = vfs_with(
        roomy(),
        &[
            ("base", &[("b.jsonc", base)]),
            ("mod", &[("1.jsonc", wide), ("2.jsonc", flood)]),
        ],
    );
    let (build, elapsed) = timed(|| must_build(blob_compiler().build(&vfs)));
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    assert_eq!(
        build.db.kind("blob").unwrap().by_id("big").unwrap().data()["a"],
        json!(1)
    );
}

#[test]
fn remove_where_with_a_huge_criterion_value_costs_per_element_not_per_byte() {
    // 20 000 elements and one 100 000-element criterion value: copying the
    // criterion for every element is 2e9 value copies.
    let elements: Vec<String> = (0..20_000).map(|_| r#"{"k":0}"#.to_string()).collect();
    let base = format!(
        r#"{{"definitions":[{{"kind":"blob","id":"big","data":{{"l":[{}]}}}}]}}"#,
        elements.join(",")
    );
    let criterion: Vec<String> = (0..100_000).map(|n| n.to_string()).collect();
    let patch = format!(
        r#"{{"definitions":[{{"op":"patch","kind":"blob","id":"big","patch":{{"l":{{"$remove_where":{{"k":[{}]}}}}}}}}]}}"#,
        criterion.join(",")
    );
    let vfs = vfs_with(
        roomy(),
        &[
            ("base", &[("b.jsonc", base)]),
            ("mod", &[("p.jsonc", patch)]),
        ],
    );
    let (build, elapsed) = timed(|| must_build(blob_compiler().build(&vfs)));
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    // Nothing matched (`0` is not that array); nothing was removed.
    let data = build.db.kind("blob").unwrap().by_id("big").unwrap().data();
    assert_eq!(data["l"].as_array().unwrap().len(), 20_000);
}

#[test]
fn remove_where_compares_structurally_and_is_charged_per_node() {
    let list = |element: &str, count: usize| {
        let items: Vec<String> = (0..count).map(|_| element.to_string()).collect();
        format!(
            r#"{{"definitions":[{{"kind":"blob","id":"big","data":{{"l":[{}]}}}}]}}"#,
            items.join(",")
        )
    };
    let patch = |criterion: &str| {
        format!(
            r#"{{"definitions":[{{"op":"patch","kind":"blob","id":"big","patch":{{"l":{{"$remove_where":{criterion}}}}}}}]}}"#
        )
    };
    let build_with = |limits: Limits, element: &str, count: usize, criterion: &str| {
        let vfs = vfs_with(
            limits,
            &[
                ("base", &[("b.jsonc", list(element, count))]),
                ("mod", &[("p.jsonc", patch(criterion))]),
            ],
        );
        blob_compiler().build(&vfs)
    };
    // Nested arrays and objects match regardless of key order.
    let built = must_build(build_with(
        Limits::default(),
        r#"{"k":[1,{"a":1,"b":[2]}],"z":9}"#,
        3,
        r#"{"k":[1,{"b":[2],"a":1}]}"#,
    ));
    assert_eq!(
        built.db.kind("blob").unwrap().by_id("big").unwrap().data()["l"],
        json!([])
    );
    // A scalar or array argument compares whole elements.
    let built = must_build(build_with(Limits::default(), "[1,2]", 2, "[1,2]"));
    assert_eq!(
        built.db.kind("blob").unwrap().by_id("big").unwrap().data()["l"],
        json!([])
    );
    let built = must_build(build_with(Limits::default(), "[1,2]", 2, "[1,3]"));
    assert_eq!(
        built.db.kind("blob").unwrap().by_id("big").unwrap().data()["l"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Matching 2 000 elements of 100 values each visits 200 000 nodes; with the
    // ceiling at 50 000 units the patch fails instead of running on.
    let element = format!(
        r#"{{"k":[{}]}}"#,
        (0..100)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",")
    );
    let criterion = format!(
        r#"{{"k":[{}]}}"#,
        (0..100)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",")
    );
    let tight = Limits {
        max_patch_work: 50_000,
        ..Limits::default()
    };
    let errors = failure(build_with(tight, &element, 2_000, &criterion));
    assert_eq!(codes(&errors)[0], "content.limit");
    assert!(build_with(Limits::default(), &element, 2_000, &criterion).is_ok());
}

#[test]
fn a_flood_of_alias_conflicts_does_not_search_the_definitions_for_each() {
    // 40 000 definitions, each with an alias equal to the LAST definition's id.
    let defs: Vec<String> = (0..40_000)
        .map(|index| {
            format!(r#"{{"kind":"blob","id":"t{index}","aliases":["t39999"],"data":{{}}}}"#)
        })
        .collect();
    let text = format!(r#"{{"definitions":[{}]}}"#, defs.join(",\n"));
    let vfs = vfs_with(Limits::default(), &[("base", &[("a.jsonc", text)])]);
    let (error, elapsed) = timed(|| blob_compiler().build(&vfs).unwrap_err());
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    assert_eq!(error.diagnostics().error_count(), 39_999);
}

#[test]
fn a_graph_with_a_back_edge_per_node_does_not_copy_a_long_cycle_per_edge() {
    // t_i requires t_(i+1) and t_0: 20 000 cycles of length up to 20 000. Building
    // each one is 2e8 label copies; only the diagnostics that are kept are built.
    let count = 20_000;
    let defs: Vec<String> = (0..count)
        .map(|index| {
            let next = if index + 1 < count { format!(r#""t{}","#, index + 1) } else { String::new() };
            format!(
                r#"{{"kind":"technology","id":"t{index}","data":{{"label":"tech.t","cost":1,"requires":[{next}"t0"]}}}}"#
            )
        })
        .collect();
    let text = format!(r#"{{"definitions":[{}]}}"#, defs.join(",\n"));
    let vfs = vfs_with(Limits::default(), &[("base", &[("t.jsonc", text)])]);
    let (error, elapsed) = timed(|| compiler().build(&vfs).unwrap_err());
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    // One back edge per node but the first (which refers to itself too).
    assert_eq!(error.diagnostics().error_count(), count);
    // Long cycles are summarised in their message.
    let longest = error
        .diagnostics()
        .errors()
        .map(|d| d.message.len())
        .max()
        .unwrap();
    assert!(longest < 400, "{longest}");
}

#[test]
fn many_directories_in_an_in_memory_layer_list_in_linear_time() {
    let mut source = MemorySource::new();
    for index in 0..20_000 {
        source
            .insert_file(&format!("d{index}/c.jsonc"), r#"{"definitions":[]}"#)
            .unwrap();
    }
    let mut vfs = Vfs::with_limits(Limits {
        max_files_per_layer: 100_000,
        ..Limits::default()
    });
    vfs.add_layer("base", source).unwrap();
    let (build, elapsed) = timed(|| must_build(blob_compiler().build(&vfs)));
    assert!(elapsed < BUDGET, "took {elapsed:?}");
    assert!(build.warnings.is_empty());
}

#[test]
fn keys_paths_and_retained_annotations_are_bounded() {
    let build_text = |limits: Limits, text: String| {
        let vfs = vfs_with(limits, &[("base", &[("p.jsonc", text)])]);
        blob_compiler().build(&vfs)
    };
    // A key longer than the ceiling.
    let long_key = format!(
        r#"{{"definitions":[{{"kind":"blob","id":"x","data":{{"{}":1}}}}]}}"#,
        "k".repeat(300)
    );
    let errors = failure(build_text(Limits::default(), long_key));
    assert_eq!(codes(&errors), ["content.limit"]);
    assert!(errors[0].message.contains("key is longer than 256"));

    // A value whose JSON pointer would be longer than the ceiling.
    let mut data = "1".to_string();
    for _ in 0..30 {
        data = format!(r#"{{"{}":{data}}}"#, "n".repeat(40));
    }
    let deep = format!(r#"{{"definitions":[{{"kind":"blob","id":"x","data":{data}}}]}}"#);
    let errors = failure(build_text(Limits::default(), deep));
    assert_eq!(codes(&errors), ["content.limit"]);
    assert!(errors[0].message.contains("path longer than 1024"));

    // References, expressions and keys retain pointers; the total is bounded.
    let requires: Vec<String> = (0..200).map(|_| r#""t""#.to_string()).collect();
    let text = format!(
        r#"{{"definitions":[{{"kind":"technology","id":"t","data":{{"label":"tech.t","cost":1,"requires":[{}]}}}}]}}"#,
        requires.join(",")
    );
    let tight = Limits {
        max_annotation_bytes: 4_000,
        ..Limits::default()
    };
    let vfs = vfs_with(tight, &[("base", &[("t.jsonc", text.clone())])]);
    let errors = failure(compiler().build(&vfs));
    assert_eq!(codes(&errors)[0], "content.limit");
    assert!(errors[0].message.contains("take more than 4000 bytes"));
}

#[test]
fn an_enormous_number_literal_is_not_a_stall() {
    let digits = "9".repeat(3 * 1024 * 1024);
    let text = format!(r#"{{"definitions":[{{"kind":"blob","id":"x","data":{{"n":{digits}}}}}]}}"#);
    let vfs = vfs_with(Limits::default(), &[("base", &[("n.jsonc", text)])]);
    let (_, elapsed) = timed(|| blob_compiler().build(&vfs));
    assert!(elapsed < BUDGET, "took {elapsed:?}");
}
