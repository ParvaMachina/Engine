# parva_ai

The AI framework: goals, memory, counted budgets and content-driven scoring. It holds no mechanic of any game: the game's Rust code offers candidates, content scores them.

- **Layer:** 2, data
- **Workspace dependencies:** `parva_det`, `parva_sim`, `parva_rules`, `parva_content`

## What is in it

- `ai_goal` and `ai_memory`, ordinary state tables with at most 8 goals and 32 memory entries per actor. A full memory drops the entry that expires soonest.
- The content kind `ai_profile`: per goal and action a score expression of the rule language, a weight and an optional condition. The game declares the names in a `Vocabulary`; an unknown name or a broken expression is a diagnostic of the content build.
- A strategy turn that keeps an actor's goals and an operation turn that turns candidates into commands, run row by row (`SystemSpec::decide_each`), so one actor's error costs only its own turn.
- A budget counted in candidates, visited nodes, route searches and orders; ties are broken by score, name and target row, so a run is the same on every machine.
- A game reads what its actor holds and remembers with `Turn::goals` and `Turn::recall`; a target whose row is gone is never scored against the row that took its slot.
- Back-off: an order whose command never calls `confirm` was refused and waits twice as long each time.
- Explanations: every turn records what it chose in the causality log, and `DecisionTracer` (set with `Sim::set_probe`) captures the turns of one actor as they are taken, with every candidate and its score tree, without changing the run. The command line shows it as [`explain --actor`](../../docs/cli.md#--actor-why-an-actor-did-that).

Expressions read through `parva_rules::KnownData`: an actor scores what it knows, not what is.

The wiring of a game is listed in the crate documentation (`cargo doc -p parva_ai --open`); `tests/common` is a small game wired that way.

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

## Working on it

```bash
cargo test -p parva_ai
```
