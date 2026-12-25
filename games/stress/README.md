# Stress world

A synthetic game that loads the engine with far more rows than [the reference game](../sandbox/README.md) has, so that the cost of a tick can be measured. It is not a game to play, and its rules model nothing. It is a placeholder for now: the library has no public items and the binary does nothing.

It is headless and depends on no presentation crate; `cargo xtask check-headless -p stress` checks that.

## Working on it

```bash
cargo test -p stress
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request.
