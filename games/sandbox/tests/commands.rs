//! The commands, the AI that sends them, and the explanation of a modifier
//! (ADR-011, ADR-021): what a player may do, what is refused and why, and that the
//! AI is held to the same rules.

mod common;

use std::fs;

use common::*;
use parva_cli::{Game, SimStart};
use parva_det::rng::RngStream;
use parva_save::{Replay, ReplayStart, SaveIdentity, verify_replay};
use parva_sim::{
    Access, ByteReader, CanonWriter, Command, CommandOutcome, CommandRecord, CommandSource,
    DecideCtx, EffectSink, Fx, Issuer, PayloadSchema, ProcessTable, RefMapper, Schedule, Sim,
    SimBuilder, SubmitError, SystemError, SystemKey, SystemSpec, World,
};
use sandbox::SandboxGame;
use sandbox::sim::BUILD_COST;
use sandbox::sim::assemble;
use sandbox::sim::calendar::calendar;
use sandbox::sim::commands::{
    Build, DeclareWar, MoveArmy, SetController, SetTaxRate, controller_issuer, issuer_of,
    remap_issuer,
};
use sandbox::sim::construction::under_way;
use sandbox::sim::diplomacy::opinion;
use sandbox::sim::map::graph;
use sandbox::sim::map::{MapRoutes, days_for};
use sandbox::sim::systems::tax_efficiency;
use sandbox::sim::tables::{
    ArmyId, ArmyTable, CountryId, CountryTable, OpinionTable, ProvinceId, ProvinceTable,
};

/// The province row of a map key.
fn province(key: &str) -> ProvinceId {
    let row = graph()
        .expect("the map decodes")
        .provinces()
        .iter()
        .position(|info| info.key == key)
        .unwrap_or_else(|| panic!("no province `{key}`"));
    ProvinceId::new(u32::try_from(row).expect("a row fits"), 0)
}

fn army_of(sim: &Sim, owner: CountryId) -> ArmyId {
    let snapshot = sim.snapshot();
    let armies = snapshot.table::<ArmyTable>().expect("the army table");
    *armies.by_owner(owner).first().expect("an army")
}

fn denial_key(error: SubmitError) -> String {
    match error {
        SubmitError::Denied(denial) => denial.key,
        other => panic!("expected a denial, got {other}"),
    }
}

fn fresh() -> Sim {
    new_sim(&base_db(), SEED)
}

#[test]
fn a_player_sets_the_tax_rate() {
    let mut sim = fresh();
    let ita = country(&sim.snapshot(), "ita");
    let rate = Fx::from_ratio(3, 10);
    sim.submit(issuer_of(ita), 1, SetTaxRate { country: ita, rate })
        .expect("the command is accepted");
    sim.step().expect("a day runs");
    let snapshot = sim.snapshot();
    let countries = snapshot.table::<CountryTable>().expect("the country table");
    assert_eq!(countries.get_tax_rate(ita), Some(rate));
    let log = sim.command_log().records();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].kind, "sandbox.set_tax_rate");
}

#[test]
fn commands_that_break_the_rules_are_refused_and_say_why() {
    let sim = fresh();
    let snapshot = sim.snapshot();
    let (ita, fra) = (country(&snapshot, "ita"), country(&snapshot, "fra"));

    let ask = |issuer: Issuer, rate: Fx| sim.can_submit(issuer, &SetTaxRate { country: ita, rate });
    assert_eq!(
        ask(issuer_of(fra), Fx::from_ratio(1, 10)).unwrap_err().key,
        "command.not_your_country"
    );
    assert_eq!(
        ask(issuer_of(ita), Fx::from_ratio(9, 10)).unwrap_err().key,
        "tax.out_of_range"
    );
    assert_eq!(
        ask(issuer_of(ita), Fx::from_ratio(-1, 10)).unwrap_err().key,
        "tax.out_of_range"
    );
    assert!(ask(issuer_of(ita), Fx::from_ratio(1, 10)).is_ok());

    let army = army_of(&sim, ita);
    let go = |issuer: Issuer, key: &str| {
        sim.can_submit(
            issuer,
            &MoveArmy {
                army,
                destination: province(key),
            },
        )
    };
    assert_eq!(
        go(issuer_of(fra), "ita_napoli").unwrap_err().key,
        "command.not_your_army"
    );
    assert_eq!(
        go(issuer_of(ita), "ita_roma").unwrap_err().key,
        "move.already_there"
    );
    // Sardinia is an island: no land route leads there from Rome.
    assert_eq!(
        go(issuer_of(ita), "ita_cagliari").unwrap_err().key,
        "move.no_route"
    );
    // A sea is not a place to march to.
    let sea = graph()
        .expect("the map decodes")
        .provinces()
        .iter()
        .position(|info| info.key.starts_with("sea_"))
        .expect("a sea province");
    let sea = ProvinceId::new(u32::try_from(sea).expect("a row fits"), 0);
    let into_sea = sim.can_submit(
        issuer_of(ita),
        &MoveArmy {
            army,
            destination: sea,
        },
    );
    assert_eq!(into_sea.unwrap_err().key, "move.not_land");

    let war = |aggressor: CountryId, target: CountryId, issuer: Issuer| {
        sim.can_submit(issuer, &DeclareWar { aggressor, target })
    };
    assert_eq!(war(ita, ita, issuer_of(ita)).unwrap_err().key, "war.self");
    assert_eq!(
        war(ita, fra, issuer_of(fra)).unwrap_err().key,
        "command.not_your_country"
    );
    assert!(war(ita, fra, issuer_of(ita)).is_ok());

    // Through `submit` a refusal comes back as a denial and queues nothing.
    let mut sim = sim;
    let error = sim
        .submit(
            issuer_of(fra),
            1,
            SetTaxRate {
                country: ita,
                rate: Fx::from_ratio(1, 10),
            },
        )
        .unwrap_err();
    assert_eq!(denial_key(error), "command.not_your_country");
    assert_eq!(sim.pending_commands(), 0);
}

