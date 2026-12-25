//! The process of one tool call of `mcp`, and its end.
//!
//! A command the server starts does not outlive the call: it is killed and
//! waited for when the client cancels, when it takes longer than the ceiling and
//! when the server closes. A server that is itself killed can do none of that,
//! so every command is also given [`EXIT_FLAG`] and a pipe on its stdin that
//! only the server holds: the pipe ends when the server does, and the command
//! ends with it.

use std::ffi::OsString;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use parva_host::metrics::Stopwatch;
use parva_mcp::CallContext;

use crate::exit;

/// The hidden flag of a command of a game's binary that ends it with its stdin.
pub(crate) const EXIT_FLAG: &str = "--exit-on-stdin-eof";

/// The most of a command's stdout that is read: the one document it prints.
const MAX_STDOUT_BYTES: usize = 32 << 20;
/// The last bytes of a command's stderr that are kept.
const MAX_STDERR_BYTES: usize = 4 << 10;
/// How long a cancellation is waited for before the command is looked at again.
const POLL: Duration = Duration::from_millis(10);
/// How often a client that asked for progress hears how long a call has taken.
const PROGRESS_EVERY: Duration = Duration::from_secs(1);
/// How long the pipes of a command that ended are waited for.
const DRAIN: Duration = Duration::from_secs(10);

/// How a command ended.
pub(super) enum Finished {
    /// By itself.
    Exited(Exited),
    /// Killed: it took longer than the ceiling.
    TimedOut,
    /// Killed: the client gave the call up.
    Cancelled,
}

/// What a command that ended by itself left.
pub(super) struct Exited {
    pub(super) status: ExitStatus,
    pub(super) stdout: Vec<u8>,
    /// Whether stdout was longer than what is read.
    pub(super) truncated: bool,
    /// The end of its stderr.
    pub(super) stderr: String,
}

/// Kills and waits for the process on every way out, a panic included.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Reads `pipe` to its end on a thread of its own, keeping at most `limit` bytes:
/// the first ones, or the last ones when `tail` says so.
fn drain(
    mut pipe: impl Read + Send + 'static,
    limit: usize,
    tail: bool,
) -> io::Result<Receiver<(Vec<u8>, bool)>> {
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("mcp-pipe".to_owned())
        .spawn(move || {
            let mut kept = Vec::new();
            let mut truncated = false;
            let mut buffer = vec![0u8; 1 << 16];
            loop {
                let read = match pipe.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                let chunk = &buffer[..read];
                if tail {
                    kept.extend_from_slice(chunk);
                    let over = kept.len().saturating_sub(limit);
                    truncated |= over > 0;
                    kept.drain(..over);
                } else {
                    let take = chunk.len().min(limit - kept.len());
                    truncated |= take < chunk.len();
                    kept.extend_from_slice(&chunk[..take]);
                }
            }
            let _ = sender.send((kept, truncated));
        })?;
    Ok(receiver)
}

fn drained(pipe: &Receiver<(Vec<u8>, bool)>) -> io::Result<(Vec<u8>, bool)> {
    pipe.recv_timeout(DRAIN)
        .map_err(|_| io::Error::other("the output of the command did not end"))
}

fn supervise(
    mut command: Command,
    budget: Duration,
    context: &CallContext<'_>,
) -> io::Result<Finished> {
    if context.is_cancelled() {
        return Ok(Finished::Cancelled);
    }
    let clock = Stopwatch::start();
    let mut child = Reaped(command.spawn()?);
    // Held, never written: its end tells the command that the server is gone.
    // Taken out, so that waiting for the child does not close it.
    let _lifeline = child.0.stdin.take();
    let missing = || io::Error::other("a pipe of the command is missing");
    let stdout = drain(
        child.0.stdout.take().ok_or_else(missing)?,
        MAX_STDOUT_BYTES,
        false,
    )?;
    let stderr = drain(
        child.0.stderr.take().ok_or_else(missing)?,
        MAX_STDERR_BYTES,
        true,
    )?;
    let status = loop {
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        if clock.elapsed() >= budget {
            return Ok(Finished::TimedOut);
        }
        if context.wait_for_cancellation(POLL) {
            return Ok(Finished::Cancelled);
        }
    };
    let (stdout, truncated) = drained(&stdout)?;
    let (stderr, _) = drained(&stderr)?;
    Ok(Finished::Exited(Exited {
        status,
        stdout,
        truncated,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    }))
}

/// Runs `program` with `arguments` in `directory` for at most `budget`.
pub(super) fn run(
    program: &Path,
    arguments: &[OsString],
    directory: &Path,
    budget: Duration,
    context: &CallContext<'_>,
) -> io::Result<Finished> {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Every path given is absolute; Windows takes no verbatim path as a
    // working directory.
    if !cfg!(windows) {
        command.current_dir(directory);
    }
    thread::scope(|scope| {
        let (done, ended) = mpsc::channel::<()>();
        // On a thread of its own: a client that does not read blocks the
        // write, and that must not keep the command from being killed.
        thread::Builder::new()
            .name("mcp-progress".to_owned())
            .spawn_scoped(scope, move || {
                let clock = Stopwatch::start();
                while ended.recv_timeout(PROGRESS_EVERY) == Err(RecvTimeoutError::Timeout) {
                    context.report_progress(clock.elapsed().as_secs(), None, Some("running"));
                }
            })?;
        let finished = supervise(command, budget, context);
        drop(done);
        finished
    })
}

/// Ends this process when its stdin does ([`EXIT_FLAG`]).
pub(crate) fn exit_with_stdin() {
    let watch = || {
        let mut stdin = io::stdin().lock();
        let mut buffer = [0u8; 64];
        loop {
            match stdin.read(&mut buffer) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        std::process::exit(i32::from(exit::FAILURE));
    };
    if let Err(error) = thread::Builder::new()
        .name("parent-watch".to_owned())
        .spawn(watch)
    {
        tracing::warn!(%error, "the command does not end with its stdin");
    }
}
