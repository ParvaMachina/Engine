# Sandbox Realm

The minimal reference game of the ParvaMachina Engine. It is small on purpose: just enough game to drive every part of the engine from end to end, and the best worked example of how a game uses it. It is not a product and its balance is not a design.

The world is a Natural Earth based map of 710 provinces (566 land, 143 water, 1 impassable) with 19 countries on it. Each country has a treasury, a tax rate, stability and armies. Taxes, upkeep, stability and growth run monthly; armies march along the map's shortest paths, fight, besiege provinces and take them; countries declare wars that end by a scheduled peace; content events (a harvest failure, a trade boom, ...) happen by chance when their trigger holds; an AI plays every country the player does not.

## Run it

All commands are run from the repository root.

### Without a window

The command line is the interface for scripts and agents. Build it without any presentation crate with `--no-default-features`:

```bash
# Run one simulated year and print the final world hash.
cargo run -q -p sandbox --no-default-features -- run --headless --years 1

# Check the content and print its fingerprint.
cargo run -q -p sandbox --no-default-features -- validate

# Print the schema of the content files, and the error code catalogue.
cargo run -q -p sandbox --no-default-features -- schema content
cargo run -q -p sandbox --no-default-features -- schema errors
```

Record a run, replay it and bisect it against a trace:

```bash
cargo run -q -p sandbox --no-default-features -- run --headless --years 2 \
  --replay-out run.replay --trace-out run.trace
cargo run -q -p sandbox --no-default-features -- replay run.replay
cargo run -q -p sandbox --no-default-features -- bisect run.replay --trace run.trace
```

Every command takes `--format json`. See [docs/cli.md](../../docs/cli.md) for all commands and [docs/error-codes.md](../../docs/error-codes.md) for what can go wrong.

### With a window

```bash
cargo run --release -p sandbox -- --play
```

(with no arguments, the client starts too). You play Italy by default. Click a province to see its panel and the tax commands of its owner; the country table lists every country; hover the tax efficiency to open nested tooltips that explain it down to its sources. Keys: `Space` pauses, `1` to `5` set the speed, `M` switches between the political and the development map mode. The HUD has Save and Load buttons; the file is `sandbox.prvs` unless you pass `--save <FILE>`.

Client flags such as `--save`, `--seed`, `--content`, `--screenshot` and `--no-devtools` do not start the client by themselves; give them together with a mode flag: `sandbox --play --save my.prvs`.

### Without a display

```bash
cargo run --release -p sandbox -- --smoke-offscreen --frames 120
```

draws the whole frame loop offscreen on a software rasteriser and drives it with a script: select a province, send a tax command, read the explanation tooltip, save and load. It needs a Vulkan adapter (on Linux, `mesa-vulkan-drivers` and `fonts-dejavu-core`). It exits `3` and prints `SKIPPED` when there is none, unless `PARVA_REQUIRE_GPU=1` is set, which makes a missing adapter an error. The development container in `tools/dev/` has one:

```bash
tools/dev/run.sh sh -c 'PARVA_REQUIRE_GPU=1 cargo run --release -p sandbox -- --smoke-offscreen --frames 120'
```

`sandbox --bench` measures frame times in a real window; it is meant for a developer's own machine.

## What is where

| Path | Contents |
|---|---|
| `src/sim/` | The simulation: `tables.rs` (setup, province, country, army), `systems.rs` (march, combat, siege, economy), `commands.rs` (set tax rate, move army, declare war), `events.rs`, `ai.rs`, `content.rs` (the content kinds and their compiled runtime), `calendar.rs`, `map.rs`, `setup.rs`, `view.rs`. `SandboxGame` in `mod.rs` implements the engine's `Game` trait. |
| `src/client/` | The windowed client, a `GameModule` of `parva_app`: HUD, province panel, country table, map modes, explanations, save and load, the offscreen smoke script and the frame-time benchmark. Behind the `client` feature. |
| `content/base/` | The base content layer: `countries.jsonc`, `modifiers.jsonc`, `events.jsonc`. |
| `content/mods/test_mod/` | A test mod: a richer Italy and a harsher harvest failure, as two `patch` operations. |
| `map/` | The map: `source/` (province raster and definitions), `baked/sandbox.pmap` (the artifact), `ATTRIBUTION.md`. |
| `tools/mapsrc/` | The map curation tool, a standalone package outside the workspace. See its README. |
| `tests/` | Golden hashes, headless runs, save and load, bisect, commands, the mod layer, border level of detail, the offscreen client. |

The `sim` module is built always; the `client` feature adds the presentation crates. `cargo xtask check-headless -p sandbox` proves that the headless build reaches none of them.

## Content

Three kinds of definitions, each a Rust type whose JSON Schema is generated (`sandbox schema content`):

- `country`: a country and where it starts (name key, capital, treasury, tax rate in thousandths, armies, whether the AI plays it);
- `modifier`: a contribution to every country's tax efficiency, with an optional condition;
- `event`: a monthly chance of something happening to a country, with a trigger and effects written in the rule language (`"actor.capital.development > 4 and not actor.at_war"`).

Add layers on top of the base with `--content`, base first:

```bash
cargo run -q -p sandbox --no-default-features -- validate \
  --content games/sandbox/content/base --content games/sandbox/content/mods/test_mod
```

## Determinism checks

The tests in `tests/golden.rs` pin the world hash of a simulated century from two seeds, with checkpoints at 1, 10, 50 and 100 years. CI runs them on Linux, macOS and Windows and the three must agree:

```bash
cargo test --release -p sandbox --no-default-features --test golden
```

The constants are source. A change to the simulation, the content, the map or the engine that moves one of them changes every save and replay made before it; update them only together with the change that explains them, and say so in the commit.

## Map data

The map is derived from Natural Earth (public domain). It is a simplified, generalised game map; its borders carry no political meaning. See [map/ATTRIBUTION.md](map/ATTRIBUTION.md).
