//! Model Context Protocol server over stdio: the protocol and the interface a tool
//! implements (ADR-028).
//!
//! A [`Server`] offers a set of [`Tool`]s to one client over a byte stream of
//! newline delimited JSON-RPC messages. It speaks two revisions of the protocol:
//!
//! - `2026-07-28`, where every request names its version in `params._meta` and there is no
//!   handshake: `server/discover`, `tools/list`, `tools/call`.
//! - `2025-11-25`, which opens with `initialize`: `ping`, `tools/list`, `tools/call`.
//!
//! In both, `notifications/cancelled` stops a tool call and `_meta.progressToken` asks for
//! `notifications/progress`. Tool calls run one at a time, in the order of their arrival, on
//! a thread of their own, so that the server keeps reading (and answering everything else)
//! while a tool works.
//!
//! The crate depends on no other crate of the workspace. `parva_cli` depends on it, so that a
//! game binary can offer the server as one of its commands. Nothing of the engine or of a game
//! depends on an MCP client or on a language model service.
//!
//! # Example
//!
//! ```
//! use parva_mcp::{CallContext, Server, ServerInfo, Tool, ToolDefinition, ToolOutput};
//! use serde_json::{Map, Value};
//!
//! #[derive(serde::Deserialize, schemars::JsonSchema)]
//! #[serde(deny_unknown_fields)]
//! struct GreetArguments {
//!     name: String,
//! }
//!
//! struct Greet;
//!
//! impl Tool for Greet {
//!     fn definition(&self) -> ToolDefinition {
//!         ToolDefinition::new::<GreetArguments>("greet", "Greets somebody.").read_only()
//!     }
//!
//!     fn call(&self, arguments: Map<String, Value>, _context: &CallContext<'_>) -> ToolOutput {
//!         match parva_mcp::parse_arguments::<GreetArguments>(arguments) {
//!             Ok(arguments) => ToolOutput::text(format!("Hello, {}", arguments.name)),
//!             Err(output) => output,
//!         }
//!     }
//! }
//!
//! let mut server = Server::new(ServerInfo { name: "example", version: "1.0.0" });
//! server.add_tool(Greet)?;
//!
//! let request = concat!(
//!     r#"{"jsonrpc":"2.0","id":1,"method":"initialize","#,
//!     r#""params":{"protocolVersion":"2025-11-25"}}"#,
//!     "\n",
//! );
//! let mut response = Vec::new();
//! server.serve(request.as_bytes(), &mut response)?;
//! assert!(String::from_utf8(response)?.contains("\"protocolVersion\":\"2025-11-25\""));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod jsonrpc;
mod protocol;
mod server;
mod tool;
mod transport;

pub use protocol::{LEGACY_PROTOCOL_VERSION, PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS};
pub use server::{Limits, RegistrationError, Server, ServerInfo};
pub use tool::{CallContext, Tool, ToolDefinition, ToolOutput, parse_arguments};
