# parva_watch

Polling file watcher for development-mode reload of shaders, UI definitions, localization files and simulation content.

- **Layer:** none (outside layers 0 to 3, closed to the simulation)
- **Workspace dependencies:** none; the crate uses `std` only

## What is in it

- A watcher that polls a set of roots on a fixed interval and reports a change once the file's length and modification time are stable for one more interval.

File times are wall-clock data, so no layer 0 to 3 crate may depend on this crate; `cargo xtask check-layers` rejects the dependency. `parva_gfx` and `parva_ui` never call the watcher: they expose pure reload functions and the layer 4 crates (`parva_app`, `parva_cli`) connect them. The crate carries its own `clippy.toml`: wall-clock time is legitimate here, hash-ordered collections stay banned.

## Working on it

```bash
cargo test -p parva_watch
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_watch --open`.