#[test]
fn an_army_walks_the_shortest_route_one_province_at_a_time() {
    let mut sim = fresh();
    let ita = country(&sim.snapshot(), "ita");
    let army = army_of(&sim, ita);
    let (from, to) = (province("ita_roma"), province("ita_napoli"));
    sim.submit(
        issuer_of(ita),
        1,
        MoveArmy {
            army,
            destination: to,
        },
    )
    .expect("the order is accepted");

    let graph = graph().expect("the map decodes");
    let expected = {
        let ids = &graph.provinces();
        parva_map::shortest_path(
            graph,
            ids[from.index() as usize].id,
            ids[to.index() as usize].id,
            parva_map::Mobility::Land,
        )
        .expect("a land route exists")
    };

    let mut visited = vec![from];
    let mut marching_days = 0u32;
    for _ in 0..200 {
        sim.step().expect("a day runs");
        let snapshot = sim.snapshot();
        let armies = snapshot.table::<ArmyTable>().expect("the army table");
        let location = armies.get_location(army).expect("the army lives");
        if location != *visited.last().expect("a start") {
            visited.push(location);
        }
        if armies
            .get_next_stop(army)
            .is_some_and(|stop| !stop.is_none())
        {
            marching_days += 1;
        }
        if location == to {
            assert!(
                armies.get_destination(army).is_some_and(|d| d.is_none()),
                "the order is cleared on arrival"
            );
            break;
        }
    }
    assert_eq!(visited.last(), Some(&to), "the army arrived: {visited:?}");
    // It went exactly along the shortest route.
    let walked: Vec<_> = visited
        .iter()
        .map(|row| graph.provinces()[row.index() as usize].id)
        .collect();
    assert_eq!(walked, expected.provinces);
    // And took the time the distances ask for: a leg takes as many days as its
    // distance needs; the order was given on the tick it started, so the first
    // leg has one day less to show.
    let legs: u32 = expected
        .provinces
        .windows(2)
        .map(|pair| days_for(graph.edge(pair[0], pair[1]).expect("an edge").distance))
        .sum();
    assert_eq!(
        marching_days + 1,
        legs,
        "{marching_days} days of march for {legs} days of legs"
    );
}

#[test]
fn a_war_is_declared_fought_and_ended_by_a_scheduled_peace() {
    let mut sim = fresh();
    let snapshot = sim.snapshot();
    let (ita, che) = (country(&snapshot, "ita"), country(&snapshot, "che"));
    drop(snapshot);
    sim.submit(
        issuer_of(ita),
        1,
        DeclareWar {
            aggressor: ita,
            target: che,
        },
    )
    .expect("the declaration is accepted");
    sim.step().expect("a day runs");

    let at_war = |sim: &Sim| {
        let snapshot = sim.snapshot();
        let countries = snapshot.table::<CountryTable>().expect("the country table");
        (
            countries.get_at_war(ita),
            countries.get_enemy(ita),
            countries.get_at_war(che),
            countries.get_enemy(che),
            countries.get_truce_until(ita),
        )
    };
    let (a, ae, b, be, _) = at_war(&sim);
    assert_eq!((a, ae), (Some(true), Some(che)));
    assert_eq!((b, be), (Some(true), Some(ita)));
    assert!(
        !sim.world().events().is_empty(),
        "the end of the war is queued"
    );

    // Nobody can be declared on twice.
    let again = sim.can_submit(
        issuer_of(ita),
        &DeclareWar {
            aggressor: ita,
            target: che,
        },
    );
    assert_eq!(again.unwrap_err().key, "war.already_at_war");

    // A war is over within WAR_MIN_DAYS + WAR_SPREAD_DAYS.
    sim.run_until(700).expect("the war runs its course");
    let (a, ae, b, be, truce) = at_war(&sim);
    assert_eq!((a, ae), (Some(false), Some(CountryId::NONE)));
    assert_eq!((b, be), (Some(false), Some(CountryId::NONE)));
    assert!(
        truce.is_some_and(|until| until > sim.tick()),
        "a truce follows"
    );

    // During the truce the same countries cannot go to war again.
    let renewed = sim.can_submit(
        issuer_of(ita),
        &DeclareWar {
            aggressor: ita,
            target: che,
        },
    );
    assert_eq!(renewed.unwrap_err().key, "war.truce");
}

