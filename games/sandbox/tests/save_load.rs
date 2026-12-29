//! Save and load (ADR-018): a game saved at fifty years and loaded again plays on
//! to the same hundredth year as one that never stopped.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::*;
use parva_cli::{Game, SimStart};
use parva_content::ContentDb;
use parva_det::{CanonWriter, Fx};
use parva_save::{
    Expect, Limits, ManifestEntry, ReplayStart, SaveError, SaveIdentity, SaveOptions, SimResume,
    dump_json, encode_sim, encode_snapshot, load_save, load_save_file, read_replay_file,
    read_save_header, write_replay_file,
};
use parva_sim::{
    Chosen, EVENT_NONE_OPTION, EventHistoryTable, EventKind, PendingChoiceTable, RowId, Sim, World,
    encode_chosen,
};
use sandbox::SandboxGame;
use sandbox::sim::assemble;
use sandbox::sim::commands::{SetController, issuer_of};
use sandbox::sim::events::EVENT_M1_CONTENT;
use sandbox::sim::map::graph;
use sandbox::sim::tables::{CountryTable, ProvinceFrameTable, ProvinceTable};
use serde_json::{Value, json};

fn identity(db: &parva_content::ContentDb) -> SaveIdentity {
    SaveIdentity {
        game_id: SandboxGame.id().to_owned(),
        game_version: SandboxGame.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: SandboxGame.map_fingerprint(),
    }
}

fn expect(db: &parva_content::ContentDb) -> Expect {
    Expect {
        game_id: Some(SandboxGame.id().to_owned()),
        content_fingerprint: Some(*db.fingerprint().as_bytes()),
        map_fingerprint: Some(SandboxGame.map_fingerprint()),
    }
}

/// Builds a simulation around a loaded save and restores what lives outside the world.
fn resume(db: &parva_content::ContentDb, loaded: parva_save::LoadedSave) -> Sim {
    let mut sim = SandboxGame
        .build_sim(
            db,
            loaded.resume.seed,
            SimStart::Loaded {
                world: loaded.world,
            },
        )
        .expect("the loaded world builds a simulation");
    loaded.resume.apply_to(&mut sim);
    sim
}

#[test]
fn a_game_saved_after_fifty_years_plays_on_to_the_same_hundredth_year() {
    let db = base_db();
    let mut original = new_sim(&db, SEED);
    original
        .run_until(ticks_for_years(50))
        .expect("fifty years run");
    // Save on the first day from the fiftieth year on that has events waiting in
    // the queue, so the save has to carry them over.
    while original.world().events().is_empty() {
        original.step().expect("the days run");
        assert!(
            original.tick() < ticks_for_years(51),
            "no event was scheduled in the fiftieth year"
        );
    }
    let saved_tick = original.tick();
    let saved_hash = original.world().hash();

    let registry = SandboxGame
        .content_registry(&db)
        .expect("the registry builds");
    let bytes = encode_sim(
        &original,
        &identity(&db),
        &registry,
        &SaveOptions::default(),
    )
    .expect("the save encodes");
    let loaded =
        load_save(bytes, &registry, &expect(&db), &Limits::default()).expect("the save loads");
    assert_eq!(loaded.header.tick, saved_tick);
    assert_eq!(loaded.header.world_hash, saved_hash);
    assert_eq!(loaded.header.seed, SEED);
    assert_eq!(
        loaded.world.hash(),
        saved_hash,
        "the restored world hashes as the saved one did"
    );
    assert_eq!(loaded.resume, SimResume::of(&original));

    let mut loaded_sim = resume(&db, loaded);
    assert_eq!(loaded_sim.tick(), saved_tick);

    // The original never stopped; the loaded one starts again from the save.
    original
        .run_until(ticks_for_years(100))
        .expect("the second half runs");
    loaded_sim
        .run_until(ticks_for_years(100))
        .expect("the second half runs after loading");
    assert_eq!(
        loaded_sim.world().hash(),
        original.world().hash(),
        "loaded {:#018x}, uninterrupted {:#018x}",
        loaded_sim.world().hash(),
        original.world().hash()
    );
    assert_eq!(
        loaded_sim.world().table_hashes(),
        original.world().table_hashes()
    );
    // Every tick after the save hashed alike, not just the last.
    let after_save = |sim: &Sim| -> Vec<(u64, u64)> {
        sim.hash_log()
            .entries()
            .iter()
            .filter(|entry| entry.tick >= saved_tick)
            .map(|entry| (entry.tick, entry.hash))
            .collect()
    };
    assert_eq!(after_save(&loaded_sim), after_save(&original));
}

