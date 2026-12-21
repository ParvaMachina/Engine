# parva_save

Save container, replay and command-log formats, and the JSON dump.

- **Layer:** 2, data
- **Workspace dependencies:** `parva_det`, `parva_sim`

## What is in it

- `encode_snapshot` and `encode_sim` write a save; `write_save_file` puts it on disk atomically (temporary file, flush, rename).
- `load_save` and `load_save_file` read one back, verifying every length, checksum, id range and allocator invariant, and refusing the whole file on any failure (`Limits` holds the ceilings).
- `read_save_header` reads the header alone.
- `Replay` and `verify_replay` record and re-run a command log against the recorded tick hashes.
- `dump_json` renders a save or replay as JSON (the engine behind `parva save-dump`): header (with `format_version` and `save_schema`), tables (a ring is `{ "slots": [..], "head": n }`), queue, issuer marks, content id tables.

A save is a sectioned, versioned container with one section per table column, compressed (zstd for hand-made saves, lz4 for autosaves: `SaveOptions::autosave()`) and checksummed. Derived data is never saved (reverse relation indexes, a pair table's index). Tables are rebuilt through `Table::restore` and registered in a `TableRegistry`. History rings (`#[history]` columns) and pair tables are saved like any other column.

## Older saves: migration and id remapping

The container is version 2: its header carries the game's own **save schema** (`save_schema`, `1` is the first; version 1 files have no field and read as schema 1). The game says where it is and how it got there on its registry:

- `set_save_schema(n)` and `add_migration(MigrationStep { from, to, ops })`. A `MigrationOp` reshapes the raw `SaveDoc` (`AddTable`, `DropTable`, `AddColumn`, `DropColumn`, `RenameColumn`, `MapColumn`, `RemapRows`) or accepts the fingerprints of the old content (`AcceptFingerprints`).
- Loading a save of an older schema reads it raw, checks its hash against the header **before** touching it, runs the chain of steps (`NoMigrationPath` when there is none, `UnsupportedVersion` for a newer schema, section or container), and then restores it the ordinary, strict way: a column the steps forgot or left behind is an error, never skipped or defaulted.
- `LoadedSave::migration` is a `MigrationReport`: every change by name and the Merkle root of every column before and after (`unlisted_changes()` is empty when no column outside the manifest moved). The migrated world has a new hash by design; the game pins it in a test.
- `declare_content_ref(table, column, kind)` and `set_content_ids(kind, ids, aliases)` make a `u32` column a reference into a content kind's id table. Saves carry that table (`content_ids/<kind>`); a load rewrites the indices to the ids the content has now, and refuses an id a live row uses that is gone (`MissingContentId`), also in the `def` column of the engine's event tables.

- Queued events are not rewritten by the table remapping, but the game can say what is inside them. `TableRegistry::declare_event_payloads(sim.event_handlers())` reads the payload layouts the event kinds declared (`EventHandler::with_payload`) and the row columns of the engine tables (`event_history.scope`, `pending_choice.scope`): when a load reorders rows (`RemapRows`), changes content ids or accepts a content or map fingerprint that differs, the content and row references in a declared payload and order key, and in those columns, are rewritten by themselves (no step to write; `MapEvents` for a kind still wins), and the content kinds a layout names are declared (give their ids with `set_content_ids`). A kind that declared a layout without references is plain. A queued event of a kind that declared **nothing** (opaque) and is neither declared plain (`declare_plain_events`) nor rewritten by a step (`MapEvents`, with an `EventMapContext` that says where rows and content ids went) refuses the load, as does the engine's internal-command event (`EventKind::INTERNAL_COMMAND`) while rows or content ids move (`declare_plain_events` ignores that kind: only a `MapEvents` lets it through). `EventMapContext::row` maps only tables the game registered and `EventMapContext::content` only kinds the game declared (`declare_content_ref`, `declare_content_kind`, or a layout); any other name is an error. The save does not record which table an event was scoped to: a content update that moves an event to another scope table is a migration of the game's own. A save without the id table of a declared kind is refused when a step accepted that the content fingerprint differs, unless the step gives the old ids (`ProvideContentIds`). Remapping on changed content therefore needs the caller to accept the fingerprint change (`AcceptFingerprints`, or no content fingerprint in `Expect`).

`SaveDoc` / `read_doc` expose the raw document (tables, columns, cells as `CellValue`s, queue, id tables) and its world hash, computed with the formula `World::hash` uses.

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

## Working on it

```bash
cargo test -p parva_save
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_save --open`.
