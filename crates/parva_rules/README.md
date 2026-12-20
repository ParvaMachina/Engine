# parva_rules

The rule engine: an expression language, an effect IR, modifier aggregation and explain trees.

- **Layer:** 1, core
- **Workspace dependencies:** `parva_det`, `parva_sim`

## What is in it

- A small language that is pure, total and typed: no side effects, loops or recursion; `Fx` arithmetic saturates, division by zero is defined, and reading through a missing relation yields the type's default value.
- Names resolve against the `Reflect` metadata of the simulation tables (`Schema`): `province.owner.stability` follows the `owner` relation into the `country` table.
- Pipeline: parser, type checker, flat arena IR with constant folding and read-set inference, then `eval` or `explain`. Effects also yield a write set.
- `modifier` aggregates contributions into a `Breakdown` that names the source of every item; `Program::explain` records the value of every sub-expression.

Input ceilings (expression length, nesting depth) live in `limits`. Compile errors carry `rules.*` codes (see [docs/error-codes.md](../../docs/error-codes.md#content-diagnostics)).

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

## Working on it

```bash
cargo test -p parva_rules
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_rules --open`.
