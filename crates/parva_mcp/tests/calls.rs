//! What happens around a running tool call: progress, cancellation, the queue and the end of
//! the streams.

mod common;

use std::io::{self, BufReader, PipeReader, Read, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use common::{Client, Event, cancel, current, expect_event, initialize, legacy, server};
use parva_mcp::{
    CallContext, LEGACY_PROTOCOL_VERSION, Limits, Server, Tool, ToolDefinition, ToolOutput,
};
use serde_json::{Map, Value, json};

fn call(id: u64, name: &str) -> Value {
    current(id, "tools/call", json!({ "name": name }))
}

fn call_with_progress(id: u64, name: &str, arguments: &Value) -> Value {
    current(
        id,
        "tools/call",
        json!({
            "name": name,
            "arguments": arguments,
            "_meta": { "progressToken": format!("token-{id}") },
        }),
    )
}

#[test]
fn progress_only_grows_and_only_goes_to_who_asked() {
    let (server, _events) = server();
    let mut client = Client::start(server);
    let values = json!({ "values": [3, 3, 1, 5, 4, 6] });
    client.send(&call_with_progress(1, "progress", &values));
    for expected in [3, 5, 6] {
        let notification = client.receive();
        assert_eq!(
            notification["params"],
            json!({
                "progressToken": "token-1",
                "progress": expected,
                "total": 10,
                "message": "working",
            })
        );
    }
    assert_eq!(client.receive()["id"], 1);

    // Without a token the next message is the response.
    client.request(&current(
        2,
        "tools/call",
        json!({ "name": "progress", "arguments": { "values": [1] } }),
    ));
    client.close();
}

#[test]
fn a_cancelled_call_stops_and_is_not_answered() {
    let (server, events) = server();
    let mut client = Client::start(server);
    client.send(&call_with_progress(1, "wait", &json!({})));
    assert_eq!(client.receive()["params"]["progress"], 1);
    expect_event(&events, Event::Started);

    // The server reads and answers while the tool runs.
    client.request(&current(2, "tools/list", json!({})));

    client.send(&cancel(1));
    expect_event(&events, Event::Cancelled);
    // Neither the response of call 1 nor its second progress report comes before this one.
    let response = client.request(&call(3, "fail"));
    assert_eq!(response["result"]["isError"], true);
    assert_eq!(client.close(), Vec::<Value>::new());
}

#[test]
fn a_cancelled_call_of_the_legacy_revision_is_not_answered() {
    let (server, events) = server();
    let mut client = Client::start(server);
    client.request(&initialize(1, LEGACY_PROTOCOL_VERSION));
    client.send(&legacy(2, "tools/call", json!({ "name": "wait" })));
    expect_event(&events, Event::Started);
    client.send(&cancel(2));
    expect_event(&events, Event::Cancelled);
    client.request(&legacy(3, "tools/call", json!({ "name": "fail" })));
    assert_eq!(client.close(), Vec::<Value>::new());
}

#[test]
fn a_cancelled_waiting_call_never_starts() {
    let (server, events) = server();
    let mut client = Client::start(server);
    client.send(&call(1, "wait"));
    expect_event(&events, Event::Started);
    client.send(&call(2, "wait"));
    client.send(&cancel(2));
    client.send(&cancel(1));
    expect_event(&events, Event::Cancelled);
    client.request(&call(3, "fail"));
    assert!(events.try_recv().is_err(), "call 2 ran");
    assert_eq!(client.close(), Vec::<Value>::new());
}

#[test]
fn calls_run_one_at_a_time_in_order() {
    let (server, events) = server();
    let mut client = Client::start(server);
    client.send(&call(1, "wait"));
    expect_event(&events, Event::Started);
    client.send(&call(2, "fail"));
    client.send(&call(3, "panic"));
    // Answered at once, ahead of the two that wait for call 1.
    client.request(&current(4, "server/discover", json!({})));
    client.send(&cancel(1));
    assert_eq!(client.receive()["id"], 2);
    assert_eq!(client.receive()["id"], 3);
    client.close();
}

#[test]
fn a_panic_of_a_tool_is_an_error_and_the_server_goes_on() {
    let (server, _events) = server();
    let mut client = Client::start(server);
    let response = client.request(&call(1, "panic"));
    assert_eq!(response["error"]["code"], -32603);
    assert_eq!(response["error"]["message"], "the tool panic failed");
    // The id is free again.
    client.request(&call(1, "fail"));
    client.close();
}

#[test]
fn an_id_in_use_is_refused_without_an_id() {
    let (server, events) = server();
    let mut client = Client::start(server);
    client.send(&call(1, "wait"));
    expect_event(&events, Event::Started);
    client.send_line(call(1, "fail").to_string().as_bytes());
    let response = client.receive();
    assert_eq!(response["error"]["code"], -32600);
    assert!(response.get("id").is_none());
    client.send(&cancel(1));
    expect_event(&events, Event::Cancelled);
    client.close();
}

#[test]
fn a_call_too_many_is_a_failed_result() {
    let (server, events) = server();
    let mut client = Client::start(server.with_limits(Limits {
        max_pending_calls: 2,
        ..Limits::default()
    }));
    client.send(&call(1, "wait"));
    expect_event(&events, Event::Started);
    client.send(&call(2, "fail"));
    let response = client.request(&call(3, "fail"));
    assert_eq!(response["result"]["isError"], true);
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("2 tool calls"), "{text}");
    client.send(&cancel(1));
    assert_eq!(client.receive()["id"], 2);
    client.close();
}

