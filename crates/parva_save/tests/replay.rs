//! A replay re-run from its log reproduces the recorded tick hashes, and says
//! where a run diverged when it does not.

mod common;

use parva_save::replay::{
    ReplayContent, ReplaySwap, SwapReplayError, SwapSource, verify_replay_with,
};
use parva_save::{CommandLane, DerivedLane};
use parva_save::{
    ContainerKind, Expect, Header, Limits, Replay, ReplayError, ReplayOutcome, ReplayOutcomeRef,
    ReplayStart, SaveError, SaveOptions, SystemNaming, decode_replay, encode_replay, encode_sim,
    load_save, read_replay_file, verify_replay, write_replay_file,
};
use parva_sim::{
    Access, CommandOutcome, CommandSource, ContentSwap, DecideCtx, EffectSink, Fx, Issuer,
    Resource, Schedule, Sim, SimBuilder, SystemError, SystemKey, SystemSpec,
};

use common::*;

/// Runs the script, plus commands scheduled far ahead that the plague at tick
/// 500 will make impossible, so the log holds rejected commands too.
fn run_with_doomed_commands(sim: &mut parva_sim::Sim, from: u64, to: u64) {
    for tick in from..to {
        if tick == from + 3 {
            for slot in 0..30u32 {
                let _ = sim.submit_at(
                    from + 700,
                    Issuer(7),
                    1_000 + u64::from(slot),
                    Gift {
                        agent: AgentId::new(slot, 0),
                        amount: Fx::from_int(5),
                    },
                );
            }
        }
        if tick % 37 == 5 {
            let _ = sim.submit(
                Issuer(1),
                tick + 1,
                Gift {
                    agent: AgentId::new((tick % 20) as u32, 0),
                    amount: Fx::from_int(3),
                },
            );
        }
        sim.step().unwrap();
    }
}

fn recorded_from_scenario(hash_interval: u64) -> Replay {
    let mut sim = full_sim(SEED);
    run_with_doomed_commands(&mut sim, 0, 900);
    Replay::record(
        &sim,
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        hash_interval,
    )
}

#[test]
fn replaying_the_log_reproduces_every_tick_hash() {
    let replay = recorded_from_scenario(1);
    assert!(
        replay
            .commands
            .iter()
            .any(|command| matches!(command.outcome, ReplayOutcomeRef::Rejected(_))),
        "the plague must have made some recorded commands impossible"
    );
    assert!(
        replay
            .commands
            .iter()
            .any(|c| c.outcome == ReplayOutcomeRef::Applied)
    );
    assert_eq!(replay.tick_hashes.len(), 900);

    // Through the file format and back.
    let bytes = encode_replay(&replay, &SaveOptions::default()).unwrap();
    let decoded = decode_replay(bytes, &Limits::default()).unwrap();
    assert_eq!(decoded, replay);

    let mut fresh = full_sim(SEED);
    let report = verify_replay(&mut fresh, &decoded).unwrap();
    assert_eq!(report.ticks_run, 900);
    assert_eq!(report.hashes_checked, 900);
    assert_eq!(report.commands_replayed, replay.commands.len() as u64);
}

#[test]
fn periodic_hashes_are_enough() {
    let replay = recorded_from_scenario(60);
    assert!(replay.tick_hashes.len() < 20);
    assert_eq!(
        replay.tick_hashes.last().unwrap().0,
        899,
        "the last tick is always kept"
    );
    let mut fresh = full_sim(SEED);
    let report = verify_replay(&mut fresh, &replay).unwrap();
    assert_eq!(report.hashes_checked, replay.tick_hashes.len() as u64);
}

#[test]
fn a_replay_can_start_from_a_save() {
    let mut first = full_sim(SEED);
    run_script(&mut first, 0, 400);
    let save = encode_sim(&first, &identity(), &registry(), &SaveOptions::default()).unwrap();

    // Record the second leg on a simulation built from the save.
    let loaded = load_save(
        save.clone(),
        &registry(),
        &Expect::default(),
        &Limits::default(),
    )
    .unwrap();
    let mut leg = sim_around(loaded.world, loaded.resume.seed);
    loaded.resume.apply_to(&mut leg);
    run_script(&mut leg, 400, 1100);
    let replay = Replay::record(&leg, identity(), ReplayStart::Save(save.clone()), 400, 1);
    assert_eq!(replay.start_tick, 400);
    assert_eq!(replay.end_tick, 1100);

    let decoded = decode_replay(
        encode_replay(&replay, &SaveOptions::default()).unwrap(),
        &Limits::default(),
    )
    .unwrap();
    let ReplayStart::Save(embedded) = &decoded.start else {
        panic!("the start must stay a save");
    };
    assert_eq!(*embedded, save);

    // Rebuild the start from the embedded save and replay.
    let again = load_save(
        embedded.clone(),
        &registry(),
        &Expect::default(),
        &Limits::default(),
    )
    .unwrap();
    let mut sim = sim_around(again.world, again.resume.seed);
    again.resume.apply_to(&mut sim);
    let report = verify_replay(&mut sim, &decoded).unwrap();
    assert_eq!(report.ticks_run, 700);
    assert_eq!(sim.world().hash(), leg.world().hash());
}

#[test]
fn a_tampered_hash_is_reported_at_its_tick() {
    let mut replay = recorded_from_scenario(1);
    let mut hashes = replay.tick_hashes.to_vec();
    hashes[321].1 ^= 1;
    replay.tick_hashes = hashes.into();
    let error = verify_replay(&mut full_sim(SEED), &replay).unwrap_err();
    assert!(
        matches!(error, ReplayError::Diverged { tick: 321, .. }),
        "{error}"
    );
}

