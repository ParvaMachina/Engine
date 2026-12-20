# parva_map

The baked map reader: province graph, pathfinding, wrap-aware coordinates and the CPU picking raster.

- **Layer:** 1, core
- **Workspace dependencies:** `parva_det`

## What is in it

- `format`: the artifact container and its reader and writer (`BakedMap`).
- `graph`: provinces and the compressed-sparse-row province graph (`MapGraph`).
- `path`: deterministic shortest paths and travel time.
- `coord`: wrap-aware map coordinates (`MapSize`, `MapPos`).
- `raster`: the province id raster and CPU picking (`IdRaster`).
- `border`: baked border polylines for rendering.

The crate never sees a float: distances are `Fx` and every route is decided with integer arithmetic. Artifacts are produced offline by [`parva_mapbake`](../parva_mapbake).

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

## Working on it

```bash
cargo test -p parva_map
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_map --open`.
