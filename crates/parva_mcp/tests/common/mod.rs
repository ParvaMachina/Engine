//! A scripted client over two pipes, the tools it calls and the check of every message against
//! the official schema of its revision.

// Every test binary uses its own part of this module.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, PipeWriter, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use parva_mcp::{
    CallContext, PROTOCOL_VERSION, Server, ServerInfo, Tool, ToolDefinition, ToolOutput,
    parse_arguments,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// Long enough for a loaded machine; reached only when a message never comes.
const PATIENCE: Duration = Duration::from_secs(30);

const CURRENT_SCHEMA: &str = include_str!("../schema/2026-07-28.json");
const LEGACY_SCHEMA: &str = include_str!("../schema/2025-11-25.json");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Revision {
    Current,
    Legacy,
}

/// What is wrong with `instance` as a `definition` of the official schema.
pub fn schema_errors(revision: Revision, definition: &str, instance: &Value) -> Vec<String> {
    let source = match revision {
        Revision::Current => CURRENT_SCHEMA,
        Revision::Legacy => LEGACY_SCHEMA,
    };
    let mut schema: Value = serde_json::from_str(source).expect("the schema is JSON");
    assert!(
        schema["$defs"].get(definition).is_some(),
        "the schema has no definition {definition}"
    );
    schema["$ref"] = format!("#/$defs/{definition}").into();
    let validator = jsonschema::validator_for(&schema).expect("the official schema compiles");
    validator
        .iter_errors(instance)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect()
}

pub fn assert_conforms(revision: Revision, definition: &str, instance: &Value) {
    let errors = schema_errors(revision, definition, instance);
    assert!(
        errors.is_empty(),
        "not a {definition} of {revision:?}: {errors:#?}\n{instance:#}"
    );
}

/// A request of the current revision: the `_meta` fields are added to `params`.
pub fn current(id: u64, method: &str, mut params: Value) -> Value {
    let meta = params
        .as_object_mut()
        .expect("params are an object")
        .entry("_meta")
        .or_insert_with(|| json!({}));
    meta["io.modelcontextprotocol/protocolVersion"] = PROTOCOL_VERSION.into();
    meta["io.modelcontextprotocol/clientCapabilities"] = json!({});
    meta["io.modelcontextprotocol/clientInfo"] = json!({ "name": "script", "version": "1" });
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

/// A request of the old revision, after `initialize`.
pub fn legacy(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

pub fn initialize(id: u64, version: &str) -> Value {
    legacy(
        id,
        "initialize",
        json!({
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": { "name": "script", "version": "1" },
        }),
    )
}

pub fn cancel(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": id, "reason": "the script gave up" },
    })
}

/// A running server and the client side of its two streams.
pub struct Client {
    input: PipeWriter,
    output: Receiver<String>,
    server: JoinHandle<std::io::Result<()>>,
    /// Revision and method of the requests sent, by the JSON text of their id.
    requests: BTreeMap<String, (Revision, String)>,
    /// Every message of the server, in the order of arrival.
    pub transcript: Vec<Value>,
}

impl Client {
    pub fn start(server: Server) -> Self {
        let (server_input, input) = std::io::pipe().expect("a pipe");
        let (client_output, server_output) = std::io::pipe().expect("a pipe");
        let server =
            thread::spawn(move || server.serve(BufReader::new(server_input), server_output));
        let (lines, output) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(client_output).lines() {
                let line = line.expect("the server writes UTF-8");
                if lines.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            input,
            output,
            server,
            requests: BTreeMap::new(),
            transcript: Vec::new(),
        }
    }

    /// Writes a line as it is.
    pub fn send_line(&mut self, line: &[u8]) {
        self.input.write_all(line).expect("the server reads");
        self.input.write_all(b"\n").expect("the server reads");
    }

    /// Sends a well formed message, which must satisfy the schema of its revision.
    pub fn send(&mut self, message: &Value) {
        let method = message["method"].as_str().expect("a method").to_owned();
        let version = &message["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"];
        let revision = if version == PROTOCOL_VERSION {
            Revision::Current
        } else {
            Revision::Legacy
        };
        match message.get("id") {
            Some(id) => {
                assert_conforms(revision, "ClientRequest", message);
                self.requests.insert(id.to_string(), (revision, method));
            }
            // The only notification of the scripts that the current revision knows too.
            None => assert_conforms(Revision::Legacy, "ClientNotification", message),
        }
        self.send_line(message.to_string().as_bytes());
    }

    /// The next message of the server, checked against the schema.
    pub fn receive(&mut self) -> Value {
        let line = self
            .output
            .recv_timeout(PATIENCE)
            .expect("the server answers");
        let message: Value = serde_json::from_str(&line).expect("every output line is JSON");
        self.check(&message);
        self.transcript.push(message.clone());
        message
    }

    pub fn request(&mut self, message: &Value) -> Value {
        self.send(message);
        let response = self.receive();
        assert_eq!(response["id"], message["id"], "{response:#}");
        response
    }

