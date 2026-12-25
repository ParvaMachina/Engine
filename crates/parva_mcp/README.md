# parva_mcp

The engine's Model Context Protocol server over stdio: the protocol and the interface a tool implements. It is a placeholder for now and has no public items.

- **Layer:** 4, assembly and tools
- **Workspace dependencies:** none; `parva_cli` depends on this crate, not the other way round

The server is the engine's own (no MCP SDK crate). Nothing of the engine or of a game depends on an MCP client or on a language model service.

## Working on it

```bash
cargo test -p parva_mcp
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_mcp --open`.
