//! The counted budget: where a turn is cut off, and that it says so.

mod common;

use common::{Entry, Garden, GardenerId, WATER, entries};
use parva_ai::{AiGoalTable, Limits, MAX_GOALS, Verdict};
use parva_sim::TaggedRow;

/// One diligent gardener with `beds` dry beds of its own and `budget` in its
/// profile.
fn garden(beds: u32, budget: &str) -> Garden {
    let mut garden = Garden::new(1, beds);
    garden.beds = vec![(0, 0, false); beds as usize];
    garden.profiles = garden.profiles.replacen(
        "\"backoff\"",
        &format!("\"budget\": {budget},\n        \"backoff\""),
        1,
    );
    garden
}

fn run(garden: &Garden, ticks: u64) -> (parva_sim::Sim, Vec<Entry>) {
    let (mut sim, journal) = garden.journalled();
    sim.run(ticks).unwrap();
    let entries = entries(&journal);
    (sim, entries)
}

fn slots(entry: &Entry) -> Vec<u64> {
    entry
        .report
        .ranked
        .iter()
        .filter_map(|ranked| ranked.target)
        .map(|target| target.raw & 0xFFFF_FFFF)
        .collect()
}

/// The first operation turn that had a bed to water.
fn first_watering(entries: &[Entry]) -> &Entry {
    entries
        .iter()
        .find(|entry| {
            !entry.strategy && entry.report.ranked.iter().any(|ranked| ranked.key == WATER)
        })
        .unwrap()
}

fn truncated(sim: &parva_sim::Sim) -> u64 {
    sim.counters()
        .iter()
        .map(|counters| counters.truncated)
        .sum()
}

#[test]
fn candidates_are_cut_at_the_same_place_in_every_run_and_counted() {
    let garden = garden(12, r#"{ "candidates": 4 }"#);
    let (sim, first) = run(&garden, 40);
    let strategy = first.iter().find(|entry| entry.strategy).unwrap();
    assert!(strategy.report.truncated);
    assert_eq!(strategy.report.used.candidates, 4);
    assert_eq!(slots(strategy), [0, 1, 2, 3]);
    assert!(truncated(&sim) > 0);

    let (again, second) = run(&garden, 40);
    assert_eq!(
        first.iter().map(|entry| &entry.report).collect::<Vec<_>>(),
        second.iter().map(|entry| &entry.report).collect::<Vec<_>>()
    );
    assert_eq!(truncated(&again), truncated(&sim));
    assert_eq!(again.world().hash(), sim.world().hash());
}

#[test]
fn nodes_bound_the_walk_of_the_game() {
    let (sim, entries) = run(&garden(12, r#"{ "nodes": 3 }"#), 10);
    let strategy = entries.iter().find(|entry| entry.strategy).unwrap();
    assert_eq!(strategy.report.used.nodes, 3);
    assert_eq!(slots(strategy), [0, 1, 2]);
    assert!(strategy.report.truncated);
    assert!(truncated(&sim) > 0);
}

#[test]
fn a_turn_within_its_budget_is_not_counted_as_cut() {
    let (sim, entries) = run(&garden(1, r#"{ "candidates": 4 }"#), 40);
    assert!(!entries.is_empty());
    assert!(entries.iter().all(|entry| !entry.report.truncated));
    assert_eq!(truncated(&sim), 0);
}

#[test]
fn orders_past_the_budget_are_left_out() {
    let (sim, entries) = run(&garden(5, r#"{ "orders": 1 }"#), 12);
    let acted = first_watering(&entries);
    assert_eq!(acted.report.used.orders, 1);
    assert!(acted.report.truncated);
    let waiting = acted
        .report
        .ranked
        .iter()
        .filter(|ranked| ranked.verdict == Verdict::OverBudget)
        .count();
    assert!(waiting > 0);
    assert!(truncated(&sim) > 0);
    let per_turn = entries
        .iter()
        .map(|entry| entry.report.used.orders)
        .max()
        .unwrap();
    assert_eq!(per_turn, 1);
}

#[test]
fn a_route_the_budget_refuses_declines_the_order() {
    let (_, entries) = run(&garden(5, r#"{ "routes": 2 }"#), 12);
    let acted = first_watering(&entries);
    let verdicts: Vec<Verdict> = acted
        .report
        .ranked
        .iter()
        .filter(|ranked| ranked.key == WATER)
        .map(|ranked| ranked.verdict)
        .collect();
    assert_eq!(
        verdicts,
        [
            Verdict::Chosen,
            Verdict::Chosen,
            Verdict::Declined,
            Verdict::Declined,
            Verdict::Declined,
        ]
    );
    assert_eq!(acted.report.used.routes, 2);
    assert!(acted.report.truncated);
}

#[test]
fn a_held_goal_the_cut_walk_did_not_reach_stays() {
    let mut garden = garden(12, r#"{ "candidates": 3 }"#);
    garden.knobs.turning_walk = true;
    let (sim, entries) = run(&garden, 60);
    assert!(
        entries
            .iter()
            .all(|entry| entry.report.used.candidates <= 3)
    );
    let goals = sim.world().table::<AiGoalTable>().unwrap();
    let held = goals.of(TaggedRow::of(GardenerId::new(0, 0)));
    assert!(
        held.len() > 3 && held.len() <= MAX_GOALS as usize,
        "{held:?}"
    );
}

#[test]
fn the_games_ceilings_hold_and_a_profile_only_lowers_them() {
    let looked_at = |garden: &Garden| {
        let (_, entries) = run(garden, 10);
        let strategy = entries.iter().find(|entry| entry.strategy).unwrap();
        (strategy.report.used.candidates, strategy.report.truncated)
    };
    let raised = Limits {
        candidates: 80,
        nodes: 1_000,
        ..Limits::DEFAULT
    };
    // A profile that sets no ceiling.
    let mut unbounded = garden(90, r#"{}"#);
    assert_eq!(looked_at(&unbounded), (64, true));
    unbounded.knobs.limits = Some(raised);
    assert_eq!(looked_at(&unbounded), (80, true));

    let mut bounded = garden(90, r#"{ "candidates": 70 }"#);
    assert_eq!(looked_at(&bounded), (64, true));
    bounded.knobs.limits = Some(raised);
    assert_eq!(looked_at(&bounded), (70, true));
}
