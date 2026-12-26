//! Lines and requests that are wrong, and that the server goes on after each.

mod common;

use common::{Client, cancel, current, initialize, legacy, server};
use parva_mcp::{
    LEGACY_PROTOCOL_VERSION, Limits, RegistrationError, Server, Tool, ToolDefinition, ToolOutput,
};
use serde_json::{Value, json};

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// The server still answers, and has written nothing else.
fn assert_alive(client: &mut Client) {
    let response = client.request(&legacy(1000, "ping", json!({})));
    assert_eq!(response["result"], json!({}));
}

#[test]
fn malformed_lines_get_an_error_and_the_session_goes_on() {
    let cases: [(&[u8], i64, Option<u64>); 14] = [
        (b"not json", PARSE_ERROR, None),
        (b"{", PARSE_ERROR, None),
        (b"\xff\xfe", PARSE_ERROR, None),
        (b"[]", INVALID_REQUEST, None),
        (
            br#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
            INVALID_REQUEST,
            None,
        ),
        (b"42", INVALID_REQUEST, None),
        (br#"{"id":1,"method":"ping"}"#, INVALID_REQUEST, Some(1)),
        (
            br#"{"jsonrpc":"1.0","id":2,"method":"ping"}"#,
            INVALID_REQUEST,
            Some(2),
        ),
        (
            br#"{"jsonrpc":"2.0","id":3,"method":7}"#,
            INVALID_REQUEST,
            Some(3),
        ),
        (br#"{"jsonrpc":"2.0","id":4}"#, INVALID_REQUEST, Some(4)),
        (
            br#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
            INVALID_REQUEST,
            None,
        ),
        (
            br#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#,
            INVALID_REQUEST,
            None,
        ),
        (
            br#"{"jsonrpc":"2.0","id":{},"method":"ping"}"#,
            INVALID_REQUEST,
            None,
        ),
        (
            br#"{"jsonrpc":"2.0","id":5,"method":"ping","params":[]}"#,
            INVALID_PARAMS,
            Some(5),
        ),
    ];
    let (server, _events) = server();
    let mut client = Client::start(server);
    for (line, code, id) in cases {
        client.send_line(line);
        let response = client.receive();
        let text = String::from_utf8_lossy(line);
        assert_eq!(response["error"]["code"], code, "{text}");
        assert_eq!(response.get("id").and_then(Value::as_u64), id, "{text}");
        assert_eq!(response.get("id").is_some(), id.is_some(), "{text}");
    }
    assert_alive(&mut client);
    client.close();
}

#[test]
fn some_lines_get_no_answer() {
    let (server, _events) = server();
    let mut client = Client::start(server);
    for line in [
        &b""[..],
        b"   \t",
        br#"{"jsonrpc":"2.0","method":"notifications/unknown"}"#,
        br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":[]}"#,
        br#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#,
        br#"{"jsonrpc":"2.0","id":9,"result":{}}"#,
        br#"{"jsonrpc":"2.0","id":9,"error":{"code":1,"message":"no"}}"#,
    ] {
        client.send_line(line);
    }
    client.send(&cancel(12345));
    assert_alive(&mut client);
    assert_eq!(client.close(), Vec::<Value>::new());
}

#[test]
fn a_line_with_a_carriage_return_is_read() {
    let (server, _events) = server();
    let mut client = Client::start(server);
    client.send_line(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\r");
    assert_eq!(client.receive()["result"], json!({}));
    client.close();
}

#[test]
fn a_huge_line_is_refused_and_the_next_one_is_read() {
    let (server, _events) = server();
    let mut client = Client::start(server);
    // Above the default limit, and long enough to fill the pipe many times over.
    let huge = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"ping","params":{{"x":"{}"}}}}"#,
        "a".repeat(8 << 20)
    );
    client.send_line(huge.as_bytes());
    let response = client.receive();
    assert_eq!(response["error"]["code"], INVALID_REQUEST);
    assert!(response.get("id").is_none());
    assert_alive(&mut client);

    client.send_line("[".repeat(100_000).as_bytes());
    assert_eq!(client.receive()["error"]["code"], PARSE_ERROR);
    assert_alive(&mut client);
    client.close();
}

#[test]
fn the_line_limit_is_exact() {
    let ping = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let (server, _events) = server();
    let mut client = Client::start(server.with_limits(Limits {
        max_message_bytes: ping.len(),
        ..Limits::default()
    }));
    client.send_line(ping);
    assert_eq!(client.receive()["result"], json!({}));
    let mut longer = ping.to_vec();
    longer.push(b' ');
    client.send_line(&longer);
    assert_eq!(client.receive()["error"]["code"], INVALID_REQUEST);
    client.close();
}

