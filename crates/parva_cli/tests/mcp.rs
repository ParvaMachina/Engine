//! The MCP server of a game binary: the paths a client may name, the ceilings,
//! the flags the tools pass and the end of the processes they start.
//!
//! The server is driven in this process. Where a command runs, a shell script
//! stands for the game binary, so that each test decides what the command does;
//! `games/sandbox/tests/mcp.rs` runs the real one.

mod common;

#[cfg(unix)]
use std::collections::BTreeSet;
#[cfg(unix)]
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead as _, BufReader, PipeWriter, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use parva_cli::cmd::mcp::{Launcher, McpArgs, server};
use parva_cli::{Io, run_game};
use serde_json::{Value, json};

use common::TestGame;

/// Longer than any test needs: a test that waits this long has hung.
const PATIENCE: Duration = Duration::from_secs(120);

/// A read root and a work directory of one test, and what stands for the
/// command.
struct Setup {
    dir: PathBuf,
}

impl Setup {
    fn new(name: &str) -> Setup {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mcp-{name}"));
        let _ = fs::remove_dir_all(&dir);
        for part in ["root", "work", "outside", "bin"] {
            fs::create_dir_all(dir.join(part)).unwrap();
        }
        let dir = fs::canonicalize(dir).unwrap();
        fs::write(dir.join("outside").join("secret"), "secret").unwrap();
        fs::write(dir.join("root").join("a.prvs"), "a save").unwrap();
        Setup { dir }
    }

    fn root(&self) -> PathBuf {
        self.dir.join("root")
    }

    fn work(&self) -> PathBuf {
        self.dir.join("work")
    }

    fn bin(&self, file: &str) -> PathBuf {
        self.dir.join("bin").join(file)
    }

    fn args(&self) -> McpArgs {
        McpArgs {
            root: vec![self.root()],
            work_dir: self.work(),
            max_seconds: 600,
            max_years: 100,
            max_seeds: 10,
        }
    }

    /// A launcher that starts nothing: a call that gets as far as starting it
    /// fails with `cannot be run`.
    fn nothing(&self) -> Launcher {
        Launcher {
            program: self.bin("absent"),
            arguments: Vec::new(),
        }
    }

    /// A shell script as the command. It gets its arguments after the script.
    #[cfg(unix)]
    fn script(&self, body: &str) -> Launcher {
        let path = self.bin("command.sh");
        let script = format!("bin=$(dirname \"$0\")\n{body}\n");
        fs::write(&path, script).unwrap();
        Launcher {
            program: "/bin/sh".into(),
            arguments: vec![OsString::from(path)],
        }
    }

    /// The arguments the last script call wrote.
    #[cfg(unix)]
    fn argv(&self) -> Vec<String> {
        fs::read_to_string(self.bin("argv"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// Writes its arguments, one a line, and succeeds.
#[cfg(unix)]
const RECORD: &str = r#"printf '%s\n' "$@" > "$bin/argv"
echo '{"schema_version":1,"command":"recorded","ok":true,"result":{},"error":null}'"#;

struct Client {
    input: Option<PipeWriter>,
    messages: Receiver<Value>,
    served: Option<JoinHandle<()>>,
    next: u64,
}

impl Client {
    fn new(arguments: &McpArgs, launcher: Launcher) -> Client {
        let server = server(arguments, launcher).unwrap();
        let (requests, input) = std::io::pipe().unwrap();
        let (output, responses) = std::io::pipe().unwrap();
        let served = thread::spawn(move || {
            server.serve(BufReader::new(requests), responses).unwrap();
        });
        let (sender, messages) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let message = serde_json::from_str(&line.unwrap()).unwrap();
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        let mut client = Client {
            input: Some(input),
            messages,
            served: Some(served),
            next: 0,
        };
        let id = client.request("initialize", json!({ "protocolVersion": "2025-11-25" }));
        client.response(id);
        client
    }

    fn send(&mut self, message: Value) {
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    /// The response to `id`; notifications on the way are dropped.
    fn response(&mut self, id: u64) -> Value {
        loop {
            let message = self.messages.recv_timeout(PATIENCE).expect("a response");
            if message["id"] == id {
                return message["result"].clone();
            }
        }
    }

    fn start(&mut self, tool: &str, arguments: Value) -> u64 {
        self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let id = self.start(tool, arguments);
        self.response(id)
    }

    #[cfg(unix)]
    fn cancel(&mut self, id: u64) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id },
        }));
    }

    /// Ends the input and waits for the server to return.
    fn close(mut self) {
        drop(self.input.take());
        self.served.take().unwrap().join().unwrap();
    }
}

/// The text of a failed result.
fn error_text(result: &Value) -> &str {
    assert_eq!(result["isError"], true, "{result}");
    result["content"][0]["text"].as_str().unwrap()
}

// --- the directories of a server ------------------------------------------------------

/// `mcp` run as a command line, for the failures that end it before it serves.
fn mcp_command(args: &[&str]) -> (u8, Value) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut argv = vec!["test-game", "mcp", "--format", "json"];
    argv.extend_from_slice(args);
    let code = run_game(
        &TestGame::default(),
        argv,
        &mut Io {
            out: &mut out,
            err: &mut err,
        },
    );
    assert!(err.is_empty());
    (code, serde_json::from_slice(&out).unwrap())
}