#[test]
fn commands_are_logged_and_replay_reproduces_them() {
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    let snapshot = sim.snapshot();
    let (ita, fra) = (country(&snapshot, "ita"), country(&snapshot, "fra"));
    drop(snapshot);
    let army = army_of(&sim, ita);
    sim.submit(
        issuer_of(ita),
        1,
        SetTaxRate {
            country: ita,
            rate: Fx::from_ratio(25, 100),
        },
    )
    .expect("accepted");
    sim.submit(
        issuer_of(ita),
        2,
        MoveArmy {
            army,
            destination: province("ita_napoli"),
        },
    )
    .expect("accepted");
    sim.submit(
        issuer_of(fra),
        1,
        DeclareWar {
            aggressor: fra,
            target: country(&sim.snapshot(), "esp"),
        },
    )
    .expect("accepted");
    sim.run_until(ticks_for_years(2)).expect("two years run");

    let identity = SaveIdentity {
        game_id: SandboxGame.id().to_owned(),
        game_version: SandboxGame.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: SandboxGame.map_fingerprint(),
    };
    let replay = Replay::record(
        &sim,
        identity,
        ReplayStart::Scenario {
            id: parva_cli::DEFAULT_SCENARIO.to_owned(),
        },
        0,
        1,
    );
    assert_eq!(replay.commands.len(), 3);

    let mut again = new_sim(&db, SEED);
    let report = verify_replay(&mut again, &replay).expect("the replay reproduces");
    assert_eq!(report.commands_replayed, 3);
    assert_eq!(again.world().hash(), sim.world().hash());
}

#[test]
fn the_tax_efficiency_is_itemised_with_the_reason_for_every_line() {
    let sim = fresh();
    let snapshot = sim.snapshot();
    let ita = country(&snapshot, "ita");
    let breakdown = tax_efficiency(&snapshot, ita).expect("an explanation");

    // The five tax modifiers of the content, whether they apply or not; those of
    // the construction speed are another key.
    assert_eq!(breakdown.items.len(), 5);
    assert!(breakdown.is_consistent());
    assert_eq!(breakdown.base, Fx::ZERO);
    assert_eq!(breakdown.total, breakdown.stages().capped);
    let active: Vec<bool> = breakdown.items.iter().map(|item| item.active).collect();
    // Stability starts at 60: neither orderly (70+) nor restless (below 30), at
    // peace; the trade of the capital always counts.
    assert_eq!(active.iter().filter(|active| **active).count(), 1);
    let trade = breakdown
        .items
        .iter()
        .find(|item| item.active)
        .expect("one active item");
    assert!(trade.amount > Fx::ZERO);
    assert!(
        trade.amount_explain.is_some(),
        "a computed amount explains itself"
    );
    // The inactive ones say that their condition was false.
    let inactive = breakdown
        .items
        .iter()
        .find(|item| !item.active)
        .expect("an inactive item");
    assert!(inactive.condition.is_some());
    assert!(
        breakdown.explain().children.len() > breakdown.items.len(),
        "the base and every item"
    );
}

fn owners(sim: &Sim) -> Vec<CountryId> {
    let snapshot = sim.snapshot();
    let provinces = snapshot
        .table::<ProvinceTable>()
        .expect("the province table");
    provinces
        .ids()
        .map(|id| provinces.get_owner(id).expect("an owner column"))
        .collect()
}

#[test]
fn the_ai_goes_to_war_and_takes_provinces_through_the_ordinary_commands() {
    let mut sim = fresh();
    let before = owners(&sim);
    let mut wars_seen = false;
    let mut marched = false;
    // Ten years, a day at a time: look for what the AI did on the way.
    for _ in 0..ticks_for_years(10) {
        sim.step().expect("a day runs");
        let snapshot = sim.snapshot();
        let countries = snapshot.table::<CountryTable>().expect("the country table");
        wars_seen |= countries
            .ids()
            .any(|id| countries.get_at_war(id) == Some(true));
        let armies = snapshot.table::<ArmyTable>().expect("the army table");
        marched |= armies
            .ids()
            .any(|id| armies.get_next_stop(id).is_some_and(|stop| !stop.is_none()));
    }
    assert!(wars_seen, "the AI declared a war");
    assert!(marched, "armies marched");
    let after = owners(&sim);
    assert!(
        before.iter().zip(&after).any(|(a, b)| a != b),
        "a province changed hands"
    );
    // The AI asks for its orders inside the tick; none came from outside, and
    // every one of them is in the log, with the AI as its source.
    assert!(
        sim.command_log()
            .sourced()
            .all(|(_, source)| matches!(source, CommandSource::Internal { .. }))
    );
    assert!(!sim.command_log().is_empty());
    assert!(!sim.is_halted());
}

