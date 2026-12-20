# P4 — rule compiler prototype

Throwaway prototype (plan M0, ADR-016). Question it answers: can a small, pure,
typed expression language be compiled, have its read set inferred, and be
evaluated fast enough, with a "why" tree for every result?

Standalone workspace (own `Cargo.lock`); depends only on `parva_det` (`Fx`,
`rng_u64`, `hash_bytes`). No floats, no `HashMap`.

## Language

`Fx` numbers (`50`, `0.25`, up to 4 decimals), `true` / `false`, comparison
(`== != < <= > >=`, not chainable), `and` / `or` / `not`, `+ - * /`, unary `-`,
parentheses, field reads `actor.<field>` and `target.<field>`.

Total by construction: `Fx` saturates, division by zero is defined, no loops.
Source is capped at 1024 bytes and nesting at 64 levels.

Sample schema (`Schema::sample()`): `actor.{stability, wealth, age: Fx; is_ruler: Bool}`,
`target.{stability, wealth: Fx; hostile: Bool}`.

## Pipeline

`parser.rs` (tokens, AST with spans) -> `typeck.rs` (schema resolution, type
errors at the offending operand) -> `ir.rs` (flat arena, literal-only subtrees
folded, read set) -> `eval.rs` (short-circuit evaluator) / `explain.rs`
(value of every sub-expression, both sides of `and` / `or` evaluated).

The read set is static and conservative: every field the source mentions, even
in a branch that short-circuiting may skip.

## Commands

Run through the dev container (the host has no `cargo`):

```sh
tools/dev/run.sh fetch --manifest-path prototypes/rule_compiler/Cargo.toml   # once
tools/dev/run.sh cargo test --manifest-path prototypes/rule_compiler/Cargo.toml
tools/dev/run.sh cargo run --release --manifest-path prototypes/rule_compiler/Cargo.toml -- --bench
tools/dev/run.sh cargo run --release --manifest-path prototypes/rule_compiler/Cargo.toml -- --check "actor.stability > 50"
tools/dev/run.sh cargo run --release --manifest-path prototypes/rule_compiler/Cargo.toml -- --explain "actor.stability > 50 and not target.hostile"
```

`--check` prints `ok: ...` and exits 0, or prints the error with its column and
a caret line and exits 1. `--explain` evaluates on a fixed sample actor/target
and prints the explanation tree. `--bench` compiles 1000 generated conditions
and evaluates them against 200 actors (200,000 evaluations per simulated day).
