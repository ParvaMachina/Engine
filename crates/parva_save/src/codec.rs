//! Section codecs: raw, zstd (hand-made saves) and lz4 (autosave).
//!
//! Only compression lives here. Decompression exists in exactly one place, the
//! bounded section reader in `container.rs`, so no code can inflate a section
//! without the ceilings (the zip-bomb defence of ADR-018).

use crate::error::SaveError;

/// Compression level used for zstd sections.
pub const ZSTD_LEVEL: i32 = 3;

/// Sections shorter than this are stored raw: compression only adds overhead.
pub const MIN_COMPRESS_LEN: usize = 64;

/// How a section's bytes are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    /// Stored as is.
    Raw,
    /// zstd frame: the default for hand-made saves.
    Zstd,
    /// lz4 block: the fast option for autosaves.
    Lz4,
}

impl Codec {
    /// The byte written in a section table entry.
    pub fn to_byte(self) -> u8 {
        match self {
            Codec::Raw => 0,
            Codec::Zstd => 1,
            Codec::Lz4 => 2,
        }
    }

    /// The codec a section table byte names.
    pub fn from_byte(byte: u8, section: &str) -> Result<Codec, SaveError> {
        match byte {
            0 => Ok(Codec::Raw),
            1 => Ok(Codec::Zstd),
            2 => Ok(Codec::Lz4),
            codec => Err(SaveError::UnknownCodec {
                name: section.to_owned(),
                codec,
            }),
        }
    }

    /// The codec actually used for a section of `len` raw bytes when `self`
    /// was asked for: tiny sections stay raw.
    pub fn for_len(self, len: usize) -> Codec {
        if len < MIN_COMPRESS_LEN {
            Codec::Raw
        } else {
            self
        }
    }
}

/// Compresses `raw` with `codec`.
pub fn compress(codec: Codec, raw: &[u8]) -> Result<Vec<u8>, SaveError> {
    match codec {
        Codec::Raw => Ok(raw.to_vec()),
        Codec::Zstd => Ok(zstd::bulk::compress(raw, ZSTD_LEVEL)?),
        Codec::Lz4 => Ok(lz4_flex::block::compress(raw)),
    }
}
