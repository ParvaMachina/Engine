//! Why an actor decided as it did: the compact record of the causality log, and
//! the turns captured when the tick is played again (ADR-021).

mod common;

use std::sync::Arc;

use common::{BedId, BedTable, Garden, ghost_bed};
use parva_ai::{DecisionTracer, KnowledgeRead, Limits, TurnTrace, Verdict};
use parva_sim::{AiDecision, AiOutcome, ChosenOption, Fx, Source, SystemKey};

const TICKS: u64 = 48;

/// What the causality log keeps of a run of the garden: every row's decision.
fn live(garden: &Garden) -> (Vec<(u64, AiDecision)>, parva_sim::Sim) {
    let mut sim = garden.sim();
    sim.set_causality(Some(1 << 14));
    sim.run(TICKS).unwrap();
    let records = sim
        .causality()
        .unwrap()
        .ai_decisions()
        .map(|record| (record.tick, record.decision.clone()))
        .collect();
    (records, sim)
}

/// The turns of gardener `row` at `tick`, captured by playing the garden again.
fn again(garden: &Garden, row: u32, tick: Option<u64>) -> Vec<TurnTrace> {
    let mut sim = garden.sim();
    let tracer = Arc::new(DecisionTracer::new("gardener", row, tick));
    sim.set_probe(Some(tracer.clone()));
    sim.run(tick.map_or(TICKS, |tick| tick + 1)).unwrap();
    tracer.turns()
}

fn slot(decision: &AiDecision) -> u32 {
    u32::try_from(decision.actor & u64::from(u32::MAX)).unwrap()
}

fn turn_of(garden: &Garden, tick: u64, decision: &AiDecision) -> TurnTrace {
    let mut turns = again(garden, slot(decision), Some(tick));
    turns.retain(|turn| turn.system == decision.system);
    assert_eq!(turns.len(), 1, "one turn of one system at tick {tick}");
    turns.remove(0)
}

#[test]
fn the_scores_worked_out_again_are_the_live_ones() {
    let garden = Garden::new(6, 12);
    let (records, _) = live(&garden);
    let deciding: Vec<&(u64, AiDecision)> = records
        .iter()
        .filter(|(_, decision)| !decision.chosen.is_empty())
        .take(20)
        .collect();
    assert_eq!(deciding.len(), 20);
    for system in ["ai.strategy", "ai.operation"] {
        assert!(
            deciding
                .iter()
                .any(|(_, decision)| decision.system_name == system),
            "{system}"
        );
    }

    for (tick, decision) in deciding {
        let turn = turn_of(&garden, *tick, decision);
        assert_eq!(turn.tick, *tick);
        let chosen: Vec<ChosenOption> = turn
            .candidates
            .iter()
            .filter(|candidate| candidate.verdict == Verdict::Chosen)
            .map(|candidate| ChosenOption {
                name: candidate.name,
                target: candidate.target,
                score: candidate.score.unwrap(),
            })
            .collect();
        assert_eq!(chosen, decision.chosen);
        assert_eq!(turn.candidates.len(), decision.considered as usize);
        assert_eq!(turn.used.nodes, decision.nodes);
        assert_eq!(turn.used.routes, decision.routes);
        let orders: Vec<_> = turn
            .candidates
            .iter()
            .flat_map(|candidate| candidate.orders.clone())
            .collect();
        assert_eq!(orders, decision.orders);
        // The score is what its tree says, times the weight of the rule.
        for candidate in &turn.candidates {
            if let Some(tree) = &candidate.tree {
                let weight = Fx::from_ratio(i64::from(candidate.weight.unwrap()), 100);
                assert_eq!(
                    candidate.score,
                    Some(tree.value.fx().saturating_mul(weight))
                );
            }
        }
    }
}

#[test]
fn a_turn_that_did_nothing_says_why() {
    let garden = Garden::new(6, 12);
    let (records, _) = live(&garden);
    let (tick, idle) = records
        .iter()
        .find(|(_, decision)| decision.outcome == AiOutcome::Nothing && decision.considered > 0)
        .expect("some turn of the garden chooses nothing");
    assert!(idle.chosen.is_empty() && idle.orders.is_empty());

    let turn = turn_of(&garden, *tick, idle);
    assert_eq!(turn.candidates.len(), idle.considered as usize);
    for candidate in &turn.candidates {
        assert_ne!(candidate.verdict, Verdict::Chosen);
        // What made it ineligible is there to read.
        if candidate.verdict == Verdict::Ineligible {
            let condition = candidate.condition.as_ref().unwrap();
            assert!(candidate.tree.is_none());
            assert_eq!(condition.value, parva_rules::Value::Bool(false));
        }
    }
    assert!(
        turn.candidates
            .iter()
            .any(|candidate| candidate.verdict == Verdict::Ineligible)
    );
}

