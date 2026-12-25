//! The stdio framing: one message per line in, one message per line out.

use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::Value;

/// One read of the input.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Line {
    /// A line without its newline.
    Message(Vec<u8>),
    /// A line longer than the limit. It was consumed and thrown away.
    TooLong,
    /// The input is closed.
    End,
}

/// Reads one line, never holding more than `limit` bytes of it.
pub(crate) fn read_line(input: &mut impl BufRead, limit: usize) -> io::Result<Line> {
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let buffer = match input.fill_buf() {
            Ok(buffer) => buffer,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if buffer.is_empty() {
            return Ok(match (too_long, line.is_empty()) {
                (true, _) => Line::TooLong,
                (false, true) => Line::End,
                (false, false) => Line::Message(line),
            });
        }

        let newline = buffer.iter().position(|&byte| byte == b'\n');
        let part = &buffer[..newline.unwrap_or(buffer.len())];
        if too_long || part.len() > limit - line.len() {
            too_long = true;
            line = Vec::new();
        } else {
            line.extend_from_slice(part);
        }
        let consumed = part.len() + usize::from(newline.is_some());
        input.consume(consumed);

        if newline.is_some() {
            return Ok(if too_long {
                Line::TooLong
            } else {
                Line::Message(line)
            });
        }
    }
}

/// Locks a mutex whether or not a thread panicked while it held it: the guarded data of this
/// crate is valid after every statement.
pub(crate) fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The part of the [`Outbox`] a running call needs, without the lifetime of the writer.
pub(crate) trait Notify: Sync {
    /// Writes one message, unless `suppressed` says not to, and returns whether the output
    /// still works.
    fn notify(&self, message: &Value, suppressed: &dyn Fn() -> bool) -> bool;
}

impl Notify for Outbox<'_> {
    fn notify(&self, message: &Value, suppressed: &dyn Fn() -> bool) -> bool {
        self.send_unless(message, suppressed);
        !self.failed()
    }
}

struct Sink<'a> {
    writer: Box<dyn Write + Send + 'a>,
    error: Option<io::Error>,
}

/// The output, shared by the reading and the working thread. After the first failed write
/// nothing more is written and the error is kept.
pub(crate) struct Outbox<'a> {
    sink: Mutex<Sink<'a>>,
    /// Kept apart from the sink: a write can block for as long as the client does not read, and
    /// asking whether the output works must not wait for that.
    broken: AtomicBool,
}

impl<'a> Outbox<'a> {
    pub(crate) fn new(writer: impl Write + Send + 'a) -> Self {
        Self {
            sink: Mutex::new(Sink {
                writer: Box::new(writer),
                error: None,
            }),
            broken: AtomicBool::new(false),
        }
    }

    /// Writes one message, unless `suppressed` says not to. It is asked while the output is
    /// held, so nothing can be written between its answer and the message.
    pub(crate) fn send_unless(&self, message: &Value, suppressed: impl FnOnce() -> bool) {
        let mut sink = lock(&self.sink);
        if sink.error.is_some() || suppressed() {
            return;
        }
        // Compact JSON has no newline of its own: the ones in strings are escaped.
        let mut bytes = message.to_string().into_bytes();
        bytes.push(b'\n');
        let written = sink
            .writer
            .write_all(&bytes)
            .and_then(|()| sink.writer.flush());
        if let Err(error) = written {
            tracing::warn!(%error, "writing to the MCP client failed");
            sink.error = Some(error);
            self.broken.store(true, Ordering::Release);
        }
    }

    pub(crate) fn send(&self, message: &Value) {
        self.send_unless(message, || false);
    }

    pub(crate) fn failed(&self) -> bool {
        self.broken.load(Ordering::Acquire)
    }

    pub(crate) fn into_result(self) -> io::Result<()> {
        let sink = self
            .sink
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        sink.error.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufReader;

    use super::{Line, read_line};

    fn lines(input: &[u8], limit: usize, buffer: usize) -> Vec<Line> {
        let mut reader = BufReader::with_capacity(buffer, input);
        let mut lines = Vec::new();
        loop {
            match read_line(&mut reader, limit).expect("reading a slice cannot fail") {
                Line::End => return lines,
                line => lines.push(line),
            }
        }
    }

    fn message(text: &str) -> Line {
        Line::Message(text.as_bytes().to_vec())
    }

    #[test]
    fn a_long_line_is_dropped_and_the_next_one_is_read() {
        for buffer in [1, 3, 64] {
            assert_eq!(
                lines(b"abcd\nabcde\nxy\n\nlast", 4, buffer),
                [
                    message("abcd"),
                    Line::TooLong,
                    message("xy"),
                    message(""),
                    message("last"),
                ],
            );
        }
    }

    #[test]
    fn a_long_line_without_a_newline_ends_the_input() {
        assert_eq!(lines(b"abcdefgh", 4, 3), [Line::TooLong]);
    }
}
