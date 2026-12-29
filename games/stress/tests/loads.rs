//! The `ai` and `knowledge` loads on the smallest profile: they are switched on, run with
//! the rest, replay, resume from a save, also into other content, and an actor decides on
//! what it knows.

mod common;

use std::sync::Arc;

use common::*;
use parva_ai::{DecisionTracer, TurnKind, Verdict};
use parva_cli::{DEFAULT_SCENARIO, Game, SimStart};
use parva_content::{DiskSource, Vfs};
use parva_sim::Source;
use stress::options::Load;
use stress::{Profile, Scenario, StressGame};

/// Every actor of `s1k`.
const ACTORS: u64 = 50;

fn world(map: &str) -> [&str; 6] {
    ["--map", map, "--profile", "s1k", "--with", "ai,knowledge"]
}

#[test]
fn a_year_with_both_loads_gives_orders_replays_and_measures() {
    let dir = scratch("loads-year");
    let map = map_file(&dir, 1_000);
    let replay = text(&dir.join("run.prvr"));
    let world = world(&map);

    let run = result(
        &[
            &world[..],
            &["run", "--years", "1", "--replay-out", &replay],
        ]
        .concat(),
    );
    assert_eq!(run["game"]["id"], "stress-s1k-oak");
    let without = ["--map", &map, "--profile", "s1k", "run", "--years", "1"];
    let without = result(&without);
    // Five orders a month from every actor, beside the one command the `commands` load
    // sends for it; the few refused ones are claims of a holder's last provinces.
    let orders = number(&run, "/commands/applied") + number(&run, "/commands/rejected")
        - number(&without, "/commands/applied");
    assert_eq!(number(&without, "/commands/rejected"), 0);
    assert!(
        (ACTORS * 5 * 10..=ACTORS * 5 * 12).contains(&orders),
        "{orders}"
    );
    assert!(number(&run, "/commands/rejected") * 10 < orders);
    let failures = run["row_failures"].as_array();
    assert!(failures.is_none_or(Vec::is_empty), "{failures:?}");

    let again = result(&[&world[..], &["replay", &replay]].concat());
    assert_eq!(again["verified"], true);
    assert_eq!(hash(&again), hash(&run));

    let bench = result(&[&world[..], &["bench", "--years", "1"]].concat());
    assert_eq!(hash(&bench), hash(&run));
    let names: Vec<&str> = bench["systems"]
        .as_array()
        .expect("the systems")
        .iter()
        .filter_map(|system| system["name"].as_str())
        .collect();
    for name in ["ai", "ai.strategy", "knowledge:province", "knowledge:actor"] {
        assert!(names.contains(&name), "{name}: {names:?}");
    }
    let rows = |table: &str| {
        let tables = bench["memory"]["tables"].as_array().expect("the tables");
        let found = tables.iter().find(|entry| entry["name"] == table);
        number(found.expect("the table"), "/rows")
    };
    // 32 frames of one column chunk each.
    assert_eq!(rows("province_frames"), 32 * 1024);
    assert_eq!(rows("actor_frames"), 32 * 1024);
    assert!(rows("ai_goal") > 0 && rows("ai_goal") <= ACTORS * 8);
    assert!(rows("ai_memory") <= ACTORS * 32);
}

#[test]
fn each_optional_load_changes_the_run_and_is_off_unless_asked_for() {
    let dir = scratch("loads-optional");
    let map = map_file(&dir, 1_000);
    let run = |extra: &[&str]| {
        let base = ["--map", &map, "--profile", "s1k", "run", "--ticks", "70"];
        result(&[&base[..], extra].concat())
    };

    let none = run(&[]);
    assert_eq!(none["game"]["id"], "stress-s1k");
    let mut hashes = vec![hash(&none)];
    for (loads, id) in [
        ("ai", "stress-s1k-oa"),
        ("knowledge", "stress-s1k-ok"),
        ("ai,knowledge", "stress-s1k-oak"),
    ] {
        let with = run(&["--with", loads]);
        assert_eq!(with["game"]["id"], id);
        hashes.push(hash(&with));
    }
    hashes.sort();
    hashes.dedup();
    assert_eq!(hashes.len(), 4, "every choice changes the run");

    let taken_back = run(&["--with", "ai,knowledge", "--without", "ai,knowledge"]);
    assert_eq!(hash(&taken_back), hash(&none));
}

