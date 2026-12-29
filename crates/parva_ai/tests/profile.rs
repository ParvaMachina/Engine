//! What the content build and the compiler refuse in a profile.

mod common;

use common::{PROFILES, VOCABULARY, build_content, schema};
use parva_ai::{
    ActionKind, Confirm, PROFILE_KIND, ProfileError, Profiles, Vocabulary, register_profiles,
};
use parva_content::{Diagnostic, KindRegistry};

/// `(file, line, column)` and the code of every error of `text`.
fn errors(text: &str) -> Vec<(String, &'static str)> {
    let error = build_content(text).expect_err("the content should be refused");
    error
        .diagnostics()
        .errors()
        .map(|diagnostic: &Diagnostic| {
            let at = diagnostic.location.as_ref().expect("a location");
            (at.to_string(), diagnostic.code.as_str())
        })
        .collect()
}

/// `base/profiles.jsonc:line:column` of the first occurrence of `needle`.
fn position(text: &str, needle: &str) -> String {
    let head = &text[..text.find(needle).unwrap()];
    let line = head.matches('\n').count() + 1;
    let column = head.len() - head.rfind('\n').map_or(0, |index| index + 1) + 1;
    format!("base/profiles.jsonc:{line}:{column}")
}

#[test]
fn profiles_compile() {
    let build = build_content(PROFILES).unwrap();
    let profiles = Profiles::compile(&build.db, &VOCABULARY, &schema()).unwrap();
    assert_eq!(profiles.len(), 2);
    let diligent = profiles.get(0).unwrap();
    assert_eq!(diligent.id(), "diligent");
    assert!(diligent.has_goal(0) && diligent.has_action(1) && !diligent.has_action(2));
    let sleepy = profiles.get(1).unwrap();
    assert_eq!(sleepy.limits().orders, 1);
    // What a profile does not set is left to the game.
    assert_eq!(sleepy.limits().candidates, u32::MAX);
    assert!(profiles.get(2).is_none());
}

#[test]
fn a_broken_score_is_refused_at_its_file_line_and_column() {
    // A syntax error: the expression ends after `+`.
    let text = PROFILES.replace("sense.dryness + 10", "sense.dryness +");
    let found = errors(&text);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1, "rules.syntax");
    let line = position(&text, "\"water\"");
    let line = &line[..line.rfind(':').unwrap()];
    assert!(found[0].0.starts_with(line), "{found:?}, expected {line}");

    // A type error, at the offending operand.
    let text = PROFILES.replace("sense.dryness + 10", "sense.dryness + true");
    let found = errors(&text);
    assert_eq!(found, [(position(&text, "true"), "rules.type")]);

    // A column nothing has.
    let text = PROFILES.replace("\"100 - bed.moisture\"", "\"100 - bed.damp\"");
    assert!(
        errors(&text)
            .iter()
            .all(|(at, code)| *code == "rules.unknown_field" && at.contains(".jsonc:"))
    );
}

#[test]
fn an_unknown_action_and_more_orders_than_a_row_may_give_are_refused_where_they_are() {
    let text = PROFILES.replacen("\"fetch\"", "\"fecth\"", 1);
    assert_eq!(
        errors(&text),
        [(position(&text, "\"fecth\""), "content.unknown_field")]
    );
    let text = PROFILES.replace("\"orders\": 1", "\"orders\": 17");
    assert_eq!(
        errors(&text),
        [(position(&text, "17"), "content.invalid_value")]
    );
}

#[test]
fn every_scope_nothing_is_bound_to_is_refused_with_its_definition() {
    // `fetch` has no target: there is no bed to read. In both profiles.
    let text = PROFILES
        .replace("\"score\": \"20\"", "\"score\": \"bed.moisture\"")
        .replace("\"score\": \"1\"", "\"score\": \"bed.moisture\"");
    let build = build_content(&text).unwrap();
    let error = Profiles::compile(&build.db, &VOCABULARY, &schema()).unwrap_err();
    let ProfileError::Definitions(faults) = &error else {
        panic!("{error}");
    };
    let ids: Vec<&str> = faults.iter().map(|fault| fault.id.as_str()).collect();
    assert_eq!(ids, ["diligent", "sleepy"]);
    for fault in faults {
        assert!(fault.message.contains("/actions/fetch/score"), "{error}");
        assert!(fault.location.is_some());
    }
    assert_eq!(error.to_string().lines().count(), 2);
    assert!(
        error
            .to_string()
            .lines()
            .all(|line| line.starts_with("base/profiles.jsonc:")),
        "{error}"
    );
}

#[test]
fn a_vocabulary_that_does_not_fit_is_refused() {
    const TWICE: Vocabulary = Vocabulary {
        notes: &["water"],
        ..VOCABULARY
    };
    let error = register_profiles(KindRegistry::new(), &TWICE).unwrap_err();
    assert!(error.to_string().contains("declared twice"), "{error}");

    const NO_SCOPE: Vocabulary = Vocabulary {
        actions: &[ActionKind {
            name: "water",
            target: Some("meadow"),
            confirm: Confirm::Never,
        }],
        ..VOCABULARY
    };
    let build = build_content(PROFILES).unwrap();
    let error = Profiles::compile(&build.db, &NO_SCOPE, &schema()).unwrap_err();
    assert!(error.to_string().contains("no scope `meadow`"), "{error}");

    // Content built without the profile kind.
    let mut vfs = parva_content::Vfs::new();
    vfs.add_layer("base", parva_content::MemorySource::new())
        .unwrap();
    let empty = parva_content::ContentCompiler::new(KindRegistry::new(), schema())
        .unwrap()
        .build(&vfs)
        .unwrap();
    let error = Profiles::compile(&empty.db, &VOCABULARY, &schema()).unwrap_err();
    assert!(error.to_string().contains(PROFILE_KIND), "{error}");
}
