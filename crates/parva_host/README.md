# parva_host

The run host: simulation thread, command queue, speed control, snapshot publishing and the headless runner.

- **Layer:** 3, host
- **Workspace dependencies:** `parva_det`, `parva_sim`, `parva_save`, `parva_content` (the configuration file is read with its bounded JSONC parser)

## What is in it

- `Host` runs frames: it moves queued commands into the simulation, runs the ticks the elapsed time is worth within a per-frame tick budget and a catch-up limit, and publishes a snapshot and metrics.
- `Session` is a host on its own thread. Its `HostView` is what a UI or an AI holds: it submits commands and reads the newest snapshot without ever blocking the simulation.
- `run_headless` steps a simulation to a target tick without waiting for a clock; the command line and the tests use it.
- `Host::set_pause_condition` gives a host a `PauseCondition`, a read-only look at the world that names what waits for somebody (a decision of the player). At the first tick after which something new waits, the host runs no further tick: it pauses and reports `Status::Held`. It does not depend on anybody reading the host and changes nothing of the simulation. `request_speed` is for the controls of a player: it leaves a hold they have not been shown in force. Stepping, seeking, halting and restarts are described in the `pause` module.

- `EngineConfig` is the typed configuration: defaults, then the user's `config.jsonc`, then `key=value` flags. An unknown key is the error `config.unknown_key`, a bad value `config.invalid_value`; `EngineConfig::schema_json()` writes the JSON Schema of the file. The configuration cannot change the world hash and has no free-form paths.
- `UserDirs` finds the config, data, cache and log directories of a game (platform conventions, `--data-dir`, a `portable` marker next to the executable); `BuildId` names the running build (no build script: `PARVA_BUILD_COMMIT` from CI); `Mode` is the run-time development/release switch (`mode.dev_only` when a development tool is asked for in release mode).
- `RotatingFile` / `LogFile` is a log file that rotates by size (`parva.log`, `parva.log.1`, ...); names never carry a date.
- Crash bundles hold the backtrace of a panic only for a panic on the thread that runs the tick, during the tick: a hook installed once per process (it calls the previous hook) is armed for that span alone (`RecoveryConfig::capture_backtrace`).
- `Host::configure` applies a configuration to a host: mode, crash bundles, autosave, the timeline and the development tools of the simulation.

- `Host::swap_content` puts rebuilt content under a running simulation at a tick boundary, before that tick's commands (`PendingSwap::prepare` builds and binds the candidate; development mode only). A swap that changes which rows exist is refused (`swap.needs_restart`), a build that fails or a stale candidate leaves the old content in place, and the swap is written to the command log, so `Host::record_replay` can embed the source bundle of each content once (`dev.replay_content`: `embed` or `fingerprint`) and a replay re-applies it at the same boundary. The host refreshes the save context's content fingerprint and restarts the timeline.

The host owns no game rules. Wall time never reaches the simulation; pacing, metrics and budgets are host concerns. Logging goes through `tracing`. Tick, per-system and queue metrics are measured here.

The simulation the host drives follows the determinism rules (see [AGENTS.md](../../AGENTS.md)). The host itself uses wall time only for pacing and metrics, and it never reaches the state hash.

## Working on it

```bash
cargo test -p parva_host
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_host --open`.