#[test]
fn a_save_written_by_the_command_line_loads_and_plays_on() {
    let dir = scratch("save_cli");
    let file = dir.join("fifty.prvs");
    let out = sandbox(&[
        "run",
        "--headless",
        "--years",
        "50",
        "--seed",
        "1",
        "--save-out",
        text(&file),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["result"]["files"][0]["kind"], "save");

    let db = base_db();
    let registry = SandboxGame
        .content_registry(&db)
        .expect("the registry builds");
    let header = read_save_header(&file, &Limits::default()).expect("the header reads");
    assert_eq!(header.game_id, "sandbox");
    assert_eq!(header.tick, ticks_for_years(50));
    assert_eq!(
        header.content_fingerprint,
        *db.fingerprint().as_bytes(),
        "the save names the content it was made with"
    );
    assert_eq!(header.map_fingerprint, SandboxGame.map_fingerprint());

    let loaded =
        load_save_file(&file, &registry, &expect(&db), &Limits::default()).expect("the file loads");
    let mut sim = resume(&db, loaded);
    sim.run_until(ticks_for_years(100))
        .expect("the second half runs");

    let mut uninterrupted = new_sim(&db, SEED);
    uninterrupted
        .run_until(ticks_for_years(100))
        .expect("a century runs");
    assert_eq!(sim.world().hash(), uninterrupted.world().hash());
}

#[test]
fn a_damaged_save_is_refused_without_a_panic() {
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    sim.run_until(ticks_for_years(1)).expect("a year runs");
    let registry = SandboxGame
        .content_registry(&db)
        .expect("the registry builds");
    let bytes = encode_sim(&sim, &identity(&db), &registry, &SaveOptions::default())
        .expect("the save encodes");

    let mut flipped = bytes.clone();
    let middle = flipped.len() / 2;
    flipped[middle] ^= 0x5a;
    assert!(load_save(flipped, &registry, &Expect::default(), &Limits::default()).is_err());

    let truncated = bytes[..bytes.len() / 3].to_vec();
    assert!(load_save(truncated, &registry, &Expect::default(), &Limits::default()).is_err());
}

/// The AI's orders wait one tick boundary in the world's event queue, so a save
/// taken in between carries them: the game it resumes is the one that never stopped.
#[test]
fn a_save_taken_while_ai_orders_wait_for_their_boundary_plays_on_the_same() {
    let db = base_db();
    let mut original = new_sim(&db, SEED);
    original.run_until(ticks_for_years(1)).expect("a year runs");
    let waiting = |sim: &Sim| {
        sim.world()
            .events()
            .iter()
            .any(|event| event.kind == EventKind::INTERNAL_COMMAND)
    };
    while !waiting(&original) {
        original.step().expect("the days run");
        assert!(original.tick() < ticks_for_years(2), "the AI never asked");
    }
    let logged = original.command_log().len();
    let registry = SandboxGame
        .content_registry(&db)
        .expect("the registry builds");
    let bytes = encode_sim(
        &original,
        &identity(&db),
        &registry,
        &SaveOptions::default(),
    )
    .expect("the save encodes");
    let loaded =
        load_save(bytes, &registry, &expect(&db), &Limits::default()).expect("the save loads");
    assert!(
        loaded
            .world
            .events()
            .iter()
            .any(|event| event.kind == EventKind::INTERNAL_COMMAND),
        "the waiting orders came back with the world"
    );
    let mut resumed = resume(&db, loaded);

    original
        .run_until(ticks_for_years(3))
        .expect("the original plays on");
    resumed
        .run_until(ticks_for_years(3))
        .expect("the resumed game plays on");
    assert_eq!(original.world().hash(), resumed.world().hash());
    assert_eq!(
        &original.command_log().records()[logged..],
        resumed.command_log().records(),
        "the orders that were waiting in the save ran after the load"
    );
}

// --- other content (ADR-018): the save follows its ids ----------------------------

/// A copy of the base content in `dir`, `file` rewritten by `change`.
fn changed_content(dir: &Path, file: &str, change: impl FnOnce(String) -> String) -> PathBuf {
    let layer = dir.join("base");
    fs::create_dir_all(&layer).expect("the layer directory");
    for entry in fs::read_dir(base_layer()).expect("the base layer") {
        let path = entry.expect("an entry").path();
        // The content files are at the top; `l10n/` holds no content.
        if path.is_dir() {
            continue;
        }
        let name = path.file_name().expect("a file name");
        fs::copy(&path, layer.join(name)).expect("the file is copied");
    }
    let target = layer.join(file);
    let text = fs::read_to_string(&target).expect("the file reads");
    fs::write(&target, change(text)).expect("the file is written");
    layer
}

/// Cuts the definition of event `id` out of `text`: the rest, and the definition.
fn cut_event(text: &str, id: &str) -> (String, String) {
    const START: &str = "    { \"kind\": \"event\"";
    let start = text
        .find(&format!("{START}, \"id\": \"{id}\""))
        .unwrap_or_else(|| panic!("no event `{id}`"));
    let end = text[start + START.len()..]
        .find(START)
        .map(|at| start + START.len() + at)
        .unwrap_or_else(|| text.rfind("  ],").expect("the list ends"));
    (
        format!("{}{}", &text[..start], &text[end..]),
        text[start..end].to_owned(),
    )
}

/// The events in another order, with one the old content did not have.
fn reordered_events(text: String) -> String {
    const NEW_EVENT: &str = r#"    { "kind": "event", "id": "a_new_event",
      "data": {
        "title": "event.war_fever.title",
        "scope": "actor",
        "triggered_only": true,
        "immediate": [{ "op": "add", "target": "actor.stability", "value": "1" }],
      } },
"#;
    let (rest, last) = cut_event(&text, "uprising");
    rest.replacen(
        "\"definitions\": [\n",
        &format!("\"definitions\": [\n{NEW_EVENT}{last}"),
        1,
    )
}

