# ParvaMachina Engine

A cross-platform game engine specialized for grand strategy games and large-scale world simulation.

[![Designed & Maintained with Tan](https://muhammetsafak.com/badges/designed-maintained-with-tan.svg)](https://muhammetsafak.com/tan/)

ParvaMachina Engine is a Rust game engine for developers who build grand strategy games: titles that simulate a large, dynamic world of geography, states, economies and AI-controlled actors over long time spans. It focuses on the needs of that genre instead of competing with general-purpose engines, and it is not tied to the rules, period or map of any single game. The target platforms are Windows, macOS and Linux from one code base.

## Project Status

**Experimental.** The first vertical slice works end to end: a deterministic simulation core, layered data-driven content, saves and replays, a map pipeline, a windowed client, and a reference game (`games/sandbox`) that exercises all of it. APIs, file formats and the command line can still change, and there is no release yet.

What exists today:

- **Simulation:** column tables with copy-on-write snapshots, an incremental world hash, a deterministic tick with commands, events and declared system access; timed processes, action preview and save migration. No floating point, no unordered collections, identical results on Windows, macOS and Linux (checked in CI by golden hashes).
- **Knowledge and AI:** actors, computer and player alike, read the world as delayed news; an AI framework whose characters are content decides on that, and `explain --actor` shows why.
- **Rules and content:** a small typed expression language with explainable results, events and choices as content, JSONC content in layers (base plus mods) with schemas generated from Rust types and precise diagnostics, and rule tests.
- **Saves and replays:** a versioned, checksummed container, replay verification and `bisect`, which finds the first tick where two builds disagree and, with a trace or a second replay, the tables, columns, rows or cells.
- **Maps:** an offline baker and a runtime reader with a province graph, regions, terrain and weighted pathfinding.
- **Presentation:** a wgpu map renderer, a retained UI defined as data, Fluent localisation, hot reload in development, developer tools, behind a thin platform layer.
- **Tooling for agents and scripts:** every command takes `--format json`, has a published output schema and documented exit codes; saves and replays can be inspected, queried, diffed and explained; a game can be served to an agent as a Model Context Protocol server (`sandbox mcp`).
- **Economy primitives:** balances that change only by a ledger posting, flows over a network and economic functions (`parva_econ`); in the sandbox, population, production, markets, prices, taxes and trade.
- **Balance laboratory and scale:** `sandbox lab` plays many seeds of an experiment and reports their distribution; a synthetic stress world (`games/stress`) measures the engine with up to 30000 provinces ([numbers](docs/architecture.md#tick-time-at-scale)).

Not there yet: a 3D globe, multiplayer, audio, a `parva run` wrapper around a game, and a distributable build (a package lacks the licence texts of its dependencies).

## Quick Start

You need a Rust toolchain (pinned in `rust-toolchain.toml`, installed by rustup on first use). On Linux you also need `pkg-config` and the fontconfig development files (`sudo apt-get install pkg-config libfontconfig1-dev`).

```bash
git clone https://github.com/ParvaMachina/Engine.git
cd Engine
```

Run the reference game without a window (this builds no presentation code; `economy` is the sandbox's economy, which is part of the game):

```bash
cargo run -q -p sandbox --no-default-features --features economy -- run --headless --years 1
cargo run -q -p sandbox --no-default-features --features economy -- validate
cargo run -q -p sandbox --no-default-features --features economy -- schema errors --format json
```

The first command simulates one year and prints a world hash. The same seed, content and engine give the same hash on every machine. The `--format json` form prints one JSON document, which is what scripts and agents should read.

Record a run, replay it, and check that it reproduces:

```bash
cargo run -q -p sandbox --no-default-features --features economy -- run --headless --years 2 --replay-out run.replay
cargo run -q -p sandbox --no-default-features --features economy -- replay run.replay
```

Play it in a window:

```bash
cargo run --release -p sandbox -- --play
```

Run the tests:

```bash
cargo test --all-targets
```

No GPU or display? `cargo run --release -p sandbox -- --smoke-offscreen --frames 240` draws the whole client offscreen on a software Vulkan driver (see [CONTRIBUTING.md](CONTRIBUTING.md) for the packages).

Prefer not to install Rust? The container in `tools/dev/` builds and tests with the network off: run `tools/dev/run.sh fetch` once, then prefix a command with `tools/dev/run.sh`. The container mounts the repository read-only and every `run.sh` call starts a fresh container, so a command that writes a file must write under `/tmp`, and the commands that share the file must run in one `sh -c`. The record-and-replay example becomes:

```bash
tools/dev/run.sh sh -c 'cargo run -q -p sandbox --no-default-features --features economy -- run --headless --years 2 --replay-out /tmp/run.replay && cargo run -q -p sandbox --no-default-features --features economy -- replay /tmp/run.replay'
```

Commands that only print (`run`, `validate`, `schema`) need no such care.

## Documentation

- [Architecture](docs/architecture.md): layers, determinism, tables, the tick, commands, content, saves.
- [Command line](docs/cli.md): every command, the JSON envelope, exit codes.
- [Error codes](docs/error-codes.md): the full catalogue.
- [Extending the engine](docs/extending.md): tables, systems, commands, events, content, save migration, UI, translations, map data, CLI commands and crates.
- [AGENTS.md](AGENTS.md): a short guide for AI coding agents.
- Each crate in `crates/` has a `README.md`; `games/sandbox/README.md` describes the reference game.

## Contributing

Contributions are welcome. Read the [contributing guide](CONTRIBUTING.md) before opening an issue or pull request.

## Security

Do not report security vulnerabilities through public issues; follow the [security policy](SECURITY.md) instead.

## License

Licensed under the [Apache License 2.0](LICENSE).
