//! The framework end to end, in the small game of `common`.

mod common;

use common::{
    BedTable, Entry, FETCH, Garden, GardenerId, KEEP_GREEN, Open, Retire, VOCABULARY, WATER,
    entries, ghost_bed,
};
use parva_ai::{AiGoalTable, AiMemoryTable, MAX_GOALS, MAX_MEMORIES, Stage, Verdict};
use parva_sim::{CommandOutcome, Fx, Issuer, Sim, TaggedRow};

fn gardener(slot: u32) -> TaggedRow {
    TaggedRow::of(GardenerId::new(slot, 0))
}

fn bed(slot: u32) -> TaggedRow {
    TaggedRow::of(common::BedId::new(slot, 0))
}

/// `(tick, applied)` of every command of `kind` in the log.
fn orders(sim: &Sim, kind: &str) -> Vec<(u64, bool)> {
    sim.command_log()
        .records()
        .iter()
        .filter(|record| record.kind == kind)
        .map(|record| (record.tick, record.outcome == CommandOutcome::Applied))
        .collect()
}

fn refusals(sim: &Sim, subject: u32) -> Option<i64> {
    let memory = sim.world().table::<AiMemoryTable>().unwrap();
    memory
        .recall(gardener(0), WATER, Some(bed(subject)), sim.tick())
        .map(|entry| entry.value.to_int())
}

/// One gardener with one dry bed of its own whose gate is shut.
fn shut_bed() -> Garden {
    let mut garden = Garden::new(1, 1);
    garden.beds = vec![(0, 0, true)];
    garden.profiles = garden
        .profiles
        .replace("\"lifetime_days\": 40", "\"lifetime_days\": 4000");
    garden
}

#[test]
fn the_sample_game_runs_end_to_end() {
    let (mut sim, journal) = Garden::new(4, 12).journalled();
    sim.run(400).unwrap();

    let goals = sim.world().table::<AiGoalTable>().unwrap();
    let memory = sim.world().table::<AiMemoryTable>().unwrap();
    assert!(!goals.is_empty());
    for slot in 0..4 {
        let held = goals.of(gardener(slot));
        assert!(held.len() <= MAX_GOALS as usize);
        assert!(held.iter().all(|goal| goal.kind == KEEP_GREEN));
        assert!(memory.of(gardener(slot)).len() <= MAX_MEMORIES as usize);
    }
    // The note a game writes of its own.
    let fetched = VOCABULARY.note("fetched").unwrap();
    assert!((0..4).any(|slot| {
        memory
            .recall(gardener(slot), fetched, None, sim.tick())
            .is_some_and(|entry| entry.value == Fx::ONE)
    }));

    for kind in ["garden.water", "garden.fetch"] {
        assert!(orders(&sim, kind).iter().any(|(_, applied)| *applied));
    }
    // Stale news and two gardeners at one bed: some orders are refused.
    assert!(
        orders(&sim, "garden.water")
            .iter()
            .any(|(_, applied)| !applied)
    );
    for counters in sim.counters() {
        assert_eq!(counters.row_errors, 0);
    }
    assert!(sim.counters().iter().any(|counters| counters.commands > 0));

    let entries = entries(&journal);
    assert!(entries.iter().any(|entry| entry.strategy));
    assert!(entries.iter().any(|entry| {
        !entry.strategy
            && entry
                .report
                .ranked
                .iter()
                .any(|ranked| ranked.key == FETCH && ranked.verdict == Verdict::Chosen)
    }));
    // Best first, ties included.
    for entry in &entries {
        let scores: Vec<Option<Fx>> = entry.report.ranked.iter().map(|one| one.score).collect();
        assert!(
            scores.windows(2).all(|pair| pair[0] >= pair[1]),
            "{entry:?}"
        );
    }
    // Stages are the game's: a gardener without water gathers, one with acts.
    assert!(goals.ids().all(|id| {
        let stage = goals.get_stage(id).unwrap();
        stage <= Stage::Execute as u32
    }));
}

#[test]
fn the_same_game_gives_the_same_hash_on_any_number_of_threads() {
    let run = |threads: u32| {
        let mut sim = Garden::new(5, 40).sim();
        sim.set_threads(threads).unwrap();
        sim.run(300).unwrap();
        (sim.world().hash(), sim.command_log().hash())
    };
    let one = run(1);
    assert_eq!(run(1), one);
    assert_eq!(run(4), one);
}

#[test]
fn a_refused_order_waits_twice_as_long_each_time_up_to_the_longest_wait() {
    let (mut sim, journal) = shut_bed().journalled();
    sim.run(200).unwrap();
    let water = orders(&sim, "garden.water");
    assert!(water.iter().all(|(_, applied)| !applied));
    let waits: Vec<u64> = water.windows(2).map(|pair| pair[1].0 - pair[0].0).collect();
    assert_eq!(waits[..4], [8, 16, 32, 32], "{water:?}");
    assert_eq!(refusals(&sim, 0), Some(i64::try_from(water.len()).unwrap()));
    // While it waits, the turn says so.
    assert!(entries(&journal).iter().any(|entry| {
        entry.report.ranked.iter().any(
            |ranked| matches!(ranked.verdict, Verdict::BackingOff { until } if until > entry.tick),
        )
    }));
}

