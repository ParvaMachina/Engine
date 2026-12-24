//! Events and recurring actions as content: the kinds, chains, references,
//! diagnostics and ceilings.

mod common;

use common::{at, codes, failure, file, mem_vfs, pos, rules_schema};
use parva_content::{
    Build, ContentCompiler, ContentDiff, ContentError, DefRef, EventContent, EventKinds,
    KindRegistry, RecurringContent, SchemaError, Vfs,
};
use parva_rules::event::EventSet;
use serde_json::json;

fn event_kinds() -> KindRegistry {
    KindRegistry::new()
        .register::<EventContent>("event")
        .unwrap()
        .register::<RecurringContent>("recurring_action")
        .unwrap()
}

fn compiler() -> ContentCompiler {
    ContentCompiler::new(event_kinds(), rules_schema())
        .unwrap()
        .with_events(EventKinds::default())
        .unwrap()
}

fn build(vfs: &Vfs) -> Result<Build, ContentError> {
    compiler().build(vfs)
}

fn event(id: &str, data: &str) -> String {
    format!(r#"    {{ "kind": "event", "id": "{id}", "data": {data} }}"#)
}

fn recurring(id: &str, data: &str) -> String {
    format!(r#"    {{ "kind": "recurring_action", "id": "{id}", "data": {data} }}"#)
}

fn base_only(text: &str) -> Vfs {
    mem_vfs(&[("base", &[("events.jsonc", text)])])
}

fn set_of(build: &Build) -> &EventSet {
    build.db.events().expect("events were compiled")
}

/// Three events that start each other: `drought` -> `famine` -> `unrest`.
/// `unrest` is written first, so the order of the file is not the order of the
/// chain.
fn chain_file() -> String {
    file(&[
        &event(
            "unrest",
            r#"{ "scope": "actor", "triggered_only": true,
                 "immediate": [{ "op": "add", "target": "actor.stability", "value": "-10" }] }"#,
        ),
        &event(
            "drought",
            r#"{ "title": "event.drought.title", "scope": "actor",
                 "trigger": "actor.treasury < 0", "mtth": "360",
                 "immediate": [
                   { "op": "add", "target": "actor.stability", "value": "-2" },
                   { "op": "trigger_event", "id": "famine", "delay_days": 10 }
                 ] }"#,
        ),
        &event(
            "famine",
            r#"{ "scope": "actor", "triggered_only": true,
                 "immediate": [
                   { "op": "trigger_event", "id": "unrest", "delay_days": 20 }
                 ] }"#,
        ),
    ])
}

#[test]
fn a_three_link_chain_compiles_and_indices_follow_the_content_ids() {
    let build = build(&base_only(&chain_file())).unwrap();
    let set = set_of(&build);
    let table = build.db.kind("event").unwrap();

    assert_eq!(set.events().len(), 3);
    for id in ["unrest", "drought", "famine"] {
        let index = table.index_of(id).unwrap();
        assert_eq!(set.index_of(id), Some(index), "{id}");
        let def = set.get(index).unwrap();
        assert_eq!(def.id(), id);
        assert_eq!(def.index(), index);
    }
    // Definition order, not chain order.
    assert_eq!(set.get(0).unwrap().id(), "unrest");

    let drought = set.get(set.index_of("drought").unwrap()).unwrap();
    let started = drought.immediate().triggered_events();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].id, "famine");
    assert_eq!(started[0].delay_days, 10);
    let famine = set.get(set.index_of("famine").unwrap()).unwrap();
    assert_eq!(famine.immediate().triggered_events()[0].id, "unrest");
    assert!(famine.is_triggered_only());
    assert!(!drought.is_triggered_only());
}

#[test]
fn a_chain_target_is_a_resolved_reference() {
    let build = build(&base_only(&chain_file())).unwrap();
    let table = build.db.kind("event").unwrap();
    let drought = table.by_id("drought").unwrap();
    let target = drought.reference("/immediate/1/id").unwrap();
    assert_eq!(
        target,
        DefRef {
            kind: 0,
            index: table.index_of("famine").unwrap()
        }
    );
    assert_eq!(build.db.definition(target).unwrap().id(), "famine");
    // The effect list is still compiled as an effect list.
    assert!(drought.effects("/immediate").is_some());
}

