//! The two revisions of the protocol: which one a request belongs to and how its results look.

use serde_json::{Map, Value, json};

use crate::jsonrpc::{RpcError, UNSUPPORTED_PROTOCOL_VERSION};
use crate::server::ServerInfo;

/// The current revision: stateless, every request names its version.
pub const PROTOCOL_VERSION: &str = "2026-07-28";

/// The last revision that opens with an `initialize` handshake.
pub const LEGACY_PROTOCOL_VERSION: &str = "2025-11-25";

/// The revisions the server speaks, newest first.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 2] = [PROTOCOL_VERSION, LEGACY_PROTOCOL_VERSION];

const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";

/// The rules a request is served by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Revision {
    /// [`PROTOCOL_VERSION`].
    Current,
    /// [`LEGACY_PROTOCOL_VERSION`].
    Legacy,
}

/// Selects the revision of a request other than `initialize`. A request that names a version in
/// its `_meta` is served by that version; one that does not needs an earlier `initialize`
/// (`ping` excepted, which the old revision allows at any time).
pub(crate) fn revision_of(
    method: &str,
    params: &Map<String, Value>,
    initialized: bool,
) -> Result<Revision, RpcError> {
    let meta = params.get("_meta").and_then(Value::as_object);
    let Some((meta, version)) = meta.and_then(|meta| Some((meta, meta.get(VERSION_KEY)?))) else {
        if initialized || method == "ping" {
            return Ok(Revision::Legacy);
        }
        return Err(RpcError::invalid_params(format!(
            "`params._meta.{VERSION_KEY}` is missing and there was no `initialize`; this server \
             speaks {PROTOCOL_VERSION} and {LEGACY_PROTOCOL_VERSION}"
        )));
    };

    match version.as_str() {
        Some(PROTOCOL_VERSION) => {
            if !meta.get(CAPABILITIES_KEY).is_some_and(Value::is_object) {
                return Err(RpcError::invalid_params(format!(
                    "`params._meta.{CAPABILITIES_KEY}` must be an object"
                )));
            }
            Ok(Revision::Current)
        }
        Some(LEGACY_PROTOCOL_VERSION) => Ok(Revision::Legacy),
        Some(requested) => Err(RpcError {
            code: UNSUPPORTED_PROTOCOL_VERSION,
            message: "Unsupported protocol version".to_owned(),
            data: Some(json!({
                "supported": SUPPORTED_PROTOCOL_VERSIONS,
                "requested": requested,
            })),
        }),
        None => Err(RpcError::invalid_params(format!(
            "`params._meta.{VERSION_KEY}` must be a string"
        ))),
    }
}

/// Completes a result with the fields its revision requires of every result.
pub(crate) fn finish_result(
    revision: Revision,
    info: ServerInfo,
    mut result: Map<String, Value>,
) -> Value {
    if revision == Revision::Current {
        result.insert("resultType".to_owned(), "complete".into());
        result.insert(
            "_meta".to_owned(),
            json!({ SERVER_INFO_KEY: info.to_json() }),
        );
    }
    Value::Object(result)
}

/// Adds the caching hints the current revision requires of `server/discover` and `tools/list`.
/// The answers are fixed for the life of the process, but not across rebuilds of the binary, so
/// they are marked as stale at once.
pub(crate) fn add_cache_hints(revision: Revision, result: &mut Map<String, Value>) {
    if revision == Revision::Current {
        result.insert("ttlMs".to_owned(), 0.into());
        result.insert("cacheScope".to_owned(), "private".into());
    }
}
