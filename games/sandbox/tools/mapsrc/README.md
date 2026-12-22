# sandbox_mapsrc

Curation tool for the Sandbox Realm map (ADR-020, ADR-022). It turns Natural Earth admin-1
boundaries into the map source contract of `parva_mapbake` and bakes the committed artifact.

The tool belongs to the game, not to the engine: it is a standalone package with its own
`[workspace]` and `Cargo.lock`, outside the root workspace, so its GIS-side dependencies never
enter the engine's dependency tree. It links `parva_mapbake` by path.

## Raw data

The raw data is **not** committed (`/games/sandbox/map/raw/` is git-ignored). Download it once:

| | |
|---|---|
| Dataset | Natural Earth 1:10m Cultural Vectors, Admin 1 - States, Provinces (version 5.1.1, public domain) |
| URL | <https://naciscdn.org/naturalearth/10m/cultural/ne_10m_admin_1_states_provinces.zip> |
| SHA-256 (zip) | `efc59726337323058f9446210adc96673179cd344e053666ee3d28cb58ba2b05` |

Put the zip in `games/sandbox/map/raw/` and extract it next to itself, so that
`games/sandbox/map/raw/ne_10m_admin_1_states_provinces/ne_10m_admin_1_states_provinces.{shp,dbf}`
exist. The tool pins the SHA-256 of the archive (checked when it is present) and of the extracted
`.shp` and `.dbf` (always checked); a mismatch stops it before any byte is used.

## Commands

Run them in the development container (`tools/dev/run.sh`, network off). After a dependency change
run `tools/dev/run.sh fetch --manifest-path games/sandbox/tools/mapsrc/Cargo.toml` first.

```sh
M=games/sandbox/tools/mapsrc/Cargo.toml
tools/dev/run.sh cargo run --release --manifest-path $M -- generate --raw games/sandbox/map/raw --map games/sandbox/map
tools/dev/run.sh cargo run --release --manifest-path $M -- bake --map games/sandbox/map
tools/dev/run.sh cargo run --release --manifest-path $M -- check --raw games/sandbox/map/raw --map games/sandbox/map
```

- `generate` reads the raw data and writes `map/source/{provinces.png,provinces.jsonc,adjacency_overrides.jsonc}`.
- `bake` bakes `map/source` into `map/baked/sandbox.pmap` and prints the baker report.
  `map/source/geography.jsonc` (regions, terrain, typed links) is written by hand; `generate` leaves
  it alone and `check` bakes the copy on disk.
- `check` regenerates the source and the artifact in a scratch directory and compares all four files
  with the ones on disk byte for byte (no `git`, no network). It also fails when the province count
  leaves 300..=1000 or `provinces.png` plus `sandbox.pmap` reach 8,000,000 bytes. Exit code 0 means
  the committed files are exactly what the tool produces.

Exit codes: `0` success, `1` a check or a step failed, `2` usage error.

## What the map is

A 1952 x 1720 window on western and central Europe (10.5 W to 24 E, 35 N to 56.5 N), a plate carree
projection with the standard parallel at 45 N, 80 pixels per degree of latitude.

- Land of the countries listed in `DETAILED` (`src/curate.rs`) is one province per admin-1 unit;
  land of every other country in the window is one coarse province per country.
- Water is split into sea provinces by a geodesic Voronoi partition around a jittered grid of seeds;
  enclosed water becomes lake provinces. Specks (tiny water gaps, islets, detached scraps below
  150 pixels) are absorbed by their dominant neighbour.
- A 4-pixel strip on the east edge is the impassable `map_edge` province: the baker wraps the map
  horizontally, and the strip keeps the east edge of the window from touching the west edge.
- `adjacency_overrides.jsonc` lists the land links across narrow straits (`STRAITS` in
  `src/curate.rs`); generation fails if one of them names a province that is not on the map.

Keys are `<iso3>_<slug of the admin-1 name>` (for example `ita_messina`), `<iso3>` for a coarse
country, `sea_<row>_<column>`, `lake_<n>` and `map_edge`. Ids are assigned land, water, impassable,
sorted by key, so they are stable for a given configuration.

Natural Earth's `name` field has errors (two provinces sharing a name). When keys clash, the clashing
provinces are keyed by their English name, then by name plus ISO 3166-2 code (for example
`hun_veszprem_hu_vm`), and only as a last resort by the digits of the Natural Earth code. `generate`
prints a `note:` line for every key that had to move.

The baker reports a `MAPBAKE_MULTI_COMPONENT` warning for provinces made of separate regions
(island groups, exclaves such as East Tyrol). They are real geography, not errors.

## Geography

`map/source/geography.jsonc` puts every province into a region (a macro region per group of
countries, `waters` for everything that is not land), gives land provinces a terrain (`plains`,
`hills`, `mountains`) and types some links (`river`, `pass`, `ridge`, `strait`). The game reads the
`march_permille` attribute as the cost factor of a march and never crosses a `ridge`. It does not
add or remove a province or a link, so province keys and ids are those of the previous bake.

## Determinism

Everything is integer or plain IEEE `f64` arithmetic in a fixed order (no libm calls, no hash maps,
no threads), the PNG encoder is pinned by `Cargo.lock`, and ties are broken by the lowest label.
The same raw data and the same tool give the same bytes on every machine, which is what `check`
verifies. The simulation never reads the raw data or runs this tool: it reads the committed
`map/baked/sandbox.pmap`, so golden hashes on every OS do not depend on baking.