/// A game in which every country is played by hand, so that choices wait for an
/// answer and no order of the AI (whose payload no save can follow) is queued.
fn player_sim(db: &ContentDb) -> Sim {
    let mut sim = new_sim(db, SEED);
    let snapshot = sim.snapshot();
    let countries = snapshot.table::<CountryTable>().expect("the country table");
    for country in countries.ids() {
        let command = SetController { country, ai: false };
        sim.submit(issuer_of(country), 1, command)
            .expect("the command is accepted");
    }
    sim.step().expect("a day runs");
    sim
}

/// Runs until an event and a choice are both waiting.
fn until_waiting(sim: &mut Sim) {
    loop {
        sim.step().expect("a day runs");
        let queued = sim
            .world()
            .events()
            .iter()
            .any(|event| event.kind == EventKind::FIRE);
        let open = sim
            .world()
            .table::<PendingChoiceTable>()
            .is_some_and(|pending| pending.ids().next().is_some());
        if queued && open {
            return;
        }
        assert!(sim.tick() < ticks_for_years(40), "nothing is ever waiting");
    }
}

fn event_id(db: &ContentDb, index: u32) -> String {
    db.kind("event")
        .and_then(|kind| kind.iter().nth(index as usize))
        .expect("an event of the content")
        .id()
        .to_owned()
}

/// The queued firings as `(tick, event id, row)`.
fn queued(world: &World, db: &ContentDb) -> Vec<(u64, String, u64)> {
    let mut found: Vec<_> = world
        .events()
        .iter()
        .filter(|event| event.kind == EventKind::FIRE)
        .map(|event| {
            let def = u32::from_le_bytes(event.payload[..4].try_into().expect("an index"));
            let row = u64::from_le_bytes(event.payload[4..12].try_into().expect("a row"));
            (event.handle.tick, event_id(db, def), row)
        })
        .collect();
    found.sort();
    found
}

/// The open choices as `(event id, row, deadline, default option)`.
fn open_choices(world: &World, db: &ContentDb) -> Vec<(String, u64, u64, u32)> {
    let pending = world.table::<PendingChoiceTable>().expect("the choices");
    pending
        .ids()
        .map(|id| {
            (
                event_id(db, pending.get_def(id).expect("a definition")),
                pending.get_scope(id).expect("a row"),
                pending.get_deadline(id).expect("a deadline"),
                pending.get_default_option(id).expect("a default"),
            )
        })
        .collect()
}

/// What fired as `(tick, event id, row, option)`.
fn fired(world: &World, db: &ContentDb) -> Vec<(u64, String, u64, u32)> {
    let history = world.table::<EventHistoryTable>().expect("the history");
    history
        .ids()
        .map(|id| {
            (
                history.get_tick(id).expect("a tick"),
                event_id(db, history.get_def(id).expect("a definition")),
                history.get_scope(id).expect("a row"),
                history.get_option(id).expect("an option"),
            )
        })
        .collect()
}

fn save_of(sim: &Sim, db: &ContentDb) -> Vec<u8> {
    let registry = SandboxGame
        .content_registry(db)
        .expect("the registry builds");
    encode_sim(sim, &identity(db), &registry, &SaveOptions::default()).expect("the save encodes")
}

fn load_into(bytes: Vec<u8>, db: &ContentDb) -> Result<parva_save::LoadedSave, SaveError> {
    let registry = SandboxGame
        .content_registry(db)
        .expect("the registry builds");
    load_save(bytes, &registry, &expect(db), &Limits::default())
}

