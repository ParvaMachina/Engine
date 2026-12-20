# parva_content

The content pipeline: layered virtual file system, JSONC parsing, schema generation and validation, and resolution of string ids to indices.

- **Layer:** 2, data
- **Workspace dependencies:** `parva_det`, `parva_sim`, `parva_rules`

## What is in it

- Turns layers of JSONC files (a base and any number of mods) into an immutable, validated `ContentDb`, or into a list of precise diagnostics. It never produces a half-valid database.
- Each kind of definition is a Rust type deriving `serde::Deserialize` and `schemars::JsonSchema`, registered with `KindRegistry::register`. The JSON Schema is generated from the type.
- `ContentCompiler` builds the database from the kinds and the rule `Schema` of `parva_rules`; `build_cached` reuses a build cache.
- Field types of `types` mark references, expressions, effect lists and text keys.
- Diagnostics have stable `content.*` codes, `file:line:column` and a suggested fix.

The layer reader cannot escape its root and every input has a ceiling (`Limits`). Hot reload and localisation tables are not part of this crate yet. Using it: [docs/extending.md](../../docs/extending.md#add-a-content-kind).

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

## Working on it

```bash
cargo test -p parva_content
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_content --open`.
