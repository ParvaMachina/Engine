# parva_cli

The command line library, and the `parva` binary for the commands that need no game.

- **Layer:** 4, tools
- **Workspace dependencies:** `parva_det`, `parva_sim`, `parva_rules`, `parva_map`, `parva_content`, `parva_save`, `parva_host`, `parva_mapbake`, `parva_l10n`, `parva_watch`

## What is in it

- `run`, `validate`, `replay`, `bisect`, `inspect`, `query`, `diff`, `explain`, `test-rules`, `capabilities`, `schema` and `bench` need a game; a game's binary embeds them with `parva_cli::game_main(&MyGame)` and the `Game` trait (which is `Send + Sync`), which says how to build the content compiler, the table registry and the simulation.
- `bake-map` and `save-dump` need no game and live in the `parva` binary (`tools_main`).
- No command replaces a file without `--force`; `run` and `bake-map` have `--dry-run`.
- Every command takes `--format text|json`. With `--format json` exactly one document goes to stdout and nothing to stderr, with a stable envelope (`Envelope`), a published output schema (`schema output <command>`), and a catalogue of error codes with documented exit codes (`codes`, `exit`).

Games are Rust code linked statically, which is why this crate is a library. User documentation: [docs/cli.md](../../docs/cli.md) and [docs/error-codes.md](../../docs/error-codes.md); adding a command: [docs/extending.md](../../docs/extending.md#add-a-cli-command). The JSON output of every command is pinned by snapshot tests.

## Working on it

```bash
cargo test -p parva_cli
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_cli --open`.