#[test]
fn a_work_directory_that_is_or_holds_a_root_is_refused() {
    let setup = Setup::new("nesting");
    let root = setup.root();
    fs::create_dir(root.join("inner")).unwrap();
    let text = |path: &Path| path.to_str().unwrap().to_owned();

    for (root, work) in [
        (root.clone(), root.clone()),
        (root.join("inner"), root.clone()),
        (root.clone(), setup.dir.clone()),
        (root.join("inner"), root.join("inner/.")),
        (setup.dir.join("absent"), setup.work()),
        (root.join("a.prvs"), setup.work()),
        (root.clone(), setup.dir.join("absent")),
    ] {
        let (code, envelope) = mcp_command(&["--root", &text(&root), "--work-dir", &text(&work)]);
        assert_eq!(code, 3, "{envelope}");
        assert_eq!(envelope["command"], "mcp");
        assert_eq!(envelope["ok"], false);
        assert_eq!(
            envelope["error"]["code"], "mcp.directory_invalid",
            "{envelope}"
        );
    }

    // The work directory may lie in a root: only what is in it is written.
    let mut arguments = setup.args();
    arguments.work_dir = root.join("inner");
    assert!(server(&arguments, setup.nothing()).is_ok());
}

#[cfg(unix)]
#[test]
fn a_link_to_a_root_as_work_directory_is_refused() {
    let setup = Setup::new("nesting-link");
    std::os::unix::fs::symlink(setup.root(), setup.dir.join("alias")).unwrap();
    let mut arguments = setup.args();
    arguments.work_dir = setup.dir.join("alias");
    let refused = server(&arguments, setup.nothing()).unwrap_err();
    assert_eq!(refused.code.code, "mcp.directory_invalid");
}

#[test]
fn mcp_needs_its_directories() {
    let (code, envelope) = mcp_command(&[]);
    assert_eq!(code, 2, "{envelope}");
    assert_eq!(envelope["error"]["code"], "usage.invalid_arguments");
    assert_eq!(envelope["command"], "mcp");
}

// --- the tool list --------------------------------------------------------------------