#[test]
fn a_country_the_ai_does_not_play_stays_put() {
    let db = base_db();
    // A layer that takes every country out of the AI's hands.
    let tags: Vec<String> = db
        .kind("country")
        .expect("countries")
        .iter()
        .map(|definition| definition.id().to_owned())
        .collect();
    let patches: Vec<String> = tags
        .iter()
        .map(|tag| {
            format!(
                r#"{{ "op": "patch", "kind": "country", "id": "{tag}", "patch": {{ "ai": false }} }}"#
            )
        })
        .collect();
    let dir = scratch("no_ai");
    fs::write(
        dir.join("no_ai.jsonc"),
        format!("{{ \"definitions\": [ {} ] }}", patches.join(",")),
    )
    .expect("the layer is written");
    let quiet = build_db(&[base_layer(), dir]);

    let mut sim = new_sim(&quiet, SEED);
    let before = owners(&sim);
    sim.run_until(ticks_for_years(10)).expect("ten years run");
    assert_eq!(before, owners(&sim), "nobody went to war");
    let snapshot = sim.snapshot();
    let countries = snapshot.table::<CountryTable>().expect("the country table");
    assert!(
        countries
            .ids()
            .all(|id| countries.get_at_war(id) == Some(false))
    );
}

/// The AI's orders are commands: they are in the log with the AI's system as their
/// source, and a replay derives them again instead of being fed them.
#[test]
fn the_ai_orders_are_in_the_replay_command_log_and_derived_again() {
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    sim.run_until(ticks_for_years(3)).expect("three years run");

    let kinds: Vec<&str> = sim
        .command_log()
        .records()
        .iter()
        .map(|record| record.kind.as_str())
        .collect();
    for kind in [
        "sandbox.set_tax_rate",
        "sandbox.move_army",
        "sandbox.build",
        "engine.choose_option",
    ] {
        assert!(kinds.contains(&kind), "the AI sent no `{kind}`: {kinds:?}");
    }
    // The AI's choices of events come from the engine's system, its other orders
    // from the sandbox's.
    let system = |name: &str| {
        let key = sim
            .systems()
            .iter()
            .find(|system| system.name() == name)
            .unwrap_or_else(|| panic!("no system `{name}`"))
            .key();
        CommandSource::Internal { system: key }
    };
    let (ai, chooser) = (system("ai"), system("events.ai_choice"));
    assert!(sim.command_log().sourced().all(|(record, source)| {
        source
            == if record.kind == "engine.choose_option" {
                chooser
            } else {
                ai
            }
    }));
    // Every order ran one tick boundary after the decision, which is a boundary of
    // a day: nothing that the AI decided on the last tick is logged yet.
    assert!(
        sim.command_log()
            .records()
            .iter()
            .all(|record| record.tick > 0 && record.tick <= sim.tick())
    );

    let identity = SaveIdentity {
        game_id: SandboxGame.id().to_owned(),
        game_version: SandboxGame.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: SandboxGame.map_fingerprint(),
    };
    let replay = Replay::record(
        &sim,
        identity,
        ReplayStart::Scenario {
            id: parva_cli::DEFAULT_SCENARIO.to_owned(),
        },
        0,
        1,
    );
    assert!(replay.commands.is_empty(), "nobody played: nothing to feed");
    assert_eq!(replay.derived.len(), sim.command_log().len());
    assert!(replay.derived.iter().all(|derived| [ai, chooser].contains(
        &CommandSource::Internal {
            system: SystemKey(derived.system)
        }
    )));

    let mut again = new_sim(&db, SEED);
    let report = verify_replay(&mut again, &replay).expect("the replay reproduces");
    assert_eq!(report.commands_replayed, 0);
    assert_eq!(report.derived_commands, replay.derived.len() as u64);
    assert_eq!(again.world().hash(), sim.world().hash());
}

/// Orders the rules refuse: a rate out of range, and an army that is not the issuer's.
fn bad_orders(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() == 0 {
        let country = CountryId::new(0, 0);
        out.command(
            issuer_of(country),
            SetTaxRate {
                country,
                rate: Fx::from_int(9),
            },
        );
        out.command(
            issuer_of(country),
            SetTaxRate {
                country,
                rate: Fx::from_ratio(1, 10),
            },
        );
    }
    Ok(())
}