#[test]
fn without_events_the_content_and_its_fingerprint_are_the_same() {
    // Events without chains: those build with or without the event compiler.
    let vfs = base_only(&file(&[
        &event("drought", r#"{ "scope": "actor", "mtth": "360" }"#),
        &event("famine", r#"{ "scope": "actor", "triggered_only": true }"#),
    ]));
    let with = compiler().build(&vfs).unwrap();
    let without = ContentCompiler::new(event_kinds(), rules_schema())
        .unwrap()
        .build(&vfs)
        .unwrap();
    assert!(without.db.events().is_none());
    assert_eq!(with.db.fingerprint(), without.db.fingerprint());
    assert_eq!(
        with.db.source_fingerprint(),
        without.db.source_fingerprint()
    );
}

#[test]
fn a_cached_build_compiles_the_same_events() {
    let vfs = base_only(&chain_file());
    let store = parva_content::MemoryStore::new();
    let compiler = compiler();
    let first = compiler.build_cached(&vfs, &store).unwrap();
    let second = compiler.build_cached(&vfs, &store).unwrap();
    assert!(!first.from_cache);
    assert!(second.from_cache);
    assert_eq!(
        set_of(&first).events().len(),
        set_of(&second).events().len()
    );
    assert_eq!(first.db.fingerprint(), second.db.fingerprint());
}

#[test]
fn an_unknown_chain_target_is_positioned_at_its_id() {
    let text = file(&[
        &event(
            "drought",
            r#"{ "scope": "actor",
             "immediate": [{ "op": "trigger_event", "id": "famien" }] }"#,
        ),
        &event("famine", r#"{ "scope": "actor" }"#),
    ]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.unresolved_ref"]);
    let (file, line, column) = at(&errors[0]);
    assert_eq!(file, "base/events.jsonc");
    assert_eq!((line, column), pos(&text, "\"famien\""));
    assert!(
        errors[0].help.as_deref().unwrap_or("").contains("famine"),
        "{:?}",
        errors[0].help
    );
}

#[test]
fn had_event_of_an_unknown_event_is_a_diagnostic_at_the_trigger() {
    let text = file(&[
        &event(
            "drought",
            r#"{ "scope": "actor", "trigger": "not had_event(\"famien\", 30)" }"#,
        ),
        &event("famine", r#"{ "scope": "actor" }"#),
    ]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.unknown_event"]);
    let (_, line, _) = at(&errors[0]);
    assert_eq!(line, pos(&text, "\"trigger\"").0);
    assert!(errors[0].help.as_deref().unwrap_or("").contains("famine"));
}

#[test]
fn had_event_of_a_known_event_compiles() {
    let text = file(&[
        &event("famine", r#"{ "scope": "actor" }"#),
        &event(
            "relief",
            r#"{ "scope": "actor", "trigger": "had_event(\"famine\", 30)", "chance": "0.5" }"#,
        ),
    ]);
    let build = build(&base_only(&text)).unwrap();
    assert_eq!(set_of(&build).events().len(), 2);
}

#[test]
fn an_event_with_options_compiles() {
    let text = file(&[&event(
        "famine",
        r#"{ "title": "event.famine.title", "description": "event.famine.text",
             "scope": "actor",
             "trigger": { "all": ["actor.treasury < 0", { "not": "actor.is_player" }] },
             "once": true, "cooldown_days": 90, "choice_timeout_days": 20,
             "options": [
               { "id": "ration", "label": "event.famine.ration",
                 "effects": [{ "op": "add", "target": "actor.treasury", "value": "-50" }],
                 "ai_weight": "actor.stability" },
               { "id": "ignore", "label": "event.famine.ignore",
                 "trigger": "actor.stability > 10" }
             ],
             "default_option": "ignore" }"#,
    )]);
    let build = build(&base_only(&text)).unwrap();
    let set = set_of(&build);
    let famine = set.get(0).unwrap();
    assert_eq!(
        famine.options().iter().map(|o| o.id()).collect::<Vec<_>>(),
        ["ration", "ignore"]
    );
    assert_eq!(famine.options()[0].effects().write_set().len(), 1);
    // The text keys of the event are collected for the localisation tables.
    let keys = build.db.text_key_names();
    for key in [
        "event.famine.title",
        "event.famine.text",
        "event.famine.ration",
        "event.famine.ignore",
    ] {
        assert!(keys.contains(&key), "{key} in {keys:?}");
    }
}

#[test]
fn every_trigger_form_compiles() {
    let text = file(&[&event(
        "census",
        r#"{ "scope": "actor",
             "trigger": { "any": [
               { "all": ["actor.treasury > 0", "actor.stability > 5"] },
               { "switch": { "scope": "actor", "from": "province.owner",
                             "then": "actor.stability > 0" } },
               { "scan": { "scope": "province", "filter": "province.coastal",
                           "quantifier": { "at_least": 2 },
                           "then": "province.population > 100" } },
               { "scan": { "scope": "province", "quantifier": "all",
                           "then": "province.coastal" } },
               { "not": "actor.is_player" }
             ] } }"#,
    )]);
    let build = build(&base_only(&text)).unwrap();
    assert_eq!(set_of(&build).events().len(), 1);
    assert!(
        set_of(&build).read_tables().contains("province"),
        "the scans read the province table"
    );
}

#[test]
fn a_switch_to_a_row_of_the_wrong_table_is_reported_at_its_from() {
    let text = file(&[&event(
        "census",
        r#"{ "scope": "actor",
             "trigger": { "switch": { "scope": "province", "from": "province.owner",
                                      "then": "true" } } }"#,
    )]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["rules.type"]);
    assert_eq!(at(&errors[0]).1, pos(&text, "\"from\"").0);
}

#[test]
fn a_switch_to_an_unknown_scope_is_reported_at_the_trigger() {
    let text = file(&[&event(
        "census",
        r#"{ "scope": "actor",
             "trigger": { "switch": { "scope": "nowhere", "from": "actor",
                                      "then": "true" } } }"#,
    )]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["rules.unknown_scope"]);
    let (_, line, _) = at(&errors[0]);
    assert_eq!(line, pos(&text, "\"scope\": \"nowhere\"").0);
}

#[test]
fn an_error_inside_a_nested_then_is_reported_at_the_inner_field() {
    let text = file(&[&event(
        "census",
        r#"{ "scope": "actor",
             "trigger": { "switch": { "scope": "actor", "from": "actor",
               "then": { "all": [
                 "true",
                 { "scan": { "scope": "province", "filter": "province.nonsense",
                             "then": "true" } }
               ] } } } }"#,
    )]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].code.as_str().starts_with("rules."));
    // The filter is an annotated expression: it is positioned inside its literal.
    let (_, line, column) = at(&errors[0]);
    let (want_line, want_column) = pos(&text, "\"province.nonsense\"");
    assert_eq!(line, want_line);
    assert!(column >= want_column, "{column} >= {want_column}");
    assert!(
        errors[0]
            .help
            .as_deref()
            .unwrap_or("")
            .contains("province.nonsense")
    );

    // The structural errors of the rules (a switch to the wrong table) come from
    // `compile_events`: they must land on the same inner field.
    let text = file(&[&event(
        "census",
        r#"{ "scope": "actor",
             "trigger": { "switch": { "scope": "actor", "from": "actor",
               "then": { "switch": { "scope": "province", "from": "province.owner",
                                     "then": "true" } } } } }"#,
    )]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["rules.type"]);
    let (_, line, column) = at(&errors[0]);
    let (want_line, want_column) = pos(&text, "\"province.owner\"");
    assert_eq!(line, want_line);
    assert!(column >= want_column, "{column} >= {want_column}");
    assert!(
        errors[0]
            .help
            .as_deref()
            .unwrap_or("")
            .contains("province.owner"),
        "{:?}",
        errors[0].help
    );
}

#[test]
fn a_misspelt_trigger_block_is_a_schema_error() {
    for trigger in [
        r#"{ "alll": ["true"] }"#,
        r#"{ "all": ["true"], "extra": 1 }"#,
        r#"{ "scan": { "scope": "province" } }"#,
        r#"{ "switch": { "scope": "actor", "from": "actor" }, "then": "true" }"#,
        "7",
    ] {
        let text = file(&[&event(
            "census",
            &format!(r#"{{ "scope": "actor", "trigger": {trigger} }}"#),
        )]);
        let errors = failure(build(&base_only(&text)));
        assert!(!errors.is_empty(), "{trigger}");
        for error in &errors {
            assert!(error.code.as_str().starts_with("content."), "{error}");
            at(error);
        }
    }
}

#[test]
fn option_mistakes_have_their_own_code() {
    let duplicate = file(&[&event(
        "famine",
        r#"{ "scope": "actor",
             "options": [{ "id": "a" }, { "id": "b" }, { "id": "a" }] }"#,
    )]);
    let errors = failure(build(&base_only(&duplicate)));
    assert_eq!(codes(&errors), ["content.event_option"]);
    assert_eq!(at(&errors[0]).1, pos(&duplicate, "\"id\": \"a\" }]").0);

    let unknown_default = file(&[&event(
        "famine",
        r#"{ "scope": "actor", "options": [{ "id": "a" }], "default_option": "z" }"#,
    )]);
    let errors = failure(build(&base_only(&unknown_default)));
    assert_eq!(codes(&errors), ["content.event_option"]);
    assert_eq!(
        (at(&errors[0]).1, at(&errors[0]).2),
        pos(&unknown_default, "\"z\"")
    );
}