#[test]
fn a_save_with_waiting_orders_resumes_as_the_run_did_and_into_other_content() {
    let dir = scratch("loads-resume");
    let map = map_file(&dir, 1_000);
    let save = text(&dir.join("half.prvs"));
    let world = world(&map);

    let whole = result(&[&world[..], &["run", "--ticks", "200"]].concat());
    result(&[&world[..], &["run", "--ticks", "100", "--save-out", &save]].concat());
    let resume = ["run", "--ticks", "100", "--from-save", &save];
    let rest = result(&[&world[..], &resume].concat());
    assert_eq!(hash(&rest), hash(&whole));

    // Other content: one profile under another id and with another weight. The waiting
    // orders name rows, so they are carried over.
    let layer = dir.join("other");
    std::fs::create_dir_all(&layer).expect("the layer directory");
    for file in ["tuning.jsonc", "ai.jsonc"] {
        let base = concat!(env!("CARGO_MANIFEST_DIR"), "/content/base/");
        let mut content = std::fs::read_to_string(format!("{base}{file}")).expect("the content");
        content = content
            .replace("\"restless\"", "\"bold\"")
            .replace("\"weight\": 130", "\"weight\": 150");
        std::fs::write(layer.join(file), content).expect("the content is written");
    }
    let layer = text(&layer);
    let other = result(&[&world[..], &resume, &["--content", &layer]].concat());
    assert_eq!(other["content_changed"], true);
    assert_eq!(number(&other, "/ticks_run"), 100);

    // The first tick after the load applies what was waiting, under either content: the
    // orders of at least one actor, beside the command or two of the `commands` load.
    let applied = |ticks: &str, more: &[&str]| {
        let args = ["run", "--ticks", ticks, "--from-save", &save];
        let run = result(&[&world[..], &args, more].concat());
        number(&run, "/commands/applied")
    };
    let content = ["--content", layer.as_str()];
    let waiting = applied("1", &content) - applied("0", &content);
    assert!(waiting > 5, "{waiting}");
    assert_eq!(waiting, applied("1", &[]) - applied("0", &[]));
}

/// The content of the game, built from its own layer.
fn content(game: &StressGame) -> parva_content::ContentDb {
    let mut vfs = Vfs::new();
    for layer in game.default_content_layers() {
        let source = DiskSource::new(&layer.path).expect("the layer opens");
        vfs.add_layer(layer.name, source)
            .expect("the layer is added");
    }
    let compiler = game.content_compiler().expect("the compiler builds");
    compiler.build(&vfs).expect("the content is valid").db
}

/// The sources and the oldest age of what the last operation turn of actor `0` read, with
/// the orders it gave, after `ticks` ticks of `scenario`.
fn read_by_the_first_actor(scenario: Scenario, ticks: u64) -> (Vec<Source>, u64, usize) {
    let game = StressGame::new(Some(scenario), Some(map(1_000)));
    let start = SimStart::New {
        scenario: DEFAULT_SCENARIO,
    };
    let mut sim = game
        .build_sim(&content(&game), SEED, start)
        .expect("the world builds");
    sim.set_strict(true);
    let tracer = Arc::new(DecisionTracer::new("actor", 0, None));
    sim.set_probe(Some(tracer.clone()));
    let mut turns = Vec::new();
    for _ in 0..ticks {
        sim.step().expect("the tick runs");
        turns.extend(
            tracer
                .turns()
                .into_iter()
                .filter(|turn| turn.kind == TurnKind::Operation),
        );
    }
    let turn = turns.pop().expect("actor 0 took an operation turn");
    let reads: Vec<_> = turn
        .candidates
        .iter()
        .flat_map(|candidate| &candidate.reads)
        .collect();
    let chosen = turn
        .candidates
        .iter()
        .filter(|candidate| candidate.verdict == Verdict::Chosen)
        .count();
    let sources = reads.iter().map(|read| read.source).collect();
    let oldest = reads.iter().map(|read| read.age).max().unwrap_or(0);
    (sources, oldest, chosen)
}

#[test]
fn an_actor_decides_on_news_under_the_knowledge_load() {
    let both = Scenario::new(Profile::S1k)
        .with(Load::Ai)
        .with(Load::Knowledge);

    let (sources, oldest, chosen) = read_by_the_first_actor(both.clone(), 100);
    assert!(sources.contains(&Source::Report), "{sources:?}");
    assert!(oldest > 0);
    assert_eq!(chosen, 5);

    let (sources, oldest, chosen) = read_by_the_first_actor(both.without(Load::Knowledge), 100);
    assert!(sources.iter().all(|source| *source == Source::Live));
    assert_eq!((oldest, chosen), (0, 5));
}