/// A system that declares no access to any table still sends commands: they run in
/// the engine's own lane, with the rules' tables, not the system's. A refusal is
/// an outcome in the log, not a failure of the tick.
#[test]
fn an_order_the_rules_refuse_is_logged_with_its_reason_and_the_sim_goes_on() {
    let (mut builder, world) = assemble(
        &base_db(),
        SEED,
        SimStart::New {
            scenario: parva_cli::DEFAULT_SCENARIO,
        },
    )
    .expect("the sandbox assembles");
    builder
        .add_system(SystemSpec::decide(
            "bad_orders",
            Schedule::daily(),
            Access::new(),
            bad_orders,
        ))
        .expect("the system is added");
    let mut sim = builder.build(world).expect("the simulation builds");
    let asker = sim
        .systems()
        .iter()
        .find(|system| system.name() == "bad_orders")
        .expect("the system is registered")
        .key();
    sim.step().expect("the asking tick runs");
    sim.step().expect("the boundary runs");
    assert!(!sim.is_halted());

    let ours: Vec<&CommandRecord> = sim
        .command_log()
        .sourced()
        .filter(|(_, source)| *source == CommandSource::Internal { system: asker })
        .map(|(record, _)| record)
        .collect();
    assert_eq!(ours.len(), 2);
    assert_eq!(
        ours[0].outcome,
        CommandOutcome::Rejected {
            key: "tax.out_of_range".to_owned()
        }
    );
    assert_eq!(ours[1].outcome, CommandOutcome::Applied);
    let countries = sim.snapshot();
    let countries = countries
        .table::<CountryTable>()
        .expect("the country table");
    assert_eq!(
        countries.get_tax_rate(CountryId::new(0, 0)),
        Some(Fx::from_ratio(1, 10))
    );
    sim.run(30).expect("the simulation goes on");
}

/// A world that lacks a table the command reads: the command is refused with a
/// reason, the tick does not fail.
#[test]
fn a_table_the_world_lacks_refuses_the_command_and_does_not_halt_the_sim() {
    let mut builder = SimBuilder::new(calendar());
    builder
        .register_command::<MoveArmy>()
        .expect("the command registers")
        .resource(std::sync::Arc::new(MapRoutes::new()))
        .expect("the resource registers");
    let mut sim = builder
        .build(World::new())
        .expect("a bare simulation builds");
    // Queued as the log would replay it: no pre-validation, the boundary decides.
    let record = CommandRecord {
        tick: 0,
        issuer: Issuer(1),
        seq: 1,
        kind: "sandbox.move_army".to_owned(),
        payload: encode(&MoveArmy {
            army: ArmyId::new(0, 0),
            destination: ProvinceId::new(1, 0),
        }),
        outcome: CommandOutcome::Applied,
    };
    sim.submit_record(&record).expect("the record is queued");
    let report = sim.step().expect("the tick does not fail");
    assert_eq!(report.commands_rejected, 1);
    assert!(!sim.is_halted());
    assert_eq!(
        sim.command_log().records()[0].outcome,
        CommandOutcome::Rejected {
            key: "sandbox.table_unavailable".to_owned()
        }
    );
    sim.step().expect("the next tick runs too");
}

fn encode(command: &MoveArmy) -> Vec<u8> {
    let mut out = CanonWriter::new_vec();
    command.encode(&mut out);
    out.into_inner()
}

fn treasury(sim: &Sim, id: CountryId) -> Fx {
    sim.snapshot()
        .table::<CountryTable>()
        .and_then(|countries| countries.get_treasury(id))
        .expect("a treasury")
}

fn development(sim: &Sim, id: ProvinceId) -> Fx {
    sim.snapshot()
        .table::<ProvinceTable>()
        .and_then(|provinces| provinces.get_development(id))
        .expect("a province")
}

/// The rate of the construction of `province`, if one is under way.
fn construction_rate(sim: &Sim, province: ProvinceId) -> Option<Fx> {
    let snapshot = sim.snapshot();
    let processes = snapshot.table::<ProcessTable>().expect("the processes");
    let id = under_way(processes, province)?;
    processes.get_rate(id)
}

/// Hands `id` to a player, so the AI gives it no orders.
fn take(sim: &mut Sim, id: CountryId) {
    sim.submit(
        issuer_of(id),
        1,
        SetController {
            country: id,
            ai: false,
        },
    )
    .expect("the country is taken");
}

