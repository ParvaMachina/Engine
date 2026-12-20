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

The tick order and the command rules are described in [docs/architecture.md](../../docs/architecture.md#time-and-the-tick). The crate root denies float arithmetic and `clippy.toml` bans `f32`, `f64`, `HashMap`, `HashSet`, `Instant` and `SystemTime`.

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

## Working on it

```bash
cargo test -p parva_sim
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_sim --open`.