#[test]
fn a_command_that_goes_through_forgets_the_refusals() {
    let mut sim = shut_bed().sim();
    while orders(&sim, "garden.water").len() < 3 {
        sim.step().unwrap();
    }
    assert_eq!(refusals(&sim, 0), Some(3));
    sim.submit(Issuer(0), 0, Open { bed: 0 }).unwrap();
    while !orders(&sim, "garden.water")
        .iter()
        .any(|(_, applied)| *applied)
    {
        sim.step().unwrap();
        assert!(sim.tick() < 200);
    }
    assert_eq!(refusals(&sim, 0), None);
}

#[test]
fn a_foreign_bed_is_scored_by_its_news_and_an_own_bed_as_it_is() {
    let mut garden = Garden::new(2, 2);
    // Gardener 1 is not played by the computer.
    garden.gardeners = vec![0, 9];
    garden.beds = vec![(50, 0, false), (30, 1, false)];
    // News older than the frames kept: the oldest, the state at the start.
    garden.knobs.delay = 1_000;
    let (mut sim, journal) = garden.journalled();
    sim.run(60).unwrap();

    let entries = entries(&journal);
    assert!(entries.iter().all(|entry| entry.gardener == 0));
    let strategies: Vec<_> = entries.iter().filter(|entry| entry.strategy).collect();
    let score = |entry: &common::Entry, slot: u32| {
        entry
            .report
            .ranked
            .iter()
            .find(|ranked| ranked.target == Some(bed(slot)))
            .and_then(|ranked| ranked.score)
    };
    let first = strategies[0];
    let truth = (50 - 5 * i64::try_from(first.tick).unwrap()).max(0);
    assert_eq!(score(first, 0), Some(Fx::from_int(100 - truth)));
    // The foreign bed has been bone dry for long; the news still says 30.
    let last = strategies.last().unwrap();
    assert!(last.tick > 20);
    assert_eq!(score(last, 1), Some(Fx::from_int(70)));
    let beds = sim.world().table::<BedTable>().unwrap();
    assert!(beds.get_shut(common::BedId::new(1, 0)) == Some(false));
}

/// Every bed bone dry and every candidate worth the same.
fn all_alike(beds: u32) -> Garden {
    let mut garden = Garden::new(1, beds);
    garden.beds = vec![(0, 0, false); beds as usize];
    garden.profiles = garden
        .profiles
        .replace("\"100 - bed.moisture\"", "\"50\"")
        .replace("sense.dryness + 10", "40")
        .replace("actor.water < 2", "actor.water < 9");
    garden
}

/// `(key, target slot, verdict)` in rank order.
fn ranking(entry: &Entry) -> Vec<(u32, Option<u64>, Verdict)> {
    entry
        .report
        .ranked
        .iter()
        .map(|one| {
            let slot = one.target.map(|row| row.raw & 0xFFFF_FFFF);
            (one.key, slot, one.verdict)
        })
        .collect()
}

fn first_watering(entries: &[Entry]) -> &Entry {
    entries
        .iter()
        .find(|entry| !entry.strategy && entry.report.ranked.iter().any(|one| one.key == WATER))
        .unwrap()
}

#[test]
fn equal_scores_are_ranked_by_name_and_then_by_target_row() {
    let mut garden = all_alike(12);
    // Beds from the last to the first, `water` before `fetch`.
    garden.knobs.contrary = true;
    let (mut sim, journal) = garden.journalled();
    sim.run(20).unwrap();
    let entries = entries(&journal);

    let strategy = entries.iter().find(|entry| entry.strategy).unwrap();
    let goals: Vec<_> = (0..12)
        .map(|slot| {
            let verdict = if slot < u64::from(MAX_GOALS) {
                Verdict::Chosen
            } else {
                Verdict::Outranked
            };
            (KEEP_GREEN, Some(slot), verdict)
        })
        .collect();
    assert_eq!(ranking(strategy), goals);

    let acted = first_watering(&entries);
    let scores: Vec<_> = acted.report.ranked.iter().map(|one| one.score).collect();
    assert_eq!(scores, vec![Some(Fx::from_int(40)); 9]);
    let mut actions = vec![(FETCH, None, Verdict::Chosen)];
    actions.extend((0..8).map(|slot| {
        let verdict = if slot < 2 {
            Verdict::Chosen
        } else {
            Verdict::Declined
        };
        (WATER, Some(slot), verdict)
    }));
    assert_eq!(ranking(acted), actions);
}

