//! The server: registration of tools, the reading loop and the working thread.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufRead, Write};
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;

use serde_json::{Map, Value, json};

use crate::jsonrpc::{self, Incoming, RpcError};
use crate::protocol::{self, Revision};
use crate::tool::{CallContext, CancelFlag, Tool, ToolDefinition, ToolOutput};
use crate::transport::{self, Line, Outbox, lock};

/// Who the server says it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerInfo {
    /// Name of the program.
    pub name: &'static str,
    /// Version of the program.
    pub version: &'static str,
}

impl ServerInfo {
    pub(crate) fn to_json(self) -> Value {
        json!({ "name": self.name, "version": self.version })
    }
}

/// Bounds on what a client can make the server hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Longest line the server reads, in bytes without the newline. A longer one is answered
    /// with an error and thrown away without being held in memory.
    pub max_message_bytes: usize,
    /// Most tool calls that run or wait to run. One more is answered with a failed result.
    pub max_pending_calls: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_message_bytes: 1 << 20,
            max_pending_calls: 16,
        }
    }
}

/// Why a tool cannot be added.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RegistrationError {
    /// The name is empty, longer than 128 characters or has a character other than ASCII
    /// letters, digits, `_`, `-` and `.`.
    #[error("`{0}` is not a valid tool name")]
    InvalidName(&'static str),
    /// Another tool has the name.
    #[error("there is already a tool named `{0}`")]
    DuplicateName(&'static str),
    /// The argument type of the tool is not a JSON object.
    #[error("the arguments of the tool `{0}` are not a JSON object")]
    ArgumentsNotObject(&'static str),
}

struct Registered {
    definition: ToolDefinition,
    tool: Box<dyn Tool>,
}

/// A tool call that was accepted and is not answered yet.
struct Call {
    id: Value,
    revision: Revision,
    tool: &'static str,
    arguments: Map<String, Value>,
    progress_token: Option<Value>,
    cancel: Arc<CancelFlag>,
}

#[derive(Default)]
struct Calls {
    waiting: VecDeque<Call>,
    /// Id and flag of the call the working thread has.
    running: Option<(Value, Arc<CancelFlag>)>,
    closed: bool,
}

impl Calls {
    fn len(&self) -> usize {
        self.waiting.len() + usize::from(self.running.is_some())
    }

    fn contains(&self, id: &Value) -> bool {
        self.waiting.iter().any(|call| &call.id == id)
            || self
                .running
                .as_ref()
                .is_some_and(|(running, cancel)| running == id && !cancel.is_cancelled())
    }

    /// Forgets a waiting call, or flags the running one. An unknown id is not an error: the
    /// response may be on its way already.
    fn cancel(&mut self, id: &Value) {
        self.waiting.retain(|call| &call.id != id);
        if let Some((running, cancel)) = &self.running
            && running == id
        {
            cancel.cancel();
        }
    }

    fn close(&mut self) {
        self.closed = true;
        self.waiting.clear();
        if let Some((_, cancel)) = &self.running {
            cancel.cancel();
        }
    }
}

#[derive(Default)]
struct Queue {
    calls: Mutex<Calls>,
    changed: Condvar,
}

impl Queue {
    fn close(&self) {
        lock(&self.calls).close();
        self.changed.notify_all();
    }

    /// The next call to run; `None` when the server is stopping.
    fn take(&self) -> Option<Call> {
        let mut calls = self
            .changed
            .wait_while(lock(&self.calls), |calls| {
                calls.waiting.is_empty() && !calls.closed
            })
            .unwrap_or_else(PoisonError::into_inner);
        if calls.closed {
            return None;
        }
        let call = calls.waiting.pop_front()?;
        calls.running = Some((call.id.clone(), Arc::clone(&call.cancel)));
        Some(call)
    }

    fn done(&self) {
        lock(&self.calls).running = None;
    }
}

/// Closes the queue when the reading loop ends, by a return or by a panic, so that the working
/// thread is not waited for forever.
struct CloseOnDrop<'a>(&'a Queue);

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// An MCP server: a set of tools and the protocol around them.
pub struct Server {
    info: ServerInfo,
    instructions: Option<&'static str>,
    limits: Limits,
    tools: BTreeMap<&'static str, Registered>,
}

impl Server {
    /// A server without tools.
    pub fn new(info: ServerInfo) -> Self {
        Self {
            info,
            instructions: None,
            limits: Limits::default(),
            tools: BTreeMap::new(),
        }
    }

    /// Text for the language model about how to use the tools. Fixed text only, as for the
    /// descriptions of [`ToolDefinition`].
    #[must_use]
    pub fn with_instructions(mut self, instructions: &'static str) -> Self {
        self.instructions = Some(instructions);
        self
    }

    /// Replaces the default [`Limits`].
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Adds a tool. `tools/list` names the tools in the order of their names.
    pub fn add_tool(&mut self, tool: impl Tool + 'static) -> Result<(), RegistrationError> {
        let definition = tool.definition();
        let name = definition.name;
        let valid = (1..=128).contains(&name.len())
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(&byte));
        if !valid {
            return Err(RegistrationError::InvalidName(name));
        }
        if definition.input_schema.get("type").and_then(Value::as_str) != Some("object") {
            return Err(RegistrationError::ArgumentsNotObject(name));
        }
        if self.tools.contains_key(name) {
            return Err(RegistrationError::DuplicateName(name));
        }
        self.tools.insert(
            name,
            Registered {
                definition,
                tool: Box::new(tool),
            },
        );
        Ok(())
    }

    /// Serves one client until `input` ends: requests are read from it line by line and every
    /// message of the server is one line on `output`. Nothing else is ever written there.
    ///
    /// The end of the input means that the client is gone: the running call is cancelled, the
    /// waiting ones are dropped, and neither is answered. A client therefore has to keep the
    /// input open until it has its responses.
    ///
    /// # Errors
    ///
    /// Returns the first error of reading `input` or of writing `output`.
    pub fn serve(&self, mut input: impl BufRead, output: impl Write + Send) -> io::Result<()> {
        let outbox = Outbox::new(output);
        let queue = Queue::default();

        let read = thread::scope(|scope| {
            thread::Builder::new()
                .name("mcp-tools".to_owned())
                .spawn_scoped(scope, || self.work(&queue, &outbox))?;
            let _close = CloseOnDrop(&queue);
            self.read(&mut input, &queue, &outbox)
        });

        read?;
        outbox.into_result()
    }

    fn read(&self, input: &mut impl BufRead, queue: &Queue, outbox: &Outbox<'_>) -> io::Result<()> {
        let mut initialized = false;
        while !outbox.failed() {
            let line = match transport::read_line(input, self.limits.max_message_bytes)? {
                Line::Message(line) => line,
                Line::TooLong => {
                    let error = RpcError::new(
                        jsonrpc::INVALID_REQUEST,
                        format!(
                            "a message may not be longer than {} bytes",
                            self.limits.max_message_bytes
                        ),
                    );
                    outbox.send(&jsonrpc::error_message(None, error));
                    continue;
                }
                Line::End => break,
            };
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }

            match jsonrpc::parse(&line) {
                Ok(Incoming::Request { id, method, params }) => {
                    if lock(&queue.calls).contains(&id) {
                        // Answering with the id would look like the answer to the first request.
                        let error = RpcError::new(
                            jsonrpc::INVALID_REQUEST,
                            format!("the request id {id} is in use"),
                        );
                        outbox.send(&jsonrpc::error_message(None, error));
                        continue;
                    }
                    let response = self.request(&id, &method, params, &mut initialized, queue);
                    match response {
                        Ok(Some(result)) => outbox.send(&jsonrpc::result_message(&id, result)),
                        Ok(None) => {}
                        Err(error) => outbox.send(&jsonrpc::error_message(Some(&id), error)),
                    }
                }
                Ok(Incoming::Notification { method, params }) => {
                    // Other notifications, `notifications/initialized` among them, need nothing.
                    if method == "notifications/cancelled"
                        && let Some(id) = params.get("requestId")
                    {
                        tracing::debug!(%id, "the client cancelled a request");
                        lock(&queue.calls).cancel(id);
                    }
                }
                Ok(Incoming::Response) => {}
                Err(rejected) => {
                    outbox.send(&jsonrpc::error_message(
                        rejected.id.as_ref(),
                        rejected.error,
                    ));
                }
            }
        }
        Ok(())
    }

    /// Handles a request. `Ok(None)` means that the response comes later, from the working
    /// thread, or was sent already.
    fn request(
        &self,
        id: &Value,
        method: &str,
        params: Map<String, Value>,
        initialized: &mut bool,
        queue: &Queue,
    ) -> Result<Option<Value>, RpcError> {
        tracing::debug!(%id, method, "request");
        if method == "initialize" {
            let result = self.initialize(&params)?;
            *initialized = true;
            return Ok(Some(result));
        }

        let revision = protocol::revision_of(method, &params, *initialized)?;
        match (method, revision) {
            ("ping", Revision::Legacy) => Ok(Some(json!({}))),
            ("server/discover", Revision::Current) => Ok(Some(self.discover())),
            ("tools/list", _) => self.list(revision, &params).map(Some),
            ("tools/call", _) => self.accept(id, revision, params, queue),
            _ => Err(RpcError::new(
                jsonrpc::METHOD_NOT_FOUND,
                format!("unknown method: {method}"),
            )),
        }
    }

    /// The handshake of the old revision. A client that asks for a version the handshake cannot
    /// give is offered that revision; it decides whether to go on.
    fn initialize(&self, params: &Map<String, Value>) -> Result<Value, RpcError> {
        if !params.get("protocolVersion").is_some_and(Value::is_string) {
            return Err(RpcError::invalid_params(
                "`params.protocolVersion` must be a string",
            ));
        }
        let mut result = json!({
            "protocolVersion": protocol::LEGACY_PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": self.info.to_json(),
        });
        if let Some(instructions) = self.instructions {
            result["instructions"] = instructions.into();
        }
        Ok(result)
    }

    fn discover(&self) -> Value {
        let mut result = Map::new();
        result.insert(
            "supportedVersions".to_owned(),
            json!(protocol::SUPPORTED_PROTOCOL_VERSIONS),
        );
        result.insert("capabilities".to_owned(), json!({ "tools": {} }));
        if let Some(instructions) = self.instructions {
            result.insert("instructions".to_owned(), instructions.into());
        }
        protocol::add_cache_hints(Revision::Current, &mut result);
        protocol::finish_result(Revision::Current, self.info, result)
    }

    fn list(&self, revision: Revision, params: &Map<String, Value>) -> Result<Value, RpcError> {
        // The list is one page, so no cursor was ever handed out.
        if params.contains_key("cursor") {
            return Err(RpcError::invalid_params("unknown cursor"));
        }
        let tools: Vec<Value> = self
            .tools
            .values()
            .map(|registered| registered.definition.to_json())
            .collect();
        let mut result = Map::new();
        result.insert("tools".to_owned(), tools.into());
        protocol::add_cache_hints(revision, &mut result);
        Ok(protocol::finish_result(revision, self.info, result))
    }

    /// Checks a `tools/call` and puts it in the queue.
    fn accept(
        &self,
        id: &Value,
        revision: Revision,
        mut params: Map<String, Value>,
        queue: &Queue,
    ) -> Result<Option<Value>, RpcError> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err(RpcError::invalid_params("`params.name` must be a string"));
        };
        let Some((&tool, _)) = self.tools.get_key_value(name) else {
            return Err(RpcError::invalid_params(format!("unknown tool: {name}")));
        };
        let arguments = match params.remove("arguments") {
            None => Map::new(),
            Some(Value::Object(arguments)) => arguments,
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "`params.arguments` must be an object",
                ));
            }
        };
        let progress_token = params
            .get("_meta")
            .and_then(|meta| meta.get("progressToken"))
            .filter(|token| jsonrpc::is_string_or_integer(token))
            .cloned();

        let mut calls = lock(&queue.calls);
        if calls.len() >= self.limits.max_pending_calls {
            let busy = ToolOutput::error(format!(
                "the server already has {} tool calls to do; wait for one to finish",
                calls.len()
            ));
            return Ok(Some(protocol::finish_result(
                revision,
                self.info,
                busy.into_result(),
            )));
        }
        calls.waiting.push_back(Call {
            id: id.clone(),
            revision,
            tool,
            arguments,
            progress_token,
            cancel: Arc::default(),
        });
        queue.changed.notify_all();
        Ok(None)
    }

    /// The working thread: runs the accepted calls one after the other.
    fn work(&self, queue: &Queue, outbox: &Outbox<'_>) {
        while let Some(call) = queue.take() {
            let Call {
                id,
                revision,
                tool,
                arguments,
                progress_token,
                cancel,
            } = call;
            let context = CallContext {
                cancel: &cancel,
                output: outbox,
                progress_token,
                last_progress: Mutex::new(None),
            };
            let registered = &self.tools[tool];
            // A panic of one call must not end the server. The hook has printed it to stderr.
            let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                registered.tool.call(arguments, &context)
            }));
            let response = match outcome {
                Ok(output) => jsonrpc::result_message(
                    &id,
                    protocol::finish_result(revision, self.info, output.into_result()),
                ),
                Err(_) => jsonrpc::error_message(
                    Some(&id),
                    RpcError::new(jsonrpc::INTERNAL_ERROR, format!("the tool {tool} failed")),
                ),
            };
            // Before the response, so that the client may use the id again once it has it.
            queue.done();
            outbox.send_unless(&response, || cancel.is_cancelled());
            if outbox.failed() {
                // Nobody can read the results of the waiting calls, and the reading loop sees
                // the failure only when its next line arrives.
                queue.close();
            }
        }
    }
}

impl std::fmt::Debug for Server {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Server")
            .field("info", &self.info)
            .field("limits", &self.limits)
            .field("tools", &self.tools.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}
