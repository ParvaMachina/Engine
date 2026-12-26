# parva_map_render

Map rendering: province id raster plus palette, border lines, map modes, labels and the camera.

- **Layer:** presentation
- **Workspace dependencies:** `parva_gfx`, `parva_text`, `parva_map`, `parva_det`

## What is in it

- Fill: an `R16Uint` raster of province ids and a 256 by 256 palette texture; each fragment finds its province and reads the colour from the palette.
- Map modes write the palette, never the raster: `MapRenderer::set_mode` repaints every province, `update_province` only the ones that changed.
- Borders are the baked polylines of `parva_map`, drawn as anti-aliased quads, repeated per visible wrap copy. Simplified copies give a level of detail (`FrameStats::lod_level`).
- `Camera` and picking: pan, zoom about the cursor, horizontal wrap; screen to province answers from the CPU copy of the raster.
- `MapLabels` (`MapRenderer::set_labels`): country names along a curve through each territory from afar, province names up close. It takes each country's provinces and their axes (`parva_map::region_axes`) from the caller; a name that does not fit its own ground is made smaller or left out.
- `LabelLayer`: labels placed in screen space and drawn as glyphs.
- `MapMode::Debug` colours every province by `ProvinceFacts::value`, whatever its kind (`debug_color`), to look at any per-province number.
- `export`: draws the whole map or a region at a requested size, independent of the camera and in tiles when the image is larger than one render target. Sizes above `MAX_EXPORT_SIDE` or `MAX_EXPORT_PIXELS` are an error.
- `MapRenderer::reload_shader` takes changed map and border shaders at run time.

The renderer keeps everything it needs on the CPU and rebuilds its GPU state after a device loss. Offscreen tests need a GPU adapter and skip with a message without one (`PARVA_REQUIRE_GPU=1` makes that an error). Not here yet: overlays, fog of war, a 3D surface.

Presentation code may use floats and the clock; none of it reaches the simulation.

## Working on it

```bash
cargo test -p parva_map_render
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_map_render --open`.
