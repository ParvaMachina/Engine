//! `sandbox mcp` with the real binary: a client that only calls tools checks
//! content, runs the simulation and compares two runs; what it may not name is
//! refused; no process of a call outlives the call or the server.

mod common;

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use common::*;

/// Longer than any call of these tests needs: a test that waits this long has
/// hung. The binary of a test build is slow.
const PATIENCE: Duration = Duration::from_secs(600);

/// A read root with the base content and an experiment, and a work directory.
struct Setup {
    root: PathBuf,
    work: PathBuf,
}

impl Setup {
    fn new(name: &str) -> Setup {
        let dir = scratch(&format!("mcp-{name}"));
        let root = dir.join("root");
        let work = dir.join("work");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        copy(&base_layer(), &root.join("content/base"));
        Setup {
            root: std::fs::canonicalize(root).unwrap(),
            work: std::fs::canonicalize(work).unwrap(),
        }
    }

    fn experiment(&self, name: &str, years: u32, seeds: u32) {
        let text = format!(
            r#"{{
  "name": "{name}",
  "years": {years},
  "seeds": {{ "from": 1, "count": {seeds} }},
  "metrics": [
    {{ "id": "treasury", "table": "country", "value": "country.treasury", "fold": "mean" }},
  ],
}}"#
        );
        std::fs::write(self.root.join(format!("{name}.jsonc")), text).unwrap();
    }
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A running `sandbox mcp` and its client.
struct Server {
    process: Child,
    input: Option<ChildStdin>,
    lines: Receiver<String>,
    next: u64,
}