#[test]
fn waiting_events_and_choices_keep_their_identity_in_reordered_content() {
    let dir = scratch("save_reordered");
    let db = base_db();
    let changed = build_db(&[changed_content(&dir, "events.jsonc", reordered_events)]);
    let index = |db: &ContentDb, id: &str| db.events().and_then(|set| set.index_of(id));
    assert_ne!(
        index(&db, "harvest_failure"),
        index(&changed, "harvest_failure"),
        "the order has to change, or this test shows nothing"
    );

    let mut original = player_sim(&db);
    until_waiting(&mut original);
    let loaded = load_into(save_of(&original, &db), &changed).expect("the ids are all there");
    let report = loaded.migration.as_ref().expect("other content");
    assert!(report.content_fingerprint_accepted);
    let waiting = queued(original.world(), &db);
    let choices = open_choices(original.world(), &db);
    assert_eq!(queued(&loaded.world, &changed), waiting);
    assert_eq!(open_choices(&loaded.world, &changed), choices);
    assert_eq!(fired(&loaded.world, &changed), fired(original.world(), &db));

    // They fire as what they were: play both past the last deadline and firing.
    let end = choices
        .iter()
        .map(|choice| choice.2)
        .chain(waiting.iter().map(|event| event.0))
        .max()
        .expect("something waits")
        + 2;
    let before = fired(original.world(), &db).len();
    let mut resumed = resume(&changed, loaded);
    original.run_until(end).expect("the original plays on");
    resumed.run_until(end).expect("the resumed game plays on");
    // What the waiting events started, and how the waiting choices were answered.
    let of = |world: &World, db: &ContentDb| {
        let history = fired(world, db);
        let (old, new) = history.split_at(before);
        let firings: Vec<_> = waiting
            .iter()
            .filter(|(tick, id, row)| {
                new.iter()
                    .any(|entry| entry.0 >= *tick && (&entry.1, entry.2) == (id, *row))
            })
            .cloned()
            .collect();
        let answers: Vec<_> = old
            .iter()
            .filter(|entry| {
                choices
                    .iter()
                    .any(|(id, row, ..)| (id, *row) == (&entry.1, entry.2))
            })
            .cloned()
            .collect();
        (firings, answers)
    };
    let (firings, answers) = of(resumed.world(), &changed);
    assert!(!firings.is_empty(), "no waiting event fired");
    assert!(
        answers.iter().any(|answer| answer.3 != EVENT_NONE_OPTION),
        "no waiting choice was answered"
    );
    assert_eq!((firings, answers), of(original.world(), &db));
}

