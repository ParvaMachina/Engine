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
- **Namespaces.** A layer's `layer.jsonc` (`{ "namespace": "my_mod" }`) makes the ids it adds `my_mod:id`, so mods cannot collide. A layer without a manifest, such as the base, keeps bare ids, and so does its content fingerprint. A bare reference resolves in the namespace of the definition that holds it, then among the bare ids.
- **Templates.** `op: "template"` defines an abstract definition that never enters the database; `add` and `replace` name one with `"extends"` and their `data` is a patch over it (single inheritance, no cycles, at most `Limits::max_template_depth` templates deep).
- **Conflict report.** `ContentDb::conflict_report()` groups the places where a layer overrode another by definition, layer pair and reason, with `file:line:column` on both sides, as text or JSON.
- **Self-describing schemas.** `KindRegistry::describe` lists the fields of a kind with type, whether required, description, the role the loader gives them and allowed values; `undocumented_fields` finds the ones without a description.
- **Text keys.** `ContentDb::text_key_names` feeds `parva_l10n::check`; `ContentCompiler::with_text_key_check` turns a missing key into a `content.missing_text_key` warning.
- **Swapping.** `LiveContent` holds the database in use and prepares the next one (`prepare`, `commit`, `rebuild`); a build that fails changes nothing, and earlier databases stay findable by fingerprint. `ContentBundle` captures the sources of a build (`encode`/`decode`, canonical bytes) for a replay to embed and `ContentCompiler::build_bundle` rebuilds them.

The layer reader cannot escape its root and every input has a ceiling (`Limits`). Hot reload itself (file watching, the tick-boundary swap) and the localisation tables are not part of this crate. Using it: [docs/extending.md](../../docs/extending.md#add-a-content-kind).

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

## Working on it

```bash
cargo test -p parva_content
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_content --open`.
