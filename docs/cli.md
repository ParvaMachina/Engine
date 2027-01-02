# Command line

The engine's commands are a library (`parva_cli`) that a game's binary embeds, because a game is Rust code linked statically and a game-independent binary cannot build a game's simulation. Two binaries expose them:

| Binary | Commands | Built with |
|---|---|---|
| `sandbox` (the reference game) | `run`, `validate`, `replay`, `bisect`, `inspect`, `query`, `diff`, `explain`, `test-rules`, `capabilities`, `schema`, `bench`, `lab`, `mcp` | `cargo run -p sandbox [--no-default-features --features economy] -- <command>` |
| `parva` (no game) | `bake-map`, `gen-map`, `save-dump`, `schema` | `cargo run -p parva_cli -- <command>` |

`sandbox` is the game's command line **and** a windowed client; see [The windowed client](#the-windowed-client). Pass `--no-default-features --features economy` to build the command line alone, without any presentation crate. `--no-default-features` on its own also leaves out the [economy](extending.md#turn-an-economy-module-off): it is another game, with other hashes, whose saves the full one refuses.

In the examples below, `sandbox ...` stands for `cargo run -q -p sandbox --no-default-features --features economy -- ...`, and `parva ...` for `cargo run -q -p parva_cli -- ...`. Inside the development container, prefix with `tools/dev/run.sh`.

## Conventions for agents and scripts

