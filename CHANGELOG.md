# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Cargo workspace with the `parva_det` crate: `Fx` decimal fixed-point numbers, a stateless counter-based RNG, a platform-independent 64-bit `StableHasher` and a canonical little-endian byte writer, covered by reference-vector and property tests.
- `cargo xtask check-layers`, which keeps `wgpu`, `winit`, `egui` and `parley` out of the simulation layers.
- `deny.toml` with a permissive-license allow list.
- CI now also runs `cargo deny check` and the layer check, tests on macOS and Windows, and runs on pushes to `plan/**` branches.
- Simulation core (`parva_sim`), which bans floating point, `HashMap`/`HashSet` and wall-clock types at compile time: column tables from `#[derive(Table)]` with copy-on-write snapshots and an incremental Merkle world hash, a deterministic tick with commands (validated twice), scheduled events, declared system access and invariants.
- Rule engine (`parva_rules`): a pure, total, typed expression language, an effect IR and modifier aggregation, with explain trees.
- Content pipeline (`parva_content`): layered JSONC content, schemas generated from Rust types, and diagnostics with stable codes.
- Saves and replays (`parva_save`), the run host (`parva_host`), and the map pipeline (`parva_mapbake`, `parva_map`).
- Presentation crates (`parva_platform`, `parva_gfx`, `parva_text`, `parva_map_render`, `parva_ui`), the client loop (`parva_app`) and developer tools (`parva_devtools`).
- `parva_cli` and the `sandbox` and `parva` binaries: `run`, `validate`, `replay`, `bisect`, `schema`, `bench`, `bake-map` and `save-dump`, all with `--format json`, a published output schema per command and a catalogue of error codes with documented exit codes.
- `games/sandbox`, the reference game, with golden hashes of a simulated century checked on Linux, macOS and Windows.
- Documentation: `AGENTS.md`, `docs/` (architecture, command line, error codes, extending the engine) and a `README.md` for every crate and for the sandbox.

[Unreleased]: https://github.com/ParvaMachina/Engine/commits/main