#[test]
fn a_construction_takes_months_develops_the_province_and_leaves_it_resting() {
    let mut sim = fresh();
    let ita = country(&sim.snapshot(), "ita");
    let roma = province("ita_roma");
    take(&mut sim, ita);
    sim.step().expect("a day runs");
    let (gold, before) = (treasury(&sim, ita), development(&sim, roma));
    let build = Build { province: roma };

    sim.submit(issuer_of(ita), 2, build)
        .expect("the construction starts");
    sim.step().expect("a day runs");
    assert_eq!(treasury(&sim, ita), gold - BUILD_COST);
    let rate = construction_rate(&sim, roma).expect("a construction");
    assert!(rate > Fx::ZERO);
    assert_eq!(
        sim.can_submit(issuer_of(ita), &build).unwrap_err().key,
        "build.already_building"
    );

    // Two hundred days at the normal pace; the guild of the capital speeds Italy.
    sim.run_until(sim.tick() + 210).expect("seven months run");
    assert_eq!(construction_rate(&sim, roma), None, "finished");
    assert!(development(&sim, roma) >= before + Fx::ONE);
    assert_eq!(
        sim.can_submit(issuer_of(ita), &build).unwrap_err().key,
        "build.cooldown"
    );
}

#[test]
fn a_country_at_war_builds_more_slowly() {
    let mut sim = fresh();
    let snapshot = sim.snapshot();
    let (ita, fra) = (country(&snapshot, "ita"), country(&snapshot, "fra"));
    let roma = province("ita_roma");
    take(&mut sim, ita);
    take(&mut sim, fra);
    sim.step().expect("a day runs");
    sim.submit(issuer_of(ita), 2, Build { province: roma })
        .expect("the construction starts");
    sim.step().expect("a day runs");
    let at_peace = construction_rate(&sim, roma).expect("a construction");

    let war = DeclareWar {
        aggressor: ita,
        target: fra,
    };
    sim.submit(issuer_of(ita), 3, war).expect("war");
    // The construction system repaces every process once a month.
    sim.run_until(sim.tick() + 32).expect("a month runs");
    let at_war = construction_rate(&sim, roma).expect("still building");
    assert!(at_war < at_peace, "{at_war:?} {at_peace:?}");

    let snapshot = sim.snapshot();
    let opinions = snapshot.table::<OpinionTable>().expect("the opinions");
    assert!(opinion(opinions, fra, ita) <= Fx::from_int(-49));
    assert!(opinion(opinions, ita, fra) <= Fx::from_int(-24));
}

#[test]
fn only_the_owner_builds_and_only_on_its_land() {
    let sim = fresh();
    let ita = country(&sim.snapshot(), "ita");
    let ask = |key: &str| {
        sim.can_submit(
            issuer_of(ita),
            &Build {
                province: province(key),
            },
        )
        .map_err(|denial| denial.key)
    };
    assert_eq!(
        ask("fra_paris"),
        Err("command.not_your_province".to_owned())
    );
    assert_eq!(ask("ita_roma"), Ok(()));
    let water = graph()
        .expect("the map decodes")
        .provinces()
        .iter()
        .position(|info| info.kind != parva_map::ProvinceKind::Land)
        .and_then(|row| u32::try_from(row).ok())
        .expect("a province that is not land");
    assert_eq!(
        sim.can_submit(
            issuer_of(ita),
            &Build {
                province: ProvinceId::new(water, 0)
            }
        )
        .map_err(|denial| denial.key),
        Err("build.not_land".to_owned())
    );
}

#[test]
fn an_army_goes_around_a_ridge_it_cannot_cross() {
    let graph = graph().expect("the map decodes");
    let (from, to) = (province("che_bern"), province("che_valais"));
    let ids = |row: ProvinceId| graph.provinces()[row.index() as usize].id;
    assert!(
        graph.edge(ids(from), ids(to)).is_some(),
        "the two are neighbours"
    );
    let hop = MapRoutes::new()
        .next_hop(from.index(), to.index())
        .expect("there is a way round");
    assert_ne!(hop.next, to.index());
}

#[test]
fn a_march_over_hard_ground_takes_longer_than_the_distance_alone() {
    let graph = graph().expect("the map decodes");
    let routes = MapRoutes::new();
    let slower = graph.provinces().iter().enumerate().any(|(row, info)| {
        graph.edges_of(info.id).iter().any(|edge| {
            let row = u32::try_from(row).expect("a row fits");
            let Some(next) = graph
                .index_of(edge.to)
                .and_then(|next| u32::try_from(next).ok())
            else {
                return false;
            };
            routes
                .next_hop(row, next)
                .is_some_and(|hop| hop.next == next && hop.days > days_for(edge.distance))
        })
    });
    assert!(slower, "mountains, hills, passes or rivers cost days");
}

