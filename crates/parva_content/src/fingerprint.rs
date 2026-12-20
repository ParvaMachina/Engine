//! Content fingerprints.
//!
//! A [`Fingerprint`] is 32 bytes built from canonical bytes
//! ([`CanonWriter`]) hashed by four independent [`StableHasher`] lanes. It is a
//! *compatibility identity*, not a security primitive: it detects accidental
//! change (a save made against other content, a replay run on a modified pack,
//! a stale build cache), and is stable across platforms and releases.
//!
//! Two fingerprints exist for one build:
//!
//! - the **content fingerprint** ([`ContentDb::fingerprint`](crate::ContentDb::fingerprint))
//!   covers the merged definitions: kinds, ids, aliases and data. It is what saves
//!   and replays record. Comments, formatting and file layout do not change it;
//!   any change of a definition's value does.
//! - the **source fingerprint** covers the raw files of every layer (names, paths
//!   and bytes). It addresses the build cache, because anything in the text,
//!   comments included, may matter to a parse.

use std::fmt;

use parva_det::{ByteSink, CanonWriter, StableHasher};
use serde_json::Value;

/// A 32-byte content identity.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    /// The all-zero fingerprint, for "no content".
    pub const ZERO: Fingerprint = Fingerprint([0; 32]);

    /// Wraps raw bytes (for example read back from a save header).
    pub fn from_bytes(bytes: [u8; 32]) -> Fingerprint {
        Fingerprint(bytes)
    }

    /// The raw bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Lowercase hexadecimal, 64 characters.
    pub fn to_hex(&self) -> String {
        let mut out = String::with_capacity(64);
        for byte in self.0 {
            out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
            out.push(char::from_digit(u32::from(byte & 0xf), 16).unwrap_or('0'));
        }
        out
    }

    /// Parses [`to_hex`](Fingerprint::to_hex) output.
    pub fn from_hex(text: &str) -> Option<Fingerprint> {
        if text.len() != 64 || !text.is_ascii() {
            return None;
        }
        let mut bytes = [0u8; 32];
        for (index, pair) in text.as_bytes().chunks(2).enumerate() {
            let high = char::from(pair[0]).to_digit(16)?;
            let low = char::from(pair[1]).to_digit(16)?;
            bytes[index] = u8::try_from(high * 16 + low).ok()?;
        }
        Some(Fingerprint(bytes))
    }

    /// The fingerprint of raw bytes.
    pub fn of_bytes(bytes: &[u8]) -> Fingerprint {
        let mut hasher = FingerprintHasher::new("parva.content.bytes.v1");
        hasher.writer().write_bytes_prefixed(bytes);
        hasher.finish()
    }

    /// One fingerprint standing for all of `parts`, in order.
    pub fn combine(domain: &str, parts: &[Fingerprint]) -> Fingerprint {
        let mut hasher = FingerprintHasher::new(domain);
        hasher.writer().write_len(parts.len());
        for part in parts {
            hasher.writer().write_raw(&part.0);
        }
        hasher.finish()
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({})", self.to_hex())
    }
}

/// Four hashers fed the same bytes; their results make up the 32 bytes.
pub(crate) struct Lanes([StableHasher; 4]);

const LANE_SEEDS: [u64; 4] = [
    0x5041_5256_4101_0001,
    0x4d41_4348_494e_0002,
    0x434f_4e54_454e_0003,
    0x4649_4e47_4552_0004,
];

impl ByteSink for Lanes {
    fn write_bytes(&mut self, bytes: &[u8]) {
        for lane in &mut self.0 {
            lane.write(bytes);
        }
    }
}

/// Builds a [`Fingerprint`] from canonical bytes.
pub(crate) struct FingerprintHasher {
    writer: CanonWriter<Lanes>,
}

impl FingerprintHasher {
    /// Starts a fingerprint; `domain` separates unrelated uses.
    pub(crate) fn new(domain: &str) -> FingerprintHasher {
        let lanes = Lanes(LANE_SEEDS.map(StableHasher::with_seed));
        let mut hasher = FingerprintHasher {
            writer: CanonWriter::new(lanes),
        };
        hasher.writer.write_str(domain);
        hasher
    }

    pub(crate) fn writer(&mut self) -> &mut CanonWriter<Lanes> {
        &mut self.writer
    }

    pub(crate) fn finish(self) -> Fingerprint {
        let lanes = self.writer.into_inner();
        let mut bytes = [0u8; 32];
        for (index, lane) in lanes.0.iter().enumerate() {
            bytes[index * 8..index * 8 + 8].copy_from_slice(&lane.finish().to_le_bytes());
        }
        Fingerprint(bytes)
    }
}

/// Writes a JSON value in a canonical form: type tags, length prefixes, object
/// keys sorted, numbers as their JSON text.
pub(crate) fn write_json<S: ByteSink>(writer: &mut CanonWriter<S>, value: &Value) {
    match value {
        Value::Null => {
            writer.write_u8(0);
        }
        Value::Bool(false) => {
            writer.write_u8(1);
        }
        Value::Bool(true) => {
            writer.write_u8(2);
        }
        Value::Number(number) => {
            writer.write_u8(3).write_str(&number.to_string());
        }
        Value::String(text) => {
            writer.write_u8(4).write_str(text);
        }
        Value::Array(items) => {
            writer.write_u8(5).write_len(items.len());
            for item in items {
                write_json(writer, item);
            }
        }
        Value::Object(map) => {
            writer.write_u8(6).write_len(map.len());
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            for (key, item) in entries {
                writer.write_str(key);
                write_json(writer, item);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips() {
        let fingerprint = Fingerprint::of_bytes(b"abc");
        assert_eq!(
            Fingerprint::from_hex(&fingerprint.to_hex()),
            Some(fingerprint)
        );
        assert_eq!(Fingerprint::from_hex("zz"), None);
    }

    #[test]
    fn bytes_matter_and_lanes_differ() {
        let a = Fingerprint::of_bytes(b"abc");
        let b = Fingerprint::of_bytes(b"abd");
        assert_ne!(a, b);
        assert_ne!(a.as_bytes()[..8], a.as_bytes()[8..16]);
    }

    #[test]
    fn json_key_order_does_not_matter() {
        let hash = |value: &Value| {
            let mut hasher = FingerprintHasher::new("t");
            write_json(hasher.writer(), value);
            hasher.finish()
        };
        let a: Value = serde_json::from_str(r#"{"a":1,"b":[true,null]}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"b":[true,null],"a":1}"#).unwrap();
        let c: Value = serde_json::from_str(r#"{"b":[true,null],"a":2}"#).unwrap();
        assert_eq!(hash(&a), hash(&b));
        assert_ne!(hash(&a), hash(&c));
    }
}