#[test]
fn a_tampered_command_diverges_at_the_tick_it_runs() {
    let mut replay = recorded_from_scenario(1);
    let index = replay
        .commands
        .iter()
        .position(|command| {
            command.kind == "test.gift" && command.outcome == ReplayOutcomeRef::Applied
        })
        .unwrap();
    let mut commands = replay.commands.to_vec();
    let tick = commands[index].tick;
    // A bigger gift: the same command, a different amount in its payload.
    let last = commands[index].payload.len() - 8;
    commands[index].payload[last] ^= 0x04;
    replay.commands = commands.into();
    let error = verify_replay(&mut full_sim(SEED), &replay).unwrap_err();
    assert!(
        matches!(error, ReplayError::Diverged { tick: found, .. } if found == tick),
        "tick {tick}: {error}"
    );
}

#[test]
fn a_changed_outcome_is_reported_even_when_the_hashes_agree() {
    let mut replay = recorded_from_scenario(1);
    let index = replay
        .commands
        .iter()
        .position(|command| matches!(command.outcome, ReplayOutcomeRef::Rejected(_)))
        .unwrap();
    let mut commands = replay.commands.to_vec();
    commands[index].outcome = ReplayOutcome::Rejected("some.other.key".into());
    replay.commands = commands.into();
    let error = verify_replay(&mut full_sim(SEED), &replay).unwrap_err();
    assert!(
        matches!(error, ReplayError::CommandMismatch { index: found } if found == index),
        "{error}"
    );
}

#[test]
fn the_wrong_start_or_seed_is_refused_up_front() {
    let replay = recorded_from_scenario(1);
    let mut ahead = full_sim(SEED);
    ahead.step().unwrap();
    assert!(matches!(
        verify_replay(&mut ahead, &replay).unwrap_err(),
        ReplayError::StartMismatch {
            expected: 0,
            found: 1
        }
    ));
    assert!(matches!(
        verify_replay(&mut full_sim(SEED + 1), &replay).unwrap_err(),
        ReplayError::SeedMismatch { .. }
    ));
}

#[test]
fn replay_files_round_trip_and_their_header_reads_alone() {
    let dir = TempDir::new("replay");
    let path = dir.path("run.replay");
    let replay = recorded_from_scenario(10);
    write_replay_file(&path, &replay, &SaveOptions::default()).unwrap();
    assert_eq!(read_replay_file(&path, &Limits::default()).unwrap(), replay);

    let mut file = std::fs::File::open(&path).unwrap();
    let (header, _) = Header::read(&mut file, ContainerKind::Replay, &Limits::default()).unwrap();
    assert_eq!(header.game_id, "test-game");
    assert_eq!(header.tick, 0);
    assert_eq!(header.seed, SEED);
    assert_eq!(header.world_hash, replay.tick_hashes.last().unwrap().1);
}

#[test]
fn damaged_replays_are_refused_without_panicking() {
    let bytes = encode_replay(&recorded_from_scenario(10), &SaveOptions::default()).unwrap();
    let limits = Limits::default();
    for cut in (0..bytes.len()).step_by(37) {
        assert!(
            decode_replay(bytes[..cut].to_vec(), &limits).is_err(),
            "cut {cut}"
        );
    }
    for position in (0..bytes.len()).step_by(11) {
        let mut copy = bytes.clone();
        copy[position] ^= 0x20;
        assert!(decode_replay(copy, &limits).is_err(), "flip {position}");
    }
    // A save is not a replay, nor the other way round.
    let save = aged_save();
    assert!(matches!(
        decode_replay(save, &limits),
        Err(SaveError::BadMagic { .. })
    ));
    assert!(load_save(bytes, &registry(), &Expect::default(), &limits).is_err());
}

#[test]
fn inconsistent_replays_are_refused_when_written() {
    let options = SaveOptions::default();
    let good = recorded_from_scenario(10);

    let mut backwards = good.clone();
    backwards.end_tick = 0;
    backwards.start_tick = 5;
    assert!(matches!(
        encode_replay(&backwards, &options),
        Err(SaveError::Replay(_))
    ));

    let mut unordered = good.clone();
    let mut commands = unordered.commands.to_vec();
    commands.swap(0, 1);
    commands[0].tick = commands[1].tick + 1;
    unordered.commands = commands.into();
    assert!(matches!(
        encode_replay(&unordered, &options),
        Err(SaveError::Replay(_))
    ));

    let mut outside = good.clone();
    let mut commands = outside.commands.to_vec();
    commands[0].tick = outside.end_tick + 10;
    outside.commands = commands.into();
    assert!(matches!(
        encode_replay(&outside, &options),
        Err(SaveError::Replay(_))
    ));

    let mut hash_out_of_range = good.clone();
    hash_out_of_range.tick_hashes.push((good.end_tick + 5, 0));
    assert!(matches!(
        encode_replay(&hash_out_of_range, &options),
        Err(SaveError::Replay(_))
    ));

    // An embedded save at another tick than the replay claims.
    let mut mislabelled = good.clone();
    mislabelled.start = ReplayStart::Save(aged_save());
    assert!(matches!(
        encode_replay(&mislabelled, &options),
        Err(SaveError::Replay(_))
    ));

    // Ceilings apply to the log too.
    let tiny = SaveOptions {
        limits: Limits {
            max_records: 2,
            ..Limits::default()
        },
        ..SaveOptions::default()
    };
    assert!(matches!(
        encode_replay(&good, &tiny),
        Err(SaveError::LimitExceeded { .. })
    ));
}

