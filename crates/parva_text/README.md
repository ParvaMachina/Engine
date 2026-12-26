# parva_text

Font loading, text shaping and layout, and the glyph atlas.

- **Layer:** presentation
- **Workspace dependencies:** `parva_gfx`

## What is in it

- `FontSystem` discovers system fonts and registers the game's own.
- `TextSystem::set_ui_family` chooses the family of the interface; a name no font has leaves the system UI font, with a warning.
- `TextSystem` shapes text (`TextStyle` in, `ShapedText` out) through a cache of shaped layouts; sizes are physical pixels.
- `RichText` is text with several styles (colour, weight, italic, underline, links) and inline boxes (icons). `TextSystem::shape_rich` breaks lines across the style changes and reports where each link, underline and inline box ended up (`ShapedText::link_rects`, `underlines`, `inline_boxes`); `color_layers` splits the runs by colour for the atlas, which draws one colour at a time. The crate does not read markup: the UI turns translator tags into spans.
- `FontSystem::without_system_fonts` / `TextSystem::without_system_fonts` see only registered fonts, so shaping does not depend on the machine (visual tests, packaged games).
- `GlyphAtlas` rasterises glyphs into an R8 texture of a `parva_gfx::Resources` registry and queues them as glyph quads in a `DrawList`. `GlyphAtlas::smooth` and `draw_glyph` set single glyphs that are scaled and turned (`GlyphPose`), which map labels use.

Built on `parley` and `swash`; `parley` is re-exported for features this crate does not wrap. Font fallback is the default of `fontique`. On Linux the build needs `pkg-config` and the fontconfig development files (see [CONTRIBUTING.md](../../CONTRIBUTING.md)). Not here yet: an MSDF atlas (scaled glyphs come from the coverage atlas) and an explicit fallback chain.

Presentation code may use floats and the clock; none of it reaches the simulation.

## Working on it

```bash
cargo test -p parva_text
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_text --open`.
