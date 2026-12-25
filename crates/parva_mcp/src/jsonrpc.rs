//! JSON-RPC 2.0 as the protocol uses it: classification of an incoming line and the shapes of
//! the messages the server writes.

use serde_json::{Map, Value, json};

/// The line is not JSON.
pub(crate) const PARSE_ERROR: i64 = -32700;
/// The JSON is not a message of the protocol.
pub(crate) const INVALID_REQUEST: i64 = -32600;
/// The method does not exist in the revision of the request.
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;
/// The parameters of the method are wrong.
pub(crate) const INVALID_PARAMS: i64 = -32602;
/// The server failed.
pub(crate) const INTERNAL_ERROR: i64 = -32603;
/// The request names a revision of the protocol that the server does not speak.
pub(crate) const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

/// The error object of an error response.
#[derive(Debug)]
pub(crate) struct RpcError {
    pub(crate) code: i64,
    pub(crate) message: String,
    pub(crate) data: Option<Value>,
}

impl RpcError {
    pub(crate) fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub(crate) fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }
}

/// One classified line.
#[derive(Debug)]
pub(crate) enum Incoming {
    /// A request: it gets exactly one response, unless it is cancelled.
    Request {
        /// A string or an integer, echoed as it came.
        id: Value,
        method: String,
        params: Map<String, Value>,
    },
    /// A notification: it never gets a response.
    Notification {
        method: String,
        params: Map<String, Value>,
    },
    /// A response. The server sends no requests, so there is nothing to match it with.
    Response,
}

/// A line that cannot be handled: the error to answer with and the id of the request, if one
/// could be read.
#[derive(Debug)]
pub(crate) struct Rejected {
    pub(crate) id: Option<Value>,
    pub(crate) error: RpcError,
}

impl Rejected {
    fn invalid_request(id: Option<Value>, message: &str) -> Self {
        Self {
            id,
            error: RpcError::new(INVALID_REQUEST, message),
        }
    }
}

/// Whether a value may be a request id or a progress token: a string or an integer.
pub(crate) fn is_string_or_integer(value: &Value) -> bool {
    match value {
        Value::String(_) => true,
        Value::Number(number) => number.is_i64() || number.is_u64(),
        _ => false,
    }
}

/// Classifies one line.
pub(crate) fn parse(line: &[u8]) -> Result<Incoming, Rejected> {
    let value: Value = serde_json::from_slice(line).map_err(|error| Rejected {
        id: None,
        error: RpcError::new(PARSE_ERROR, format!("parse error: {error}")),
    })?;
    let Value::Object(mut message) = value else {
        return Err(Rejected::invalid_request(
            None,
            "a message is one JSON object; batches are not supported",
        ));
    };

    let id = message.remove("id");
    let valid_id = id.as_ref().filter(|id| is_string_or_integer(id)).cloned();
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(Rejected::invalid_request(
            valid_id,
            "`jsonrpc` must be \"2.0\"",
        ));
    }

    let method = match message.remove("method") {
        Some(Value::String(method)) => method,
        Some(_) => {
            return Err(Rejected::invalid_request(
                valid_id,
                "`method` must be a string",
            ));
        }
        None if message.contains_key("result") || message.contains_key("error") => {
            return Ok(Incoming::Response);
        }
        None => {
            return Err(Rejected::invalid_request(valid_id, "`method` is missing"));
        }
    };

    if id.is_some() && valid_id.is_none() {
        return Err(Rejected::invalid_request(
            None,
            "`id` must be a string or an integer",
        ));
    }

    let params = match message.remove("params") {
        None => Map::new(),
        Some(Value::Object(params)) => params,
        // A notification is never answered, not even to say that it is wrong.
        Some(_) if valid_id.is_none() => Map::new(),
        Some(_) => {
            return Err(Rejected {
                id: valid_id,
                error: RpcError::invalid_params("`params` must be an object"),
            });
        }
    };

    Ok(match valid_id {
        Some(id) => Incoming::Request { id, method, params },
        None => Incoming::Notification { method, params },
    })
}

/// A successful response.
pub(crate) fn result_message(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// An error response. The id is left out when it could not be read: the schema of the protocol
/// does not allow `null`.
pub(crate) fn error_message(id: Option<&Value>, error: RpcError) -> Value {
    let mut body = json!({ "code": error.code, "message": error.message });
    if let Some(data) = error.data {
        body["data"] = data;
    }
    let mut message = json!({ "jsonrpc": "2.0", "error": body });
    if let Some(id) = id {
        message["id"] = id.clone();
    }
    message
}

/// A notification.
pub(crate) fn notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}
