# Stress world

A synthetic game that loads the engine with far more rows than [the reference game](../sandbox/README.md) has, so that the cost of a tick can be measured. It is not a game to play, and its rules model nothing.

It is headless and depends on no presentation crate; `cargo xtask check-headless -p stress` checks that.

## Running it

The world needs a map with as many provinces as the profile. Maps are generated, not committed:

```bash
cargo run --release -p parva_cli --bin parva -- gen-map --provinces 30000 -o s30k.pmap
cargo run --release -p stress -- --map s30k.pmap --profile s30k bench --years 1 --format json
```

After its own options the binary takes the engine's commands (`run`, `bench`, `replay`, `validate`, ...; see [docs/cli.md](../../docs/cli.md)). Measure release builds only.

| Option | Meaning |
|---|---|
| `--map <FILE>` | the baked map |
| `--profile <NAME>` | `s1k`, `s5k`, `s10k` or `s30k` |
| `--actors <N>`, `--cohorts <N>`, `--queue <N>` | change one row count of the profile |
| `--with <LOADS>` | switch the optional loads `ai`, `knowledge` and `economy` on, comma separated |
| `--without <LOADS>` | switch loads off, comma separated |

Everything here changes what a run computes, so it is all part of the game id (for example `stress-s30k-q100000-xw`: a queue of 100,000 and no march; `stress-s30k-oak`: with `ai` and `knowledge`): a save or a replay opens only with the options it was made with.

## Profiles

| Profile | Provinces | Actors | Armies | Cohorts | Queued events |
|---|---|---|---|---|---|
| `s1k` | 1,000 | 50 | 250 | 10,000 | 1,000 |
| `s5k` | 5,000 | 200 | 1,000 | 10,000 | 1,000 |
| `s10k` | 10,000 | 200 | 1,000 | 100,000 | 10,000 |
| `s30k` | 30,000 | 1,000 | 5,000 | 100,000 | 10,000 |

Tables: `province` (one row per map province), `actor`, `army` (five per actor, with a location index) and `cohort` (24 columns, standing in for a population). Every value of a cohort is drawn on its own and moves by its own step, so a save compresses it no better than it would real data.

## Loads

| Load | What happens |
|---|---|
| `scatter` | each day, 1% of the provinces, chosen all over the table, are written |
| `monthly` | on the first of each month every column of every cohort but `home` is written |
| `march` | each army walks to a neighbouring province every 10 days, spread over the days |
| `events` | a queue of events that fire and are scheduled again, so its length and its daily rate stay |
| `commands` | each actor sends itself one command a month, spread over the month |
| `paths` | one route search a day from an actor's capital; water can leave no route |

Three more loads run only with `--with`, so that a profile computes what it always has without them:

| Load | What happens |
|---|---|
| `ai` | every actor is played by `parva_ai`: each quarter it takes the actors that hold land next to its own as goals, and each month it gives up to five orders (develop a province it holds, claim one next to them), scored by its `ai_profile` ([content/base/ai.jsonc](content/base/ai.jsonc)). The turns are spread over the month from its second day |
| `knowledge` | the past of six columns is sampled (`owner`, `development` and `pulses` of the provinces; `focus`, `orders` and `route_cost` of the actors; with `economy` also `population` of the census and `price` of the market goods), and an actor of the `ai` load reads what it does not hold as news, as old as the way to its capital |
| `economy` | once a quarter every market runs a cycle: work, production, consumption, wages, tax and upkeep, births and deaths, moves of the destitute, prices, trade with the neighbouring markets. Every transfer of money, goods and people is a posting of the ledger |

### The economy

A market is the passable land of one leaf region of the map. It is built on the primitives of `parva_econ` (recipes, baskets, clearing, demography, prices, tax), `parva_map::flow` (trade) and `parva_sim::ledger` (balances). The `market` system decides the turn of a market as one effect; its exports are a second one, applied after every market of the day has booked its turn. The rates are constants of [src/economy.rs](src/economy.rs): the load models nothing.

A market takes one turn every three months (`CYCLE_MONTHS`), on the same day of the month, from the second day on. The markets of one day are shared out among the three months, so every tick carries about the same number of them: a third of what a monthly turn of every market would put on it. The rates are those of a month, and a turn applies all the months it covers: what flows (needs, production, births, deaths, moves, the capacity of trade) three times over, and a share of what is there (the wages out of the till, spoilage, the treasury's spending, the step of a price) as if taken month by month.

| Profile | Pops | Workplaces |
|---|---|---|
| `s1k`, `s5k` | 10,000 | 4,000 |
| `s10k`, `s30k` | 100,000 | 40,000 |

Its tables are `market`, `market_good` (8 goods in every market), `pop` and `workplace` (those of a market in rows that stand together), `census` (the people of each province) and `treasury` (one per actor), and the two tables of the ledger. `--cohorts` does not change the pops. A world without the load has none of these tables, so the profiles compute what they always have.

A claim never takes one of the last five provinces of a holder, so every actor always has something to give orders about. Without `knowledge` the actors of `ai` read the world as it is.

`monthly` writes with one effect for the cohorts of each chunk of rows (`Column::update_rows`); `scatter` and `march` emit one effect per row, as the reference game does. The rates (and the memory of the route cache) are in [content/base/tuning.jsonc](content/base/tuning.jsonc).

A save holds at most 1,048,576 pending events. `--queue` stops at 1,000,000, which leaves room for the commands that wait in the same queue between two ticks.

## Measuring

```bash
games/stress/scripts/measure.sh                  # the main point and what explains it
games/stress/scripts/measure.sh --matrix         # the same, then one axis changed at a time
games/stress/scripts/measure.sh --out <dir>      # write to a new or empty directory
```

The script needs bash, Python 3.9 or later and cargo. It builds release binaries without downloading anything (the dependencies must already be in the cargo cache), generates the maps, runs the `s30k` profile several times (as it is, with `--with ai,knowledge`, and the point with the economy), and writes `summary.md`, `environment.json` and the JSON of every run in `raw/` to one directory (by default `<cargo target>/measure/<time>`). Close other programs first; the summary says when the machine was busy. In the development container:

```bash
tools/dev/run.sh games/stress/scripts/measure.sh
```

The summary starts with the point the tick budget of a world with an economy is stated at, `--with ai,knowledge,economy --without monthly --cohorts 0`: the artificial `monthly` load and its cohorts give way to the real one. Its verdict table has the p50 and p99 tick and `economy total`, what the p50 tick gains over the same world without `economy` (at most 0.8 ms), with the snapshot not held and held below.

The summary ends with what no command reports, from two release tests: the sampling of a column (`parva_sim`), and the full hash of the world with the turns and candidates of the actors (`tests/loaded.rs`). They need the dev dependencies in the cargo cache.

A container runs in a VM, so its numbers are no substitute for those of the hardware. The tick budget (stated at the point with the `ai`, `knowledge` and `economy` loads) and what an Apple M4 Pro measured are in [docs/architecture.md](../../docs/architecture.md#tick-time-at-scale).

`--threads` (on `run`, `bench` and `replay`) does not speed up a profile as it is today: nearly all of the Decide time is in one system.

## Working on it

```bash
cargo test -p stress             # small profile
cargo test -p stress --release   # also a year of s30k and the longest queue
```

`tests/scale.rs` prints what `bench` measured with `-- --nocapture`; `tests/loads.rs` covers the `ai` and `knowledge` loads and `tests/economy.rs` the `economy` load. Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request.