impl Server {
    fn start(setup: &Setup) -> Server {
        let mut process = Command::new(env!("CARGO_BIN_EXE_sandbox"))
            .arg("mcp")
            .arg("--root")
            .arg(&setup.root)
            .arg("--work-dir")
            .arg(&setup.work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("the server starts");
        let input = process.stdin.take();
        let output = BufReader::new(process.stdout.take().unwrap());
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut server = Server {
            process,
            input,
            lines,
            next: 0,
        };
        let id = server.request("initialize", json!({ "protocolVersion": "2025-11-25" }));
        let answer = server.response(id);
        assert_eq!(answer["serverInfo"]["name"], "parva", "{answer}");
        server
    }

    fn send(&mut self, message: Value) {
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{message}").unwrap();
        input.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    /// The result of the request `id`. Every line of stdout is a message of the
    /// protocol.
    fn response(&mut self, id: u64) -> Value {
        loop {
            let line = self.lines.recv_timeout(PATIENCE).expect("a response");
            let message: Value = serde_json::from_str(&line).expect("only the protocol on stdout");
            assert_eq!(message["jsonrpc"], "2.0", "{message}");
            if message["id"] == id {
                return message["result"].clone();
            }
        }
    }

    fn start_call(&mut self, tool: &str, arguments: Value) -> u64 {
        self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let id = self.start_call(tool, arguments);
        self.response(id)
    }

    /// The envelope of a call that succeeded.
    fn ok(&mut self, tool: &str, arguments: Value) -> Value {
        let result = self.call(tool, arguments);
        assert_eq!(result["isError"], false, "{tool}: {result}");
        let envelope = result["structuredContent"].clone();
        assert_eq!(envelope["ok"], true, "{envelope}");
        envelope["result"].clone()
    }

    #[cfg(unix)]
    fn cancel(&mut self, id: u64) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id },
        }));
    }

    /// Ends the input and waits for the server to end by itself.
    fn close(mut self) {
        drop(self.input.take());
        let status = self.process.wait().unwrap();
        assert!(status.success(), "{status}");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // A failed test leaves no server behind.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// The result of an in-process command line call, for what the tools must agree
/// with.
fn cli(args: &[&str]) -> Value {
    let mut args = args.to_vec();
    args.extend(["--format", "json"]);
    let out = sandbox(&args);
    assert_eq!(out.code, 0, "{}", out.stdout);
    document(&out)["result"].clone()
}

#[test]
fn a_client_checks_content_runs_twice_and_compares_with_tools_only() {
    let setup = Setup::new("session");
    let mut server = Server::start(&setup);
    let content = json!(["content/base"]);

    let valid = server.ok("validate_content", json!({ "content": content }));
    assert_eq!(valid["valid"], true, "{valid}");

    let run = |server: &mut Server, seed: u64, name: &str| {
        server.ok(
            "run_simulation",
            json!({
                "years": 2, "seed": seed, "content": content,
                "save_out": format!("work:runs/{name}.prvs"),
                "replay_out": format!("runs/{name}.prvr"),
            }),
        )
    };
    let first = run(&mut server, 1, "a");
    let second = run(&mut server, 2, "b");
    assert_eq!(first["files"][0]["path"], "work:runs/a.prvr", "{first}");
    assert_eq!(first["files"][1]["path"], "work:runs/a.prvs", "{first}");
    assert_ne!(first["final_hash"], second["final_hash"]);

    // What the tools say is what the command line says.
    let layer = setup.root.join("content").join("base");
    let by_cli = cli(&[
        "run",
        "--years",
        "2",
        "--seed",
        "1",
        "--content",
        text(&layer),
    ]);
    assert_eq!(first["final_hash"], by_cli["final_hash"]);
    assert_eq!(first["content"], by_cli["content"]);

    let differences = server.ok(
        "diff_states",
        json!({ "a": "work:runs/a.prvs", "b": "work:runs/b.prvs", "limit": 5 }),
    );
    let a = setup.work.join("runs").join("a.prvs");
    let b = setup.work.join("runs").join("b.prvs");
    let by_cli = cli(&["diff", text(&a), text(&b), "--limit", "5"]);
    assert_eq!(differences["changes"], by_cli["changes"]);
    assert!(!differences["changes"].as_array().unwrap().is_empty());

    server.ok(
        "verify_replay",
        json!({ "file": "work:runs/a.prvr", "content": content }),
    );
    server.ok("inspect_state", json!({ "file": "work:runs/a.prvs" }));
    let rows = server.ok(
        "query_state",
        json!({
            "file": "work:runs/a.prvs", "table": "country",
            "where": "country.treasury > -1000000", "limit": 3,
        }),
    );
    assert!(!rows.to_string().is_empty());
    server.ok(
        "explain_state",
        json!({ "file": "work:runs/a.prvs", "expr": "1 + 1" }),
    );
    let capabilities = server.ok("describe", json!({}));
    assert_eq!(capabilities["game"]["id"], "sandbox", "{capabilities}");

    // Two experiments and their comparison.
    setup.experiment("small", 2, 2);
    for out in ["before", "after"] {
        let lab = server.ok(
            "lab_run",
            json!({ "experiment": "small.jsonc", "out": out }),
        );
        assert_eq!(lab["complete"], true, "{lab}");
        assert_eq!(lab["out"], format!("work:{out}"), "{lab}");
    }
    let report = server.ok("lab_report", json!({ "dir": "work:before" }));
    assert_eq!(report["report"], "work:before/report.json", "{report}");
    let compared = server.ok(
        "lab_compare",
        json!({ "a": "work:before", "b": "work:after" }),
    );
    assert_eq!(compared["same_final_hash"], 2, "{compared}");

    // A failure of a command is its envelope, with `isError`.
    std::fs::write(layer.join("broken.jsonc"), "{").unwrap();
    let broken = server.call("validate_content", json!({ "content": content }));
    assert_eq!(broken["isError"], true, "{broken}");
    assert_eq!(broken["structuredContent"]["ok"], false);
    assert_eq!(
        broken["structuredContent"]["error"]["code"],
        "content.invalid"
    );
    // Values that look like flags stay values: no window opens for this one.
    let flag = server.call(
        "run_simulation",
        json!({ "years": 1, "scenario": "--play" }),
    );
    assert_eq!(flag["structuredContent"]["command"], "run", "{flag}");
    assert_eq!(flag["structuredContent"]["ok"], false, "{flag}");
    server.close();
}

#[test]
fn a_path_outside_the_directories_or_through_a_link_is_refused() {
    let setup = Setup::new("refusals");
    let outside = setup.root.parent().unwrap().join("outside");
    copy(&base_layer(), &outside);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, setup.root.join("linked")).unwrap();
    let mut server = Server::start(&setup);

    let mut paths = vec![
        text(&outside).to_owned(),
        "../outside".to_owned(),
        "content/../../outside".to_owned(),
        "work:../outside".to_owned(),
    ];
    if cfg!(unix) {
        paths.push("linked".to_owned());
    }
    for path in paths {
        let result = server.call("validate_content", json!({ "content": [path] }));
        assert_eq!(result["isError"], true, "{path}: {result}");
        assert!(
            result.get("structuredContent").is_none(),
            "{path}: {result}"
        );
    }
    for save in ["../escaped.prvs", "root1:escaped.prvs"] {
        let result = server.call("run_simulation", json!({ "years": 1, "save_out": save }));
        assert_eq!(result["isError"], true, "{save}: {result}");
    }
    assert!(!setup.root.join("escaped.prvs").exists());
    assert!(!setup.work.parent().unwrap().join("escaped.prvs").exists());
    server.close();
}

