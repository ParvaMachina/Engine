//! The sandbox's event chain (ADR-018): a harvest failure leads to bread riots,
//! the riots to demands the country answers, and suppressing them to an uprising.
//!
//! The first tests read the history of a game the AI plays and ask `explain` about
//! it; the others hand countries to a player and answer, leave unanswered or hand
//! back a pending choice.

mod common;

use common::*;
use parva_content::ContentDb;
use parva_sim::{ChooseOption, Snapshot};
use parva_sim::{
    CommandOutcome, EventHistoryTable, Issuer, PendingChoiceId, PendingChoiceTable, RowId, Sim,
};
use sandbox::sim::commands::{SetController, controller_issuer, issuer_of};
use sandbox::sim::tables::{CountryId, CountryTable};

/// One firing of the event history.
#[derive(Clone, Copy, Debug)]
struct Firing {
    tick: u64,
    def: u32,
    scope: u64,
    option: u32,
}

fn history(snapshot: &Snapshot) -> Vec<Firing> {
    let table = snapshot
        .table::<EventHistoryTable>()
        .expect("the event history");
    table
        .ids()
        .filter_map(|id| {
            Some(Firing {
                tick: table.get_tick(id)?,
                def: table.get_def(id)?,
                scope: table.get_scope(id)?,
                option: table.get_option(id)?,
            })
        })
        .collect()
}

fn event(db: &ContentDb, id: &str) -> u32 {
    db.events()
        .and_then(|set| set.index_of(id))
        .unwrap_or_else(|| panic!("no event `{id}`"))
}

/// Whether `def` fired for `scope` between `from` and `to`, both included.
fn fired_between(all: &[Firing], def: u32, scope: u64, from: u64, to: u64) -> bool {
    all.iter().any(|firing| {
        firing.def == def && firing.scope == scope && (from..=to).contains(&firing.tick)
    })
}

#[test]
fn each_link_of_the_chain_follows_the_one_before() {
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    sim.run_until(ticks_for_years(30))
        .expect("thirty years run");
    let all = history(&sim.snapshot());

    let harvest = event(&db, "harvest_failure");
    let riots = event(&db, "bread_riots");
    let demands = event(&db, "peasant_demands");
    let uprising = event(&db, "uprising");
    let count = |def| all.iter().filter(|firing| firing.def == def).count();
    for def in [harvest, riots, demands, uprising] {
        assert!(count(def) > 0, "event {def} never fired");
    }

    for firing in &all {
        let scope = firing.scope;
        let at = firing.tick;
        if firing.def == riots {
            assert!(
                fired_between(&all, harvest, scope, at - 30, at - 30),
                "{firing:?}"
            );
        }
        if firing.def == demands {
            assert!(
                fired_between(&all, riots, scope, at - 30, at - 30),
                "{firing:?}"
            );
        }
        // The choice is made within the choice window; the uprising comes 90
        // days after it.
        if firing.def == uprising {
            assert!(
                all.iter().any(|before| before.def == demands
                    && before.scope == scope
                    && before.option == 1
                    && (at - 121..=at - 90).contains(&before.tick)),
                "{firing:?}"
            );
        }
    }
    // Demands answered with concessions start nothing.
    assert!(
        all.iter()
            .any(|firing| firing.def == demands && firing.option == 0),
        "the AI concedes too"
    );
}

/// Hands every country to a player.
fn take_every_country(sim: &mut Sim) {
    let countries: Vec<CountryId> = sim
        .snapshot()
        .table::<CountryTable>()
        .expect("the country table")
        .ids()
        .collect();
    for country in countries {
        sim.submit(issuer_of(country), 1, SetController { country, ai: false })
            .expect("a country can be taken");
    }
}

/// The country whose raw id is `raw`.
fn country_of(snapshot: &Snapshot, raw: u64) -> CountryId {
    snapshot
        .table::<CountryTable>()
        .expect("the country table")
        .ids()
        .find(|id| id.to_raw() == raw)
        .expect("a country")
}