#[test]
fn of_the_offers_of_one_exclusive_key_one_is_ordered() {
    let mut garden = all_alike(3);
    garden.profiles = garden
        .profiles
        .replace("actor.water < 9", "actor.water < 2");
    garden.knobs.one_can = true;
    let (mut sim, journal) = garden.journalled();
    sim.run(12).unwrap();
    let entries = entries(&journal);
    let acted = first_watering(&entries);
    let waterings: Vec<_> = ranking(acted)
        .into_iter()
        .filter(|(key, _, _)| *key == WATER)
        .collect();
    assert_eq!(
        waterings,
        [
            (WATER, Some(0), Verdict::Chosen),
            (WATER, Some(1), Verdict::Outranked),
            (WATER, Some(2), Verdict::Outranked),
        ]
    );
    assert_eq!(acted.report.used.orders, 1);
    assert!(
        acted
            .report
            .ranked
            .iter()
            .all(|one| one.exclusive == Some(7) || one.key == FETCH)
    );
}

#[test]
fn a_target_that_is_gone_is_not_scored_against_the_row_in_its_slot() {
    let mut garden = Garden::new(1, 1);
    garden.beds = vec![(0, 0, true)];
    garden.knobs.ghost = true;
    let (mut sim, journal) = garden.journalled();
    sim.run(20).unwrap();
    let entries = entries(&journal);
    for strategic in [true, false] {
        let ghosts: Vec<_> = entries
            .iter()
            .filter(|entry| entry.strategy == strategic)
            .flat_map(|entry| &entry.report.ranked)
            .filter(|one| one.target == Some(ghost_bed()))
            .collect();
        assert!(!ghosts.is_empty());
        assert!(
            ghosts
                .iter()
                .all(|one| one.score.is_none() && one.verdict == Verdict::Ineligible)
        );
    }
    let held = sim.world().table::<AiGoalTable>().unwrap().of(gardener(0));
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].target, Some(bed(0)));
}

#[test]
fn a_turn_reads_the_goals_and_the_notes_of_its_actor() {
    let mut garden = all_alike(3);
    garden.beds = vec![(0, 0, true); 3];
    let lasting = garden
        .profiles
        .replace("\"lifetime_days\": 40", "\"lifetime_days\": 400");
    let brief = garden
        .profiles
        .replace("\"lifetime_days\": 40", "\"lifetime_days\": 4");
    for (profiles, held) in [(lasting, vec![0, 1, 2]), (brief, Vec::new())] {
        garden.profiles = profiles;
        let (mut sim, journal) = garden.journalled();
        sim.run(30).unwrap();
        let entries = entries(&journal);
        let strategies: Vec<_> = entries.iter().filter(|entry| entry.strategy).collect();
        assert!(strategies[0].held.is_empty());
        assert_eq!(strategies[0].noted, None);
        let second: Vec<u64> = strategies[1]
            .held
            .iter()
            .map(|goal| goal.target.unwrap().raw)
            .collect();
        // An expired goal is not held, whether or not its row is still there.
        assert_eq!(second, held);
        assert_eq!(strategies[1].noted, Some(Fx::ONE));
    }
}

#[test]
fn each_actor_draws_its_own_numbers_the_same_in_every_run() {
    let draws = || {
        let (mut sim, journal) = Garden::new(3, 6).journalled();
        sim.run(40).unwrap();
        entries(&journal)
            .iter()
            .map(|entry| (entry.tick, entry.gardener, entry.strategy, entry.draw))
            .collect::<Vec<_>>()
    };
    let first = draws();
    assert_eq!(draws(), first);
    let mut values: Vec<u64> = first
        .iter()
        .filter(|(_, _, strategy, _)| *strategy)
        .map(|(_, _, _, draw)| *draw)
        .collect();
    let count = values.len();
    assert!(count > 3);
    values.sort_unstable();
    values.dedup();
    assert_eq!(values.len(), count);
}

#[test]
fn an_actor_the_game_drops_is_forgotten_and_no_other() {
    let mut sim = Garden::new(2, 6).sim();
    sim.run(20).unwrap();
    let rows = |sim: &Sim, slot| {
        let world = sim.world();
        (
            world
                .table::<AiGoalTable>()
                .unwrap()
                .of(gardener(slot))
                .len(),
            world
                .table::<AiMemoryTable>()
                .unwrap()
                .of(gardener(slot))
                .len(),
        )
    };
    for slot in [0, 1] {
        let (goals, memory) = rows(&sim, slot);
        assert!(goals > 0 && memory > 0, "{goals} {memory}");
    }
    sim.submit(Issuer(0), 0, Retire { gardener: 0 }).unwrap();
    sim.step().unwrap();
    assert_eq!(rows(&sim, 0), (0, 0));
    assert!(rows(&sim, 1).0 > 0);
}