fn varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

/// Re-encodes a replay container with one section replaced.
fn with_section(bytes: &[u8], name: &str, raw: Vec<u8>) -> Vec<u8> {
    use parva_save::{Codec, Container, Section, encode_container};
    let limits = Limits::default();
    let container = Container::parse(bytes.to_vec(), ContainerKind::Replay, &limits).unwrap();
    let header = container.header().clone();
    let sections = header
        .sections
        .iter()
        .map(|entry| {
            let payload = if entry.name == name {
                raw.clone()
            } else {
                container.reader().bytes(&entry.name, u64::MAX).unwrap()
            };
            Section::new(entry.name.clone(), Codec::Zstd, payload)
        })
        .collect();
    encode_container(header, sections, &limits).unwrap()
}

#[derive(serde::Serialize)]
struct ForgedReplayMeta {
    scenario: Option<String>,
    start_tick: u64,
    end_tick: u64,
}

#[test]
fn the_json_dump_budget_covers_replay_hashes() {
    // Three hundred thousand tick hashes: a few hundred KB of zstd, a JSON
    // object each if the dump believed the file.
    const TICKS: u64 = 300_000;
    let good = encode_replay(&recorded_from_scenario(10), &SaveOptions::default()).unwrap();
    let meta = ForgedReplayMeta {
        scenario: Some("test-world".into()),
        start_tick: 0,
        end_tick: TICKS,
    };
    let mut hashes = Vec::new();
    hashes.extend_from_slice(&TICKS.to_le_bytes());
    for tick in 0..TICKS {
        hashes.extend_from_slice(&tick.to_le_bytes());
        hashes.extend_from_slice(&0xABCDu64.to_le_bytes());
    }
    let bomb = with_section(&good, "replay/meta", postcard::to_allocvec(&meta).unwrap());
    let bomb = with_section(&bomb, "replay/hashes", hashes);
    assert!(bomb.len() < 2_000_000, "{}", bomb.len());

    let budget = Limits {
        max_dump_cells: 100_000,
        ..Limits::default()
    };
    let error = parva_save::dump_json(bomb.clone(), &budget).unwrap_err();
    assert!(matches!(error, SaveError::LimitExceeded { .. }), "{error}");
    // Within the budget the same file dumps, and decoding is unaffected.
    assert!(parva_save::dump_json(bomb.clone(), &Limits::default()).is_ok());
    assert!(decode_replay(bomb, &Limits::default()).is_ok());
}

#[test]
fn the_json_dump_budget_covers_replay_commands() {
    let good = encode_replay(&recorded_from_scenario(10), &SaveOptions::default()).unwrap();
    let budget = Limits {
        max_dump_cells: 20,
        ..Limits::default()
    };
    assert!(matches!(
        parva_save::dump_json(good.clone(), &budget).unwrap_err(),
        SaveError::LimitExceeded { .. }
    ));

    // A command log that declares 2^40 records is refused before it is decoded.
    let absurd = with_section(&good, "replay/commands", varint(1 << 40));
    assert!(matches!(
        decode_replay(absurd, &Limits::default()).unwrap_err(),
        SaveError::LimitExceeded { .. }
    ));
    assert!(parva_save::dump_json(good, &Limits::default()).is_ok());
}

#[test]
fn the_dump_does_not_charge_its_budget_for_the_embedded_start_save() {
    let mut first = full_sim(SEED);
    run_script(&mut first, 0, 400);
    let save = encode_sim(&first, &identity(), &registry(), &SaveOptions::default()).unwrap();
    let loaded = load_save(
        save.clone(),
        &registry(),
        &Expect::default(),
        &Limits::default(),
    )
    .unwrap();
    let mut leg = sim_around(loaded.world, loaded.resume.seed);
    loaded.resume.apply_to(&mut leg);
    run_script(&mut leg, 400, 410);
    let replay = Replay::record(&leg, identity(), ReplayStart::Save(save.clone()), 400, 100);
    let bytes = encode_replay(&replay, &SaveOptions::default()).unwrap();

    // The budget covers what the dump prints, two tick hashes among it, but not
    // the embedded save on top: only its length is printed, so it must not be
    // charged.
    assert_eq!(replay.tick_hashes.len(), 2);
    let budget = 200;
    assert!(
        2 * 50 + save.len() as u64 / 16 > budget,
        "the embedded save must cost more than the budget: {} bytes",
        save.len()
    );
    let limits = Limits {
        max_dump_cells: budget,
        ..Limits::default()
    };
    let dump = parva_save::dump_json(bytes, &limits).unwrap();
    assert_eq!(dump["start"]["save_bytes"], save.len());
}

// --- the internal lane ------------------------------------------------------------

/// Every 50 ticks a system asks for a gift for a live agent, and every third time
/// for one that does not exist, which the rules refuse.
fn ask_gifts(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() % 50 == 7 {
        let round = ctx.tick() / 50;
        let slot = if round % 3 == 2 {
            49_000
        } else {
            (round % 20) as u32
        };
        out.command(
            Issuer(3),
            Gift {
                agent: AgentId::new(slot, 0),
                amount: Fx::from_int(2),
            },
        );
    }
    Ok(())
}

/// Registration index of `ask_gifts`: it follows the four systems of `full_builder`.
const ASKING_SYSTEM: u32 = 4;

fn asking_sim() -> Sim {
    asking_sim_with(false)
}

