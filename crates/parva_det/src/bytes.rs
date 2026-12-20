//! Canonical little-endian byte writer.
//!
//! State must never be hashed or saved from its in-memory layout (padding,
//! `usize` width and endianness differ between platforms). [`CanonWriter`]
//! defines the canonical form instead:
//!
//! - integers are fixed width, little-endian; there is deliberately no
//!   `usize` writer, lengths are written as `u64` through
//!   [`CanonWriter::write_len`];
//! - `bool` is one byte, `0` or `1`;
//! - [`Fx`] is its raw `i64`;
//! - byte strings and `str` are prefixed with their length as `u64`.
//!
//! The writer is generic over a [`ByteSink`], so the same code can fill a
//! `Vec<u8>` (saves, dumps) or feed a [`crate::StableHasher`] directly
//! (state hashes) without an intermediate buffer.

use alloc::vec::Vec;

use crate::fx::Fx;

/// Destination of canonical bytes.
pub trait ByteSink {
    /// Appends `bytes` to the sink.
    fn write_bytes(&mut self, bytes: &[u8]);
}

impl ByteSink for Vec<u8> {
    fn write_bytes(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }
}

/// Writes values in their canonical byte form. See the [module docs](self).
#[derive(Clone, Debug, Default)]
pub struct CanonWriter<S: ByteSink> {
    sink: S,
}

impl CanonWriter<Vec<u8>> {
    /// Writer that collects bytes in a fresh `Vec<u8>`.
    pub fn new_vec() -> Self {
        CanonWriter { sink: Vec::new() }
    }

    /// Bytes written so far.
    pub fn as_bytes(&self) -> &[u8] {
        &self.sink
    }
}

impl<S: ByteSink> CanonWriter<S> {
    /// Writer that forwards to `sink`.
    pub fn new(sink: S) -> Self {
        CanonWriter { sink }
    }

    /// Returns the sink.
    pub fn into_inner(self) -> S {
        self.sink
    }

    /// Writes one byte.
    pub fn write_u8(&mut self, value: u8) -> &mut Self {
        self.sink.write_bytes(&[value]);
        self
    }

    /// Writes `true` as `1` and `false` as `0`.
    pub fn write_bool(&mut self, value: bool) -> &mut Self {
        self.write_u8(u8::from(value))
    }

    /// Writes a `u16`, little-endian.
    pub fn write_u16(&mut self, value: u16) -> &mut Self {
        self.sink.write_bytes(&value.to_le_bytes());
        self
    }

    /// Writes a `u32`, little-endian.
    pub fn write_u32(&mut self, value: u32) -> &mut Self {
        self.sink.write_bytes(&value.to_le_bytes());
        self
    }

    /// Writes a `u64`, little-endian.
    pub fn write_u64(&mut self, value: u64) -> &mut Self {
        self.sink.write_bytes(&value.to_le_bytes());
        self
    }

    /// Writes an `i32`, little-endian two's complement.
    pub fn write_i32(&mut self, value: i32) -> &mut Self {
        self.sink.write_bytes(&value.to_le_bytes());
        self
    }

    /// Writes an `i64`, little-endian two's complement.
    pub fn write_i64(&mut self, value: i64) -> &mut Self {
        self.sink.write_bytes(&value.to_le_bytes());
        self
    }

    /// Writes an [`Fx`] as its raw `i64`.
    pub fn write_fx(&mut self, value: Fx) -> &mut Self {
        self.write_i64(value.raw())
    }

    /// Writes a length or count as `u64` (never as a platform-width `usize`).
    pub fn write_len(&mut self, len: usize) -> &mut Self {
        // `usize` is at most 64 bits on every supported target, so this is lossless.
        self.write_u64(len as u64)
    }

    /// Writes bytes without a length prefix. Use only for fixed-size fields.
    pub fn write_raw(&mut self, bytes: &[u8]) -> &mut Self {
        self.sink.write_bytes(bytes);
        self
    }

    /// Writes a `u64` length prefix followed by `bytes`.
    pub fn write_bytes_prefixed(&mut self, bytes: &[u8]) -> &mut Self {
        self.write_len(bytes.len());
        self.sink.write_bytes(bytes);
        self
    }

    /// Writes a `u64` length prefix followed by the UTF-8 bytes of `value`.
    pub fn write_str(&mut self, value: &str) -> &mut Self {
        self.write_bytes_prefixed(value.as_bytes())
    }
}
