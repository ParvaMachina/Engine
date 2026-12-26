# Extending the engine

How to add a table, a system, a command, an event, a process, content, a save migration, interface, translations, map data and a CLI command. Every recipe points at working code in `games/sandbox`, the reference game; read it next to this page. Read [architecture.md](architecture.md) first for the vocabulary.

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

- `Access` must name every table the system and its effects touch, every [resource](#add-a-resource) it reads and every event kind it may cancel (`Access::events(&[KIND])`). Touching an undeclared table, resource or event kind is a runtime error, which halts the simulation.
- `Schedule::daily()`, `monthly()`, `yearly()`; `.staggered()` spreads entities over the period (a system with 200 countries then handles a fraction of them each day).
- A staggered system walks only its share of the rows with the table's `ids_in(ctx.slice())`; an exclusive system or effect that writes many cells of one column does it with `Column::update_rows`, which prepares each chunk once. See `march` and `monthly` in `games/stress/src/systems.rs`.
- Keep a Decide system a pure function of its context: with `--threads` above `1` it may run beside the others, and is run again on one thread if it fails or panics there.
- The `u64` passed to `emit` is the entity key; effects are ordered by `(system, entity, seq)`, so use a stable key (a row's `to_raw()`), never a loop counter that depends on iteration order of something unordered.
- For randomness use `ctx.rng(entity, purpose)`: a stateless stream keyed by tick, system, entity and a purpose number. Give every kind of draw its own purpose.
- A system that must run alone and may write directly is an *exclusive* system (`SystemSpec::exclusive`); prefer Decide systems.
- Add an **invariant** (`builder.add_invariant(Invariant::new("name", check))`) for anything that must always hold; it is checked at the end of every tick and a violation halts the run.
- To act later than today, [schedule or publish an event](#add-an-event); for work that takes time, [start a process](#add-a-process).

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

- Keep one `check` function that both `validate` and `apply` call. The sandbox does this with its `Act` trait, so that the AI, which sends the same commands, is held to exactly the rules the player is.
- A refusal is a `Denial` with a localisation key and parameters (`Denial::new("route.not_yours").with_param(...)`), not a string. The UI turns it into text and into a tree of "why not" causes; add the key to the game's text.
- The payload encoding is part of the command log and of replays. Changing it breaks old replays; add a new command `KIND` instead.
- The issuer is a plain `u32` the game assigns meaning to. The engine only orders by it and keeps the idempotency mark per issuer.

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
- An internal command has no idempotency key (`seq` in the log is its position among the internal commands of that boundary) and a replay never feeds it: the simulation derives it again, and `verify_replay` checks that it derives exactly what was recorded (the replay keeps them apart in `Replay::derived`).
- While it waits for its boundary the command sits in the world's event queue (kind `EventKind::INTERNAL_COMMAND`, reserved), so a save taken in between carries it and the world hash covers it. A system that asks for more than `SimConfig::internal_commands_per_system` commands in one tick has the excess refused with `engine.internal_queue_full`.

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
- an internal command (an order of the AI or of a system) waits in the queue;
- a content item is now scoped to another table than when the save was written.

A migration step can lift each of these (`MapEvents` for a queued event, `AcceptScopeChange` for a scope). Without one, resume with the content the save was made with; for a queued event, saving at another tick also avoids it. The exit codes are in [`sandbox run`](cli.md#sandbox-run), the full rules in [`parva_save`](../crates/parva_save/README.md).

**Migrations.** When tables or columns change, raise the save schema and add one step from the old one. A step is a list of `MigrationOp`s on the raw document: add, drop, rename or map columns and tables, move rows, rewrite queued events, supply content ids, accept old content or map fingerprints. From `sim/migration.rs`:

```rust
Ok(MigrationStep {
    from: 1,
    to: SAVE_SCHEMA, // 2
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
    { "do": "expect_country", "country": "ita", "values": { "treasury": "208.07" } },
    { "do": "build", "country": "ita", "province": "fra_paris", "refused": "command.not_your_province" },
    { "do": "build", "country": "ita", "province": "ita_genova" }
  ]
}
```

| Field | Meaning |
|---|---|
| `description`, `seed` | what it shows; the world seed |
| `content` | layers, base first, relative to `games/sandbox` (default: the base game) |
| `players` | country tags handed to a player before the first step |
| `steps` | objects named by `do`, in order |

The steps are `run` (`days`), `set_tax_rate` (`country`, `rate`), `build` (`country`, `province`), `declare_war` (`country`, `target`), `move_army` (`country`, `army`, `province`), `choose` (`country`, `option`), `expect_country` (`country`, `values`), `expect_province` (`province`, `values`), `expect_army` (`country`, `army`, `values`), `expect_event` (`country`, `event`, `times`, optional `option`) and `expect_choices` (`country`, `waiting`). An order is given by its own country unless `by` names another; `refused` is the denial key it must be refused with. `army` and `option` are numbers counted from 0, not ids. An expected value is written as it prints (`"0.3"`, `true`, `12`) or as a range (`{ "at_least": "90", "at_most": "100" }`). Run them with `cargo test -p sandbox --test scenarios`. A change of the HUD or map also changes the [reference pictures](../CONTRIBUTING.md#changing-the-interface).