/// Runs until a choice waits, and returns it with the firing's scope and tick.
fn first_choice(sim: &mut Sim) -> (PendingChoiceId, u64, u64) {
    let limit = ticks_for_years(30);
    while sim.tick() < limit {
        sim.step().expect("a day runs");
        let snapshot = sim.snapshot();
        let pending = snapshot
            .table::<PendingChoiceTable>()
            .expect("the pending choices");
        if let Some(id) = pending.ids().next() {
            let scope = pending.get_scope(id).expect("a scope");
            let owner = pending.get_owner(id).expect("an owner");
            let country = country_of(&snapshot, scope);
            assert_eq!(owner, issuer_of(country).0, "the player answers for itself");
            return (id, scope, sim.tick());
        }
    }
    panic!("no choice in thirty years");
}

#[test]
fn an_unanswered_choice_takes_the_default_option() {
    let db = base_db();
    let demands = event(&db, "peasant_demands");
    let mut sim = new_sim(&db, SEED);
    take_every_country(&mut sim);
    sim.drain_notifications();
    let (choice, scope, asked) = first_choice(&mut sim);
    assert!(
        sim.drain_notifications()
            .items
            .iter()
            .any(|note| note.key == "event.choice"),
        "the player is told"
    );

    // Thirty days of silence: the default, which concedes.
    sim.run_until(asked + 31).expect("a month runs");
    let snapshot = sim.snapshot();
    let pending = snapshot
        .table::<PendingChoiceTable>()
        .expect("the pending choices");
    assert!(!pending.contains(choice));
    let answered = history(&snapshot)
        .into_iter()
        .find(|firing| firing.def == demands && firing.scope == scope)
        .expect("the demands are in the history");
    assert_eq!(answered.option, 0);
}

#[test]
fn a_player_who_suppresses_the_demands_faces_an_uprising() {
    let db = base_db();
    let demands = event(&db, "peasant_demands");
    let uprising = event(&db, "uprising");
    let mut sim = new_sim(&db, SEED);
    take_every_country(&mut sim);
    let (choice, scope, _) = first_choice(&mut sim);
    let owner = issuer_of(country_of(&sim.snapshot(), scope));
    let suppress = ChooseOption { choice, option: 1 };

    // Nobody answers for another country.
    let stranger = Issuer(owner.0 + 1);
    let refused = sim.can_submit(stranger, &suppress).unwrap_err();
    assert_eq!(refused.key, "choice.not_owner");

    sim.submit(owner, 2, suppress).expect("the choice is made");
    let chosen = sim.tick();
    sim.step().expect("a day runs");
    let record = sim.command_log().records().last().expect("a record");
    assert_eq!(record.outcome, CommandOutcome::Applied);
    sim.run_until(chosen + 92).expect("three months run");

    let all = history(&sim.snapshot());
    let answered = all
        .iter()
        .find(|firing| firing.def == demands && firing.scope == scope)
        .expect("the demands are in the history");
    assert_eq!(answered.option, 1);
    assert!(
        fired_between(&all, uprising, scope, chosen + 90, chosen + 91),
        "an uprising follows: {all:?}"
    );
}

