# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Cargo workspace with the `parva_det` crate: `Fx` decimal fixed-point numbers, a stateless counter-based RNG, a platform-independent 64-bit `StableHasher` and a canonical little-endian byte writer, covered by reference-vector and property tests.
- `cargo xtask check-layers`, which keeps `wgpu`, `winit`, `egui` and `parley` out of the simulation layers.
- `deny.toml` with a permissive-license allow list.
- CI now also runs `cargo deny check` and the layer check, tests on macOS and Windows, and runs on pushes to `plan/**` branches.
- Simulation core (`parva_sim`), which bans floating point, `HashMap`/`HashSet` and wall-clock types at compile time: column tables from `#[derive(Table)]` with copy-on-write snapshots and an incremental Merkle world hash, a deterministic tick with commands (validated twice), scheduled events, declared system access and invariants.
- Rule engine (`parva_rules`): a pure, total, typed expression language, an effect IR and modifier aggregation, with explain trees.
- Content pipeline (`parva_content`): layered JSONC content, schemas generated from Rust types, and diagnostics with stable codes.
- Saves and replays (`parva_save`), the run host (`parva_host`), and the map pipeline (`parva_mapbake`, `parva_map`).
- Presentation crates (`parva_platform`, `parva_gfx`, `parva_text`, `parva_map_render`, `parva_ui`), the client loop (`parva_app`) and developer tools (`parva_devtools`).
- `parva_cli` and the `sandbox` and `parva` binaries: `run`, `validate`, `replay`, `bisect`, `schema`, `bench`, `bake-map` and `save-dump`, all with `--format json`, a published output schema per command and a catalogue of error codes with documented exit codes.
- `games/sandbox`, the reference game, with golden hashes of a simulated century checked on Linux, macOS and Windows.
- Documentation: `AGENTS.md`, `docs/` (architecture, command line, error codes, extending the engine) and a `README.md` for every crate and for the sandbox.
- Content namespaces, templates and swap support (`parva_content`): a layer's `layer.jsonc` declares a `namespace` and its definitions become `namespace:id` (bare ids and the content fingerprint of existing content do not change); `op: "template"` with `"extends"` derives definitions from abstract templates; `ConflictReport` groups layer conflicts by definition, layer pair and reason; `KindRegistry::describe` documents the fields of a kind; `ContentCompiler::with_text_key_check` warns about missing text keys; `ContentBundle` captures the sources of a build for a replay; `LiveContent` rebuilds content for a swap and keeps the old database when the new one does not build. New diagnostics: `content.manifest`, `content.namespace_conflict`, `content.template`, `content.template_cycle` and the warning `content.missing_text_key`.
- A host can pause itself (`parva_host`): `PauseCondition` is a read-only rule of a game, and at the tick something new waits in the world the host runs no further tick, pauses and reports `Status::Held` with what appeared and the speed it had. It changes nothing of the simulation, hashes, saves or replays; `HostHandle::set_pause_condition` (`parva_app`) keeps it across restarts. `request_speed` sets the speed for a player and leaves a stop they have not been shown in force. Breaking for code that embeds the host: `Status` has the new variant `Held`, so an exhaustive `match` on it needs an arm, and `Stopped` has the new public field `pause`, so code that builds or destructures it field by field needs it.
- Events as content (`parva_content`): `EventContent` and `RecurringContent` kinds with structured triggers (`all`, `any`, `not`, `switch`, `scan`), `chance` or `mtth`, delays, options with `ai_weight`, `once` and cooldown; the `trigger_event` effect starts a chain and resolves its target like a reference (namespaces and aliases); `ContentCompiler::with_events` compiles them into `ContentDb::events()` (an `EventSet` whose indices are the content ids' dense indices). A loop of chains that forks (a firing starts two or more events of the loop, with no `once` or cooldown on the loop) is refused at build time, and the event runtime drops chained firings past `EventConfig::chain_fire_budget` per tick (default 1024) with an `event.chain_dropped` notification (the budget counts every firing of the tick, pulse draws included, and drops only chained ones). Triggers and effect lists are measured before the schema validation (`Limits::max_trigger_values`, `max_effect_values`, `max_rule_values`, `max_rule_depth`; `content.limit`), which also bounds effect lists of any kind, and the zero-delay loop check of events no longer recurses once per event. New diagnostics: `content.event_fork`, `content.event_loop`, `content.event_option`, `content.event_scope`, `content.event_timing` and `content.unknown_event`.
- Localisation (`parva_l10n`): Fluent messages with locale fallback, locale aware numbers and casing, a markup for styled text and a check of translations; `parva_text` shapes styled text with inline icons and links, from registered fonts only if asked.
- Storage (`parva_sim`): pair tables (`kind = Pair`), history columns (`#[history]`), typeless queries (`World::query`, `CellValue`) and a cell level `diff` of two worlds.
- Rules (`parva_rules`): function calls and conditional expressions, triggers, scopes over many rows, chance and weighted choice, calendar and past-event conditions, stacked modifier layers, derived attributes, a reactive cache, a full explain tree, declared writable columns and modifier keys, and an exported rule dictionary.
- Event bus (`parva_sim`): events with several subscribers, choice events answered by the `ChooseOption` command, event history, notifications and declared payload layouts.
- Processes and cooldowns, groups and template origins as engine tables, and action preview (`Sim::preview`).
- Weighted and dynamic pathfinding (`parva_map::nav`, `find_path`) with movement restrictions and a path cache.
- Map format version 2 (version 1 is still read): a region tree, terrain, link kinds, features and a georeference, authored in an optional `geography.jsonc`, with the new `MAPBAKE_*` diagnostics. Breaking for code that reads the graph: `EdgeFlags` holds a `u16`.
- Data-driven UI (`parva_ui`, `parva_app`): screens, styles, themes and bindings as content with reload and rich text, an event window and a notification list.
- Shader reload, frame capture and image comparison (`parva_gfx`), whole map and region export and a debug map mode (`parva_map_render`), and a polling file watcher (`parva_watch`).
- Save migration and content id remapping (`parva_save`): a save schema in the header, a chain of migration steps, content references, event payloads and scope columns followed on load, and an lz4 codec.
- Recovery (`parva_host`): a failed or panicking tick halts the simulation and writes a crash bundle; numbered autosaves, background saving and fault injection.
- Engine configuration, user directories, a development or release run mode and content swap into a running simulation (`parva_host`).
- Development observers that change no hash: write attribution, a causality log, order shuffling, cache verification and a seekable timeline; developer tool panels for tables, events, commands, writes, rules, the timeline, a console and strings.
- `cargo xtask package` and `package-smoke` (and the `packaged` feature of `sandbox`): a release folder of the reference game that runs from its own files. It is not ready to be distributed: the licences of third party crates are not in it.
- Scenario tests (one JSON file per scenario in `games/sandbox/tests/scenarios`) and a visual regression test against reference pictures.
- Fuzz targets for the save container, replays, baked maps, content and rule expressions, with a corpus replayed by `cargo test` and a CI workflow.

### Changed

- `validate` now also asks the game whether the content can start a game (`Game::check_setup`): a capital that is not a land province of the map, a capital that another country owns, a bad country tag, or an event that writes a column content may not write is a `setup.invalid` error with the position of the definition, and exits `4`. The same capital checks stop `run` as well.
- `validate` warns (`layer.empty`) about a content layer that holds no `.json` or `.jsonc` file.
- `run --ticks` is bounded at `4000000` and `run --years` at `10000`; a larger value is a usage error (exit `2`).
- `--smoke-offscreen --frames N` needs `N` of at least `180` (default `240`); a smaller value is a usage error (exit `2`).
- The sandbox client's panels are content (`games/sandbox/content/ui`) with English and Turkish texts, event windows, notifications, a debug map mode, hot reload in debug builds, and the new `--ui-layer` and `--locale` flags; they are set in DejaVu Sans, which is shipped with the game.
- The content loader skips the `ui/` directory at the root of a layer, so a layer can carry content and interface; it changes neither the content nor its fingerprint (it was read as content and refused). The sandbox client reads the `ui/` of its content layers.
- The texts of the sandbox's content are in `games/sandbox/content/base/l10n`, under the keys the definitions declare, which is also what the client looks up: a namespaced mod translates its definitions. Since the base content is translated, `validate` requires every text key of an added layer in the base locale (`content.missing_text_key`).
- Breaking: the AI (and any system) now orders through commands that run at the next tick boundary and are logged, so a replay of the first milestone build (M1) would no longer reproduce; it is refused, see "Changed (sandbox)".
- Breaking: saves are container version 2 and are not readable by M1 builds.
- A save of another game, content or map is now reported as `save.identity_mismatch` (it was `save.invalid`).
- Trace files are `parva-trace-2`: they hold the root of every column and the leaf of every chunk that changed, besides the world and table hashes. `bisect --trace` refuses a `parva-trace-1` trace (`trace.invalid`): record the reference run again. A replay that starts from a save is checked against the trace's start state.
- `run` output has a new `start` field (`scenario` or `save`); `scenario` is empty after `--from-save`.
- `run` and `bake-map` no longer replace an existing output file without `--force` (exit `2`, `io.would_overwrite`).
- `bench` and `replay` hold the tick ceiling of `run`.
- The sandbox stops the running game on the very day a choice of the player comes up, at any speed and also while the window is minimised, and goes on after the answer; the developer tools are closed at the start (`F12` opens them); warnings and errors are logged to stderr; Save runs no day unless an order of the player waits; a window narrower than 1000 logical pixels shows a shorter country table; a reload failure is taken back when the files load again; tooltips show rule conditions in words.
- `parva_ui`: the notification list shows whole entries only, and table rows fill a table that is wider than its columns. `parva_app`: a change of the display's scale keeps the map's zoom.
- `--bench` draws 1920 by 1080 physical pixels at interface scale 1 on every display (on a HiDPI display it drew at the display's resolution), and its verdict is `INVALID` for any other surface. `--bench-native-scale` draws at the display's own resolution and scale, for information only (`INVALID`). The `window:` line says what was drawn and, separately, the display's scale and the window's size, and marks a change of either during the run. A `--bench` run with `--content` or `--ui-layer`, or whose scenario did not find the country table or the nested tooltip on screen, is `INVALID`.
- `AppConfig::surface_size` draws a windowed run into a fixed number of pixels at interface scale 1; `FrameCx::window` says what window and display the frames are on; `WindowConfig::physical_size` asks for a window in physical pixels.
- `layer.empty` also reports a layer that holds only its `layer.jsonc` manifest.
- `Game` is now `Send + Sync`.
- `run` output has new `dry_run`, `planned`, `watch` and `autosave` fields; `bake-map` output has `dry_run` and `would_write`. Replays `run` writes name the build and mode that recorded them.

### Added (command line)

- `inspect`, `query`, `diff` and `explain` (with `--format json`, published output schemas and `insta` snapshots). They read a save, or a replay played to `--tick`: `inspect` describes the tables, columns, resources and systems; `query` reads the rows of a table, filtered with a rule-language condition (`--where`) that is compiled against the world's tables and reports a mistake with its position; `diff` lists what differs between two states cell by cell (an empty list for the same state); `explain` gives the value of every sub-expression of a rule-language expression, what wrote a cell last, or what the commands and events of a tick decided.
- `explain` says why a content event did or did not happen: `--decisions` adds `content_event` to the decision that fired one (its id, the trigger with the values it was evaluated on, and the draw or the event, option or recurring action that started it), and `--event <ID> --scope <TABLE=SLOT>` shows the conditions that do not hold for a row, the last draw and firing, and what can start the event. `parva_rules::trace` and `Sim::set_probe` are the hooks behind it; they change no hash. The list of conditions that did not hold (also in the `test-rules` failure message) names the false operands of an `and`, not the whole expression.
- `bisect --against <replay>` plays two replays side by side and reports the first tick, the tables and the cells that differ with both values; `bisect --trace` now also names the columns whose root differs and, in each, the rows of the chunks whose leaf differs. The result has a `level` (`tick`, `table`, `column`, `chunk` or `cell`).
- `replay`, `bisect` and the new commands play a replay of a development run that swapped content with its swaps (the content bundle the replay embeds, bound by the game's new `Game::bind_content` hook); `replay` reports `content_swaps`. A swap that cannot be redone is `replay.swap_failed`.
- New error codes: `config.invalid_value`, `config.io_failed`, `config.unknown_key`, `mode.dev_only` (the `parva_host` codes), `query.invalid_expression`, `query.rejected`, `replay.swap_failed`, `save.migration_failed`, `save.missing_content_id`, `save.no_migration_path`, `state.needs_replay` and `state.tick_out_of_range`. A save that needs a migration which is not there, or that refers to content that is gone, is no longer reported as `save.invalid`.

- `run --from-save <FILE>` resumes the world of a save; the run reaches the hash the uninterrupted run reaches, and `--replay-out` embeds the save.
- `test-rules` runs rule unit tests (conditions, values and effects against a stated world, rules optionally read from content), `capabilities` lists the commands, flags, schemas and codes of a binary, and `schema docs` and `schema rules` print the documentation of the content kinds and commands and the rule dictionary. `bake-map` and `run` take `--dry-run` and `--force`.
- `run` takes the engine settings (`--mode`, `--data-dir`, `--set KEY=VALUE`), writes the log file, `--autosave`s, and in development mode has `--shuffle-order`, `--verify-caches`, `--watch-content` (with `--ticks-per-second` and `--replay-content`) and `--inject-fault`. A failed run writes a crash bundle.
- The replay in the crash bundle of an injected fault ends before the faulted tick and verifies cleanly; a real failure is reproduced as before.
- `AppConfig::ui_font_family` and `TextSystem::set_ui_family`: a game sets the interface in a font family of its own; the system UI font stays the default and the fallback for a name no font has.
- `validate` checks the translation files of the layers (`l10n.*` diagnostics) and the content's text keys against the base locale (`Game::base_locale`): when the layers hold translations, a text key the base locale does not define is an error.
- A content text key is the Fluent message with its dots turned into hyphens (`event.harvest_failure.title` is `event-harvest_failure-title`); `parva_l10n::message_id` does this for lookups and checks.
- New error codes: `io.would_overwrite`, `rules.test_failed`, `rules.test_invalid`, `sim.cache_mismatch`, `sim.undeclared_event_access` and `swap.*`.
- `schema errors` lists `validate_diagnostics`; a test keeps `docs/error-codes.md` equal to the catalogues in code.
- Archive of the M1 build: `games/sandbox/tests/fixtures/m1/` holds the save and replay of seed 1 at year 10 written by the M1 binary.

### Changed (sandbox)

- The reference game uses the rule framework: content events that chain and offer a choice, a recurring action, constructions that take months and leave a cooldown (`sandbox.build`), opinions between countries, a treasury history, modifier layers and keys (tax efficiency, construction speed), country templates, a namespaced test mod and rule tests. `sandbox.set_controller` hands a country to a player or back to the AI, with its open event choices; orders the AI gave before the handover are refused. The AI's commands and choices carry an issuer of their own (the country's issuer with the top bit set).
- The sandbox map has regions, terrain and typed edges; armies follow the cheapest route and cannot cross a ridge.
- Sandbox saves are save schema `2`. A save of M1 is migrated on load (the `setup` table is dropped; M1's content and map fingerprints are accepted). A replay of M1 is refused (`save.identity_mismatch`): it was recorded on other content.
- The columns sandbox content may write are declared in its rule schema, so writing another one is a content diagnostic (it was `setup.invalid`).
- The golden hashes of the sandbox moved.
- A save of other content now loads when its references can be followed by id: it carries the id table of every content kind of the game and every id it refers to is still there (it was `save.identity_mismatch`). It is still refused while an internal command, or an event of an undeclared kind, waits in the queue, or when a content item moved to another scope table, unless a migration step handles it (`save.migration_failed`); `run` reports it in the new `content_changed` field. `replay` and `bisect` still demand the content of the recording. Sandbox saves carry the ids of their content kinds, and the sandbox refuses a save with a country, or a waiting M1 event, the content no longer has (`save.missing_content_id`).
- Saves carry the option ids of every event, and a load follows a chosen, waiting or default option by id when its list changed; a save with an open choice or a queued answer that refers to a removed option is refused, while one chosen only in the past is dropped from the history (the load reports it). A save with a content index or option past the content, in a table or in a queued event, is neither written nor loaded. A content swap that changes the option list of an event (ids or order) is refused (`swap.needs_restart`); it was applied, and moved the options of waiting choices.
- Sandbox saves hold `content_ids` and `scope_tables` sections: a tool that loads one needs the registry of its content (`Game::content_registry`), or `TableRegistry::for_inspection` to look at it.

### Fixed

- A game that declares content kinds could not write saves, autosaves or crash bundles from the command line ("ids were not set"): the commands now give the save registry the ids of the compiled content (`Game::content_registry`), the new content's after a content swap.

[Unreleased]: https://github.com/ParvaMachina/Engine/commits/main
