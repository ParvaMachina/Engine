# parva_det

Deterministic foundation of the engine: the pieces that make the simulation bit-identical across operating systems, CPU architectures and thread counts.

- **Layer:** 0, foundation
- **Workspace dependencies:** no other workspace crate

## What is in it

- `Fx`: decimal fixed-point number (`i64`, scale 10^4), saturating, truncating toward zero.
- `rng`: stateless counter-based random numbers, `(seed, stream, counter) -> u64`, plus streams keyed by `(tick, system, entity, purpose)` and a weighted choice (`weighted_index`).
- `collections`: sorted collections with a reproducible iteration order.
- `StableHasher`: platform-independent 64-bit hash (XXH64, little endian, seed 0).
- `CanonWriter`: the canonical little-endian byte writer, the only sanctioned way to turn state into bytes for hashing or saving.

The crate is `no_std` with `alloc`, depends on nothing in the workspace and contains no `unsafe` and no floating point. `tests/vectors.rs` holds golden reference vectors; changing one breaks every save and replay, so it needs a deliberate decision.

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

## Working on it

```bash
cargo test -p parva_det
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_det --open`.
