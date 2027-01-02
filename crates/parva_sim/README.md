# parva_sim

The simulation core: table storage, the tick, systems, commands, scheduled events, snapshots and the world hash.

- **Layer:** 1, core
- **Workspace dependencies:** `parva_det`, `parva_table_derive`

## What is in it

- `Column`, `Arena`, `Table`, `Reflect`, `TableVisitor`: chunked copy-on-write columns, generational slots, and the one canonical traversal that saves and hashes are built on.
- `World` and `Snapshot`: all tables, and their pointer-copy snapshots. The world hash is a Merkle hash (chunk, column, table, world) and is incremental.
- `Sim` and `SimBuilder`: the deterministic tick loop (commands, events, Observe, Decide, Apply, invariants, tick hash).
- `SystemSpec`, `Access`, `Schedule`: systems with declared read and write sets and daily, monthly or yearly frequencies, optionally staggered by entity.
- `Command`, `Denial`, `CommandLog`: the only way to change state from outside; validated twice and replayable.
- `EventQueue`, `Calendar`, `Clock`, `TickObserver`, `ChunkHashes`.
- **Threads.** `Sim::set_threads` (`1` to `MAX_THREADS`, default `1`) runs the decide systems side by side when a tick has enough rows to share; hashes, saves and errors do not depend on the number. A decide system must be a pure function of its context. No speed-up has been measured so far: see [docs/architecture.md](../../docs/architecture.md#time-and-the-tick).
- **Staggered and bulk access.** A table's `ids_in(slice)` walks only the rows of a staggered share; `Column::update_rows` writes many cells of a column, preparing each chunk once.
- **Memory.** `World::memory` and `Sim::memory` count bytes per table, index, queue and log; `Sim::set_command_log_limit` bounds the command log of a long run (a run that dropped records has no replay).
- **Events.** A kind has any number of subscribers (`EventHandler`, optional filter); `ApplyCtx::publish` schedules for the current tick. A kind can declare its payload layout (`payload`), so that saves can rewrite the content and row references in it. `bus` holds the `event_history` and `pending_choice` tables and the `ChooseOption` command; `notify` is the output to the presentation and is not state.
- **Commands from systems.** `EffectSink::command` queues a command for the next tick boundary.
- **Row systems.** `SystemSpec::decide_each` runs a decide system once per row of its slice, with 16 commands and a work budget per row. A failing or panicking row drops only its own output, unless `SimConfig::strict` halts the run on it. `Sim::counters` reports decisions, commands, refusals, truncations and row errors per system.
- **Knowledge.** `knowledge` keeps the past of `#[observed]` columns in frames tables (`knowledge_system`, `ensure_frames`); `ActorView` and `PlayerView` answer `Known<T>` (value, age, source) under the game's `KnowledgePolicy`.
- **Stable names.** A system's random streams and waiting orders are keyed by `SystemKey`, a hash of its name; event subscribers are keyed by their names.
- **Queued orders.** `Command::PAYLOAD` says which bytes of a payload are rows or content, and `Command::APPLY_NEVER_REFUSES` spares the copy of the world.
- **Resources.** `Resource`: shared, immutable game data (compiled content, a map), carried by the world and its snapshots but not part of the state. A development run can replace them at a tick boundary (`ContentSwap`).

## Storage and framework

- `#[derive(Table)]` also takes `kind = Pair, key = (from, to)` for a relation between two rows (`find`, `upsert`, `remove_pair`, `iter_from`) and `#[history(len, every)]` for a ring of a column's past values, sampled by the systems `history_systems` returns.
- `World::query` (`Query`, `CmpOp`, `Dir`) reads rows by table and column name as `CellValue`s; `diff` lists what differs between two worlds, cell by cell, descending the Merkle tree.
- `process` (timed work with lazy progress, and cooldowns), `group` (named sets of rows) and `template` (which content template a row came from) are engine tables a game adds with `add_framework_tables` and `register_processes`.
- `Sim::preview` and `preview_on` run a command on a copy of the world and report what it would change.

## Contributions

`contribution` is the itemised, timed part of a value: who (`source`, a law, an event, a war) put how much on which `key` of one row of any table, so that an opinion or a stability can be explained line by line.

- `contribution::add_tables` adds the `contribution` table; it is not part of `add_framework_tables`, and a game without it pays nothing.
- One row per `(subject, key, source)`: adding again replaces it. Rows sit in the layers of `parva_rules` modifiers (flat, increase, multiplier).
- A contribution can end (`until`) and can fade: every `FADE_INTERVAL` (30) ticks it loses `fade` towards the neutral value of its layer. Both are closed forms of the tick, so nothing walks the rows each tick; `ApplyCtx::sweep_contributions` removes what is gone, one slice at a time, and reports the `(subject, key)` pairs it touched.
- `ContributionTable::total_at` and `items_at` give the total and the lines that make it at a tick. A game that stores a total keeps the tick beside it and writes both again whenever it adds, replaces, removes or sweeps.
- Caps: `SUBJECT_LIMIT` (32) rows on one row, and a table limit the game passes. A command checks with `check_contribution` and is refused with a reason; a system or an event gets `ContributionOutcome::Dropped` and the `contribution.dropped` notification.
- Whoever removes a row of the game calls `remove_contributions`; `contribution_invariant` halts a run that left one behind.
- A reference kept past a removal removes nothing of the row that took the slot, and adding through it is refused once that row has a contribution.
- For saves, register `ContributionTable`: its row reference is in `framework::row_ref_columns`. Keys and sources are `name_tag` hashes, not content indices; refuse two names with one tag when content loads (`name_collision`).

## Ledger

`ledger` is the one way a balance changes. A game marks an `Fx` column `#[balance(unit = "..")]` (or `unit_by = "column"`, with `overdraft` and `lines` as options): the derive then generates no setter and no write access to the column, and `<column>_cell(id)` names it for a posting.

- `ledger::post`, `post_up_to` and `post_batch` move amounts between balances and `Party::External`. They never saturate, and a refused posting writes nothing. `apportion` splits an amount into parts that add up to it exactly.
- `ledger::add_tables` adds the engine tables `ledger_external` (by unit and reason) and `ledger_line` (this month and last, for balances with `lines`); `SimBuilder::add_ledger` takes the `Ledger` that lists the tables with balances.
- The invariants `ledger.conservation` (every unit's balances and external account add up to zero) and `ledger.lines` halt a tick in which a balance changed outside the ledger.
- Balances a world starts with are booked once with `Ledger::open`.
- With the causality log on, `CausalityLog::postings` keeps every leg with the command, system or event that posted it. Postings are not state.
- For saves, register the two tables, declare `ledger::row_ref_columns` and, when a `unit_by` column holds content indices, declare `ledger_external.unit_member` as a reference of that content kind.

## Development observers

Write attribution (`Sim::last_writer`), the causality log (with one record per row of a row system, `ai_decisions`), order shuffling, cache verification and `Sim::rewind_to` sit around the simulation: the world, its hash and its saves are the same with each of them on or off.

The tick order and the command rules are described in [docs/architecture.md](../../docs/architecture.md#time-and-the-tick). The crate root denies float arithmetic and `clippy.toml` bans `f32`, `f64`, `HashMap`, `HashSet`, `Instant` and `SystemTime`.

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

See [docs/extending.md](../../docs/extending.md) for worked examples.

## Working on it

```bash
cargo test -p parva_sim
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_sim --open`.