/// Every process but this one whose command line names `marker`.
#[cfg(target_os = "linux")]
fn processes_with(marker: &str) -> Vec<u32> {
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| pid != std::process::id())
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/cmdline"))
                .is_ok_and(|line| String::from_utf8_lossy(&line).contains(marker))
        })
        .collect()
}

/// Every process but this one whose command line names `marker`.
#[cfg(all(unix, not(target_os = "linux")))]
fn processes_with(marker: &str) -> Vec<u32> {
    let listed = Command::new("ps")
        .args(["-A", "-ww", "-o", "pid=,args="])
        .output()
        .expect("ps runs");
    assert!(listed.status.success());
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter(|line| line.contains(marker))
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .filter(|&pid| pid != std::process::id())
        .collect()
}

#[cfg(unix)]
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..PATIENCE.as_millis() / 10 {
        if done() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("{what}");
}

/// The processes of the commands of `server`, which name its work directory in
/// their `--out`.
#[cfg(unix)]
fn commands(setup: &Setup) -> Vec<u32> {
    processes_with(&format!("--out={}", setup.work.display()))
}

/// Starts an experiment that runs far longer than a test and waits until its
/// process is there and has begun to write.
#[cfg(unix)]
fn start_long_lab(server: &mut Server, setup: &Setup) -> u64 {
    setup.experiment("long", 100, 1_000);
    let id = server.start_call(
        "lab_run",
        json!({ "experiment": "long.jsonc", "out": "long", "jobs": 2 }),
    );
    wait_until("the experiment did not start", || {
        !commands(setup).is_empty() && setup.work.join("long/runs.jsonl").exists()
    });
    id
}

#[cfg(unix)]
#[test]
fn a_cancelled_experiment_leaves_no_process_and_can_be_resumed() {
    let setup = Setup::new("cancel");
    let mut server = Server::start(&setup);
    let id = start_long_lab(&mut server, &setup);
    server.cancel(id);
    // The next call is served once the cancelled one has ended.
    server.ok("describe", json!({}));
    assert_eq!(commands(&setup), Vec::<u32>::new());

    // The server goes on, and the same experiment continues where it stopped.
    let resumed = server.ok(
        "lab_run",
        json!({ "experiment": "long.jsonc", "out": "long", "jobs": 1, "max_seconds": 0 }),
    );
    assert_eq!(resumed["ran"], 1, "{resumed}");
    assert_eq!(resumed["complete"], false, "{resumed}");
    assert_eq!(commands(&setup), Vec::<u32>::new());
    server.close();
}

#[cfg(unix)]
#[test]
fn closing_the_input_ends_the_server_and_its_command() {
    let setup = Setup::new("close");
    let mut server = Server::start(&setup);
    start_long_lab(&mut server, &setup);
    server.close();
    assert_eq!(commands(&setup), Vec::<u32>::new());
}

#[cfg(unix)]
#[test]
fn a_killed_server_takes_its_command_with_it() {
    let setup = Setup::new("killed");
    let mut server = Server::start(&setup);
    start_long_lab(&mut server, &setup);
    // No chance to clean up: the command sees its stdin end.
    server.process.kill().unwrap();
    server.process.wait().unwrap();
    wait_until("the command outlived the server", || {
        commands(&setup).is_empty()
    });
}