#[test]
fn an_unknown_tool_and_wrong_call_parameters_are_protocol_errors() {
    let (server, _events) = server();
    let mut client = Client::start(server);
    let response = client.request(&current(1, "tools/call", json!({ "name": "missing" })));
    assert_eq!(response["error"]["code"], INVALID_PARAMS);
    assert_eq!(response["error"]["message"], "unknown tool: missing");

    client.send_line(
        br#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2025-11-25"}}}"#,
    );
    assert_eq!(client.receive()["error"]["code"], INVALID_PARAMS);
    client.send_line(
        br#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"echo","arguments":[],"_meta":{"io.modelcontextprotocol/protocolVersion":"2025-11-25"}}}"#,
    );
    assert_eq!(client.receive()["error"]["code"], INVALID_PARAMS);

    let response = client.request(&current(4, "tools/list", json!({ "cursor": "next" })));
    assert_eq!(response["error"]["code"], INVALID_PARAMS);
    client.close();
}

#[test]
fn wrong_arguments_are_a_failed_result_the_model_can_read() {
    let (server, _events) = server();
    let mut client = Client::start(server);
    for (id, arguments) in [
        (1, json!({})),
        (2, json!({ "text": 3 })),
        (3, json!({ "text": "a", "txet": "b" })),
    ] {
        let response = client.request(&current(
            id,
            "tools/call",
            json!({ "name": "echo", "arguments": arguments }),
        ));
        assert_eq!(response["result"]["isError"], true);
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(text.starts_with("invalid arguments: "), "{text}");
    }
    client.close();
}

#[test]
fn methods_belong_to_their_revision() {
    let (server, _events) = server();
    let mut client = Client::start(server);

    // Neither `_meta` nor `initialize`.
    client.send_line(br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
    let response = client.receive();
    assert_eq!(response["error"]["code"], INVALID_PARAMS);
    let message = response["error"]["message"].as_str().expect("message");
    assert!(message.contains("2026-07-28") && message.contains("2025-11-25"));

    for (id, method) in [(2, "ping"), (3, "resources/list"), (4, "tasks/get")] {
        let mut request = current(id, "tools/list", json!({}));
        request["method"] = method.into();
        client.send_line(request.to_string().as_bytes());
        assert_eq!(client.receive()["error"]["code"], METHOD_NOT_FOUND);
    }

    client.request(&initialize(5, LEGACY_PROTOCOL_VERSION));
    for (id, method) in [(6, "server/discover"), (7, "prompts/list")] {
        client.send_line(legacy(id, method, json!({})).to_string().as_bytes());
        assert_eq!(client.receive()["error"]["code"], METHOD_NOT_FOUND);
    }
    // The handshake does not take the current revision away.
    client.request(&current(8, "server/discover", json!({})));
    client.close();
}

#[test]
fn a_wrong_version_or_missing_metadata_is_refused() {
    let (server, _events) = server();
    let mut client = Client::start(server);

    let mut request = current(1, "tools/list", json!({}));
    request["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = "1900-01-01".into();
    client.send_line(request.to_string().as_bytes());
    let response = client.receive();
    assert_eq!(response["error"]["code"], -32022);
    assert_eq!(
        response["error"]["data"],
        json!({ "supported": ["2026-07-28", "2025-11-25"], "requested": "1900-01-01" })
    );

    request["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = 5.into();
    client.send_line(request.to_string().as_bytes());
    assert_eq!(client.receive()["error"]["code"], INVALID_PARAMS);

    let mut request = current(2, "tools/list", json!({}));
    request["params"]["_meta"]
        .as_object_mut()
        .expect("object")
        .remove("io.modelcontextprotocol/clientCapabilities");
    client.send_line(request.to_string().as_bytes());
    assert_eq!(client.receive()["error"]["code"], INVALID_PARAMS);

    client.send_line(br#"{"jsonrpc":"2.0","id":3,"method":"initialize","params":{}}"#);
    assert_eq!(client.receive()["error"]["code"], INVALID_PARAMS);
    client.close();
}

struct Named<A> {
    name: &'static str,
    arguments: std::marker::PhantomData<fn() -> A>,
}

impl<A: schemars::JsonSchema> Tool for Named<A> {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new::<A>(self.name, "A tool.")
    }

    fn call(
        &self,
        _arguments: serde_json::Map<String, Value>,
        _context: &parva_mcp::CallContext<'_>,
    ) -> ToolOutput {
        ToolOutput::text("")
    }
}

fn named<A>(name: &'static str) -> Named<A> {
    Named {
        name,
        arguments: std::marker::PhantomData,
    }
}

#[derive(schemars::JsonSchema)]
struct Empty {}

#[test]
fn a_tool_that_cannot_be_listed_is_not_added() {
    let mut server = Server::new(common::INFO);
    assert_eq!(server.add_tool(named::<Empty>("a.b_c-1")), Ok(()));
    assert_eq!(
        server.add_tool(named::<Empty>("a.b_c-1")),
        Err(RegistrationError::DuplicateName("a.b_c-1"))
    );
    for name in ["", "with space", "ğ"] {
        assert_eq!(
            server.add_tool(named::<Empty>(name)),
            Err(RegistrationError::InvalidName(name))
        );
    }
    assert_eq!(
        server.add_tool(named::<String>("text")),
        Err(RegistrationError::ArgumentsNotObject("text"))
    );
}
