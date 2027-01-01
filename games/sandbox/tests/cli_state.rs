//! The commands that look into a world (`inspect`, `query`, `diff`, `explain`),
//! and a replay of a run that swapped content, on the sandbox.
//!
//! The run swaps from the base content to the test mod's at one tick, the way a
//! development run that picked up an edited file does; the replay embeds the
//! content it switched to, and every command that plays it redoes the swap
//! through the sandbox's `bind_content`.

mod common;

use std::path::{Path, PathBuf};

use common::*;
use parva_cli::Game;
use parva_content::{ContentBundle, DiskSource, Vfs};
use parva_save::{Replay, ReplayStart, SaveIdentity, SaveOptions, write_replay_file};
use sandbox::SandboxGame;
use serde_json::Value;

/// The tick the run swaps content at, and the tick it ends at.
const SWAP_TICK: u64 = 60;
const END_TICK: u64 = 120;

fn layers_vfs(layers: &[PathBuf]) -> Vfs {
    let mut vfs = Vfs::new();
    for layer in layers {
        let name = layer.file_name().and_then(|name| name.to_str()).unwrap();
        vfs.add_layer(name, DiskSource::new(layer).unwrap())
            .unwrap();
    }
    vfs
}

/// A replay of the base content that swaps to the mod's at [`SWAP_TICK`], with the
/// mod's content embedded, and the hash a run that never swapped reaches.
fn swapped_replay(dir: &Path) -> (PathBuf, u64, u64) {
    let (base, modded) = (base_db(), mod_db());
    let mut sim = new_sim(&base, SEED);
    let mut without = new_sim(&base, SEED);
    for tick in 0..END_TICK {
        if tick == SWAP_TICK {
            let swap = SandboxGame
                .bind_content(&modded)
                .expect("the content binds");
            sim.apply_content_swap(swap).expect("the swap applies");
        }
        sim.step().expect("a tick runs");
        without.step().expect("a tick runs");
    }
    let identity = SaveIdentity {
        game_id: SandboxGame.id().to_owned(),
        game_version: SandboxGame.version().to_owned(),
        content_fingerprint: *base.fingerprint().as_bytes(),
        map_fingerprint: SandboxGame.map_fingerprint(),
    };
    let mut replay = Replay::record(
        &sim,
        identity,
        ReplayStart::Scenario {
            id: parva_cli::DEFAULT_SCENARIO.to_owned(),
        },
        0,
        1,
    );
    let bundle = ContentBundle::from_vfs(&layers_vfs(&[base_layer(), test_mod_layer()]))
        .expect("the layers bundle")
        .encode();
    assert!(replay.embed_content(*modded.fingerprint().as_bytes(), bundle));
    let path = dir.join("swapped.prvr");
    write_replay_file(&path, &replay, &SaveOptions::default()).expect("the replay is written");
    (path, sim.world().hash(), without.world().hash())
}

fn ok(args: &[&str]) -> Value {
    let out = sandbox(args);
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    let value = document(&out);
    assert_eq!(value["ok"], true);
    value["result"].clone()
}

#[test]
fn a_replay_of_a_run_that_swapped_content_is_played_with_its_swap() {
    let dir = scratch("cli_swapped");
    let (replay, swapped, unswapped) = swapped_replay(&dir);
    assert_ne!(
        swapped, unswapped,
        "the swap has to matter, or this test shows nothing"
    );

    let result = ok(&["replay", text(&replay), "--format", "json"]);
    assert_eq!(result["verified"], true);
    assert_eq!(result["content_swaps"], 1);
    assert_eq!(result["hashes_checked"], END_TICK);
    assert_eq!(
        result["final_hash"],
        format!("{swapped:#018x}"),
        "the replay ends where the swapping run ended"
    );

    let result = ok(&["bisect", text(&replay), "--format", "json"]);
    assert_eq!(result["diverged"], false);
}

#[test]
fn the_state_commands_read_a_sandbox_world() {
    let dir = scratch("cli_state");
    let (replay, _, _) = swapped_replay(&dir);

    let result = ok(&[
        "inspect",
        text(&replay),
        "--tick",
        "100",
        "--format",
        "json",
    ]);
    assert_eq!(result["state"]["tick"], 100);
    let tables: Vec<&str> = result["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|table| table["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tables,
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
    let systems: Vec<&str> = result["systems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|system| system["name"].as_str().unwrap())
        .collect();
    assert!(
        systems.contains(&"economy") && systems.contains(&"ai"),
        "{systems:?}"
    );

    // A relation is followed: the countries whose capital has developed.
    let result = ok(&[
        "query",
        text(&replay),
        "--table",
        "country",
        "--where",
        "country.capital.development > 1 and country.ai",
        "--select",
        "tag,treasury",
        "--order-by",
        "treasury:desc",
        "--limit",
        "5",
        "--format",
        "json",
    ]);
    assert!(result["matched"].as_u64().unwrap() > 0, "{result}");
    assert!(result["returned"].as_u64().unwrap() <= 5);
    assert_eq!(result["columns"], serde_json::json!(["tag", "treasury"]));

    // The treasury of a country is written by the economy system.
    let result = ok(&[
        "explain",
        text(&replay),
        "--cell",
        "country:0:treasury",
        "--tick",
        "100",
        "--format",
        "json",
    ]);
    assert_eq!(result["explanation"]["writer"]["kind"], "effects");
    assert_eq!(result["explanation"]["writer"]["system"], "economy");

    // A cell an order of the AI wrote: the system that asked is found by the key
    // the command log names it with.
    let result = ok(&[
        "explain",
        text(&replay),
        "--cell",
        "process:0:owner",
        "--tick",
        "100",
        "--format",
        "json",
    ]);
    assert_eq!(result["explanation"]["writer"]["command"], "sandbox.build");
    assert_eq!(result["explanation"]["writer"]["system"], "ai");

    let result = ok(&[
        "explain",
        text(&replay),
        "--expr",
        "country.treasury + country.capital.development",
        "--scope",
        "country=0",
        "--format",
        "json",
    ]);
    assert_eq!(result["explanation"]["value_type"], "number");
    assert!(
        !result["explanation"]["tree"]["children"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // The same run at two ticks differs in what the days changed.
    let early = dir.join("early.prva");
    let late = dir.join("late.prva");
    for (path, ticks) in [(&early, "30"), (&late, "60")] {
        ok(&[
            "run",
            "--ticks",
            ticks,
            "--save-out",
            text(path),
            "--format",
            "json",
        ]);
    }
    let result = ok(&["diff", text(&early), text(&early), "--format", "json"]);
    assert_eq!(result["identical"], true);
    let result = ok(&[
        "diff",
        text(&early),
        text(&late),
        "--limit",
        "50",
        "--format",
        "json",
    ]);
    assert_eq!(result["identical"], false);
    assert_eq!(result["changes"][0]["kind"], "tick");
}
