# Contributing to ParvaMachina Engine

Thank you for your interest in contributing. This guide explains how to propose changes.

## Before You Start

- Small fixes (typos, broken links, obvious bugs) can be sent directly as a pull request.
- For a new feature or a change in behavior, open an issue first so the approach can be discussed before you write code.
- Opening a pull request does not guarantee that it will be accepted.
- Do not report security vulnerabilities in issues or pull requests; follow the [security policy](SECURITY.md).

## Development Setup

Requirements:

- Rust, pinned in `rust-toolchain.toml` (rustup installs it on first use) with the `rustfmt` and `clippy` components
- [`cargo-deny`](https://github.com/EmbarkStudios/cargo-deny) 0.22.3 (`cargo install cargo-deny --locked --version 0.22.3`)
- On Linux, `pkg-config` and the fontconfig development files (Debian and Ubuntu: `sudo apt-get install pkg-config libfontconfig1-dev`); the text layer finds system fonts through fontconfig. The development container in `tools/dev/` already has them.
- To run the windowed client offscreen on Linux, a software Vulkan driver and a font (`mesa-vulkan-drivers`, `fonts-dejavu-core`)

Clone the repository and build:

```bash
git clone https://github.com/ParvaMachina/Engine.git
cd Engine
cargo build
```

Alternatively, the network-isolated development container in `tools/dev/` builds and tests without a local Rust toolchain: run `tools/dev/run.sh fetch` once to download dependencies, then prefix any command with `tools/dev/run.sh`, for example `tools/dev/run.sh cargo test --all-targets`.

## Running Tests

These are the same commands that CI runs. Run all of them before opening a pull request.

```bash
cargo fmt --all --check && cargo clippy --all-targets -- -D warnings
```

```bash
cargo deny check
```

```bash
cargo xtask check-layers
```

```bash
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
```

```bash
cargo test --all-targets
```

On macOS and Windows CI runs it as `cargo test --all-targets --no-fail-fast`, so that one failing test binary does not hide the ones after it.

```bash
cargo xtask check-headless -p sandbox
```

```bash
cargo test --release -p sandbox --no-default-features --features economy --test golden
```

The `features` CI job leaves each module of the sandbox's economy out in turn (`population`, `production`, `market`, `trade`, with what needs it), and for each set of features runs:

```bash
cargo clippy -p sandbox --no-default-features --features sim,population,production -- -D warnings
cargo run -p sandbox --no-default-features --features sim,population,production -- run --headless --years 1 --seed 1
```

It also checks that the build with the whole economy refuses the saves those builds write.

```bash
cargo run --release -p sandbox -- --smoke-offscreen --frames 240
```

The last command is the offscreen smoke run of the windowed client. CI runs it on Linux only, with `PARVA_REQUIRE_GPU=1` (a missing GPU adapter is then an error instead of a skip). It exits `3` and prints `SKIPPED` when there is no adapter and the variable is not set.

```bash
cargo xtask perf-gate
```

counts the instructions of the headless sandbox under Cachegrind (Linux, needs `valgrind`; the development container has it) and only reports. The `Perf` CI job adds `--gate`: it exits `1` when the count is more than 1% above `xtask/perf-baseline.json`, and `2` when there is nothing to compare with. The baseline is of the CI runner (`x86_64-linux`), so `--gate` exits `2` on another target. The header of `.github/workflows/perf.yml` says when and how to renew the baseline.

The `Lab` workflow plays a small balance laboratory run on pushes and pull requests and the full experiment and two memory soaks every night (see [docs/cli.md](docs/cli.md#soaks-and-the-memory-gate)). The `API JSON` workflow runs `cargo xtask api-json` with the nightly toolchain it pins; to run it yourself: `cargo +nightly-2026-12-15 xtask api-json`.

```bash
cargo test -p sandbox --test visual -- --nocapture
```

The visual regression test draws fixed frames of the client and compares them with the pictures in `games/sandbox/tests/visual/`. CI runs it on Linux only, with `PARVA_REQUIRE_GPU=1`, and uploads the pictures that differ as the `visual-differences` artifact. The references are rendered on lavapipe: on another adapter, or without one, the test prints `SKIP` (an error with `PARVA_REQUIRE_GPU=1`, and when it was asked to write the references), and on other operating systems it is not built. See [Changing the interface](#changing-the-interface).

```bash
cargo xtask package -p sandbox --out /tmp/sandbox-package
cargo xtask package-smoke /tmp/sandbox-package
```

`package` builds the release binary and writes it, with the content it reads and the licence files, into a new or empty directory. `package-smoke` checks that the files are those of the checkout, looks for paths of the build machine in them and runs the binary from a copy of the package in a temporary directory. The release binary of a package is built with the `packaged` feature of `sandbox`, which makes the game read its content beside the executable instead of from the checkout; leave the feature off for tests (so no `--all-features`). CI runs both on Linux, macOS and Windows. On Linux the client also draws offscreen from the package (skipped without a GPU adapter; CI sets `PARVA_REQUIRE_GPU=1` there, which makes a missing adapter an error). Nothing is published, and a package is not ready to be distributed: the licence texts of the third-party crates linked into the binary are not in it.

The scenario tests (`games/sandbox/tests/scenarios.rs`, one JSON file per scenario beside it) and the replay of the committed fuzz corpus are part of `cargo test --all-targets`. Fuzzing itself runs in its own workflow (`.github/workflows/fuzz.yml`) on a pinned nightly with `cargo-fuzz`; the workflow holds the pinned versions and the commands.

`cargo deny check` also queries the advisory database and needs network access. Offline, run `cargo deny check licenses bans sources` instead.

## Changing the interface

A change of the panels, texts, map colours or of what the HUD shows (the world hash among it) changes reference pictures. Render them again on lavapipe, look at every picture, and commit them with the change:

```bash
tools/dev/run.sh sh -c 'PARVA_UPDATE_VISUAL=1 cargo test -p sandbox --test visual'
```

## Where to Read Next

- [docs/architecture.md](docs/architecture.md) explains the layers and the determinism rules that every change in the simulation must follow.
- [docs/extending.md](docs/extending.md) shows how to add a table, a system, a command, a content kind or a CLI command.
- [AGENTS.md](AGENTS.md) is a short guide for AI coding agents working in the repository.

## Commit Messages

This project follows [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/):

```text
<type>(<scope>)!: <description>

<body>
```

- **Types:** `feat`, `fix`, `docs`, `style`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `revert`.
- **Scope** is optional, lowercase kebab-case, and names a module or area: `feat(auth): ...`.
- **Description** is in English, imperative mood, starts with a lowercase letter, has no trailing period and is at most 72 characters.
- **Body** is optional and explains why the change was made. Wrap lines at 72 characters.
- Mark a breaking change only with `!` after the type or scope, and describe it in the body.
- Do not add footers or trailers (`BREAKING CHANGE:`, `Refs:`, `Closes #12`, `Co-Authored-By:`, `Signed-off-by:` or any tool attribution). Link issues in the pull request description instead.
- Keep one logical change per commit.

Example:

```text
fix(api): return 404 for unknown project slug
```

## Pull Requests

1. Create a branch from `main` named `<type>/<short-kebab-description>`, for example `feat/token-refresh` or `fix/123-null-slug-404`.
2. Write the pull request title in Conventional Commits format. Pull requests are squash merged, so the title becomes the commit message on `main`.
3. If the change affects users, add an entry under `## [Unreleased]` in [CHANGELOG.md](CHANGELOG.md).
4. Fill in the pull request template and link the related issue with `Closes #<number>`.
5. Make sure CI passes. A maintainer reviews the pull request and may ask for changes before merging.

## Code of Conduct

This project is governed by the [Code of Conduct](CODE_OF_CONDUCT.md). By participating, you agree to uphold it.
