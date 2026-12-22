# Error codes

Every failure of a command carries an error code from this catalogue, and the process ends with the exit code the catalogue assigns to it. Codes are stable: a code is never reused for another meaning, and a removed code stays retired. The code says *what kind* of thing went wrong; the message says what exactly.

This page mirrors the output of `sandbox schema errors`, which is the source of truth (a test in `parva_cli` pins the catalogue): run it (with `--format json` for the envelope) to get the catalogue of the build you have. Content problems and map baker problems keep their own catalogues and appear as diagnostics inside a result.

In text mode a failure prints `error[<code>]: <message>` to stderr. In JSON mode it is the `error` object of the [envelope](cli.md#the-json-envelope): `{ "code", "exit_code", "message", "details" }`.

## Exit codes

| Exit code | Name | Meaning |
|---|---|---|
| `0` | `ok` | the command did what it was asked to |
| `1` | `failure` | the game could not set up, a tick failed, or an internal error occurred |
| `2` | `usage` | the command line is wrong |
| `3` | `input` | a file or directory could not be read or written |
| `4` | `content` | the content has errors |
| `5` | `container` | a save, replay or trace is corrupt, unsupported, or does not belong to this game or content |
| `6` | `diverged` | a replay did not reproduce: the simulation diverged from the recording |
| `7` | `map` | the map source was rejected |
| `8` | `budget` | a performance budget was exceeded |

`0` always and only means success. A script can branch on the number; an agent can read the code.

## Command error codes

| Code | Exit code | Meaning |
|---|---|---|
| `bake.rejected` | `7` (map) | the map source violates the source contract; no artifact was produced |
| `bake.source_unreadable` | `3` (input) | the map source files could not be read |
| `bench.budget_exceeded` | `8` (budget) | the 99th percentile tick time is above the budget |
| `config.invalid_value` | `3` (input) | a configuration value is of the wrong type or outside its range, or the file is not valid or too large |
| `config.io_failed` | `3` (input) | a configuration file or directory could not be read or made |
| `config.unknown_key` | `3` (input) | a configuration key the engine does not have; the message names the nearest known key |
| `content.invalid` | `4` (content) | the content has errors; the diagnostics say where |
| `content.layer_unreadable` | `3` (input) | a content layer directory could not be opened |
| `game.panicked` | `1` (failure) | code the game provides (its simulation builder, content compiler, save registry) panicked; this is a bug in the game, not in the tool |
| `game.setup_failed` | `1` (failure) | the game could not build its simulation, content compiler or save registry |
| `internal.error` | `1` (failure) | an internal error; this is a bug in the tool itself (a panic in game code is `game.panicked`) |
| `io.read_failed` | `3` (input) | a file could not be read |
| `io.write_failed` | `3` (input) | a file could not be written |
| `mode.dev_only` | `2` (usage) | a development tool was asked for in release mode; pass `--mode dev` or set `mode` to `dev` |
| `query.invalid_expression` | `2` (usage) | a `--where`, `--expr` or `--scope` expression does not compile or cannot be evaluated; the details say where |
| `query.rejected` | `2` (usage) | the world refused the question: an unknown table, column or row, a value of the wrong kind, or a limit out of range |
| `replay.commands_differ` | `6` (diverged) | the commands that ran differ from the recorded log |
| `replay.diverged` | `6` (diverged) | a tick hash differs from the recording |
| `replay.start_failed` | `5` (container) | the replay could not be started from its recorded start state |
| `replay.swap_failed` | `5` (container) | a content swap of the replay could not be redone: its content is not embedded or does not build, or the game cannot bind it |
| `save.identity_mismatch` | `5` (container) | the replay or save was made by another game, content or map than the one running |
| `save.invalid` | `5` (container) | a save or replay file is corrupt, truncated, above a limit or of an unsupported version |
| `save.migration_failed` | `5` (container) | a migration step or the remapping of content ids failed, or a content item moved to another table |
| `save.missing_content_id` | `5` (container) | the save refers to a content id the current content no longer has |
| `save.no_migration_path` | `5` (container) | the save is older than this build's save schema and no chain of migration steps leads to it |
| `sim.failed` | `1` (failure) | a tick returned an error or panicked; the simulation halted |
| `state.needs_replay` | `2` (usage) | the option needs a replay to play (a save holds one state and no history) |
| `state.tick_out_of_range` | `2` (usage) | the requested tick is outside the range the file spans, or too many ticks away for a command to play |
| `trace.invalid` | `5` (container) | a trace file is malformed or from another run |
| `usage.invalid_arguments` | `2` (usage) | the command line is not valid |
| `usage.requires_game` | `2` (usage) | the command needs a game; run it through the game's binary |

Notes:

- `usage.invalid_arguments` is also what a command line that does not parse becomes in JSON mode: the `command` field names the command it was aimed at, or `parse` when none could be told.
- `bench.budget_exceeded` and `content.invalid` come with a `result` that holds what was measured or found.
- `replay.diverged` and `replay.commands_differ` mean the replay did not reproduce. `sandbox bisect` is the tool that finds out where; bisect itself exits `0` when it finds a divergence, because that is its result.
- `query.invalid_expression` carries `details.rule_code` (a `rules.*` code), `message`, `line` and `column` of the offending part of the expression; `query.rejected` and `state.tick_out_of_range` name what was refused.
- `state.needs_replay` and `state.tick_out_of_range` come from the commands that read a state (`inspect`, `query`, `diff`, `explain`): a save is one state at one tick, a replay is played to the tick asked for, and never more than `4000000` ticks (the most `run --ticks` accepts; `bisect` holds the same ceiling).
- `replay.swap_failed` is a replay of a run that swapped content (a development run) whose swap cannot be redone here: the replay was recorded without the content bundle, the bundle does not build, or the game does not bind content (`Game::bind_content`). A panic inside `bind_content` is the game's bug and is `game.panicked`, not this.
- `config.*` and `mode.dev_only` are the errors of the engine configuration and of the development tools; the command line flags that reach them arrive with the run flags.
- `game.panicked` is a bug in the game's own code (its simulation builder, content compiler or save registry); `internal.error` is a bug in the tool.

## Validate diagnostics

`validate` adds two diagnostics of its own to the content compiler's, in the same `diagnostics` list. They are listed by `schema errors` under `validate_diagnostics`. Warnings fail the command only under `--warnings-as-errors`.

| Code | Severity | Meaning |
|---|---|---|
| `layer.empty` | warning | a content layer holds no `.json` or `.jsonc` file, so it changes nothing |
| `setup.invalid` | error | the content compiled but the game cannot start from it (a name the game's own data lacks, a value the simulation refuses) |

## Content diagnostics

`validate` (and every command that builds content) reports problems as diagnostics inside the result, each with a code, a severity, `file`, `line`, `column` and a `help` text. They are listed by `schema errors` under `content_diagnostics`. `content.cache`, `content.conflict` and `content.missing_text_key` are warnings; the rest are errors. Warnings fail the command only under `validate --warnings-as-errors`.

| Code | Meaning |
|---|---|
| `content.alias_conflict` | An alias clashes with an id or another alias. |
| `content.bad_id` | A definition id or alias is not a valid identifier. |
| `content.cache` | A build cache entry was unusable (warning; the build ran uncached). |
| `content.conflict` | Two layers changed the same definition (warning, last layer wins). |
| `content.duplicate_id` | `add` of an id that already exists. |
| `content.duplicate_key` | An object repeats a key. |
| `content.effects` | An effect list is structurally invalid. |
| `content.encoding` | A file is not valid UTF-8. |
| `content.envelope` | A definition operation is malformed (missing `kind`, unknown key, ...). |
| `content.event_fork` | Events start each other in a loop that forks (a firing starts two or more events of the loop) and no event of the loop has `once` or a cooldown to bound it. |
| `content.event_loop` | Events start each other without any delay, forever. |
| `content.event_option` | The options of an event are invalid (too many, a repeated id, an unknown default option). |
| `content.event_scope` | An event or recurring action is scoped to something the rule schema does not declare, or a chain fires an event for a row of another table than the event is scoped to. |
| `content.event_timing` | The timing of an event or recurring action does not fit (`chance` and `mtth` together, a chance on an event only a chain starts, an offset not below the period). |
| `content.internal` | An invariant of the loader itself failed. |
| `content.invalid_value` | A value violates the schema in another way (enum, range, length, ...). |
| `content.io` | A file or directory could not be read. |
| `content.limit` | An input ceiling of `Limits` (`parva_content::Limits`) was exceeded. |
| `content.manifest` | A layer manifest is malformed (unknown key, invalid namespace). |
| `content.missing_field` | A required field is missing. |
| `content.missing_text_key` | A text key the content uses is not defined by the localisation tables (warning). |
| `content.namespace_conflict` | Two layers claim one namespace, or a layer adds an id outside its own namespace. |
| `content.patch` | A `patch` cannot be applied. |
| `content.path` | A path is absolute, escapes the layer root or is otherwise malformed. |
| `content.ref_cycle` | References that must be acyclic form a cycle. |
| `content.symlink` | A symbolic link was found inside a layer. |
| `content.syntax` | A file is not valid JSONC. |
| `content.template` | A template cannot be used (unknown `extends` target, chain too deep, malformed template). |
| `content.template_cycle` | Templates extend each other in a cycle. |
| `content.text_key` | A text (localisation) key is malformed. |
| `content.unknown_event` | A rule expression asks `had_event` about an event that does not exist. |
| `content.unknown_field` | A field the kind does not declare. |
| `content.unknown_kind` | A definition names a kind the game did not register. |
| `content.unknown_target` | `replace`, `patch` or `remove` of an id that does not exist. |
| `content.unresolved_ref` | A reference names an id (or alias) that does not exist. |
| `content.wrong_type` | A value has the wrong JSON type. |
| `rules.lex` | an expression has an unreadable character or number |
| `rules.limit` | an expression exceeds a rule-language ceiling |
| `rules.not_condition` | a condition is not a boolean expression |
| `rules.not_writable` | an effect writes a column that cannot be written |
| `rules.syntax` | an expression is not well formed |
| `rules.type` | an expression operand has the wrong type |
| `rules.unknown_field` | an expression names a column the table lacks |
| `rules.unknown_scope` | an expression starts with an undeclared scope |

The `rules.*` codes come from the expression and effect language of the rule engine; they point at the position of the offending expression inside a content file.

## Map baker diagnostics

`parva bake-map` reports diagnostics with the codes below, as `error[<code>]` or `warning[<code>]`. Errors reject the source (exit `7`, `bake.rejected`) and no artifact is written; warnings do not.

| Code | Severity | Meaning |
|---|---|---|
| `MAPBAKE_RASTER_SIZE` | error | The raster is narrower than 3 pixels or outside the supported size. |
| `MAPBAKE_INVALID_ID` | error | A definition id is `0` or above 65535. |
| `MAPBAKE_DUPLICATE_ID` | error | Two definitions share an id. |
| `MAPBAKE_DUPLICATE_KEY` | error | Two definitions share a key, or a key is empty. |
| `MAPBAKE_DUPLICATE_COLOR` | error | Two definitions share a colour. |
| `MAPBAKE_MISSING_COLOR` | error | An RGB raster needs a colour on every definition. |
| `MAPBAKE_CENTER_OUT_OF_RANGE` | error | A definition centre lies outside the raster. |
| `MAPBAKE_UNDEFINED_ID` | error | A raster pixel has no definition. |
| `MAPBAKE_ORPHAN_PROVINCE` | error | A definition has no pixel in the raster. |
| `MAPBAKE_UNKNOWN_LINK_PROVINCE` | error | An override names a key that is not defined. |
| `MAPBAKE_SELF_LINK` | error | An override joins a province to itself. |
| `MAPBAKE_DUPLICATE_LINK` | error | The same override appears twice. |
| `MAPBAKE_INVALID_LINK_DISTANCE` | error | An override distance is zero. |
| `MAPBAKE_BLOCKED_NOT_ADJACENT` | error | A `blocked` override names two provinces that do not share a border. |
| `MAPBAKE_BORDER_TOPOLOGY` | error | The extracted borders are inconsistent with the raster. |
| `MAPBAKE_MULTI_COMPONENT` | warning | A province consists of more than one connected region. |
| `MAPBAKE_CENTER_OUTSIDE_PROVINCE` | warning | A definition centre lies on a pixel of another province. |
