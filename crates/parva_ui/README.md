# parva_ui

The retained UI layer: node tree, layout, styling, painting, input routing, the UI data layer and the first widget set.

- **Layer:** presentation
- **Workspace dependencies:** `parva_gfx`, `parva_text`, `parva_platform`

## What is in it

- `Tree` is a thin retained layer over `taffy`; `layout` runs and walks it.
- `binding` is the data layer: snapshot queries, bindings that re-run only when a column they read changed, virtual row sources and Turkish collation. It knows nothing about widgets.
- `explain` holds tooltip content and the display of a refusal (`DenialView`).
- `widgets`: label, button, panel, virtual sortable table, nested lockable tooltips, speed control. `Ui` ties them to input routing.
- `paint` records the tree into `parva_gfx`'s 2D draw list; `UiRenderer` draws it.

The crate depends on `parva_gfx`, `parva_text` and `parva_platform` only; it never sees the simulation. The application maps simulation values onto `Snapshot`, `RowSource` and `DenialView`. Not here yet: theming, clipboard, multi-line text input, accessibility, a data-driven UI definition.

Presentation code may use floats and the clock; none of it reaches the simulation.

## Working on it

```bash
cargo test -p parva_ui
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_ui --open`.
