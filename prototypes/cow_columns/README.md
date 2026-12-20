# P1 — chunked copy-on-write columns

Throwaway prototype (plan M0, phase 02). It measures what ADR-008 assumes:
chunked copy-on-write (CoW) columns against a plain `Vec` and a double buffer.
Nothing here moves into `crates/`.

## What is compared

| name            | write                         | snapshot                  | state hash                         |
|-----------------|-------------------------------|---------------------------|------------------------------------|
| `vec`           | in place                      | full clone                | rehashes every leaf                |
| `double_buffer` | into `back`, swap + sparse sync at `end_tick` | clones `front` | rehashes every leaf        |
| `cow`           | `Arc<[u64]>` chunks, copy on first write to a shared chunk | clones the chunk pointers | leaf cache, only written chunks are rehashed |

The two baselines have no dirty tracking, so the hash column compares an
incremental design against a full rehash. A `Vec` that tracked dirty blocks
would close most of that gap; the hash win belongs to incremental hashing, not
to CoW itself.

All implementations hash identically: leaves of `chunk_rows` rows, leaf =
`hash_bytes` of the little-endian cells, root = `hash_bytes` of the canonical
`(len, chunk_rows, leaves...)`. The world hash is the hash of all column roots.

## World and workloads

- static table: 10,000 rows x 64 columns, 4 columns x 1% of rows edited every 16th tick;
- dynamic table: 200,000 rows x 24 columns, every column written for the selected rows;
- `p10`: a contiguous 10% block of rows (the block moves each tick);
- `p10_scattered`: every 10th row (touches every chunk) — extra, not in the plan, but it is the worst case for CoW;
- `p100`: every row.

Each tick: write, take a snapshot (the previous snapshot stays alive until the
new one exists, like a renderer or a save job holding it), compute the state
hash. Cells are `u64`; the new value is a pure function of the old one, so the
result does not depend on read semantics.

## Run

```sh
tools/dev/run.sh cargo test --manifest-path prototypes/cow_columns/Cargo.toml
tools/dev/run.sh cargo run --release --manifest-path prototypes/cow_columns/Cargo.toml -- \
    --ticks 365 --out /work/prototypes/cow_columns/results.json
```

Options: `--ticks N` (365), `--seed S` (fixed default, decimal or `0x` hex),
`--out PATH` (`results.json`), `--chunks 256,1024,4096`, `--reps N` (5),
`--warmup N` (30 ticks, discarded), `--small` (scaled-down world). The process
exits non-zero if the implementations disagree on the final state hash.

## How the numbers are made

- Per (chunk size, workload) each implementation first runs once for `--warmup`
  ticks (discarded), then `--reps` timed repetitions. The order of the three
  implementations rotates every repetition.
- A run's headline value is the **p50 of its per-tick samples**, not the mean:
  one stall (a single 380 ms tick was seen) moves a mean by 2x and flipped the
  sign of an overhead in the first version of this prototype.
- Overheads are **paired per repetition** (cow against `vec` from the same
  repetition); `results.json` and the table give the median and the min..max
  over the repetitions. Totals, means, p99 and max stay in `runs[]`.

`results.json`: `runs[]` (one per chunk x workload x implementation x repetition:
`tick_ns`, `snapshot_ns`, `hash_ns` as total/mean/p50/p99/max, `cycle_p50_ns`,
`final_state_hash`, leaf counts, `hash_ns_per_rehashed_leaf`, `base_bytes`,
`peak_bytes`) and `summary[]` (per chunk x workload: `cow_overhead_vs_vec_bp` and
`cow_overhead_vs_double_buffer_bp` for tick/snapshot/hash/cycle/peak as
`{median,min,max}` in basis points, 10000 = +100%, plus per-implementation p50
medians).

## Result (365 ticks, 5 repetitions, Docker on a Mac)

CoW against `vec`, **median [min..max over 5 paired repetitions]**, full table in
`results.json`. "cycle" = tick + snapshot + hash of one tick.

| chunk | workload        | tick (write)      | snapshot | hash      | cycle           | peak memory |
|-------|-----------------|-------------------|----------|-----------|-----------------|-------------|
| 256   | `p10`           | +200% [+184..+201] | -99%    | -87%      | -89% [-90..-89] | -62%        |
| 256   | `p10_scattered` | +162% [+148..+228] | -98%    | -12%      | -54% [-60..-52] | -36%        |
| 256   | `p100`          | +107% [+101..+112] | -99%    | -12%      | -42% [-43..-42] | -36%        |
| 1024  | `p10`           | +161% [+152..+168] | -100%   | -89%      | -91% [-92..-90] | -63%        |
| 1024  | `p10_scattered` | +151% [+101..+172] | -99%    | -11%      | -63% [-64..-61] | -37%        |
| 1024  | `p100`          | +91% [+90..+96]    | -99%    | -12%      | -45% [-47..-43] | -37%        |
| 4096  | `p10`           | +122% [+120..+133] | -100%   | -88%      | -92%            | -63%        |
| 4096  | `p10_scattered` | +222% [+192..+228] | -100%   | -11%      | -61% [-62..-60] | -37%        |
| 4096  | `p100`          | +107% [+99..+112]  | -100%   | -12%      | -46% [-48..-43] | -37%        |

CoW against the double buffer (tick only): `p10` +46..+97%, `p100` +29..+40%,
`p10_scattered` -44..-54% (the sparse-sync double buffer is slow on strided writes).

Reproducibility: a separate invocation (`--reps 3 --chunks 1024`) gave
`p10` +165%, `p10_scattered` +138%, `p100` +90%, inside or next to the ranges above;
no overhead changed sign between invocations. The earlier numbers of this README
(single-run means, e.g. +107% / +88% / +49% at chunk 1024) are superseded: means
of 365 samples were dominated by rare stalls, and they understate the write
overhead (p50 of `vec` is lower than its mean).

## Caveats

- Absolute numbers come from Docker on a Mac (Linux VM), not the target hardware,
  and other containers may run at the same time. Scattered workloads vary most
  (chunk 1024: +101..+172% across repetitions); use ranges, not point values.
- Peak memory is live heap bytes from a counting allocator and includes the
  snapshot that is held while the next one is taken.
- The tick time of `vec` and `double_buffer` excludes the snapshot, which they
  pay in the snapshot column. The harness makes every snapshot outlive the tick
  (save, undo, renderer on another thread), so the double buffer's snapshot is
  a full clone of `front` (~8 ms, 166 MiB peak). If the double buffer's reader
  only looked at `front` during the next tick, the snapshot would cost nothing
  and the peak would be 2x the world; this prototype does not measure that use,
  so the CoW vs double buffer snapshot and memory columns are for the
  "snapshot survives `end_tick`" case only.
- CoW's write overhead comes from copying every written chunk once because the
  held snapshot still shares it. Without a held snapshot CoW writes in place.
- `hash_ns_per_rehashed_leaf` includes the root hash over all leaves, which is why
  it is higher for CoW on `p10` (few leaves rehashed, same root cost).
- Only `u64` cells and one write pass per cell and tick; no reads from other columns.
