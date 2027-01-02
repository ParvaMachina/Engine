# Extending the engine

How to add a table, a balance column, a system, a command, an observed column, an AI goal and profile, an event, a process, content, a good or a recipe, a save migration, interface, translations, map data and a CLI command, and how to turn a module of the economy off. Every recipe points at working code in `games/sandbox`, the reference game; read it next to this page. Read [architecture.md](architecture.md) first for the vocabulary.

Two things hold for every recipe:

- **Code in the simulation layers obeys the determinism contract**: no floating point, no `HashMap`, no clocks, `Fx` for fractions, `CanonWriter` for bytes. The compiler and `clippy` tell you when you slip; see [AGENTS.md](../AGENTS.md).
- **A change that alters the simulation moves the golden hashes** (`games/sandbox/tests/golden.rs`). That is expected when you add behaviour; update the constants only together with the change that explains them.

## Add a table

A table is a struct of columns with a derive. In `games/sandbox/src/sim/tables.rs`:

```rust
use parva_sim::{Fx, Table};

/// A trade route between two provinces.
#[derive(Table)]
#[table(name = "route", id = RouteId, kind = Dynamic)]
pub struct Route {
    /// Where the route starts.
    #[relation]
    pub from: ProvinceId,
    /// Where it ends.
    #[relation]
    pub to: ProvinceId,
    /// Goods carried per month.
    pub volume: Fx,
    /// Recomputed each month; never saved.
    #[derived]
    pub income: Fx,
}
```

The derive generates `RouteId`, `RouteTable` (with typed getters and setters such as `get_volume` and `set_volume`), and the `Table` and `Reflect` implementations.

- `name` is required, lowercase snake case, and unique in the world. `kind = Static` rows are never removed; `Dynamic` tables get `remove`.
- Field types: integers, `bool`, `Fx` and ids. Use `u32` or `u64`, not `usize`; the derive rejects `usize`, `isize`, `f32` and `f64`.
- `#[relation]` for ids of another table (the derive keeps a reverse index and the rule language can follow it), `#[save(skip)]` for fields that are neither saved nor hashed, `#[derived]` for data recomputed from other state.
- `kind = Pair` with `key = (from, to)` (optionally `symmetric`) is a relation between two rows, unique by its key. It has `find`, `get_pair`, `iter_from`, `upsert` and `remove_pair` instead of `insert`, and the key columns have no setters.
- `#[history(len = 24, every = "monthly")]` on a saved column adds a `<name>_history` column holding its last `len` sampled values. It is state: hashed, saved and readable by rules. Sampling is a system, so register the ones `history_systems::<YourTable>()` returns.

The sandbox uses both (`sim/tables.rs`):

```rust
/// What one country thinks of another, `-100..=100`.
#[derive(Table)]
#[table(name = "opinion", id = OpinionId, kind = Pair, key = (from, to))]
pub struct Opinion {
    /// Whose opinion it is.
    #[relation]
    pub from: CountryId,
    /// About whom.
    #[relation]
    pub to: CountryId,
    /// The opinion.
    pub value: Fx,
}
```

Then wire it up, in this order:

1. **Create the rows** where the world is built (`sim/setup.rs`, which builds the world with `World::insert`).
2. **Register it for saves**: add `.register::<tables::RouteTable>()?` to the registry `Game::table_registry` returns (`save_tables` in `sim/mod.rs`). A table missing from the registry cannot be saved or loaded. A column that holds an index into content needs a declaration too ([below](#change-the-saved-format)).
3. **Make it visible to content**, if content expressions should read it: add `RouteTable::table_meta()` to `Schema::new(&[...])` in `sim/content.rs` (`rules_schema`).
4. **Declare access** in every system that reads or writes it (next recipe).

Check with: `cargo test -p sandbox`, then `sandbox run --headless --years 1` twice and compare the `final hash` (it must repeat), then a replay round trip (`run --replay-out`, `replay`).

Adding a table or column changes the saved format of the game. Saves made before it do not load until you [add a migration](#change-the-saved-format).

### Read state without the table type

Tools know tables and columns by name only. `World::query` and `Snapshot::query` read them as `CellValue`s, and `diff` lists what differs between two worlds, cell by cell:

```rust
use parva_det::Fx;
use parva_sim::{CellValue, CmpOp, Dir, Query, diff};

let query = Query::new("country")
    .filter("treasury", CmpOp::Lt, CellValue::Fx(Fx::from_int(100)))
    .select(["tag", "treasury"])
    .order_by("treasury", Dir::Desc)
    .limit(3);
let result = sim.world().query(&query)?;

let before = sim.world().clone(); // copies pointers, not columns
sim.step()?;
let changed = diff(&before, sim.world(), 1000);
```

An unknown table or column is an error, not an empty result. The command line offers the same through [`query`, `diff` and `inspect`](cli.md#sandbox-query-file---table-name).

## Add a balance column

A **balance** is an amount that must never appear or vanish without a reason: money, a stock, a head count. Mark its `Fx` column, and the engine holds the game to it (see [architecture.md](architecture.md#balances-and-the-ledger)). The sandbox's balances are `country.treasury`, `market.cash`, `market_good.stock`, `cohort.size` and `cohort.wealth`.

```rust
use parva_sim::ledger::{self, Ledger, Party, Reason};

/// A guild of a country.
#[derive(Table)]
#[table(name = "guild", id = GuildId, kind = Dynamic)]
pub struct Guild {
    /// The money the guild holds.
    #[balance(unit = "gold")]
    pub coffers: Fx,
}
```

- `unit = "gold"` gives the whole column one unit; `unit_by = "good"` reads it, row by row, from the column `good` of the same row. A posting moves one unit between accounts of that unit; nothing is converted. A game can have only one `unit_by` column name whose values are content indices.
- `overdraft` lets the balance go below zero; `lines` adds its postings up by reason for this month and the last.
- The derive generates `get_coffers` and `coffers_cell(id)`, and **no** setter.

Move an amount with a posting, in an effect or an event handler:

```rust
pub const DUES: Reason = Reason::new("dues");

ledger::post_up_to(
    ctx,
    Party::Cell(CountryTable::treasury_cell(country)),
    Party::Cell(GuildTable::coffers_cell(guild)),
    Fx::from_int(5),
    DUES,
)?;
```

`post` refuses an amount an account without `overdraft` does not hold, `post_up_to` moves what is there, `post_batch` makes many legs together or none, and `Party::External` is the other world. A refused posting writes nothing. `ledger::apportion` splits an amount into parts that add up to it exactly.

Then wire it up:

1. **Declare the table in the ledger.** Every table with a balance is in the `Ledger` the game gives the builder, or the sums leave it out: add `.table::<GuildTable>()` to `books()` in `sim/econ/mod.rs` (`builder.add_ledger(econ::books())` in `sim/mod.rs`).
2. **Create and save it** as [any table](#add-a-table).
3. **Declare access.** A system or handler that posts names the tables of the balances and the two ledger tables: `ledger::access(Access::new().write::<CountryTable>().write::<GuildTable>())`.
4. **Book the opening amounts.** Rows inserted with amounts before `books().open(world)` are booked by it, once, against the external account (the sandbox calls it in `sim/econ/setup.rs`). It refuses books that have an entry already, so a [migration](#change-the-saved-format) gives a new balance the value zero and the game posts what it should hold; anything else halts the first tick on `ledger.conservation`. `ledger::row_ref_columns` and the tables `ledger_external` and `ledger_line` are already declared for saves.

Content cannot write a balance directly. The sandbox lets events change `country.treasury` and `province.population` by publishing an event of its own that posts the difference under the reason `event` (`sim/events.rs`).

Check with: `cargo test -p sandbox`, then `sandbox explain <replay> --postings country:0:treasury`, which lists what came into and left a balance in a month, with the reason and the other side of every entry.

## Add a system

A system runs on a schedule, declares which tables it reads and writes, and in its Decide phase only reads a snapshot and emits **effects**. Effects are applied later in a fixed order. In `sim/systems.rs`:

```rust
/// Why a route pays: listed with every posting.
pub const TOLL: Reason = Reason::new("toll");

/// Monthly: routes earn their income.
pub fn trade(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let routes = ctx.table::<RouteTable>()?;
    for id in routes.ids_in(ctx.slice()) {
        out.emit(id.to_raw(), PayRoute { route: id });
    }
    Ok(())
}

/// Pays one route's income into its owner's treasury.
struct PayRoute {
    route: RouteId,
}

impl Effect for PayRoute {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        // Re-read the live state: earlier effects of this tick may have changed it.
        let routes = ctx.table::<RouteTable>()?;
        let Some(route) = routes.get(self.route) else { return Ok(()) };
        let (start, income) = (route.from, route.volume);
        let Some(owner) = ctx.table::<ProvinceTable>()?.get_owner(start) else { return Ok(()) };
        if owner.is_none() {
            return Ok(());
        }
        // The treasury is a balance: the money is posted, here from the outside world.
        ledger::post(
            ctx,
            Party::External,
            Party::Cell(CountryTable::treasury_cell(owner)),
            income,
            TOLL,
        )?;
        Ok(())
    }
}
```

Register it in `assemble` (`sim/mod.rs`):

```rust
.add_system(SystemSpec::decide(
    "trade",
    Schedule::monthly().staggered(),
    ledger::access(
        Access::new()
            .read::<RouteTable>()
            .read::<ProvinceTable>()
            .write::<CountryTable>(),
    ),
    systems::trade,
))?
```

`country.treasury` is a balance, which has no setter: the effect posts to it, and `ledger::access` declares the two ledger tables besides the table of the balance. See [Add a balance column](#add-a-balance-column).

Rules of thumb:

- `Access` must name every table the system and its effects touch, every [resource](#add-a-resource) it reads and every event kind it may cancel (`Access::events(&[KIND])`). Touching an undeclared table, resource or event kind is a runtime error, which halts the simulation.
- `Schedule::daily()`, `monthly()`, `yearly()`; `.staggered()` spreads entities over the period (a system with 200 countries then handles a fraction of them each day).
- A staggered system walks only its share of the rows with the table's `ids_in(ctx.slice())`; an exclusive system or effect that writes many cells of one column does it with `Column::update_rows`, which prepares each chunk once. See `march` and `monthly` in `games/stress/src/systems.rs`.
- Keep a Decide system a pure function of its context: with `--threads` above `1` it may run beside the others, and is run again on one thread if it fails or panics there.
- The `u64` passed to `emit` is the entity key; effects are ordered by `(system, entity, seq)`, so use a stable key (a row's `to_raw()`), never a loop counter that depends on iteration order of something unordered.
- For randomness use `ctx.rng(entity, purpose)`: a stateless stream keyed by tick, system, entity and a purpose number. Give every kind of draw its own purpose.
- A system that must run alone and may write directly is an *exclusive* system (`SystemSpec::exclusive`); prefer Decide systems.
- Add an **invariant** (`builder.add_invariant(Invariant::new("name", check))`) for anything that must always hold; it is checked at the end of every tick and a violation halts the run.
- To act later than today, [schedule or publish an event](#add-an-event); for work that takes time, [start a process](#add-a-process).
- **The name of a system is part of the simulation.** Its random streams and the orders it has waiting in the queue are keyed by a stable hash of the name (`SystemKey`), not by the order of registration. Adding or moving a system therefore changes nothing for the others; renaming one changes its draws, and so the world hash, and leaves its waiting orders without an owner. Two systems whose names give the same key are refused. Event subscribers are keyed by their names in the same way, and two subscribers of one kind may not share one.

Check with: `sandbox bench --years 1` shows the new system's time under its name; `sandbox run --headless --years 1 --measure` too. Run the invariants and the determinism tests in `cargo test -p sandbox`.

### Decide row by row

A decide system that does the same for every row of a table, and may fail for one of them, is a **row system** (`SystemSpec::decide_each`). The engine calls it once for each live row its slice owns, in slot order. The sandbox's AI is two of them (`add_systems` in `sim/mod.rs`):

```rust
.add_system(SystemSpec::decide_each::<CountryTable>(
    "ai",
    Schedule::monthly().staggered().starting_after(1),
    ai_access(), // declares `CountryTable` and whatever a row reads
    0,           // work units per row: the sandbox counts none here, `parva_ai` has its own budget
    ai::think,
))?

pub fn think(
    ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    // Decide for the row in slot `row`.
}
```

- Each row has a command limit of 16 (`ROW_COMMAND_LIMIT`); what it asks for beyond that is dropped before it reaches the log. `SimConfig::internal_commands_per_system` does not apply to row systems.
- `work` is the row's budget in units the game defines: `work.spend(n)` answers `false` when it is used up, and a row that stops short for a limit of its own calls `work.truncate()`.
- A row that returns an error or panics loses only its own output. The run counts it, raises an `engine.row_failed` notification (at most 8 per run of a system) and goes on. In a **strict** simulation (`SimConfig::strict`, `Sim::set_strict`; on by default in a build with debug assertions) the first failed row halts the run with `TickError::Row`.
- `Schedule::every(n)` and `.starting_after(t)` shape when the rows run: `starting_after(1)` leaves the first tick of each period free.
- `Sim::counters()` reports decisions, commands, refusals, truncations and row errors of every system. They are not state.

## Add a command

A command is the only way for a player, the UI or an AI to change the world. In `sim/commands.rs` (see `SetTaxRate`):

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloseRoute {
    pub route: RouteId,
}

impl Command for CloseRoute {
    // Stable name, written in every command log. Never rename it.
    const KIND: &'static str = "sandbox.close_route";

    // Which bytes of the payload are rows or content, so that an order waiting in a save
    // can follow them (below). `RowRaw(Fixed("route"))` is a packed id of the route table.
    const PAYLOAD: PayloadSchema = PayloadSchema::Declared(PayloadLayout::from_static(&[
        FieldKind::RowRaw(RowTable::Fixed("route")),
    ]));
    // Every refusal is in `validate`, so the engine keeps no copy of the world to restore.
    const APPLY_NEVER_REFUSES: bool = true;

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.route.to_raw());
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(CloseRoute { route: id_from_raw(input.read_u64()?) })
    }

    // Runs twice: at submission against a snapshot (for UI feedback) and again at the tick
    // boundary against the current state, which is the authority.
    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> { /* ... */ }

    // Applies the command. With `APPLY_NEVER_REFUSES` it must not return `Err`.
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> { /* ... */ }
}
```

Then register it: `builder.register_command::<commands::CloseRoute>()?` in `assemble`.

- Keep one `check` function that both `validate` and `apply` call. The sandbox does this with its `Act` trait, so that the AI, which sends the same commands, is held to exactly the rules the player is.
- A refusal is a `Denial` with a localisation key and parameters (`Denial::new("route.not_yours").with_param(...)`), not a string. The UI turns it into text and into a tree of "why not" causes; add the key to the game's text.
- The payload encoding is part of the command log and of replays. Changing it breaks old replays; add a new command `KIND` instead.
- The issuer is a plain `u32` the game assigns meaning to. The engine only orders by it and keeps the idempotency mark per issuer.
- `APPLY_NEVER_REFUSES` (default `false`) saves the copy of the world that restoring a refused command needs. Set it only when every condition to refuse on is in `validate`: if `apply` returns an error all the same, the state may be half written and the simulation halts (`TickError::CommandApplyRefused`). The command is in the log by then, as it is when `apply` panics, so the replay of the crash bundle reaches the same failure.
- `PAYLOAD` declares the references in the encoded bytes. Give the save registry the layouts and a function that says which row an issuer speaks for: `registry.declare_command_payloads(sim.command_registry(), remap_issuer)` (see `SandboxGame::content_registry` in `sim/mod.rs` and `remap_issuer` in `sim/commands.rs`). A load into changed content or moved rows then rewrites the waiting orders, the owners of open choices and the applied marks; a migration step must not rewrite those owners itself. A command that declares nothing is refused by such a load (`save.unmappable_command`).

### Preview a command

`Sim::preview` runs the real `validate` and `apply` on a copy of the world and returns what would change. Nothing is written to the simulation:

```rust
let command = SetTaxRate { country: italy, rate: Fx::from_ratio(25, 100) };
let report = sim.preview(issuer_of(italy), &command)?; // a refusal is the command's `Denial`
report.changes;   // cells the command would write
report.random;    // true when it drew random numbers, so the real run may differ
```

The report covers the immediate effect only, not what later ticks do with it. `preview_on` does the same from a `Snapshot`. Put a command's checks in `validate` and its effects in `apply`, and preview needs no code from you.

### Commands from a system (the AI)

A decide system sends a command with `out.command(issuer, command)` (see `sim/ai.rs`). The command does not run in that tick: it runs at the **next tick boundary**, in the engine's *internal lane*, after the commands that came from outside, in `(system, issuer, emission order)` order. It is validated against the state of that boundary, applied if it passes, and logged with the system as its source (`CommandSource::Internal`), exactly like a player's command, so an order the rules refuse is a `Rejected` record with its reason, not a vanished effect, and costs the tick nothing.

- The AI's decisions therefore take effect one day after they are made. A system must not assume otherwise; the order is checked again when it runs.
- The system needs no table access for the commands it sends: commands run with the rules' own access, not the system's. Declare only what the system itself reads.
- An AI that is to back off from refused orders has its commands say that they went through: see [the AI recipe](#add-an-ai-goal-or-profile).
- An internal command has no idempotency key (`seq` in the log is its position among the internal commands of that boundary) and a replay never feeds it: the simulation derives it again, and `verify_replay` checks that it derives exactly what was recorded (the replay keeps them apart in `Replay::derived`).
- While it waits for its boundary the command sits in the world's event queue (kind `EventKind::INTERNAL_COMMAND`, reserved), so a save taken in between carries it and the world hash covers it. A system other than a [row system](#decide-row-by-row) that asks for more than `SimConfig::internal_commands_per_system` commands in one tick has the excess refused with `engine.internal_queue_full`.

## Add an observed column

An actor, computer or player, does not read the world as it is. It reads **knowledge**: its own rows live, what it can see live, and everything else as news that is as old as the way takes. A column takes part in this when it is marked `#[observed]`. The engine then keeps its recent past once for all actors, in an ordinary table `<name>_frames`: one frame every 4 ticks, the last 32 of them (128 days). The frames are state, so they are hashed, saved and queried like any table. The API is in `parva_sim::knowledge` (`cargo doc -p parva_sim --open`).

Only a `kind = Static` table can have observed columns. The sandbox observes eight (seven in `sim/tables.rs` and the price of a good in `sim/econ/tables.rs`); here is how `province.development` is wired, and another column or table is wired the same way.

1. **Mark the column.** The derive adds the row, id and table types of the frames (`ProvinceFrameTable`) and a typed key per column (`ProvinceTable::DEVELOPMENT`, `ProvinceTable::BY_OWNER`).

   ```rust
   /// How developed the province is: it raises what its workplaces make and
   /// sets the room for workers they can have. Without the `market` module it
   /// is also the monthly tax base.
   #[observed]
   pub development: Fx,
   ```

2. **Give the world the frames.** Call `ensure_frames::<ProvinceTable>(&mut world)` when a world is created, after its rows (`sim/setup.rs`), and after a load (`complete_loaded` in `sim/mod.rs`). Frames that are there are kept. A load builds them for as many rows as the save has, at many times the memory of the rows, so hold the table to the size the game gives it: `TableRegistry::set_row_count` for a fixed one (`province`, one per map province), `set_max_row_count` for an upper bound, and a check of your own before `ensure_frames` where the loader cannot know the exact size (`check_countries`).
3. **Save them.** `.register::<tables::ProvinceFrameTable>()?` in the save registry.
4. **Sample them.** `builder.add_system(knowledge_system::<ProvinceTable>())?`, registered after every system that writes the table, so that a frame holds the end of its tick.
5. **Declare access.** A system that reads knowledge declares the table and its frames: `.read::<ProvinceTable>().read::<ProvinceFrameTable>()`. A system that reads rules through `KnownData` must declare the frames tables of every observed table.
6. **Migrate.** Adding an observed column changes the saved format of the frames table, so it takes a new save schema and a migration step. The example adds a new observed column, `province.harbour` (a new column also gets a value where the rows are made, in `sim/setup.rs`). Do these in order, in `sim/migration.rs` unless said otherwise:

   - **Pin the step that is last today.** Every step writes `to:` a constant of its own, except the last, which writes `to: SAVE_SCHEMA` (today `m3b_to_m4a`, with `SAVE_SCHEMA` `5`). Give the old number a constant and make that step end there. Without this, raising `SAVE_SCHEMA` turns it into a step from 4 to 6: the new step never runs, and saves older than the old schema no longer load.

     ```rust
     const M4A_SAVE_SCHEMA: u32 = 5;
     // in m3b_to_m4a: `to: M4A_SAVE_SCHEMA,` instead of `to: SAVE_SCHEMA,`
     ```

   - **Raise `SAVE_SCHEMA`** (to `6`) and write the new step from the old number to it. It drops `province_frames` and adds it again empty; the column of the table itself is added as usual:

     ```rust
     pub fn add_harbour() -> Result<MigrationStep, SaveError> {
         Ok(MigrationStep {
             from: M4A_SAVE_SCHEMA,
             to: SAVE_SCHEMA,
             ops: vec![
                 MigrationOp::AddColumn {
                     table: "province".to_owned(),
                     column: "harbour".to_owned(),
                     default: CellValue::Fx(Fx::ZERO),
                 },
                 MigrationOp::DropTable { table: "province_frames".to_owned() },
                 MigrationOp::AddTable { table: DocTable::from_table(&ProvinceFrameTable::new())? },
             ],
         })
     }
     ```

   - **Register it** after the others, in `save_tables` (`sim/mod.rs`): `.add_migration(migration::add_harbour()?)?`.

   `ensure_frames` fills the empty table after the load, so for the first 128 days such a save has news that look fresher than they are. A migration that reorders the rows of an observed table, or of a table an observed relation points at, drops and adds the frames the same way: they are addressed by slot and are not moved. Check that the saves in `tests/fixtures/` still load (`sandbox run --headless --years 1 --from-save <FILE>`). The tests of `tests/save_compat.rs` that name the current schema number move with it.

**Who knows what** is the game's rule, a `KnowledgePolicy` (the sandbox's is `CountryKnowledge` in `sim/knowledge.rs`):

| Method | Says |
|---|---|
| `owns(observer, table, row)` | the row is the observer's: every column is read as it is |
| `sees(observer, table, row)` | the observed columns of the row are read as they are (a neighbour) |
| `public(table, column)` | everybody knows the column |
| `delay(observer, table, row)` | the ticks news of the row takes; `None` reads as the oldest frame |

`parva_map::travel::TravelMatrix` gives the cost of the way between any two regions of a map, which the sandbox turns into the delay (`MapRoutes::news_days`).

**Read through a view.** A decide system makes an `ActorView`, the presentation a `PlayerView`. Neither has a way to a table: a cell that is not observed cannot be asked for as news, and what is not known reads as such.

```rust
let view = ActorView::new(ctx, Observer::new::<CountryTable>(id), &knowledge);
let owner = view.known(ProvinceTable::OWNER, province)?; // `Known<CountryId>`: value, age, source
match owner.value() { Some(country) => { /* as of `owner.age()` ticks ago */ } None => { /* unknown */ } }
let mine = view.owned_by(ProvinceTable::BY_OWNER, id)?;  // its own rows
```

`KnownData` lets rule-language expressions read the same view. `TruthView::for_devtools()` is the one named way to the truth, for developer tools. The protection is against reading the truth by accident: a decide system also holds its context, which reads every table it declared, so keep what chooses and scores in functions that take the view alone.

Check with: `cargo test -p sandbox`; `sandbox explain <replay> --actor country=0` lists the cells the rules read with their source and age. A new observed column or table moves the golden hashes, because the frames are part of the world.

## Add an AI goal or profile

The computer-played actors of the sandbox are built on `parva_ai`. **Code offers what an actor could do; content says how much each of those is worth.** So a new character is content, and a new kind of goal or action is a little code and then content.

### A profile

An `ai_profile` is a definition like any other; the sandbox's three are in `content/base/ai_profiles.jsonc`, and a country definition names one with `profile` (required). A mod can give a country a character of its own without any code; the mod's own profile is named with its namespace:

```jsonc
// my_ai/layer.jsonc
{ "namespace": "my_ai" }
```

```jsonc
// my_ai/profiles.jsonc
{
  "definitions": [
    { "kind": "ai_profile", "id": "raider", "data": {
        "goals": {
          "conquer": {
            "priority": "100 + actor.army_strength - rival.army_strength",
            "when": "rival.army_strength < actor.army_strength",
          },
        },
        "actions": {
          "declare_war": { "when": "actor.army_strength >= 50 and sense.roll < 40", "score": "10" },
          "march": { "when": "site.owner != actor", "score": "100000 - sense.distance" },
          "return_home": { "score": "1" },
        },
    } },
    { "op": "patch", "kind": "country", "id": "fra", "patch": { "profile": "my_ai:raider" } },
  ],
}
```

```bash
sandbox validate --content games/sandbox/content/base --content my_ai
```

- A goal is adopted while `priority` (times `weight` percent) is positive and `when` holds; it lapses after `lifetime_days` (default 360). An action is ordered while `score` is positive and `when` holds, best first.
- An action or goal that a profile does not name is never taken.
- Expressions read what the actor **knows**. In the sandbox `actor` is the country, `rival` the other country, `site` the province of a candidate and `sense.<name>` the numbers the game works out (`Sense` in `sim/ai.rs`). Those three scopes exist in profiles only; `validate` refuses them elsewhere.
- `budget` lowers the ceilings of a turn and `backoff` sets how long a refused order waits.

The sandbox's actions are `raise_tax`, `lower_tax`, `declare_war`, `march`, `return_home`, `build` and `invest`. `invest` (the command `sandbox.invest`) pays to give a workplace room for more workers; it is offered for one workplace of each good in each market the country has land in, and only by a build with the market. Its numbers are `sense.price` (the price of the good there as a multiple of its base price), `sense.shortage` (the share of what was asked for that was not on offer in the last turn) and `sense.investing` (investments under way).

### A goal

A goal kind or an action is an entry of the game's `Vocabulary` (`sim/ai.rs`). Append it and give it a constant for its index:

```rust
/// Index of the goal `defend`.
pub const DEFEND: u32 = 1;

goals: &[
    GoalKind { name: "conquer", target: Some("rival") },
    GoalKind { name: "defend", target: Some("rival") },
],
```

Offer it in the strategy turn (`Ambition::goals`, the game's `Strategist`), next to the one that is there:

```rust
if offers.wants(DEFEND) {
    for rival in &self.neighbours {
        let offer = GoalOffer::new(DEFEND)
            .at(TaggedRow::of(*rival))
            .feature("opinion", opinion_of(turn, self.me, *rival)?);
        if !offers.offer(offer)? {
            break;
        }
    }
}
```

The `conquer` half of that function must then skip only itself when the profile does not want conquest (it returns early today). Then a profile names it: `"defend": { "priority": "rival.army_strength - actor.army_strength" }`.

A goal does nothing by itself. The operation turn (`Government`, the game's `Operator`) says where each goal stands (`progress`) and offers actions, which read the goals. A new **action** is an `ActionKind` in the vocabulary, an `ActionOffer` in `actions`, an arm of `order` that sends a command, and, with `Confirm::ByCommand`, a call of `parva_ai::confirm` in that command's `apply`. Without that call every order counts as refused and waits longer each time.

The steps that wire a game to the framework (tables, saves, the two row systems) are listed in the crate documentation (`cargo doc -p parva_ai --open`) and in `crates/parva_ai/tests/common`, a small game wired that way. Saves refer to goal kinds and actions by name, so adding and reordering them keeps older saves loadable.

Check with: `sandbox validate`, rule tests of the profile (`content/rule_tests/ai_profiles.jsonc`), `sandbox explain <replay> --actor country=<SLOT>` for why an actor chose what it did, and `sandbox lab run games/sandbox/lab/ai-behaviour.jsonc --out <DIR>` for how the computer's countries behave over many seeds.

## Add a resource

Systems are plain function pointers and cannot capture what they need: the compiled content, the map. Give it to the simulation as a **resource**:

```rust
pub struct Rates { /* compiled from the content */ }

impl Resource for Rates {
    const NAME: &'static str = "mygame.rates";
    // Equal fingerprints mean equal data; the game writes it into save and replay headers.
    fn fingerprint(&self) -> [u8; 32] { /* ... */ }
}

builder.resource(Arc::new(rates))?;                       // in `assemble`
Access::new().resource::<Rates>().write::<CountryTable>() // in a system's declaration
let rates = ctx.resource::<Rates>()?;                     // in the system, an effect or a handler
```

- A resource lives in the `World` next to the tables, so a `Snapshot` carries the very resources that were current when it was taken: a UI or an explain tree reading a snapshot sees the content of *that* moment, even after the live simulation moved on. `Snapshot::resource::<R>()` reads it.
- It is **not state**. It is left out of the world hash, the canonical bytes and every save, and a loaded world has none until `SimBuilder::build` binds the game's. Which content a world was built from is told by the fingerprints in the headers of its saves and replays, not by the world.
- It is immutable. The one tolerated interior state is a pure memo of a function of the resource itself (the sandbox's route cache in `sim/map.rs`): it may change how long an answer takes, never the answer.
- A borrowed resource holds the context borrowed. An effect that must write a table with it first reads what it needs from the resource, lets the borrow end, and only then calls `table_mut` (see `Step` in `sim/systems.rs`).

## `ApplyCtx` and the tick's snapshot

The effects and exclusive systems of the Apply phase see the **live** state, left by what ran before them, not the snapshot the Decide phase read. The engine deliberately does not keep the tick's snapshot alive through Apply: while a snapshot shares a chunk, every write to that chunk copies it, and a tick that holds one through all its effects pays for it everywhere. What an effect needs from "the moment of the decision" it is handed by the system that emitted it (a value computed in Decide and stored in the effect). Commands are the other way round: they do not see the Decide snapshot either; they validate against the state of their own boundary, which is why an AI order is checked again when it runs. If a use case ever needs the old state in Apply, an opt-in `Access` declaration is the place to add it; none exists today.

Check with: the tests in `games/sandbox/tests/commands.rs` show how to submit commands and assert a denial; a replay that contains the command (`run` with commands, `replay`) must reproduce.

## Add an event

There are two sorts. A **content event** is data; an **event kind** is Rust code for something the content cannot express.

### Content events

The engine has the content kinds for events (`EventContent`, `RecurringContent`), so a game that has registered them (`kinds()` in `sim/content.rs`, and `ContentCompiler::with_events`) adds an event without any code. From `content/base/events.jsonc`:

```jsonc
{ "kind": "event", "id": "peasant_demands",
  "data": {
    "title": "event.peasant_demands.title",
    "scope": "actor",              // fires for a row of this scope
    "triggered_only": true,        // never drawn; another event starts it
    "choice_timeout_days": 30,
    "default_option": "concede",   // taken when nobody answers in time
    "options": [
      { "id": "concede", "label": "event.peasant_demands.concede", "ai_weight": "3",
        "effects": [
          { "op": "add", "target": "actor.treasury", "value": "-40" },
          { "op": "add", "target": "actor.stability", "value": "10" },
        ] },
      { "id": "suppress", "label": "event.peasant_demands.suppress", "ai_weight": "1",
        "effects": [
          { "op": "add", "target": "actor.treasury", "value": "-10" },
          { "op": "add", "target": "actor.stability", "value": "-8" },
          { "op": "trigger_event", "id": "uprising", "delay_days": 90 },
        ] },
    ],
  } }
```

An event that is drawn instead has a `trigger` and either `chance` (per pulse) or `mtth` (mean time to happen, in days), and may set `delay_days`, `cooldown_days` or `once`. A `recurring_action` runs `effects` every `every_days` days for every row its trigger holds for (`recurring.jsonc`). Effects may write only the columns the game's rule schema declares writable. Add the text keys to the layer's translations, check with `sandbox validate`, and test the rule with [`test-rules`](cli.md#sandbox-test-rules-path).

The game's side is `parva_rules::event`: it builds an `EventRuntime` from the compiled set and an `EventBinding` (how to read the game's tables, who owns a row, who is an AI), registers it as a resource and calls `install`. Fired events go to the `event_history` table, open choices to `pending_choice`, and answering one is the engine's `ChooseOption` command, for players and the AI alike. `install` adds neither table: add `EventHistoryTable` and `PendingChoiceTable` to the new world and register both in the save registry, as you do your own tables.

### Event kinds

An event kind is a number with a handler. Use small numbers; the top of the range (`u32::MAX - 6` to `u32::MAX`) is the engine's. The sandbox's peace is one (`sim/events.rs`):

```rust
pub const EVENT_PEACE: EventKind = EventKind(1);

EventHandler::new(
    EVENT_PEACE,
    "make_peace",
    Access::new().write::<CountryTable>(),
    make_peace, // fn(&mut ApplyCtx<'_>, &[u8]) -> Result<(), SystemError>
)
.with_payload(peace_layout())
```

- `builder.add_event_handler` registers the only handler of a kind; `builder.subscribe` adds one of several. Subscribers run in registration order and may filter (`with_filter`).
- A tick runs the events due at it in `(order_key, insertion)` order. `ctx.schedule_event(tick, order_key, kind, payload)` queues one; `ctx.publish(kind, order_key, payload)` queues it for the current tick. A save holds at most `1048576` queued events (`Limits::max_events`): a world that queues more cannot be saved. A system that schedules or cancels events declares the kinds (`Access::schedules`, `Access::events`).
- The queue is part of the world, so saves carry it. Declare the payload layout (`with_payload`) so that a load into changed content or moved rows can rewrite the references inside it:

```rust
fn peace_layout() -> PayloadLayout {
    let country = || FieldKind::RowRaw(RowTable::Fixed("country"));
    PayloadLayout::plain(vec![country(), country()])
        .with_order_key(KeyHalf::Plain, KeyHalf::Row("country"))
}
```

  A queued event of a kind that declared nothing refuses a load that has to rewrite references, unless the save registry declares the kind plain or a migration step maps it.
- `ctx.notify(Notification)` tells the presentation something happened. Notifications are not state.

## Add a process

Work that takes time (a building, a research) is a row of the engine's `process` table: progress grows by a rate, and the completion is a scheduled event, so nothing walks the processes each tick. A **cooldown** is a row saying that a key of some row is not ready before a tick. The sandbox's construction (`sim/construction.rs`, `Build` in `sim/commands.rs`) is the example:

```rust
// In the command: start the work (the step that can still refuse), then pay.
ctx.start_process(ProcessSpec::new(province_ref(self.province), PROCESS_BUILD, BUILD_WORK, rate))
    .map_err(cannot_start)?; // a `Denial`

// When it completes, a subscriber applies the result and starts the cooldown.
let done = Completed::decode(payload)?;
// ... develop the province ...
ctx.start_cooldown(done.owner, COOLDOWN_BUILD, BUILD_COOLDOWN_DAYS)?;
```

To wire it up:

1. Add the framework tables to the new world (`add_framework_tables`) and register them in the save registry.
2. Call `register_processes(&mut builder)`, subscribe your handler to `EventKind::PROCESS_COMPLETED`, and add `cooldown_sweep()` to the systems. The subscriber sees the completion of every process, so it returns early unless `done.kind` and `done.owner.table` are its own. Its `Access` names every table it writes, including `write::<CooldownTable>()` when it starts a cooldown.
3. Declare `process_access()` wherever a process is started, re-paced (`ctx.set_rate`) or cancelled (`ctx.cancel_process`).
4. Check a cooldown in the command's `validate` (`check_cooldown`, which gives a `Denial` with the tick it is ready at).

Both kinds of key (`ProcessSpec::kind`, the cooldown key) are saved as written: use fixed numbers of the game, not content indices, which move when content is reordered.

The same framework has named groups of rows (`group`) and the record of which content template a row came from (`template_origin`).

## Add a content kind

A kind is a Rust type; its JSON Schema is generated from it. In `sim/content.rs`:

```rust
/// A kind of trade route (kind `route_type`).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RouteTypeDef {
    /// Localisation key of the name.
    pub name: TextKey,
    /// Goods it carries per month.
    #[schemars(range(min = 1, max = 1000))]
    pub capacity: i64,
}

pub const KIND_ROUTE_TYPE: &str = "route_type";
```

Register it in `kinds()`:

```rust
KindRegistry::new()
    .register::<CountryDef>(KIND_COUNTRY)?
    // ...
    .register::<RouteTypeDef>(KIND_ROUTE_TYPE)
```

Use the field types of `parva_content::types` for values the pipeline must understand: references to other definitions, `ConditionExpr` and `NumberExpr` (rule-language expressions, compiled and type-checked at build time against the game's rule schema), `EffectList`, and `TextKey`. Plain `serde` and `schemars` attributes (`range`, `length`) become schema constraints and validation errors with codes such as `content.invalid_value`.

Then:

1. Add a file under `games/sandbox/content/base/` with `{ "definitions": [ { "kind": "route_type", "id": "road", "data": { ... } } ] }`. JSONC: comments and trailing commas are allowed.
2. Make the runtime read it: compile the definitions into the `Runtime` that systems consult (`content::register`, `runtime_of`), because systems are plain function pointers and cannot capture content.
3. Keep `deny_unknown_fields`, so a typo in a content file is an error with a `file:line:column` and not a silent no-op.

Check with: `sandbox validate` (the new kind appears in the summary line), `sandbox schema content --format json` (the new schema is there, generated from the type), and a mod layer that `patch`es a definition (`games/sandbox/content/mods/test_mod` is the example): `sandbox validate --content <base> --content <mod>`.

Mods change the content fingerprint, which is written into saves and replays; a replay recorded with one set of layers refuses to run with another unless you pass `--ignore-identity`.

## Add a good or a recipe

Goods, recipes and strata are content, so a mod adds to the economy without any code. The base definitions are `content/base/goods.jsonc`, `recipes.jsonc` and `strata.jsonc`. This layer adds salt, the recipe that makes it, and makes the burghers ask for it:

```jsonc
// salt/layer.jsonc
{ "namespace": "salt_mod" }
```

```jsonc
// salt/salt.jsonc
{
  "definitions": [
    { "kind": "good", "id": "salt",
      "data": { "name": "good.salt.name", "base_price_permille": 500, "opening_stock": 20 } },
    { "kind": "recipe", "id": "salt_pan",
      "data": {
        "name": "recipe.salt_pan.name",
        "outputs": [{ "good": "salt_mod:salt", "amount_permille": 1000 }],
        "placement": "rotating",
        "posts_permille_per_development": 3000000,
      } },
    { "op": "patch", "kind": "stratum", "id": "burghers",
      "patch": { "needs": [
        { "good": "grain", "amount_permille": 1000 },
        { "good": "cloth", "amount_permille": 400 },
        { "good": "wine", "amount_permille": 500 },
        { "good": "salt_mod:salt", "amount_permille": 100 },
      ] } },
  ],
}
```

```text
# salt/l10n/en/content.ftl
good-salt-name = Salt
recipe-salt_pan-name = Salt pan
```

```bash
sandbox validate --content games/sandbox/content/base --content salt
sandbox run --headless --years 1 --content games/sandbox/content/base --content salt
```

- The `patch` gives the whole `needs` list: it replaces the old one.
- **Amounts are per million people a month**, in thousandths of a unit: what a million workers use and make (`recipe`), what a million people ask for (`stratum`). A good's `base_price_permille` is thousandths of gold per unit, and `opening_stock` is in units.
- A recipe takes `inputs` (at most 8) and `outputs` (1 to 8); the first output is the good the recipe counts for when the AI weighs an investment. `placement` is `every_province` or `rotating` (the rotating recipes take turns over the provinces of a market). `posts_permille_per_development` is the room for workers a province has per point of development.
- The `share_permille` of all strata add up to `1000`. The content may define at most 64 goods, 32 recipes and 8 strata.
- Where a price heads is the business of `price_modifier` definitions (`content/base/modifiers.jsonc`): they apply to every good, and may read `market_good.supply`, `.demand`, `.traded`, `.good` and `.market`.
- A new game builds the cohorts and workplaces from these definitions. A save that already has the economy and is loaded with a new good gets its rows in every market with nothing in stock, but no workplace of a new recipe and no cohort of a new stratum: those are made only when the economy is first filled.

Check with: `sandbox validate`, then `sandbox query <save> --table market_good --where "market_good.good == 6"` on a save of the run (`--save-out`): a good is its content index, and salt comes after the six of the base game.

## Turn an economy module off

The sandbox's economy is four cargo features of the game, all on by default (`economy` names them together):

| Feature | Needs | Without it |
|---|---|---|
| `population` | | no births, deaths or moves |
| `production` | | nobody works and nothing is made; `market` and `trade` are off too |
| `market` | `production` | nothing is bought or paid, prices stand, taxes are those of development again; `trade` is off too |
| `trade` | `market` | nothing moves between markets |

A build leaves a module out by not naming it. `--no-default-features` alone is the build **without any of them** (and without the client); the headless game is `--no-default-features --features economy`:

```bash
cargo run -p sandbox --no-default-features --features economy -- run --headless --years 1
cargo run -p sandbox --no-default-features --features sim,population,production -- run --headless --years 1
```

A build that leaves a module out adds a marker table to its world (`without_market`, ...), so a build with the module refuses its saves (`save.invalid`), and the other way round. The golden hashes are those of the whole economy: `cargo test -p sandbox --no-default-features --test golden` is an error that says the target requires `economy`.

A game of your own takes the primitives it uses: the workspace dependency on `parva_econ` has `default-features = false`, so name the modules (`parva_econ = { workspace = true, features = ["recipe"] }`). To make a module optional as the sandbox does, declare a feature that enables it (`games/sandbox/Cargo.toml`), keep the `#[cfg]` switches in one module (`sim/econ/mod.rs`) with an empty stand-in for the stage that is off, and register a marker table for its absence. The `features` CI job runs each combination.

## Explain a value

`explain --cell` says what wrote a cell. To say what a number is **made of**, implement `Game::derivation(snapshot, table, column, row)` and return an `ExplainNode` tree whose root is the value of the cell, worked out again from the tables and resources of the snapshot. Read only what keeps its value between the tick that wrote the cell and the tick asked about. The sandbox keeps `price_before`, `supply` and `demand` in `market_good` for this and answers for `price` (`sim/econ/explain.rs`):

```bash
sandbox explain <save or replay> --why market_good:0:price
```

A cell the game returns `None` for is `query.no_derivation`.

## Change the saved format

A save holds the tables by name, the event queue and the ids of the content it refers to. Three declarations keep older saves loadable; all of them go on the `TableRegistry` (`save_tables` and `SandboxGame::content_registry` in `sim/mod.rs`).

**Content references.** A `u32` column or payload field holding a content index must be declared, or a load cannot follow the content when it is reordered:

```rust
registry
    .declare_content_ref("group", "def", "group")?          // table, column, content kind
    .declare_content_ref("template_origin", "template", "template")?;
registry.declare_event_payloads(event_handlers)?;           // the layouts event kinds declared
set_content_ids(&mut registry, content)?;                    // parva_cli::game
```

A game whose declarations depend on the content, like the event layouts, overrides `Game::content_registry` and builds all of this there; its wrappers must forward it. With the ids in the save, a save made with other content (values tuned, definitions added or reordered) loads when every reference in it can be followed by id; event options are followed by id as well. It is refused when something it still refers to is gone, and also when:

- an event of a kind that declared no payload layout, and is not declared plain, waits in the queue;
- an order waits in the queue whose command declared no payload layout, or one of whose references is gone ([`PAYLOAD`](#add-a-command));
- a content item is now scoped to another table than when the save was written.

A migration step can lift these (`MapEvents` for a queued event, `AcceptScopeChange` for a scope). A save that was made before orders were keyed by system name needs `KeyQueuedCommands` with the names of that build's systems in their registration order (`m2_to_m3b` in `sim/migration.rs`); without it the old numbers are read as keys. Without one, resume with the content the save was made with; for a queued event, saving at another tick also avoids it. The exit codes are in [`sandbox run`](cli.md#sandbox-run), the full rules in [`parva_save`](../crates/parva_save/README.md).

**Migrations.** When tables or columns change, raise the save schema and add one step from the old one. A step is a list of `MigrationOp`s on the raw document: add, drop, rename or map columns and tables, move rows, rewrite queued events, supply content ids, accept old content or map fingerprints. From `sim/migration.rs`:

```rust
Ok(MigrationStep {
    from: 1,
    to: M2_SAVE_SCHEMA, // 2
    ops: vec![
        MigrationOp::DropTable { table: "setup".to_owned() },
        MigrationOp::AddColumn {
            table: "country".to_owned(),
            column: "treasury_history".to_owned(),
            default: CellValue::Series(Vec::new()),
        },
        add(&OpinionTable::new())?, // MigrationOp::AddTable
        // ...
    ],
})
```

```rust
registry
    .set_save_schema(migration::SAVE_SCHEMA)?
    .add_migration(step)?;
```

Only the last step of the chain is written `to: SAVE_SCHEMA`; every earlier one ends at a constant of its own. Before you add a step, give the target of the one that is last a constant, as in [Add an observed column](#add-an-observed-column).

Loading is strict: a column a step forgot or left behind is an error, never skipped or defaulted. Keep a save written by the old build as a fixture and test that it loads (`tests/save_compat.rs`, `tests/fixtures/m1/`). Replays are not migrated: they demand the content and code of the recording. [`parva_save`](../crates/parva_save/README.md) documents every rule.

## Add a UI definition

Screens, styles, theme colours and bindings are content of their own, in `ui/*.jsonc`, with the content kinds `ui_screen`, `ui_style`, `ui_theme` and `ui_binding`. They add, patch and template like other definitions. The sandbox's are in `games/sandbox/content/ui`; a mod carries its own in `<layer>/ui/`, with a `layer.jsonc` beside them. This layer recolours one theme token:

```jsonc
// my_mod/ui/layer.jsonc
{ "namespace": "my_mod" }
```

```jsonc
// my_mod/ui/patch.jsonc
{
  "definitions": [
    { "op": "patch", "kind": "ui_theme", "id": "sandbox_colors",
      "patch": { "colors": { "good": "#66ccff" } } },
  ],
}
```

Run it with `cargo run -p sandbox -- --play --ui-layer my_mod` (or `--content` for a layer that also has rules). A definition that does not compile is reported with `file:line:column`; `validate` does not check `ui/`.

In a screen, a widget names its text key, its bindings and its action:

```jsonc
{ "kind": "button", "id": "tax_up", "props": { "width": 130 }, "text": { "key": "tax-up" },
  "enabled": "can_tax_up", "on_click": { "action": "set_tax", "args": { "up": 1 } } }
```

In the sandbox, an expression of a UI definition that reads `province.*` or `country.*` reads what the player's country knows, not what is: a foreign value is as old as its news, and one that is not known reads as the rule language's default (`0` for a number).

A binding is a named rule-language expression (`{ "kind": "ui_binding", "id": "can_tax_up", "data": { "expr": "ui.can_tax_up" } }`), evaluated again only when something it reads changed. The game's Rust side maps action names to `ActionId`s (`Ui::register_action`), may add widget kinds (`Ui::register_widget`, which needs a rebuild) and drives a `UiPipeline` of `parva_app` (`src/client/panels.rs`).

## Add translations

Translations are Fluent files under `<layer>/l10n/<locale>/` (or `<layer>/l10n/<locale>.ftl`); later layers override earlier ones. A content definition names a text key, and the message is that key with its dots turned into hyphens:

```text
# event.peasant_demands.title
event-peasant_demands-title = Peasant demands
event-peasant_demands-body = The peasants of { $country } set down their demands. The crown must answer.
event-peasant_demands-concede = Concede
```

The body is the exception in the sandbox: an event names it with `description`, and without one the sandbox client looks for `event.<id>.body`, which is why `peasant_demands` has a body above without naming it. A namespaced mod should set `description`: the fallback would contain the `:` of the id.

`en` is the base locale (`Game::base_locale`). When the layers hold any translation, `validate` reports a content text key the base locale lacks as an error, and missing messages of another locale as warnings. Texts may use the markup `[b]`, `[i]`, `[c=token]`, `[icon=name]` and `[link=target]`; parameters are escaped, so only a translator adds markup. Placeables and calls (`{ … }`, `NUMBER( … )`, select variants) may nest at most 8 levels deep (`parva_l10n::MAX_PLACEABLE_DEPTH`); a file that goes deeper is reported and not loaded. A message may hold at most 100 placeables, counting those of the messages and terms it refers to; past that it is not shown (the next locale of the chain, then the key) and is listed with its position, by `validate` when it happens without parameters and by `Localization::format_errors` when it happens in the game. `validate` spends work on this check in proportion to the size of the translations, and reports what it could not check. Number literals have at most 18 decimals, and `NUMBER()` honours at most as many fraction digits and at most 21 integer digits. The function name `PARVA_LITERAL` is reserved: the engine uses it to hand Fluent a select on a literal. An entry (a message or a term with its attributes) holds at most 16 KiB (`parva_l10n::MAX_ENTRY_BYTES`) and a call at most 32 arguments, counting those of the calls written inside it (`parva_l10n::MAX_CALL_ARGUMENTS`); the value of a named argument is a string or a number, as Fluent's syntax has it, not a reference or a call. An entry that breaks one of these is reported and skipped. Together with the ceiling they hold what one formatting can ask for to about 50 MB. The sandbox client ships `en` and `tr`; a new locale also goes into `LOCALES` in `src/client/strings.rs`.

## Embed the host

A client built on `parva_app` gets the host from the app loop. Code that drives `parva_host` itself uses `Host` (your own loop calls `frame`) or `Session` (a thread).

**Pause when a decision waits.** A `PauseCondition` is a read-only look at the world that names, as keys, what waits for somebody. At the first tick after which a new key is there, the host runs no further tick, pauses and reports `Status::Held`. The simulation, hashes, saves and replays are the same with or without it.

```rust
use parva_host::{Host, HostConfig, PauseCondition, PauseMemory, Speed, Status};
use parva_sim::{PendingChoiceTable, RowId};

let condition = PauseCondition::new(|world, waiting| {
    if let Some(pending) = world.table::<PendingChoiceTable>() {
        waiting.extend(pending.ids().map(RowId::to_raw));
    }
});
let mut host = Host::new(sim, HostConfig::default())?;
host.set_pause_condition(Some(condition), PauseMemory::default());
host.request_speed(Speed::running(30).expect("a valid speed"), None);
// ... host.frame(elapsed) in your loop ...
if let Status::Held(hold) = host.status() {
    // Show the decision. Once it is answered, go back to the old speed.
    host.request_speed(hold.resume, Some(&hold));
}
```

Player controls use `request_speed`, which leaves a hold the player has not been shown in force; `set_speed` ends any hold. An app uses `HostHandle::set_pause_condition` and `HostHandle::request_speed`. The sandbox pauses only for the countries a player plays (`src/client/event_pause.rs`).

**Window and font.** `AppConfig::ui_font_family` names the font family of the interface (installed, or registered by the module in `build`); without it the system UI font is used. `AppConfig::surface_size` draws into a fixed number of pixels at interface scale 1, for measurements.

**Configuration and files.** `EngineConfig` reads `config.jsonc` in the config directory and `key=value` overrides; an unknown key is an error. `UserDirs` finds the config, data, cache and log directories of a game by platform convention, under `--data-dir`, or beside an executable marked `portable`. The configuration cannot change the world hash.

**Run mode and content swap.** `Mode::Dev` allows the development tools, `Mode::Release` refuses them. To pick up changed content while a game runs, implement `Game::bind_content` (turn a `ContentDb` into the resources your systems read, as a `ContentSwap`), prepare a `PendingSwap` and give it to `Host::swap_content`. It applies at a tick boundary; content that adds, removes or reorders definitions is refused.

## Add a CLI command

Commands live in `crates/parva_cli/src/cmd/`.

1. Add a module with its clap arguments, its `result` type (deriving `Serialize` and `JsonSchema`) and a function that returns `Done<T>` (a result, an error, or both).
2. Add it to `GameCommand` (needs a game) or `ToolCommand` (needs none) in `cmd/mod.rs`, and to `OutputCommand` in `cmd/schema.rs` so that `schema output <command>` publishes its output schema.
3. Every failure must be a code from `crates/parva_cli/src/codes.rs`. Add a new code to the `CATALOGUE` (sorted by name) with an exit code from `exit.rs`; never reuse or repurpose an existing code. Update [error-codes.md](error-codes.md) and [cli.md](cli.md).
4. Add a snapshot test in `crates/parva_cli/tests/cli_json.rs`; the tests assert that the output validates against the published schema and that every failure has a catalogue code.

Keep the rules that scripts rely on: `--format json` prints one document and nothing else, `0` means success, and no command prompts.

## Add a crate

1. Create `crates/<name>/` with a `Cargo.toml` that uses `[package]` fields from the workspace, `[lints] workspace = true`, and a `README.md`.
2. Decide its layer. A crate in layer 0 to 3 goes into the `LAYERS` table in `xtask/src/main.rs`, carries `#![deny(clippy::float_arithmetic)]` at its root if it holds simulation state or logic, and may not depend on presentation crates.
3. Add it to `[workspace.dependencies]` in the root `Cargo.toml` so that other crates can name it.
4. Run `cargo xtask check-layers`, then the full gate in [CONTRIBUTING.md](../CONTRIBUTING.md). New dependencies need a permissive licence (`deny.toml`).

## Add a map

Author a source directory (`provinces.png`, `provinces.jsonc`, optional `adjacency_overrides.jsonc` and `geography.jsonc`), check it with `parva bake-map <dir> --check`, then bake with `parva bake-map <dir> -o map.pmap`. An existing artifact is replaced only with `--force`. Fix every `error[MAPBAKE_...]` (see [error-codes.md](error-codes.md#map-baker-diagnostics)); warnings are advice. The game loads the artifact through `parva_map::BakedMap`; its fingerprint goes into saves and replays through `Game::map_fingerprint`, so a new bake means older saves need an accepted fingerprint in a [migration](#change-the-saved-format). The sandbox's own pipeline is described in `games/sandbox/tools/mapsrc/README.md`.

### Geography

`geography.jsonc` adds regions, terrain, link kinds, features and a georeference. Everything is written by key:

```jsonc
{
  "regions":    [ { "key": "europe" }, { "key": "france", "parent": "europe" } ],
  "terrains":   [ { "key": "plains", "attrs": { "march_permille": 1000 } } ],
  "edge_kinds": [ { "key": "river", "attrs": { "march_permille": 1300 } } ],
  "provinces":  [ { "province": "fra_bas_rhin", "region": "france", "terrain": "plains" } ],
  "edges":      [ { "a": "fra_bas_rhin", "b": "deu_baden_wurttemberg", "kind": "river" } ],
  "features":   [ { "key": "rhine", "kind": "river",
                    "edges": [ ["fra_bas_rhin", "deu_baden_wurttemberg"] ] } ],
  "georef":     { "origin_microdeg": [-10500000, 56500000], "microdeg_per_px": [17678, 12500],
                  "projection": "plate_carree" },
}
```

These are lines in the shape of the sandbox's `map/source/geography.jsonc` (which has no `features` or `georef`); `provinces` must list every province once `regions` is used, each in a region without children. A feature kind is `river`, `strait` or `pass`. Typed and feature edges must be links of the map. The baker numbers regions, terrains, link kinds and features by key order, so game code refers to them by key. The engine gives no attribute a meaning.

For routes, `parva_map::nav` turns this into costs: a `NavMap` built once from the map, a `NavProfile` of integer per-mille factors by terrain, link kind and land/sea transition, a `Passability` saying what a mover may cross, and `NavOverrides` for what the current game state closes or reprices. `find_path` and `PathCache` take them; the sandbox does this in `sim/map.rs`.

## Add a scenario test

A scenario is a JSON file in `games/sandbox/tests/scenarios/`: a seed, content layers, the countries a player plays, and steps that order, run days and state what is expected. `tests/scenarios/tax_rate.json` and its neighbours are examples; `build_province.json` begins:

```json
{
  "description": "Developing a province costs gold at once and raises its development when the works are done, months later.",
  "seed": 1,
  "players": ["ita"],
  "steps": [
    { "do": "run", "days": 1 },
    { "do": "expect_country", "country": "ita", "values": { "treasury": "131.1" } },
    { "do": "build", "country": "ita", "province": "fra_paris", "refused": "command.not_your_province" },
    { "do": "build", "country": "ita", "province": "ita_genova" }
  ]
}
```

| Field | Meaning |
|---|---|
| `description`, `seed` | what it shows; the world seed |
| `content` | layers, base first, relative to `games/sandbox` (default: the base game) |
| `setup` | changes of the world before the first tick, which no command can make: objects named by `do` (default: none) |
| `players` | country tags handed to a player before the first step |
| `steps` | objects named by `do`, in order |

The steps are `run` (`days`), `set_tax_rate` (`country`, `rate`), `build` (`country`, `province`), `declare_war` (`country`, `target`), `move_army` (`country`, `army`, `province`), `choose` (`country`, `option`), `expect_country` (`country`, `values`), `expect_province` (`province`, `values`), `expect_army` (`country`, `army`, `values`), `expect_event` (`country`, `event`, `times`, optional `option`), `expect_choices` (`country`, `waiting`), `expect_market_good` (`market`, `good`, `values`), `expect_shortage` (`market`, `good`), `expect_needs` (`country`, `met`) and `expect_trade` (`markets`, `traded`). An order is given by its own country unless `by` names another; `refused` is the denial key it must be refused with. `army` and `option` are numbers counted from 0, not ids. An expected value is written as it prints (`"0.3"`, `true`, `12`) or as a range (`{ "at_least": "90", "at_most": "100" }`).

A `market` is named by its row (the order of the map's regions) and a `good` by its content id. `expect_market_good` reads `price`, `stock`, `supply`, `demand` and `traded`. `expect_shortage` checks that the explanation of the price adds up to it and lists a shortage that raises it. `expect_needs` expects the share of their needs met by the people of a country, weighted by head count. `expect_trade` says whether goods went from one of the two `markets` to the other since the last such step, or since the start. The two `setup` changes are `idle_workplaces` (`market`, `good`: the workplaces of the market that make the good lose their room for workers) and `give_market` (`market`, `country`: every province of the market goes to the country, so that a war can close its passages). The market steps need the economy features, which are on by default. `grain_shortage.json` and `trade_block.json` are examples.

Run them with `cargo test -p sandbox --test scenarios`. A change of the HUD or map also changes the [reference pictures](../CONTRIBUTING.md#changing-the-interface).