/// [`asking_sim`], with a system that does nothing registered before `ask_gifts`
/// when `idle`.
fn asking_sim_with(idle: bool) -> Sim {
    let mut builder = full_builder(SEED);
    if idle {
        builder
            .add_system(SystemSpec::decide(
                "idle",
                Schedule::daily(),
                Access::new(),
                |_, _| Ok(()),
            ))
            .unwrap();
    }
    builder
        .add_system(SystemSpec::decide(
            "ask_gifts",
            Schedule::daily(),
            Access::new(),
            ask_gifts,
        ))
        .unwrap();
    builder.build(world_with_plague()).unwrap()
}

fn recorded_with_internal_commands() -> Replay {
    let mut sim = asking_sim();
    run_script(&mut sim, 0, 600);
    Replay::record(
        &sim,
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        1,
    )
}

#[test]
fn a_replay_keeps_internal_commands_apart_and_derives_them_again() {
    let replay = recorded_with_internal_commands();
    assert!(!replay.derived.is_empty(), "the system asked for commands");
    assert!(
        replay
            .derived
            .iter()
            .all(|derived| derived.command.kind == "test.gift"),
        "only what the system asked for"
    );
    assert!(
        replay
            .derived
            .iter()
            .any(|derived| matches!(derived.command.outcome, ReplayOutcomeRef::Rejected(_))),
        "a refused internal command is recorded with its reason"
    );
    assert!(
        replay
            .derived
            .iter()
            .all(|derived| derived.system == SystemKey::of("ask_gifts").0),
        "the system is named by its key"
    );
    assert_eq!(replay.derived_naming, SystemNaming::Key);
    // None of them is fed: the external list has the script's commands only.
    assert!(
        replay.commands.iter().all(|command| command.issuer != 3),
        "no internal command leaked into the fed lane"
    );

    let bytes = encode_replay(&replay, &SaveOptions::default()).unwrap();
    let decoded = decode_replay(bytes, &Limits::default()).unwrap();
    assert_eq!(decoded, replay);

    let mut fresh = asking_sim();
    let report = verify_replay(&mut fresh, &decoded).unwrap();
    assert_eq!(report.commands_replayed, replay.commands.len() as u64);
    assert_eq!(report.derived_commands, replay.derived.len() as u64);
    let derived_again = fresh
        .command_log()
        .sourced()
        .filter(|(_, source)| matches!(source, CommandSource::Internal { .. }))
        .count();
    assert_eq!(derived_again, replay.derived.len());
}

#[test]
fn a_derived_command_that_ran_differently_is_a_mismatch() {
    let replay = recorded_with_internal_commands();
    let external = replay.commands.len();

    let mut other_outcome = replay.clone();
    let position = other_outcome
        .derived
        .iter()
        .position(|derived| derived.command.outcome == ReplayOutcomeRef::Applied)
        .expect("an applied internal command");
    let mut derived = other_outcome.derived.to_vec();
    derived[position].command.outcome = ReplayOutcome::Rejected("x.y".into());
    other_outcome.derived = derived.into();
    assert!(matches!(
        verify_replay(&mut asking_sim(), &other_outcome).unwrap_err(),
        ReplayError::CommandMismatch { index } if index == external + position
    ));

    let mut missing = replay.clone();
    let mut derived = missing.derived.to_vec();
    derived.pop();
    missing.derived = derived.into();
    assert!(matches!(
        verify_replay(&mut asking_sim(), &missing).unwrap_err(),
        ReplayError::CommandMismatch { .. }
    ));

    let mut other_system = replay.clone();
    let mut derived = other_system.derived.to_vec();
    derived[0].system += 1;
    other_system.derived = derived.into();
    assert!(matches!(
        verify_replay(&mut asking_sim(), &other_system).unwrap_err(),
        ReplayError::CommandMismatch { index } if index == external
    ));
}

#[test]
fn a_system_added_before_the_asking_one_leaves_the_derived_lane_alone() {
    let replay = recorded_with_internal_commands();
    let mut moved = asking_sim_with(true);
    let asker = moved
        .systems()
        .by_key(SystemKey::of("ask_gifts"))
        .expect("the system is registered")
        .id();
    assert_eq!(asker, ASKING_SYSTEM + 1, "it moved");
    let report = verify_replay(&mut moved, &replay).expect("the replay reproduces");
    assert_eq!(report.derived_commands, replay.derived.len() as u64);
}

/// The replay as a build before the keys wrote it: registration indexes.
fn named_by_index(mut replay: Replay) -> Replay {
    let mut derived = replay.derived.to_vec();
    for command in &mut derived {
        command.system = ASKING_SYSTEM;
    }
    replay.derived = derived.into();
    replay.derived_naming = SystemNaming::RegistrationIndex;
    replay
}

/// Re-encodes a replay container with the schema version of one section changed.
fn with_section_version(bytes: &[u8], name: &str, version: u16) -> Vec<u8> {
    use parva_save::{Codec, Container, Section, encode_container};
    let limits = Limits::default();
    let container = Container::parse(bytes.to_vec(), ContainerKind::Replay, &limits).unwrap();
    let header = container.header().clone();
    let sections = header
        .sections
        .iter()
        .map(|entry| {
            let payload = container.reader().bytes(&entry.name, u64::MAX).unwrap();
            let mut section = Section::new(entry.name.clone(), Codec::Zstd, payload);
            section.schema_version = if entry.name == name {
                version
            } else {
                entry.schema_version
            };
            section
        })
        .collect();
    encode_container(header, sections, &limits).unwrap()
}

