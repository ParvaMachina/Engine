# Command line

The engine's commands are a library (`parva_cli`) that a game's binary embeds, because a game is Rust code linked statically and a game-independent binary cannot build a game's simulation. Two binaries expose them:

| Binary | Commands | Built with |
|---|---|---|
| `sandbox` (the reference game) | `run`, `validate`, `replay`, `bisect`, `schema`, `bench` | `cargo run -p sandbox [--no-default-features] -- <command>` |
| `parva` (no game) | `bake-map`, `save-dump`, `schema` | `cargo run -p parva_cli -- <command>` |

`sandbox` is the game's command line **and** a windowed client; see [The windowed client](#the-windowed-client). Pass `--no-default-features` to build the command line alone, without any presentation crate.

In the examples below, `sandbox ...` stands for `cargo run -q -p sandbox --no-default-features -- ...`, and `parva ...` for `cargo run -q -p parva_cli -- ...`. Inside the development container, prefix with `tools/dev/run.sh`.

## Conventions for agents and scripts

- Every command takes `--format text|json` (default `text`) and `--log-level off|error|warn|info|debug|trace` (default `off`; logs go to stderr). No command ever prompts.
- With `--format json`, **exactly one JSON document goes to stdout and nothing to stderr**, on success and on failure. With `--format text`, results go to stdout and errors to stderr as `error[<code>]: <message>`.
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
| `--from-save <FILE>` | Resume the world of a save (written by `--save-out`) instead of starting a new game. The save must come from this game, content and map, or the command exits `5` with `save.identity_mismatch`; a file that is not a save exits `5` with `save.invalid`. `--replay-out` then embeds the save, so the replay reproduces from it. |
| `--content <DIR>` | A content layer directory; repeat for more layers, base first. Without any, the game's default layers are used. |
| `--replay-out <FILE>` | Write the run as a replay file. |
| `--hash-interval <N>` | Keep every N-th tick hash in the replay (default `1`; the last is always kept). |
| `--save-out <FILE>` | Write the final state as a save file. |
| `--trace-out <FILE>` | Write the world hash and every table hash of every tick, for `bisect --trace`. |
| `--measure` | Time every tick and report the statistics. |

```console
$ sandbox run --headless --years 1
sandbox 0.0.0: ran 365 tick(s), tick 0 -> 365 (1401-01-01)
final hash 0xfd6fa1506fef506e
seed 1, scenario default, content cdc57798dabf0c56ef94f0a45e1a91a68cbd473f2aad95421388d61ef50e24f6
commands: 0 applied, 0 rejected
```

A run resumed from a save reaches the hash the uninterrupted run reaches: `run --ticks 30 --save-out a.prvs` followed by `run --ticks 40 --from-save a.prvs` ends in the hash of `run --ticks 70`.

The JSON `result` carries the game and its version, the content summary (fingerprint, layers, definitions per kind, conflicts), `seed`, `scenario` (empty after `--from-save`), `start` (`scenario` or `save`), `start_tick`, `end_tick`, `ticks_run`, `end_date`, `final_hash`, command counts, `metrics`, and the files written.

### `sandbox validate`

