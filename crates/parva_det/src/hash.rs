//! Platform-independent 64-bit hash.
//!
//! [`StableHasher`] is XXH64 (Yann Collet's xxHash, 64-bit variant), computed
//! with explicit little-endian reads and wrapping arithmetic, so the result is
//! identical on every platform. The algorithm and its default seed (`0`) are
//! part of the replay contract: changing either invalidates recorded hashes.
//!
//! The type deliberately does **not** implement [`core::hash::Hasher`]: that
//! would let `#[derive(Hash)]` types feed platform-dependent bytes (`usize`,
//! native endianness) into it. Feed it through [`crate::CanonWriter`] instead.

use crate::bytes::ByteSink;

const PRIME1: u64 = 0x9E37_79B1_85EB_CA87;
const PRIME2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const PRIME3: u64 = 0x1656_67B1_9E37_79F9;
const PRIME4: u64 = 0x85EB_CA77_C2B2_AE63;
const PRIME5: u64 = 0x27D4_EB2F_1656_67C5;

const STRIPE: usize = 32;

const fn round(acc: u64, input: u64) -> u64 {
    acc.wrapping_add(input.wrapping_mul(PRIME2))
        .rotate_left(31)
        .wrapping_mul(PRIME1)
}

const fn merge_round(acc: u64, value: u64) -> u64 {
    (acc ^ round(0, value))
        .wrapping_mul(PRIME1)
        .wrapping_add(PRIME4)
}

fn read_u64(bytes: &[u8]) -> u64 {
    let mut word = [0u8; 8];
    word.copy_from_slice(&bytes[..8]);
    u64::from_le_bytes(word)
}

fn read_u32(bytes: &[u8]) -> u32 {
    let mut word = [0u8; 4];
    word.copy_from_slice(&bytes[..4]);
    u32::from_le_bytes(word)
}

/// Streaming XXH64. See the [module docs](self).
#[derive(Clone, Debug)]
pub struct StableHasher {
    seed: u64,
    lanes: [u64; 4],
    buffer: [u8; STRIPE],
    buffered: usize,
    total_len: u64,
}

impl Default for StableHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl StableHasher {
    /// Hasher with the canonical seed `0`.
    pub fn new() -> Self {
        Self::with_seed(0)
    }

    /// Hasher with an explicit seed.
    pub fn with_seed(seed: u64) -> Self {
        StableHasher {
            seed,
            lanes: [
                seed.wrapping_add(PRIME1).wrapping_add(PRIME2),
                seed.wrapping_add(PRIME2),
                seed,
                seed.wrapping_sub(PRIME1),
            ],
            buffer: [0; STRIPE],
            buffered: 0,
            total_len: 0,
        }
    }

    fn consume_stripe(&mut self, stripe: &[u8]) {
        for (index, lane) in self.lanes.iter_mut().enumerate() {
            *lane = round(*lane, read_u64(&stripe[index * 8..]));
        }
    }

    /// Feeds bytes into the hash.
    pub fn write(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);

        if self.buffered > 0 {
            let missing = STRIPE - self.buffered;
            if data.len() < missing {
                self.buffer[self.buffered..self.buffered + data.len()].copy_from_slice(data);
                self.buffered += data.len();
                return;
            }
            self.buffer[self.buffered..].copy_from_slice(&data[..missing]);
            let stripe = self.buffer;
            self.consume_stripe(&stripe);
            self.buffered = 0;
            data = &data[missing..];
        }

        while data.len() >= STRIPE {
            let (stripe, rest) = data.split_at(STRIPE);
            self.consume_stripe(stripe);
            data = rest;
        }

        self.buffer[..data.len()].copy_from_slice(data);
        self.buffered = data.len();
    }

    /// Hash of everything written so far. Does not consume or reset the hasher.
    pub fn finish(&self) -> u64 {
        let mut hash = if self.total_len >= STRIPE as u64 {
            let [v1, v2, v3, v4] = self.lanes;
            let mut acc = v1
                .rotate_left(1)
                .wrapping_add(v2.rotate_left(7))
                .wrapping_add(v3.rotate_left(12))
                .wrapping_add(v4.rotate_left(18));
            acc = merge_round(acc, v1);
            acc = merge_round(acc, v2);
            acc = merge_round(acc, v3);
            merge_round(acc, v4)
        } else {
            self.seed.wrapping_add(PRIME5)
        };
        hash = hash.wrapping_add(self.total_len);

        let mut tail = &self.buffer[..self.buffered];
        while tail.len() >= 8 {
            hash ^= round(0, read_u64(tail));
            hash = hash
                .rotate_left(27)
                .wrapping_mul(PRIME1)
                .wrapping_add(PRIME4);
            tail = &tail[8..];
        }
        if tail.len() >= 4 {
            hash ^= u64::from(read_u32(tail)).wrapping_mul(PRIME1);
            hash = hash
                .rotate_left(23)
                .wrapping_mul(PRIME2)
                .wrapping_add(PRIME3);
            tail = &tail[4..];
        }
        for byte in tail {
            hash ^= u64::from(*byte).wrapping_mul(PRIME5);
            hash = hash.rotate_left(11).wrapping_mul(PRIME1);
        }

        hash ^= hash >> 33;
        hash = hash.wrapping_mul(PRIME2);
        hash ^= hash >> 29;
        hash = hash.wrapping_mul(PRIME3);
        hash ^ (hash >> 32)
    }
}

impl ByteSink for StableHasher {
    fn write_bytes(&mut self, bytes: &[u8]) {
        self.write(bytes);
    }
}

/// One-shot hash of `bytes` with the canonical seed.
pub fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hasher = StableHasher::new();
    hasher.write(bytes);
    hasher.finish()
}