#[test]
fn the_derived_section_says_how_it_names_the_system() {
    let version_of = |bytes: &[u8]| {
        parva_save::container::Container::parse(
            bytes.to_vec(),
            ContainerKind::Replay,
            &Limits::default(),
        )
        .unwrap()
        .header()
        .section("replay/derived")
        .expect("the section")
        .schema_version
    };
    let keyed = recorded_with_internal_commands();
    let bytes = encode_replay(&keyed, &SaveOptions::default()).unwrap();
    assert_eq!(version_of(&bytes), 2);
    assert!(matches!(
        decode_replay(
            with_section_version(&bytes, "replay/derived", 3),
            &Limits::default()
        ),
        Err(SaveError::UnsupportedVersion { found: 3, .. })
    ));

    // An older file holds indexes, is read as such and is written back as such.
    let old = named_by_index(keyed);
    let bytes = encode_replay(&old, &SaveOptions::default()).unwrap();
    assert_eq!(version_of(&bytes), 1);
    let decoded = decode_replay(bytes, &Limits::default()).unwrap();
    assert_eq!(decoded, old);
    verify_replay(&mut asking_sim(), &decoded).expect("its own systems reproduce it");
    assert!(matches!(
        verify_replay(&mut asking_sim_with(true), &decoded).unwrap_err(),
        ReplayError::CommandMismatch { index } if index == decoded.commands.len()
    ));
}

#[test]
fn a_run_without_internal_commands_writes_no_derived_section() {
    let replay = recorded_from_scenario(1);
    assert!(replay.derived.is_empty());
    let bytes = encode_replay(&replay, &SaveOptions::default()).unwrap();
    let container =
        parva_save::container::Container::parse(bytes, ContainerKind::Replay, &Limits::default())
            .unwrap();
    assert!(!container.has_section("replay/derived"));
    assert!(container.has_section("replay/commands"));

    let with = recorded_with_internal_commands();
    let bytes = encode_replay(&with, &SaveOptions::default()).unwrap();
    let container =
        parva_save::container::Container::parse(bytes, ContainerKind::Replay, &Limits::default())
            .unwrap();
    assert!(container.has_section("replay/derived"));
}

#[test]
fn derived_commands_are_held_to_the_same_checks_as_fed_ones() {
    let options = SaveOptions::default();
    let mut outside = recorded_with_internal_commands();
    let mut derived = outside.derived.to_vec();
    derived[0].command.tick = outside.end_tick + 10;
    outside.derived = derived.into();
    assert!(matches!(
        encode_replay(&outside, &options),
        Err(SaveError::Replay(_))
    ));

    let tiny = SaveOptions {
        limits: Limits {
            max_records: 3,
            ..Limits::default()
        },
        ..SaveOptions::default()
    };
    assert!(matches!(
        encode_replay(&recorded_with_internal_commands(), &tiny),
        Err(SaveError::LimitExceeded { .. })
    ));
}

#[test]
fn an_internal_command_waiting_in_a_save_survives_the_load() {
    // Stop right after the tick that asked: the command is queued, not yet run.
    let mut first = asking_sim();
    first.run_until(8).unwrap();
    assert!(first.command_log().is_empty());
    let save = encode_sim(&first, &identity(), &registry(), &SaveOptions::default()).unwrap();
    let loaded = load_save(save, &registry(), &Expect::default(), &Limits::default()).unwrap();
    let mut resumed = {
        let mut builder = full_builder(loaded.resume.seed);
        builder
            .add_system(SystemSpec::decide(
                "ask_gifts",
                Schedule::daily(),
                Access::new(),
                ask_gifts,
            ))
            .unwrap();
        builder.build(loaded.world).unwrap()
    };
    loaded.resume.apply_to(&mut resumed);
    first.run_until(100).unwrap();
    resumed.run_until(100).unwrap();
    assert_eq!(first.world().hash(), resumed.world().hash());
    assert_eq!(
        first.command_log().records(),
        resumed.command_log().records()
    );
    assert!(
        resumed
            .command_log()
            .records()
            .iter()
            .any(|record| record.outcome == CommandOutcome::Applied),
        "the command that was waiting in the save ran after the load"
    );
}

// --- content swaps --------------------------------------------------------------

/// What a content swap changes: the bonus every day pays region 0.
#[derive(Debug)]
struct Rates {
    bonus: i64,
}

impl Resource for Rates {
    const NAME: &'static str = "test.rates";

    fn fingerprint(&self) -> [u8; 32] {
        [self.bonus.to_le_bytes()[0]; 32]
    }
}

fn pay_bonus(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let bonus = ctx.resource::<Rates>()?.bonus;
    out.emit(
        0,
        AddWealth {
            region: RegionId::new(0, 0),
            amount: Fx::from_int(bonus),
        },
    );
    Ok(())
}

fn rates_builder(seed: u64, bonus: i64) -> SimBuilder {
    let mut builder = full_builder(seed);
    builder
        .resource(std::sync::Arc::new(Rates { bonus }))
        .unwrap()
        .add_system(SystemSpec::decide(
            "pay_bonus",
            Schedule::daily(),
            Access::new().resource::<Rates>().write::<RegionTable>(),
            pay_bonus,
        ))
        .unwrap();
    builder
}

fn rates_sim(bonus: i64) -> Sim {
    rates_builder(SEED, bonus)
        .build(world_with_plague())
        .unwrap()
}

/// The fingerprint a content with `bonus` has.
fn fingerprint_of(bonus: i64) -> [u8; 32] {
    Rates { bonus }.fingerprint()
}

fn swap_to(bonus: i64) -> ContentSwap {
    ContentSwap::new(fingerprint_of(bonus)).with_resource(std::sync::Arc::new(Rates { bonus }))
}

/// A bundle is `bonus` as text here; the host that records one knows its own form.
fn bundle_of(bonus: i64) -> Vec<u8> {
    bonus.to_string().into_bytes()
}

