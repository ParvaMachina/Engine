# parva_save

Save container, replay and command-log formats, and the JSON dump.

- **Layer:** 2, data
- **Workspace dependencies:** `parva_det`, `parva_sim`

## What is in it

- `encode_snapshot` and `encode_sim` write a save; `write_save_file` puts it on disk atomically (temporary file, flush, rename).
- `load_save` and `load_save_file` read one back, verifying every length, checksum, id range and allocator invariant, and refusing the whole file on any failure (`Limits` holds the ceilings).
- `read_save_header` reads the header alone.
- `Replay` and `verify_replay` record and re-run a command log against the recorded tick hashes.
- `dump_json` renders a save or replay as JSON (the engine behind `parva save-dump`).

A save is a sectioned, versioned container with one section per table column, compressed (zstd or lz4) and checksummed. Derived data is never saved. Tables are rebuilt through `Table::restore` and registered in a `TableRegistry`.

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

## Working on it

```bash
cargo test -p parva_save
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_save --open`.