- Every command takes `--format text|json` (default `text`) and `--log-level off|error|warn|info|debug|trace` (default `off`; logs go to stderr). No command ever prompts: a command that would replace a file exits `2` with `io.would_overwrite` unless `--force` is given, and `--dry-run` (on `run`, `bake-map` and `gen-map`) checks everything without writing anything.
- `capabilities` lists the commands, their flags, the schemas and the codes of a binary as data.
- With `--format json`, **exactly one JSON document goes to stdout and nothing to stderr**, on success and on failure. With `--format text`, results go to stdout and errors to stderr as `error[<code>]: <message>`. [`mcp`](#sandbox-mcp) is the exception: its stdout carries its protocol, and it prints a document only when it cannot start.
- **Exit code `0` always and only means success.** Any other exit code comes with an error code from the [catalogue](error-codes.md).
- Nothing in the output depends on the clock except the timing fields, which are fields of their own. `run` with the same game, content, scenario and seed prints the same final hash on every platform.
- The shape of every JSON output is published: `schema output <command>` prints its JSON Schema.

### The JSON envelope

```json
{
  "schema_version": 1,
  "command": "replay",
  "ok": false,
  "result": null,
  "error": {
    "code": "io.read_failed",
    "exit_code": 3,
    "message": "/nonexistent: i/o error: No such file or directory (os error 2)",
    "details": null
  }
}
```

| Field | Meaning |
|---|---|
| `schema_version` | Version of the envelope and of the result shapes. Raised on any change that is not backwards compatible (currently `1`). |
| `command` | The command that produced the document. A command line that does not parse is reported with the command it was aimed at, or `parse` when no command could be told. |
| `ok` | `true` exactly when the process exits `0`. |
| `result` | What the command found or produced; `null` when it got nowhere. |
| `error` | `null` on success; otherwise `code`, `exit_code`, a human `message` and structured `details` (shaped by the code). |

`result` and `error` can both be present: `bench` with a failed budget and `validate` with content errors still report what they measured or found.

## sandbox

Top-level options: `--format`, `--log-level`, `-h/--help`, `-V/--version`. Every subcommand accepts `--format` and `--log-level`.

### `sandbox run`

Runs the simulation without a window.

| Option | Meaning |
|---|---|
| `--headless` | Accepted so that game binaries whose `run` can open a window share the command line; always on in this build. |
| `--years <YEARS>` | Simulated years to run, at most `10000`; with `--from-save`, counted from the date of the save. |
| `--ticks <TICKS>` | Ticks to run, at most `4000000`. Exactly one of `--years` and `--ticks` is required, and they exclude each other. A value above the bound is a usage error (exit `2`). |
| `--seed <SEED>` | World seed (default `1`). Not with `--from-save`: a save carries its seed. |
| `--scenario <SCENARIO>` | Scenario to start from (default: the game's ordinary new game). Not with `--from-save`. |
| `--from-save <FILE>` | Resume the world of a save (written by `--save-out`) instead of starting a new game. The save must come from this game and map, or the command exits `5` with `save.identity_mismatch`; a file that is not a save exits `5` with `save.invalid`. Its content may differ, see below. `--replay-out` then embeds the save, so the replay reproduces from it. |
| `--content <DIR>` | A content layer directory; repeat for more layers, base first. Without any, the game's default layers are used. The `ui/` directory of a layer is its interface, not content, and is skipped. |
| `--threads <N>` | Threads the decide systems run on, `1` to `256` (default `1`). Only the decide systems run side by side, each of them as one task, and the rows of a row system (`SystemSpec::decide_each`), each as a task of its own; commands, events, effects and exclusive systems stay on one thread. Hashes, saves, replays and traces are the same with any number. Systems go to the threads only in a tick whose due decide systems declare tables with at least `16384` rows beside those of the system with the most; the rows of a row system are split when it runs two or more of them and the tables it declares hold at least `16384` live rows. A small game therefore stays on one thread whatever the number, and so does a system over small tables, however long it computes. A large tick gains only when more than one system or row has much to do, and can be a little slower than on one thread: compare with `bench`. On the 30000 province stress world with the economy, whose heavy systems are row systems, 4 threads took the median tick from 3.1 to 2.0 ms and 8 were no better than 4 (a Linux VM with 12 vCPUs, not bare hardware); the sandbox gains nothing. |
| `--replay-out <FILE>` | Write the run as a replay file. |
| `--hash-interval <N>` | Keep every N-th tick hash in the replay (default `1`; the last is always kept). |
| `--save-out <FILE>` | Write the final state as a save file. |
| `--trace-out <FILE>` | Write the hash of the world, of every table, and of every column and chunk that changed, for every tick, for `bisect --trace` (format `parva-trace-2`). |
| `--measure` | Time every tick and report the statistics. |
| `--dry-run` | Build the content and the simulation, check the flags and the output files and say what the run would do (`result.planned`), without computing a tick or writing anything, not even a log. |
| `--force` | Replace output files that exist. Without it an existing `--replay-out`, `--save-out` or `--trace-out` file exits `2` with `io.would_overwrite`; two outputs naming one file are a usage error. |
| `--autosave` | Write numbered autosaves (every `autosave.interval_ticks` ticks) and the exit save into the data directory. `result.autosave.saves` lists the autosaves of the run that are still there after rotation (`autosave.keep`), `failures` the ones that could not be written; an exit save that cannot be written exits `3` with `io.write_failed`, after the other outputs are written. |
| `--mode <dev\|release>` | Run mode (default: `dev` in a debug build, `release` otherwise; also `mode` in `config.jsonc`). |
| `--data-dir <DIR>` | Directory of the engine's user files (`config/config.jsonc`, `data/autosaves`, `data/crashes`, `logs`, `cache`). By default the platform's user directories for the game. |
| `--set <KEY=VALUE>` | Set a configuration value over `config.jsonc`, e.g. `recovery.enabled=false`; repeat for more. An unknown key exits `3` with `config.unknown_key`. |

Development flags work in `dev` mode only; in `release` mode they exit `2` with `mode.dev_only`. None of them changes a world hash.

| Development option | Meaning |
|---|---|
| `--shuffle-order <SEED[:entities]>` | Run the systems of each tick in an order drawn from `SEED` (with `:entities`, also the entities inside effects). Events get the sequence numbers entity order would give them, and entities whose effects add or remove rows keep their order among themselves, because row ids are state. So this mode cannot find a dependence among the entities that add or remove rows: a run with the same hash says nothing about them. A system that uses the event queue without declaring it exits `1` with `sim.undeclared_event_access`. |
| `--verify-caches` | Recompute every derived cache after every tick; a cache that disagrees exits `1` with `sim.cache_mismatch`. |
| `--watch-content` | Watch the content layers and swap changed content into the running simulation at a tick boundary; `result.watch` lists the swaps and the refused changes (the run keeps its content). The replay records the swaps. |
| `--ticks-per-second <N>` | With `--watch-content`: run at most `N` ticks per second (1 to 10000), so that content can be edited while the run goes on. |
| `--replay-content <embed\|fingerprint>` | With `--watch-content`: whether the replay carries the swapped content (default `embed`) or only its fingerprint. |
| `--inject-fault <panic@TICK\|error@TICK>` | Make tick `TICK` fail on purpose, to test what follows a halt: the run exits `1` with `sim.failed` and writes its replay and crash bundle. The tick must be one the run computes. |

A run that fails writes a crash bundle into the data directory (`details.crash_bundle`), unless `--set recovery.enabled=false`. Its `replay.prvr` reproduces a failure of the simulation; for a fault made by `--inject-fault`, which is no failure of the simulation, it ends before that tick and replays cleanly. A game that bounds its command log and had records drop out of it gets a bundle without `replay.prvr`; `replay.refused` in the bundle's `manifest.json` says why. With `log.file` (on by default) the run's log is also written below `logs/` in the data directory.

```console
$ sandbox run --headless --years 1
sandbox 0.0.0: ran 365 tick(s), tick 0 -> 365 (1401-01-01)
final hash 0x236f898be62b6af9
seed 1, scenario default, content 660a5834e547df8090015c987eaf9d7bb7ebf491f26a741d3ed50d9666b159bb
commands: 122 applied, 0 rejected
```

A run resumed from a save reaches the hash the uninterrupted run reaches: `run --ticks 30 --save-out a.prvs` followed by `run --ticks 40 --from-save a.prvs` ends in the hash of `run --ticks 70`.

A save of **other content** (another content fingerprint: definitions added or reordered, values tuned) resumes when its references can be followed by id: the save holds the id table of every content kind the game declares, and every id it refers to is still in the content. Event options are followed by id too: a reordered option list keeps the option that was chosen, waiting or the default; options have no aliases, so a removed or renamed one is gone, and the save is refused if a choice or an answer is still waiting on it. An option that is gone and was only chosen in the past does not refuse the save: the history then records no option for that firing. The run then says so, `content_changed: true` in JSON and a line in the text output, and does not end in the hash the old content would have reached. Otherwise it exits `5`: `save.missing_content_id` names the id (or the option, as `event/option`) that is gone; `save.identity_mismatch` means the save has no id tables to follow (a game that declares no content kind never has any); `save.migration_failed` means an event waiting in the queue cannot be checked against the new content; `save.unmappable_command` means an order waiting in the queue cannot be carried over (its command declared no payload layout, or a row it names is gone). Resume with the content the save was made with, or save at another tick. The sandbox's commands declare their layouts, so its waiting orders follow. `replay` and `bisect` still demand the content of the recording.

A sandbox save of an earlier milestone (save schema 1 to 4) is migrated as it loads: the economy is filled in from the provinces and the content, each province's people divided over the strata so that they add up to what they were. Replays of those builds no longer verify. A save of M3b made **with a mod** is refused (`save.identity_mismatch`). A save of a build that leaves an economy module out is refused by one that has it, and the other way round (`save.invalid`).

The JSON `result` carries the game and its version, the content summary (fingerprint, layers, definitions per kind, conflicts), `seed`, `scenario` (empty after `--from-save`), `start` (`scenario` or `save`), `content_changed` (the resumed save was made with other content), `start_tick`, `end_tick`, `ticks_run`, `end_date`, `final_hash`, command counts, `metrics`, the files written, `dry_run`, `planned`, `watch` and `autosave` (each `null` unless its flag was given), and [`row_failures`](#rows-that-failed).

#### Rows that failed

A row of a row system (`SystemSpec::decide_each`) that returns an error or panics stops the command in a strict simulation (a build with debug assertions) and exits with `sim.failed`. A simulation that is not strict (a release build) drops what that row emitted and goes on, exits `0`, and writes nothing to stderr, whatever `--threads` is. `run`, `replay` and `bench` say that it happened in `row_failures`: one entry for each row system that had failed rows, with `system` and `rows` (the failed row runs over the ticks the command played, warm-up included); the list is empty when none did, and the text form has a `row failures:` line for each entry.

A command that fails says it too, for the rows that failed up to there (in a strict simulation the list names the row that stopped it):

- `replay` always has a `result` once it has played a tick, and `result.row_failures` holds however the replay ended: a divergence, a tick that failed or panicked, a content swap that could not be redone.
- `run` and `bench` have no `result` when they fail (`bench.budget_exceeded` is the exception and has one). Once they have played ticks, `error.details.row_failures` carries the same list, empty when no row failed, and a list that is not empty is also written at the end of `error.message` (`row runs that failed until then: ...`), which is what the text form prints.
- An error without `row_failures` says nothing about rows: the command failed before it played a tick.

`explain --actor` shows the message of one actor's failed row. `lab run` is strict in every build: a failed row ends its seed, which is reported as a [failed seed](#sandbox-lab-run-experiment) with the system, the row and the message.

### `sandbox validate`

Compiles the content and reports every problem. Content that compiles is then checked by the game for what only the game knows (for the sandbox: every country's capital is a land province of the map that no other country owns), so what validates here starts a game in `run`.

| Option | Meaning |
|---|---|
| `--content <DIR>` | A content layer directory; repeat for more, base first. |
| `--warnings-as-errors` | Fail on warnings too. |

```console
$ sandbox validate
content is valid: 0 error(s), 0 warning(s)
layers [base], 19 country, 8 modifier, 2 price_modifier, 11 event, 1 recurring_action, 6 good, 6 recipe, 3 stratum, 3 ai_profile; fingerprint 660a5834e547df8090015c987eaf9d7bb7ebf491f26a741d3ed50d9666b159bb
```

Content errors exit `4` with `content.invalid`; so do the game's setup findings, which are reported as `setup.invalid` errors with the position of the definition. A layer that holds no content file (no `.json` or `.jsonc` besides its `layer.jsonc` manifest and no translation) is reported as a `layer.empty` warning: it changes nothing, which is nearly always a wrong path.

The translation files of the layers (`l10n/<locale>/**/*.ftl` or `l10n/<locale>.ftl`) are checked too: syntax and markup errors (`l10n.syntax`, `l10n.markup`), files that cannot be read (`l10n.unreadable`), and against the game's base locale the messages a locale lacks or adds (`l10n.untranslated`, `l10n.unknown_message`, warnings). A content text key is the Fluent message with its dots turned into hyphens: the text of `event.harvest_failure.title` is `event-harvest_failure-title = …`. When the layers hold any translation, a text key that the base locale does not define is a `content.missing_text_key` error; content without translations is not checked for it. A translation file whose placeables and calls nest more than 8 levels deep is an `l10n.syntax` error at the level that is one too many, and the file is skipped whole. A message that has more than 100 placeables with everything it refers to when formatted without parameters is an `l10n.syntax` error at the line it starts on. So is an entry that is skipped: one longer than 16 KiB, with a call of more than 32 arguments (counting those of the calls inside it), with a reference or a call as the value of a named argument, with a number of more than 18 decimals or with a `\u` escape without its digits. The check of the 100 placeables does work in proportion to the size of the translations; if they ask for more, one `l10n.syntax` error says how many patterns were not checked. The definitions under `ui/` are not checked by `validate`.

The diagnostics, each with its own `content.*`, `rules.*`, `setup.*`, `layer.*` or `l10n.*` code, a severity, `file`, `line`, `column` and a `help` text, are in `result.diagnostics` (the error itself says how many errors there are). A layer directory that cannot be opened exits `3` with `content.layer_unreadable`.

### `sandbox replay <FILE>`

Re-runs a replay and verifies every recorded hash.

| Option | Meaning |
|---|---|
| `<FILE>` | The replay file (written by `run --replay-out`). |
| `--content <DIR>` | A content layer directory; repeat for more, base first. |
| `--ignore-identity` | Run even when the replay was recorded with other content or another map. |
| `--threads <N>` | Threads the decide systems run on, `1` to `256` (default `1`), as for `run`. The recording may have run on any number. |

```console
$ sandbox replay run.replay
run.replay: 730 tick(s) reproduced (730 hashes, 0 commands), final hash 0x0f85904ec0e9d106
```

A replay holds every command of its run: `run --replay-out` of a game that bounds its command log and had records drop out of it exits `1` with `replay.log_incomplete` and writes no replay; the other files asked for are written. A replay file may hold at most `65536` content swaps (and as many embedded contents) and one tick hash for each tick of its run, and a save at most `1048576` queued events and `65536` issuer marks (one for each issuer whose commands were applied); more exits `5` with `save.invalid`, whether it is being written or read.

A replay longer than `4000000` ticks exits `2` with `state.tick_out_of_range`. A tick hash that differs from the recording exits `6` (`replay.diverged`); commands that ran differently than recorded also exit `6` (`replay.commands_differ`). A replay made by another game, content or map exits `5` (`save.identity_mismatch`) unless `--ignore-identity` is given.

The result also has [`row_failures`](#rows-that-failed).

A replay of a development run that swapped content is played with its swaps: at each recorded boundary the content bundle the replay embeds is compiled and bound by the game (`Game::bind_content`) and put under the simulation before that tick's commands. `content_swaps` in the result counts them. A swap whose content is not in the file, does not build, or that the game cannot bind exits `5` with `replay.swap_failed`, naming the swap and its tick. `bisect`, `inspect`, `query`, `diff` and `explain` play replays the same way.

### `sandbox bisect <FILE>`

Finds where a replay diverges from the current build, as narrowly as what it can compare with allows.

| Option | Meaning |
|---|---|
| `<FILE>` | The replay file. |
| `--trace <FILE>` | A trace from the reference build (`run --trace-out`, format `parva-trace-2`); adds the table, column and chunk levels. |
| `--against <FILE>` | A second replay, played next to the first from the same start tick; adds the cell level. Excludes `--trace`. |
| `--against-content <DIR>` | Content layers of the second replay (repeat for more; default: the same as the first's). Needs `--against`; without it, `--trace` included, it is a usage error. |
| `--limit <N>` | With `--against`: most cell differences to list (default `16`, at most `1000`). |
| `--content <DIR>` | A content layer directory; repeat for more, base first. |
| `--ignore-identity` | Run even when a replay was recorded with other content or another map. |

What the answer holds depends on what it was compared with:

| Compared with | The answer |
|---|---|
| the replay's own hashes (nothing given) | the first tick whose hash differs; a window when the replay keeps fewer hashes than ticks (`--hash-interval`) |
| a trace | the tick, the tables whose hash differs, the columns whose root differs, and in each the chunks whose leaf differs with the rows they cover (`row_start..row_end`). A trace holds hashes, not cells, so the rows are a range |
| a second replay | the tick, the tables, and the cells that differ: table, row, column and the value in each replay (`before` is the second replay, `after` the first) |

With `--against` both replays are played by this build, so agreement between them does not say that either went as it was recorded. Each is therefore also checked against its own recorded hashes, to its last one (at most `4000000` ticks from the start), also past the tick where the two part. `result.not_reproduced` lists the replays this build does not reproduce, the first replay first: `file`, `tick` (the first recorded tick whose hash differs), `window_start` (the tick after the last matching hash; below `tick` when the replay keeps fewer hashes than ticks), `recorded_hash`, `actual_hash` and `error` (set, with the hashes `null`, when a tick after the comparison could not be played). The list is empty when both reproduce and `null` without `--against`; the text output adds a `warning:` line for each entry. The exit code is `0` as for any other answer. A listed replay is no reference for the run that recorded it: run `sandbox replay` on it.

```console
$ sandbox bisect run.replay --trace run.trace
run.replay: no divergence (730 hashes compared against trace)
```

The JSON `result` has `diverged`, `tick`, `window_start`, `exact`, `level` (the finest level reached: `tick`, `table`, `column`, `chunk` or `cell`), `expected_hash`, `actual_hash`, `tables`, `columns` (with a trace), `changes` and `changes_truncated` (with `--against`; the same entries `diff` prints), `hashes_checked` and `not_reproduced` (below); the fields about the divergence are `null` when there is none. `exact` is `false` when the replay keeps fewer hashes than ticks: the answer is then the window `window_start` to `tick`. Finding a divergence is the command's result, so it exits `0`; read `diverged`.

A trace is `parva-trace-2`: the world hash, every table hash and, below them, the root of every column and the leaf of every chunk, written as what changed since the tick before. A trace of another format (`parva-trace-1`) is refused with `trace.invalid`: record the reference run again. A trace is also refused when it is of another game, seed, scenario, start tick or content, when it lacks an entry for a tick, and, for a replay that starts from a save, when the world it began from is not the save's.

A typical hunt for a nondeterminism bug: on the reference build run `run --replay-out a.replay --trace-out a.trace`, copy both files to the suspect build, and run `bisect a.replay --trace a.trace`. To see which cell an experiment changed, record two replays and run `bisect a.replay --against b.replay`.

### `sandbox inspect <FILE>`

Describes what a world is made of: its tables with their columns (type, relation, history ring, rows per chunk), live rows and hash; the resources it carries; the events waiting; the [memory](#the-memory-section) it takes; and, for a replay, the systems that run.

| Option | Meaning |
|---|---|
| `<FILE>` | A save or a replay (told apart by their magic bytes). |
| `--tick <TICK>` | For a replay: play it to this tick first (from its start tick to its end tick; default its end). A save is at the one tick it was written at; another tick is `state.tick_out_of_range`. |
| `--table <NAME>` | Describe only this table; an unknown name is `query.rejected`. `memory` still covers the whole world. |
| `--content <DIR>`, `--ignore-identity` | As for `replay`: a replay is built from content; a save needs none. |

A save is read as it was written, with the game's table registry and checked against the game's id only: no content is compiled, so a save of other content, or one that refers to content that is gone, can be looked at. A save of a world of another size (another number of provinces than the map has) can be looked at too, though it cannot be resumed. A replay is held to the identity checks `replay` makes. Every file is read under the container ceilings, and a sandbox save with more than 65536 `province` rows or 4096 `country` rows is refused as above a limit (`save.invalid`).

### `sandbox query <FILE> --table <NAME>`

Reads the rows of a table. The state is chosen as for `inspect`.

| Option | Meaning |
|---|---|
| `--table <NAME>` | The table to read: one of the game's, or [`engine`](#the-engine-table). |
| `--where <EXPR>` | A condition a row must satisfy, in the rule language, with the table as its scope: `--where 'country.treasury < 100 and country.capital.development > 3'`. It is compiled against the tables of the world, so a mistake is reported with its position (`query.invalid_expression`: `details.rule_code`, `line`, `column`), and evaluated by the evaluator rules run on. |
| `--select <COLUMNS>` | The columns to return, comma separated (default: all, in declaration order). |
| `--order-by <COLUMN[:desc]>` | Sort by a column; equal keys keep slot order. A history ring cannot be sorted. |
| `--limit <N>` | Most rows to return (default `1000`, at most `1000000`). |

```console
$ sandbox query run.replay --tick 365 --table country --where 'country.treasury > 100 and country.ai' --select tag,treasury --order-by treasury:desc --limit 3
run.replay: 3 of 5 row(s) of country at tick 365
row	tag	treasury
2:0	6648688	352.2247
1:0	6713953	303.9898
4:0	7368556	221.8027
```

`matched` counts every row that satisfies the condition, `returned` the rows listed. Each cell is `{ "kind": ..., "value": ... }`: `bool`, `unsigned` and `signed` carry JSON values; `fx` is its exact decimal text; `id` is `index:generation` (or `none`); `series` is the samples of a history ring. An unknown table or column is `query.rejected`.

#### The `engine` table

What the engine counted while it simulated, summed over the systems into one row. It is no table of the game's world: it is in neither the hash nor a save, and a game with a table of that name keeps its own. `query` needs a replay for it (`state.needs_replay` for a save) and counts from the start of the replay up to `--tick`; `--where`, `--select` and `--order-by` work as on any table, and the [metrics of a laboratory](#the-experiment-file) read it too.

| Column | Meaning |
|---|---|
| `decisions` | Runs of a row of a row system (`SystemSpec::decide_each`), failed ones included; in the sandbox, the turns of the countries and the monthly run of each market. Runs of other systems are not counted. |
| `commands` | Commands the systems asked for and queued; for the sandbox, the orders of the AI and the options the computer's countries choose in events (`engine.choose_option`). |
| `rejected` | Commands of the systems that the check at a tick boundary refused, one tick after they were asked for. A command that was waiting in the loaded state a replay starts from counts here and not in `commands`, so `rejected` can exceed it early on. |
| `truncated` | Row runs cut short, by the work budget **or** by a limit on commands or orders (the engine's ceiling per row, a game's limit of orders per turn). The two are not told apart: a value above zero does not say that the budget ran out. |
| `row_errors` | Row runs that returned an error or panicked, whose output was dropped. |

```console
$ sandbox query run.replay --table engine
run.replay: 1 of 1 row(s) of engine at tick 730
row	decisions	commands	rejected	truncated	row_errors
0:0	905	239	0	0	0
```

### `sandbox diff <FILE_A> <FILE_B>`

Lists what differs between two states, down to the cell: the tables are compared by hash, then the columns by root, then the chunks by leaf, and only the cells of the chunks that differ are read, so the cost follows what changed. Each file is a save, or a replay played to `--tick` (the same for both).

| Option | Meaning |
|---|---|
| `--tick <TICK>`, `--content <DIR>`, `--ignore-identity` | As for `inspect`, applied to both files. |
| `--limit <N>` | Most differences to list (default `1000`, at most `1000000`). |

Two states with the same hash are `identical: true` with an empty `changes`. Differences are the result, not a failure: the command exits `0`. A change is one of `tick`, `events`, `table_added`, `table_removed`, `table_reshaped`, `rows_added`, `rows_removed`, `chunk_rows`, `scalar` and `cell` (table, row, generation, column, `before`, `after`); `truncated` says the limit cut the list.

### `sandbox explain <FILE>`

Explains why a value is what it is, and why a content event did or did not happen. Exactly one of:

| Option | Meaning |
|---|---|
| `--expr <EXPR>` | The value of a rule-language expression with the value of every sub-expression (the branch of an `if` that was not taken is listed as `not_taken`, with its own values). `--scope <NAME=SLOT>` binds a scope, named like its table, to a live row; repeat for more. |
| `--cell <TABLE:ROW:COLUMN>` | The value of one cell and what wrote it last: a command, the effects of a system, an exclusive system or an event subscriber, and the tick. Needs a replay, which is played with write attribution on; a cell nothing wrote since the start has no writer (`attribution_since` says where the record begins). |
| `--decisions` | What every command and event subscriber of the last tick played decided: the outcome of each command with the reason a refused one was refused (the key, its parameters and its causes), and the random coordinates of the draws. Needs a replay, which is played with the causality log on. `--tick T` lists the decisions of tick `T-1`. |
| `--actor <[TABLE=]SLOT>` | What the row systems decided for one actor in one tick: what was chosen and what was not, why, and what became of the orders. Needs a replay. Here `--tick T` is the tick of the decision itself; see below. |
| `--why <TABLE:ROW:COLUMN>` | What the value of one cell is made of, item by item, as the game explains it. Works on a save or a replay; see below. |
| `--postings <TABLE:ROW:COLUMN>` | What came into and left one balance in the month of the state, with the other side and the reason of every entry. Needs a replay; see below. |

The state is chosen as for `inspect`. `--cell`, `--decisions`, `--actor` and `--postings` on a save exit `2` with `state.needs_replay`. The development observers never change a hash: the replay reaches the same hashes with them on and off.

| Option | Meaning |
|---|---|
| `--event <ID> --scope <TABLE=SLOT>` | Why the content event `ID` did or did not happen for one row of the table it is scoped to: `now`, what its trigger says in the tick asked about, with every value and the conditions that did not hold (`unmet`; of a condition written `a and b`, the operands that were false); `probability`; `last_draw`, the last pulse that weighed it for the row; `last_firing`, the last time it came due; and `starters`, every option, `immediate` list and recurring action that can start it, with the last time each ran towards the row, the option chosen and the conditions on the way (`tick` is absent for one that did not). Needs a replay; `--tick T` asks about tick `T-1`. An unknown event, another table or a slot without a row exits `2` with `query.rejected`. |

#### `--why`: what a value is made of

A game explains the cells it chooses to (`Game::derivation`); which columns those are is the game's. `explanation` has `table`, `row`, `generation`, `column`, `value` (the cell) and `tree` (`kind`, `text`, `value`, `children`), whose root is the value worked out again from the state and the content. A cell the game does not explain exits `2` with `query.no_derivation`; a table, column or row that is not there exits `2` with `query.rejected`. `--cell` says what wrote the cell instead.

The derivation reads content, so a save is loaded with the content of `--content` (by default the game's layers), unlike `inspect` on a save. A save of other content or another map exits `5` with `save.identity_mismatch`, as a replay does; with `--ignore-identity` it is explained with the content given, and the root of `tree` may then differ from `value`.

#### `--postings`: the entries of a balance

A balance is a column that changes only by a ledger posting (`#[balance]`). The entries are not saved: the replay plays the month again and gathers them. The month is that of the last tick played, so `--tick T` lists the entries of the ticks from the first day of the month of tick `T-1` up to `T-1`.

`explanation` has `table`, `row`, `generation`, `column`, `value` (the balance), `unit` (`null` without an entry), `since` and `through` (the ticks listed), `complete` (`false` when the replay starts within the month, so that the earlier entries are not known), `received` and `paid` (the sums of what came in and what left), `entries`, `omitted` and `dropped`. An entry has `date`, `delta` (negative for what left), `reason`, `by` (the tick, and the command, system or event that posted it, as the writer of `--cell`), `counterparties` and `counterparties_omitted`. A counterparty is a leg of the same posting that moves the same unit the other way: `account` (`table`, `row`, `generation`, `column`; `null` for the outside world), `delta` and `reason`. A posting of two legs has one; a batch may have many, of which `16` are listed. At most `10000` entries are listed (`omitted` counts the rest, and the sums cover them). `dropped` is above `0` when one tick posted more legs than the log holds, and entries may then be missing.

```console
$ sandbox explain run.replay --postings country:0:treasury
country[0].treasury = 158.0273 at tick 730
3 entry(ies) in ticks 699..=729: received 0.9807, paid 20.2656 (gold)
tick 699: -12 upkeep to cohort[1518].wealth, cohort[1519].wealth, cohort[1520].wealth (effects `economy`)
tick 699: -8.2656 spending to market[2].cash, market[9].cash (effects `economy`)
tick 702: +0.9807 tax from cohort[117].wealth, cohort[118].wealth, ..., 648 more (effects `market`)
```

Exit codes: `state.needs_replay` for a save; `query.rejected` for a table, column or row that is not there, a column that is not a balance of the game's ledger (a `#[balance]` column of a table registered with it) or a game without a ledger; `state.tick_out_of_range` when no tick has been played. A balance nothing moved succeeds with no entry and a `null` `unit`.

#### `--actor`: why an actor did that

An actor is a row of the table a row system (`SystemSpec::decide_each`) runs over. `SLOT` alone is enough when the game has one such table; with several, name it (`TABLE=SLOT`). The sandbox has two, `country` and `market`, so name it: `--actor 0` exits `2` with `usage.invalid_arguments`. `--tick T` asks about the decisions **taken in** tick `T`; without it, about the last tick in which the actor decided. The replay is played to just past that tick (so that the orders, which run at the next tick boundary, have an outcome); `state` in the result describes where it stopped.

`explanation` has `table`, `row`, `actor` (the row's `index:generation`), `decided_tick`, `dropped` (records the ring of decisions pushed out) and `decisions`, one for each row system that ran the actor's row in that tick:

- `system`, and `outcome`: `acted`, `nothing` (it chose and asked for nothing, which is a decision too) or `failed`, with `failure`;
- `considered`, `scored`, `nodes`, `routes`, `work`, `truncated`: what was looked at, and whether a limit left something out;
- `chosen`: `name`, `target` and `score` as they were in the run;
- `orders`: each command with its `issuer`, the `tick` it ran at, and its `outcome`: `applied`, `rejected` (with `denial`), `pending` (the replay ends before that tick) or `unknown` (the log no longer holds it);
- `turns`: for a system that takes `parva_ai` turns, the turn worked out again as the tick was replayed, on the same state, so its scores are the ones of the run. It has `turn` (`strategy` or `operation`), `budget` (what was used), `truncated`, the `chosen` candidates, the best five of the others in `eliminated`, and `eliminated_omitted` for the rest.

A candidate has its `rank`, `name`, `target`, `score`, `verdict` (`chosen`, `ineligible`: its condition did not hold or its target is gone, `not_positive`, `backing_off` with `retry_at`, `outranked`, `declined` by the game, `over_budget`), the `features` it was offered with, the `weight` of its rule in percent, the `condition` and the score `tree` with every value (the score is the tree's value times the weight; a candidate whose rule was not worked out in the turn has none of the three, `weight` being `null`: one the profile has no rule for, one whose target is gone, and a goal kept with the score it had because the budget cut the offers short), the `orders` it asked for, and `knowledge`: the cells the rules read, each with its `value`, its `source` (`live`, `report`, `unknown`) and for a report its `age` in ticks. What the game's own code read to work out the features is not listed, only what the rules read.

```console
$ sandbox explain run.replay --actor country=0
country 0:0 in tick 721: 1 decision(s)
ai.strategy: acted (4 looked at, 4 scored)
  strategy turn
    1. conquer on country 14:0: chosen, score 172.55 (weight 100%)
      score:
        100 + (actor.army_strength - rival.army_strength) / 4 - sense.opinion / 5 = 172.55
...
      knows country.army_strength[0] = 300 (live)
      knows country.army_strength[14] = 45 (live)
...
$ sandbox explain run.replay --actor country=1 --tick 400
error[state.no_decision]: row 1 of `country` made no decision in tick 400; it decided in tick(s) 245, 272, 275, 306, 336, 362, 367, 398
```

Exit codes: `state.needs_replay` for a save; `state.no_decision` for an actor that did not decide at that tick (`details.decided_ticks` names earlier ticks in which it did); `query.rejected` for a row that is not there, a table no system runs over, or a game without row systems; `state.tick_out_of_range` for a tick the replay does not play.

With `--decisions`, the decision of the subscriber that fires content events carries `content_event`: the event's id, the row, `origin` (`pulse` or `chain`), whether it fired and why not (`dropped`: `row_gone`, `chain_budget` or `not_allowed`), the trigger and the history when it came due (`evaluation`, absent for `row_gone`), and either the `draw` that queued it or `started_by`, the event, option or recurring action that did, with its conditions.

The decision for an event the content no longer has carries no `content_event`.

The conditions of events are evaluated during the replay, on the state the engine evaluated them on (the trigger of a recurring action on the state it was decided on, the `if`s of an effect list on the state the list was applied to). That is in the middle of a tick, so the values can differ from those `--expr` reports for the state at the end of it. A draw or a start that happened before the first tick of the replay is not seen (`draw` or `started_by` is absent).

### `sandbox test-rules <PATH>...`

Runs rule unit tests. A `PATH` is a test file or a directory searched for `.json` and `.jsonc` files (links are skipped). A test states a small world, one rule and what it must give; the rule is compiled against the game's rule schema and evaluated against that world only, so no simulation runs.

| Option | Meaning |
|---|---|
| `<PATH>...` | Test files or directories. |
| `--content <DIR>` | Content layers, for rules written as `{"from": ...}`; repeat for more, base first. |

```jsonc
{
  "tests": [
    {
      "name": "a rich open region qualifies",
      "world": { "region": { "0": { "wealth": 100, "open": true } } },  // table, row, columns
      "scopes": { "region": 0 },                                        // scope name, row
      "condition": "region.open and region.wealth > 50",                // or "value" or "effects"
      "expect": true
    },
    {
      "name": "the harvest event takes grain",
      "world": { "region": { "0": { "wealth": 100 } } },
      "scopes": { "region": 0 },
      "effects": { "from": { "kind": "event", "id": "base:harvest", "field": "/options/0/effects" } },
      "expect": { "writes": [ { "target": "region.wealth", "row": 0, "op": "add", "value": -10 } ] }
    }
  ]
}
```

The names above are examples; `schema rules` lists the tables, columns and scopes of the game. Each test has exactly one of `condition` (a trigger; `expect` is `true` or `false`), `value` (an expression; `expect` is its value) and `effects` (a list of effects; `expect` is `writes` of `{target, row, op, value}` and `events` of `{id, row, delay_days}`, both compared in order). A test may also set `now` (`tick`, `year`, `month`, `day`) and `fired` events (`id`, `table`, `row`, `age_days`). Numbers have at most four decimal places. A test that does not hold, and a rule that does not compile, fail the command with exit `1` (`rules.test_failed`); `result.tests` says which and why. A file that is not a valid test file, or no test at all, exits `3` (`rules.test_invalid`).

### `sandbox capabilities`

Lists what the binary can do, as data: the commands with their flags, the names `schema output` knows, the schema targets, the content kinds, the exit codes and the error codes.

Every argument of a command (and of `global_arguments`) has its `name`, `flag`, `short`, `value` (the name of the value it takes), `positional`, `required`, `repeatable`, `default`, `values` and `help`, and:

| Field | Meaning |
|---|---|
| `value_type` | `switch` (takes no value), `integer`, `path`, `choice` (one of `values`) or `string` (`value` and `help` say its shape). |
| `range` | For an `integer`: `minimum` and `maximum`, both accepted. An argument without a bound of its own has the bounds of its type, up to 18446744073709551615, which a reader of JSON numbers as floating point rounds. A number inside the range can still be refused by what the run reads (a tick past the end of a replay). |
| `conflicts_with` | The other arguments of the same command that cannot be given with this one, by flag. Absent when there are none. It does not say what another argument requires, nor list what only some values exclude (`lab run --sample-memory` with `--jobs` above 1). |
| `file_access` | `read`, `write` or `read_write`: what the command does with the files or directories the argument names. Absent when it names none. It does not cover files written without being named, such as the log and the crash bundle of [`run`](#sandbox-run). |

Fields are added without a new `schema_version`; one that is removed or changes its meaning raises it.

The Rust API of the library crates is published the same way, as data: CI uploads an `api-json` artefact with one rustdoc JSON document per crate of layers 0 to 4 and a `manifest.json` that names the format version. To write it yourself, with the nightly that `.github/workflows/api-json.yml` pins: `cargo +nightly-YYYY-MM-DD xtask api-json [--out <FILE>]` (by default `target/api-json.tar.gz`).

### `sandbox schema`

Prints a published schema. Subcommands:

| Subcommand | Prints |
|---|---|
| `schema content` | The JSON Schema of the content files (generated from the game's Rust types). |
| `schema output <COMMAND>` | The JSON Schema of a command's `--format json` output. `<COMMAND>` is one of `run`, `validate`, `replay`, `bisect`, `inspect`, `query`, `diff`, `explain`, `test-rules`, `capabilities`, `schema`, `bench`, `bake-map`, `save-dump`, `gen-map`, `lab-run`, `lab-report`, `lab-compare`, `mcp`. |
| `schema errors` | The error code catalogue and the exit codes (see [error-codes.md](error-codes.md)). |
| `schema docs` | The documentation of the content kinds (every field) and of the commands. |
| `schema rules` | The rule dictionary of the game: scopes, tables, columns, modifier keys, functions, operators and ceilings. |

Schemas are printed as JSON in both formats; `docs` and `rules` print Markdown in text format. Under `--format json` the document is wrapped in the envelope as `result: { "target": ..., "document": ... }`.

### `sandbox bench`

Times the simulation tick by tick.

| Option | Meaning |
|---|---|
| `--years <YEARS>` / `--ticks <TICKS>` | How long to time. Exactly one is required. Bounded like `run`: at most `10000` years or `4000000` ticks (also for `--warmup-ticks`); above it is a usage error. |
| `--warmup-ticks <WARMUP_TICKS>` | Ticks to run first, untimed (caches, allocator); default `0`. |
| `--seed <SEED>` | World seed (default `1`). |
| `--scenario <SCENARIO>` | Scenario to start from. |
| `--content <DIR>` | A content layer directory; repeat for more, base first. |
| `--budget-p99-ns <NS>` | Fail when the 99th percentile tick time is above this many nanoseconds. |
| `--threads <N>` | Threads the decide systems run on, `1` to `256` (default `1`), as for `run`. With more than one, the time of a decide system is what passed on its thread from its start to its end, beside the others (for a row system with split rows, until its last row was done, including other work the thread took up while it waited), so their sum can exceed the time of the `decide` phase. |

The report has the tick time (p50, p99, max, mean); the same per phase of the tick (`phases`: `commands`, `events`, `decide` with the snapshot, `apply`, `exclusive`, `queue`, `invariants`, `hash`) and per system and stage (`systems`: `decide`, `effects` and `exclusive`); the effects applied per tick (`effects`); how many chunks of state changed per tick (`chunks`); the [memory](#the-memory-section) held at the end of the run (`memory`); and the [rows that failed](#rows-that-failed) (`row_failures`). When the budget is exceeded the command exits `8` (`bench.budget_exceeded`) and still prints the measurements. Timings depend on the machine; they are not part of any determinism guarantee, so compare them only on one machine.

#### The `memory` section

`bench` and `inspect` report the bytes the data takes: `total_bytes`; `tables`, each with `rows`, `column_bytes` (every column, history rings and the slot allocator included) and `indexes` (one per relation column, `$pair` for a pair table, with `entries` and `bytes`); `queue` (the scheduled events and their payloads); and `logs` (`command_records`, `command_records_dropped`, `command_bytes`, `tick_hashes`, `tick_hash_bytes`), which is `null` for a save. They count cells, keys, records and payloads from how many there are, not the room set aside for them, the allocator's overhead or the slack of the trees, so they are below the memory use of the process. A save and a replay of the same world therefore report the same `tables` and `queue`; a replay also holds `logs`, and its `total_bytes` includes their `command_bytes` and `tick_hash_bytes`.

### `sandbox lab run <EXPERIMENT>`

The balance laboratory: plays many seeds of the game, measures each the same way and leaves the series in a directory.

| Option | Meaning |
|---|---|
| `--out <DIR>` | The directory of the runs; made when it does not exist. Required. |
| `--content <DIR>` | A content layer directory; repeat for more, base first. |
| `--jobs <N>` | Worker threads, `1` to `256` (default: the processors of the machine). The runs do not depend on it. |
| `--max-seconds <SECONDS>` | Start no further seed after this long. The seeds already started run to their end and at least one seed is played, so repeating the call always makes progress; `result.complete` says whether every seed has a run. |
| `--force` | Discard the runs the directory holds and start over. Only a directory whose `manifest.json` is the laboratory's is cleared; see *Resuming*. |
| `--sample-memory` | Sample the memory of the seeds this call plays into `memory.json`, for a [soak](#soaks-and-the-memory-gate). One thread plays them, so `--jobs` above `1` is a usage error, and so is a call of more than 100000 samples (seeds times sample years). |

```console
$ sandbox lab run games/sandbox/lab/default-balance.jsonc --out /tmp/balance
default-balance: 200 of 200 seed(s) done, 200 played in this call with 12 thread(s), 93202 ms
runs in /tmp/balance
```

#### The experiment file

A JSONC file of at most 1 MiB, in UTF-8. An unknown key is an error, and every problem in the text of the file, an expression included, is `lab.invalid_experiment` with its `file:line:column` (also in `details`) before anything runs or is written. A file that is larger than 1 MiB or is not UTF-8 is not read as JSONC and gets the same code without a position: the message names the file alone and `details` is `null`. [`games/sandbox/lab/default-balance.jsonc`](../games/sandbox/lab/default-balance.jsonc) is an example; [`games/sandbox/lab/ai-behaviour.jsonc`](../games/sandbox/lab/ai-behaviour.jsonc) measures the AI.

| Key | Meaning |
|---|---|
| `name` | 1 to 64 characters. Required. |
| `years` | Simulated years of every run, `1` to `10000`. Required. |
| `seeds` | `{ "from": 1, "count": 200 }`: the seeds `from`, `from + 1`, ... `from` defaults to `1`, `count` is at most `100000`. Required. |
| `sample_every_years` | Years between two samples (default: `years`). A series is sampled at the start (year `0`), every so many years and at the end; at most 1001 samples. |
| `metrics` | At most 64 of `{ "id", "table", "where", "value", "fold" }`. `id` is 1 to 64 of `A-Z a-z 0-9 _ - .` and unique. `table` is a table of the game or [`engine`](#the-engine-table), the counters of the run since its start (its one row is made at every sample, so the values are cumulative); `where` (optional) is a condition and `value` a number, both expressions of the rule language with the table as their scope, compiled like `query --where`. `fold` is `count` (rows that satisfy `where`; takes no `value`), `sum`, `mean` (truncated toward zero), `min` or `max`. |
| `expect` | At most 256 of `{ "metric", "at", "stat", "min", "max" }`: bounds on the distribution over the seeds. `at` is `"end"` or a sample year; `stat` is `min`, `p5`, `p25`, `p50`, `p75`, `p95`, `max` or `mean`; `min` and `max` (at least one) are whole numbers or decimals in a string (`"2.5"`). `lab run` checks that they are well formed and records them; [`lab report`](#sandbox-lab-report-dir) judges them. |
| `memory` | `{ "warmup_years": 200, "max_bytes_per_century": 8388608 }`: the gate of a [soak](#soaks-and-the-memory-gate) on the growth of the resident set. Both keys are required; at least 3 sample years are at or after `warmup_years`. [`lab report`](#sandbox-lab-report-dir) judges it. |

Seeds times samples times metrics is at most 20000000.

#### The output directory

| File | Content |
|---|---|
| `manifest.json` | What the runs are of: `format` (`parva-lab-1`), `game`, `game_version`, `build` (a hash of the executable), `content_fingerprint`, `map_fingerprint`, `sample_years` and the `experiment`. |
| `runs.jsonl` | One line per seed, in seed order: `seed`, `ticks`, `final_hash` (what `run --seed <seed> --years <years>` prints), `events_run` (scheduled events), `commands` (`applied` and `rejected` per command kind), `series` (per metric its values at `sample_years`, as decimal text, `null` where `mean`, `min` or `max` had no row), `saturated` (metrics of which a sum did not fit) and `error` (`null`, or `tick`, `code` and `message` of a seed that failed). |
| `timing.json` | `wall_ms` of all calls and `ms` per seed. |
| `memory.json` | Only with `--sample-memory`: `format` (`parva-lab-memory-1`), `supported` (whether the system says what the resident set is) and per seed its `samples`, one per sample year: `year`, `rss_bytes` (resident set of the process, from `/proc/self/statm`; `null` on a system other than Linux), `log_bytes` (command and tick hash logs) and `state_bytes` (tables, indexes and event queue), the last two as in the [`memory` section](#the-memory-section). A measurement, not a result: it differs from call to call. |
| `report.json`, `series.csv` | Written by [`lab report`](#sandbox-lab-report-dir). |

`manifest.json` and `runs.jsonl` hold no time and no measurement: they are the same bytes whatever `--jobs` was and however often the work was resumed. While seeds run, their lines are appended as they end; at the end of a call the file is rewritten in seed order.

**Resuming:** the same command plays only the seeds that have no line. A call that plays a seed first removes `report.json` and `series.csv`, which were made from fewer runs; `lab report` makes them again. A last line without a newline, left by a killed process, is dropped and its seed runs again. If a line cannot be written (a full disk), no further line is appended, the file is cut back to its last whole line and the command exits with `io.write_failed`; the same command then continues. A line that is no run of the experiment is refused with `lab.output_mismatch`, which names it; deleting that line keeps the others. Do not run two calls on one directory at the same time.

A directory is resumed when its `manifest.json` matches in everything but `experiment.expect` and `experiment.memory`. A change of the expectations or of the memory gate alone keeps the runs: the manifest is replaced and `report.json` and `series.csv`, which were judged by the old ones, are removed. Anything else that differs (experiment, build, content or map) is `lab.output_mismatch`, and `--force` starts over. It removes `runs.jsonl`, `timing.json`, `memory.json`, `report.json` and `series.csv` only where `manifest.json` has a `format` that starts with `parva-lab-`. A directory that has one of these files without such a manifest (none, another tool's, or one that cannot be read), or that has a link or a directory under one of the names, is refused with and without `--force` and left as it is: choose another directory.

**Failed seeds:** a seed whose tick fails or panics gets a line with its `error` and the other seeds go on. The command then exits `1` with `lab.seed_failed`; `result.failures` lists the first twenty with a command that reproduces each. A failure is a result: it is not played again.

**Strict runs:** the simulations of a laboratory are strict in every build, so the first [row of a row system that fails](#rows-that-failed) ends its seed; nothing is measured over dropped output. The share of failed seeds is therefore the measure of errors (`failed` of `total`). The command that reproduces such a failure is a `run`, which in a release build is not strict: it goes on, exits `0` and names the system in `row_failures`.

**The AI experiment:** `ai-behaviour.jsonc` reports how the computer's countries behave: the percent of orders refused, of turns cut short (by the budget or the limit of orders, see [`engine`](#the-engine-table)) and of turns that failed, the goals held by stage and the orders remembered as unconfirmed. The percent of failed turns is zero in every report, since only seeds that ran to the end are measured: errors are caught by `failed` and the failing exit of `lab run` and `lab report` (`lab.seed_failed`; a report with a broken expectation names that first), and the experiment has no expectation on that metric. The orders by kind are in `commands` of `report.json`.

```console
$ sandbox lab run games/sandbox/lab/ai-behaviour.jsonc --out /tmp/ai
$ sandbox lab report /tmp/ai
```

The JSON `result` (`schema output lab-run`; the `command` of the document is `lab-run`, also for a usage error; a command line that names no subcommand of `lab` is `parse`) carries the game, the content summary, the experiment's name, `out`, the paths `manifest`, `runs`, `timing` and `memory` (`null` when the directory has no `memory.json`), `jobs`, `total`, `done`, `ran`, `complete`, `failed`, `failures` and `wall_ms`.

### `sandbox lab report <DIR>`

Makes a report from the directory of a `lab run`: how every metric is distributed over the seeds, and whether the expectations of the experiment hold.

| Option | Meaning |
|---|---|
| `<DIR>` | The directory of a `lab run` of this game. |
| `--csv` | Also write `series.csv`. |

```console
$ sandbox lab run games/sandbox/lab/default-balance.jsonc --out /tmp/balance
$ sandbox lab report /tmp/balance
```

The report is made again from `manifest.json` and `runs.jsonl` on every call and holds no time, so the same runs give the same bytes. It writes `report.json` and, with `--csv`, `series.csv`; without `--csv` a `series.csv` of an earlier call is removed. Nothing else in the directory changes. A directory without a manifest of the laboratory, one of another game, or one with a link under one of the laboratory's names is refused with `lab.output_mismatch`.

**Statistics.** A distribution is over the seeds that ran to the end; failed seeds are listed and left out. It has the number of `seeds` with a value, `min`, `p5`, `p25`, `p50`, `p75`, `p95`, `max`, the `mean` (truncated toward zero) and a `histogram` of ten equally wide bins from `min` to `max` (a value is in bin `10 * (value - min) / (max - min + 0.0001)`, rounded down). Percentiles are nearest ranks: the least value that the given share of the seeds does not exceed. Numbers are decimal text, `null` when no seed has a value. `standard_error_points` is the most the standard error of a share of the seeds can be, in percentage points (`50 / sqrt(seeds)`, about `3.5` for 200 seeds): a smaller difference between two such shares says little about the balance.

**Expectations.** Each expectation of the experiment is judged by its `stat` at its sample year and `holds` when the value is within `min` and `max`; one that has no value does not hold. When one does not hold the command exits `1` with `lab.expectation_failed`: `error.details.broken` and `result.expectations` name the metric, the statistic, the value and the bounds. Otherwise, when the [memory gate](#soaks-and-the-memory-gate) does not hold, it exits `8` with `lab.memory_gate_failed`, and otherwise, when a seed failed, `1` with `lab.seed_failed`. The report is written in all cases.

A directory that is not complete is reported on as it is, expectations included, with `complete: false`; the exit code does not say so. The next `lab run` that plays a seed removes the report.

`report.json` (`format` `parva-lab-report-1`) has the `experiment`, `game`, `game_version`, `build`, the two fingerprints, `years`, `seeds`, `total`, `done`, `complete`, `failed` (`seed`, `tick`, `code`, `message`), `standard_error_points`, `sample_years`, `metrics` (`id`, `saturated_seeds` and a `distribution` per sample `year` in `samples`), `events_run` and `commands` (distributions of the totals of a run, `applied` and `rejected` per command kind) and `expectations`. `series.csv` has the columns `seed`, `year` and one per metric, one line per seed and sample year reached, empty where there is no value.

The JSON `result` (`schema output lab-report`; `command` is `lab-report`) carries `experiment`, `dir`, the two fingerprints, the paths `report` and `series`, `total`, `done`, `complete`, `failed`, `failures` (the first twenty, each with a command that reproduces it; the directory does not record content layers, so add the `--content` layers the run was given), `standard_error_points`, `run_ms` (the time all `lab run` calls took), `metrics` (per metric the distribution after the last sample year), `expectations`, `broken` and `memory` (`null` when the directory has no `memory.json` and the experiment no `memory` gate).

#### Soaks and the memory gate

A soak plays few seeds for a long time to find what grows without end. [`games/sandbox/lab/soak.jsonc`](../games/sandbox/lab/soak.jsonc) is an example:

```console
$ sandbox lab run games/sandbox/lab/soak.jsonc --out /tmp/soak --sample-memory
$ sandbox lab report /tmp/soak
```

**One process per seed.** The seeds of one call run one after another in the same process, and the allocator keeps part of the memory of a finished simulation. A later seed starts with a larger resident set and grows into that room first, so its growth is measured too low (by about a quarter for the second seed of the sandbox soak). A leak that every seed has still shows in the first seed; growth that only the world of a later seed has can be missed. To measure every seed from a fresh process, repeat `lab run ... --sample-memory --max-seconds 0`, which plays one seed a call, until `result.complete`; the nightly job does so.

The gate is not on the size of the resident set, which depends on the content, the map and the allocator, but on its growth: for every seed that ran to the end, the slope of the least squares line through the samples from `warmup_years` on, in bytes per 100 years. The steepest seed is judged. The warm-up is for what grows and then stops: allocator pools, caches and logs with a limit (the laboratory keeps the newest 65536 commands).

`result.memory` of `lab report` has `warmup_years` (a quarter of the run without a `memory` section), `max_bytes_per_century`, `seeds` (with a slope), `seed` (the steepest), its `bytes_per_century`, and beside it `log_bytes_per_century` and `state_bytes_per_century` as the engine counts them, `peak_rss_bytes`, `holds` and `problem`. When the command line has something to do about the `problem` (seeds without samples), `hint` says what; otherwise the key is absent, not `null`. The tick hash log keeps every tick, so logs grow without a leak; that share is what `log_bytes_per_century` says. `report.json` holds none of this.

`holds` is `false`, and the command exits `8` with `lab.memory_gate_failed`, when the growth is above the gate, and also when there is nothing to judge: no `memory.json`, a seed with fewer than 3 samples from the warm-up on (played without `--sample-memory`; `--force` starts over) or no seed that ran to the end. On a system other than Linux the samples have no resident set and `holds` is `null`: the gate is not judged.

**In CI.** `.github/workflows/lab.yml` plays a smoke run of the balance experiment (4 seeds of 5 years; a broken expectation only warns) on pushes and pull requests. Its nightly run (also started by hand) plays the whole experiment (200 seeds of 150 years), the sandbox soak and a soak of the [stress world](../games/stress/README.md) at 30000 provinces, both soaks one seed a call, and uploads the runs and reports.

### `sandbox lab compare <DIR_A> <DIR_B>`

Sets the runs of two directories side by side, seed by seed: before and after a change of the content or the engine, or a game with and without a mod. Nothing is written.

| Option | Meaning |
|---|---|
| `<DIR_A>`, `<DIR_B>` | Directories of `lab run`s of this game. |
| `--at <YEAR>` | Compare the metrics after this many years, a sample year of both (default: the last one they share). |

```console
$ sandbox lab run games/sandbox/lab/default-balance.jsonc --out /tmp/before
$ sandbox lab run games/sandbox/lab/default-balance.jsonc --out /tmp/after \
    --content games/sandbox/content/base --content games/sandbox/content/mods/test_mod
$ sandbox lab compare /tmp/before /tmp/after
```

The same seed in both directories is one pair. A metric is compared when both define it alike (`table`, `where`, `value`, `fold`), over the pairs that ran to the end in both and have a value there: the distribution of each side, the `difference` of every statistic (`b` minus `a`) and how many seeds `increased`, `decreased` or stayed `unchanged`. `saturated_pairs` counts the pairs in which a `sum` did not fit on either side at some sample year of the run, so the values compared may be the limit instead of the sum. No significance is claimed. When the two run for the same number of years, `counters` compares the totals of the runs the same way (`events_run`, `commands.<kind>.applied` and `commands.<kind>.rejected`) and `same_final_hash` counts the pairs that end in the same world.

The JSON `result` (`schema output lab-compare`; `command` is `lab-compare`) carries `a` and `b` (the directory, experiment, game version, build, fingerprints, `years`, `total`, `done`, `failed`, `complete`), `year`, `paired`, `only_in_a`, `only_in_b`, `failed_pairs`, `standard_error_points`, `same_final_hash` (`null` when the years differ), `metrics`, `counters`, `metrics_only_in_a`, `metrics_only_in_b` and `redefined_metrics`. A difference does not change the exit code. Two directories without a seed that ran to the end in both are `lab.output_mismatch`, and a `--at` that is not a sample year of both is `usage.invalid_arguments`.

### `sandbox mcp`

Serves the game to an agent as a [Model Context Protocol](https://modelcontextprotocol.io/) server over stdio (revisions `2026-07-28` and `2025-11-25`, tools only). Every tool call runs one command of the same binary as a process of its own with `--format json`, so a tool answers what the command line answers.

| Option | Meaning |
|---|---|
| `--root <DIR>` | A directory the tools may read; repeat for more. Required. |
| `--work-dir <DIR>` | The only directory the tools may write to ([Paths](#paths) says what another process can do about that). Required. It must exist. It may lie in a root, but it may not be one or hold one (`mcp.directory_invalid`, exit `3`). |
| `--max-seconds <SECONDS>` | The longest a tool call may take, `1` to `86400` (default `600`). A command that takes longer is killed. |
| `--max-years <YEARS>` | The most years a `run_simulation` (`ticks`: 366 a year) or a `lab_run` experiment may simulate (default `1000`, at most `10000`). |
| `--max-seeds <SEEDS>` | The most seeds of a `lab_run` experiment (default `1000`). |

A client is configured with the command, for example:

```json
{
  "mcpServers": {
    "sandbox": {
      "command": "/path/to/sandbox",
      "args": ["mcp", "--root", "/path/to/project", "--work-dir", "/path/to/project/target/mcp"]
    }
  }
}
```

The server ends when its stdin does. A client therefore keeps stdin open until it has its answers.

#### Tools

| Tool | Command | Writes |
|---|---|---|
| `describe` | `capabilities`; `schema <...>` with `schema` (and `command` for `output`) | nothing |
| `validate_content` | `validate` | nothing |
| `test_rules` | `test-rules` | nothing |
| `run_simulation` | `run`, with `--save-out` (`save_out`, `.prvs`) and `--replay-out` (`replay_out`, `.prvr`) | new files of the work directory |
| `inspect_state`, `query_state`, `explain_state` | `inspect`, `query`, `explain` (`explain_state` takes `why` and `postings` too) | nothing |
| `diff_states`, `verify_replay`, `bisect_replay` | `diff`, `replay`, `bisect` | nothing |
| `lab_run`, `lab_report` | `lab run`, `lab report` | a directory of the work directory |
| `lab_compare` | `lab compare` | nothing |

"Nothing" leaves one thing out: a long result of any tool is kept in `work:.mcp-results/` (see [Results and limits](#results-and-limits)).

The arguments of a tool are the flags of its command with `_` for `-` (`where`, `order_by`, `ignore_identity`); `tools/list` gives the JSON Schema of each. No tool writes content or replaces a save or a replay, and `--force`, `--inject-fault`, `--watch-content`, the other development flags and `bench` are not offered. Where the command line hints at such a flag, the result carries the server's own `hint`, and `describe` lists the commands without `--force`, both as the capabilities and as `schema` `docs`. `run_simulation` reads no `config.jsonc` of the user and keeps the crash bundle of a failed run below `.mcp-data` in the work directory.

#### Paths

Every path a tool takes is relative, with `/` separators:

| Written | Names |
|---|---|
| `content/base` | that path of the first read root that has it |
| `root2:content/base` | that path of the second `--root` |
| `work:runs/a.prvs` | that path of the work directory |

Files to write (`save_out`, `replay_out`, `out` of `lab_run`, `dir` of `lab_report`) are always in the work directory, with or without `work:`; names starting with `.mcp-` are the server's own. Absolute paths, `..`, `.`, backslashes, colons, control characters, names ending in a dot or a space and Windows device names are refused, and so is every symbolic link (or other reparse point) below a root or the work directory: links are not followed. The paths in a result are written the same way, so they can be passed to the next call.

The checks happen before the command opens the files, and are repeated when it ends: a result is withheld when a link was put in the way meanwhile. **This does not close the race.** A second local process that can write to a read root or to the work directory can swap a directory for a link at the right moment and make a command write a file outside these directories (through the work directory or a directory above it) or read one from outside them. A file written that way is not taken back, also when the result is withheld, and a link that is swapped back before the command ends is not seen at all: the call answers as usual. In the same way an experiment file of `lab_run` that changes after the server has read it is not held to `--max-years` and `--max-seeds`, only to the limits of `lab run` itself and to `--max-seconds`. Hard links and mounts are not seen either.

**The server is not a sandbox**: it bounds what its client can name, not what other programs of the user can do. Open the roots, the work directory and the directories above them for writing only to processes you trust as much as the server. A process that is confined more tightly than the server, such as the shell of a sandboxed agent, could otherwise use it to write where it may not.

#### Results and limits

The result of a call that ran a command is its envelope as `structuredContent` (and as text), with `isError` set when `ok` is `false`. A call the server refuses or has to stop is a text result with `isError`. A result longer than 48000 bytes is written to `work:.mcp-results/` and returned summed up: the envelope with the short fields of `result`, its error message cut to 2000 bytes, and `truncated: { bytes, file, omitted }`. `omitted` names what is left out: fields of `result`, `result` when all of it is, and `error.details`. When the file cannot be written, `file` is `null` and `file_error` says why.

A server leaves at most 64 MiB of these files: when a new one does not fit, it removes the oldest of the files it wrote (never the new one). The summary of that call says so in `truncated.removed: { count, files }`, which names the first 20; a tool that is later given the path of a result that is not there says that it was probably removed. A client that reads the files with its own tools only finds them gone, so it should read a result before it makes many more long calls. Files of earlier or other servers on the same work directory stay, and so do the last 64 MiB after the server has ended; removing them is up to you.

Calls run one at a time, in the order they arrive; `ping`, `tools/list` and `server/discover` are answered while one runs. `notifications/cancelled` kills the command of a call, and so does the end of stdin; a command also ends by itself when the server is killed. A client that sends a `progressToken` gets the seconds a call has taken, once a second.

`lab_run` starts no further seed after half of `--max-seconds` (or after its `max_seconds`, if that is less); when `complete` is `false`, the same call again continues. A call that is cancelled or killed keeps the seeds that ended. The text of content, saves and error messages reaches the client as data of a result: treat it as untrusted.

## parva

Commands that need no game. `parva --help` lists them; `--format` and `--log-level` work as above.

### `parva bake-map <SOURCE_DIR>`

Bakes a map source directory into a map artifact.

| Option | Meaning |
|---|---|
| `<SOURCE_DIR>` | The map source directory (`provinces.png`, `provinces.jsonc`, optional `adjacency_overrides.jsonc` and `geography.jsonc`). |
| `-o, --out <FILE>` | Where to write the artifact. |
| `--check` | Check the source and report, but write nothing. |
| `--dry-run` | Bake and report where the artifact would be written (`result.would_write`), without writing it. |
| `--force` | Replace the artifact file if it exists; without it an existing file exits `2` with `io.would_overwrite`. |

```console
$ parva bake-map games/sandbox/map/source --check
...
baked 1952x1720 map: 710 provinces (566 land, 143 water, 1 impassable), 2048 links (2043 borders, 5 overrides), 2113 border polylines
0 error(s), 20 warning(s)
```

Diagnostics are printed as `error[MAPBAKE_...]` or `warning[MAPBAKE_...]`; see [error-codes.md](error-codes.md#map-baker-diagnostics). A source with errors exits `7` (`bake.rejected`) and produces no artifact; unreadable source files exit `3` (`bake.source_unreadable`). Warnings do not fail the bake.

### `parva gen-map`

Generates a synthetic map and bakes it, for stress and scale tests. The map is a jittered grid that wraps horizontally, about twice as wide as high, with water (30% of the provinces), impassable mountains, terrain and a two level region tree. Everything is integer: equal `--provinces` and `--seed` give a bit-equal artifact on every platform, so keep the two numbers and not the file (30000 provinces are about 8 MB).

| Option | Meaning |
|---|---|
| `--provinces <N>` | How many provinces, `1` to `65535`; outside that range is a usage error (exit `2`). |
| `--seed <SEED>` | Seed of the map (default `1`). |
| `-o, --out <FILE>` | Where to write the artifact. |
| `--dry-run` | Generate, bake and report where the artifact would be written (`result.would_write`), without writing it. |
| `--force` | Replace the artifact file if it exists; without it an existing file exits `2` with `io.would_overwrite`. |

```console
$ parva gen-map --provinces 1000 --seed 1 --out stress.pmap
generated 552x264 map from seed 1: 1000 provinces (672 land, 300 water, 28 impassable), 2854 links
wrote stress.pmap (261812 bytes)
```

### `parva save-dump <FILE>`

Prints a save or replay file as JSON: the header (with its section table) and the decoded contents.

```console
$ parva save-dump run.replay
{
  "commands": [],
  "end_tick": 730,
  "header": { ... }
}
```

A file that is corrupt, truncated, above a limit or of an unsupported version exits `5` (`save.invalid`).

A dump builds at most `33554432` JSON values over everything it prints. A queued event of a save and a command of a replay count as `64` of them each, a refused command as `112` and a tick hash of a replay as `50`, so a save with about half a million queued events, a replay with about half a million commands (some three hundred thousand when they were refused), or a replay of about 650,000 ticks, or more, is refused with the same code. These share the budget, so a long run with many commands is refused earlier. `run`, `inspect`, `replay` and the other commands that load such a file are not bound by this. The budget bounds what is printed, not the memory to a small figure: the dump of a large file it accepts can take more than 1 GB.

### `parva schema`

`schema output <COMMAND>` and `schema errors` work as in `sandbox`. `schema content`, `schema docs` and `schema rules` need a game and exit `2` with `usage.requires_game`; use `sandbox schema ...`.

**The economy experiment:** `economy.jsonc` plays 200 seeds of 150 years and holds the economy to expectations on debt, population, how well the people are served, prices and the gold that enters or leaves the world. Its metrics fold one table each, and no table keeps what a market exported, so it does not measure trade.

## The windowed client

`sandbox` is also the game's client. It starts only when run with no arguments or with a mode flag; the other client flags do not start it on their own (so `sandbox --save my.prvs` is a command line error, and `sandbox --play --save my.prvs` is correct).

| Flag | Meaning |
|---|---|
| (none), `--play` | The game in a window. Keys: `Space` pauses, `1` to `5` set the speed, `M` goes from the political to the development map, then to the news age map, the price map, the population map and back (from the debug map, to political), `F12` opens and closes the developer tools (closed at the start). |
| `--smoke-offscreen [--frames N]` | `N` is at least `180` (default `240`); a smaller value is a command line error (exit `2`), because the script needs about 110 frames and its result would depend on the machine. The same frame loop without a window, driven by a script that selects a province, sends a tax command, reads the explanation tooltip, saves and loads, shows the debug map and the Turkish panels, swaps the content of the running game, follows an event chain to the player's choice, answers it, loads the save made before the swap and checks that the map and the UI were drawn. Needs a GPU adapter (a software one is enough). Exits `3` and prints `SKIPPED` when there is none and `PARVA_REQUIRE_GPU` is not set. |
| `--bench` | The frame-time measurement, five runs one after the other, each in a window of its own. The frames are drawn into 1920 by 1080 physical pixels at interface scale 1 on every display (see below). The one `RESULT:` line at the end is the verdict: `PASS` (exit `0`), `FAIL` (`1`) or `INVALID` (`2`). |

Modifiers: `--seed <N>`, `--threads <N>` (see below), `--save <FILE>` (where Save writes and Load reads; default `sandbox.prvs`), `--content <DIR>` (repeatable), `--ui-layer <DIR>` (repeatable), `--locale <en|tr>` (default `en`; the button on the panel switches it in the window), `--no-devtools` (leaves the developer tools out), `--screenshot <FILE>` (writes the last frame of a smoke run as a PNG), `--frames <N>`.

**Threads.** The game in a window and `--bench` run the simulation on `4` threads, or one per core on a machine with fewer; `--smoke-offscreen` runs it on one. `--threads <N>` (`1` to `256`, as for `run`) says otherwise, and `--threads 1` keeps the simulation on a single thread. A loaded game keeps the number, every run of a `--bench` gets the same one (the first line of the report names it), and when the threads cannot be started the client says so on stderr and goes on with one. The number is not a setting of the content or of a save and changes no result; on a game as small as the sandbox it can make a tick slightly slower rather than faster.

The panels are data: `games/sandbox/content/ui/*.jsonc` holds the screens, styles, theme colours and bindings, and `games/sandbox/content/l10n/<locale>/*.ftl` holds the client's own texts. The texts of the content itself (the names of countries and modifiers, events and their options) belong to the content layers, in `<layer>/l10n/<locale>/`, under the keys their definitions name (`name`, `title`, `description`, `label`); the base content's are in `games/sandbox/content/base/l10n/`. A layer, of content (`--content`) or of the interface only (`--ui-layer`), is read the same way: its `ui/` directory (with its own `layer.jsonc`) patches or adds panel definitions and its `l10n/<locale>/` directory adds or replaces messages. The content loader skips `ui/`, so it changes neither the content nor its fingerprint. The panels are set in DejaVu Sans, which the game ships.

The first country the player plays is Italy; "Play as" on the province panel takes another, and the AI takes over the one left. An event with a choice opens a window; its option is chosen there, and the default is taken at the deadline it names. The notifications on the left tell what happened.

When a choice comes up while the game runs, the game stops on that very day, at every speed and also while the window is minimised; the top panel and the window say why, and it goes on at the speed it had once every waiting choice is answered. A game that was paused stays paused (the client runs the one day that applies the answer, so the window closes). A key pressed before the stop is on the screen does not run past it: `Space` then counts as the pause it was meant as, and a speed key sets the speed the game goes on at. After that, `Space` or a speed key runs on without answering: the same choice does not stop the game again, a new one does, and after a speed set by hand nothing goes on by itself. Loading a running game with a waiting choice stops it at once; going back on the timeline stops the game again when it comes to a choice it has to ask anew. The simulation is not told: saves, replays and the command line run the same without it.

Save writes the game as it stands. An order that waits for its day (a tax order, a choice, "Play as") is applied first, by running one day; the client's own order that says who plays at the start does not count.

A window narrower than 1000 logical pixels shows the first three columns of the country table, so that the map stays in view between the panels. The client logs warnings and errors to stderr; that is the log its notifications refer to. The command line commands are not affected: with `--format json` they write nothing to stderr.

**The economy.** Beside the country table the side panel has tabs for a market, the population and the budget. The market panel lists the price, supply and demand of each good; hovering a row of one of your own markets shows what the price is made of, the items of `explain --why`. The population panel lists the provinces of a country and, for your own, its strata. The budget panel lists the treasury, its income and its expenses. The price map colours land by the price of one good in its market (press the button again for the next good), the population map by the people of each province; both follow what your country knows.

**What the player knows.** The province panel and the country table show what the country the player plays knows, not what is. A value of another country is as old as the news of it takes to reach the capital and is shown with its age; what is not known is `?`. The country table has a News column, and the news age map (button or `M`) colours every province by the age of the news of it. Orders about another country's province follow the owner the panel shows. The developer tools are not filtered, and neither are the political and development maps: the **development map shows the true development** of every province and the political map the true owners.

The debug map mode paints a column of the province table as it is; choosing it again moves to the next column (development, owner, kind, population, besieger, siege days). Its button is there only while the developer tools window is open (`F12`), and closing the window goes back to the political map. The tools have a Knowledge tab and an AI tab (see [`parva_devtools`](../crates/parva_devtools/README.md)); the recorded decisions of the AI tab need a debug build.

In a debug build the client reloads changed content, UI definitions, translations and shaders while it runs, and records a timeline for the developer tools. A change of content that adds, removes or reorders definitions or event options is refused with a notification (`swap.needs_restart`) that names the content kinds; restart the game. Content that does not build leaves the old content running: the notification shows the first problem and how many more there are, and the log has all of them. The notification is taken back when the files load again (the same holds for UI definitions and translations). Release builds (and `--bench`) reload nothing.

**The verdict of `--bench`.** Each run is a process of its own, with 120 warm-up frames and then `--frames` measured ones (default `1500`). The *work time* of a frame is its CPU work, without the wait for a drawable, plus its GPU time. For every frame the median of the work time over the five runs is taken, and the worst of those medians passes at `8` ms or less. Each run prints its own report, and the summary lists the raw worst frame of each run and the heaviest frames of the median. The verdict counts on an external display at scale `1`: on another scale the result line adds `scope=information-only` (the word and the exit code are the same), and the program cannot tell an external display from a built-in one at scale 1. A run that does not finish or does not measure every frame (a closed window, for example) stops the measurement; it is `INVALID`, as are runs on different adapters or display scales. A measurement that cannot start is `INVALID` too.

`--bench` measures one surface whatever the display: 1920 by 1080 physical pixels at interface scale 1, in a window of 1920 by 1080 logical points without decorations. On a HiDPI Mac the system stretches that surface over the window, so the picture looks soft; on other systems the window itself is 1920 by 1080 physical pixels. The `window:` line of the report says what was drawn and, separately, the display's scale and the window's size; a run that did not draw every measured frame into 1920 by 1080 at scale 1 is `INVALID`. A change of the window or of the display during the run is marked on that line. It is the shipped game that is measured: a run with `--content` or `--ui-layer`, or one in which the country table or the nested tooltip the script works with did not come on screen, is `INVALID` too. `--bench-native-scale` draws at the display's own resolution and scale, to see what that costs; its verdict is always `INVALID`.

`--bench` has diagnostic switches (`--bench-native-scale`, `--bench-no-borders`, `--bench-no-lod`, `--bench-split-passes`, `--bench-no-vsync`, `--bench-gpu-filler <1-64>`, `--bench-dump <FILE>`). Any switch that changes what is measured makes the verdict `INVALID`: a diagnostic run explains a result, it never passes one. `--bench-dump` changes nothing of the measurement: it writes one CSV row per measured frame, one file per run (`bench.csv` gives `bench-1.csv` to `bench-5.csv`), and when one of those files is already there no run starts (`INVALID`, exit `2`).

The client opens a window, so do not run `--play` or `--bench` in a container or over SSH without a display. `PARVA_REQUIRE_GPU=1` turns a missing adapter into an error instead of a skip.