/// Rebuilds a content from its bundle, or from a table of what is "cached".
struct Source {
    cached: Vec<i64>,
    asked: Vec<([u8; 32], bool)>,
    /// Builds the wrong content: a value that is not what the fingerprint says.
    lie_about: Option<i64>,
}

impl Source {
    fn new(cached: &[i64]) -> Source {
        Source {
            cached: cached.to_vec(),
            asked: Vec::new(),
            lie_about: None,
        }
    }
}

impl SwapSource for Source {
    fn swap(
        &mut self,
        fingerprint: &[u8; 32],
        bundle: Option<&[u8]>,
    ) -> Result<ContentSwap, String> {
        self.asked.push((*fingerprint, bundle.is_some()));
        let bonus = match bundle {
            Some(bytes) => std::str::from_utf8(bytes)
                .map_err(|_| "not text".to_owned())?
                .parse::<i64>()
                .map_err(|error| error.to_string())?,
            None => *self
                .cached
                .iter()
                .find(|bonus| fingerprint_of(**bonus) == *fingerprint)
                .ok_or_else(|| "no embedded bundle and nothing cached".to_owned())?,
        };
        let swap = swap_to(bonus);
        match self.lie_about {
            Some(other) if other == bonus => Ok(ContentSwap::new(*fingerprint)
                .with_resource(std::sync::Arc::new(Rates { bonus: bonus + 100 }))),
            _ => Ok(swap),
        }
    }
}

/// 300 ticks with swaps to 4 (tick 50), 9 (tick 120), 4 again (tick 200) and 1 at
/// the very boundary the run ends at.
fn run_with_swaps() -> Sim {
    let mut sim = rates_sim(1);
    for tick in 0..300u64 {
        match tick {
            50 | 200 => sim.apply_content_swap(swap_to(4)).unwrap(),
            120 => sim.apply_content_swap(swap_to(9)).unwrap(),
            _ => {}
        }
        if tick % 37 == 5 {
            let _ = sim.submit(
                Issuer(1),
                tick + 1,
                Gift {
                    agent: AgentId::new((tick % 20) as u32, 0),
                    amount: Fx::from_int(3),
                },
            );
        }
        sim.step().unwrap();
    }
    sim.apply_content_swap(swap_to(1)).unwrap();
    sim
}

fn recorded_with_swaps() -> Replay {
    let sim = run_with_swaps();
    Replay::record(
        &sim,
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        1,
    )
}

#[test]
fn a_run_with_content_swaps_replays_to_the_same_hashes() {
    let mut replay = recorded_with_swaps();
    assert_eq!(
        replay.swaps,
        [
            ReplaySwap {
                tick: 50,
                fingerprint: fingerprint_of(4)
            },
            ReplaySwap {
                tick: 120,
                fingerprint: fingerprint_of(9)
            },
            ReplaySwap {
                tick: 200,
                fingerprint: fingerprint_of(4)
            },
            ReplaySwap {
                tick: 300,
                fingerprint: fingerprint_of(1)
            },
        ]
    );
    // The swaps are in their own lane: not fed as commands.
    assert!(
        replay
            .commands
            .iter()
            .all(|c| c.kind != "engine.content_swap")
    );
    assert!(
        replay
            .derived
            .iter()
            .all(|c| c.command.kind != "engine.content_swap")
    );

    // A bundle is kept once however often the run switched to it, and only for a swap it made.
    assert!(replay.embed_content(fingerprint_of(4), bundle_of(4)));
    assert!(!replay.embed_content(fingerprint_of(4), bundle_of(4)));
    assert!(!replay.embed_content(fingerprint_of(5), bundle_of(5)));
    assert!(replay.embed_content(fingerprint_of(9), bundle_of(9)));
    assert_eq!(replay.contents.len(), 2);

    let bytes = encode_replay(&replay, &SaveOptions::default()).unwrap();
    let decoded = decode_replay(bytes, &Limits::default()).unwrap();
    assert_eq!(decoded, replay);

    // 1 is not embedded: it comes from the cache; 4 and 9 come from their bundles.
    let mut source = Source::new(&[1]);
    let mut fresh = rates_sim(1);
    let report = verify_replay_with(&mut fresh, &decoded, &mut source).unwrap();
    assert_eq!(report.ticks_run, 300);
    assert_eq!(report.hashes_checked, 300);
    assert_eq!(
        source.asked,
        [
            (fingerprint_of(4), true),
            (fingerprint_of(9), true),
            (fingerprint_of(4), true),
            (fingerprint_of(1), false),
        ]
    );
    // The replayed run ended where the recorded one did, content included.
    let recorded = run_with_swaps();
    assert_eq!(fresh.world().hash(), recorded.world().hash());
    assert_eq!(fresh.command_log().hash(), recorded.command_log().hash());
    assert_eq!(fresh.world().resource::<Rates>().unwrap().bonus, 1);
}

#[test]
fn a_replay_without_swaps_has_neither_section_and_needs_no_source() {
    let replay = recorded_from_scenario(60);
    assert!(replay.swaps.is_empty() && replay.contents.is_empty());
    let bytes = encode_replay(&replay, &SaveOptions::default()).unwrap();
    for name in ["replay/swaps", "replay/content"] {
        assert!(
            !bytes
                .windows(name.len())
                .any(|window| window == name.as_bytes()),
            "{name}"
        );
    }
    // The source is never asked, and the result is the plain verification's.
    struct Never;
    impl SwapSource for Never {
        fn swap(&mut self, _: &[u8; 32], _: Option<&[u8]>) -> Result<ContentSwap, String> {
            panic!("a replay without swaps asked for content");
        }
    }
    let with = verify_replay_with(&mut full_sim(SEED), &replay, &mut Never).unwrap();
    let plain = verify_replay(&mut full_sim(SEED), &replay).unwrap();
    assert_eq!(with, plain);
}

