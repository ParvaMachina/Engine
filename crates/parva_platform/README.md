# parva_platform

The window, input events and IME behind a thin `winit` wrapper.

- **Layer:** presentation
- **Workspace dependencies:** no other workspace crate

## What is in it

- `run` opens the window and drives a `Handler`.
- `InputEvent` is the engine's own input type; `InputTranslator` converts `winit` events and is the only place that knows both vocabularies.
- Positions and sizes are physical pixels; the scale factor travels with the window.
- `Window` implements the raw window and display handle traits, so the renderer creates its surface without naming `winit`.
- Text from an input method arrives as `InputEvent::Ime`.

`winit` is used only in this crate. The event loop and window need a display, so no container test opens one; the event translation is covered by `tests/input.rs`.

Presentation code may use floats and the clock; none of it reaches the simulation.

## Working on it

```bash
cargo test -p parva_platform
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_platform --open`.
