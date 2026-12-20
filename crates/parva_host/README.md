# parva_host

The run host: simulation thread, command queue, speed control, snapshot publishing and the headless runner.

- **Layer:** 3, host
- **Workspace dependencies:** `parva_det`, `parva_sim`

## What is in it

- `Host` runs frames: it moves queued commands into the simulation, runs the ticks the elapsed time is worth within a per-frame tick budget and a catch-up limit, and publishes a snapshot and metrics.
- `Session` is a host on its own thread. Its `HostView` is what a UI or an AI holds: it submits commands and reads the newest snapshot without ever blocking the simulation.
- `run_headless` steps a simulation to a target tick without waiting for a clock; the command line and the tests use it.

The host owns no game rules. Wall time never reaches the simulation; pacing, metrics and budgets are host concerns. Logging goes through `tracing`. Tick, per-system and queue metrics are measured here.

The simulation the host drives follows the determinism rules (see [AGENTS.md](../../AGENTS.md)). The host itself uses wall time only for pacing and metrics, and it never reaches the state hash.

## Working on it

```bash
cargo test -p parva_host
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_host --open`.