#[test]
fn the_plain_verification_refuses_a_replay_that_has_swaps() {
    let replay = recorded_with_swaps();
    let error = verify_replay(&mut rates_sim(1), &replay).unwrap_err();
    assert!(matches!(error, ReplayError::Submit { .. }), "{error}");
}

#[test]
fn content_that_cannot_be_rebuilt_or_is_not_the_recorded_one_is_reported() {
    let mut replay = recorded_with_swaps();
    replay.embed_content(fingerprint_of(4), bundle_of(4));

    // 9 has no bundle and is not cached.
    let error = verify_replay_with(&mut rates_sim(1), &replay, &mut Source::new(&[1])).unwrap_err();
    match error {
        SwapReplayError::Swap {
            index,
            tick,
            reason,
        } => {
            assert_eq!((index, tick), (1, 120));
            assert!(reason.contains("nothing cached"), "{reason}");
        }
        other => panic!("{other}"),
    }

    // A source that builds something else under the recorded fingerprint: the
    // resources differ from the recorded run's, so the hashes diverge at once.
    let mut source = Source::new(&[1, 9]);
    source.lie_about = Some(4);
    let error = verify_replay_with(&mut rates_sim(1), &replay, &mut source).unwrap_err();
    assert!(
        matches!(
            error,
            SwapReplayError::Replay(ReplayError::Diverged { tick: 50, .. })
        ),
        "{error}"
    );

    // A swap whose fingerprint is not the one asked for.
    struct Wrong;
    impl SwapSource for Wrong {
        fn swap(&mut self, _: &[u8; 32], _: Option<&[u8]>) -> Result<ContentSwap, String> {
            Ok(swap_to(77))
        }
    }
    let error = verify_replay_with(&mut rates_sim(1), &replay, &mut Wrong).unwrap_err();
    assert!(
        matches!(&error, SwapReplayError::Swap { index: 0, reason, .. } if reason.contains("another fingerprint")),
        "{error}"
    );
}

#[test]
fn a_run_that_swapped_when_the_recording_did_not_is_a_mismatch() {
    // The replayed simulation swaps by itself at tick 10 on top of the recording's.
    let replay = recorded_with_swaps();
    let mut extra = rates_sim(1);
    extra.run(10).unwrap();
    extra.apply_content_swap(swap_to(1)).unwrap();
    // Not at the start tick: the replay refuses it before running anything.
    let error = verify_replay_with(&mut extra, &replay, &mut Source::new(&[1, 4, 9])).unwrap_err();
    assert!(
        matches!(
            error,
            SwapReplayError::Replay(ReplayError::StartMismatch { .. })
        ),
        "{error}"
    );
}

#[test]
fn malformed_swap_lanes_are_refused_when_written_and_when_read() {
    let good = recorded_with_swaps();
    let options = SaveOptions::default();
    let mut cases: Vec<(&str, Replay)> = Vec::new();

    let mut out_of_order = good.clone();
    out_of_order.swaps.swap(0, 1);
    cases.push(("out of order", out_of_order));

    let mut past_the_end = good.clone();
    past_the_end.swaps.push(ReplaySwap {
        tick: good.end_tick + 1,
        fingerprint: fingerprint_of(1),
    });
    cases.push(("past the end", past_the_end));

    let mut twice = good.clone();
    twice.contents = vec![
        ReplayContent {
            fingerprint: fingerprint_of(4),
            bundle: bundle_of(4),
        },
        ReplayContent {
            fingerprint: fingerprint_of(4),
            bundle: bundle_of(4),
        },
    ];
    cases.push(("embedded twice", twice));

    let mut orphan = good.clone();
    orphan.contents = vec![ReplayContent {
        fingerprint: fingerprint_of(5),
        bundle: bundle_of(5),
    }];
    cases.push(("belongs to no swap", orphan));

    for (name, replay) in cases {
        let error = encode_replay(&replay, &options).unwrap_err();
        assert!(matches!(error, SaveError::Replay(_)), "{name}: {error}");
    }
}

/// Both lists come from the file, so checking one against the other must not
/// cost their product: that took minutes at this length. The deadline is far above
/// what the check needs and far below what a scan per entry would.
#[test]
fn many_content_swaps_are_checked_in_reasonable_time() {
    const COUNT: u64 = 200_000;
    let mut replay = recorded_with_swaps();
    let fingerprint = |index: u64| {
        let mut bytes = [0u8; 32];
        bytes[24..].copy_from_slice(&index.to_be_bytes());
        bytes
    };
    replay.swaps = (0..COUNT)
        .map(|index| ReplaySwap {
            tick: replay.end_tick,
            fingerprint: fingerprint(index),
        })
        .collect();
    // In reverse, so that a scan of the swaps would not find an entry early.
    replay.contents = (0..COUNT)
        .rev()
        .map(|index| ReplayContent {
            fingerprint: fingerprint(index),
            bundle: Vec::new(),
        })
        .collect();

    let (done, deadline) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // Far past the default ceiling on swaps, which would hide the cost.
        let limits = Limits {
            max_swaps: COUNT + 1,
            ..Limits::default()
        };
        let options = SaveOptions {
            limits: limits.clone(),
            ..SaveOptions::default()
        };
        let bytes = encode_replay(&replay, &options).unwrap();
        let read = decode_replay(bytes, &limits).unwrap();
        assert!(read == replay);
        // A repeat at the very end is still found.
        replay.contents.push(replay.contents[0].clone());
        let error = encode_replay(&replay, &options).unwrap_err();
        done.send(error.to_string()).unwrap();
    });
    let error = deadline
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the swap checks finish in time");
    assert!(
        error.contains(&format!("content {COUNT} is embedded twice")),
        "{error}"
    );
}

