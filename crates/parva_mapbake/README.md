# parva_mapbake

The offline map baker: turns a map source (an ID raster, definitions and overrides) into the baked map artifact.

- **Layer:** tool (offline)
- **Workspace dependencies:** `parva_map`, `parva_det`

## What is in it

- `source`: the source contract and its readers (`provinces.png`, `provinces.jsonc`, `adjacency_overrides.jsonc`).
- `bake` (`bake()`, `bake_dir`): the pipeline. `borders`: border polyline extraction. `validate`: source and topology checks. `report`: diagnostics and statistics.
- Baking is deterministic: equal sources give bit-equal artifacts.

The baker is a tool, so it may use floats and wall-clock time; the values that reach the simulation (graph distances, border lengths) are integers and ship inside the artifact, which is distributed rather than regenerated on every machine. Diagnostics have `MAPBAKE_*` codes, listed in [docs/error-codes.md](../../docs/error-codes.md#map-baker-diagnostics). From the command line: `parva bake-map`.

## Working on it

```bash
cargo test -p parva_mapbake
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_mapbake --open`.
