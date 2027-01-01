# parva_econ

Economic primitives: pure functions from numbers to a plan. It holds no table, no system and no mechanic of any game: the game keeps its state in its own tables, computes with these functions while it decides, and writes the outcome to the ledger of `parva_sim`.

- **Layer:** 2, data
- **Workspace dependencies:** `parva_det`, `parva_sim`, `parva_rules`

## What is in it

One module and one cargo feature each:

| Module | What it computes | Needs |
|---|---|---|
| `share` | `fill` (claims served from what there is), `meet` (two sides matched), `portions` (a part of each value without losing the small ones to rounding); re-exports the ledger's `apportion` | |
| `recipe` | `Recipe::run`: how often the inputs allow a recipe to run, the scarcest input, what is used and made | |
| `basket` | `Basket`: the cost of a unit, the demand of many units, the share delivered; `afford`: what a budget buys | |
| `population` | `change` (births and deaths), `migrate`, `split_holding`, `employ` (allocation of work) | `share` |
| `market` | `clear` (supply meets demand), `match_orders` | `share` |
| `price` | `step` towards a target; `PriceRule` computes a price and explains it, modifier by modifier | |
| `tax` | `levy` on the bases above an exemption, `effective_rate` | `share` |

All features are on by default. The workspace dependency is declared with `default-features = false`: a game names the modules it uses (`parva_econ = { workspace = true, features = ["recipe"] }`).

The ledger (`parva_sim::ledger`) and the flow over a network (`parva_map::flow`) are not features and not part of this crate; it does not depend on `parva_map`.

## Who uses it

The `economy` load of [the stress world](../../games/stress/README.md) and the economy of [the sandbox](../../games/sandbox/README.md) (`games/sandbox/src/sim/econ`), which shows how the plans are booked in the ledger and how a game switches modules off.

## Rounding and errors

Amounts are `Fx` and never negative. Nothing creates value by rounding: parts of a whole add up to it exactly, a part of a claim never exceeds it, inputs used are rounded up and never exceed the stock, outputs, payments and dues are rounded down. A bad input is an error, not a saturated number.

A `Basket`'s cost per unit has the four decimals of `Fx` and is rounded up, and `afford` divides the budget by it: choose a unit (a thousand heads rather than one) whose cost is far above `0.0001`. Charge with `Delivery::payment(units)`, which rounds after the multiplication, not with `units * delivery.cost`.

Determinism rules apply: no floating point, no `HashMap`/`HashSet`, no wall-clock time; see [AGENTS.md](../../AGENTS.md).

## Working on it

```bash
cargo test -p parva_econ
cargo check -p parva_econ --no-default-features --features market
```