#[test]
fn an_embedded_bundle_over_the_ceiling_is_refused() {
    let mut replay = recorded_with_swaps();
    let limits = Limits {
        max_file_len: 1 << 20,
        max_section_len: 64,
        ..Limits::default()
    };
    replay.contents = vec![ReplayContent {
        fingerprint: fingerprint_of(4),
        bundle: vec![0; 1000],
    }];
    let options = SaveOptions {
        limits: limits.clone(),
        ..SaveOptions::default()
    };
    assert!(matches!(
        encode_replay(&replay, &options).unwrap_err(),
        SaveError::LimitExceeded { .. }
    ));
}

#[test]
fn the_origin_is_written_only_when_there_is_one_and_takes_no_part_in_verifying() {
    let plain = recorded_from_scenario(60);
    assert!(plain.origin.is_none());
    let plain_bytes = encode_replay(&plain, &SaveOptions::default()).unwrap();
    assert!(
        !plain_bytes
            .windows(13)
            .any(|window| window == b"replay/origin"),
        "no origin, no section"
    );

    let stamped = plain.clone().with_origin("engine 1.0, debug", Some("dev"));
    let bytes = encode_replay(&stamped, &SaveOptions::default()).unwrap();
    assert_ne!(bytes, plain_bytes);
    let decoded = decode_replay(bytes, &Limits::default()).unwrap();
    assert_eq!(decoded, stamped);
    assert_eq!(decoded.origin.unwrap().mode.as_deref(), Some("dev"));
    verify_replay(&mut full_sim(SEED), &stamped).unwrap();

    let too_long = plain.with_origin("x".repeat(parva_save::replay::MAX_ORIGIN_LEN + 1), None);
    assert!(matches!(
        encode_replay(&too_long, &SaveOptions::default()).unwrap_err(),
        SaveError::Replay(_)
    ));
}

/// A run of the script on a simulation whose command log keeps five records.
fn bounded_run() -> Sim {
    let mut sim = full_sim(SEED);
    sim.set_command_log_limit(Some(5));
    run_with_doomed_commands(&mut sim, 0, 900);
    assert!(sim.command_log().dropped() > 0);
    sim
}

#[test]
fn a_replay_of_a_log_that_dropped_records_is_neither_written_nor_verified() {
    let sim = bounded_run();
    let dropped = sim.command_log().dropped();
    let replay = Replay::record(
        &sim,
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        1,
    );
    assert_eq!(replay.dropped_records(), dropped);
    let error = encode_replay(&replay, &SaveOptions::default()).unwrap_err();
    assert!(
        matches!(error, SaveError::IncompleteCommandLog { dropped: found } if found == dropped),
        "{error}"
    );
    assert!(error.to_string().contains("command_log_limit"), "{error}");
    assert!(matches!(
        verify_replay(&mut full_sim(SEED), &replay),
        Err(ReplayError::Incomplete { dropped: found }) if found == dropped
    ));
}

#[test]
fn a_bounded_log_that_dropped_nothing_records_a_whole_replay() {
    let mut sim = full_sim(SEED);
    sim.set_command_log_limit(Some(10_000));
    run_with_doomed_commands(&mut sim, 0, 900);
    let replay = Replay::record(
        &sim,
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        1,
    );
    assert_eq!(replay.dropped_records(), 0);
    assert_eq!(replay, recorded_from_scenario(1));
    encode_replay(&replay, &SaveOptions::default()).unwrap();
}

#[test]
fn a_bounded_simulation_verifies_a_whole_replay_and_keeps_its_limit() {
    let replay = recorded_from_scenario(1);
    assert!(replay.commands.len() > 5);
    let mut sim = full_sim(SEED);
    sim.set_command_log_limit(Some(5));
    let report = verify_replay(&mut sim, &replay).expect("no false mismatch");
    assert_eq!(report.commands_replayed, replay.commands.len() as u64);
    assert_eq!(sim.config().command_log_limit, Some(5));
    assert_eq!(sim.command_log().len(), 5);
}

#[test]
fn the_lanes_of_a_replay_read_as_the_records_they_were_made_of() {
    let replay = recorded_with_internal_commands();
    let commands = replay.commands.to_vec();
    let derived = replay.derived.to_vec();
    assert_eq!(replay.commands.iter().len(), commands.len());
    assert_eq!(CommandLane::from(commands.clone()), replay.commands);
    assert_eq!(DerivedLane::from(derived.clone()), replay.derived);

    let mut kept = replay.clone();
    let from = commands[commands.len() / 2].tick;
    kept.commands.retain(|command| command.tick >= from);
    kept.derived.retain(|derived| derived.command.tick >= from);
    kept.tick_hashes.retain(|(tick, _)| tick >= from);
    let mut expected = commands;
    expected.retain(|command| command.tick >= from);
    assert_eq!(kept.commands.to_vec(), expected);
    let mut expected = derived;
    expected.retain(|derived| derived.command.tick >= from);
    assert_eq!(kept.derived.to_vec(), expected);
    assert_eq!(kept.tick_hashes.get(0).unwrap().0, from);
    assert_eq!(kept.tick_hashes.last(), replay.tick_hashes.last());
}
