# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Cargo workspace with the `parva_det` crate: `Fx` decimal fixed-point numbers, a stateless counter-based RNG, a platform-independent 64-bit `StableHasher` and a canonical little-endian byte writer, covered by reference-vector and property tests.
- `parva_sim` skeleton that bans floating point, `HashMap`/`HashSet` and wall-clock types at compile time.
- `cargo xtask check-layers`, which keeps `wgpu`, `winit`, `egui` and `parley` out of the simulation layers.
- `deny.toml` with a permissive-license allow list.
- CI now also runs `cargo deny check` and the layer check, tests on macOS and Windows, and runs on pushes to `plan/**` branches.

[Unreleased]: https://github.com/ParvaMachina/Engine/commits/main