    fn check(&self, message: &Value) {
        if message.get("method").is_some() {
            for revision in [Revision::Current, Revision::Legacy] {
                assert_conforms(revision, "ProgressNotification", message);
            }
            return;
        }
        let request = message
            .get("id")
            .and_then(|id| self.requests.get(&id.to_string()));
        let revisions = match request {
            Some((revision, _)) => vec![*revision],
            // To a line the script wrote by hand: an error has to suit both revisions; the
            // hand written requests that succeed are all of the old one.
            None if message.get("error").is_some() => vec![Revision::Current, Revision::Legacy],
            None => vec![Revision::Legacy],
        };
        for revision in revisions {
            if message.get("error").is_some() {
                assert_conforms(revision, "JSONRPCErrorResponse", message);
                if message["error"]["code"] == -32022 {
                    assert_conforms(
                        Revision::Current,
                        "UnsupportedProtocolVersionError",
                        message,
                    );
                }
                continue;
            }
            assert_conforms(revision, "JSONRPCResultResponse", message);
            let Some((_, method)) = request else {
                continue;
            };
            let definition = match method.as_str() {
                "initialize" => "InitializeResult",
                "ping" => "EmptyResult",
                "server/discover" => "DiscoverResult",
                "tools/list" => "ListToolsResult",
                "tools/call" => "CallToolResult",
                other => panic!("unexpected result of {other}"),
            };
            assert_conforms(revision, definition, &message["result"]);
        }
    }

    /// Closes the input and waits for the server. Returns what it wrote after the last
    /// message that was received.
    pub fn close(self) -> Vec<Value> {
        drop(self.input);
        self.server
            .join()
            .expect("the server does not panic")
            .expect("the server stops cleanly");
        self.output
            .iter()
            .map(|line| serde_json::from_str(&line).expect("every output line is JSON"))
            .collect()
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EchoArguments {
    text: String,
    /// Anything at all: its schema is the boolean one of `schemars`.
    #[serde(default)]
    extra: Value,
}

struct Echo;

impl Tool for Echo {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new::<EchoArguments>("echo", "Returns its text.").read_only()
    }

    fn call(&self, arguments: Map<String, Value>, _context: &CallContext<'_>) -> ToolOutput {
        let arguments: EchoArguments = match parse_arguments(arguments) {
            Ok(arguments) => arguments,
            Err(output) => return output,
        };
        let mut object = Map::new();
        object.insert("text".to_owned(), arguments.text.into());
        if !arguments.extra.is_null() {
            object.insert("extra".to_owned(), arguments.extra);
        }
        ToolOutput::structured(object)
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArguments {}

struct Fail;

impl Tool for Fail {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new::<NoArguments>("fail", "Always fails.")
    }

    fn call(&self, _arguments: Map<String, Value>, _context: &CallContext<'_>) -> ToolOutput {
        ToolOutput::error("it failed, as asked")
    }
}

struct Panic;

impl Tool for Panic {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new::<NoArguments>("panic", "Panics.")
    }

    fn call(&self, _arguments: Map<String, Value>, _context: &CallContext<'_>) -> ToolOutput {
        panic!("a test panic");
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProgressArguments {
    values: Vec<u64>,
}

struct Progress;

impl Tool for Progress {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new::<ProgressArguments>("progress", "Reports the given progress values.")
    }

    fn call(&self, arguments: Map<String, Value>, context: &CallContext<'_>) -> ToolOutput {
        let arguments: ProgressArguments = match parse_arguments(arguments) {
            Ok(arguments) => arguments,
            Err(output) => return output,
        };
        for value in arguments.values {
            context.report_progress(value, Some(10), Some("working"));
        }
        ToolOutput::text("done")
    }
}

/// What the `wait` tool saw.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Started,
    Cancelled,
}

struct Wait {
    events: Sender<Event>,
}

impl Tool for Wait {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new::<NoArguments>("wait", "Runs until it is cancelled.")
    }

    fn call(&self, _arguments: Map<String, Value>, context: &CallContext<'_>) -> ToolOutput {
        context.report_progress(1, None, None);
        self.events.send(Event::Started).ok();
        while !context.wait_for_cancellation(PATIENCE) {}
        assert!(context.is_cancelled());
        // Neither may reach the client.
        context.report_progress(2, None, None);
        self.events.send(Event::Cancelled).ok();
        ToolOutput::text("too late")
    }
}

pub const INFO: ServerInfo = ServerInfo {
    name: "test-server",
    version: "1.2.3",
};

/// A server with all the test tools, and the events of its `wait` tool.
pub fn server() -> (Server, Receiver<Event>) {
    let (events, received) = mpsc::channel();
    let mut server = Server::new(INFO).with_instructions("Call the tools.");
    server.add_tool(Wait { events }).expect("wait");
    server.add_tool(Progress).expect("progress");
    server.add_tool(Panic).expect("panic");
    server.add_tool(Fail).expect("fail");
    server.add_tool(Echo).expect("echo");
    (server, received)
}

pub fn expect_event(events: &Receiver<Event>, expected: Event) {
    assert_eq!(events.recv_timeout(PATIENCE), Ok(expected));
}