#[test]
fn a_candidate_whose_rule_was_not_worked_out_has_no_weight() {
    let mut garden = Garden::new(6, 12);
    // A bed that is gone is offered, and only one other candidate is taken, so
    // goals of earlier turns are kept with the priority they had.
    garden.knobs.ghost = true;
    garden.knobs.turning_walk = true;
    garden.knobs.limits = Some(Limits {
        candidates: 2,
        ..Limits::DEFAULT
    });
    let (records, _) = live(&garden);
    let (mut gone, mut kept) = (false, false);
    for (tick, decision) in records
        .iter()
        .filter(|(_, decision)| decision.system == SystemKey::of("ai.strategy"))
        .filter(|(_, decision)| decision.considered > 0)
    {
        for candidate in turn_of(&garden, *tick, decision).candidates {
            assert_eq!(
                candidate.weight.is_some(),
                candidate.tree.is_some() || candidate.condition.is_some()
            );
            if candidate.target == Some(ghost_bed()) {
                assert_eq!((candidate.weight, candidate.score), (None, None));
                gone = true;
            } else if candidate.weight.is_none() && candidate.score.is_some() {
                assert!(candidate.tree.is_none() && candidate.condition.is_none());
                kept = true;
            }
        }
        if gone && kept {
            return;
        }
    }
    panic!("a gone target: {gone}, a kept goal: {kept}");
}

#[test]
fn a_turn_says_how_old_the_news_it_read_was() {
    let garden = Garden::new(3, 9);
    let (records, sim) = live(&garden);
    // Past the first news of the beds of others.
    let (tick, decision) = records
        .iter()
        .find(|(tick, decision)| {
            *tick > 24 && decision.system == SystemKey::of("ai.strategy") && decision.scored > 0
        })
        .unwrap();
    let turn = turn_of(&garden, *tick, decision);
    let reads: Vec<_> = turn
        .candidates
        .iter()
        .flat_map(|candidate| &candidate.reads)
        .filter(|read| read.table == "bed" && read.column == "moisture")
        .collect();
    let beds = sim.world().table::<BedTable>().unwrap();
    let keeper = |row: u32| beds.get_keeper(BedId::new(row, 0)).unwrap().index();
    let (own, others): (Vec<&KnowledgeRead>, Vec<&KnowledgeRead>) = reads
        .iter()
        .partition(|read| keeper(read.row) == slot(decision));
    assert!(!own.is_empty() && !others.is_empty());
    for read in own {
        assert_eq!((read.source, read.age), (Source::Live, 0));
        assert!(read.value.is_some());
    }
    assert!(
        others
            .iter()
            .any(|read| read.source == Source::Report && read.age >= u64::from(garden.knobs.delay)),
        "{others:?}"
    );
}

#[test]
fn without_a_tick_the_latest_one_is_kept() {
    let garden = Garden::new(3, 9);
    let (records, _) = live(&garden);
    let latest = records
        .iter()
        .filter(|(_, decision)| slot(decision) == 1 && decision.considered > 0)
        .map(|(tick, _)| *tick)
        .max()
        .unwrap();
    let turns = again(&garden, 1, None);
    assert!(!turns.is_empty());
    assert!(turns.iter().all(|turn| turn.tick == latest), "{latest}");
}

#[test]
fn watching_changes_nothing() {
    let garden = Garden::new(6, 12);
    let (records, watched_by_the_log) = live(&garden);
    assert!(!records.is_empty());
    let mut plain = garden.sim();
    plain.run(TICKS).unwrap();
    let mut traced = garden.sim();
    traced.set_probe(Some(Arc::new(DecisionTracer::new("gardener", 2, None))));
    traced.run(TICKS).unwrap();
    for sim in [&watched_by_the_log, &traced] {
        assert_eq!(sim.hash_log().entries(), plain.hash_log().entries());
        assert_eq!(sim.command_log().hash(), plain.command_log().hash());
    }
}
