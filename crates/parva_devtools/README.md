# parva_devtools

Developer tools: an `egui` inspector and a system and frame profile, as an overlay of the client loop.

- **Layer:** 4, tools
- **Workspace dependencies:** `parva_app`, `parva_ui`, `parva_gfx`, `parva_platform`, `parva_host`, `parva_sim`, `parva_det`

## What is in it

- `Inspector` lists every table of the simulation through reflection; a cell edit is a proposal that the game's `EditHandler` turns into a command, so the inspector never writes the world.
- `profile` shows the host's per-system timings and the client's recent frame times.
- `EguiRenderer` draws `egui`'s meshes through `parva_gfx`; `egui-wgpu` is not used because it builds on another `wgpu` major version than the engine.

`egui` is a tool here, never the game's UI. The crate is an `Overlay` of the client loop in its own failure domain. Not here yet: the timeline and the explain viewer.

Presentation code may use floats and the clock; none of it reaches the simulation.

## Working on it

```bash
cargo test -p parva_devtools
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_devtools --open`.
