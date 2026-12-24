//! `explain` of content events (ADR-021): the event's id, its trigger with the
//! values it was evaluated on, what started a chained one, and why one did not
//! happen. The values are the ones of the middle of the tick, where the engine
//! read them.

mod common;

use common::{SEED, document, sandbox, scratch, text};
use serde_json::Value;

/// Long enough for the chain harvest failure, bread riots, peasant demands.
const TICKS: u64 = 500;

struct Replay {
    path: std::path::PathBuf,
}

impl Replay {
    fn record(name: &str) -> Replay {
        let dir = scratch(name);
        let path = dir.join("run.prvr");
        let out = sandbox(&[
            "run",
            "--ticks",
            &TICKS.to_string(),
            "--seed",
            &SEED.to_string(),
            "--replay-out",
            text(&path),
            "--data-dir",
            text(&dir),
            "--format",
            "json",
        ]);
        assert_eq!(out.code, 0, "{}", out.stdout);
        Replay { path }
    }

    /// `explanation` of `explain` at the state after `decided` ran.
    fn explain(&self, decided: u64, args: &[&str]) -> Value {
        let tick = (decided + 1).to_string();
        let mut all = vec![
            "explain",
            text(&self.path),
            "--tick",
            &tick,
            "--format",
            "json",
        ];
        all.extend_from_slice(args);
        let out = sandbox(&all);
        assert_eq!(out.code, 0, "{}", out.stdout);
        document(&out)["result"]["explanation"].clone()
    }

    /// The content events that came due in `decided`.
    fn content_events(&self, decided: u64) -> Vec<Value> {
        self.explain(decided, &["--decisions"])["decisions"]
            .as_array()
            .expect("decisions")
            .iter()
            .filter(|decision| decision["content_event"].is_object())
            .map(|decision| decision["content_event"].clone())
            .collect()
    }

    /// `(tick, row slot)` of the first firing of `id`, from the history the
    /// replayed state holds.
    fn first_firing(&self, id: &str) -> (u64, u64) {
        let out = sandbox(&[
            "query",
            text(&self.path),
            "--table",
            "event_history",
            "--format",
            "json",
        ]);
        assert_eq!(out.code, 0, "{}", out.stdout);
        let result = document(&out)["result"].clone();
        let columns: Vec<&str> = result["columns"]
            .as_array()
            .expect("columns")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let column = |name: &str| {
            columns
                .iter()
                .position(|column| *column == name)
                .unwrap_or_else(|| panic!("no column {name} in {columns:?}"))
        };
        let def = definition_index(id);
        result["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .map(|row| {
                let cell = |name: &str| row["cells"][column(name)]["value"].as_u64().expect(name);
                (
                    cell("def"),
                    cell("tick"),
                    cell("scope") & u64::from(u32::MAX),
                )
            })
            .filter(|(fired, _, _)| *fired == def)
            .map(|(_, tick, slot)| (tick, slot))
            .min()
            .unwrap_or_else(|| panic!("`{id}` never fired"))
    }
}

fn definition_index(id: &str) -> u64 {
    let db = common::base_db();
    let index = db
        .kind("event")
        .expect("the events")
        .iter()
        .position(|event| event.id() == id)
        .expect("the event");
    index as u64
}

fn event_of<'a>(events: &'a [Value], id: &str) -> &'a Value {
    events
        .iter()
        .find(|event| event["event"] == id)
        .unwrap_or_else(|| panic!("`{id}` did not come due: {events:?}"))
}

/// The value of the node of `tree` whose text is `text`.
fn value_of<'a>(tree: &'a Value, text: &str) -> Option<&'a str> {
    if tree["text"] == text {
        return tree["value"].as_str();
    }
    tree["children"]
        .as_array()?
        .iter()
        .find_map(|child| value_of(child, text))
}