#[test]
fn a_save_that_uses_a_deleted_event_is_refused_with_its_id() {
    let dir = scratch("save_deleted");
    let db = base_db();
    let mut sim = player_sim(&db);
    sim.run_until(ticks_for_years(5)).expect("five years run");
    // An event that fired and that no other event starts, so the rest compiles.
    let gone = fired(sim.world(), &db)
        .into_iter()
        .map(|entry| entry.1)
        .find(|id| !["bread_riots", "peasant_demands", "uprising"].contains(&id.as_str()))
        .expect("something was drawn");
    let bytes = save_of(&sim, &db);
    let layer = changed_content(&dir, "events.jsonc", |text| cut_event(&text, &gone).0);

    let error = load_into(bytes.clone(), &build_db(std::slice::from_ref(&layer))).unwrap_err();
    assert!(
        matches!(&error, SaveError::MissingContentId { kind, id } if kind == "event" && *id == gone),
        "{error}"
    );

    let save = dir.join("five.prvs");
    fs::write(&save, bytes).expect("the save is written");
    let out = sandbox(&[
        "run",
        "--ticks",
        "1",
        "--from-save",
        text(&save),
        "--content",
        text(&layer),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, parva_cli::exit::CONTAINER, "{}", out.stdout);
    let error = document(&out)["error"].clone();
    assert_eq!(error["code"], "save.missing_content_id");
    let message = error["message"].as_str().expect("a message");
    assert!(message.contains(&format!("`{gone}`")), "{message}");
}

#[test]
fn a_save_that_uses_a_deleted_country_is_refused_with_its_id() {
    let dir = scratch("save_country");
    let db = base_db();
    let save = dir.join("day.prvs");
    fs::write(&save, save_of(&new_sim(&db, SEED), &db)).expect("the save is written");
    let layer = changed_content(&dir, "countries.jsonc", |text| {
        text.lines()
            .filter(|line| !line.contains("\"id\": \"bel\""))
            .collect::<Vec<_>>()
            .join("\n")
    });
    let out = sandbox(&[
        "run",
        "--ticks",
        "1",
        "--from-save",
        text(&save),
        "--content",
        text(&layer),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, parva_cli::exit::CONTAINER, "{}", out.stdout);
    let error = document(&out)["error"].clone();
    assert_eq!(error["code"], "save.missing_content_id");
    let message = error["message"].as_str().expect("a message");
    assert!(message.contains("`bel`"), "{message}");
}

fn run_json(args: &[&str]) -> Value {
    let mut all = vec!["run", "--format", "json"];
    all.extend_from_slice(args);
    let out = sandbox(&all);
    assert_eq!(out.code, 0, "{}", out.stdout);
    document(&out)["result"].clone()
}

#[test]
fn a_resumed_run_ends_where_the_uninterrupted_one_does_and_says_what_changed() {
    let dir = scratch("save_resumed");
    let save = dir.join("first.prvs");
    let first = run_json(&["--years", "1", "--save-out", text(&save)]);
    assert_eq!(first["content_changed"], false);

    let resumed = run_json(&["--years", "4", "--from-save", text(&save)]);
    assert_eq!(resumed["content_changed"], false);
    let whole = run_json(&["--years", "5"]);
    assert_eq!(resumed["final_hash"], whole["final_hash"]);

    // The same save with the events reordered: it loads, says so, and the
    // replay of that run reproduces it.
    let layer = changed_content(&dir, "events.jsonc", reordered_events);
    let replay = dir.join("changed.prvr");
    let args = [
        "--years",
        "1",
        "--from-save",
        text(&save),
        "--content",
        text(&layer),
    ];
    let mut recorded = args.to_vec();
    recorded.extend(["--replay-out", text(&replay)]);
    let changed = run_json(&recorded);
    assert_eq!(changed["content_changed"], true);
    let out = sandbox(&[
        "replay",
        text(&replay),
        "--content",
        text(&layer),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert_eq!(document(&out)["result"]["verified"], true);

    let mut told = vec!["run"];
    told.extend(args);
    let out = sandbox(&told);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("other content"), "{}", out.stdout);
}

/// The content id tables a save carries.
fn id_tables(path: &Path) -> Value {
    let bytes = fs::read(path).expect("the save reads");
    dump_json(bytes, &Limits::default()).expect("the save dumps")["content_ids"].clone()
}

#[test]
fn autosaves_are_written_with_the_content_ids_and_load_back() {
    let dir = scratch("save_autosave");
    let data = dir.join("data");
    let watched = run_json(&[
        "--ticks",
        "100",
        "--autosave",
        "--data-dir",
        text(&data),
        "--set",
        "autosave.interval_ticks=30",
    ]);
    assert_eq!(watched["autosave"]["failures"], json!([]));
    let mut paths: Vec<String> = watched["autosave"]["saves"]
        .as_array()
        .expect("the autosaves")
        .iter()
        .map(|save| save["path"].as_str().expect("a path").to_owned())
        .collect();
    assert!(!paths.is_empty());
    paths.push(
        watched["autosave"]["exit_save"]
            .as_str()
            .expect("an exit save")
            .to_owned(),
    );
    for path in paths {
        let ids = id_tables(Path::new(&path));
        assert!(
            ids["event"].as_array().is_some_and(|ids| !ids.is_empty()),
            "{path}: {ids}"
        );
        let header = read_save_header(Path::new(&path), &Limits::default()).expect("the header");
        let ticks = (100 - header.tick).to_string();
        let resumed = run_json(&["--ticks", &ticks, "--from-save", &path]);
        assert_eq!(resumed["final_hash"], watched["final_hash"], "{path}");
    }
}

// --- options, which the tables and the queue store by position ------------------------

/// Where the two options of `peasant_demands` start and where their list ends.
fn option_blocks(text: &str) -> (usize, usize, usize) {
    let block = |id: &str| {
        text.find(&format!("          {{ \"id\": \"{id}\""))
            .unwrap_or_else(|| panic!("no option `{id}`"))
    };
    let (first, second) = (block("concede"), block("suppress"));
    let end = second + text[second..].find("        ],\n").expect("the list ends");
    (first, second, end)
}

fn swapped_options(text: String) -> String {
    let (first, second, end) = option_blocks(&text);
    [
        &text[..first],
        &text[second..end],
        &text[first..second],
        &text[end..],
    ]
    .concat()
}

fn without_suppress(text: String) -> String {
    let (_, second, end) = option_blocks(&text);
    [&text[..second], &text[end..]].concat()
}

/// The id of option `option` of the event at `def`.
fn option_id(db: &ContentDb, def: u32, option: u32) -> String {
    let event = db.events().and_then(|set| set.get(def)).expect("an event");
    event.options()[option as usize].id().to_owned()
}

/// A save in which a choice of `peasant_demands` is open or, with `answered`,
/// in which the answer `suppress` waits in the queue in its place.
fn save_with_choice(db: &ContentDb, answered: bool) -> Vec<u8> {
    let mut sim = player_sim(db);
    while sim
        .world()
        .table::<PendingChoiceTable>()
        .is_none_or(|pending| pending.ids().next().is_none())
    {
        sim.step().expect("a day runs");
        assert!(sim.tick() < ticks_for_years(40), "no choice is ever open");
    }
    let bytes = save_of(&sim, db);
    if !answered {
        return bytes;
    }
    let loaded = load_into(bytes, db).expect("the save loads");
    let mut world = loaded.world;
    let pending = world
        .table_mut::<PendingChoiceTable>()
        .expect("the choices");
    let id = pending.ids().next().expect("an open choice");
    let choice = pending.remove(id).expect("it is there");
    let suppress = (0..2)
        .find(|option| option_id(db, choice.def, *option) == "suppress")
        .expect("the option");
    let answer = encode_chosen(Chosen {
        def: choice.def,
        scope: choice.scope,
        history: choice.history.to_raw(),
        option: suppress,
    });
    world.schedule_event(
        world.tick() + 1,
        u64::from(choice.def),
        EventKind::CHOICE_CHOSEN,
        answer,
    );
    let registry = SandboxGame
        .content_registry(db)
        .expect("the registry builds");
    encode_snapshot(
        &world.snapshot(),
        &loaded.resume,
        &identity(db),
        &registry,
        &SaveOptions::default(),
    )
    .expect("the save encodes")
}

type Outcome = (Vec<(u32, Fx, Fx)>, Vec<(String, u64, String)>);

/// What the countries hold and which options were taken, 200 days after the save.
fn play(bytes: Vec<u8>, db: &ContentDb) -> Outcome {
    let loaded = load_into(bytes, db).expect("every option is there");
    let end = loaded.world.tick() + 200;
    let mut sim = resume(db, loaded);
    sim.run_until(end).expect("the game plays on");
    let countries = sim
        .world()
        .table::<CountryTable>()
        .expect("the country table");
    let held = countries
        .ids()
        .map(|id| {
            (
                countries.get_tag(id).expect("a tag"),
                countries.get_treasury(id).expect("a treasury"),
                countries.get_stability(id).expect("a stability"),
            )
        })
        .collect();
    let history = sim
        .world()
        .table::<EventHistoryTable>()
        .expect("the history");
    let taken = history
        .ids()
        .filter_map(|id| {
            let option = history.get_option(id).expect("an option");
            let def = history.get_def(id).expect("a definition");
            (option != EVENT_NONE_OPTION).then(|| {
                (
                    event_id(db, def),
                    history.get_scope(id).expect("a row"),
                    option_id(db, def, option),
                )
            })
        })
        .collect();
    (held, taken)
}

#[test]
fn a_waiting_choice_and_answer_take_the_same_option_in_reordered_options() {
    let db = base_db();
    let dir = scratch("save_options_reordered");
    let changed = build_db(&[changed_content(&dir, "events.jsonc", swapped_options)]);
    // The open choice takes its default at the deadline; the queued answer is
    // the other option.
    for (answered, expected) in [(false, "concede"), (true, "suppress")] {
        let bytes = save_with_choice(&db, answered);
        let (held, taken) = play(bytes.clone(), &changed);
        assert_eq!(
            taken.first().map(|entry| entry.2.as_str()),
            Some(expected),
            "{taken:?}"
        );
        assert_eq!((held, taken), play(bytes, &db));
    }
}

#[test]
fn a_save_that_uses_a_deleted_option_is_refused_with_its_id() {
    let db = base_db();
    let dir = scratch("save_options_deleted");
    let changed = build_db(&[changed_content(&dir, "events.jsonc", without_suppress)]);
    for answered in [false, true] {
        let error =
            load_into(save_with_choice(&db, answered), &changed).expect_err("the option is gone");
        assert!(
            matches!(&error, SaveError::MissingContentId { kind, id }
                if kind == "event option" && id == "peasant_demands/suppress"),
            "{error}"
        );
    }
}

#[test]
fn a_deleted_option_left_only_in_the_history_loads_as_no_option() {
    let db = base_db();
    let dir = scratch("save_options_history");
    let changed = build_db(&[changed_content(&dir, "events.jsonc", without_suppress)]);
    // `suppress` was chosen in the past and nothing waits to apply it.
    let loaded = load_into(save_with_choice(&db, false), &db).expect("the save loads");
    let mut world = loaded.world;
    let pending = world
        .table_mut::<PendingChoiceTable>()
        .expect("the choices");
    let open: Vec<_> = pending.ids().collect();
    let choices: Vec<_> = open
        .into_iter()
        .map(|id| pending.remove(id).expect("it is there"))
        .collect();
    let choice = &choices[0];
    let suppress = (0..2)
        .find(|option| option_id(&db, choice.def, *option) == "suppress")
        .expect("the option");
    let row = choice.history;
    world
        .table_mut::<EventHistoryTable>()
        .expect("the history")
        .set_option(row, suppress);
    let registry = SandboxGame
        .content_registry(&db)
        .expect("the registry builds");
    let bytes = encode_snapshot(
        &world.snapshot(),
        &loaded.resume,
        &identity(&db),
        &registry,
        &SaveOptions::default(),
    )
    .expect("the save encodes");

    let loaded = load_into(bytes, &changed).expect("only the past holds the option");
    let history = loaded
        .world
        .table::<EventHistoryTable>()
        .expect("the history");
    assert_eq!(history.get_option(row), Some(EVENT_NONE_OPTION));
    let report = loaded.migration.as_ref().expect("the change is reported");
    assert!(
        report.manifest.iter().any(|entry| matches!(
            entry,
            ManifestEntry::OptionsForgotten { options, cells: 1, .. }
                if options == &["peasant_demands/suppress".to_owned()]
        )),
        "{:?}",
        report.manifest
    );
    let end = loaded.world.tick() + 200;
    resume(&changed, loaded)
        .run_until(end)
        .expect("the game plays on");
}

#[test]
fn a_waiting_m1_event_the_content_lost_is_refused_with_its_id() {
    let db = base_db();
    let loaded = load_into(save_of(&player_sim(&db), &db), &db).expect("the save loads");
    let mut world = loaded.world;
    let country = world
        .table::<CountryTable>()
        .and_then(|countries| countries.ids().next())
        .expect("a country");
    // The first event of M1, `harvest_failure`.
    let mut payload = CanonWriter::new_vec();
    payload.write_u32(0).write_u64(country.to_raw());
    world.schedule_event(
        world.tick() + 5,
        u64::from(country.index()),
        EVENT_M1_CONTENT,
        payload.into_inner(),
    );
    let registry = SandboxGame
        .content_registry(&db)
        .expect("the registry builds");
    let bytes = encode_snapshot(
        &world.snapshot(),
        &loaded.resume,
        &identity(&db),
        &registry,
        &SaveOptions::default(),
    )
    .expect("the save encodes");
    let start = |content: &ContentDb| {
        let loaded = load_into(bytes.clone(), content).expect("the save reads");
        SandboxGame
            .build_sim(
                content,
                loaded.resume.seed,
                SimStart::Loaded {
                    world: loaded.world,
                },
            )
            .map(|_| ())
    };
    start(&db).expect("the event is there");

    let dir = scratch("save_m1_event");
    let without = |text: String| cut_event(&text, "harvest_failure").0;
    let changed = build_db(&[changed_content(&dir, "events.jsonc", without)]);
    let error = start(&changed).expect_err("the event is gone");
    assert!(
        matches!(error.downcast_ref::<SaveError>(), Some(SaveError::MissingContentId { kind, id })
            if kind == "event" && id == "harvest_failure"),
        "{error}"
    );
}

/// A save of a new game whose world `change` altered, written as a game without
/// the sizes of the province and country tables would write it.
fn altered_save(db: &ContentDb, change: impl FnOnce(&mut World)) -> Vec<u8> {
    altered_save_as(db, &identity(db), change)
}

/// As [`altered_save`], written under `identity`.
fn altered_save_as(
    db: &ContentDb,
    identity: &SaveIdentity,
    change: impl FnOnce(&mut World),
) -> Vec<u8> {
    let start = SimStart::New {
        scenario: parva_cli::DEFAULT_SCENARIO,
    };
    let (builder, mut world) = assemble(db, SEED, start).expect("the world is built");
    change(&mut world);
    let rows = world.table::<ProvinceTable>().expect("provinces").len();
    let countries = world.table::<CountryTable>().expect("countries").len();
    let mut registry = SandboxGame
        .content_registry(db)
        .expect("the registry builds");
    registry
        .set_row_count("province", rows as u64)
        .expect("the table is registered")
        .set_max_row_count("country", countries as u64)
        .expect("the table is registered");
    let sim = builder.build(world).expect("the simulation builds");
    encode_sim(&sim, identity, &registry, &SaveOptions::default()).expect("the save encodes")
}

/// Inserts copies of the first country until there are `rows`.
fn grow_countries(world: &mut World, rows: usize) {
    let countries = world.table_mut::<CountryTable>().expect("countries");
    let first = countries.ids().next().expect("a country");
    while countries.len() < rows {
        let copy = countries.get(first).expect("a live row");
        countries.insert(copy).expect("room");
    }
}

/// Replaces the province table with one of `rows` rows.
fn resize_provinces(world: &mut World, rows: usize) {
    let provinces = world.table::<ProvinceTable>().expect("provinces");
    let ids: Vec<_> = provinces.ids().collect();
    let mut resized = ProvinceTable::new();
    for id in ids.iter().cycle().take(rows) {
        resized
            .insert(provinces.get(*id).expect("a live row"))
            .expect("room");
    }
    *world.table_mut::<ProvinceTable>().expect("provinces") = resized;
}

/// Every command that builds a simulation from a save, or plays a replay that
/// starts from one, refuses it as an invalid file that names the table.
fn assert_every_command_refuses(name: &str, save: Vec<u8>, table: &str) {
    let dir = scratch(name);
    let db = base_db();
    let good = dir.join("good.prvs");
    let bad = dir.join("bad.prvs");
    fs::write(&good, save_of(&new_sim(&db, SEED), &db)).expect("written");
    fs::write(&bad, &save).expect("written");

    let recorded = dir.join("good.prvr");
    run_json(&[
        "--ticks",
        "2",
        "--from-save",
        text(&good),
        "--replay-out",
        text(&recorded),
    ]);
    let mut replay = read_replay_file(&recorded, &Limits::default()).expect("the replay reads");
    replay.start = ReplayStart::Save(save);
    let forged = dir.join("forged.prvr");
    write_replay_file(&forged, &replay, &SaveOptions::default()).expect("written");

    let (bad, good, forged) = (text(&bad), text(&good), text(&forged));
    let commands: Vec<Vec<&str>> = vec![
        vec!["run", "--ticks", "1", "--from-save", bad],
        vec!["replay", forged],
        vec!["inspect", forged],
        vec!["query", forged, "--table", "country"],
        vec!["explain", forged, "--cell", "country:0:treasury"],
        vec!["diff", good, forged],
    ];
    for mut command in commands {
        command.extend(["--format", "json"]);
        let out = sandbox(&command);
        assert_eq!(
            out.code,
            parva_cli::exit::CONTAINER,
            "{command:?}: {}",
            out.stdout
        );
        let error = document(&out)["error"].clone();
        assert_eq!(error["code"], "save.invalid", "{command:?}");
        let message = error["message"].as_str().expect("a message");
        assert!(
            message.contains(&format!("table `{table}` has")),
            "{command:?}: {message}"
        );
    }
}

/// The result of a command that must succeed.
fn state_command(command: &[&str]) -> Value {
    let mut command = command.to_vec();
    command.extend(["--format", "json"]);
    let out = sandbox(&command);
    assert_eq!(out.code, 0, "{command:?}: {}", out.stdout);
    document(&out)["result"].clone()
}

/// The live rows `inspect` counts in `table`.
fn rows_of(path: &str, table: &str) -> u64 {
    let result = state_command(&["inspect", path, "--table", table]);
    result["tables"][0]["rows"].as_u64().expect("a count")
}

/// `inspect`, `query`, `diff` and `explain` read the save at `path`, which has
/// `provinces` provinces, and lay out no frames for them.
fn assert_state_commands_read(path: &str, provinces: u64, frames: u64) {
    assert_eq!(rows_of(path, "province"), provinces);
    assert_eq!(rows_of(path, "province_frames"), frames);
    let found = state_command(&["query", path, "--table", "province", "--limit", "1"]);
    assert_eq!(found["matched"], provinces);
    assert_eq!(state_command(&["diff", path, path])["identical"], true);
    state_command(&[
        "explain",
        path,
        "--expr",
        "country.treasury",
        "--scope",
        "country=0",
    ]);
}

#[test]
fn a_save_with_more_or_fewer_provinces_than_the_map_is_not_played() {
    let db = base_db();
    let provinces = graph().expect("the map decodes").provinces().len();
    for (name, rows) in [
        ("more_provinces", provinces + 1),
        ("fewer_provinces", provinces - 1),
    ] {
        let save = altered_save(&db, |world| resize_provinces(world, rows));
        // The client loads through the same call.
        let error = load_into(save.clone(), &db).expect_err("the loader refuses it");
        assert!(
            matches!(
                &error,
                SaveError::RowCount { table, actual, .. }
                    if table == "province" && *actual == rows as u64
            ),
            "{error}"
        );
        assert_every_command_refuses(name, save, "province");
    }
}

#[test]
fn a_save_with_more_countries_than_the_content_is_refused_before_it_runs() {
    let db = base_db();
    let countries = new_sim(&db, SEED)
        .world()
        .table::<CountryTable>()
        .expect("countries")
        .len();
    let save = altered_save(&db, |world| grow_countries(world, countries + 1));
    assert_every_command_refuses("more_countries", save, "country");
}

#[test]
fn a_save_with_far_too_many_countries_is_refused_before_they_are_read() {
    let db = base_db();
    let save = altered_save(&db, |world| grow_countries(world, 4097));
    // The loader alone: no simulation is built, so no frames are.
    let error = load_into(save.clone(), &db).expect_err("the loader refuses it");
    assert!(
        matches!(
            &error,
            SaveError::LimitExceeded { what, limit: 4096, actual: 4097 }
                if what == "rows of `country`"
        ),
        "{error}"
    );
    let path = scratch("far_too_many_countries").join("bad.prvs");
    fs::write(&path, save).expect("written");
    let out = sandbox(&[
        "run",
        "--ticks",
        "1",
        "--from-save",
        text(&path),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, parva_cli::exit::CONTAINER, "{}", out.stdout);
    assert_eq!(document(&out)["error"]["code"], "save.invalid");
}

#[test]
fn a_save_of_another_map_is_not_played_and_can_be_looked_at() {
    let db = base_db();
    let other = SaveIdentity {
        map_fingerprint: [1; 32],
        ..identity(&db)
    };
    let provinces = graph().expect("the map decodes").provinces().len();
    let frames = new_sim(&db, SEED)
        .world()
        .table::<ProvinceFrameTable>()
        .expect("frames")
        .len() as u64;
    for (name, rows) in [
        ("another_map_more", provinces + 1),
        ("another_map_fewer", provinces - 1),
    ] {
        let save = altered_save_as(&db, &other, |world| resize_provinces(world, rows));
        let path = scratch(name).join("other.prvs");
        fs::write(&path, save).expect("written");
        let path = text(&path);
        let out = sandbox(&[
            "run",
            "--ticks",
            "1",
            "--from-save",
            path,
            "--format",
            "json",
        ]);
        assert_eq!(out.code, parva_cli::exit::CONTAINER, "{}", out.stdout);
        assert_eq!(document(&out)["error"]["code"], "save.identity_mismatch");
        assert_state_commands_read(path, rows as u64, frames);
    }
}

#[test]
fn looking_at_a_save_of_far_more_provinces_than_the_map_builds_no_frames() {
    let db = base_db();
    let frames = new_sim(&db, SEED)
        .world()
        .table::<ProvinceFrameTable>()
        .expect("frames")
        .len() as u64;
    let save = altered_save(&db, |world| resize_provinces(world, 1 << 16));
    let path = scratch("far_more_provinces").join("big.prvs");
    fs::write(&path, save).expect("written");
    // The frames stay those of the map's provinces the save was written with.
    assert_state_commands_read(text(&path), 1 << 16, frames);
}
