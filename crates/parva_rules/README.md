# parva_rules

The rule engine: an expression language, an effect IR, modifier stacking, derived attributes, a reactive cache and explain trees.

- **Layer:** 1, core
- **Workspace dependencies:** `parva_det`, `parva_sim`

## What is in it

- A small language that is pure, total and typed: no side effects, loops or recursion; `Fx` arithmetic saturates, division by zero is defined, and reading through a missing relation yields the type's default value.
- Names resolve against the `Reflect` metadata of the simulation tables (`Schema`): `province.owner.stability` follows the `owner` relation into the `country` table.
- Pipeline: parser, type checker, flat arena IR with constant folding and read-set inference, then `eval` or `explain`. Effects also yield a write set.
- `modifier` stacks contributions into a `Breakdown` that names the source of every item. `ModifierSet::total_in` and `total_stacked` give the total alone, without building the breakdown, for systems that need the number and not the reasons. Flat amounts are added to the base, all increases are summed into one factor, multipliers apply one after another, and the caps declared for the key clamp the result. `total_with` and `breakdown_with` stack contributions the state holds (`ExtraContribution`, made from the rows of `parva_sim`'s `contribution` table) with the set's own, in one itemisation.
- `Schema` also carries the game's declarations: `Schema::writable::<Table>(&[..])` lists the columns content may write (a program writing anything else fails to compile with `rules.not_writable`) and `Schema::modifier_key(..)` declares modifier keys with their caps. A schema that declares no writable columns keeps the permissive rule (any canonical, non-derived column).
- `derived` computes derived columns (attributes): a base expression plus an optional modifier key, ordered by dependency, cycles rejected. `AttributeSystem::explain` shows base, contributions and stacking.
- `cache` holds a reactive `RuleCache`: results are keyed by the rows a rule's scopes are bound to and dropped when the host reports a column they read (or the rows of a table) changed; clock and event rules bypass it, and `set_verify` recomputes hits to catch an unreported change. `Trigger::evaluate_hoisted` computes sub-expressions that do not depend on the scanned row once per pass.
- `trace::EventTracer`, installed with `Sim::set_probe`, is told why content events fire, start and do not happen while the tick runs, so the explanation has the values the engine read; it changes no hash.
- Explanations are recomputed, never stored: `Program::explain` (both branches of an `if`, the untaken one marked), `Trigger::explain` (why it held or not; `ExplainNode::unmet` lists the conditions that failed with their values), `EffectProgram::explain` (which branch ran, what each write came from).
- `vocab` turns a schema into the rule dictionary: `vocabulary(&schema).to_markdown()`.

Input ceilings (expression length, nesting depth) live in `limits`. Compile errors carry `rules.*` codes (see [docs/error-codes.md](../../docs/error-codes.md#content-diagnostics)).

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

## Working on it

```bash
cargo test -p parva_rules
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_rules --open`.
