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

The graph does not draw every direct dependency.

```mermaid
graph TD
  det[parva_det] --> sim[parva_sim]
  derive[parva_table_derive] -.proc-macro.-> sim
  sim --> rules[parva_rules]
  det --> map[parva_map]
  sim --> content[parva_content]
  rules --> content
  sim --> save[parva_save]
  sim --> ai[parva_ai]
  rules --> ai
  content --> ai
  sim --> econ[parva_econ]
  rules --> econ
  sim --> host[parva_host]
  save --> host
  content --> host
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
  mcp[parva_mcp] --> cli
  sim --> cli[parva_cli]
  l10n[parva_l10n] --> ui
  l10n --> app
  l10n --> cli
  watch[parva_watch] --> app
  watch --> cli
  gfx --> ui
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
| 1, core | `parva_sim`, `parva_rules`, `parva_map` | tables, tick, commands, events, knowledge; expression language and explain trees; baked map and pathfinding |
| 2, data | `parva_content`, `parva_save`, `parva_ai`, `parva_econ` | layered content pipeline; save, replay and command-log formats; the AI framework (goals, memory, scoring by content); economic primitives |
| 3, host | `parva_host` | simulation thread, command queue, speed control, snapshot publishing, headless runner |
| presentation | `parva_platform`, `parva_gfx`, `parva_text`, `parva_map_render`, `parva_ui` | window and input; GPU; text; map drawing; retained UI |
| 4, assembly and tools | `parva_app`, `parva_devtools`, `parva_cli`, `parva_mcp` | the client loop; developer tools overlay; the command line library; the Model Context Protocol server (no workspace dependencies) |
| tool | `parva_mapbake` | offline map baker and synthetic map generator |
| shared, outside the layers | `parva_l10n`, `parva_watch` | Fluent localisation; polling file watcher. Closed to layers 0 to 3 |
| game | `games/sandbox`, `games/stress` | the reference game; a synthetic, headless world that loads the engine for measurement |

The rules for layers 0 to 3 are checked by `cargo xtask check-layers`. The presentation, layer 4 and tool rows of the table are a convention that review enforces; the tool does not look at crates outside its `LAYERS` table. The rules it checks:

- Layers 0 to 3 never reach `wgpu`, `winit`, `egui`, `eframe`, `parley`, `naga`, `fontique` or `swash`, directly or through any chain of dependencies. The check follows the resolved dependency graph, so a transitive route is caught as well as a direct one.
- A layered crate may depend on workspace crates of the same or a lower layer only. A workspace crate that is not in the layer table at all is also a violation for a layered crate, which is what keeps `parva_l10n` (it formats with floats) and `parva_watch` (it reads file times) out of the simulation.
- A new layer 0 to 3 crate is added to the `LAYERS` table in `xtask/src/main.rs`.
- `cargo xtask check-headless -p sandbox` (or `-p stress`) resolves the game with `--no-default-features` and checks that no presentation crate is reachable through its normal or build dependencies.

Games are Rust code linked statically. There is no plugin system and no dynamic loading: a game is a binary that links the engine crates and registers its tables, systems, commands and content kinds.

## The determinism contract

Applies to layers 0 to 3 and to the simulation code of a game.

| Rule | How it is enforced |
|---|---|
| No floating-point arithmetic | `#![deny(clippy::float_arithmetic)]` at the crate root; `f32` and `f64` are in `clippy.toml`'s banned types |
| No hash maps with random iteration order | `HashMap` and `HashSet` are banned; use the sorted collections in `parva_det::collections` or `BTreeMap` |
| No wall-clock time in the simulation | `Instant` and `SystemTime` are banned; time comes from the simulation calendar |
| Fractions are `Fx` | decimal fixed point, `i64`, scale 10^4, saturating, truncating toward zero |
| Randomness is stateless | `rng_u64(seed, stream, counter)`; a stream is keyed by tick, system, entity and purpose, so no draw depends on how many came before it. A system is named by a hash of its name (`SystemKey`) and an event subscriber by its name, so adding one moves no other's draws |
| Bytes are canonical | `CanonWriter` is the only way to turn state into bytes (little endian, lengths as `u64`); there is no `usize` writer |
| Hashes are portable | `StableHasher` (XXH64, seed 0) is the only hash; it deliberately does not implement `core::hash::Hasher` |
| Balances change only by a posting | a `#[balance]` column has no setter; the `ledger.conservation` invariant halts a tick in which a balance changed outside the ledger |
| No `usize` or floats in state | `#[derive(Table)]` rejects `usize`, `isize`, `f32` and `f64` fields |
| No `unsafe` | `unsafe_code = forbid` for the whole workspace |

