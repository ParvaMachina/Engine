# parva_watch

Polling file watcher for development-mode reload of shaders, UI definitions, localization files and simulation content.

- **Layer:** none (outside layers 0 to 3, closed to the simulation)
- **Workspace dependencies:** none; the crate uses `std` only

## What is in it

- `Poller`: walks a set of roots (files or directories) and reports `Created`, `Modified`, `Removed`, `RootMissing` and `Unreadable` changes. A file is reported once its length and modification time are the same on two consecutive passes. The first pass only records the starting state; symbolic links are not followed.
- `Poller::poll` does one pass on the calling thread (no clock involved, so tests set modification times by hand). `Poller::spawn` runs the passes on a background thread and returns a `Watcher`; its channel holds one batch, and changes the consumer has not taken yet merge into the next batch instead of piling up or getting lost. Dropping the `Watcher` stops the thread.
- Cost: one `stat` per file per pass. A pass over 1,000 files takes a few milliseconds, far below the suggested 250 ms interval.

File times are wall-clock data, so no layer 0 to 3 crate may depend on this crate; `cargo xtask check-layers` rejects the dependency. `parva_gfx` and `parva_ui` never call the watcher: they expose pure reload functions and the layer 4 crates (`parva_app`, `parva_cli`) connect them. The crate carries its own `clippy.toml`: wall-clock time is legitimate here, hash-ordered collections stay banned.

## Working on it

```bash
cargo test -p parva_watch
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_watch --open`.
