# Architecture

This document explains how the engine is put together and why. It is written so that you can understand and extend the engine from the repository alone. For the exact API of a crate, read its `README.md` and `cargo doc -p <crate> --open`.

## Goals that shape everything

1. **Determinism.** A world is a pure function of its seed, its content and the commands it received. The same inputs give the same world hash on every operating system, CPU architecture and thread count. This makes replays, saves, automated balancing runs and (later) lockstep multiplayer possible, and it makes a divergence a bug you can find with `bisect` instead of a mystery.
2. **A simulation that can run without a screen.** The simulation never sees a window, a GPU or a font. A game can be run, tested, benchmarked and bisected from the command line.
3. **Data-driven games.** What exists in the world (countries, events, modifiers, ...) is JSONC content in layers, validated against schemas generated from Rust types.
4. **Explainable numbers.** Values that players see (a tax yield, a chance) can be explained as a tree of contributions, down to the source of every item.
5. **Tools for agents and scripts.** Every command takes `--format json`, has a stable output schema and documented exit codes.

## Layers

Crates are arranged in layers. A crate may depend only on crates of its own or a lower layer.

```mermaid
graph TD
  det[parva_det] --> sim[parva_sim]
  derive[parva_table_derive] -.proc-macro.-> sim
  sim --> rules[parva_rules]
  det --> map[parva_map]
  sim --> content[parva_content]
  rules --> content
  sim --> save[parva_save]
  sim --> host[parva_host]
  host --> app[parva_app]
  map --> maprender[parva_map_render]
  gfx[parva_gfx] --> maprender
  gfx --> text[parva_text]
  text --> maprender
  text --> ui[parva_ui]
  platform[parva_platform] --> ui
  ui --> app
  maprender --> app
  app --> devtools[parva_devtools]
  map --> mapbake[parva_mapbake]
  sim --> cli[parva_cli]
  rules --> cli
  content --> cli
  save --> cli
  host --> cli
  map --> cli
  mapbake --> cli
```

| Layer | Crates | Responsibility |
|---|---|---|
| 0, foundation | `parva_det`, `parva_table_derive` | `Fx`, random numbers, stable hash, canonical bytes; the `#[derive(Table)]` macro |
| 1, core | `parva_sim`, `parva_rules`, `parva_map` | tables, tick, commands, events; expression language and explain trees; baked map and pathfinding |
| 2, data | `parva_content`, `parva_save` | layered content pipeline; save, replay and command-log formats |
| 3, host | `parva_host` | simulation thread, command queue, speed control, snapshot publishing, headless runner |
| presentation | `parva_platform`, `parva_gfx`, `parva_text`, `parva_map_render`, `parva_ui` | window and input; GPU; text; map drawing; retained UI |
| 4, assembly and tools | `parva_app`, `parva_devtools`, `parva_cli` | the client loop; developer tools overlay; the command line library |
| tool | `parva_mapbake` | offline map baker |
| game | `games/sandbox` | the reference game |

The rules for layers 0 to 3 are checked by `cargo xtask check-layers`. The presentation, layer 4 and tool rows of the table are a convention that review enforces; the tool does not look at crates outside its `LAYERS` table. The rules it checks:

- Layers 0 to 3 never reach `wgpu`, `winit`, `egui`, `eframe`, `parley`, `naga`, `fontique` or `swash`, directly or through any chain of dependencies. The check follows the resolved dependency graph, so a transitive route is caught as well as a direct one.
- A layered crate may depend on workspace crates of the same or a lower layer only. A workspace crate that is not in the layer table at all is also a violation for a layered crate.
- A new layer 0 to 3 crate is added to the `LAYERS` table in `xtask/src/main.rs`.
- `cargo xtask check-headless -p sandbox` builds the game with `--no-default-features` and checks that no presentation crate is reachable through its normal or build dependencies.

Games are Rust code linked statically. There is no plugin system and no dynamic loading: a game is a binary that links the engine crates and registers its tables, systems, commands and content kinds.

## The determinism contract

Applies to layers 0 to 3 and to the simulation code of a game.