Compiles the content and reports every problem. Content that compiles is then checked by the game for what only the game knows (for the sandbox: every country's capital is a land province of the map that no other country owns, every event writes only columns content may write), so what validates here starts a game in `run`.

| Option | Meaning |
|---|---|
| `--content <DIR>` | A content layer directory; repeat for more, base first. |
| `--warnings-as-errors` | Fail on warnings too. |

```console
$ sandbox validate
content is valid: 0 error(s), 0 warning(s)
layers [base], 19 country, 4 modifier, 8 event; fingerprint cdc57798dabf0c56ef94f0a45e1a91a68cbd473f2aad95421388d61ef50e24f6
```

Content errors exit `4` with `content.invalid`; so do the game's setup findings, which are reported as `setup.invalid` errors with the position of the definition. A layer that holds no `.json` or `.jsonc` file is reported as a `layer.empty` warning: it changes nothing, which is nearly always a wrong path. The diagnostics, each with its own `content.*`, `rules.*`, `setup.*` or `layer.*` code, a severity, `file`, `line`, `column` and a `help` text, are in `result.diagnostics` (the error itself says how many errors there are). A layer directory that cannot be opened exits `3` with `content.layer_unreadable`.

### `sandbox replay <FILE>`

Re-runs a replay and verifies every recorded hash.

| Option | Meaning |
|---|---|
| `<FILE>` | The replay file (written by `run --replay-out`). |
| `--content <DIR>` | A content layer directory; repeat for more, base first. |
| `--ignore-identity` | Run even when the replay was recorded with other content or another map. |

```console
$ sandbox replay run.replay
run.replay: 730 tick(s) reproduced (730 hashes, 0 commands), final hash 0x97e0466ec5081799
```

A tick hash that differs from the recording exits `6` (`replay.diverged`); commands that ran differently than recorded also exit `6` (`replay.commands_differ`). A replay made by another game, content or map exits `5` (`save.identity_mismatch`) unless `--ignore-identity` is given.

### `sandbox bisect <FILE>`

Finds the first tick (and table) where a replay diverges from the current build.

| Option | Meaning |
|---|---|
| `<FILE>` | The replay file. |
| `--trace <FILE>` | A trace from the reference build (`run --trace-out`); adds the table level. |
| `--content <DIR>` | A content layer directory; repeat for more, base first. |
| `--ignore-identity` | Run even when the replay was recorded with other content or another map. |

```console
$ sandbox bisect run.replay --trace run.trace
run.replay: no divergence (730 hashes compared against trace)
```

The JSON `result` has `diverged`, `tick`, `window_start`, `exact`, `expected_hash`, `actual_hash`, `tables` and `hashes_checked`; the fields about the divergence are `null` when there is none. `exact` is `false` when the replay keeps fewer hashes than ticks (see `run --hash-interval`): the answer is then the window `window_start` to `tick`. With a trace the answer names the first tick and the tables whose hash differs. Finding a divergence is the command's result, so it exits `0`; read `diverged`.

A typical hunt for a nondeterminism bug: on the reference build run `run --replay-out a.replay --trace-out a.trace`, copy both files to the suspect build, and run `bisect a.replay --trace a.trace`.

### `sandbox schema`

Prints a published schema. Subcommands:

| Subcommand | Prints |
|---|---|
| `schema content` | The JSON Schema of the content files (generated from the game's Rust types). |
| `schema output <COMMAND>` | The JSON Schema of a command's `--format json` output. `<COMMAND>` is one of `run`, `validate`, `replay`, `bisect`, `schema`, `bench`, `bake-map`, `save-dump`. |
| `schema errors` | The error code catalogue and the exit codes (see [error-codes.md](error-codes.md)). |

Schemas are printed as JSON in both formats. Under `--format json` the document is wrapped in the envelope as `result: { "target": ..., "document": ... }`.

### `sandbox bench`

Times the simulation tick by tick.

| Option | Meaning |
|---|---|
| `--years <YEARS>` / `--ticks <TICKS>` | How long to time. Exactly one is required. |
| `--warmup-ticks <WARMUP_TICKS>` | Ticks to run first, untimed (caches, allocator); default `0`. |
| `--seed <SEED>` | World seed (default `1`). |
| `--scenario <SCENARIO>` | Scenario to start from. |
| `--content <DIR>` | A content layer directory; repeat for more, base first. |
| `--budget-p99-ns <NS>` | Fail when the 99th percentile tick time is above this many nanoseconds. |

The report has the tick time (p50, p99, max, mean), the same per system and stage (`decide` and `effects`), and how many chunks of state changed per tick. When the budget is exceeded the command exits `8` (`bench.budget_exceeded`) and still prints the measurements. Timings depend on the machine; they are not part of any determinism guarantee, so compare them only on one machine.

## parva

Commands that need no game. `parva --help` lists them; `--format` and `--log-level` work as above.

### `parva bake-map <SOURCE_DIR>`

Bakes a map source directory into a map artifact.

| Option | Meaning |
|---|---|
| `<SOURCE_DIR>` | The map source directory (`provinces.png`, `provinces.jsonc`, optional `adjacency_overrides.jsonc`). |
| `-o, --out <FILE>` | Where to write the artifact. |
| `--check` | Check the source and report, but write nothing. |

```console
$ parva bake-map games/sandbox/map/source --check
...
baked 1952x1720 map: 710 provinces (566 land, 143 water, 1 impassable), 2048 links (2043 borders, 5 overrides), 2113 border polylines
0 error(s), 20 warning(s)
```

Diagnostics are printed as `error[MAPBAKE_...]` or `warning[MAPBAKE_...]`; see [error-codes.md](error-codes.md#map-baker-diagnostics). A source with errors exits `7` (`bake.rejected`) and produces no artifact; unreadable source files exit `3` (`bake.source_unreadable`). Warnings do not fail the bake.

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

### `parva schema`

`schema output <COMMAND>` and `schema errors` work as in `sandbox`. `schema content` needs a game and exits `2` with `usage.requires_game`; use `sandbox schema content`.

## The windowed client

`sandbox` is also the game's client. It starts only when run with no arguments or with a mode flag; the other client flags do not start it on their own (so `sandbox --save my.prvs` is a command line error, and `sandbox --play --save my.prvs` is correct).

| Flag | Meaning |
|---|---|
| (none), `--play` | The game in a window. Keys: `Space` pauses, `1` to `5` set the speed, `M` switches the map mode. |
| `--smoke-offscreen [--frames N]` | `N` is at least `60` (default `120`); a smaller value is a command line error (exit `2`), because the script needs about 25 frames and its result would depend on the machine. The same frame loop without a window, driven by a script that selects a province, sends a tax command, reads the explanation tooltip, saves and loads, and checks that the map and the UI were drawn. Needs a GPU adapter (a software one is enough). Exits `3` and prints `SKIPPED` when there is none and `PARVA_REQUIRE_GPU` is not set. |
| `--bench` | The frame-time measurement, in a window, on a 1920 by 1080 logical window. The verdict is the `RESULT:` line (`PASS`, `FAIL` or `INVALID`). |

Modifiers: `--seed <N>`, `--save <FILE>` (where Save writes and Load reads; default `sandbox.prvs`), `--content <DIR>` (repeatable), `--no-devtools`, `--screenshot <FILE>` (writes the last frame of a smoke run as a PNG), `--frames <N>`.

`--bench` has diagnostic switches (`--bench-no-borders`, `--bench-no-lod`, `--bench-split-passes`, `--bench-no-vsync`, `--bench-gpu-filler <1-64>`, `--bench-dump <FILE>`). Any switch that changes what is measured makes the verdict `INVALID`: a diagnostic run explains a result, it never passes one.

The client opens a window, so do not run `--play` or `--bench` in a container or over SSH without a display. `PARVA_REQUIRE_GPU=1` turns a missing adapter into an error instead of a skip.
