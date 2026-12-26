//! One scripted session of each revision, kept as a snapshot of everything the server wrote.
//! The client checks each message against the official schema as it arrives.

mod common;

use common::{Client, Revision, current, initialize, legacy, schema_errors, server};
use parva_mcp::LEGACY_PROTOCOL_VERSION;
use serde_json::{Value, json};

fn transcript(messages: &[Value]) -> String {
    messages
        .iter()
        .map(|message| format!("{message:#}\n"))
        .collect()
}

#[test]
fn the_current_revision() {
    let (server, _events) = server();
    let mut client = Client::start(server);

    client.request(&current(1, "server/discover", json!({})));
    client.request(&current(2, "tools/list", json!({})));
    client.request(&current(
        3,
        "tools/call",
        json!({ "name": "echo", "arguments": { "text": "hello", "extra": [1, true] } }),
    ));
    client.request(&current(4, "tools/call", json!({ "name": "fail" })));
    client.send(&current(
        5,
        "tools/call",
        json!({
            "name": "progress",
            "arguments": { "values": [1, 4] },
            "_meta": { "progressToken": "token" },
        }),
    ));
    for _ in 0..3 {
        client.receive();
    }

    insta::assert_snapshot!("current", transcript(&client.transcript));
    assert_eq!(client.close(), Vec::<Value>::new());
}

#[test]
fn the_legacy_revision() {
    let (server, _events) = server();
    let mut client = Client::start(server);

    client.request(&initialize(1, LEGACY_PROTOCOL_VERSION));
    client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    client.request(&legacy(2, "ping", json!({})));
    client.request(&legacy(3, "tools/list", json!({})));
    client.request(&legacy(
        4,
        "tools/call",
        json!({ "name": "echo", "arguments": { "text": "hello" } }),
    ));
    client.request(&legacy(5, "tools/call", json!({ "name": "fail" })));
    client.send(&legacy(
        6,
        "tools/call",
        json!({
            "name": "progress",
            "arguments": { "values": [2] },
            "_meta": { "progressToken": 7 },
        }),
    ));
    for _ in 0..2 {
        client.receive();
    }

    insta::assert_snapshot!("legacy", transcript(&client.transcript));
    assert_eq!(client.close(), Vec::<Value>::new());
}

#[test]
fn an_initialize_with_another_version_is_offered_the_legacy_one() {
    for requested in ["2024-11-05", "2026-07-28", "1.0"] {
        let (server, _events) = server();
        let mut client = Client::start(server);
        let response = client.request(&initialize(1, requested));
        assert_eq!(
            response["result"]["protocolVersion"],
            LEGACY_PROTOCOL_VERSION
        );
        client.close();
    }
}

#[test]
fn a_request_that_names_the_legacy_version_is_served_by_it() {
    let (server, _events) = server();
    let mut client = Client::start(server);
    client.send_line(
        br#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2025-11-25"}}}"#,
    );
    let response = client.receive();
    assert!(response["result"]["tools"].is_array());
    assert!(response["result"].get("resultType").is_none());
    client.close();
}

/// The check the other tests rely on does reject what the schema does not allow.
#[test]
fn the_schema_check_is_not_vacuous() {
    let complete = json!({
        "resultType": "complete",
        "supportedVersions": ["2026-07-28"],
        "capabilities": {},
        "ttlMs": 0,
        "cacheScope": "private",
    });
    assert!(schema_errors(Revision::Current, "DiscoverResult", &complete).is_empty());
    let mut without_ttl = complete;
    without_ttl.as_object_mut().expect("object").remove("ttlMs");
    assert!(!schema_errors(Revision::Current, "DiscoverResult", &without_ttl).is_empty());

    let null_id = json!({ "jsonrpc": "2.0", "id": null, "error": { "code": 1, "message": "" } });
    for revision in [Revision::Current, Revision::Legacy] {
        assert!(!schema_errors(revision, "JSONRPCErrorResponse", &null_id).is_empty());
    }

    let boolean_property = json!({ "tools": [{
        "name": "t",
        "inputSchema": { "type": "object", "properties": { "a": true } },
    }] });
    assert!(!schema_errors(Revision::Legacy, "ListToolsResult", &boolean_property).is_empty());
}
