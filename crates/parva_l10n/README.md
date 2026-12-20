# parva_l10n

Localization: Fluent messages, locale fallback, locale-aware number formatting and case mapping.

- **Layer:** none (outside layers 0 to 3, closed to the simulation)
- **Workspace dependencies:** `parva_det`

## What is in it

- The wrapper around `fluent-bundle` that turns a message key and its parameters into text.
- Number formatting through `icu_decimal` (fixed decimals stay exact) and letter case through `icu_casemap`.

The simulation produces message keys and parameters only. This crate renders them, so no layer 0 to 3 crate may depend on it; `cargo xtask check-layers` rejects the dependency. Floating point is legitimate here and the crate carries its own `clippy.toml`; hash-ordered collections stay banned.

## Working on it

```bash
cargo test -p parva_l10n
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_l10n --open`.
