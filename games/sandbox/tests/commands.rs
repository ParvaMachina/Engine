//! The commands, the AI that sends them, and the explanation of a modifier
//! (ADR-011, ADR-021): what a player may do, what is refused and why, and that the
//! AI is held to the same rules.

mod common;

use std::fs;

use common::*;
use parva_cli::{Game, SimStart};
use parva_save::{Replay, ReplayStart, SaveIdentity, verify_replay};
use parva_sim::{
    Access, DecideCtx, EffectSink, Fx, Issuer, RowId, Schedule, Sim, SubmitError, SystemError,
    SystemSpec,
};
use sandbox::SandboxGame;
use sandbox::sim::assemble;
use sandbox::sim::commands::{DeclareWar, Dispatch, MoveArmy, SetTaxRate, issuer_of};
use sandbox::sim::map::graph;
use sandbox::sim::systems::tax_efficiency;
use sandbox::sim::tables::{ArmyId, ArmyTable, CountryId, CountryTable, ProvinceId, ProvinceTable};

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
        .map(|pair| {
            sandbox::sim::map::days_for(graph.edge(pair[0], pair[1]).expect("an edge").distance)
        })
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

    // The four modifiers of the content, whether they apply or not.
    assert_eq!(breakdown.items.len(), 4);
    assert!(breakdown.is_consistent());
    assert_eq!(breakdown.base, Fx::ZERO);
    assert_eq!(breakdown.total, breakdown.items_sum());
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
    assert_eq!(breakdown.explain().children.len(), 5, "base and four items");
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
    // The AI sends commands inside the tick; none came from outside.
    assert!(sim.command_log().records().is_empty());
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

/// A decide system that dispatches a command but declares no access to the
/// country table the command's check reads: a wiring bug.
fn misdeclared(_: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let country = CountryId::new(0, 0);
    out.emit(
        country.to_raw(),
        Dispatch::new(
            issuer_of(country),
            SetTaxRate {
                country,
                rate: Fx::ZERO,
            },
        ),
    );
    Ok(())
}

#[test]
fn a_dispatched_command_that_lost_its_tables_fails_the_tick_instead_of_vanishing() {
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
            "misdeclared",
            Schedule::daily(),
            Access::new().read::<ProvinceTable>(),
            misdeclared,
        ))
        .expect("the system is added");
    let mut sim = builder.build(world).expect("the simulation builds");
    let error = sim.step().expect_err("the tick fails");
    assert!(
        error.to_string().contains("lost its tables"),
        "unexpected error: {error}"
    );
}