| Rule | How it is enforced |
|---|---|
| No floating-point arithmetic | `#![deny(clippy::float_arithmetic)]` at the crate root; `f32` and `f64` are in `clippy.toml`'s banned types |
| No hash maps with random iteration order | `HashMap` and `HashSet` are banned; use the sorted collections in `parva_det::collections` or `BTreeMap` |
| No wall-clock time in the simulation | `Instant` and `SystemTime` are banned; time comes from the simulation calendar |
| Fractions are `Fx` | decimal fixed point, `i64`, scale 10^4, saturating, truncating toward zero |
| Randomness is stateless | `rng_u64(seed, stream, counter)`; a stream is keyed by tick, system, entity and purpose, so no draw depends on how many came before it |
| Bytes are canonical | `CanonWriter` is the only way to turn state into bytes (little endian, lengths as `u64`); there is no `usize` writer |
| Hashes are portable | `StableHasher` (XXH64, seed 0) is the only hash; it deliberately does not implement `core::hash::Hasher` |
| No `usize` or floats in state | `#[derive(Table)]` rejects `usize`, `isize`, `f32` and `f64` fields |
| No `unsafe` | `unsafe_code = forbid` for the whole workspace |

`clippy.toml` bans these types workspace-wide, so presentation and tool code that legitimately needs floats or the clock opts out with an explicit `allow` and a stated reason. Nothing from the presentation layer reaches the simulation except commands.

The golden hashes in `games/sandbox/tests/golden.rs` pin the result of a simulated century on every operating system CI uses. They are source, not output: a change that moves one is a change of every save and replay made before it.

## State: tables and columns

Simulation state lives in **column tables**. A row struct that derives `Table` becomes:

- a typed, generational id (`ProvinceId`: index plus generation, so a stale id never aliases a new row);
- a table with one column per field, stored in chunked copy-on-write arrays;
- an implementation of the `Table` and `Reflect` traits: the one canonical traversal that saving and hashing share, and the metadata that the rule language, the inspector and the UI read.

Field attributes: `#[relation]` marks an id of another table (and keeps a reverse index), `#[save(skip)]` leaves a field out of saves and hashes, `#[derived]` marks data recomputed from other state (implies not saved and not hashed). Tables are `Static` (fixed rows) or `Dynamic` (rows can be removed).

Because columns are copy-on-write and chunked:

- a **snapshot** is a pointer copy, so readers (the UI, the AI, systems in their Decide phase) never block the simulation;
- the **world hash** is a Merkle hash (chunk, column, table, world) and is incremental: only chunks that changed are rehashed.

## Time and the tick

A game provides the calendar (`Calendar`, `DayCalendar`); the basic step is a *tick*, which the sandbox maps to one day. A tick runs in a fixed order:

1. **Commands** due at this boundary run, ordered by `(tick, issuer, seq)`: the command is validated against the current state, then applied.
2. **Events** scheduled for this tick run, ordered by `(tick, order_key, seq)`, including events that handlers schedule.
3. **Observe**: a snapshot is taken.
4. **Decide**: due systems read the snapshot and emit **effects**. They cannot write the world.
5. **Apply**: effects are sorted by `(system, entity, seq)` and applied, then exclusive systems run in registration order.
6. The tick counter advances, **invariants** are checked, and the world hash is appended to the tick hash log.

Any error halts the simulation, because a failed system may have left a half-applied tick.

Each system declares the tables it reads and writes (`Access`) and its frequency (`Schedule`: daily, monthly or yearly, optionally *staggered* so that entities are spread over the period instead of all acting on one day). The executor is sequential today; declared accesses and the Decide/Apply split are what a parallel executor will rely on, and they already make the order independent of which system finished first.

## Commands

A command is the only way to change the simulation from outside the tick. Players and AI use the same path.

- A command has a stable `KIND` string, a canonical byte encoding (so the command log can be saved and replayed), and two checks.
- `validate` runs against a snapshot, twice: at submission, to give the UI an answer to "why can't I do this?", and again at the tick boundary against the current state, which is the authority.
- A refusal is a `Denial`: a localisation key, parameters and a tree of causes. A refused command leaves the state untouched; if `apply` fails after writing, the tick restores the previous state.
- `(issuer, seq)` is the idempotency key. The engine keeps the highest applied `seq` per issuer and refuses anything not above it, and that mark is part of a save.

## Rules, modifiers and explanations

`parva_rules` is a small expression language: pure, total and typed. There are no loops, recursion or side effects, `Fx` arithmetic saturates, division by zero is defined, and reading through a missing relation yields the type's default value, so evaluation always terminates and never panics.

Names resolve against the table metadata, so `province.owner.stability` follows the `owner` relation into the `country` table. Compilation produces a flat IR with a static read set (and, for effects, a write set), which makes content analysable before a single tick runs. Every program can also be evaluated in *explain* mode, which records the value of every sub-expression, and modifiers aggregate into a breakdown that names the source of every item. That is what the UI's nested tooltips show.

## Content

Content is JSONC in **layers**: a base and any number of mods on top. Each file holds a list of definition operations (`add`, `replace`, `patch`, `remove`). Layers merge in order and the last layer wins; when two layers change the same definition the build reports a `content.conflict` warning.

