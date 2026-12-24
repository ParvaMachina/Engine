# Map data attribution

The Sandbox Realm map (`source/` and `baked/`) is derived from **Natural Earth**, 1:10m Cultural
Vectors, *Admin 1 - States, Provinces* (version 5.1.1).

- Publisher: Natural Earth, <https://www.naturalearthdata.com/>
- Download: <https://naciscdn.org/naturalearth/10m/cultural/ne_10m_admin_1_states_provinces.zip>
- Archive SHA-256: `efc59726337323058f9446210adc96673179cd344e053666ee3d28cb58ba2b05`
- Licence: public domain. Natural Earth makes no copyright claim; no permission or attribution is
  required. The credit is given anyway, with thanks to the Natural Earth contributors.

## What was done to it

`games/sandbox/tools/mapsrc` projects the admin-1 polygons (plate carree, standard parallel 45 N),
rasterises them into a province id raster, drops specks, merges every country outside the detailed
list into one coarse province, fills the water with a generated sea partition and lake provinces, and
bakes the result with `parva_mapbake`. Province boundaries and names are therefore a simplified,
generalised rendering of the source and are **not** authoritative; the map is a game map, and its
borders carry no political meaning.

The raw download is not committed; see `games/sandbox/tools/mapsrc/README.md` for how to fetch and
verify it.

`source/geography.jsonc` (regions, terrain and typed links) is not derived from Natural Earth: it
was written for this game.
