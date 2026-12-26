//! The command line of the stress world on its smallest profile: it runs, replays, saves and
//! measures, its loads can be switched off one by one, and its options are checked.

mod common;

use common::*;
use stress::map::Atlas;
use stress::options::Load;

#[test]
fn run_replay_and_bench_work() {
    let dir = scratch("run-replay-bench");
    let map = map_file(&dir, 1_000);
    let replay = text(&dir.join("run.prvr"));
    let world = ["--map", &map, "--profile", "s1k"];

    let run = result(
        &[
            &world[..],
            &[
                "run",
                "--years",
                "1",
                "--seed",
                "3",
                "--replay-out",
                &replay,
            ],
        ]
        .concat(),
    );
    assert_eq!(run["game"]["id"], "stress-s1k");
    assert_eq!(number(&run, "/ticks_run"), 365);
    // Every actor sends a command a month (the last ones asked for would run in January);
    // the queue keeps firing.
    assert!(number(&run, "/commands/applied") >= 11 * 50);
    assert_eq!(number(&run, "/commands/rejected"), 0);
    assert!(number(&run, "/metrics/events_run") > 1_000);
    // `monthly` writes its 10,000 cohorts with one effect for each chunk of 1,024 rows: 12
    // months of 10 chunks on top of what the other loads apply.
    let idle_months = ["run", "--years", "1", "--seed", "3", "--without", "monthly"];
    let without = result(&[&world[..], &idle_months].concat());
    let effects = |run| number(run, "/metrics/effects_applied");
    assert_eq!(effects(&run) - effects(&without), 12 * 10);

    let again = result(&[&world[..], &["replay", &replay]].concat());
    assert_eq!(again["verified"], true);
    assert_eq!(number(&again, "/ticks_run"), 365);
    assert_eq!(hash(&again), hash(&run));

    let bench = result(&[&world[..], &["bench", "--ticks", "365", "--seed", "3"]].concat());
    assert_eq!(hash(&bench), hash(&run));
    // The queue keeps the length the profile gives it, plus at most one day's commands.
    let queued = number(&bench, "/memory/queue/events");
    assert!((1_000..1_000 + 50).contains(&queued), "{queued}");
    let systems: Vec<&str> = bench["systems"]
        .as_array()
        .expect("the systems")
        .iter()
        .filter_map(|system| system["name"].as_str())
        .collect();
    for name in ["march", "scatter", "monthly", "routes", "orders"] {
        assert!(systems.contains(&name), "{name}: {systems:?}");
    }
}

#[test]
fn a_resumed_save_goes_on_as_the_run_did() {
    let dir = scratch("resume");
    let map = map_file(&dir, 1_000);
    let save = text(&dir.join("half.prvs"));
    let world = ["--map", &map, "--profile", "s1k"];

    let whole = result(&[&world[..], &["run", "--ticks", "200"]].concat());
    result(&[&world[..], &["run", "--ticks", "100", "--save-out", &save]].concat());
    let rest = result(&[&world[..], &["run", "--ticks", "100", "--from-save", &save]].concat());
    assert_eq!(hash(&rest), hash(&whole));
}

#[test]
fn each_load_can_be_switched_off() {
    let dir = scratch("loads");
    let map = map_file(&dir, 1_000);
    let run = |extra: &[&str]| {
        let base = ["--map", &map, "--profile", "s1k", "run", "--ticks", "60"];
        result(&[&base[..], extra].concat())
    };

    let all = run(&[]);
    let mut hashes = vec![hash(&all)];
    let mut ids = vec![all["game"]["id"].to_string()];
    for load in Load::ALL {
        let without = run(&["--without", load.name()]);
        ids.push(without["game"]["id"].to_string());
        hashes.push(hash(&without));
    }
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), Load::ALL.len() + 1, "every load changes the id");
    hashes.sort();
    hashes.dedup();
    assert_eq!(
        hashes.len(),
        Load::ALL.len() + 1,
        "every load changes the run"
    );

    let idle = run(&["--without", "scatter,monthly,march,events,commands,paths"]);
    assert_eq!(number(&idle, "/metrics/effects_applied"), 0);
    assert_eq!(number(&idle, "/metrics/events_run"), 0);
    assert_eq!(number(&idle, "/commands/applied"), 0);
}

#[test]
fn an_axis_can_be_changed_on_its_own() {
    let dir = scratch("axes");
    let map = map_file(&dir, 1_000);
    let bench = result(&[
        "--map",
        &map,
        "--profile",
        "s1k",
        "--actors",
        "200",
        "--cohorts",
        "2000",
        "--queue",
        "5000",
        "bench",
        "--ticks",
        "31",
    ]);
    assert_eq!(bench["game"]["id"], "stress-s1k-a200-c2000-q5000");
    let rows = |table: &str| {
        let tables = bench["memory"]["tables"].as_array().expect("the tables");
        let found = tables.iter().find(|entry| entry["name"] == table);
        number(found.expect("the table"), "/rows")
    };
    assert_eq!(rows("province"), 1_000);
    assert_eq!(rows("actor"), 200);
    assert_eq!(rows("army"), 1_000);
    assert_eq!(rows("cohort"), 2_000);
    assert!(number(&bench, "/memory/queue/events") >= 5_000);
}

