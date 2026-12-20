# parva_app

The client application loop: the `App` builder and the `GameModule` trait that tie platform, host, rendering and UI together.

- **Layer:** 4, assembly
- **Workspace dependencies:** `parva_platform`, `parva_gfx`, `parva_text`, `parva_ui`, `parva_map_render`, `parva_host`, `parva_map`, `parva_sim`, `parva_det`

## What is in it

- `App` runs the loop in a window (`App::run`) or offscreen (`App::run_offscreen`), the latter for smoke runs and tests on machines without a display.
- A game is a `GameModule`: it builds its panels, feeds them from the newest published snapshot and turns clicks into commands.
- The simulation is reached only through `HostHandle`: snapshots to read and `submit` to change. Nothing here can write the world.
- Each frame is one render pass: the map, then the UI and an optional `Overlay`. GPU timestamps give the frame's GPU time; `FrameTimes` splits the CPU time into work and the `acquire` wait.
- An overlay is its own failure domain: a panic or error in it switches it off and the game goes on.

The reference use is `games/sandbox/src/client`.

Presentation code may use floats and the clock; none of it reaches the simulation.

## Working on it

```bash
cargo test -p parva_app
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_app --open`.