- Each **kind** of definition is a Rust type that derives `Deserialize` and `JsonSchema`. Its JSON Schema is generated from the type, so the schema and the loader cannot drift apart. `sandbox schema content` prints it.
- The build either produces an immutable, validated `ContentDb` or a list of diagnostics with stable codes, `file:line:column` and a suggested fix. It never produces a half-valid database.
- Ids are strings in files and dense indices at run time; references are resolved and checked at build time.
- The layer reader cannot escape its root (`..`, absolute paths and symbolic links are rejected) and every input has a ceiling (`Limits`).
- The content has a **fingerprint** that is written into every save and replay. A replay of other content is refused. A save of other content is loaded only when every reference it holds (content ids, the table a definition is scoped to, event options) can be followed by id, and is refused otherwise instead of silently misbehaving (the one reference it may lose is an option chosen in the past: the history forgets it and the load reports that).

## Saves and replays

A save is a sectioned, versioned container of its own: a header that can be read without touching the world, then one section per table column written straight from the canonical traversal, plus the event queue and the idempotency marks. Sections are compressed (zstd for hand-made saves, lz4 for autosaves) and checksummed. Derived data is never saved. A load verifies every length, checksum, id range and allocator invariant and refuses the whole file on any failure. Writing is atomic (temporary file, flush, rename).

A **replay** records the start (seed, scenario, content and map fingerprints), the command log and the world hash of every tick (or every N-th). `sandbox replay` re-runs it and compares every hash. `sandbox bisect` finds the first tick where a replay and the current build disagree, and with a trace from a reference build (`run --trace-out`) also the first table.

## Host and presentation

`parva_host` runs a finished simulation. A `Session` is a host on its own thread, paced by wall time; its `HostView` is what a UI or an AI holds: it submits commands (`Busy` when the queue is full, `Denied` with an explanation when pre-validation refuses) and reads the newest published snapshot without ever blocking the simulation. `run_headless` steps a simulation to a target tick without waiting for a clock, which is what the command line and the tests use. Pacing and metrics are host concerns and never reach the state hash. A game may give a host a `PauseCondition`, a read-only rule that names what waits for somebody in a world: the host then pauses itself at the tick something new waits, so that a decision of the player cannot pass by at any speed.

The presentation crates are independent of the simulation:

- `parva_platform` wraps `winit` behind the engine's own input event type; `parva_gfx` wraps `wgpu` (resources, pass list, shaders, batchers, device-loss recovery); `parva_text` shapes text with `parley` and keeps a glyph atlas.
- `parva_map_render` draws the map from the province id raster plus a palette texture. Map modes write the palette, never the raster, so changing the mode or one province's colour is a small upload. Borders are baked polylines with level of detail; the camera wraps horizontally.
- `parva_ui` is a retained UI on `taffy` with a data layer (snapshot queries, bindings that re-run only when a column they read changed, virtual row sources) that knows nothing about widgets. It never sees the simulation: the game maps simulation values onto its types.
- `parva_app` ties them together. A game implements `GameModule`; the loop draws one render pass per frame: the map, then the UI, then an optional overlay. `parva_devtools` is such an overlay (an `egui` inspector and profiler), in its own failure domain: if it panics, the loop switches it off and the game continues.

The client never writes the world. It reads published snapshots and sends commands.

## Maps

A map is authored as a *source*: a province id raster (PNG), a definitions file (`provinces.jsonc`) and optional adjacency overrides. `parva_mapbake` validates the source against a contract, extracts border polylines and the province graph, and writes one binary artifact (`.pmap`). The artifact is committed and distributed; it is not regenerated on every machine, which is what keeps graph distances (integers) identical everywhere. `parva_map` reads it: province graph in compressed-sparse-row form, deterministic shortest paths and travel time, wrap-aware coordinates, and a CPU picking raster.

The sandbox map is derived from Natural Earth; see `games/sandbox/map/ATTRIBUTION.md` and `games/sandbox/tools/mapsrc/README.md`.

## Testing strategy

- Unit and property tests (`proptest`) in each crate; reference vectors for `parva_det`.
- Snapshot tests (`insta`) for the JSON output of every command.
- The sandbox's golden tests: a simulated century from two seeds must end in the pinned hash on Linux, macOS and Windows, with checkpoints along the way so a divergence can be placed in time.
- Save, replay, bisect and command tests run against the real game.
- GPU tests render offscreen on a software rasteriser. They skip with a message when no adapter is found, unless `PARVA_REQUIRE_GPU=1` makes a missing adapter an error (CI sets it for the offscreen smoke run).
- Tests that need a window (the frame-time measurement, `sandbox --bench`) run on a developer's machine only.