#[test]
fn orders_the_ai_gave_before_a_player_took_the_country_are_refused() {
    let db = base_db();
    let mut sim = new_sim(&db, SEED);
    sim.run_until(ticks_for_years(1)).expect("a year runs");
    let order = sim
        .command_log()
        .records()
        .iter()
        .find(|record| {
            record.kind != "engine.choose_option" && record.outcome == CommandOutcome::Applied
        })
        .expect("an order of the AI")
        .clone();

    // The same game up to the boundary the order applies at.
    let mut sim = new_sim(&db, SEED);
    sim.run_until(order.tick).expect("the game runs again");
    let taken = sim
        .snapshot()
        .table::<CountryTable>()
        .expect("the country table")
        .ids()
        .find(|id| controller_issuer(*id, true) == order.issuer)
        .expect("the country that was ordered");
    take(&mut sim, taken);
    sim.step().expect("a day runs");

    let outcomes: Vec<&CommandOutcome> = sim
        .command_log()
        .records()
        .iter()
        .filter(|record| record.tick == order.tick && record.issuer == order.issuer)
        .map(|record| &record.outcome)
        .collect();
    assert!(!outcomes.is_empty(), "the AI's orders are in the log");
    for outcome in outcomes {
        assert!(
            matches!(
                outcome,
                CommandOutcome::Rejected { key, .. } if key.starts_with("command.not_your_")
            ),
            "{outcome:?}"
        );
    }
    // The player orders it; the AI cannot any more.
    let tax = SetTaxRate {
        country: taken,
        rate: Fx::from_ratio(1, 10),
    };
    assert!(sim.can_submit(issuer_of(taken), &tax).is_ok());
    assert_eq!(
        sim.can_submit(controller_issuer(taken, true), &tax)
            .unwrap_err()
            .key,
        "command.not_your_country"
    );
}

// --- never refused in `apply`, and followed by saves ----------------------------

/// A number below `bound` from `stream`.
fn below(stream: &mut RngStream, bound: usize) -> usize {
    let bound = u64::try_from(bound).expect("a small bound");
    usize::try_from(stream.next_below(bound)).expect("below a small bound")
}

fn pick<T: Copy>(stream: &mut RngStream, list: &[T]) -> T {
    list[below(stream, list.len())]
}

/// The record of `command`, as a replay would queue it: nothing has checked it.
fn record<C: Command>(issuer: Issuer, seq: u64, tick: u64, command: &C) -> CommandRecord {
    let mut payload = CanonWriter::new_vec();
    command.encode(&mut payload);
    CommandRecord {
        tick,
        issuer,
        seq,
        kind: C::KIND.to_owned(),
        payload: payload.into_inner(),
        outcome: CommandOutcome::Applied,
    }
}

/// A random order of one of the five kinds, legal or not, from someone who may
/// or may not give it.
fn random_order(sim: &Sim, stream: &mut RngStream, seq: u64) -> CommandRecord {
    let snapshot = sim.snapshot();
    let countries = snapshot.table::<CountryTable>().expect("the countries");
    let armies = snapshot.table::<ArmyTable>().expect("the armies");
    let provinces = snapshot.table::<ProvinceTable>().expect("the provinces");
    let all: Vec<CountryId> = countries.ids().collect();
    let tick = sim.tick();
    let speaker = |stream: &mut RngStream, country: CountryId| {
        // Mostly the country itself, now and then its AI or somebody else.
        match below(stream, 10) {
            0 => controller_issuer(country, true),
            1 => issuer_of(all[below(stream, all.len())]),
            _ => controller_issuer(country, countries.get_ai(country) == Some(true)),
        }
    };
    let someone = pick(stream, &all);
    match below(stream, 5) {
        0 => {
            let rate = Fx::from_ratio(i64::try_from(below(stream, 140)).unwrap() - 20, 100);
            let command = SetTaxRate {
                country: someone,
                rate,
            };
            record(speaker(stream, someone), seq, tick, &command)
        }
        1 => {
            let army = pick(stream, &armies.ids().collect::<Vec<_>>());
            let owner = armies.get(army).map_or(someone, |army| army.owner);
            // Near the army half of the time, so that routes exist.
            let land: Vec<ProvinceId> = provinces.ids().collect();
            let own = provinces.by_owner(owner);
            let destination = if below(stream, 2) == 0 && !own.is_empty() {
                pick(stream, own)
            } else {
                pick(stream, &land)
            };
            record(
                speaker(stream, owner),
                seq,
                tick,
                &MoveArmy { army, destination },
            )
        }
        2 => {
            let command = DeclareWar {
                aggressor: someone,
                target: pick(stream, &all),
            };
            record(speaker(stream, someone), seq, tick, &command)
        }
        3 => {
            let own = provinces.by_owner(someone);
            let province = if below(stream, 8) == 0 || own.is_empty() {
                pick(stream, &provinces.ids().collect::<Vec<_>>())
            } else {
                pick(stream, own)
            };
            record(speaker(stream, someone), seq, tick, &Build { province })
        }
        _ => {
            let command = SetController {
                country: someone,
                ai: below(stream, 2) == 0,
            };
            record(speaker(stream, someone), seq, tick, &command)
        }
    }
}

const _: () = {
    assert!(SetTaxRate::APPLY_NEVER_REFUSES);
    assert!(MoveArmy::APPLY_NEVER_REFUSES);
    assert!(DeclareWar::APPLY_NEVER_REFUSES);
    assert!(Build::APPLY_NEVER_REFUSES);
    assert!(SetController::APPLY_NEVER_REFUSES);
};

