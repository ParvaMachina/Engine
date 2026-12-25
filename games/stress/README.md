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
| `--without <LOADS>` | switch loads off, comma separated |

Everything here changes what a run computes, so it is all part of the game id (for example `stress-s30k-q100000-xw`: a queue of 100,000 and no march): a save or a replay opens only with the options it was made with.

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

Writes go through one effect per row, as in the reference game. The rates (and the memory of the route cache) are in [content/base/tuning.jsonc](content/base/tuning.jsonc).

A save holds at most 1,048,576 pending events. `--queue` stops at 1,000,000, which leaves room for the commands that wait in the same queue between two ticks.

## Working on it

```bash
cargo test -p stress             # small profile
cargo test -p stress --release   # also a year of s30k and the longest queue
```

`tests/scale.rs` prints what `bench` measured with `-- --nocapture`. Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request.