`clippy.toml` bans these types workspace-wide, so presentation and tool code that legitimately needs floats or the clock opts out with an explicit `allow` and a stated reason. Nothing from the presentation layer reaches the simulation except commands.

The golden hashes in `games/sandbox/tests/golden.rs` pin the result of a simulated century on every operating system CI uses. They are source, not output: a change that moves one is a change of every save and replay made before it.

## State: tables and columns

Simulation state lives in **column tables**. A row struct that derives `Table` becomes:

- a typed, generational id (`ProvinceId`: index plus generation, so a stale id never aliases a new row);
- a table with one column per field, stored in chunked copy-on-write arrays;
- an implementation of the `Table` and `Reflect` traits: the one canonical traversal that saving and hashing share, and the metadata that the rule language, the inspector and the UI read.

Field attributes: `#[relation]` marks an id of another table (and keeps a reverse index), `#[save(skip)]` leaves a field out of saves and hashes, `#[derived]` marks data recomputed from other state (implies not saved and not hashed), `#[history]` keeps a ring of a column's past values in the state. Tables are `Static` (fixed rows), `Dynamic` (rows can be removed) or `Pair` (a relation between two rows, unique by its two ids).

Because columns are copy-on-write and chunked:

- a **snapshot** is a pointer copy, so readers (the UI, the AI, systems in their Decide phase) never block the simulation;
- the **world hash** is a Merkle hash (chunk, column, table, world) and is incremental: only chunks that changed are rehashed;
- a **diff** of two worlds descends the same tree and reads only the cells of chunks that differ. Bisection and the action preview use it, and `World::query` reads tables by name through the same reflection.

Data that systems read but never change, such as compiled content and map routes, is a **resource**: carried by the world and its snapshots, but in neither the hash nor a save.

## Balances and the ledger

Money, stocks and head counts are **balances**: `Fx` columns marked `#[balance(unit = "..")]`, or `unit_by = "column"` when the unit differs from row to row (the goods of a market). The derive gives such a column no setter and no write access, so the only way to change it is a posting of `parva_sim::ledger`, which moves an amount of one unit between two accounts. The other side of what comes into the world or leaves it (production, consumption, birth, death, an event) is the external account, kept by unit and reason in the `ledger_external` table. The sum of all balances of a unit and its external account is therefore zero, and the tick checks it (`ledger.conservation`). A balance marked `lines` is also added up by reason for this month and the last (`ledger_line`), which is what a budget is made of.

