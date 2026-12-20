# Extending the engine

How to add a table, a system, a command, a content kind and a CLI command. Every recipe points at working code in `games/sandbox`, the reference game; read it next to this page. Read [architecture.md](architecture.md) first for the vocabulary.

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

Then wire it up, in this order:

1. **Create the rows** where the world is built (`sim/setup.rs`, which builds the world with `World::insert`).
2. **Register it for saves**: add `.register::<tables::RouteTable>()?` to `Game::table_registry` in `sim/mod.rs`. A table missing from the registry cannot be saved or loaded.
3. **Make it visible to content**, if content expressions should read it: add `RouteTable::table_meta()` to `Schema::new(&[...])` in `sim/content.rs` (`rules_schema`).
4. **Declare access** in every system that reads or writes it (next recipe).

Check with: `cargo test -p sandbox`, then `sandbox run --headless --years 1` twice and compare the `final hash` (it must repeat), then a replay round trip (`run --replay-out`, `replay`).

Adding a table or column changes the saved format of the game. Saves made before it do not load; that is what the content fingerprint and the format version protect against.

## Add a system

A system runs on a schedule, declares which tables it reads and writes, and in its Decide phase only reads a snapshot and emits **effects**. Effects are applied later in a fixed order. In `sim/systems.rs`:

```rust
/// Monthly: routes earn their income.
pub fn trade(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let routes = ctx.table::<RouteTable>()?;
    for id in routes.ids() {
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
        let income = route.volume;
        let countries = ctx.table_mut::<CountryTable>()?;
        // ... add `income` to the right country's treasury.
        Ok(())
    }
}
```

Register it in `assemble` (`sim/mod.rs`):

```rust
.add_system(SystemSpec::decide(
    "trade",
    Schedule::monthly().staggered(),
    Access::new().read::<RouteTable>().write::<CountryTable>(),
    systems::trade,
))?
```

Rules of thumb:

- `Access` must name every table the system and its effects touch. Touching an undeclared table is a runtime error, which halts the simulation.
- `Schedule::daily()`, `monthly()`, `yearly()`; `.staggered()` spreads entities over the period (a system with 200 countries then handles a fraction of them each day).
- The `u64` passed to `emit` is the entity key; effects are ordered by `(system, entity, seq)`, so use a stable key (a row's `to_raw()`), never a loop counter that depends on iteration order of something unordered.
- For randomness use `ctx.rng(entity, purpose)`: a stateless stream keyed by tick, system, entity and a purpose number. Give every kind of draw its own purpose.
- A system that must run alone and may write directly is an *exclusive* system (`SystemSpec::exclusive`); prefer Decide systems.
- Add an **invariant** (`builder.add_invariant(Invariant::new("name", check))`) for anything that must always hold; it is checked at the end of every tick and a violation halts the run.
- To act later than today, schedule an **event** (`World::schedule_event`) with a payload written by `CanonWriter`, and register its handler with `add_event_handler(EventHandler::new(kind, "name", access, run))`. Events live in the world, so saves need no code for them. See `sim/events.rs`.

Check with: `sandbox bench --years 1` shows the new system's time under its name; `sandbox run --headless --years 1 --measure` too. Run the invariants and the determinism tests in `cargo test -p sandbox`.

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

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.route.to_raw());
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(CloseRoute { route: id_from_raw(input.read_u64()?) })
    }

    // Runs twice: at submission against a snapshot (for UI feedback) and again at the tick
    // boundary against the current state, which is the authority.
    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> { /* ... */ }

    // Applies the command. If it returns `Err` after writing, the tick restores the state.
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> { /* ... */ }
}
```

Then register it: `builder.register_command::<commands::CloseRoute>()?` in `assemble`.

- Keep one `check` function that both `validate` and `apply` call. The sandbox does this with its `Act` trait, so that the AI, which sends the same commands through `Dispatch`, is held to exactly the rules the player is.
- A refusal is a `Denial` with a localisation key and parameters (`Denial::new("route.not_yours").with_param(...)`), not a string. The UI turns it into text and into a tree of "why not" causes; add the key to the game's text.
- The payload encoding is part of the command log and of replays. Changing it breaks old replays; add a new command `KIND` instead.
- The issuer is a plain `u32` the game assigns meaning to. The engine only orders by it and keeps the idempotency mark per issuer.

Check with: the tests in `games/sandbox/tests/commands.rs` show how to submit commands and assert a denial; a replay that contains the command (`run` with commands, `replay`) must reproduce.

## Add a content kind

A kind is a Rust type; its JSON Schema is generated from it. In `sim/content.rs`:

```rust
/// A trade good (kind `good`).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoodDef {
    /// Localisation key of the name.
    pub name: TextKey,
    /// Base price.
    #[schemars(range(min = 1, max = 1000))]
    pub price: i64,
}

pub const KIND_GOOD: &str = "good";
```

Register it in `kinds()`:

```rust
KindRegistry::new()
    .register::<CountryDef>(KIND_COUNTRY)?
    // ...
    .register::<GoodDef>(KIND_GOOD)
```

Use the field types of `parva_content::types` for values the pipeline must understand: references to other definitions, `ConditionExpr` and `NumberExpr` (rule-language expressions, compiled and type-checked at build time against the game's rule schema), `EffectList`, and `TextKey`. Plain `serde` and `schemars` attributes (`range`, `length`) become schema constraints and validation errors with codes such as `content.invalid_value`.

Then:

1. Add a file under `games/sandbox/content/base/` with `{ "definitions": [ { "kind": "good", "id": "grain", "data": { ... } } ] }`. JSONC: comments and trailing commas are allowed.
2. Make the runtime read it: compile the definitions into the `Runtime` that systems consult (`content::register`, `runtime_of`), because systems are plain function pointers and cannot capture content.
3. Keep `deny_unknown_fields`, so a typo in a content file is an error with a `file:line:column` and not a silent no-op.

Check with: `sandbox validate` (the new kind appears in the summary line), `sandbox schema content --format json` (the new schema is there, generated from the type), and a mod layer that `patch`es a definition (`games/sandbox/content/mods/test_mod` is the example): `sandbox validate --content <base> --content <mod>`.

Mods change the content fingerprint, which is written into saves and replays; a replay recorded with one set of layers refuses to run with another unless you pass `--ignore-identity`.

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

Author a source directory (`provinces.png`, `provinces.jsonc`, optional `adjacency_overrides.jsonc`), check it with `parva bake-map <dir> --check`, then bake with `parva bake-map <dir> -o map.pmap`. Fix every `error[MAPBAKE_...]` (see [error-codes.md](error-codes.md#map-baker-diagnostics)); warnings are advice. The game loads the artifact through `parva_map::BakedMap`; its fingerprint goes into saves and replays through `Game::map_fingerprint`. The sandbox's own pipeline is described in `games/sandbox/tools/mapsrc/README.md`.