#[test]
fn the_end_of_the_input_cancels_every_call() {
    let (server, events) = server();
    let mut client = Client::start(server);
    client.send(&call(1, "wait"));
    client.send(&call(2, "wait"));
    expect_event(&events, Event::Started);
    assert_eq!(client.close(), Vec::<Value>::new());
    expect_event(&events, Event::Cancelled);
    assert!(events.try_recv().is_err(), "call 2 ran");
}

struct Broken;

impl Write for Broken {
    fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_client_that_stops_reading_stops_the_server() {
    let (server, _events) = server();
    let ping = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n";
    let error = server
        .serve(&ping[..], Broken)
        .expect_err("the output fails");
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn a_progress_report_that_cannot_be_written_cancels_the_call() {
    let (server, events) = server();
    let (input, mut client) = io::pipe().expect("a pipe");
    let server = thread::spawn(move || server.serve(BufReader::new(input), Broken));
    writeln!(client, "{}", call_with_progress(1, "wait", &json!({}))).expect("the server reads");
    // With the input still open, only the failed write can cancel the call.
    expect_event(&events, Event::Started);
    expect_event(&events, Event::Cancelled);
    drop(client);
    let error = server
        .join()
        .expect("the server does not panic")
        .expect_err("the output fails");
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}

#[derive(schemars::JsonSchema)]
struct NoArguments {}

/// Says that it ran.
struct Count {
    ran: Sender<()>,
}

impl Tool for Count {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new::<NoArguments>("count", "Says that it ran.")
    }

    fn call(&self, _arguments: Map<String, Value>, _context: &CallContext<'_>) -> ToolOutput {
        self.ran.send(()).ok();
        ToolOutput::text("ran")
    }
}

/// An input that gives all of `lines` at once, then reports that the server has handled them
/// (it asks for more only then) and stays open for as long as the pipe does.
struct Script {
    lines: Option<String>,
    handled: Sender<()>,
    rest: PipeReader,
}

impl Read for Script {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Some(lines) = self.lines.take() {
            buffer[..lines.len()].copy_from_slice(lines.as_bytes());
            return Ok(lines.len());
        }
        self.handled.send(()).ok();
        self.rest.read(buffer)
    }
}

/// An output whose first write waits for the whole script to be queued, and then fails.
struct BrokenLater {
    handled: Receiver<()>,
}

impl Write for BrokenLater {
    fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
        self.handled
            .recv_timeout(Duration::from_secs(30))
            .expect("the server reads the whole script");
        Err(io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_response_that_cannot_be_written_drops_the_waiting_calls() {
    let (ran, runs) = mpsc::channel();
    let mut server = Server::new(common::INFO);
    server.add_tool(Count { ran }).expect("count");

    let (rest, input) = io::pipe().expect("a pipe");
    let (handled, all_handled) = mpsc::channel();
    let script = Script {
        lines: Some(
            (1..=5)
                .map(|id| format!("{}\n", call(id, "count")))
                .collect(),
        ),
        handled,
        rest,
    };
    let output = BrokenLater {
        handled: all_handled,
    };
    let server = thread::spawn(move || server.serve(BufReader::new(script), output));

    runs.recv_timeout(Duration::from_secs(30))
        .expect("the first call runs");
    // The input is still open, so only the failed write can keep the other four from running.
    // They would take microseconds; the pause only has to be long enough to see one of them.
    assert_eq!(
        runs.recv_timeout(Duration::from_millis(500)),
        Err(RecvTimeoutError::Timeout),
        "a waiting call ran"
    );

    drop(input);
    let error = server
        .join()
        .expect("the server does not panic")
        .expect_err("the output fails");
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}