A posting is checked completely before anything is written, never saturates and, in a batch, happens whole or not at all. Postings themselves are not state: with the causality log on they are kept in a ring, which is what [`explain --postings`](cli.md#--postings-the-entries-of-a-balance) reads from a replay.

## Economic primitives and flows

The engine has no economy of its own. It has the parts one is built from, and the game decides which tables exist, who trades what and when:

- `parva_econ` (layer 2): pure functions from numbers to a plan (sharing out, recipes, baskets, population change, clearing, price steps, levies), one cargo feature per module. It holds no table and no system. See [its README](../crates/parva_econ/README.md).
- `parva_map::flow`: `allocate` moves a list of shipments over a network with a capacity and a cost per edge. It writes nothing; the game books the plan.
- `parva_sim::ledger`: where the outcome is written.

The sandbox's economy (`games/sandbox/src/sim/econ`) is the worked example. A market is one leaf region of the map and takes one turn every three months: work, production, consumption, pay, tax, births, deaths and moves, the step of its prices and trade with its neighbours, decided as one effect from a snapshot, with its exports booked after it. Its stages are cargo features of the game, described in [extending.md](extending.md#turn-an-economy-module-off).

A game can also say what a number is made of: `Game::derivation` returns the makeup of a cell as a tree, which [`explain --why`](cli.md#--why-what-a-value-is-made-of) prints. The sandbox explains the price of a good in a market item by item.

## Time and the tick

A game provides the calendar (`Calendar`, `DayCalendar`); the basic step is a *tick*, which the sandbox maps to one day. A tick runs in a fixed order:

1. **Commands** due at this boundary run, ordered by `(tick, issuer, seq)`: the command is validated against the current state, then applied.
2. **Events** scheduled for this tick run, ordered by `(tick, order_key, seq)`, including events that handlers schedule.
3. **Observe**: a snapshot is taken.
4. **Decide**: due systems read the snapshot and emit **effects**. They cannot write the world.
5. **Apply**: effects are sorted by `(system, entity, seq)` and applied, then exclusive systems run in registration order.
6. The tick counter advances, **invariants** are checked, and the world hash is appended to the tick hash log.

Any error halts the simulation, because a failed system may have left a half-applied tick.

A system may also ask for a **command** (this is how the AI acts). It waits in the event queue, is validated and applied at the next tick boundary like a command from outside, and is logged with its source; a refused order is a recorded refusal, not a lost effect.

A **row system** (`SystemSpec::decide_each`) is a decide system that runs once for every row of a table its slice owns, with a command limit and a work budget per row. A row that returns an error or panics loses only its own output: it is counted and reported, and the tick goes on (a strict simulation, the default of a debug build and of every laboratory run, halts instead). `Sim::counters` says per system how many rows ran, asked, were refused, were cut short and failed.

Each system declares the tables it reads and writes (`Access`) and its frequency (`Schedule`: daily, monthly or yearly, optionally *staggered* so that entities are spread over the period instead of all acting on one day). Because Decide only reads the snapshot, and effects are sorted before they are applied, the order does not depend on which system finished first.

Decide systems can run on several threads: `--threads <N>` on `run`, `bench` and `replay`; code that embeds the engine calls `Sim::set_threads`. The default is `1`. Each due system is one task; commands, events, effects and exclusive systems stay on one thread. The number of threads never changes a hash, a save or a replay. A tick goes to the threads only when the tables its due decide systems declare hold at least 16384 rows beside those of the system with the most, so a small game stays on one thread whatever the number.

**No speed-up has been measured yet.** On the 30000 province stress world, 4, 8 and 12 threads were no faster than one, because nearly all of the Decide time there is in a single system (measured in a Linux VM with 12 vCPUs, not on bare hardware). Before the row threshold, the sandbox was several times slower with threads; with it, its mean tick was 4 to 7% slower at 4 and 12 threads (about 1 µs). Keep the default unless `bench` on your own game shows otherwise. A game whose heavy work is spread over several systems with many rows is the case that could gain.

## Commands

A command is the only way to change the simulation from outside the tick. Players and AI use the same path.

- A command has a stable `KIND` string, a canonical byte encoding (so the command log can be saved and replayed), and two checks.
- `validate` runs against a snapshot, twice: at submission, to give the UI an answer to "why can't I do this?", and again at the tick boundary against the current state, which is the authority.
- A refusal is a `Denial`: a localisation key, parameters and a tree of causes. A refused command leaves the state untouched; if `apply` fails after writing, the tick restores the previous state. A command that declares it never refuses in `apply` (`APPLY_NEVER_REFUSES`) runs without the copy that restoring needs, and an error from it halts the simulation.
- A command declares which bytes of its payload are content or rows (`PAYLOAD`), so that orders waiting in a save follow reordered content and moved rows.
- `(issuer, seq)` is the idempotency key. The engine keeps the highest applied `seq` per issuer and refuses anything not above it, and that mark is part of a save.
- **Preview** runs the real `validate` and `apply` on a copy of the world and returns the changed cells, so an interface can say what an order would do without a second implementation of the rules.

## Events, choices and processes

An **event** is an entry of the world's queue: a kind, a tick, an order key and bytes. Publishing one is scheduling it for the current tick; a kind can have several subscribers, and each declares what it may touch. A kind can also declare the layout of its payload, which lets a save layer rewrite the content and row references inside queued events.

**Content events** are built on this: triggers, chance or mean time to happen, delays, options, chains and recurring actions are content, compiled by `parva_rules` into a runtime. A choice waits in the `pending_choice` table and is answered by a command; what fired is in the `event_history` table, which rules can ask about. A chain that loops with a fork and no bound is refused when content is built, and a budget of chained firings per tick keeps the rest finite. Notifications for the player are an output of the tick, not state.

**Processes** make time cheap: progress grows by a rate and the completion is a scheduled event, planned again when the rate changes. Cooldowns, groups of rows and template origins are engine tables as well.

## Knowledge and the AI

What an actor **knows** is not what **is**. A column marked `#[observed]` keeps its recent past, once for all actors, in a frames table that is ordinary state: a frame every 4 ticks, 32 kept. Knowing a row is reading it in the frame that is as old as the news takes to arrive, so there is no state per actor. The game's `KnowledgePolicy` says what an actor owns (read live), what it sees (observed columns, live), what everybody knows and how long news travels; `parva_map::travel` gives the cost of the way between regions. Actors and player panels read through `ActorView` and `PlayerView`, which answer `Known<T>` (a value, its age and source) and have no way to a table. The truth is reached by name, through `TruthView::for_devtools()`, and by the map painting of the client.

`parva_ai` (layer 2) is the frame of a computer-played actor and holds no mechanic of a game: the game's code offers candidates, the `ai_profile` content scores them with rule expressions that read what the actor knows. A strategy turn keeps a few goals, an operation turn turns candidates into commands, both on a budget counted in candidates, nodes, route searches and orders, never in time. Goals and memory (refused orders that back off) are ordinary tables. In the sandbox the computer's countries are two row systems over this framework.

Both follow the determinism contract: the frames, goals and memory are hashed and saved like any table. Every turn tells the causality log what it chose, and [`explain --actor`](cli.md#--actor-why-an-actor-did-that) shows it with the score trees and the age of what was read.

## Rules, modifiers and explanations

`parva_rules` is a small expression language: pure, total and typed. There are no loops, recursion or side effects, `Fx` arithmetic saturates, division by zero is defined, and reading through a missing relation yields the type's default value, so evaluation always terminates and never panics.

Names resolve against the table metadata, so `province.owner.stability` follows the `owner` relation into the `country` table. Compilation produces a flat IR with a static read set (and, for effects, a write set), which makes content analysable before a single tick runs. A game declares which columns content may write. Besides expressions there are triggers, scopes over many rows (`any`, `all`, `count`), chance, and conditions on the calendar and on past events.

Every program can also be evaluated in *explain* mode, which records the value of every sub-expression, including the branch that was not taken. **Modifiers** stack in declared layers (flat, then the sum of increases, then multipliers, then caps) into a breakdown that names the source of every item; **derived attributes** are computed from a base and a modifier key in dependency order; a reactive cache keeps a result until something it read changes, and can verify itself. Breakdowns and explain trees are what the UI's nested tooltips show. Explanations are recomputed, never stored.

## Content

Content is JSONC in **layers**: a base and any number of mods on top. Each file holds a list of definition operations (`add`, `replace`, `patch`, `remove`). Layers merge in order and the last layer wins; when two layers change the same definition the build reports a `content.conflict` warning.

- Each **kind** of definition is a Rust type that derives `Deserialize` and `JsonSchema`. Its JSON Schema is generated from the type, so the schema and the loader cannot drift apart. `sandbox schema content` prints it.
- The build either produces an immutable, validated `ContentDb` or a list of diagnostics with stable codes, `file:line:column` and a suggested fix. It never produces a half-valid database.
- Ids are strings in files and dense indices at run time; references are resolved and checked at build time.
- A layer's `layer.jsonc` can give it a **namespace** (`my_mod:golden_age`), so that mods do not collide. Definitions can extend **templates**, and a conflict report lists where layers overrode each other.
- A layer's `ui/` directory is interface and its `l10n/` directory is text; neither is part of the content fingerprint.
- The layer reader cannot escape its root (`..`, absolute paths and symbolic links are rejected) and every input has a ceiling (`Limits`).
- The content has a **fingerprint** that is written into every save and replay. A replay of other content is refused. A save of other content is loaded only when every reference it holds (content ids, the table a definition is scoped to, event options) can be followed by id and nothing queued stands in the way (an event or an order whose payload layout was not declared, or an order that points at something gone), and is refused otherwise instead of silently misbehaving (the one reference it may lose is an option chosen in the past: the history forgets it and the load reports that).

## Saves and replays

A save is a sectioned, versioned container of its own: a header that can be read without touching the world, then one section per table column written straight from the canonical traversal, plus the event queue and the idempotency marks. Sections are compressed (zstd for hand-made saves, lz4 for autosaves) and checksummed. Derived data is never saved. A load verifies every length, checksum, id range and allocator invariant and refuses the whole file on any failure. Writing is atomic (temporary file, flush, rename).

A **replay** records the start (seed, scenario, content and map fingerprints), the command log and the world hash of every tick (or every N-th). `sandbox replay` re-runs it and compares every hash. `sandbox bisect` finds the first tick where a replay and the current build disagree, with a trace from a reference build (`run --trace-out`) also the tables, columns and rows, and with a second replay (`--against`) the cells.

A save also carries the game's **save schema** and the ids of the content it refers to. An older schema is brought up by the game's chain of **migration** steps, which reshape the raw document before the ordinary strict load; content references are then followed by id. A migration reports every change it made. Replays are not migrated: they demand the content of the recording.

## Looking inside

The same state answers questions from the command line: `inspect`, `query` and `diff` read a save or a replay at a tick; `explain` shows a value's sub-expressions, who wrote a cell last, what a tick's commands and events decided, or why an actor decided as it did (`--actor`, with the trace of its turns). Developer tools in the client add a Knowledge and an AI panel over the same. In development mode, write attribution, a causality log, order shuffling, cache verification and a seekable timeline are observers around the simulation: the world hash is the same with each on or off.

## Laboratory and agents

Both are part of the command line library (`parva_cli`), so every game that embeds it has them.

- **`lab run`, `lab report`, `lab compare`** play many seeds of an experiment file, write their series to a directory, report how each metric is distributed and judge the expectations of the experiment; a soak also gates the growth of memory. The runs do not depend on the number of worker threads, and an interrupted call resumes.
- **`mcp`** serves the game to an agent as a Model Context Protocol server over stdio (`parva_mcp`). Every tool call runs one command of the same binary in a process of its own, reads only below the given roots and the work directory and writes only to the latter. The path checks do not close the race with another local process that can write to those directories: the server is not a sandbox.

See [cli.md](cli.md) for both.

## Host and presentation

`parva_host` runs a finished simulation. A `Session` is a host on its own thread, paced by wall time; its `HostView` is what a UI or an AI holds: it submits commands (`Busy` when the queue is full, `Denied` with an explanation when pre-validation refuses) and reads the newest published snapshot without ever blocking the simulation. `run_headless` steps a simulation to a target tick without waiting for a clock, which is what the command line and the tests use. Pacing and metrics are host concerns and never reach the state hash. A game may give a host a `PauseCondition`, a read-only rule that names what waits for somebody in a world: the host then pauses itself at the tick something new waits, so that a decision of the player cannot pass by at any speed.

The host also owns what surrounds a run:

- **Configuration and directories.** A typed `config.jsonc` (an unknown key is an error) and the user's config, data, cache and log directories. Nothing in the configuration can change the world hash.
- **Run mode.** `dev` or `release`, chosen at run time; development tools are refused in release mode.
- **Autosave and recovery.** Numbered autosaves written atomically from a snapshot on a background thread. A panic or error in a tick halts the simulation without ending the process and writes a crash bundle: a recovery save and a replay that reproduces the failure.
- **Content swap** (development mode). Changed content goes under a running simulation at a tick boundary; a change that adds, removes or reorders definitions is refused, and broken content leaves the old one in place. The command log records the swap, so replays reproduce it.

The presentation crates are independent of the simulation:

- `parva_platform` wraps `winit` behind the engine's own input event type; `parva_gfx` wraps `wgpu` (resources, pass list, shaders with reload, batchers, turned glyph quads, frame capture, device-loss recovery); `parva_text` shapes styled text with `parley` and keeps a glyph atlas.
- `parva_map_render` draws the map from the province id raster plus a palette texture. Map modes write the palette, never the raster, so changing the mode or one province's colour is a small upload. Borders are baked polylines with level of detail; the camera wraps horizontally. Country names run along their territory from afar and province names appear up close. A debug mode colours provinces by any per-province number, and the whole map or a region can be exported as an image independently of the camera.
- `parva_ui` is a retained UI on `taffy` with a data layer (snapshot queries, bindings that re-run only when a column they read changed, virtual row sources) that knows nothing about widgets. It never sees the simulation: the game maps simulation values onto its types. Screens can be defined as data: widgets, styles, theme colours, bindings and action names.
- `parva_app` ties them together. A game implements `GameModule`; the loop draws one render pass per frame: the map, then the UI, then an optional overlay. It loads UI definitions and translations through the content pipeline, so mods can change them, and in development mode reloads them and the shaders. `parva_devtools` is such an overlay (an `egui` window with table, event, command, write, rule, knowledge, AI, timeline, console, text and profile panels), in its own failure domain: if it panics, the loop switches it off and the game continues.

The client never writes the world. It reads published snapshots and sends commands.

## Maps

A map is authored as a *source*: a province id raster (PNG), a definitions file (`provinces.jsonc`), optional adjacency overrides and optional geography (`geography.jsonc`: a region tree, terrain, link kinds, features and a georeference). `parva_mapbake` validates the source against a contract, extracts border polylines and the province graph, and writes one binary artifact (`.pmap`). The artifact is committed and distributed; it is not regenerated on every machine, which is what keeps graph distances (integers) identical everywhere. `parva_map` reads it: province graph in compressed-sparse-row form, deterministic shortest paths and travel time, wrap-aware coordinates, and a CPU picking raster. The artifact format is version 2; version 1 is still read.

Weighted routes are data too. `nav` combines the map with a mover's integer cost factors, what it may cross and what the game has closed for now; `path_cache` keeps shortest path trees within a budget of bytes, keyed by a digest of those inputs, and returns exactly what a fresh search would.

Besides routes, `parva_map` answers questions about many provinces at once (`analysis`: a distance field from several sources, connected components, hop and box queries) and computes the lines along which map labels are written (`axis`). Synthetic maps for scale tests are generated from two integers, a province count and a seed (`parva gen-map`), and baked by the ordinary baker.

The sandbox map is derived from Natural Earth; see `games/sandbox/map/ATTRIBUTION.md` and `games/sandbox/tools/mapsrc/README.md`.

## Testing strategy

- Unit and property tests (`proptest`) in each crate; reference vectors for `parva_det`.
- Snapshot tests (`insta`) for the JSON output of every command.
- The sandbox's golden tests: a simulated century from two seeds must end in the pinned hash on Linux, macOS and Windows, with checkpoints along the way so a divergence can be placed in time. They need the whole economy (`--features economy`).
- The `features` CI job builds the sandbox with each module of its economy left out, runs a year and checks that the build with all of them refuses those saves.
- Save, replay, bisect and command tests run against the real game.
- Rule tests are content (`sandbox test-rules`), and scenario files play orders against the sandbox and check the results.
- Fuzz targets cover the save container, replays, baked maps, content and rule expressions (`fuzz/`). CI runs them on a pinned nightly; `cargo test` replays the committed corpus on stable.
- A visual test compares fixed frames of the sandbox client, drawn on a software Vulkan driver, with reference pictures.
- The `Perf` CI job counts the instructions of the headless sandbox under Cachegrind (`cargo xtask perf-gate --gate`) and fails above the committed baseline plus 1%. It does not see cache or parallelism regressions, and it does not run the stress world. The baseline is 49,210,587,404 instructions with the economy; before the economy it was 27,862,660,750 (the economy added 76.6%).
- The `Lab` CI workflow plays a small laboratory run on pushes and pull requests; the nightly run plays the whole balance, economy and AI experiments and two memory soaks (sandbox, and the stress world at 30000 provinces).
- The `API JSON` workflow uploads the rustdoc JSON of the library crates of layers 0 to 4 (`cargo xtask api-json`).
- `cargo xtask package` and `package-smoke` check that the built game runs from its own files, without the checkout.
- GPU tests render offscreen on a software rasteriser. They skip with a message when no adapter is found, unless `PARVA_REQUIRE_GPU=1` makes a missing adapter an error (CI sets it for the offscreen smoke run).
- Tests that need a window (the frame-time measurement, `sandbox --bench`) run on a developer's machine only.

## Frame time

The client's limit is 8 ms of work per frame at 1920 by 1080, interface scale 1. `sandbox --bench` runs its scenario five times, takes for every frame the median of its work time over the five runs, and judges the worst of those medians. A spike that only one or two runs have drops out; a frame that is heavy in three of the five stays. The verdict counts on an external display at scale 1. On an Apple M4 Pro it passed on an external display (worst medians between 4.06 and 6.28 ms over three measurements) and did not pass on that machine's built-in display. These measurements are older than the player's knowledge panels, which changed the scenario; they have not been repeated since.

## Tick time at scale

The tick budget of the engine at scale is **p50 at most 4 ms and p99 at most 8 ms**, on an Apple M4 Pro with one thread, for 30000 provinces, 1000 actors, 5000 armies, a population table of 100000 rows and 10000 queued events (the `s30k` profile of [the stress world](../games/stress/README.md)). The main point is the stress world with its AI, knowledge and economy loads (`--with ai,knowledge,economy --without monthly --cohorts 0`): the artificial `monthly` load and its cohorts give way to an economy with 100,000 rows of population, whose total (what the p50 tick gains over the same world without it) has its own limit, **p50 at most 0.8 ms**. With the AI and knowledge loads all 1000 actors are played by `parva_ai`, with 5 orders per actor and month and at most 64 candidates per turn, and the past of eight columns (six without the economy) is sampled every 4 days. The Decide stage of the `ai` system has its own limit, **p50 at most 0.8 ms**. The budget applies to the tick on its own, without a snapshot held by a reader.

| `s30k` with the economy, Apple M4 Pro, one thread | p50 | p99 |
|---|---|---|
| the main point (limits 4 ms and 8 ms) | 3.77 ms | 4.06 ms |
| `economy total`, in the run above (limit 0.8 ms) | 0.72 ms | |

These are medians of five runs at commit `9028032`, with the machine on mains power; the script warned about the load on the machine when it started. Each market of the load takes its turn once a quarter, so that every tick carries about a third of what a monthly turn of every market would put on it. Every transfer of money, goods and people is a posting of the ledger.

The older measurement below is of the world **without** the economy. Its first row was the budget point before the economy load existed:

| `s30k` on an Apple M4 Pro, one thread | p50 | p99 |
|---|---|---|
| with AI and knowledge | 3.05 ms | 7.38 ms |
| `ai` Decide stage, in the run above (limit 0.8 ms) | 0.69 ms | |
| `ai.strategy` Decide stage, in the run above (no limit) | 0.10 ms | |
| without the two loads | 1.94 ms | 7.20 ms |
| with the loads, while the host holds the snapshot of the last tick (information) | 3.22 ms | 8.33 ms |

These are medians of five runs, which differed by 1 to 2%. The machine **ran on battery power**, which the script warns about. The p99 with the loads leaves little room below the limit. The numbers say nothing about other hardware; `games/stress/scripts/measure.sh` takes the measurement again.
