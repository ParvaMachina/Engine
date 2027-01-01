# Error codes

Every failure of a command carries an error code from this catalogue, and the process ends with the exit code the catalogue assigns to it. Codes are stable: a code is never reused for another meaning, and a removed code stays retired. The code says *what kind* of thing went wrong; the message says what exactly.

This page mirrors the output of `sandbox schema errors`, which is the source of truth (a test in `parva_cli` pins the catalogue): run it (with `--format json` for the envelope) to get the catalogue of the build you have. Content problems and map baker problems keep their own catalogues and appear as diagnostics inside a result.

In text mode a failure prints `error[<code>]: <message>` to stderr. In JSON mode it is the `error` object of the [envelope](cli.md#the-json-envelope): `{ "code", "exit_code", "message", "details" }`.

## Exit codes

| Exit code | Name | Meaning |
|---|---|---|
| `0` | `ok` | the command did what it was asked to |
| `1` | `failure` | the game could not set up, a tick failed, a rule test or a lab expectation does not hold, or an internal error occurred |
| `2` | `usage` | the command line is wrong |
| `3` | `input` | a file or directory could not be read or written |
| `4` | `content` | the content has errors |
| `5` | `container` | a save, replay or trace is corrupt, unsupported, or does not belong to this game or content |
| `6` | `diverged` | a replay did not reproduce: the simulation diverged from the recording |
| `7` | `map` | the map source was rejected |
| `8` | `budget` | a performance or memory budget was exceeded, or a memory gate had nothing to judge |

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
| `io.would_overwrite` | `2` (usage) | an output file exists already and is not replaced unasked; `details.hint` says how to go on |
| `io.write_failed` | `3` (input) | a file could not be written |
| `lab.expectation_failed` | `1` (failure) | one or more expectations of the experiment do not hold; the result and the details say which |
| `lab.invalid_experiment` | `3` (input) | an experiment file is not valid; the message and the details say where |
| `lab.memory_gate_failed` | `8` (budget) | the memory gate of the experiment does not hold: the resident set grows faster than allowed, or the runs have no samples to judge; `result.memory` says which |
| `lab.output_mismatch` | `3` (input) | a laboratory directory cannot be used: it holds runs of another experiment, build or content, files that are no runs, or nothing to report or compare; only a laboratory's own directory can be started over, and `details.hint` says how to go on where it can |
| `lab.seed_failed` | `1` (failure) | one or more seeds of a lab run failed; the result says which, at what tick and how to reproduce it |
| `mcp.directory_invalid` | `3` (input) | a read root or the work directory of `mcp` cannot be used: it is not a directory, or the work directory is or holds a read root |
| `mode.dev_only` | `2` (usage) | a development tool was asked for in release mode; pass `--mode dev` or set `mode` to `dev` |
| `query.invalid_expression` | `2` (usage) | a `--where`, `--expr` or `--scope` expression does not compile or cannot be evaluated; the details say where |
| `query.no_derivation` | `2` (usage) | the game explains no derivation of the cell `explain --why` names; `explain --cell` says what wrote it |
| `query.rejected` | `2` (usage) | the world refused the question: an unknown table, column or row, a value of the wrong kind, or a limit out of range |
| `replay.commands_differ` | `6` (diverged) | the commands that ran differ from the recorded log |
| `replay.diverged` | `6` (diverged) | a tick hash differs from the recording |
| `replay.log_incomplete` | `1` (failure) | the command log is bounded and had dropped records, so no replay of the run can be written |
| `replay.start_failed` | `5` (container) | the replay could not be started from its recorded start state |
| `replay.swap_failed` | `5` (container) | a content swap of the replay could not be redone: its content is not embedded or does not build, or the game cannot bind it |
| `rules.test_failed` | `1` (failure) | one or more rule tests did not hold; the result says which and why |
| `rules.test_invalid` | `3` (input) | a rule test file is not valid, too large, or no rule test was found |
| `save.identity_mismatch` | `5` (container) | the replay or save was made by another game or map than the one running, or with other content it cannot be read with |
| `save.invalid` | `5` (container) | a save or replay file is corrupt, truncated, above a limit or of an unsupported version |
| `save.migration_failed` | `5` (container) | a migration step or the remapping of content ids failed, or a content item moved to another table |
| `save.missing_content_id` | `5` (container) | the save refers to a content id the current content no longer has |
| `save.no_migration_path` | `5` (container) | the save is older than this build's save schema and no chain of migration steps leads to it |
| `save.unmappable_command` | `5` (container) | a command waiting in the save's queue cannot be carried over to the changed content or rows |
| `sim.cache_mismatch` | `1` (failure) | with `--verify-caches`, a cache disagrees with its recomputation; the simulation halted |
| `sim.failed` | `1` (failure) | a tick returned an error or panicked; the simulation halted |
| `sim.undeclared_event_access` | `1` (failure) | with `--shuffle-order`, a system schedules, publishes or cancels events without declaring it, so its order cannot be shuffled safely |
| `state.needs_replay` | `2` (usage) | the option needs a replay to play (a save holds one state and no history) |
| `state.no_decision` | `2` (usage) | the actor made no decision at the tick asked for; `details.decided_ticks` lists the latest ticks before it in which it did |
| `state.tick_out_of_range` | `2` (usage) | the requested tick is outside the range the file spans, or too many ticks away for a command to play |
| `swap.bind_failed` | `4` (content) | the game could not make resources of the changed content |
| `swap.build_failed` | `4` (content) | changed content did not build, so the run kept the old content |
| `swap.needs_restart` | `4` (content) | changed content adds, removes or reorders rows, which a running simulation cannot take; restart to use it |
| `swap.rejected` | `1` (failure) | the simulation refused the content swap |
| `swap.stale` | `4` (content) | the content changed again while a swap was being prepared |
| `trace.invalid` | `5` (container) | a trace file is malformed or from another run |
| `usage.invalid_arguments` | `2` (usage) | the command line is not valid |
| `usage.requires_game` | `2` (usage) | the command needs a game; run it through the game's binary |

Notes:

- `usage.invalid_arguments` is also what a command line that does not parse becomes in JSON mode: the `command` field names the command it was aimed at, or `parse` when none could be told.
- `bench.budget_exceeded` and `content.invalid` come with a `result` that holds what was measured or found.
- `replay.diverged` and `replay.commands_differ` mean the replay did not reproduce. `sandbox bisect` is the tool that finds out where; bisect itself exits `0` when it finds a divergence, because that is its result.
- `save.invalid` is also a save with a damaged `ledger_line` row (the monthly lines of a balance): one that names no table of the game, a slot its table does not have, or no column of it. Such a save can still be looked at with `inspect` and `query`.
- `save.invalid` is also a save whose tables are not those of the build that loads it, such as one of a sandbox build with another set of [economy features](extending.md#turn-an-economy-module-off).
- `query.invalid_expression` carries `details.rule_code` (a `rules.*` code), `message`, `line` and `column` of the offending part of the expression; `query.rejected` and `state.tick_out_of_range` name what was refused. `query.no_derivation` comes from `explain --why` and carries `details.table`, `details.row` and `details.column`. `state.no_decision` comes from `explain --actor` and carries `details.table`, `details.row`, `details.tick` (`null` when none was given) and `details.decided_ticks`.
- `state.needs_replay` and `state.tick_out_of_range` come from the commands that read a state (`inspect`, `query`, `diff`, `explain`): a save is one state at one tick, a replay is played to the tick asked for, and never more than `4000000` ticks (the most `run --ticks` accepts; `bisect` holds the same ceiling).
- `replay.log_incomplete` comes from `run --replay-out` of a game that bounds its command log (`SimConfig::command_log_limit`) once records have dropped out: no replay file is written, and a failed run reports it in `details.replay_error`.
- `replay.swap_failed` is a replay of a run that swapped content (a development run) whose swap cannot be redone here: the replay was recorded without the content bundle, the bundle does not build, or the game does not bind content (`Game::bind_content`). A panic inside `bind_content` is the game's bug and is `game.panicked`, not this.
- `config.*` and `mode.dev_only` are the errors of the engine configuration (the `config.jsonc` file, `--set`, `--data-dir`) and of the development tools: `run` refuses `--shuffle-order`, `--verify-caches`, `--watch-content`, `--replay-content`, `--inject-fault` and a `dev.*` setting in release mode.
- `io.would_overwrite` comes from `run` (`--replay-out`, `--save-out`, `--trace-out`), `bake-map` and `gen-map` (`--out`) when the file exists and `--force` is absent; `details` names the `path` and its `kind`, and `details.hint` says to pass `--force`. Nothing was run.
- A failed `run` writes a crash bundle into the data directory (unless `recovery.enabled` is `false`): `details.crash_bundle` names its `directory`, `failed_tick` and `recovery_tick`, or `details.crash_bundle_error` says why there is none. A fault injected with `--inject-fault` is marked `details.injected`; it is not part of the simulation, so the replay in its bundle ends before that tick and replaying it exits `0`. The bundle of a real failure replays the failing tick and reproduces it.
- `swap.*` are the reasons a changed content file is not swapped into a `run --watch-content`. They are reported in `result.watch.errors` and do not fail the run, which goes on with the content it had.
- `rules.test_failed` comes with a `result` listing every test; `rules.test_invalid` names the file, line and column.
- `lab.invalid_experiment` names `file:line:column` in its message and carries `details.file`, `line`, `column`, `message` and, for an expression, `rule_code` (a `rules.*` code). A file that is larger than 1 MiB or is not UTF-8 is refused as a whole: it has no line and column, the message names the file alone and `details` is `null`. In both cases nothing was run or written. `lab.seed_failed` comes with the `result` of the call, and so does `lab.expectation_failed`, whose `details.broken` lists the expectations of `lab report` that do not hold. `lab.memory_gate_failed` comes with the `result` of `lab report` too, and `details.memory` is its `result.memory`; a report with a broken expectation and a failed gate answers `lab.expectation_failed`.
- A hint is what to do about an error on the command line, a flag for instance. It is not part of `message`: the errors that have one carry it in `details.hint` (`io.would_overwrite`, most `lab.output_mismatch`, and `lab.memory_gate_failed` when seeds lack samples), and `--format text` prints it after the message, behind `; `. `lab report` says the same beside `result.memory.problem` in `result.memory.hint`. A result of an `mcp` tool carries the server's own hint instead, which names tools and their arguments.
- `mcp.directory_invalid` is the only failure `mcp` reports in an envelope besides a bad command line: it serves its client only once its directories are usable. What a tool call runs into afterwards is either the envelope of the command it ran, with its own code, or a plain text result of the server (a refused path or ceiling, a command it had to kill).
- `game.panicked` is a bug in the game's own code (its simulation builder, content compiler, save registry or `bind_content`); `internal.error` is a bug in the tool.

## Validate diagnostics

`validate` adds diagnostics of its own to the content compiler's, in the same `diagnostics` list: the checks of the translation files, of empty layers and of the game's setup. They are listed by `schema errors` under `validate_diagnostics`. Warnings fail the command only under `--warnings-as-errors`.

| Code | Severity | Meaning |
|---|---|---|
| `l10n.markup` | error | a message uses the rich-text tags wrongly (unknown, unbalanced or malformed) |
| `l10n.syntax` | error | a Fluent file has a syntax error; the broken entry is skipped |
| `l10n.unknown_message` | warning | a locale has messages the base locale lacks; nothing asks for them |
| `l10n.unreadable` | error | a translation file or directory cannot be read: a link, a name that is no locale, text that is not UTF-8, or a size or count above the limits |
| `l10n.untranslated` | warning | a locale lacks messages the base locale has; the base text shows |
| `layer.empty` | warning | a content layer holds no content file (`.json` or `.jsonc` besides its `layer.jsonc` manifest, or `.ftl` translations), so it changes nothing |
| `setup.invalid` | error | the content compiled but the game cannot start from it (a name the game's own data lacks, a value the simulation refuses) |

Translations are the Fluent files under `<layer>/l10n/<locale>/` or `<layer>/l10n/<locale>.ftl`. A content text key is the message of the same name with its dots turned into hyphens (`event.harvest_failure.title` is `event-harvest_failure-title`). When the layers hold any translation, a text key that the base locale (the game's `base_locale`) does not define is a `content.missing_text_key` error in `validate`. A file whose placeables and calls nest more than 8 levels deep is an `l10n.syntax` error too, and is skipped whole. So are a message with more than 100 placeables with everything it refers to when formatted without parameters (it shows as a missing one does), a check of that ceiling that would take more work than translations of their size are given (it says how many patterns were not checked) and an entry that is skipped: one longer than 16 KiB, with a call of more than 32 arguments, with a reference or a call as the value of a named argument, with a number of more than 18 decimals or with a `\u` escape without its digits.

## Content diagnostics

`validate` (and every command that builds content) reports problems as diagnostics inside the result, each with a code, a severity, `file`, `line`, `column` and a `help` text. They are listed by `schema errors` under `content_diagnostics`. `content.cache`, `content.conflict` and `content.missing_text_key` are warnings (`validate` raises the last one to an error when the layers hold translations); the rest are errors. Warnings fail the command only under `validate --warnings-as-errors`.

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
| `MAPBAKE_GEOGRAPHY_KEY` | error | A geography record (region, terrain, edge kind, feature) has an empty, over-long or duplicate key. |
| `MAPBAKE_UNKNOWN_REGION_PARENT` | error | A region names a parent that is not defined. |
| `MAPBAKE_REGION_CYCLE` | error | Following region parents leads back to the region. |
| `MAPBAKE_REGION_TOO_DEEP` | error | The region tree is nested deeper than 255 levels. |
| `MAPBAKE_PROVINCE_WITHOUT_REGION` | error | A region is declared but a province names no region. |
| `MAPBAKE_REGION_NOT_LEAF` | error | A province is attached to a region that has child regions. |
| `MAPBAKE_UNKNOWN_GEOGRAPHY_REF` | error | `geography.jsonc` names a province, region, terrain or edge kind that is not defined. |
| `MAPBAKE_DUPLICATE_ASSIGNMENT` | error | A province or link appears twice in the same geography list. |
| `MAPBAKE_EDGE_NOT_LINKED` | error | A typed edge or a feature edge names two provinces that are not linked. |
| `MAPBAKE_EMPTY_FEATURE` | error | A feature has no province and no edge. |
| `MAPBAKE_INVALID_ATTRS` | error | A terrain or edge kind has too many attributes or an unusable attribute name. |
| `MAPBAKE_INVALID_GEOREF` | error | The georeference is unusable (zero scale, out of range, bad projection label). |
