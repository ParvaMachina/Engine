# Guide for coding agents

This file is for AI coding agents (and people who like terse instructions) working in this repository. It tells you how the code base is laid out, which rules are enforced by tooling, how to run things, and where the longer explanations live. Everything you need is in the repository; nothing here depends on a private document.

## What this repository is

ParvaMachina Engine is a Rust game engine for grand strategy games and large-scale world simulation. The simulation is **deterministic**: the same seed, content and commands produce the same world hash on Windows, macOS and Linux. Almost every rule below exists to protect that property.

`games/sandbox` ("Sandbox Realm") is the reference game. It is small on purpose and is the best worked example of every extension point.

## Map of the repository

| Path | What is in it |
|---|---|
| `crates/` | The engine, one crate per responsibility (among them `parva_mcp`, the Model Context Protocol server). Each has a `README.md`. |
| `games/stress/` | A synthetic, headless stress world (1000 to 30000 provinces) used to measure the engine at scale; not a game to play. `scripts/measure.sh` takes the measurement. |
| `games/sandbox/` | The reference game: simulation (`src/sim`), windowed client (`src/client`), content (`content/`), map (`map/`), tests (`tests/`, with scenario files and reference pictures). |
| `fuzz/` | `cargo-fuzz` targets for the readers of untrusted bytes, a workspace of its own. |
| `xtask/` | Workspace automation: `cargo xtask check-layers`, `check-headless`, `package`, `package-smoke`, `perf-gate` (instruction count of the headless sandbox under Cachegrind), `api-json` (rustdoc JSON of layers 0 to 4; needs a nightly toolchain). |
| `tools/dev/` | The network-isolated development container (`run.sh`). |
| `prototypes/` | Disposable experiments with their own workspaces. Not part of the build; do not change them. |
| `docs/` | [architecture](docs/architecture.md), [command line](docs/cli.md), [error codes](docs/error-codes.md), [extending the engine](docs/extending.md). |

## Layers and the rules you must not break

Crates sit in layers. A crate may depend only on crates of its own or a lower layer, and the simulation layers (0 to 3) must never reach a presentation or GPU crate.

| Layer | Crates | May depend on |
|---|---|---|
| 0, foundation | `parva_det`, `parva_table_derive` | nothing in the workspace |
| 1, core | `parva_sim`, `parva_rules`, `parva_map` | layer 0 and 1 |
| 2, data | `parva_content`, `parva_save`, `parva_ai`, `parva_econ` | layer 0 to 2 (`parva_ai`: only `parva_det`, `parva_sim`, `parva_rules` and `parva_content`; `parva_econ`: only `parva_det`, `parva_sim` and `parva_rules`) |
| 3, host | `parva_host` | layer 0 to 2 |
| presentation | `parva_platform`, `parva_gfx`, `parva_text`, `parva_map_render`, `parva_ui` | each other, `parva_map`, `parva_det` and `parva_l10n`; none of them depends on `parva_sim` or above |
| 4, assembly and tools | `parva_app`, `parva_devtools`, `parva_cli`, `parva_mcp` | everything below (`parva_mcp`: nothing in the workspace) |
| tool | `parva_mapbake` | `parva_map`, `parva_det` |
| shared, outside the layers | `parva_l10n` (localisation), `parva_watch` (file watcher) | `parva_l10n`: `parva_det`; `parva_watch`: nothing. Layers 0 to 3 must not depend on either |

`cargo xtask check-layers` enforces the rows for layers 0 to 3 (crates listed in the `LAYERS` table of `xtask/src/main.rs`): they may depend only on the same or a lower layer, and the forbidden list below. The presentation, layer 4 and tool rows are a convention that code review enforces, not the tool; do not read a green `check-layers` as proof that they hold. Layers 0 to 3 may not reach `wgpu`, `winit`, `egui`, `eframe`, `parley`, `naga`, `fontique` or `swash`, directly or through a chain of dependencies.

Determinism rules for layers 0 to 3 and for `games/sandbox/src/sim`:

- No floating point. Fractions are `Fx` (decimal fixed point, `i64`, scale 10^4). `#![deny(clippy::float_arithmetic)]` sits at the crate root.
- `f32`, `f64`, `HashMap`, `HashSet`, `Instant` and `SystemTime` are banned by `clippy.toml`. Use the sorted collections of `parva_det`, and take time from the simulation clock.
- Random numbers come from `parva_det::rng` (stateless: `(seed, stream, counter)`). Never use an ambient generator. Streams are keyed by the name of a system or event subscriber: renaming one changes the world hash.
- Whatever acts for an actor (the AI, player panels) reads what that actor knows, through `ActorView` or `PlayerView`, not the tables. See [docs/extending.md](docs/extending.md#add-an-observed-column).
- Bytes for hashing or saving are written only with `CanonWriter`; hashes are computed only with `StableHasher`. Do not use `usize` in state: tables reject `usize`, `isize`, `f32` and `f64` fields at compile time.
- A `#[balance]` column (money, stocks, head counts) changes only by a ledger posting; it has no setter. See [docs/extending.md](docs/extending.md#add-a-balance-column).
- `unsafe` is forbidden in the whole workspace.
- Simulation state changes only through systems (declared reads and writes) and commands. The presentation layer never receives `&mut World`.
- A save format change (a table, a column, a content reference) needs a migration step or declaration; see [docs/extending.md](docs/extending.md#change-the-saved-format).
- The golden hashes in `games/sandbox/tests/golden.rs` are part of the source. Never edit an existing value to make a test pass. A change that moves a golden hash changes every earlier save and replay; add a new vector or change it knowingly, and say so in the commit.

Other repository rules:

- Code, identifiers, comments and commit messages are in English. Commits follow [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/) with no trailers (see [CONTRIBUTING.md](CONTRIBUTING.md)).
- Only permissive licences are allowed in dependencies (`deny.toml`).
- Every crate has `[lints] workspace = true`; `missing_docs` is a warning and CI treats warnings as errors.

## Running things

The repository is built and tested on the host with a normal Rust toolchain (the version is pinned in `rust-toolchain.toml`). The commands CI runs are listed in [CONTRIBUTING.md](CONTRIBUTING.md) and are the definition of "green".

If you cannot or should not run `cargo` on the machine you are on, use the network-isolated container in `tools/dev/`:

```bash
tools/dev/run.sh fetch                      # once, and after any Cargo.toml change (network on)
tools/dev/run.sh cargo test -p parva_det    # then any command, network off
```

The container mounts the repository read-only, except `crates/`, `xtask/`, `games/`, `prototypes/`, `fuzz/` and the root `Cargo.lock`. Write scratch files to `/tmp` inside one `sh -c` invocation; each `run.sh` call starts a fresh container.

The full gate, as one command:

```bash
tools/dev/run.sh sh -c 'cargo fmt --all --check && cargo clippy --all-targets -- -D warnings && cargo deny check licenses bans sources && cargo xtask check-layers && cargo test --all-targets'
```

(`cargo deny check` also queries the advisory database, which needs the network; CI runs it in full.)

### Fuzz targets, visual tests and packages

- **Fuzzing** (`fuzz/`): five targets (save container, replay, baked map, content, rule expression). Each crate replays the committed corpus in `fuzz/corpus` as a normal test (`fuzz_corpus`), so `cargo test` covers it on stable; a crashing input goes into `fuzz/corpus/<target>/`. After a change of a file format or of load rules, rewrite the seeds with `cargo test -p <crate> --test fuzz_corpus -- --ignored write_seeds`. Fuzzing itself needs the pinned nightly and `cargo-fuzz` of `.github/workflows/fuzz.yml`. If you add a dependency the fuzzed crates use, run `tools/dev/run.sh fetch --manifest-path fuzz/Cargo.toml`.
- **Scenarios** (`games/sandbox/tests/scenarios/*.json`) play orders and check results; the format is in [docs/extending.md](docs/extending.md#add-a-scenario-test).
- **Visual references** (`games/sandbox/tests/visual/`): a change of the HUD, texts, map colours or anything they show (the world hash too) changes them. Render them again with `tools/dev/run.sh sh -c 'PARVA_UPDATE_VISUAL=1 cargo test -p sandbox --test visual'` and look at every picture.
- **Instruction count**: `cargo xtask perf-gate` (Linux, needs `valgrind`; the development container has it) reports; `--gate` fails above the baseline in `xtask/perf-baseline.json`, which is of `x86_64-linux` (elsewhere it exits `2`).
- **Laboratory**: `sandbox lab run games/sandbox/lab/default-balance.jsonc --out <DIR>` and then `sandbox lab report <DIR>`; see [docs/cli.md](docs/cli.md#sandbox-lab-run-experiment).
- **Package**: `cargo xtask package -p sandbox --out <new or empty dir>` then `cargo xtask package-smoke <dir>`. It builds with the `packaged` feature, which reads the content beside the executable; do not turn it on for tests (no `--all-features`).

### The game binary

`sandbox` has two faces. Know which one a flag belongs to:

- **Command line** (no window, safe anywhere): `run`, `validate`, `replay`, `bisect`, `inspect`, `query`, `diff`, `explain`, `test-rules`, `capabilities`, `schema`, `bench`, `lab run`, `lab report`, `lab compare`, `mcp`. This is the interface for agents; see [docs/cli.md](docs/cli.md). `explain <replay> --actor country=<SLOT>` says why the AI did what it did. `lab` plays many seeds and reports their distribution; `mcp` serves these commands to an agent as a Model Context Protocol server. The `parva` binary (`cargo run -p parva_cli --`) has the commands that need no game: `bake-map`, `gen-map`, `save-dump`, `schema`.
- **Windowed client**: opens only when started with no arguments or with a mode flag (`--play`, `--bench`, `--smoke-offscreen`). Flags such as `--save`, `--seed`, `--content` and `--screenshot` do not start the client on their own; use them together with a mode flag, for example `sandbox --play --save my.prvs`. Do not start a windowed mode on a machine without a display. `--smoke-offscreen` runs the whole frame loop without a window on a software Vulkan driver and is safe to run.

Build the headless binary without any presentation crate with `--no-default-features --features economy`. The economy of the sandbox is a set of cargo features, so `--no-default-features` alone builds a game without it, with other hashes (see [docs/extending.md](docs/extending.md#turn-an-economy-module-off)):

```bash
cargo run -p sandbox --no-default-features --features economy -- run --headless --years 1
```

### Agent-friendly output

Every command line command takes `--format json` and then prints exactly one JSON document to stdout and nothing to stderr, on success and on failure. The document has a stable envelope and the process exit code is documented, so you never have to scrape text:

```bash
cargo run -q -p sandbox --no-default-features --features economy -- validate --format json
cargo run -q -p sandbox --no-default-features --features economy -- schema errors --format json
```

- Exit code `0` always and only means success. [docs/error-codes.md](docs/error-codes.md) lists every error code and exit code.
- `schema output <command>` prints the JSON Schema of a command's output; `schema content` prints the schema of the content files.

## Where to change what

| You want to | Read |
|---|---|
| Understand the design | [docs/architecture.md](docs/architecture.md) |
| Add a table, a balance column, a system, a command, an observed column, an AI goal or profile, an event, content, a good or a recipe, a migration, UI, texts or map data; turn an economy module off | [docs/extending.md](docs/extending.md) |
| Run or script the engine | [docs/cli.md](docs/cli.md) |
| Handle a failure | [docs/error-codes.md](docs/error-codes.md) |
| Understand one crate | `crates/<name>/README.md`, then `cargo doc -p <name> --open` |

## Before you finish

1. Run the commands of [CONTRIBUTING.md](CONTRIBUTING.md) that touch what you changed (the full list if in doubt).
2. If you touched content kinds, run `sandbox validate` and `sandbox schema content`; the content schemas are generated from the Rust types, so the Rust type is the source of truth.
3. If you changed a public command, flag or error code, update [docs/cli.md](docs/cli.md) or [docs/error-codes.md](docs/error-codes.md) and the `CHANGELOG.md`.
4. Do not add a dependency without a reason that fits the licence list and the layer rules. Do not commit generated or downloaded data that a build step can recreate.