#[test]
fn the_tools_are_the_listed_ones_and_their_arguments_are_closed() {
    let setup = Setup::new("list");
    let mut client = Client::new(&setup.args(), setup.nothing());
    let id = client.request("tools/list", json!({}));
    let list = client.response(id);
    let tools = list["tools"].as_array().unwrap();
    let named: Vec<(&str, bool)> = tools
        .iter()
        .map(|tool| {
            assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{tool}");
            (
                tool["name"].as_str().unwrap(),
                tool["annotations"]["readOnlyHint"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        named,
        [
            ("bisect_replay", true),
            ("describe", true),
            ("diff_states", true),
            ("explain_state", true),
            ("inspect_state", true),
            ("lab_compare", true),
            ("lab_report", false),
            ("lab_run", false),
            ("query_state", true),
            ("run_simulation", false),
            ("test_rules", true),
            ("validate_content", true),
            ("verify_replay", true),
        ]
    );

    let refused = client.call("validate_content", json!({ "force": true }));
    assert!(
        error_text(&refused).contains("unknown field `force`"),
        "{refused}"
    );
    client.close();
}

// --- paths ----------------------------------------------------------------------------

/// What a call that passes the checks of the server ends with when there is no
/// command to start.
const STARTED: &str = "cannot be run";

#[test]
fn a_path_that_could_leave_its_directory_is_refused() {
    let setup = Setup::new("paths");
    let mut client = Client::new(&setup.args(), setup.nothing());
    let secret = setup.dir.join("outside").join("secret");

    for file in [
        secret.to_str().unwrap(),
        "/etc/passwd",
        "../outside/secret",
        "x/../../outside/secret",
        "./a.prvs",
        "x//a.prvs",
        "a.prvs/",
        "..\\outside\\secret",
        "C:\\Windows\\win.ini",
        "C:a.prvs",
        "\\\\server\\share\\a",
        "work:/etc/passwd",
        "work:../outside/secret",
        "root1:../outside/secret",
        "root2:a.prvs",
        "root0:a.prvs",
        "work:",
        "",
        "a.prvs\n",
        "a.prvs.",
        "a.prvs ",
        "nul",
        "x/COM1.prvs",
        "absent.prvs",
        "work:a.prvs",
        "a.prvs/b",
    ] {
        let result = client.call("inspect_state", json!({ "file": file }));
        let text = error_text(&result);
        assert!(!text.contains(STARTED), "{file:?} was passed on: {text}");
        assert!(
            !text.contains(setup.dir.to_str().unwrap())
                || file.contains(setup.dir.to_str().unwrap()),
            "a path of the machine: {text}"
        );
    }
    // A directory is no file.
    fs::create_dir(setup.root().join("dir")).unwrap();
    let result = client.call("inspect_state", json!({ "file": "dir" }));
    assert!(error_text(&result).contains("is not a file"), "{result}");

    // Every path argument goes through the same checks.
    for (tool, arguments) in [
        ("validate_content", json!({ "content": ["../outside"] })),
        ("test_rules", json!({ "paths": ["../outside"] })),
        ("test_rules", json!({ "paths": [] })),
        (
            "run_simulation",
            json!({ "years": 1, "from_save": "../outside/secret" }),
        ),
        (
            "diff_states",
            json!({ "a": "a.prvs", "b": "../outside/secret" }),
        ),
        (
            "verify_replay",
            json!({ "file": "a.prvs", "content": ["/"] }),
        ),
        (
            "bisect_replay",
            json!({ "file": "a.prvs", "trace": "../outside/secret" }),
        ),
        (
            "bisect_replay",
            json!({ "file": "a.prvs", "against": "../outside/secret" }),
        ),
        (
            "bisect_replay",
            json!({ "file": "a.prvs", "against_content": [".."] }),
        ),
        (
            "lab_run",
            json!({ "experiment": "../outside/secret", "out": "runs" }),
        ),
        ("lab_report", json!({ "dir": "../outside" })),
        ("lab_compare", json!({ "a": "..", "b": ".." })),
    ] {
        let result = client.call(tool, arguments.clone());
        let text = error_text(&result);
        assert!(!text.contains(STARTED), "{tool} {arguments}: {text}");
    }

    // The same call with a path inside gets as far as the command.
    for file in ["a.prvs", "root1:a.prvs"] {
        let result = client.call("inspect_state", json!({ "file": file }));
        assert!(error_text(&result).contains(STARTED), "{result}");
    }
    client.close();
}

#[test]
fn only_the_work_directory_is_written() {
    let setup = Setup::new("outputs");
    fs::write(setup.root().join("experiment.jsonc"), EXPERIMENT).unwrap();
    let mut client = Client::new(&setup.args(), setup.nothing());

    for out in [
        "root1:a.prvs",
        "../a.prvs",
        "/tmp/a.prvs",
        ".mcp-data/a.prvs",
        ".MCP-results/a.prvs",
        "a.jsonc",
        "a.prvr",
        ".prvs",
        "prvs",
        "content/x.jsonc",
    ] {
        let result = client.call("run_simulation", json!({ "years": 1, "save_out": out }));
        let text = error_text(&result);
        assert!(!text.contains(STARTED), "{out}: {text}");
    }
    for (tool, arguments) in [
        (
            "lab_run",
            json!({ "experiment": "experiment.jsonc", "out": "root1:runs" }),
        ),
        (
            "lab_run",
            json!({ "experiment": "experiment.jsonc", "out": ".mcp-data" }),
        ),
        ("lab_report", json!({ "dir": "root1:runs" })),
    ] {
        let result = client.call(tool, arguments.clone());
        assert!(!error_text(&result).contains(STARTED), "{tool} {arguments}");
    }
    assert!(!setup.root().join("runs").exists());
    assert!(!setup.root().join("a.prvs.prvr").exists());

    // Missing directories of an output are made, in the work directory.
    let result = client.call(
        "run_simulation",
        json!({ "years": 1, "save_out": "work:runs/one/a.prvs", "replay_out": "a.prvr" }),
    );
    assert!(error_text(&result).contains(STARTED), "{result}");
    assert!(setup.work().join("runs").join("one").is_dir());
    client.close();
}

#[cfg(unix)]
#[test]
fn a_link_is_not_followed_wherever_it_is() {
    use std::os::unix::fs::symlink;

    let setup = Setup::new("links");
    let outside = setup.dir.join("outside");
    fs::write(setup.root().join("experiment.jsonc"), EXPERIMENT).unwrap();
    symlink(outside.join("secret"), setup.root().join("file.prvs")).unwrap();
    symlink(&outside, setup.root().join("dir")).unwrap();
    symlink("a.prvs", setup.root().join("inner.prvs")).unwrap();
    symlink(&outside, setup.work().join("dir")).unwrap();
    symlink(outside.join("absent"), setup.work().join("dangling.prvs")).unwrap();
    symlink(outside.join("secret"), setup.work().join("file.prvs")).unwrap();
    let mut client = Client::new(&setup.args(), setup.script(RECORD));

    for (tool, arguments) in [
        ("inspect_state", json!({ "file": "file.prvs" })),
        ("inspect_state", json!({ "file": "dir/secret" })),
        ("inspect_state", json!({ "file": "inner.prvs" })),
        ("inspect_state", json!({ "file": "work:dir/secret" })),
        ("inspect_state", json!({ "file": "work:file.prvs" })),
        ("validate_content", json!({ "content": ["dir"] })),
        (
            "run_simulation",
            json!({ "years": 1, "save_out": "dir/a.prvs" }),
        ),
        (
            "run_simulation",
            json!({ "years": 1, "save_out": "dir/new/a.prvs" }),
        ),
        (
            "run_simulation",
            json!({ "years": 1, "save_out": "dangling.prvs" }),
        ),
        (
            "run_simulation",
            json!({ "years": 1, "save_out": "file.prvs" }),
        ),
        (
            "lab_run",
            json!({ "experiment": "experiment.jsonc", "out": "dir" }),
        ),
        (
            "lab_run",
            json!({ "experiment": "experiment.jsonc", "out": "dir/runs" }),
        ),
        ("lab_report", json!({ "dir": "dir" })),
        ("lab_compare", json!({ "a": "dir", "b": "dir" })),
    ] {
        let result = client.call(tool, arguments.clone());
        let text = error_text(&result);
        assert!(text.contains("symbolic link"), "{tool} {arguments}: {text}");
    }
    assert!(!setup.bin("argv").exists(), "a command was started");
    assert_eq!(
        fs::read_to_string(outside.join("secret")).unwrap(),
        "secret"
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    client.close();
}

#[cfg(unix)]
#[test]
fn a_result_is_withheld_when_a_path_became_a_link_while_the_command_ran() {
    let setup = Setup::new("swapped");
    let secret = setup.dir.join("outside").join("secret");
    fs::create_dir(setup.root().join("saves")).unwrap();
    fs::write(setup.root().join("saves/b.prvs"), "a save").unwrap();
    // The command reads through the link it, or something beside it, put there.
    let swap = |target: &Path, link: &Path| {
        format!(
            "rm -rf '{link}'\nln -s '{target}' '{link}'\n\
             printf '{{\"schema_version\":1,\"command\":\"inspect\",\"ok\":true,\
             \"result\":{{\"read\":\"%s\"}},\"error\":null}}\\n' \"$(cat '{secret}')\"",
            link = link.display(),
            target = target.display(),
            secret = secret.display(),
        )
    };

    for (file, link, target) in [
        ("a.prvs", setup.root().join("a.prvs"), secret.clone()),
        (
            "saves/b.prvs",
            setup.root().join("saves"),
            setup.dir.join("outside"),
        ),
    ] {
        let script = setup.script(&swap(&target, &link));
        let mut client = Client::new(&setup.args(), script);
        let result = client.call("inspect_state", json!({ "file": file }));
        let text = error_text(&result);
        assert!(text.contains("is withheld"), "{text}");
        assert!(!result.to_string().contains("\"read\""), "{result}");
        client.close();
    }
}

#[cfg(unix)]
#[test]
fn a_value_is_never_a_flag_and_a_path_is_absolute() {
    let setup = Setup::new("dashes");
    fs::write(setup.root().join("-x.prvs"), "a save").unwrap();
    let mut client = Client::new(&setup.args(), setup.script(RECORD));
    let result = client.call(
        "query_state",
        json!({ "file": "-x.prvs", "table": "--force", "where": "--inject-fault", "select": ["-a"] }),
    );
    assert_eq!(result["isError"], false, "{result}");
    let argv = setup.argv();
    assert_eq!(
        argv,
        [
            "query".to_owned(),
            "--exit-on-stdin-eof".to_owned(),
            "--format=json".to_owned(),
            setup.root().join("-x.prvs").display().to_string(),
            "--table=--force".to_owned(),
            "--where=--inject-fault".to_owned(),
            "--select=-a".to_owned(),
        ]
    );
    // The one value given by position is one of a list.
    let result = client.call(
        "describe",
        json!({ "schema": "output", "command": "--help" }),
    );
    assert!(error_text(&result).contains("no command has"), "{result}");
    client.close();
}

#[cfg(unix)]
#[test]
fn a_root_is_named_by_number_and_paths_of_results_are_relative() {
    let setup = Setup::new("roots");
    let second = setup.dir.join("second");
    fs::create_dir(&second).unwrap();
    fs::write(second.join("a.prvs"), "another").unwrap();
    fs::write(second.join("b.prvs"), "only here").unwrap();
    fs::write(setup.work().join("a.prvs"), "mine").unwrap();
    let mut arguments = setup.args();
    arguments.root.push(second.clone());
    // Says what it was given, as a field and inside a message.
    let echo = r#"printf '{"schema_version":1,"command":"diff","ok":false,"result":{"a":"%s","b":"%s"},"error":{"code":"x","exit_code":1,"message":"%s: broken","details":null}}\n' "$4" "$5" "$4""#;
    let mut client = Client::new(&arguments, setup.script(echo));

    for (a, b, shown) in [
        ("a.prvs", "b.prvs", ["a.prvs", "root2:b.prvs"]),
        (
            "root2:a.prvs",
            "work:a.prvs",
            ["root2:a.prvs", "work:a.prvs"],
        ),
    ] {
        let result = client.call("diff_states", json!({ "a": a, "b": b }));
        let envelope = &result["structuredContent"];
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(envelope["result"]["a"], shown[0], "{envelope}");
        assert_eq!(envelope["result"]["b"], shown[1], "{envelope}");
        assert_eq!(
            envelope["error"]["message"],
            format!("{}: broken", shown[0])
        );
    }
    client.close();
}

// --- the flags the tools pass ---------------------------------------------------------

const EXPERIMENT: &str = r#"{
  "name": "tiny",
  "years": 2,
  "seeds": { "from": 1, "count": 2 },
  "metrics": [{ "id": "regions", "table": "region", "fold": "count" }],
}"#;

/// The flags of every command of the game, by its words (`lab run`).
#[cfg(unix)]
fn flags_of_the_game() -> Vec<(String, BTreeSet<String>)> {
    fn collect(commands: &Value, parent: &str, into: &mut Vec<(String, BTreeSet<String>)>) {
        for command in commands.as_array().unwrap() {
            let words = format!("{parent}{}", command["name"].as_str().unwrap());
            let flags = command["arguments"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|argument| argument["flag"].as_str().map(str::to_owned))
                .collect();
            collect(&command["subcommands"], &format!("{words} "), into);
            into.push((words, flags));
        }
    }
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_game(
        &TestGame::default(),
        ["test-game", "capabilities", "--format", "json"],
        &mut Io {
            out: &mut out,
            err: &mut err,
        },
    );
    assert_eq!(code, 0);
    let document: Value = serde_json::from_slice(&out).unwrap();
    let mut commands = Vec::new();
    collect(&document["result"]["commands"], "", &mut commands);
    commands
}

#[cfg(unix)]
#[test]
fn explain_state_passes_why_and_postings_as_they_are() {
    let setup = Setup::new("explain-why");
    fs::write(setup.root().join("a.prvr"), "").unwrap();
    let mut client = Client::new(&setup.args(), setup.script(RECORD));
    for (name, cell) in [("why", "market:0:price"), ("postings", "-x:0:treasury")] {
        let result = client.call("explain_state", json!({ "file": "a.prvr", name: cell }));
        assert_eq!(result["isError"], false, "{result}");
        // Joined to its flag, a value that starts with `-` stays a value.
        let argv = setup.argv();
        assert!(argv.contains(&format!("--{name}={cell}")), "{argv:?}");
    }
    client.close();
}

#[cfg(unix)]
#[test]
fn every_flag_a_tool_passes_is_a_flag_of_its_command() {
    let setup = Setup::new("flags");
    let root = setup.root();
    fs::write(root.join("experiment.jsonc"), EXPERIMENT).unwrap();
    for dir in ["content", "a", "b"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    let file = "a.prvs";
    let content = json!(["content"]);
    // Every argument of every tool; two tools need two calls for what excludes
    // each other.
    let calls = [
        ("describe", "capabilities", json!({})),
        (
            "describe",
            "schema output",
            json!({ "schema": "output", "command": "run" }),
        ),
        (
            "validate_content",
            "validate",
            json!({ "content": content, "warnings_as_errors": true }),
        ),
        (
            "test_rules",
            "test-rules",
            json!({ "paths": ["content"], "content": content }),
        ),
        (
            "run_simulation",
            "run",
            json!({
                "years": 1, "seed": 2, "scenario": "s", "content": content,
                "save_out": "new.prvs", "replay_out": "new.prvr", "hash_interval": 3,
                "threads": 2,
            }),
        ),
        (
            "run_simulation",
            "run",
            json!({ "ticks": 1, "from_save": file }),
        ),
        (
            "inspect_state",
            "inspect",
            json!({ "file": file, "tick": 1, "content": content, "ignore_identity": true, "table": "t" }),
        ),
        (
            "query_state",
            "query",
            json!({
                "file": file, "table": "t", "where": "w", "select": ["a"], "order_by": "a",
                "limit": 1, "tick": 1, "content": content, "ignore_identity": true,
            }),
        ),
        (
            "explain_state",
            "explain",
            json!({
                "file": file, "expr": "e", "scopes": ["region=0"], "cell": "c", "why": "w",
                "postings": "p", "decisions": true, "event": "v", "actor": "a=0", "tick": 1,
                "content": content, "ignore_identity": true,
            }),
        ),
        (
            "diff_states",
            "diff",
            json!({
                "a": file, "b": file, "tick": 1, "content": content, "ignore_identity": true,
                "limit": 1,
            }),
        ),
        (
            "verify_replay",
            "replay",
            json!({ "file": file, "content": content, "ignore_identity": true, "threads": 2 }),
        ),
        (
            "bisect_replay",
            "bisect",
            json!({
                "file": file, "trace": file, "against": file, "against_content": content,
                "content": content, "ignore_identity": true, "limit": 1,
            }),
        ),
        (
            "lab_run",
            "lab run",
            json!({
                "experiment": "experiment.jsonc", "out": "runs", "content": content, "jobs": 1,
                "max_seconds": 1, "sample_memory": true,
            }),
        ),
        (
            "lab_report",
            "lab report",
            json!({ "dir": "runs", "csv": true }),
        ),
        (
            "lab_compare",
            "lab compare",
            json!({ "a": "a", "b": "b", "at": 1 }),
        ),
    ];

    let commands = flags_of_the_game();
    let mut client = Client::new(&setup.args(), setup.script(RECORD));
    let mut used: Vec<(&str, BTreeSet<String>)> = Vec::new();
    for (tool, words, arguments) in &calls {
        let result = client.call(tool, arguments.clone());
        assert_eq!(result["isError"], false, "{tool}: {result}");
        let argv = setup.argv();
        assert!(
            argv.join(" ")
                .starts_with(&format!("{words} --exit-on-stdin-eof")),
            "{argv:?}"
        );
        let flags = &commands
            .iter()
            .find(|(command, _)| command == words.trim_end_matches(" output"))
            .or_else(|| commands.iter().find(|(command, _)| command == words))
            .unwrap_or_else(|| panic!("no command `{words}`"))
            .1;
        for argument in argv.iter().filter(|argument| argument.starts_with("--")) {
            let flag = argument.split('=').next().unwrap();
            // The two every command has, of which one is not listed.
            if flag == "--exit-on-stdin-eof" || flag == "--format" {
                continue;
            }
            assert!(
                flags.contains(flag),
                "{tool} passes {flag}, which `{words}` has not"
            );
            assert!(
                !["--force", "--inject-fault", "--watch-content", "--autosave"].contains(&flag),
                "{tool} passes {flag}"
            );
        }
        let given = arguments.as_object().unwrap().keys().cloned().collect();
        used.push((tool, given));
    }

    // A new argument of a tool has to be added to the calls above.
    let id = client.request("tools/list", json!({}));
    for tool in client.response(id)["tools"].as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        let given: BTreeSet<&String> = used
            .iter()
            .filter(|(used, _)| *used == name)
            .flat_map(|(_, keys)| keys)
            .collect();
        let properties = tool["inputSchema"]["properties"].as_object().unwrap();
        assert_eq!(given, properties.keys().collect(), "{name}");
    }
    client.close();
}

// --- hints ----------------------------------------------------------------------------

/// What the command line of the test game prints for `args`, in JSON.
#[cfg(unix)]
fn printed(args: &[&str]) -> String {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut argv = vec!["test-game"];
    argv.extend_from_slice(args);
    argv.extend(["--format", "json"]);
    run_game(
        &TestGame::default(),
        argv,
        &mut Io {
            out: &mut out,
            err: &mut err,
        },
    );
    assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
    String::from_utf8(out).unwrap()
}

/// Real envelopes of the command line go through the server: whatever they say
/// about `--force`, no answer of a tool does, not even the file a long one is
/// kept in.
#[cfg(unix)]
#[test]
fn no_answer_of_a_tool_names_the_flag_that_replaces_files() {
    let setup = Setup::new("hints");
    let scratch = setup.dir.join("cli");
    fs::create_dir_all(&scratch).unwrap();
    let path = |name: &str| scratch.join(name).display().to_string();

    // An output that exists.
    fs::write(scratch.join("save"), "precious").unwrap();
    let overwrite = printed(&[
        "run",
        "--ticks",
        "1",
        "--data-dir",
        &path("data"),
        "--save-out",
        &path("save"),
    ]);
    // A directory of other runs.
    for (name, years) in [("one.jsonc", 1), ("two.jsonc", 2)] {
        let text = EXPERIMENT.replace("\"years\": 2", &format!("\"years\": {years}"));
        fs::write(scratch.join(name), text).unwrap();
    }
    printed(&["lab", "run", &path("one.jsonc"), "--out", &path("runs")]);
    let mismatch = printed(&["lab", "run", &path("two.jsonc"), "--out", &path("runs")]);
    let capabilities = printed(&["capabilities"]);

    let mut answers = vec![
        (overwrite, Some("no tool replaces a file")),
        (mismatch, Some("no tool starts a directory over")),
        (capabilities, None),
    ];
    for (printed_by_the_command_line, _) in &answers {
        assert!(
            printed_by_the_command_line.contains("--force"),
            "{printed_by_the_command_line}"
        );
    }
    // A directory that is not the laboratory's, given to the tools that read
    // one: they are not told to run into another `out`.
    fs::create_dir_all(scratch.join("empty")).unwrap();
    for report in [
        printed(&["lab", "report", &path("empty")]),
        printed(&["lab", "compare", &path("empty"), &path("runs")]),
    ] {
        assert!(report.contains("choose another directory"), "{report}");
        answers.push((report, Some("give a directory that `lab_run` made")));
    }
    // A memory gate on seeds that were never sampled.
    let gate = EXPERIMENT.replace(
        "\"metrics\"",
        "\"sample_every_years\": 1, \"memory\": { \"warmup_years\": 0, \
         \"max_bytes_per_century\": 1 }, \"metrics\"",
    );
    fs::write(scratch.join("soak.jsonc"), gate).unwrap();
    let (file, out) = (path("soak.jsonc"), path("soak"));
    printed(&["lab", "run", &file, "--out", &out]);
    let unsampled = printed(&["lab", "report", &out]);
    assert!(unsampled.contains("--force --sample-memory"), "{unsampled}");
    answers.push((unsampled, Some("`lab_run` with `sample_memory`")));
    // Where memory is measured, a report on seeds that lack samples hints too.
    #[cfg(target_os = "linux")]
    {
        printed(&[
            "lab",
            "run",
            &file,
            "--out",
            &out,
            "--force",
            "--sample-memory",
        ]);
        fs::remove_file(scratch.join("soak").join("memory.json")).unwrap();
        // One seed is played again and sampled; the other has no samples.
        let rows = scratch.join("soak").join("runs.jsonl");
        let first = fs::read_to_string(&rows).unwrap();
        fs::write(&rows, format!("{}\n", first.lines().next().unwrap())).unwrap();
        printed(&["lab", "run", &file, "--out", &out, "--sample-memory"]);
        let report = printed(&["lab", "report", &out]);
        assert!(report.contains("1 of 2 seed(s)"), "{report}");
        answers.push((report, Some("`lab_run` with `sample_memory`")));
    }
    answers.push((printed(&["schema", "errors"]), None));
    for command in parva_cli::OutputCommand::ALL {
        answers.push((printed(&["schema", "output", command.name()]), None));
    }
    for target in ["content", "docs", "rules"] {
        answers.push((printed(&["schema", target]), None));
    }

    let mut client = Client::new(&setup.args(), setup.script(r#"cat "$bin/answer""#));
    // The answer to an envelope, and all of it: from its file when it is long.
    let mut answer = |envelope: &str| {
        fs::write(setup.bin("answer"), envelope).unwrap();
        let result = client.call("describe", json!({}));
        let text = result.to_string();
        assert!(!text.contains("--force"), "{text}");
        match result["structuredContent"]["truncated"]["file"].as_str() {
            Some(file) => {
                let file = file.strip_prefix("work:").unwrap();
                fs::read_to_string(setup.work().join(file)).unwrap()
            }
            None => text,
        }
    };
    for (envelope, hint) in &answers {
        let whole = answer(envelope);
        assert!(!whole.contains("--force"), "{whole}");
        if let Some(hint) = hint {
            assert!(whole.contains(hint), "{whole}");
        }
    }
    // Of the capabilities only that flag is left out.
    let whole = answer(&printed(&["capabilities"]));
    assert!(whole.contains("--save-out"), "{whole}");
    client.close();
}

// --- ceilings -------------------------------------------------------------------------

#[test]
fn a_call_above_a_ceiling_is_refused_before_anything_starts() {
    let setup = Setup::new("ceilings");
    let experiment = |years: u32, seeds: u32| {
        EXPERIMENT
            .replace("\"years\": 2", &format!("\"years\": {years}"))
            .replace("\"count\": 2", &format!("\"count\": {seeds}"))
    };
    fs::write(setup.root().join("long.jsonc"), experiment(101, 2)).unwrap();
    fs::write(setup.root().join("wide.jsonc"), experiment(2, 11)).unwrap();
    fs::write(setup.root().join("broken.jsonc"), "{ \"name\": ").unwrap();
    let mut client = Client::new(&setup.args(), setup.nothing());

    for (tool, arguments, ceiling) in [
        ("run_simulation", json!({ "years": 101 }), "--max-years"),
        ("run_simulation", json!({ "ticks": 36_601 }), "--max-years"),
        (
            "lab_run",
            json!({ "experiment": "long.jsonc", "out": "runs" }),
            "--max-years",
        ),
        (
            "lab_run",
            json!({ "experiment": "wide.jsonc", "out": "runs" }),
            "--max-seeds",
        ),
    ] {
        let result = client.call(tool, arguments);
        assert!(error_text(&result).contains(ceiling), "{result}");
    }
    // An experiment that does not read fails as the command would, and writes
    // nothing.
    let result = client.call(
        "lab_run",
        json!({ "experiment": "broken.jsonc", "out": "runs" }),
    );
    let envelope = &result["structuredContent"];
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(envelope["command"], "lab-run");
    assert_eq!(envelope["error"]["code"], "lab.invalid_experiment");
    let message = envelope["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("broken.jsonc:1:"), "{message}");
    assert!(!setup.work().join("runs").exists());
    client.close();
}

#[cfg(unix)]
#[test]
fn a_lab_run_starts_no_seed_after_half_the_ceiling() {
    let setup = Setup::new("budget");
    fs::write(setup.root().join("experiment.jsonc"), EXPERIMENT).unwrap();
    let mut client = Client::new(&setup.args(), setup.script(RECORD));
    for (asked, passed) in [
        (None, 300),
        (Some(100), 100),
        (Some(10_000), 300),
        (Some(0), 0),
    ] {
        let result = client.call(
            "lab_run",
            json!({ "experiment": "experiment.jsonc", "out": "runs", "max_seconds": asked }),
        );
        assert_eq!(result["isError"], false, "{result}");
        let flag = format!("--max-seconds={passed}");
        assert!(setup.argv().contains(&flag), "{:?}", setup.argv());
    }
    client.close();
}

// --- results --------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_long_result_is_summed_up_and_kept_in_the_work_directory() {
    let setup = Setup::new("long");
    let print = r#"printf '{"schema_version":1,"command":"query","ok":true,"result":{"total":7,"rows":"%060000d"},"error":null}\n' 0"#;
    let mut client = Client::new(&setup.args(), setup.script(print));
    let mut files = BTreeSet::new();
    for _ in 0..2 {
        let result = client.call("describe", json!({}));
        assert_eq!(result["isError"], false, "{result}");
        assert!(result.to_string().len() < 2_000, "{result}");
        let envelope = &result["structuredContent"];
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["result"], json!({ "total": 7 }));
        assert_eq!(envelope["truncated"]["omitted"], json!(["rows"]));
        let file = envelope["truncated"]["file"].as_str().unwrap();
        let file = setup.work().join(file.strip_prefix("work:").unwrap());
        let kept: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(kept["result"]["rows"].as_str().unwrap().len(), 60_000);
        files.insert(file);
    }
    assert_eq!(files.len(), 2, "a file of its own each time");

    // A tool given a result that is gone says why it may be.
    let gone = files.pop_first().unwrap();
    fs::remove_file(&gone).unwrap();
    let name = gone.file_name().unwrap().to_str().unwrap();
    let refused = client.call(
        "inspect_state",
        json!({ "file": format!("work:.mcp-results/{name}") }),
    );
    let text = error_text(&refused);
    assert!(text.contains("64 MiB") && text.contains(name), "{text}");

    // Where the file cannot be written, the summary says so and why.
    fs::remove_dir_all(setup.work().join(".mcp-results")).unwrap();
    fs::write(setup.work().join(".mcp-results"), "").unwrap();
    let result = client.call("describe", json!({}));
    let truncated = &result["structuredContent"]["truncated"];
    assert_eq!(truncated["file"], Value::Null, "{result}");
    let reason = truncated["file_error"].as_str().unwrap();
    assert_eq!(reason, "work:.mcp-results is not a directory");
    client.close();
}

#[cfg(unix)]
#[test]
fn a_command_without_a_document_is_a_failed_call() {
    let setup = Setup::new("garbage");
    let mut client = Client::new(
        &setup.args(),
        setup.script("echo not json\necho it broke >&2\nexit 7"),
    );
    let result = client.call("describe", json!({}));
    let text = error_text(&result);
    assert!(
        text.contains("no result") && text.contains("it broke"),
        "{text}"
    );
    assert!(text.contains('7'), "{text}");
    client.close();
}

#[cfg(unix)]
#[test]
fn a_run_keeps_its_data_in_the_work_directory_and_leaves_nothing_empty() {
    let setup = Setup::new("data");
    // Stands for a crash bundle: one call leaves a file, the other none.
    let body = r#"printf '%s\n' "$@" > "$bin/argv"
for argument; do
  case $argument in
    --data-dir=*) data=${argument#--data-dir=} ;;
    --seed=13) crash=1 ;;
  esac
done
mkdir -p "$data/data/crashes"
if [ -n "$crash" ]; then echo bundle > "$data/data/crashes/one"; fi
printf '{"schema_version":1,"command":"run","ok":true,"result":{"data":"%s"},"error":null}\n' "$data""#;
    let mut client = Client::new(&setup.args(), setup.script(body));

    let kept = client.call("run_simulation", json!({ "years": 1, "seed": 13 }));
    let shown = kept["structuredContent"]["result"]["data"]
        .as_str()
        .unwrap();
    let shown = shown
        .strip_prefix("work:")
        .expect("a path of the work directory");
    assert!(shown.starts_with(".mcp-data/"), "{shown}");
    assert!(setup.work().join(shown).join("data/crashes/one").is_file());

    let none = client.call("run_simulation", json!({ "years": 1 }));
    let empty = none["structuredContent"]["result"]["data"]
        .as_str()
        .unwrap();
    assert_ne!(empty, kept["structuredContent"]["result"]["data"]);
    assert!(
        !setup
            .work()
            .join(empty.strip_prefix("work:").unwrap())
            .exists()
    );
    assert!(setup.argv().contains(&"--set=log.file=false".to_owned()));
    client.close();
}

// --- the end of the processes ---------------------------------------------------------

/// Writes its process id and does not end.
#[cfg(unix)]
const HANG: &str = r#"case "$1" in capabilities) echo '{"ok":true}'; exit 0 ;; esac
echo $$ > "$bin/pid.new"
mv "$bin/pid.new" "$bin/pid"
exec sleep 100000"#;

/// The id the hanging command wrote, once it has.
#[cfg(unix)]
fn started(setup: &Setup) -> String {
    let clock = parva_host::metrics::Stopwatch::start();
    loop {
        if let Ok(pid) = fs::read_to_string(setup.bin("pid")) {
            fs::remove_file(setup.bin("pid")).unwrap();
            return pid.trim().to_owned();
        }
        assert!(clock.elapsed() < PATIENCE, "the command did not start");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Whether a process `pid` exists, a zombie included.
#[cfg(unix)]
fn alive(pid: &str) -> bool {
    std::process::Command::new("/bin/sh")
        .args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", pid])
        .status()
        .unwrap()
        .success()
}

#[cfg(unix)]
#[test]
fn a_cancelled_call_kills_its_command_and_the_server_goes_on() {
    let setup = Setup::new("cancel");
    let mut client = Client::new(&setup.args(), setup.script(HANG));
    for _ in 0..3 {
        let id = client.start("run_simulation", json!({ "years": 1 }));
        let pid = started(&setup);
        assert!(alive(&pid));
        client.cancel(id);
        // Served after the cancelled call ended: by then its command is gone.
        let next = client.call("describe", json!({}));
        assert_eq!(next["isError"], false, "{next}");
        assert!(!alive(&pid), "the command outlived its call");
    }
    client.close();
}

#[cfg(unix)]
#[test]
fn closing_the_server_kills_the_command() {
    let setup = Setup::new("close");
    let mut client = Client::new(&setup.args(), setup.script(HANG));
    client.start("run_simulation", json!({ "years": 1 }));
    client.start("run_simulation", json!({ "years": 1 }));
    let pid = started(&setup);
    client.close();
    assert!(!alive(&pid), "the command outlived the server");
    assert!(
        !setup.bin("pid").exists(),
        "a waiting call started a command"
    );
}

#[cfg(unix)]
#[test]
fn a_call_longer_than_the_ceiling_is_killed() {
    let setup = Setup::new("timeout");
    let mut arguments = setup.args();
    arguments.max_seconds = 5;
    let mut client = Client::new(&arguments, setup.script(HANG));
    let id = client.start("run_simulation", json!({ "years": 1 }));
    let result = client.response(id);
    assert!(
        error_text(&result).contains("killed after 5 seconds"),
        "{result}"
    );
    assert!(!alive(&started(&setup)));
    client.close();
}

#[cfg(unix)]
#[test]
fn a_client_that_asks_for_progress_hears_that_a_long_call_goes_on() {
    let setup = Setup::new("progress");
    let mut client = Client::new(&setup.args(), setup.script(HANG));
    let id = client.request(
        "tools/call",
        json!({
            "name": "run_simulation",
            "arguments": { "years": 1 },
            "_meta": { "progressToken": "p" },
        }),
    );
    let pid = started(&setup);
    let notification = client.messages.recv_timeout(PATIENCE).expect("progress");
    assert_eq!(
        notification["method"], "notifications/progress",
        "{notification}"
    );
    assert_eq!(notification["params"]["progressToken"], "p");
    assert!(notification["params"]["progress"].as_u64().unwrap() >= 1);
    client.cancel(id);
    client.close();
    assert!(!alive(&pid));
}
