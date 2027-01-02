//! Golden hashes: a simulated century of the sandbox ends in the same world hash
//! on every machine (ADR-010, ADR-022).
//!
//! The values below are part of the source on purpose: a change of the
//! simulation, the content, the map or the engine that moves one of them is a
//! change of every save and replay made before it, and has to be made knowingly.
//! Update them only together with the change that explains them, and say so in
//! the commit.
//!
//! CI runs this file on Linux, macOS and Windows; the three must agree with
//! these constants, which were produced on Linux.
//!
//! **M2, phase 05:** the AI's orders became commands of the engine's internal
//! lane (`EffectSink::command`): they run one tick boundary after the decision,
//! take part in the world's event queue while they wait, and draw their random
//! numbers as commands do. That moved every value below, on purpose. The values of
//! M1 (seed 1 after a hundred years: `0xdcd7_2158_6899_e464`; after ten:
//! `0x81b1_d755_8a76_294d`) live on in `tests/fixtures/m1`, read through the save
//! migration (`tests/save_compat.rs`).
//!
//! **M2, phase 20:** the sandbox uses the rule framework (events that chain and
//! ask for a choice, construction, opinions, modifier layers), its map has
//! terrain and typed edges that armies route by, the AI speaks with an issuer of
//! its own (which keys the random draws of its commands), and the `setup` table
//! is gone. That moved every value below, on purpose.
//!
//! **M3b, phase 04:** what reaches the state is keyed by a hash of a system's
//! name instead of its registration index (`SystemKey`, ADR-010): the random
//! streams of the systems, the system a waiting order names, and the draws of
//! the AI's orders, which no longer depend on where an order stands among all of
//! the boundary. Adding or moving a system now moves no other system's draws.
//! That moved every value below, on purpose, and it is the only cause: with the
//! key set back to the registration index and the old draws of the orders, every
//! earlier value came out unchanged. The values until then, after a hundred
//! years: seed 1 `0xab25_ab39_ea8d_a1b3`, seed 2 `0x6068_38b9_5ce1_5499`.
//! The other change of the phase, what an event subscriber draws from, moves no
//! value here: no subscriber of the sandbox draws.
//!
//! **M3b, phase 10:** the AI is `parva_ai` and knows only what its country
//! knows (ADR-031, ADR-032). Its character is content (`ai_profile`), it keeps
//! goals and a memory of unanswered orders, it starts on the second day, what
//! lies beyond the borders is as old as the news of it, and the world holds two
//! new columns (the armies of a province and of a country), their frames and the
//! AI tables. That moved every value below, on purpose. The values until then,
//! after a hundred years: seed 1 `0xdf1b_9101_25b9_2755`, seed 2
//! `0x6ee9_3291_9f04_c78a`.
//!
//! **M4a, phase 09:** the world holds the economy (ADR-024): the tables of
//! markets, their goods, cohorts, workplaces and the ledger, the new content of
//! goods, recipes and strata, and the frames of prices. The treasury is a
//! balance that changes by postings, upkeep and construction are paid to the
//! people, what an event writes to a treasury or a population is posted by a
//! handler, and the population of a province is observed and summed from its
//! cohorts. That moved every value below, on purpose. The values until then,
//! after a hundred years: seed 1 `0xadb5_49b0_2d76_901d`, seed 2
//! `0xb9eb_8f36_85da_58b4`.
//!
//! **M4a, phase 10:** every market runs its cycle once a quarter (ADR-023,
//! ADR-024): work and production, consumption, pay, a tax on what is earned,
//! births, deaths and moves, the step of the prices and trade between markets.
//! A country no longer collects taxes on development and spends a share of its
//! treasury at its markets, and the content of goods, recipes and strata
//! changed with the price modifiers. That moved every value below, on purpose.
//! The values until then, after a hundred years: seed 1
//! `0xd6cf_cbf4_f287_75ec`, seed 2 `0x065d_97d4_83e1_db99`.
//!
//! **M4a, phase 11:** the AI knows its markets (ADR-031) and invests in their
//! workplaces (`invest`, `sandbox.invest`), and its tax thresholds follow the
//! scale of the taxes on what is earned. That moved every value below, on
//! purpose. The values until then, after a hundred years: seed 1
//! `0xb569_d5b0_084f_4e96`, seed 2 `0xa043_395d_2400_3397`.
//!
//! **M4a, phase 12:** the balance of the economy: a market pays out all of its
//! money to those at work, so that a market that buys more than it sells is not
//! drained by its neighbours, and weaving is done in every province, so that no
//! market lacks cloth. That moved every value below, on purpose. The values
//! until then, after a hundred years: seed 1 `0x2bb2_600d_d33e_d2de`, seed 2
//! `0x2a21_adf9_06a6_ffc2`.
//!
//! **M4b, phase 02:** money grows with the people, so that the economy does not
//! run out of it after some two hundred and fifty years: a cohort that grew over
//! its turn brings new gold into the world (`minted`, by the
//! `minted_wealth_permille` of its stratum), and a plague kills a tenth of the
//! people of a capital instead of a fixed number. Both change the course of
//! every run, which moved every value below, on purpose. The values until then,
//! after a hundred years: seed 1 `0x3130_60a0_a4bb_047d`, seed 2
//! `0x49b9_1b1c_4b93_44ec`.

mod common;

use std::thread;

use common::*;