#[test]
fn a_world_with_every_change_autosaves() {
    let dir = scratch("autosave");
    let map = map_file(&dir, 1_000);
    let data = text(&dir.join("data"));
    let run = result(&[
        "--map",
        &map,
        "--profile",
        "s1k",
        "--actors",
        "200",
        "--cohorts",
        "2000",
        "--without",
        "scatter,monthly,march,events,commands,paths",
        "run",
        "--ticks",
        "40",
        "--autosave",
        "--data-dir",
        &data,
    ]);
    assert_eq!(number(&run, "/ticks_run"), 40);
}

#[test]
fn the_queue_fires_as_often_on_the_first_days_as_a_year_later() {
    let dir = scratch("steady");
    let map = map_file(&dir, 1_000);
    let events = |ticks: &str| {
        let out = result(&[
            "--map",
            &map,
            "--profile",
            "s1k",
            "--queue",
            "10000",
            "--without",
            "scatter,monthly,march,commands,paths",
            "run",
            "--ticks",
            ticks,
        ]);
        number(&out, "/metrics/events_run")
    };
    // 2 * queue / (horizon + 1) a day, for 30 days.
    let expected = 30 * 2 * 10_000 / 361;
    let near = expected * 9 / 10..=expected * 11 / 10;
    let first = events("30");
    let later = events("390") - events("360");
    assert!(near.contains(&first), "first days: {first}, {near:?}");
    assert!(near.contains(&later), "a year on: {later}, {near:?}");
}

#[test]
fn the_cohorts_stay_varied_in_a_save() {
    let dir = scratch("varied");
    let map = map_file(&dir, 1_000);
    let size = |cohorts: &str| {
        let save = dir.join(format!("{cohorts}.prvs"));
        result(&[
            "--map",
            &map,
            "--profile",
            "s1k",
            "--cohorts",
            cohorts,
            "run",
            "--years",
            "1",
            "--save-out",
            &text(&save),
        ]);
        std::fs::metadata(&save).expect("the save").len()
    };
    // 23 values from 0.0001 to 1000 each take about three bytes however they are packed.
    let per_cohort = (size("10000") - size("0")) / 10_000;
    assert!(per_cohort >= 23 * 2, "{per_cohort} bytes a cohort");
}

#[test]
fn a_save_of_one_world_does_not_open_in_another() {
    let dir = scratch("identity");
    let map = map_file(&dir, 1_000);
    let save = text(&dir.join("s1k.prvs"));
    result(&[
        "--map",
        &map,
        "--profile",
        "s1k",
        "run",
        "--ticks",
        "10",
        "--save-out",
        &save,
    ]);
    let out = stress(&[
        "--map",
        &map,
        "--profile",
        "s1k",
        "--without",
        "paths",
        "run",
        "--ticks",
        "10",
        "--from-save",
        &save,
        "--format",
        "json",
    ]);
    assert_eq!(document(&out)["error"]["code"], "save.identity_mismatch");
}

#[test]
fn a_wrong_world_is_refused_with_a_code() {
    let dir = scratch("wrong");
    let map = map_file(&dir, 1_000);
    let not_a_map = dir.join("not.pmap");
    std::fs::write(&not_a_map, b"not a map").expect("written");
    let not_a_map = text(&not_a_map);
    let code = |args: &[&str]| {
        let out = stress(&[args, &["--format", "json"]].concat());
        assert_ne!(out.code, 0, "{args:?}");
        document(&out)["error"]["code"]
            .as_str()
            .expect("a code")
            .to_owned()
    };
    let run = ["run", "--ticks", "1"];
    let with = |options: &[&str]| code(&[options, &run[..]].concat());

    assert_eq!(with(&["--profile", "s2k"]), "usage.invalid_arguments");
    assert_eq!(
        with(&["--map", &map, "--profile", "s5k"]),
        "usage.invalid_arguments"
    );
    assert_eq!(with(&["--map", "absent.pmap"]), "io.read_failed");
    assert_eq!(with(&["--map", &not_a_map]), "game.setup_failed");
    assert_eq!(with(&["--map", &map]), "game.setup_failed");
    assert_eq!(with(&["--profile", "s1k"]), "game.setup_failed");
    assert_eq!(
        with(&["--map", &map, "--profile", "s1k", "--actors", "900"]),
        "game.setup_failed"
    );
}

#[test]
fn the_commands_that_build_no_world_need_no_map() {
    result(&["validate"]);
    result(&["capabilities"]);
    let out = stress(&["--help"]);
    assert_eq!(out.code, 0);
    assert!(out.stdout.contains("--profile <NAME>"), "{}", out.stdout);
}

#[test]
fn a_route_that_does_not_exist_is_an_answer() {
    let map = map(1_000);
    let land = map.land().to_vec();
    let water = (0..1_000u32)
        .find(|row| !land.contains(row))
        .expect("the map has water");
    assert!(map.neighbours(water).is_empty());
    let atlas = Atlas::new(map, 1 << 20);
    assert!(atlas.route_cost(land[0], land[1]).is_some());
    assert_eq!(atlas.route_cost(land[0], water), None);
}
