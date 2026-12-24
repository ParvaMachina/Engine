# parva_table_derive

`#[derive(Table)]` procedural macro: turns a row struct into a column table.

- **Layer:** 0, foundation
- **Workspace dependencies:** no other workspace crate

## What is in it

- Generates a typed generational id, the column table (one chunked copy-on-write column per field, an arena, and a reverse index per `#[relation]` field) and the `Table` and `Reflect` implementations.
- Struct attribute `#[table(name = "...", id = Ident, table = Ident, kind = Static | Dynamic | Pair)]`; only `name` is required. `kind = Pair` takes `key = (a, b)`, optionally `symmetric`.
- Field attributes: `#[relation]`, `#[save(skip)]`, `#[derived]`, `#[history(len = N, every = "daily" | "monthly" | "yearly")]`.
- Fields of type `usize`, `isize`, `f32` or `f64` are rejected at compile time.

The generated code refers to `parva_sim`, so use the derive through `parva_sim` (it re-exports it). See [docs/extending.md](../../docs/extending.md#add-a-table).

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

## Working on it

```bash
cargo test -p parva_table_derive
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_table_derive --open`.
