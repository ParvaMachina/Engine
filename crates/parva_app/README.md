# parva_app

The client application loop: the `App` builder and the `GameModule` trait that tie platform, host, rendering and UI together.

- **Layer:** 4, assembly
- **Workspace dependencies:** `parva_platform`, `parva_gfx`, `parva_text`, `parva_ui`, `parva_map_render`, `parva_host`, `parva_map`, `parva_sim`, `parva_det`, `parva_content`, `parva_rules`, `parva_l10n`, `parva_watch`

## What is in it

- `App` runs the loop in a window (`App::run`) or offscreen (`App::run_offscreen`), the latter for smoke runs and tests on machines without a display.
- A game is a `GameModule`: it builds its panels, feeds them from the newest published snapshot and turns clicks into commands.
- The simulation is reached only through `HostHandle`: snapshots to read and `submit` to change. Nothing here can write the world.
- `AppConfig::surface_size` draws a windowed run into a fixed number of pixels at interface scale 1, whatever the display, for measurements; macOS stretches that surface over the window and pointer positions are mapped into it, elsewhere the window is created at that size in physical pixels. `FrameCx::window` says what window and display the frames are on.
- `AppConfig::ui_font_family` sets the interface in a font family of the game (installed, or registered by the module in `build`); without it, or when no font has the name, the system UI font is used. The developer tools keep their own font.
- Each frame is one render pass: the map, then the UI and an optional `Overlay`. GPU timestamps give the frame's GPU time; `FrameTimes` splits the CPU time into work and the `acquire` wait.
- An overlay is its own failure domain: a panic or error in it switches it off and the game goes on.

The reference use is `games/sandbox/src/client`.

## The UI content pipeline

UI definitions are content: they layer, patch, take namespaces and extend templates like the rest of a game's content, and a mod can restyle or extend a panel without touching code. `parva_app` joins `parva_content`, `parva_rules`, `parva_l10n`, `parva_watch` and `parva_ui` (ADR-014, ADR-015, ADR-017):

| Module | What it does |
|---|---|
| `ui_content` | `UiContentCompiler` builds the layers of UI content (`<layer>/ui/*.jsonc`) into one definition for `Ui::reload_definition`; `UiPipeline` loads it, reloads it (a failure keeps the old tree), feeds it every frame and drives the development reload |
| `ui_bind` | binding expressions in the rule language (`ui_binding`), their read sets taken from the compiler, `ExprResolver` (a `BindingResolver`), the `ui` table of client state (`UiState`) |
| `l10n` | `FtlLayers` reads FTL files in layer order into `parva_l10n::Localization`, within ceilings |
| `dev_reload` | `DevWatch` and `ShaderReload` over `parva_watch`; development mode only |

Content kinds: `ui_screen` (a `parva_ui` `NodeDef`; the id is the screen name), `ui_style` (a style class), `ui_theme` (colour tokens; all merge) and `ui_binding` (`{"expr": "province.development > 10"}`). A layer's `layer.jsonc` manifest (`{"namespace": "m"}`) sits at the root of its UI directory. A content layer may carry its interface in `ui/`: the content loader skips that directory. The schemas come from `parva_ui`'s own types, so a content file and the runtime definition cannot drift; `UiContentCompiler::schema_json` exports them for editors.

Translations: `<layer>/l10n/<locale>/**/*.ftl` or `<layer>/l10n/<locale>.ftl`, base layer first.

- **Failure.** A definition that does not compile or that `parva_ui` rejects comes back as `UiDiagnostic`s with `file:line:column` and a stable code (`content.*` and `rules.*` from the content pipeline; `ui.definition`, `ui.binding`, `ui.missing_text_key` from here), and the old tree stays. Translations that cannot be read leave the old messages; FTL syntax errors skip the broken message and load the rest.
- **Untrusted input.** A mod's UI definitions and FTL files are read through the content pipeline's file abstraction (no paths outside the layer, no links) under ceilings: `ui_limits()` bounds what is read (`parva_ui::MAX_DEF_FILE_BYTES` per file, bounded files, totals and definitions); the one definition the layers are assembled into may be at most `MAX_DEF_FILE_BYTES` too, and `parva_ui`'s own node, depth, object and error ceilings apply to it; for FTL `MAX_FTL_FILE_BYTES`, `MAX_FTL_FILES`, `MAX_FTL_TOTAL_BYTES`, `MAX_FTL_DEPTH`.
- **Development reload.** `UiPipeline::start_watching` and `App::with_shader_reload` watch files only in development mode with `dev.hot_reload` set; in release mode asking for a watcher is refused and no thread starts. A reload never touches the simulation: nothing goes to the command log and the world hash cannot move. The client loop reloads the map's shaders and the UI's own quad shader (`UiRenderer::reload_shader`); a shader that does not compile is refused and the old one keeps drawing.
- **Module side.** The pipeline lives in the game's `GameModule`: `reload_ui` in `build`, `frame` in `update` (it drains the definition's events every frame), `poll_dev` once per frame in development.

Presentation code may use floats and the clock; none of it reaches the simulation.

## Working on it

```bash
cargo test -p parva_app
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_app --open`.