#[test]
fn explain_says_why_an_event_fired_and_why_a_condition_did_not_hold() {
    let db = base_db();
    let harvest = event(&db, "harvest_failure");
    let mut sim = new_sim(&db, SEED);
    sim.run_until(ticks_for_years(3)).expect("three years run");
    let snapshot = sim.snapshot();
    let first = history(&snapshot)
        .into_iter()
        .filter(|firing| firing.def == harvest)
        .min_by_key(|firing| firing.tick)
        .expect("a harvest failure");
    let row = country_of(&snapshot, first.scope).index();

    let dir = scratch("chain_explain");
    let replay = dir.join("run.prvr");
    let ticks = (first.tick + 1).to_string();
    let out = sandbox(&[
        "run",
        "--ticks",
        &ticks,
        "--seed",
        "1",
        "--replay-out",
        text(&replay),
        "--data-dir",
        text(&dir),
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let explain = |args: &[&str], tick: u64| {
        let tick = tick.to_string();
        let mut all = vec![
            "explain",
            text(&replay),
            "--tick",
            &tick,
            "--format",
            "json",
        ];
        all.extend_from_slice(args);
        let out = sandbox(&all);
        assert_eq!(out.code, 0, "{}", out.stdout);
        document(&out)["result"]["explanation"].clone()
    };

    // The decisions of the tick it fired on name the event and the country.
    let decisions = explain(&["--decisions"], first.tick + 1);
    let fired = decisions["decisions"]
        .as_array()
        .expect("decisions")
        .iter()
        .filter(|decision| decision["handler"] == "events.fire")
        .flat_map(|decision| decision["fired"].as_array().into_iter().flatten())
        .any(|fired| fired["def"] == harvest && fired["scope"] == format!("{row}:0"));
    assert!(fired, "{decisions}");

    // The trigger as the content writes it, with the country as its scope (the
    // command line binds scopes by table name, not `actor`), on the state it was
    // asked of.
    let trigger = |id: &str| {
        db.kind("event")
            .and_then(|events| events.by_id(id))
            .and_then(|definition| definition.data()["trigger"].as_str())
            .expect("a trigger")
            .replace("actor.", "country.")
    };
    let scope = format!("country={row}");
    let held = explain(
        &["--expr", &trigger("harvest_failure"), "--scope", &scope],
        first.tick,
    );
    assert_eq!(held["value"], "true", "{held}");

    // A condition that did not hold says which part failed.
    let refused = explain(
        &["--expr", &trigger("reform_movement"), "--scope", &scope],
        first.tick,
    );
    assert_eq!(refused["value"], "false", "{refused}");
    let parts = refused["tree"]["children"].as_array().expect("two parts");
    assert!(
        parts.iter().any(|part| part["value"] == "false"),
        "{refused}"
    );
}

#[test]
fn an_open_choice_goes_with_the_country_to_the_ai() {
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    take_every_country(&mut sim);
    let (choice, scope, _) = first_choice(&mut sim);
    let country = country_of(&sim.snapshot(), scope);

    sim.submit(issuer_of(country), 2, SetController { country, ai: true })
        .expect("the country is handed back");
    sim.step().expect("a day runs");
    let owner = sim
        .snapshot()
        .table::<PendingChoiceTable>()
        .and_then(|pending| pending.get_owner(choice));
    assert_eq!(owner, Some(controller_issuer(country, true).0));

    // The AI answers it, long before the deadline.
    sim.run_until(sim.tick() + 2).expect("two days run");
    assert!(
        !sim.snapshot()
            .table::<PendingChoiceTable>()
            .expect("the pending choices")
            .contains(choice)
    );
    assert!(sim.command_log().records().iter().any(|record| {
        record.kind == "engine.choose_option"
            && record.issuer == controller_issuer(country, true)
            && record.outcome == CommandOutcome::Applied
    }));
}

#[test]
fn a_choice_the_ai_was_about_to_answer_goes_to_the_player_who_takes_over() {
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    sim.run_until(ticks_for_years(10)).expect("ten years run");
    let answer = sim
        .command_log()
        .records()
        .iter()
        .find(|record| record.kind == "engine.choose_option")
        .expect("the AI chose")
        .clone();

    // The same game up to the boundary the answer applies at.
    let mut sim = new_sim(&db, SEED);
    sim.run_until(answer.tick).expect("the game runs again");
    let country = sim
        .snapshot()
        .table::<CountryTable>()
        .expect("the country table")
        .ids()
        .find(|id| controller_issuer(*id, true) == answer.issuer)
        .expect("the country that chose");
    sim.submit(issuer_of(country), 1, SetController { country, ai: false })
        .expect("the country is taken");
    sim.step().expect("a day runs");

    let refused = sim.command_log().records().iter().any(|record| {
        record.tick == answer.tick
            && record.issuer == answer.issuer
            && matches!(
                &record.outcome,
                CommandOutcome::Rejected { key, .. } if key == "choice.not_owner"
            )
    });
    assert!(refused, "the AI no longer answers for it");
    sim.run_until(sim.tick() + 5).expect("some days run");
    let snapshot = sim.snapshot();
    let pending = snapshot
        .table::<PendingChoiceTable>()
        .expect("the pending choices");
    assert!(
        pending
            .ids()
            .any(|id| pending.get_owner(id) == Some(issuer_of(country).0)),
        "it waits for the player"
    );
}
