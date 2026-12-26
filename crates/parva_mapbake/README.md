# parva_mapbake

The offline map baker: turns a map source (an ID raster, definitions and overrides) into the baked map artifact.

- **Layer:** tool (offline)
- **Workspace dependencies:** `parva_map`, `parva_det`

## What is in it

- `source`: the source contract and its readers (`provinces.png`, `provinces.jsonc`, `adjacency_overrides.jsonc`, optional `geography.jsonc`).
- `bake` (`bake()`, `bake_dir`): the pipeline. `borders`: border polyline extraction. `geography`: the region tree, terrain, typed edges, features and georeference block. `validate`: source and topology checks. `report`: diagnostics and statistics.
- `synth` (`synth_source(provinces, seed)`): a synthetic map source of `MIN_PROVINCES` (1) to `MAX_PROVINCES` (65535) provinces, with water, impassable provinces, terrain and a two level region tree, for stress and scale tests. It is integer only and goes through the same `bake`.
- Baking is deterministic: equal sources give bit-equal artifacts. The baker writes artifact format version 2.

## Geography (`geography.jsonc`)

Optional. Everything is written by key; the baker assigns ids in key order, so the order inside the file does not matter. Lists: `regions` (`key`, optional `parent`), `provinces` (`province` with its leaf `region` and `terrain`), `terrains` and `edge_kinds` (`key` and integer `attrs`), `edges` (a link given an edge kind), `features` (`river`, `strait` or `pass`, made of provinces and links) and `georef` (integer micro-degree origin and pixel size plus a projection label).

- A source without `geography.jsonc` bakes one root region `world` holding every province, which is what a version 1 artifact reads as.
- When `regions` is declared, every province must name exactly one leaf region, or the bake fails with `MAPBAKE_PROVINCE_WITHOUT_REGION`. A region tree with a cycle fails with `MAPBAKE_REGION_CYCLE`.
- Typed edges and feature edges must be links of the baked graph (borders or overrides): `MAPBAKE_EDGE_NOT_LINKED`.
- Terrain and edge-kind attributes are integers; the engine gives no key a meaning.

The baker is a tool, so it may use floats and wall-clock time; the values that reach the simulation (graph distances, border lengths) are integers and ship inside the artifact, which is distributed rather than regenerated on every machine. Diagnostics have `MAPBAKE_*` codes, listed in [docs/error-codes.md](../../docs/error-codes.md#map-baker-diagnostics). From the command line: `parva bake-map`, and `parva gen-map` for synthetic maps.

## Working on it

```bash
cargo test -p parva_mapbake
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_mapbake --open`.