#[test]
fn timing_mistakes_have_their_own_code() {
    let both = file(&[&event(
        "famine",
        r#"{ "scope": "actor", "chance": "0.1", "mtth": "30" }"#,
    )]);
    let errors = failure(build(&base_only(&both)));
    assert_eq!(codes(&errors), ["content.event_timing"]);

    let chained_with_chance = file(&[&event(
        "famine",
        r#"{ "scope": "actor", "triggered_only": true, "chance": "0.1" }"#,
    )]);
    let errors = failure(build(&base_only(&chained_with_chance)));
    assert_eq!(codes(&errors), ["content.event_timing"]);
    assert_eq!(
        (at(&errors[0]).1, at(&errors[0]).2),
        pos(&chained_with_chance, "\"0.1\"")
    );
}

#[test]
fn an_unknown_scope_is_reported_at_the_scope_field() {
    let text = file(&[&event("famine", r#"{ "scope": "planet" }"#)]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.event_scope"]);
    assert_eq!(
        (at(&errors[0]).1, at(&errors[0]).2),
        pos(&text, "\"planet\"")
    );
}

#[test]
fn a_chain_into_another_table_is_reported_at_the_chain() {
    let text = file(&[
        &event(
            "storm",
            r#"{ "scope": "province", "triggered_only": true }"#,
        ),
        &event(
            "drought",
            r#"{ "scope": "actor",
                 "immediate": [{ "op": "trigger_event", "id": "storm" }] }"#,
        ),
    ]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.event_scope"]);
    assert_eq!(
        (at(&errors[0]).1, at(&errors[0]).2),
        pos(&text, "\"storm\" }]")
    );

    // With a scope expression that gives a province row it compiles.
    let fixed = text.replace(
        r#""id": "storm" }"#,
        r#""id": "storm", "scope": "province" }"#,
    );
    build(&base_only(&fixed)).unwrap();
}

#[test]
fn events_that_start_each_other_without_delay_are_refused() {
    let text = file(&[
        &event(
            "ping",
            r#"{ "scope": "actor",
                 "immediate": [{ "op": "trigger_event", "id": "pong" }] }"#,
        ),
        &event(
            "pong",
            r#"{ "scope": "actor",
                 "immediate": [{ "op": "trigger_event", "id": "ping" }] }"#,
        ),
    ]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.event_loop"]);
    assert!(errors[0].message.contains("ping"), "{}", errors[0].message);

    let delayed = text.replace(r#""id": "ping" }"#, r#""id": "ping", "delay_days": 5 }"#);
    build(&base_only(&delayed)).unwrap();
}

#[test]
fn a_broken_effect_in_an_option_points_at_the_expression() {
    let text = file(&[&event(
        "famine",
        r#"{ "scope": "actor",
             "options": [{ "id": "a",
               "effects": [{ "op": "add", "target": "actor.treasury", "value": "nonsense +" }] }] }"#,
    )]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].code.as_str().starts_with("rules."));
    assert_eq!(at(&errors[0]).1, pos(&text, "\"nonsense +\"").0);
}

#[test]
fn recurring_actions_compile() {
    let text = file(&[
        &event("famine", r#"{ "scope": "actor" }"#),
        &recurring(
            "tithe",
            r#"{ "scope": "actor", "every_days": 30, "offset_days": 5,
                 "trigger": "actor.treasury > 0",
                 "effects": [
                   { "op": "add", "target": "actor.treasury", "value": "1" },
                   { "op": "trigger_event", "id": "famine", "delay_days": 1 }
                 ] }"#,
        ),
    ]);
    let build = build(&base_only(&text)).unwrap();
    let set = set_of(&build);
    assert_eq!(set.recurring().len(), 1);
    let tithe = &set.recurring()[0];
    assert_eq!(tithe.id(), "tithe");
    assert!(tithe.due(35));
    assert!(!tithe.due(36));
    let reference = build
        .db
        .kind("recurring_action")
        .unwrap()
        .by_id("tithe")
        .unwrap()
        .reference("/effects/1/id")
        .unwrap();
    assert_eq!(build.db.definition(reference).unwrap().id(), "famine");
}

#[test]
fn a_recurring_offset_must_be_below_its_period() {
    let text = file(&[&recurring(
        "tithe",
        r#"{ "scope": "actor", "every_days": 30, "offset_days": 30 }"#,
    )]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.event_timing"]);
    assert_eq!(at(&errors[0]).1, pos(&text, "\"every_days\"").0);
}

#[test]
fn an_event_and_a_recurring_action_may_share_an_id() {
    let text = file(&[
        &event("same", r#"{ "scope": "actor" }"#),
        &recurring(
            "same",
            r#"{ "scope": "actor", "every_days": 10, "offset_days": 10 }"#,
        ),
    ]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.event_timing"]);
    assert_eq!(
        errors[0].message.split(':').next().unwrap(),
        "recurring_action/same"
    );
}

#[test]
fn a_mod_layer_can_patch_an_event() {
    let base = file(&[&event(
        "famine",
        r#"{ "scope": "actor", "mtth": "360", "delay_days": 3,
             "options": [{ "id": "a" }] }"#,
    )]);
    let patch = file(&[r#"    { "op": "patch", "kind": "event", "id": "famine",
                 "patch": { "delay_days": 9, "options": [{ "id": "x" }, { "id": "y" }],
                            "default_option": "y" } }"#]);
    let vfs = mem_vfs(&[
        ("base", &[("events.jsonc", &base)]),
        ("mod", &[("events.jsonc", &patch)]),
    ]);
    let build = build(&vfs).unwrap();
    let famine = set_of(&build).get(0).unwrap();
    assert_eq!(famine.delay_days(), 9);
    assert_eq!(
        famine.options().iter().map(|o| o.id()).collect::<Vec<_>>(),
        ["x", "y"]
    );
    assert_eq!(
        build
            .db
            .kind("event")
            .unwrap()
            .by_id("famine")
            .unwrap()
            .data()["delay_days"],
        json!(9)
    );

    // A patch that breaks the event is reported at the patch, and nothing builds.
    let bad = file(&[r#"    { "op": "patch", "kind": "event", "id": "famine",
                 "patch": { "default_option": "nope" } }"#]);
    let vfs = mem_vfs(&[
        ("base", &[("events.jsonc", &base)]),
        ("mod", &[("events.jsonc", &bad)]),
    ]);
    let errors = failure(compiler().build(&vfs));
    assert_eq!(codes(&errors), ["content.event_option"]);
    assert_eq!(at(&errors[0]).0, "mod/events.jsonc");
}

#[test]
fn chains_resolve_in_the_namespace_of_the_definition_first() {
    let base = file(&[&event("base_event", r#"{ "scope": "actor" }"#)]);
    let manifest = "{ \"namespace\": \"m\" }\n";
    let layer = file(&[
        &event(
            "a",
            r#"{ "scope": "actor",
                 "trigger": "had_event(\"m:b\", 10) or true",
                 "immediate": [
                   { "op": "trigger_event", "id": "b" },
                   { "op": "trigger_event", "id": "base_event" },
                   { "op": "trigger_event", "id": "m:b", "delay_days": 1 }
                 ] }"#,
        ),
        &event("b", r#"{ "scope": "actor", "triggered_only": true }"#),
    ]);
    let vfs = mem_vfs(&[
        ("base", &[("events.jsonc", &base)]),
        ("m", &[("layer.jsonc", manifest), ("events.jsonc", &layer)]),
    ]);
    let build = build(&vfs).unwrap();
    let set = set_of(&build);
    let a = set.get(set.index_of("m:a").unwrap()).unwrap();
    let started: Vec<&str> = a
        .immediate()
        .triggered_events()
        .iter()
        .map(|started| started.id.as_str())
        .collect();
    assert_eq!(started, ["m:b", "base_event", "m:b"]);
    let table = build.db.kind("event").unwrap();
    assert_eq!(set.index_of("m:b"), table.index_of("m:b"));
}

#[test]
fn an_alias_resolves_to_the_canonical_id() {
    let text = file(&[
        r#"    { "kind": "event", "id": "famine", "aliases": ["hunger"],
                 "data": { "scope": "actor", "triggered_only": true } }"#,
        &event(
            "drought",
            r#"{ "scope": "actor",
                 "immediate": [{ "op": "trigger_event", "id": "hunger", "delay_days": 2 }] }"#,
        ),
    ]);
    let build = build(&base_only(&text)).unwrap();
    let set = set_of(&build);
    let drought = set.get(set.index_of("drought").unwrap()).unwrap();
    assert_eq!(drought.immediate().triggered_events()[0].id, "famine");
}

#[test]
fn trigger_event_needs_the_event_kind() {
    // A game with no `event` kind, whose technologies start events.
    let kinds = KindRegistry::new()
        .register::<common::TechnologyDef>("technology")
        .unwrap();
    let compiler = ContentCompiler::new(kinds, rules_schema()).unwrap();
    let text = file(&[r#"    { "kind": "technology", "id": "printing",
                 "data": { "label": "tech.printing", "cost": 1,
                           "effects": [{ "op": "trigger_event", "id": "famine" }] } }"#]);
    let errors = failure(compiler.build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.unknown_kind"]);
    assert_eq!(
        (at(&errors[0]).1, at(&errors[0]).2),
        pos(&text, "\"famine\"")
    );
}

#[test]
fn with_events_checks_the_kinds() {
    let none = ContentCompiler::new(KindRegistry::new(), rules_schema()).unwrap();
    assert!(matches!(
        none.with_events(EventKinds::default()),
        Err(SchemaError::EventKind { kind, .. }) if kind == "event"
    ));

    // Registered under the right name with another type.
    let wrong = KindRegistry::new()
        .register::<common::CountryDef>("event")
        .unwrap();
    let wrong = ContentCompiler::new(wrong, rules_schema()).unwrap();
    let kinds = EventKinds {
        event: "event".to_owned(),
        recurring: None,
    };
    assert!(matches!(
        wrong.with_events(kinds),
        Err(SchemaError::EventKind { .. })
    ));

    // A game without recurring actions.
    let only_events = KindRegistry::new()
        .register::<EventContent>("event")
        .unwrap();
    ContentCompiler::new(only_events, rules_schema())
        .unwrap()
        .with_events(EventKinds {
            event: "event".to_owned(),
            recurring: None,
        })
        .unwrap();

    // Other names work when the game says so.
    let renamed = KindRegistry::new()
        .register::<EventContent>("incident")
        .unwrap();
    let renamed = ContentCompiler::new(renamed, rules_schema())
        .unwrap()
        .with_events(EventKinds {
            event: "incident".to_owned(),
            recurring: None,
        })
        .unwrap();
    let text = file(&[
        r#"    { "kind": "incident", "id": "a", "data": { "scope": "actor",
         "immediate": [{ "op": "trigger_event", "id": "b" }] } }"#,
        r#"    { "kind": "incident", "id": "b", "data": { "scope": "actor", "triggered_only": true } }"#,
    ]);
    let build = renamed.build(&base_only(&text)).unwrap();
    assert_eq!(build.db.events().unwrap().events().len(), 2);
}

#[test]
fn the_kinds_describe_themselves() {
    // Every field has a description, except what a doc comment cannot reach: the
    // `op` tag of an effect and the count of an `at_least` quantifier.
    let kinds = event_kinds();
    for kind in ["event", "recurring_action"] {
        let missing: Vec<String> = kinds
            .undocumented_fields(kind)
            .into_iter()
            .filter(|path| !path.ends_with("/op") && !path.ends_with("/at_least"))
            .collect();
        assert!(missing.is_empty(), "{kind}: {missing:?}");
    }
    let doc = kinds.describe("event").unwrap();
    assert!(doc.field("/options/*/id").is_some());
    assert!(doc.field("/immediate").is_some());
    // The schema export stays well formed with the recursive trigger type.
    let export = kinds.export();
    assert!(export["$defs"]["event"].is_object());
}

// --- ceilings -------------------------------------------------------------------------

#[test]
fn the_fields_of_events_are_bounded() {
    let many_options: Vec<String> = (0..65).map(|i| format!(r#"{{ "id": "o{i}" }}"#)).collect();
    let long_id = "x".repeat(65);
    let wide_trigger: Vec<&str> = vec!["true"; 257];
    let cases = [
        format!(r#"{{ "scope": "actor", "options": [{}] }}"#, many_options.join(",")),
        format!(r#"{{ "scope": "actor", "options": [{{ "id": "{long_id}" }}] }}"#),
        format!(r#"{{ "scope": "{long_id}" }}"#),
        r#"{ "scope": "actor", "delay_days": 365001 }"#.to_owned(),
        r#"{ "scope": "actor", "cooldown_days": 365001 }"#.to_owned(),
        r#"{ "scope": "actor", "choice_timeout_days": 365001 }"#.to_owned(),
        r#"{ "scope": "actor", "immediate": [{ "op": "trigger_event", "id": "a", "delay_days": 365001 }] }"#
            .to_owned(),
        format!(
            r#"{{ "scope": "actor", "trigger": {{ "all": {} }} }}"#,
            serde_json::to_string(&wide_trigger).unwrap()
        ),
        r#"{ "scope": "actor", "delay_days": -1 }"#.to_owned(),
    ];
    for data in cases {
        let text = file(&[&event("famine", &data)]);
        let errors = failure(build(&base_only(&text)));
        assert!(!errors.is_empty());
        assert!(
            errors
                .iter()
                .all(|error| error.code.as_str() == "content.invalid_value"
                    || error.code.as_str() == "content.wrong_type"),
            "{:?}",
            codes(&errors)
        );
        let at_the_limit = r#"{ "scope": "actor", "delay_days": 365000, "cooldown_days": 365000 }"#;
        build(&base_only(&file(&[&event("famine", at_the_limit)]))).unwrap();
    }
}

#[test]
fn a_recurring_period_is_bounded_on_both_sides() {
    for data in [
        r#"{ "scope": "actor", "every_days": 0 }"#,
        r#"{ "scope": "actor", "every_days": 365001 }"#,
        r#"{ "scope": "actor", "every_days": 1, "offset_days": 365001 }"#,
    ] {
        let errors = failure(build(&base_only(&file(&[&recurring("r", data)]))));
        assert_eq!(codes(&errors), ["content.invalid_value"], "{data}");
    }
}

#[test]
fn a_trigger_nested_past_the_rule_ceiling_is_a_diagnostic() {
    // 12 levels pass the loader's depth ceiling and fail the rule ceiling; 55 are
    // near the JSON depth the parser accepts and fail the loader's own.
    for (depth, code) in [(12, "rules.limit"), (55, "content.limit")] {
        let mut trigger = r#""true""#.to_owned();
        for _ in 0..depth {
            trigger = format!(r#"{{ "not": {trigger} }}"#);
        }
        let text = file(&[&event(
            "deep",
            &format!(r#"{{ "scope": "actor", "trigger": {trigger} }}"#),
        )]);
        let errors = failure(build(&base_only(&text)));
        assert_eq!(codes(&errors), [code], "depth {depth}");
        at(&errors[0]);
    }
}

/// A trigger of `depth` blocks of the kind `open` (`switch`, `scan` or `not`),
/// with `bottom` where the innermost trigger goes.
fn nested_trigger(open: &str, depth: usize, bottom: &str) -> String {
    let mut trigger = bottom.to_owned();
    for _ in 0..depth {
        trigger = match open {
            "switch" => format!(
                r#"{{ "switch": {{ "scope": "actor", "from": "actor", "then": {trigger} }} }}"#
            ),
            "scan" => format!(r#"{{ "scan": {{ "scope": "province", "then": {trigger} }} }}"#),
            _ => format!(r#"{{ "not": {trigger} }}"#),
        };
    }
    trigger
}

#[allow(clippy::disallowed_types)]
fn timed<T>(work: impl FnOnce() -> T) -> (T, std::time::Duration) {
    let start = std::time::Instant::now();
    let result = work();
    (result, start.elapsed())
}

#[test]
fn a_broken_deeply_nested_trigger_is_checked_in_linear_time() {
    // Bodies that are wrong at the very bottom, as deep as the JSON ceiling lets
    // them go. A schema that checked the nested trigger once per variant doubled
    // the work per level: 16 levels took seconds and 18 did not finish.
    let budget = std::time::Duration::from_secs(5);
    let bottoms = [r#"{ "bogus": 1 }"#, "7", r#"{ "all": 3 }"#];
    for (open, depth) in [("switch", 28), ("scan", 28), ("not", 55)] {
        for bottom in bottoms {
            let trigger = nested_trigger(open, depth, bottom);
            let text = file(&[&event(
                "deep",
                &format!(r#"{{ "scope": "actor", "trigger": {trigger} }}"#),
            )]);
            let (result, elapsed) = timed(|| build(&base_only(&text)));
            assert!(elapsed < budget, "{open} {depth} {bottom}: {elapsed:?}");
            let errors = failure(result);
            assert!(!errors.is_empty());
            assert!(errors.len() <= 32, "{}", errors.len());
        }
    }
}

#[test]
fn a_valid_deeply_nested_trigger_is_refused_by_the_rule_ceiling_in_linear_time() {
    let budget = std::time::Duration::from_secs(5);
    for (open, depth, code) in [
        ("switch", 9, "rules.limit"),
        ("scan", 9, "rules.limit"),
        ("not", 12, "rules.limit"),
        ("switch", 28, "content.limit"),
        ("scan", 28, "content.limit"),
        ("not", 55, "content.limit"),
    ] {
        let trigger = nested_trigger(open, depth, r#""true""#);
        let text = file(&[&event(
            "deep",
            &format!(r#"{{ "scope": "actor", "trigger": {trigger} }}"#),
        )]);
        let (result, elapsed) = timed(|| build(&base_only(&text)));
        assert!(elapsed < budget, "{open}: {elapsed:?}");
        assert_eq!(codes(&failure(result)), [code], "{open} {depth}");
    }
}

#[test]
fn a_bad_event_id_is_positioned_at_the_id() {
    // A build that allows longer ids than the rules do.
    let limits = parva_content::Limits {
        max_id_len: 128,
        ..parva_content::Limits::default()
    };
    let long = "e".repeat(70);
    let text = file(&[&event(&long, r#"{ "scope": "actor" }"#)]);
    let mut source = parva_content::MemorySource::new();
    source
        .insert_file("events.jsonc", text.as_bytes().to_vec())
        .unwrap();
    let mut vfs = Vfs::with_limits(limits);
    vfs.add_layer("base", source).unwrap();
    let errors = failure(build(&vfs));
    assert_eq!(codes(&errors), ["content.bad_id"]);
    let (_, line, _) = at(&errors[0]);
    assert_eq!(line, pos(&text, &long).0);
}

#[test]
fn trigger_event_is_refused_without_with_events() {
    // The game's own "event" kind, with whatever shape: a chain into it would
    // compile and never run.
    let compiler = ContentCompiler::new(event_kinds(), rules_schema()).unwrap();
    let text = file(&[
        &event("a", r#"{ "scope": "actor", "triggered_only": true }"#),
        &event(
            "b",
            r#"{ "scope": "actor",
                 "immediate": [{ "op": "trigger_event", "id": "a" }] }"#,
        ),
    ]);
    let errors = failure(compiler.build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.unknown_kind"]);
    assert_eq!((at(&errors[0]).1, at(&errors[0]).2), pos(&text, "\"a\" }]"));
}

// --- chains that fork -----------------------------------------------------------------

fn start(id: &str) -> String {
    format!(r#"{{ "op": "trigger_event", "id": "{id}", "delay_days": 1 }}"#)
}

/// An event that starts `effects` (JSON effects) and has `extra` fields.
fn chaining(id: &str, effects: &[String], extra: &str) -> String {
    event(
        id,
        &format!(
            r#"{{ "scope": "actor", "triggered_only": true{extra}, "immediate": [{}] }}"#,
            effects.join(",")
        ),
    )
}

/// 1-based `(line, column)` of the `nth` (from 0) occurrence of `needle`.
fn pos_nth(text: &str, needle: &str, nth: usize) -> (u32, u32) {
    let (offset, _) = text.match_indices(needle).nth(nth).unwrap();
    let head = &text[..offset];
    let line = head.matches('\n').count() + 1;
    let start = head.rfind('\n').map_or(0, |index| index + 1);
    (
        u32::try_from(line).unwrap(),
        u32::try_from(text[start..offset].chars().count() + 1).unwrap(),
    )
}

#[test]
fn an_event_that_starts_itself_twice_is_refused_at_the_second_start() {
    // The reviewer's example: `a` starts `a` twice, a day later.
    let text = file(&[&event(
        "a",
        r#"{ "scope": "actor", "triggered_only": true,
             "immediate": [
               { "op": "trigger_event", "id": "a", "delay_days": 1 },
               { "op": "trigger_event", "id": "a", "delay_days": 1 }
             ] }"#,
    )]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.event_fork"]);
    let (line, column) = pos_nth(&text, "\"a\", \"delay_days\"", 1);
    assert_eq!((at(&errors[0]).1, at(&errors[0]).2), (line, column));
    assert_eq!(errors[0].related.len(), 1);
    assert_eq!(errors[0].related[0].location.line, line - 1);
    assert!(
        errors[0].message.contains("event/a"),
        "{}",
        errors[0].message
    );
    assert!(errors[0].help.as_deref().unwrap_or("").contains("once"));
}

#[test]
fn a_loop_through_two_events_that_forks_is_refused() {
    let text = file(&[
        &chaining("a", &[start("b"), start("b")], ""),
        &chaining("b", &[start("a")], ""),
    ]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.event_fork"]);
    assert!(
        errors[0].message.contains("a -> b"),
        "{}",
        errors[0].message
    );
}

#[test]
fn a_fork_through_the_options_of_an_event_is_refused() {
    // `immediate` starts one, and whichever option is chosen starts one more.
    let a = event(
        "a",
        &format!(
            r#"{{ "scope": "actor", "triggered_only": true,
                 "immediate": [{}],
                 "options": [
                   {{ "id": "x", "effects": [{}] }},
                   {{ "id": "y", "effects": [] }} ] }}"#,
            start("a"),
            start("a"),
        ),
    );
    let errors = failure(build(&base_only(&file(&[&a]))));
    assert_eq!(codes(&errors), ["content.event_fork"]);
}

#[test]
fn chains_that_do_not_fork_are_accepted() {
    let cases: Vec<(&str, Vec<String>)> = vec![
        // A loop that restarts itself once: constant size.
        ("self loop", vec![chaining("a", &[start("a")], "")]),
        // A ring.
        (
            "ring",
            vec![
                chaining("a", &[start("b")], ""),
                chaining("b", &[start("c")], ""),
                chaining("c", &[start("a")], ""),
            ],
        ),
        // A fan-out that never comes back.
        (
            "fan out",
            vec![
                chaining("a", &[start("b"), start("b"), start("c")], ""),
                chaining("b", &[start("c")], ""),
                chaining("c", &[], ""),
            ],
        ),
        // A fan-out into a loop that does not fork.
        (
            "fan into loop",
            vec![
                chaining("a", &[start("b"), start("b")], ""),
                chaining("b", &[start("b")], ""),
            ],
        ),
        // Alternatives are not a fork: one branch runs.
        (
            "if else",
            vec![chaining(
                "a",
                &[r#"{ "op": "if", "condition": "actor.treasury > 0",
                       "then": [{ "op": "trigger_event", "id": "a", "delay_days": 1 }],
                       "otherwise": [{ "op": "trigger_event", "id": "a", "delay_days": 2 }] }"#
                    .to_owned()],
                "",
            )],
        ),
        // So are the options of an event: one is chosen.
        (
            "options",
            vec![event(
                "a",
                &format!(
                    r#"{{ "scope": "actor", "triggered_only": true,
                         "options": [
                           {{ "id": "x", "effects": [{}] }},
                           {{ "id": "y", "effects": [{}] }} ] }}"#,
                    start("a"),
                    start("a"),
                ),
            )],
        ),
    ];
    for (name, defs) in cases {
        let refs: Vec<&str> = defs.iter().map(String::as_str).collect();
        let result = build(&base_only(&file(&refs)));
        assert!(
            result.is_ok(),
            "{name}: {:?}",
            result.err().map(|e| e.to_string())
        );
    }
}

#[test]
fn a_loop_that_forks_is_accepted_when_once_or_a_cooldown_bounds_it() {
    for guard in [r#", "once": true"#, r#", "cooldown_days": 30"#] {
        let text = file(&[&chaining("a", &[start("a"), start("a")], guard)]);
        build(&base_only(&text)).unwrap_or_else(|e| panic!("{guard}: {e}"));
        // One guarded event of a two-event loop breaks the loop that forks.
        let text = file(&[
            &chaining("a", &[start("b"), start("b")], ""),
            &chaining("b", &[start("a")], guard),
        ]);
        build(&base_only(&text)).unwrap_or_else(|e| panic!("{guard}: {e}"));
    }
    // A guard on another event does not cover a loop that avoids it.
    let text = file(&[
        &chaining("a", &[start("a"), start("a")], ""),
        &chaining("g", &[start("a")], r#", "once": true"#),
    ]);
    assert_eq!(
        codes(&failure(build(&base_only(&text)))),
        ["content.event_fork"]
    );
}

// --- ceilings before the schema ---------------------------------------------------------

/// The size a probe file may have: just under the file ceiling (4 MiB).
const PROBE_BYTES: usize = 4_000_000;

/// A tree `w = shape(w, w)` doubled until one more level would pass
/// [`PROBE_BYTES`], with `bottom` at the leaves.
fn doubling_tree(bottom: &str, shape: impl Fn(&str) -> String) -> String {
    let mut tree = bottom.to_owned();
    loop {
        let next = shape(&tree);
        if next.len() + 400 > PROBE_BYTES {
            return tree;
        }
        tree = next;
    }
}

fn probe_budget() -> std::time::Duration {
    std::time::Duration::from_secs(10)
}

/// Builds `text`, which must fail with the single error `content.limit`, inside
/// the time budget.
fn expect_limit(text: &str, what: &str) {
    assert!(text.len() < 4 * 1024 * 1024, "{what}: {} bytes", text.len());
    let (result, elapsed) = timed(|| build(&base_only(text)));
    assert!(elapsed < probe_budget(), "{what}: {elapsed:?}");
    let errors = failure(result);
    assert_eq!(codes(&errors), ["content.limit"], "{what}");
    at(&errors[0]);
}

#[test]
fn a_huge_forking_trigger_is_refused_before_the_schema_sees_it() {
    // The reviewer's probe: `{"any": [w, w]}` with a wrong leaf, near the file
    // ceiling. The schema check of it used to exhaust the memory of the process.
    let tree = doubling_tree(r#"{ "bogus": 1 }"#, |w| {
        format!(r#"{{ "any": [{w}, {w}] }}"#)
    });
    for leaf in [r#"{ "bogus": 1 }"#, r#""true""#] {
        let tree = tree.replace(r#"{ "bogus": 1 }"#, leaf);
        let text = file(&[&event(
            "wide",
            &format!(r#"{{ "scope": "actor", "trigger": {tree} }}"#),
        )]);
        assert!(text.len() > 1_500_000, "the probe is big: {}", text.len());
        expect_limit(&text, "forking any");
    }
}

#[test]
fn a_huge_forking_effect_list_is_refused_before_the_schema_sees_it() {
    // The same shape in an effect list, which exists since M1: a technology's.
    let tree = doubling_tree(r#"{ "op": "bogus" }"#, |e| {
        format!(
            r#"{{ "op": "if", "condition": "true", "then": [{e}, {e}], "otherwise": [{e}, {e}] }}"#
        )
    });
    let text = file(&[&format!(
        r#"    {{ "kind": "technology", "id": "t",
                 "data": {{ "label": "tech.t", "cost": 1, "effects": [{tree}] }} }}"#
    )]);
    assert!(text.len() > 1_500_000, "the probe is big: {}", text.len());
    assert!(text.len() < 4 * 1024 * 1024);
    let vfs = base_only(&text);
    let (result, elapsed) = timed(|| common::build(&vfs));
    assert!(elapsed < probe_budget(), "forking effects: {elapsed:?}");
    assert_eq!(codes(&failure(result)), ["content.limit"]);
    // The same in an event, in an option.
    let text = file(&[&event(
        "wide",
        &format!(r#"{{ "scope": "actor", "options": [{{ "id": "a", "effects": [{tree}] }}] }}"#),
    )]);
    expect_limit(&text, "forking option effects");
}

#[test]
fn a_very_wide_list_is_refused_before_the_schema_sees_it() {
    let leaves = vec![r#""true""#; 100_000].join(",");
    for trigger in [
        format!(r#"{{ "all": [{leaves}] }}"#),
        format!(r#"{{ "any": [{leaves}] }}"#),
    ] {
        let text = file(&[&event(
            "wide",
            &format!(r#"{{ "scope": "actor", "trigger": {trigger} }}"#),
        )]);
        expect_limit(&text, "wide trigger");
    }
    let effects = vec![r#"{ "op": "add", "target": "actor.treasury", "value": "1" }"#; 50_000];
    let text = file(&[&event(
        "wide",
        &format!(
            r#"{{ "scope": "actor", "immediate": [{}] }}"#,
            effects.join(",")
        ),
    )]);
    expect_limit(&text, "wide effects");
}

#[test]
fn a_tree_nested_past_the_depth_ceiling_is_one_limit_diagnostic() {
    // Deeper than `Limits::max_rule_depth` but within the JSON depth: 20 `not`
    // blocks make 20 levels, 40 `switch`es make 80 (past the JSON ceiling, so use 15).
    let mut trigger = r#""true""#.to_owned();
    for _ in 0..33 {
        trigger = format!(r#"{{ "not": {trigger} }}"#);
    }
    let text = file(&[&event(
        "deep",
        &format!(r#"{{ "scope": "actor", "trigger": {trigger} }}"#),
    )]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.limit"]);
    assert!(
        errors[0].message.contains("nested deeper than 32"),
        "{}",
        errors[0].message
    );
}

#[test]
fn the_trees_of_one_definition_are_bounded_together() {
    // 64 options whose effect lists are each under their own ceiling (about 1 000
    // values) and the rule engine's, but add up to more than the definition may hold.
    let effects = vec![r#"{ "op": "add", "target": "actor.treasury", "value": "1" }"#; 250];
    let option = |i: usize| format!(r#"{{ "id": "o{i}", "effects": [{}] }}"#, effects.join(","));
    let options: Vec<String> = (0..64).map(option).collect();
    let text = file(&[&event(
        "many",
        &format!(
            r#"{{ "scope": "actor", "options": [{}] }}"#,
            options.join(",")
        ),
    )]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(codes(&errors), ["content.limit"]);
    assert!(
        errors[0].message.contains("together"),
        "{}",
        errors[0].message
    );
    // A few of them are fine.
    let options: Vec<String> = (0..4).map(option).collect();
    let text = file(&[&event(
        "few",
        &format!(
            r#"{{ "scope": "actor", "options": [{}] }}"#,
            options.join(",")
        ),
    )]);
    build(&base_only(&text)).unwrap();
}

#[test]
fn what_the_rule_engine_accepts_is_under_the_ceilings() {
    // 256 nodes in a trigger (a block and 255 conditions) and 256 effects.
    let leaves = vec![r#""true""#; 255].join(",");
    let effects = vec![r#"{ "op": "add", "target": "actor.treasury", "value": "1" }"#; 256];
    let text = file(&[&event(
        "full",
        &format!(
            r#"{{ "scope": "actor", "trigger": {{ "all": [{leaves}] }}, "immediate": [{}] }}"#,
            effects.join(",")
        ),
    )]);
    build(&base_only(&text)).unwrap();
}

#[test]
fn many_oversize_definitions_keep_the_diagnostics_bounded() {
    let leaves = vec![r#""true""#; 5000].join(",");
    let defs: Vec<String> = (0..400)
        .map(|i| {
            event(
                &format!("e{i}"),
                &format!(
                    r#"{{ "scope": "actor", "trigger": {{ "all": [{leaves}] }},
                         "immediate": [{{ "op": "add", "target": "actor.treasury", "value": "1" }}] }}"#
                ),
            )
        })
        .collect();
    let refs: Vec<&str> = defs.iter().map(String::as_str).collect();
    let text = file(&refs);
    let (result, elapsed) = timed(|| build(&base_only(&text)));
    assert!(elapsed < probe_budget(), "{elapsed:?}");
    let errors = failure(result);
    assert!(errors.len() <= 200, "{}", errors.len());
    assert!(
        errors
            .iter()
            .all(|error| error.code.as_str() == "content.limit")
    );
}

#[test]
fn a_very_long_chain_of_events_does_not_exhaust_the_stack() {
    // 25 000 events each starting the next one with no delay: the loop check of
    // the rules walks the chain, and must not recurse once per event.
    let count = 25_000;
    let defs: Vec<String> = (0..count)
        .map(|i| {
            let effects = if i + 1 < count {
                format!(r#"{{ "op": "trigger_event", "id": "e{}" }}"#, i + 1)
            } else {
                String::new()
            };
            event(
                &format!("e{i}"),
                &format!(
                    r#"{{ "scope": "actor", "triggered_only": true, "immediate": [{effects}] }}"#
                ),
            )
        })
        .collect();
    let refs: Vec<&str> = defs.iter().map(String::as_str).collect();
    let text = file(&refs);
    assert!(text.len() < 4 * 1024 * 1024, "{}", text.len());
    let (result, elapsed) = timed(|| build(&base_only(&text)));
    assert!(elapsed < probe_budget(), "{elapsed:?}");
    assert_eq!(set_of(&result.unwrap()).events().len(), count);
}

#[test]
fn a_very_long_chain_that_closes_into_a_loop_is_refused_with_a_short_message() {
    let count = 18_000;
    let defs: Vec<String> = (0..count)
        .map(|i| {
            event(
                &format!("e{i}"),
                &format!(
                    r#"{{ "scope": "actor", "triggered_only": true,
                         "immediate": [{{ "op": "trigger_event", "id": "e{}" }}] }}"#,
                    (i + 1) % count
                ),
            )
        })
        .collect();
    let refs: Vec<&str> = defs.iter().map(String::as_str).collect();
    let text = file(&refs);
    assert!(text.len() < 4 * 1024 * 1024, "{}", text.len());
    let (result, elapsed) = timed(|| build(&base_only(&text)));
    assert!(elapsed < probe_budget(), "{elapsed:?}");
    let errors = failure(result);
    assert_eq!(codes(&errors), ["content.event_loop"]);
    assert!(
        errors[0].message.len() < 1000,
        "{}",
        errors[0].message.len()
    );
}

#[test]
fn too_many_effects_in_an_event_are_a_diagnostic() {
    let effects: Vec<String> = (0..300)
        .map(|_| r#"{ "op": "add", "target": "actor.treasury", "value": "1" }"#.to_owned())
        .collect();
    let text = file(&[&event(
        "big",
        &format!(
            r#"{{ "scope": "actor", "immediate": [{}] }}"#,
            effects.join(",")
        ),
    )]);
    let errors = failure(build(&base_only(&text)));
    assert_eq!(errors.len(), 1, "{:?}", codes(&errors));
    assert!(errors[0].code.as_str().starts_with("rules."));
}

#[test]
fn a_flood_of_unknown_chains_is_bounded_by_the_diagnostic_cap() {
    let effects: Vec<String> = (0..250)
        .map(|i| format!(r#"{{ "op": "trigger_event", "id": "missing_{i}" }}"#))
        .collect();
    let defs: Vec<String> = (0..20)
        .map(|i| {
            event(
                &format!("e{i}"),
                &format!(
                    r#"{{ "scope": "actor", "immediate": [{}] }}"#,
                    effects.join(",")
                ),
            )
        })
        .collect();
    let refs: Vec<&str> = defs.iter().map(String::as_str).collect();
    let text = file(&refs);
    let errors = failure(build(&base_only(&text)));
    assert!(errors.len() <= 200, "{}", errors.len());
    assert!(
        errors
            .iter()
            .all(|e| e.code.as_str() == "content.unresolved_ref")
    );
}

/// An option is stored by its position, so a changed option list moves indices.
#[test]
fn a_changed_option_list_changes_the_shape() {
    let with = |options: &str| {
        let data = format!(r#"{{ "scope": "actor", "mtth": "360", "options": {options} }}"#);
        build(&base_only(&file(&[&event("feast", &data)])))
            .unwrap()
            .db
    };
    let base = with(r#"[{ "id": "a" }, { "id": "b" }]"#);
    for changed in [
        r#"[{ "id": "b" }, { "id": "a" }]"#,
        r#"[{ "id": "a" }]"#,
        r#"[{ "id": "a" }, { "id": "c" }]"#,
        r#"[{ "id": "a" }, { "id": "b" }, { "id": "c" }]"#,
    ] {
        let diff = ContentDiff::between(&base, &with(changed));
        assert!(diff.changes_shape(), "{changed}");
        assert!(diff.kind("event").unwrap().reordered, "{changed}");
    }
    // The same ids in the same order: what an option does may be tuned.
    let tuned = with(r#"[{ "id": "a", "ai_weight": "3" }, { "id": "b" }]"#);
    let diff = ContentDiff::between(&base, &tuned);
    assert!(!diff.changes_shape());
    assert_eq!(diff.kind("event").unwrap().changed, ["feast"]);
}
