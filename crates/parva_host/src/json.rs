//! A tiny JSON writer for the files a crash bundle holds.
//!
//! The manifest and the metrics are small, flat and written once, on the way
//! out of a failure; they do not justify a serialisation dependency. Numbers
//! are written as JSON integers; 64-bit hashes and fingerprints are written as
//! hex strings, because a JSON reader that keeps numbers in a double would
//! round them.

use std::fmt::Write as _;

/// Escapes `text` as the contents of a JSON string (without the quotes).
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

/// A string value, quoted and escaped.
pub(crate) fn string(text: &str) -> String {
    format!("\"{}\"", escape(text))
}

/// Lower-case hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// An object written key by key, in the order the keys are added.
#[derive(Debug, Default)]
pub(crate) struct Object {
    fields: Vec<(String, String)>,
}

impl Object {
    pub(crate) fn new() -> Object {
        Object::default()
    }

    /// Adds a field whose value is already JSON.
    pub(crate) fn raw(mut self, key: &str, json: impl Into<String>) -> Object {
        self.fields.push((key.to_owned(), json.into()));
        self
    }

    pub(crate) fn str(self, key: &str, value: &str) -> Object {
        self.raw(key, string(value))
    }

    pub(crate) fn num(self, key: &str, value: u64) -> Object {
        self.raw(key, value.to_string())
    }

    /// A 64-bit value as a 16-digit hex string.
    pub(crate) fn hex64(self, key: &str, value: u64) -> Object {
        self.raw(key, string(&format!("{value:016x}")))
    }

    pub(crate) fn opt_str(self, key: &str, value: Option<&str>) -> Object {
        match value {
            Some(value) => self.str(key, value),
            None => self.raw(key, "null"),
        }
    }

    /// The object as pretty-printed JSON, indented by `depth` levels.
    pub(crate) fn render(&self, depth: usize) -> String {
        if self.fields.is_empty() {
            return "{}".to_owned();
        }
        let inner = "  ".repeat(depth + 1);
        let outer = "  ".repeat(depth);
        let body: Vec<String> = self
            .fields
            .iter()
            .map(|(key, value)| format!("{inner}{}: {value}", string(key)))
            .collect();
        format!("{{\n{}\n{outer}}}", body.join(",\n"))
    }
}

/// An array of already-rendered values, one per line.
pub(crate) fn array(items: &[String], depth: usize) -> String {
    if items.is_empty() {
        return "[]".to_owned();
    }
    let inner = "  ".repeat(depth + 1);
    let outer = "  ".repeat(depth);
    let body: Vec<String> = items.iter().map(|item| format!("{inner}{item}")).collect();
    format!("[\n{}\n{outer}]", body.join(",\n"))
}
