//! What a tool implements and what it gets to see of the call.

use std::fmt;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use schemars::{JsonSchema, SchemaGenerator};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::jsonrpc;
use crate::transport::{Notify, lock};

/// An operation the server offers to the client.
pub trait Tool: Send + Sync {
    /// Name, description and argument schema. Read once, when the tool is added to the server.
    fn definition(&self) -> ToolDefinition;

    /// Runs the tool. The arguments are what the client sent: nothing has checked them against
    /// the schema, so the tool must (see [`parse_arguments`]). A failure the client can act on
    /// is a [`ToolOutput::error`].
    ///
    /// The server runs one call at a time and waits for it, so a tool that can take long has to
    /// watch [`CallContext::is_cancelled`] and return soon after it turns true. What a
    /// cancelled call returns is thrown away.
    fn call(&self, arguments: Map<String, Value>, context: &CallContext<'_>) -> ToolOutput;
}

/// What `tools/list` says about a tool. The name and the description are `&'static str` on
/// purpose: they reach a language model as instructions, so no text from content, saves or the
/// command line may become part of them.
#[derive(Clone, Debug)]
pub struct ToolDefinition {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    pub(crate) input_schema: Value,
    pub(crate) read_only: bool,
}

impl ToolDefinition {
    /// A tool whose arguments are the object `A`. Use `#[serde(deny_unknown_fields)]` on `A`, so
    /// that the schema and [`parse_arguments`] both refuse a misspelled argument.
    pub fn new<A: JsonSchema>(name: &'static str, description: &'static str) -> Self {
        let mut input_schema = SchemaGenerator::default()
            .into_root_schema_for::<A>()
            .to_value();
        replace_boolean_properties(&mut input_schema);
        Self {
            name,
            description,
            input_schema,
            read_only: false,
        }
    }

    /// Marks the tool as one that changes nothing.
    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// The name of the tool.
    pub fn name(&self) -> &'static str {
        self.name
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": self.input_schema,
            "annotations": { "readOnlyHint": self.read_only, "openWorldHint": false },
        })
    }
}

/// `schemars` writes `true` for a property that may be anything; the 2025-11-25 schema wants an
/// object there, and `{}` means the same.
fn replace_boolean_properties(schema: &mut Value) {
    let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    for property in properties.values_mut() {
        if property == &Value::Bool(true) {
            *property = json!({});
        }
    }
}

/// Deserialises the arguments of a call. The error is the output to return: it tells the client
/// what was wrong, so that it can try again.
pub fn parse_arguments<A: DeserializeOwned>(
    arguments: Map<String, Value>,
) -> Result<A, ToolOutput> {
    serde_json::from_value(Value::Object(arguments))
        .map_err(|error| ToolOutput::error(format!("invalid arguments: {error}")))
}

/// The result of a tool call.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolOutput {
    text: String,
    structured: Option<Map<String, Value>>,
    is_error: bool,
}

impl ToolOutput {
    /// A successful result that is text.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            structured: None,
            is_error: false,
        }
    }

    /// A failed call, with a message that helps the client to do better.
    pub fn error(message: impl Into<String>) -> Self {
        Self::text(message).with_error(true)
    }

    /// A result that is a JSON object. It is sent as `structuredContent` and, for clients that
    /// only read text, as the same JSON in a text block.
    pub fn structured(object: Map<String, Value>) -> Self {
        let text = Value::Object(object.clone()).to_string();
        Self {
            text,
            structured: Some(object),
            is_error: false,
        }
    }

    /// Sets whether the call failed.
    #[must_use]
    pub fn with_error(mut self, is_error: bool) -> Self {
        self.is_error = is_error;
        self
    }

    pub(crate) fn into_result(self) -> Map<String, Value> {
        let mut result = Map::new();
        result.insert(
            "content".to_owned(),
            json!([{ "type": "text", "text": self.text }]),
        );
        if let Some(structured) = self.structured {
            result.insert("structuredContent".to_owned(), Value::Object(structured));
        }
        result.insert("isError".to_owned(), self.is_error.into());
        result
    }
}

/// The cancellation flag of one call.
#[derive(Debug, Default)]
pub(crate) struct CancelFlag {
    cancelled: Mutex<bool>,
    changed: Condvar,
}

impl CancelFlag {
    pub(crate) fn cancel(&self) {
        *lock(&self.cancelled) = true;
        self.changed.notify_all();
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        *lock(&self.cancelled)
    }

    fn wait(&self, timeout: Duration) -> bool {
        let guard = lock(&self.cancelled);
        let (guard, _) = self
            .changed
            .wait_timeout_while(guard, timeout, |cancelled| !*cancelled)
            .unwrap_or_else(PoisonError::into_inner);
        *guard
    }
}

/// The running call, as the tool sees it. It can be shared with helper threads of the tool.
pub struct CallContext<'a> {
    pub(crate) cancel: &'a CancelFlag,
    pub(crate) output: &'a dyn Notify,
    pub(crate) progress_token: Option<Value>,
    pub(crate) last_progress: Mutex<Option<u64>>,
}

impl CallContext<'_> {
    /// Whether the client gave the call up, or went away.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Sleeps for `timeout` or until the call is cancelled, whichever comes first, and returns
    /// whether it is cancelled. For a tool that waits for something else, such as a child
    /// process.
    pub fn wait_for_cancellation(&self, timeout: Duration) -> bool {
        self.cancel.wait(timeout)
    }

    /// Tells the client how far the call is. Nothing is sent if the client did not ask for
    /// progress, if the call is cancelled, or if `done` is not greater than the last one sent
    /// (the protocol requires it to grow).
    pub fn report_progress(&self, done: u64, total: Option<u64>, message: Option<&str>) {
        let Some(token) = &self.progress_token else {
            return;
        };
        // Held across the write, so that two threads cannot send their values out of order.
        let mut last = lock(&self.last_progress);
        if last.is_some_and(|last| done <= last) {
            return;
        }
        *last = Some(done);

        let mut params = json!({ "progressToken": token, "progress": done });
        if let Some(total) = total {
            params["total"] = total.into();
        }
        if let Some(message) = message {
            params["message"] = message.into();
        }
        let notification = jsonrpc::notification("notifications/progress", params);
        let written = self
            .output
            .notify(&notification, &|| self.cancel.is_cancelled());
        if !written {
            // Nobody will read the result either.
            self.cancel.cancel();
        }
    }
}

impl fmt::Debug for CallContext<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CallContext")
            .field("cancelled", &self.is_cancelled())
            .field("progress_token", &self.progress_token)
            .finish_non_exhaustive()
    }
}
