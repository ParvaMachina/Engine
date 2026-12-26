# parva_mcp

The engine's Model Context Protocol server over stdio: the protocol and the interface a tool implements.

- **Layer:** 4, assembly and tools
- **Workspace dependencies:** none; `parva_cli` depends on this crate, not the other way round

The server is the engine's own (no MCP SDK crate). Nothing of the engine or of a game depends on an MCP client or on a language model service.

The `mcp` command of a game binary ([`parva_cli`](../parva_cli)) is built on it: its tools, the rules for paths and the known limits of those rules (a race with another local process is not closed) are in [docs/cli.md](../../docs/cli.md#sandbox-mcp).

## Using it

Implement `Tool` (a definition with an argument type, and the call), add the tools to a `Server` and give `Server::serve` the two streams, normally standard input and output. The crate documentation has a complete example.

## What it speaks

One JSON-RPC message per line, in two revisions of the protocol.

| Revision | How a request selects it | Methods |
|---|---|---|
| `2026-07-28` | `params._meta` names the version and the client capabilities | `server/discover`, `tools/list`, `tools/call` |
| `2025-11-25` | the client opens with `initialize` | `initialize`, `ping`, `tools/list`, `tools/call` |

Both have `notifications/cancelled` and, for a request with a `progressToken`, `notifications/progress`. There is no HTTP transport and there are no resources, prompts or tasks.

## Behaviour to know about

- Tool calls run one at a time, in the order of their arrival. Everything else is answered while a call runs.
- A tool that can take long has to watch `CallContext::is_cancelled`: the server waits for it.
- **The end of the input cancels every call.** A client has to keep standard input open until it has its responses; piping a `tools/call` into the server with `echo` gets no answer.
- A line longer than `Limits::max_message_bytes` is refused without being held in memory, and calls beyond `Limits::max_pending_calls` get a failed result.
- The server writes only protocol messages to its output. A `tracing` subscriber in the same process has to write to standard error.
- The server does not check the arguments against the schema; a tool does, with `parse_arguments` and `#[serde(deny_unknown_fields)]`.

## Working on it

```bash
cargo test -p parva_mcp
```

The tests run a scripted client against the server and check every message against the official JSON schema of its revision, copied into [tests/schema](tests/schema/README.md). The two session transcripts are snapshots in `tests/snapshots`.

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_mcp --open`.