#[test]
fn a_chain_is_explained_from_the_draw_to_its_last_link() {
    let replay = Replay::record("explain_events_chain");
    let (failed, row) = replay.first_firing("harvest_failure");

    let harvest = event_of(&replay.content_events(failed), "harvest_failure").clone();
    assert_eq!(harvest["origin"], "pulse", "{harvest}");
    assert_eq!(harvest["fired"], true);
    assert_eq!(harvest["scope"], format!("{row}:0"));
    assert_eq!(harvest["evaluation"]["holds"], true);
    let treasury = value_of(&harvest["evaluation"]["trigger"], "actor.treasury");
    assert!(treasury.is_some(), "the trigger's values: {harvest}");
    // The draw was made a tick earlier, and says what it saw then.
    assert_eq!(harvest["draw"]["evaluation"]["tick"], failed - 1);
    assert_eq!(harvest["draw"]["drawn"], true);
    assert!(harvest["draw"]["probability"].is_string());

    let (rioted, _) = replay.first_firing("bread_riots");
    let riots = event_of(&replay.content_events(rioted), "bread_riots").clone();
    assert_eq!(riots["origin"], "chain", "{riots}");
    let by = &riots["started_by"];
    assert_eq!(
        (&by["kind"], &by["id"]),
        (&"immediate".into(), &"harvest_failure".into())
    );
    assert_eq!(by["tick"], failed);
    assert_eq!(by["started"], true);
    let condition = &by["conditions"][0];
    assert_eq!(condition["expected"], true);
    assert_eq!(condition["met"], true);
    let stability = value_of(&condition["tree"], "actor.stability").expect("its value");

    // The value is the one read before the firing lowered it, not the one the
    // tick ended with.
    let now = replay.explain(
        failed,
        &[
            "--expr",
            "country.stability",
            "--scope",
            &format!("country={row}"),
        ],
    );
    assert_ne!(now["value"].as_str(), Some(stability), "{now}");

    let (demanded, _) = replay.first_firing("peasant_demands");
    let demands = event_of(&replay.content_events(demanded), "peasant_demands").clone();
    assert_eq!(demands["started_by"]["id"], "bread_riots", "{demands}");
    assert_eq!(demands["started_by"]["tick"], rioted);

    // The same in text.
    let out = sandbox(&[
        "explain",
        text(&replay.path),
        "--decisions",
        "--tick",
        &(rioted + 1).to_string(),
    ]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    for wanted in [
        "`bread_riots` fired",
        "started by:",
        "event `harvest_failure`",
        "actor.stability < 65 = true",
    ] {
        assert!(out.stdout.contains(wanted), "{wanted}: {}", out.stdout);
    }
}

#[test]
fn an_event_that_did_not_happen_says_which_condition_did_not_hold() {
    let replay = Replay::record("explain_events_not_fired");
    let (failed, row) = replay.first_firing("harvest_failure");
    let scope = format!("country={row}");

    // A drawn event: its own trigger, without the caller writing it.
    let reform = replay.explain(failed, &["--event", "reform_movement", "--scope", &scope]);
    assert_eq!(reform["target"], "event", "{reform}");
    assert_eq!(reform["triggered_only"], false);
    assert_eq!(reform["now"]["holds"], false);
    assert_eq!(reform["last_draw"]["drawn"], false);
    assert_eq!(reform["last_draw"]["probability"], Value::Null);
    assert_eq!(reform["last_firing"], Value::Null);
    // The part that failed, not the whole `and`: the treasury condition of the
    // same trigger held.
    let unmet: Vec<&str> = reform["now"]["unmet"]
        .as_array()
        .expect("unmet")
        .iter()
        .filter_map(|node| node["text"].as_str())
        .collect();
    assert_eq!(unmet, ["actor.stability < 50"], "{reform}");

    // A chained event nothing asked for: the option that could have is named
    // with what was chosen instead.
    let (demanded, _) = replay.first_firing("peasant_demands");
    let answered = TICKS - 1;
    let uprising = replay.explain(answered, &["--event", "uprising", "--scope", &scope]);
    assert_eq!(uprising["triggered_only"], true, "{uprising}");
    let suppress = &uprising["starters"][0];
    assert_eq!(suppress["kind"], "option");
    assert_eq!(suppress["id"], "peasant_demands");
    assert_eq!(suppress["option"], "suppress");
    assert!(
        suppress["tick"]
            .as_u64()
            .is_some_and(|tick| tick >= demanded)
    );
    if suppress["chosen"] == "suppress" {
        assert_eq!(suppress["started"], true);
    } else {
        assert_eq!(suppress["started"], false);
        assert_eq!(uprising["last_firing"], Value::Null);
    }

    // A chain behind a condition that did not hold for this country says so.
    let riots = replay.explain(failed, &["--event", "bread_riots", "--scope", &scope]);
    assert_eq!(riots["starters"][0]["id"], "harvest_failure", "{riots}");
    assert_eq!(riots["starters"][0]["started"], true);
}

#[test]
fn a_wrong_event_or_row_is_refused() {
    let replay = Replay::record("explain_events_refused");
    let tick = "10";
    for args in [
        ["--event", "no_such_event", "--scope", "country=0"],
        ["--event", "uprising", "--scope", "province=0"],
        ["--event", "uprising", "--scope", "country=100000"],
    ] {
        let mut all = vec!["explain", text(&replay.path), "--tick", tick];
        all.extend_from_slice(&args);
        all.extend_from_slice(&["--format", "json"]);
        let out = sandbox(&all);
        assert_ne!(out.code, 0, "{args:?}");
        assert_eq!(
            document(&out)["error"]["code"],
            "query.rejected",
            "{args:?}"
        );
    }
}
