# Sandbox Realm

The minimal reference game of the ParvaMachina Engine. It is small on purpose: just enough game to drive every part of the engine from end to end, and the best worked example of how a game uses it. It is not a product and its balance is not a design.

The world is a Natural Earth based map of 710 provinces (566 land, 143 water, 1 impassable) with 19 countries on it. Each country has a treasury (with two years of history), a tax rate, stability, armies and an opinion of others. The people of a province live in strata, work in workplaces and buy at the market of their region (see [The economy](#the-economy)). Upkeep, spending, stability and growth run monthly; armies march along the cheapest route over terrain, rivers, passes and straits (a ridge cannot be crossed), fight, besiege provinces and take them; countries declare wars that end by a scheduled peace, and develop provinces by constructions that take months; content events happen by chance when their trigger holds, some start further events and some ask for a choice; an AI plays every country the player does not, knowing only what its country knows.

## Run it

All commands are run from the repository root.

### Without a window

The command line is the interface for scripts and agents. Build it without any presentation crate with `--no-default-features --features economy` (`--no-default-features` alone also leaves out the economy):

```bash
# Run one simulated year and print the final world hash.
cargo run -q -p sandbox --no-default-features --features economy -- run --headless --years 1

# Check the content and print its fingerprint.
cargo run -q -p sandbox --no-default-features --features economy -- validate

# Print the schema of the content files, and the error code catalogue.
cargo run -q -p sandbox --no-default-features --features economy -- schema content
cargo run -q -p sandbox --no-default-features --features economy -- schema errors
```

Run the rule tests of the content, and carry a save of M1 on (it is migrated as it loads, as saves of M2, M3a and M3b are):

```bash
cargo run -q -p sandbox --no-default-features --features economy -- test-rules games/sandbox/content/rule_tests \
  --content games/sandbox/content/base
cargo run -q -p sandbox --no-default-features --features economy -- run --headless --years 1 \
  --from-save games/sandbox/tests/fixtures/m1/seed1-y10.prvs
```

Record a run, replay it and bisect it against a trace:

```bash
cargo run -q -p sandbox --no-default-features --features economy -- run --headless --years 2 \
  --replay-out run.replay --trace-out run.trace
cargo run -q -p sandbox --no-default-features --features economy -- replay run.replay
cargo run -q -p sandbox --no-default-features --features economy -- bisect run.replay --trace run.trace
```

Every command takes `--format json`. See [docs/cli.md](../../docs/cli.md) for all commands and [docs/error-codes.md](../../docs/error-codes.md) for what can go wrong.

### With a window

```bash
cargo run --release -p sandbox -- --play
```

(with no arguments, the client starts too). You play Italy by default. Click a province to see its panel and the tax commands of its owner; the country table lists every country; hover the tax efficiency to open nested tooltips that explain it down to its sources. Keys: `Space` pauses, `1` to `5` set the speed, `M` goes from the political to the development map, then to the news age, price and population maps and back, `F12` opens the developer tools.

The side panel has four tabs: the country table, the market of the selected province (price, supply and demand per good; a price of your own market explains itself in a tooltip), the population (provinces with their people and share at work, and your own strata with the share of their needs met and their gold) and the budget (treasury, income and expenses). The price map shows one good at a time (press its button again for the next), the population map the people per province.

The panels show what your country knows: a value of another country is shown with the age of the news, and `?` stands for what is not known. The news age, price and population maps follow the same knowledge. The political and development maps are not filtered and show the truth. A debug map that paints columns of the province table is offered only while the developer tools window is open.

The HUD has Save and Load buttons; the file is `sandbox.prvs` unless you pass `--save <FILE>`. The language button (or `--locale tr`) switches between English and Turkish. Events that wait for a choice open a window and stop the running game on the day they come up, until they are answered. The panels are content (`content/ui`, the client's texts in `content/l10n`, the texts of the base content in `content/base/l10n`); see [the command line reference](../../docs/cli.md#the-windowed-client).

Client flags such as `--save`, `--seed`, `--content`, `--screenshot` and `--no-devtools` do not start the client by themselves; give them together with a mode flag: `sandbox --play --save my.prvs`.

### Without a display

```bash
cargo run --release -p sandbox -- --smoke-offscreen --frames 240
```

draws the whole frame loop offscreen on a software rasteriser and drives it with a script: select a province, send a tax command, read the explanation tooltip, save and load. It needs a Vulkan adapter (on Linux, `mesa-vulkan-drivers` and `fonts-dejavu-core`). It exits `3` and prints `SKIPPED` when there is none, unless `PARVA_REQUIRE_GPU=1` is set, which makes a missing adapter an error. The development container in `tools/dev/` has one:

```bash
tools/dev/run.sh sh -c 'PARVA_REQUIRE_GPU=1 cargo run --release -p sandbox -- --smoke-offscreen --frames 240'
```

`sandbox --bench` measures frame times in a real window, drawing 1920 by 1080 physical pixels at interface scale 1 on every display; it is meant for a developer's own machine. It runs its scenario five times, each in a window of its own, and judges the worst per-frame median of the work time against 8 ms; the `RESULT:` line comes once, at the end. The verdict counts on an external display at scale 1: on another scale the line says `scope=information-only`. Do not use the machine while it runs (`--bench-native-scale` draws at the display's own resolution instead, and is always `INVALID`).

## What is where

| Path | Contents |
|---|---|
| `src/sim/` | The simulation: `tables.rs` (province, country, army, opinion), `econ/` (markets, goods, cohorts, workplaces and their quarterly cycle), `systems.rs` (march, combat, siege, the monthly books of a country), `construction.rs`, `diplomacy.rs`, `commands.rs` (set tax rate, move army, declare war, build, invest, set controller), `events.rs` (peace, and how the engine's content events read the sandbox), `knowledge.rs` (who knows what), `ai.rs` (the two AI systems over `parva_ai`), `content.rs` (the content kinds, the writable columns, the modifier keys and the compiled runtime), `migration.rs` (older saves), `calendar.rs`, `map.rs`, `setup.rs`, `view.rs`. `SandboxGame` in `mod.rs` implements the engine's `Game` trait. |
| `src/client/` | The windowed client, a `GameModule` of `parva_app`: the data-driven panels (market, population and budget among them), events and notifications, map modes, explanations, save and load, hot reload in debug builds, the offscreen smoke script and the frame-time benchmark. Behind the `client` feature. |
| `content/base/` | The base content layer: `countries.jsonc` (with templates), `ai_profiles.jsonc`, `goods.jsonc`, `recipes.jsonc`, `strata.jsonc`, `modifiers.jsonc`, `events.jsonc`, `recurring.jsonc`, and their texts in `l10n/<locale>/`. |
| `content/mods/test_mod/` | A test mod with the namespace `test_mod`: two `patch` operations and a modifier of its own, with its texts in `l10n/`. |
| `content/rule_tests/` | Rule tests for `sandbox test-rules`. |
| `map/` | The map: `source/` (province raster and definitions), `baked/sandbox.pmap` (the artifact), `ATTRIBUTION.md`. |
| `tools/mapsrc/` | The map curation tool, a standalone package outside the workspace. See its README. |
| `tests/` | Golden hashes, headless runs, save and load, the migrations, the economy, bisect, commands, the event chain, hot reload, crash bundles, rule tests, the mod layer, border level of detail, the offscreen client. |

The `sim` module is built always; the `client` feature adds the presentation crates. `cargo xtask check-headless -p sandbox` proves that the headless build reaches none of them.

## Content

Nine kinds of definitions, each a Rust type whose JSON Schema is generated (`sandbox schema content`):

- `country`: a country and where it starts (name key, capital, treasury, tax rate in thousandths, armies, whether the AI plays it, and the `ai_profile` that does); what countries share lives in templates they `extends`;
- `modifier`: a contribution to every country's tax efficiency or construction speed, in the `flat`, `increase` or `multiply` layer, with an optional condition;
- `price_modifier`: the same for where the price of every good in every market is heading, from the good's base price (the base game has `shortage` and `glut`);
- `good`, `recipe`, `stratum`: what is traded, what workplaces make of it and who the people are and ask for; see [Add a good or a recipe](../../docs/extending.md#add-a-good-or-a-recipe);
- `event`: the engine's event kind: a trigger, a monthly `chance` (or `mtth`), delays, effects and options, written in the rule language (`"actor.capital.development > 4 and not actor.at_war"`). A harvest failure in an uneasy realm starts a chain: bread riots, then demands the country answers, and suppressing them may end in an uprising;
- `recurring_action`: effects run every so many days;
- `ai_profile`: what the goals and actions of the AI are worth to a character (`balanced`, `expansionist`, `builder`); see [Add an AI goal or profile](../../docs/extending.md#add-an-ai-goal-or-profile).

Content may write `country.treasury`, `country.tax_rate`, `country.stability`, `province.development` and `province.population`. A run that watches its content takes changed values of existing definitions; adding, removing or reordering definitions needs a restart. A save made with other content loads when its references can be followed by id, and is refused otherwise (see [`sandbox run`](../../docs/cli.md#sandbox-run)).

Add layers on top of the base with `--content`, base first:

```bash
cargo run -q -p sandbox --no-default-features --features economy -- validate \
  --content games/sandbox/content/base --content games/sandbox/content/mods/test_mod
```

## The economy

A market is one leaf region of the map. It takes its turn once every three months (`CYCLE_MONTHS`), the markets spread over the days:

1. Half of the people seek work and take the posts of the workplaces; each workplace runs its recipe as far as its workers, the development of its province and its scarcest input allow.
2. The strata buy what they can afford of their needs. What the market holds and nobody buys partly spoils.
3. The market pays out all its money as wages, and the owner of the province taxes them.
4. How well a cohort was served decides its births and deaths; the destitute move within the market.
5. Each price goes part of the way to its target, the base price changed by the `price_modifier` definitions.
6. What is left beyond the demand goes to neighbouring markets that pay more than the way costs, as far as their money reaches. War between the countries on the two sides closes the passage.

Upkeep and construction are paid to the people, a country spends 5% of its treasury a month at the markets of its provinces, and households spend 10% a month of what they hold beyond the cost of their needs. Money, goods and people are ledger balances, so `explain <replay> --postings country:0:treasury` lists where a treasury's money came from and went, and `explain <save> --why market_good:0:price` what a price is made of.

The base content's event `reform_movement` can set the tax rate of an unstable country (stability below 50, treasury above 100) to `0.10`.

### Known limit

The balance of the economy was tuned over a horizon of 150 years, and `lab run games/sandbox/lab/long-horizon.jsonc` holds it to 400. After the year 300 the share of the people who are served (90% or more of their needs met) falls again: over 100 seeds its 5th percentile is about 0.92 in the year 300, 0.87 in the year 350 and 0.84 in the year 400. Nothing beyond the year 400 has been measured, and the cause of the fall has not been established.

## Knowledge and the AI

A country reads its own row, provinces, armies and books as they are, including a province one of its armies stands in (not one it marches through). It sees the observed columns of the provinces that border its land and armies, and of the countries that own them. Tags, capitals, truces and the kind of a province are known to all. Everything else is news, as old as the way to the capital at 40 map units a day. The observed columns are `owner`, `development`, `population` and `garrison_strength` of a province, `treasury`, `at_war` and `army_strength` of a country and `price` of a good in a market. A country reads the markets its land lies in as they are; the price of a good in another market is news. Its treasury's ledger lines and the cohorts of its provinces are its own to read. The policy is `src/sim/knowledge.rs`.

The AI is two row systems over the countries (`src/sim/ai.rs`): `ai.strategy` keeps the goals every 90 days and `ai` acts once a month, with the commands a player sends. Besides taxes, wars, marches and constructions it invests in workplaces (`invest`, command `sandbox.invest`). `explain <replay> --actor country=<SLOT>` shows why a country did what it did, and `lab run games/sandbox/lab/ai-behaviour.jsonc` how the computer's countries behave over 200 seeds; `lab run games/sandbox/lab/economy.jsonc` does the same for the economy.

## Determinism checks

The tests in `tests/golden.rs` pin the world hash of a simulated century from two seeds, with checkpoints at 1, 10, 50 and 100 years. CI runs them on Linux, macOS and Windows and the three must agree:

```bash
cargo test --release -p sandbox --no-default-features --features economy --test golden
```

The constants are source. A change to the simulation, the content, the map or the engine that moves one of them changes every save and replay made before it; update them only together with the change that explains them, and say so in the commit.

## Map data

The map is derived from Natural Earth (public domain). It is a simplified, generalised game map; its borders carry no political meaning. See [map/ATTRIBUTION.md](map/ATTRIBUTION.md).