/// The property the sandbox's commands declare: what `validate` accepts at the
/// boundary, `apply` does not refuse. A refusal there would halt the simulation,
/// so every tick succeeding is the property; thousands of random orders, legal
/// and not, several of them competing within one tick, over two years of a world
/// that the AI keeps changing.
#[test]
fn a_command_that_validate_accepted_is_never_refused_by_apply() {
    let db = base_db();
    let mut applied = std::collections::BTreeMap::<String, u32>::new();
    let mut rejected = std::collections::BTreeMap::<String, u32>::new();
    for seed in [SEED, 7, 11] {
        let mut sim = new_sim(&db, seed);
        let mut stream = RngStream::new(seed, 0, 0, 0, 0);
        let mut seq = 0;
        for _ in 0..730 {
            for _ in 0..6 {
                seq += 1;
                let order = random_order(&sim, &mut stream, seq);
                sim.submit_record(&order).expect("the order is queued");
            }
            let logged = sim.command_log().len();
            sim.step()
                .unwrap_or_else(|error| panic!("seed {seed}: {error}"));
            for (order, source) in sim.command_log().sourced().skip(logged) {
                if source != CommandSource::External {
                    continue;
                }
                let tally = match order.outcome {
                    CommandOutcome::Applied => &mut applied,
                    CommandOutcome::Rejected { .. } => &mut rejected,
                };
                *tally.entry(order.kind.clone()).or_default() += 1;
            }
        }
    }
    // Every kind was both applied and refused often enough to mean something.
    for kind in [
        SetTaxRate::KIND,
        MoveArmy::KIND,
        DeclareWar::KIND,
        Build::KIND,
        SetController::KIND,
    ] {
        assert!(
            applied.get(kind).copied() >= Some(20),
            "{kind}: {applied:?}"
        );
        assert!(
            rejected.get(kind).copied() >= Some(20),
            "{kind}: {rejected:?}"
        );
    }
}

/// Moves every row of a table by a number of its own.
struct ShiftRows;

impl ShiftRows {
    fn by(table: &str) -> u32 {
        match table {
            "country" => 100,
            "province" => 200,
            "army" => 300,
            other => panic!("no command names a row of `{other}`"),
        }
    }
}

impl RefMapper for ShiftRows {
    fn content(&mut self, kind: &str, _: u32) -> Result<u32, String> {
        Err(format!("no command holds content of kind `{kind}`"))
    }

    fn row(&mut self, table: &str, index: u32) -> Result<u32, String> {
        Ok(index + ShiftRows::by(table))
    }
}

/// The payload of `command` after [`ShiftRows`] moved its rows, through the
/// layout the command declares.
fn shifted<C: Command>(command: &C) -> C {
    let PayloadSchema::Declared(layout) = C::PAYLOAD else {
        panic!("`{}` declares its payload", C::KIND);
    };
    let mut payload = CanonWriter::new_vec();
    command.encode(&mut payload);
    let (_, moved) = layout
        .remap(0, &payload.into_inner(), &mut ShiftRows)
        .expect("the layout reads what the command writes");
    C::decode(&mut ByteReader::new(&moved)).expect("and writes what it reads")
}

#[test]
fn every_payload_layout_names_the_rows_its_command_holds() {
    let country = |row| CountryId::new(row, 0);
    let province = |row| ProvinceId::new(row, 0);
    assert_eq!(
        shifted(&SetTaxRate {
            country: country(1),
            rate: Fx::from_ratio(3, 10)
        }),
        SetTaxRate {
            country: country(101),
            rate: Fx::from_ratio(3, 10)
        }
    );
    assert_eq!(
        shifted(&MoveArmy {
            army: ArmyId::new(2, 5),
            destination: province(4)
        }),
        MoveArmy {
            army: ArmyId::new(302, 5),
            destination: province(204)
        }
    );
    assert_eq!(
        shifted(&DeclareWar {
            aggressor: country(1),
            target: country(2)
        }),
        DeclareWar {
            aggressor: country(101),
            target: country(102)
        }
    );
    assert_eq!(
        shifted(&Build {
            province: province(9)
        }),
        Build {
            province: province(209)
        }
    );
    assert_eq!(
        shifted(&SetController {
            country: country(3),
            ai: true
        }),
        SetController {
            country: country(103),
            ai: true
        }
    );

    // The issuer follows the country it speaks for, whoever controls it.
    for ai in [false, true] {
        assert_eq!(
            remap_issuer(controller_issuer(country(4), ai), &mut ShiftRows),
            Ok(controller_issuer(country(104), ai))
        );
    }
    assert_eq!(remap_issuer(Issuer(0), &mut ShiftRows), Ok(Issuer(0)));
}
