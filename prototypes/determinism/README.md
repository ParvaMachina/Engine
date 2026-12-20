# P5 — cross-platform determinism

Throwaway prototype (plan M0, phase 06). It checks the claim behind ADR-009 and
ADR-010: a simulation built from counter-based random numbers and a
Decide (parallel) / Apply (canonical order) tick gives the same state hash for
any thread count and on any OS. Nothing here moves into `crates/`.

## What it does

- World: P1's `CowColumn` tables (static 1,000 x 8, dynamic 4,099 x 6, chunks of
  256 rows) and P1's state-hash definition (column roots under the table shapes),
  reused through a `path` dependency on `prototypes/cow_columns`.
- Tick:
  1. **Decide** (rayon, read-only): `diffuse` and `couple` run per 256-row task;
     `census` runs every 16 ticks and reduces a column with a parallel
     `reduce`. Each system reads the world as it was at the start of the tick and
     emits `Effect`s. Tasks push their batches into a shared `Mutex<Vec<_>>`, so
     the arrival order is scheduling dependent on purpose.
  2. **Canonicalise**: sort the effects by the derived `Ord` (table, column, row,
     system, sequence, value), a total order. Two systems that write one cell
     collide (`couple` vs `diffuse` on column 1); the higher system number wins.
  3. **Apply** (sequential): write the surviving effects in that order, commit.
- Randomness: `rng_u64(seed, (tick, system, column), row)`; no generator state
  is shared between threads.
- A snapshot is held every 64 ticks so copy-on-write copies really happen.
- 10,000 ticks per run from a fixed seed; the final hash is embedded in
  `src/systems.rs` as `GOLDEN_HASH`.

Rules the prototype relies on: Decide never writes; reduction operators are
associative and commutative (`wrapping_add`), so rayon's tree shape cannot
matter; all arithmetic is integer; bytes are little-endian via `parva_det`.

## Run

```sh
tools/dev/run.sh cargo test --release --manifest-path prototypes/determinism/Cargo.toml
tools/dev/run.sh cargo run --release --manifest-path prototypes/determinism/Cargo.toml -- --check
# other thread counts / lengths (no golden comparison unless seed and ticks are the default):
tools/dev/run.sh cargo run --release --manifest-path prototypes/determinism/Cargo.toml -- --threads 1,2,3,16 --ticks 2000
```

`tests/golden.rs`:

- `golden` — 1, 4, 7 and all-core threads reach `GOLDEN_HASH` after 10,000 ticks;
- `checkpoints_agree_across_thread_counts` — the hash every 50 ticks matches;
- `decide_is_a_pure_function_of_the_world` — the canonical effect list of one
  tick is the same under every pool;
- `canonical_order_resolves_conflicts`, `hash_depends_on_seed_and_tick_count` —
  sanity checks that the test world collides and that the hash is not constant.

## CI

`.github/workflows/proto-determinism.yml` runs the tests and the binary
(`--check --threads 1,4,7`) on `ubuntu-latest`, `macos-latest` and
`windows-latest`. Each job compares against the embedded golden hash, so green on
all three means identical hashes across the three OSes. The workflow runs on
pushes to `main` and `plan/**` that touch `prototypes/**`, and on
`workflow_dispatch`.

## Result

Linux container (dev image): golden hash `0xab693af2b3278773` for 1, 4, 7, 12 and
16 threads. Three-OS result: see the phase report once the plan branch is pushed.