/// The world hash after a hundred years from seed 1: `sandbox run --headless
/// --years 100 --seed 1`.
const GOLDEN_SEED_1: u64 = 0x3b2c_84fb_7b52_c564;

/// The same century from seed 2.
const GOLDEN_SEED_2: u64 = 0x99fb_6c5f_df40_4ba0;

/// `(years run, hash after the last tick of the last of them)` of seed 1, so a
/// divergence can be placed in time before it is bisected.
const CHECKPOINTS_SEED_1: [(i32, u64); 4] = [
    (1, 0xd0bf_a60d_4f2f_839d),
    (10, 0xe69e_d7a5_51b6_5534),
    (50, 0x87fa_b96f_d297_925a),
    (100, 0x3b2c_84fb_7b52_c564),
];

/// The hashes of seed 2 at the same moments.
const CHECKPOINTS_SEED_2: [(i32, u64); 4] = [
    (1, 0x6a52_c9cb_62a2_4b92),
    (10, 0x0c0e_e2ab_2b60_bc39),
    (50, 0x0927_3f38_31ab_237f),
    (100, 0x99fb_6c5f_df40_4ba0),
];

fn century(seed: u64) -> parva_sim::Sim {
    let mut sim = new_sim(&base_db(), seed);
    sim.run_until(ticks_for_years(100)).expect("a century runs");
    sim
}

fn checkpoints(sim: &parva_sim::Sim, expected: &[(i32, u64)]) {
    for (years, hash) in expected {
        let tick = ticks_for_years(*years) - 1;
        let entry = sim
            .hash_log()
            .entries()
            .iter()
            .find(|entry| entry.tick == tick)
            .unwrap_or_else(|| panic!("no hash for tick {tick}"));
        assert_eq!(
            entry.hash, *hash,
            "world hash after {years} year(s) (tick {tick}): got {:#018x}",
            entry.hash
        );
    }
}

#[test]
fn a_century_from_seed_1_ends_in_the_golden_hash() {
    let sim = century(1);
    assert_eq!(
        sim.world().hash(),
        GOLDEN_SEED_1,
        "got {:#018x}",
        sim.world().hash()
    );
    checkpoints(&sim, &CHECKPOINTS_SEED_1);
}

#[test]
fn a_century_from_seed_2_ends_in_its_golden_hash() {
    let sim = century(2);
    assert_eq!(
        sim.world().hash(),
        GOLDEN_SEED_2,
        "got {:#018x}",
        sim.world().hash()
    );
    checkpoints(&sim, &CHECKPOINTS_SEED_2);
}

/// The command line prints the golden hash too: this is what CI compares across
/// operating systems (`run --headless --years 100 --seed 1`).
#[test]
fn the_command_line_reports_the_golden_hash() {
    let out = sandbox(&[
        "run",
        "--headless",
        "--years",
        "100",
        "--seed",
        "1",
        "--format",
        "json",
    ]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let value = document(&out);
    assert_eq!(value["ok"], true);
    assert_eq!(
        value["result"]["final_hash"],
        format!("{GOLDEN_SEED_1:#018x}")
    );
}

/// The binary itself, as a player or an agent runs it, prints the golden hash:
/// `sandbox run --headless --years 100 --seed 1 --format json`.
#[test]
fn the_sandbox_binary_prints_the_golden_hash() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_sandbox"))
        .args([
            "run",
            "--headless",
            "--years",
            "100",
            "--seed",
            "1",
            "--format",
            "json",
        ])
        .output()
        .expect("the sandbox binary runs");
    assert!(output.status.success(), "{output:?}");
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document");
    assert_eq!(value["ok"], true);
    assert_eq!(
        value["result"]["final_hash"],
        format!("{GOLDEN_SEED_1:#018x}")
    );
}

/// Several simulations at once, in as many threads, do not disturb each other or
/// the result: everything shared between them (the map, the compiled content,
/// the route cache) is constant data.
#[test]
fn the_hash_does_not_depend_on_how_many_simulations_run_at_once() {
    let db = base_db();
    let hashes: Vec<u64> = thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let mut sim = new_sim(&db, 1);
                    sim.run_until(ticks_for_years(20))
                        .expect("twenty years run");
                    sim.world().hash()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("the thread finished"))
            .collect()
    });
    let mut alone = new_sim(&db, 1);
    alone
        .run_until(ticks_for_years(20))
        .expect("twenty years run");
    assert!(
        hashes.iter().all(|hash| *hash == alone.world().hash()),
        "{hashes:#x?} vs {:#x}",
        alone.world().hash()
    );
}

/// A table-by-table hash (what `bisect` compares) is just as stable.
#[test]
fn table_hashes_are_stable_between_runs() {
    let db = base_db();
    let first = {
        let mut sim = new_sim(&db, 1);
        sim.run_until(ticks_for_years(5)).expect("five years run");
        sim.world().table_hashes()
    };
    let second = {
        let mut sim = new_sim(&db, 1);
        sim.run_until(ticks_for_years(5)).expect("five years run");
        sim.world().table_hashes()
    };
    assert_eq!(first, second);
    let names: Vec<&str> = first.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "ai_goal",
            "ai_memory",
            "army",
            "cohort",
            "cooldown",
            "country",
            "country_frames",
            "event_history",
            "group",
            "group_member",
            "ledger_external",
            "ledger_line",
            "market",
            "market_good",
            "market_good_frames",
            "opinion",
            "pending_choice",
            "process",
            "province",
            "province_frames",
            "template_origin",
            "workplace"
        ]
    );
}
