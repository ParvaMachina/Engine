//! Reference vectors for `parva_det`.
//!
//! Every expected value is embedded in this file, so the same test passing on
//! Linux, macOS and Windows is the proof that results are bit-identical across
//! platforms. Vectors marked "published" come from the algorithms' reference
//! implementations; the rest were computed by hand or pinned from the first run.

use parva_det::{
    CanonWriter, Fx, StableHasher, hash_bytes, rng_u64, splitmix64_at, weighted_index,
};

fn fx(raw: i64) -> Fx {
    Fx::from_raw(raw)
}

#[test]
fn fx_arithmetic_vectors() {
    // (lhs, rhs, add, sub, mul, div), all raw values.
    let cases: &[(i64, i64, i64, i64, i64, i64)] = &[
        // 1.5 and 2.5
        (15_000, 25_000, 40_000, -10_000, 37_500, 6_000),
        // 0.0001 * 0.0001 truncates to zero
        (1, 1, 2, 0, 0, 10_000),
        // -0.0003 * 0.5 = -0.00015 truncates toward zero to -0.0001
        (-3, 5_000, 4_997, -5_003, -1, -6),
        // 7 / 2
        (70_000, 20_000, 90_000, 50_000, 140_000, 35_000),
        // 1 / 3 and 2 / 3 truncate toward zero
        (10_000, 30_000, 40_000, -20_000, 30_000, 3_333),
        (20_000, 30_000, 50_000, -10_000, 60_000, 6_666),
        (-10_000, 30_000, 20_000, -40_000, -30_000, -3_333),
    ];
    for &(lhs, rhs, add, sub, mul, div) in cases {
        let (a, b) = (fx(lhs), fx(rhs));
        assert_eq!((a + b).raw(), add, "{lhs} + {rhs}");
        assert_eq!((a - b).raw(), sub, "{lhs} - {rhs}");
        assert_eq!((a * b).raw(), mul, "{lhs} * {rhs}");
        assert_eq!((a / b).raw(), div, "{lhs} / {rhs}");
    }
}

#[test]
fn fx_saturation_vectors() {
    let two = Fx::from_int(2);
    assert_eq!(Fx::MAX + Fx::ONE, Fx::MAX);
    assert_eq!(Fx::MIN - Fx::ONE, Fx::MIN);
    assert_eq!(Fx::MAX * two, Fx::MAX);
    assert_eq!(Fx::MIN * two, Fx::MIN);
    assert_eq!(Fx::MIN * Fx::from_int(-1), Fx::MAX);
    assert_eq!(-Fx::MIN, Fx::MAX);
    assert_eq!(Fx::MIN.saturating_abs(), Fx::MAX);
    assert_eq!(Fx::from_int(i64::MAX), Fx::MAX);
    assert_eq!(Fx::from_int(i64::MIN), Fx::MIN);
    assert_eq!(Fx::MAX.saturating_mul_int(2), Fx::MAX);
    assert_eq!(Fx::MIN.saturating_div_int(-1), Fx::MAX);
}

#[test]
fn fx_division_by_zero_saturates_by_sign() {
    assert_eq!(Fx::ONE / Fx::ZERO, Fx::MAX);
    assert_eq!(-Fx::ONE / Fx::ZERO, Fx::MIN);
    assert_eq!(Fx::ZERO / Fx::ZERO, Fx::ZERO);
    assert_eq!(Fx::ONE.saturating_div_int(0), Fx::MAX);
    assert_eq!(Fx::from_ratio(-1, 0), Fx::MIN);
}

#[test]
fn fx_conversion_vectors() {
    assert_eq!(Fx::from_ratio(1, 3).raw(), 3_333);
    assert_eq!(Fx::from_ratio(-7, 2).raw(), -35_000);
    assert_eq!(Fx::from_ratio(5, 100).raw(), 500);
    assert_eq!(fx(25_000).to_int(), 2);
    assert_eq!(fx(-25_000).to_int(), -2);
    assert_eq!(fx(-19_999).to_int(), -1);
    assert_eq!(Fx::ONE.raw(), 10_000);
    assert_eq!(Fx::from_int(3).saturating_div_int(2).raw(), 15_000);
}

#[test]
fn fx_display_vectors() {
    let cases: &[(i64, &str)] = &[
        (0, "0"),
        (500, "0.05"),
        (-1, "-0.0001"),
        (30_000, "3"),
        (123_401, "12.3401"),
        (-123_400, "-12.34"),
        (i64::MAX, "922337203685477.5807"),
        (i64::MIN, "-922337203685477.5808"),
    ];
    for &(raw, text) in cases {
        assert_eq!(fx(raw).to_string(), text);
    }
}

#[test]
fn splitmix64_published_vectors() {
    // Seed 0, reference implementation (Vigna).
    let seed0: [u64; 4] = [
        0xE220_A839_7B1D_CDAF,
        0x6E78_9E6A_A1B9_65F4,
        0x06C4_5D18_8009_454F,
        0xF88B_B8A8_724C_81EC,
    ];
    for (index, expected) in seed0.iter().enumerate() {
        assert_eq!(
            splitmix64_at(0, index as u64),
            *expected,
            "seed 0 index {index}"
        );
    }
    // Seed 1234567 (vectors shipped with rand_xoshiro).
    let seed1234567: [u64; 5] = [
        6_457_827_717_110_365_317,
        3_203_168_211_198_807_973,
        9_817_491_932_198_370_423,
        4_593_380_528_125_082_431,
        16_408_922_859_458_223_821,
    ];
    for (index, expected) in seed1234567.iter().enumerate() {
        assert_eq!(
            splitmix64_at(1_234_567, index as u64),
            *expected,
            "seed 1234567 index {index}"
        );
    }
}

#[test]
fn rng_vectors() {
    // (seed, stream, counter, expected); pinned from the first run.
    let cases: &[(u64, u64, u64, u64)] = &[
        (0, 0, 0, 0x520D_C3B6_7854_6BD0),
        (0, 0, 1, 0x62C2_E2E7_D249_6A55),
        (1, 0, 0, 0xF0BC_01F9_2545_3D50),
        (0, 1, 0, 0xBD27_FC8B_04D9_0613),
        (42, 7, 0, 0x4D59_AD0A_98D2_F95C),
        (42, 7, 1, 0x1FCF_7DE7_6B8B_D39F),
        (u64::MAX, u64::MAX, u64::MAX, 0xE894_D03A_34F3_E154),
    ];
    for &(seed, stream, counter, expected) in cases {
        assert_eq!(
            rng_u64(seed, stream, counter),
            expected,
            "rng_u64({seed}, {stream}, {counter})"
        );
    }
}

#[test]
fn weighted_index_vectors() {
    // (seed, stream, counter, weights, expected index). The draw underneath is one of
    // the `rng_vectors` values, reduced by hand: with total weight `T` the pick is the
    // first index whose running total exceeds `draw % T` (no rejection happens for
    // these draws, which sit far below the rejection limit).
    // 0x520DC3B678546BD0 % 6 = 4, 0x62C2E2E7D2496A55 % 6 = 5, 0xF0BC01F925453D50 % 6 = 4,
    // 0x4D59AD0A98D2F95C % 6 = 2, 0x1FCF7DE76B8BD39F % 6 = 1.
    let three: &[u64] = &[1, 2, 3];
    let cases: &[(u64, u64, u64, usize)] = &[
        (0, 0, 0, 2),
        (0, 0, 1, 2),
        (1, 0, 0, 2),
        (42, 7, 0, 1),
        (42, 7, 1, 1),
    ];
    for &(seed, stream, counter, expected) in cases {
        assert_eq!(
            weighted_index(seed, stream, counter, three),
            Some(expected),
            "weighted_index({seed}, {stream}, {counter}, [1, 2, 3])"
        );
    }
    // Zero weights are skipped: the same draws reduced modulo 10 land on 3, 1, 1, 1, 3.
    let gaps: &[u64] = &[0, 5, 0, 5];
    let cases: &[(u64, u64, u64, usize)] = &[
        (0, 0, 0, 3),
        (0, 0, 1, 1),
        (1, 0, 0, 1),
        (42, 7, 0, 1),
        (42, 7, 1, 3),
    ];
    for &(seed, stream, counter, expected) in cases {
        assert_eq!(
            weighted_index(seed, stream, counter, gaps),
            Some(expected),
            "weighted_index({seed}, {stream}, {counter}, [0, 5, 0, 5])"
        );
    }
}

#[test]
fn weighted_index_edge_cases_and_replay() {
    assert_eq!(weighted_index(1, 2, 3, &[]), None);
    assert_eq!(weighted_index(1, 2, 3, &[0, 0, 0]), None);
    assert_eq!(weighted_index(1, 2, 3, &[7]), Some(0));
    // A weight of `u64::MAX` next to another one does not overflow the total.
    let huge = [u64::MAX, u64::MAX, 1];
    for counter in 0..64 {
        let pick = weighted_index(9, 9, counter, &huge).unwrap();
        assert!(pick < 3);
        assert_eq!(weighted_index(9, 9, counter, &huge), Some(pick));
    }
    // Rebuilding the draw from its coordinates replays the pick; the stream form
    // consumes one draw for a 64-bit total and takes the same value.
    let weights = [3, 1, 4, 1, 5, 9, 2, 6];
    let mut stream = parva_det::RngStream::new(5, 6, 7, 8, 9);
    for _ in 0..200 {
        let before = stream;
        let pick = stream.next_weighted(&weights).unwrap();
        let mut replay = before;
        assert_eq!(replay.next_weighted(&weights), Some(pick));
        assert!(pick < weights.len());
    }
    // Frequencies follow the weights (loose bounds, fixed seed: not flaky).
    let weights = [1, 3];
    let mut counts = [0u32; 2];
    for counter in 0..4_000 {
        counts[weighted_index(11, 12, counter, &weights).unwrap()] += 1;
    }
    assert!((800..=1_200).contains(&counts[0]), "{counts:?}");
    assert!((2_800..=3_200).contains(&counts[1]), "{counts:?}");
}

#[test]
fn wide_bounds_draw_two_words_and_stay_below_the_bound() {
    let mut stream = parva_det::RngStream::new(3, 3, 3, 3, 3);
    let bound = (u128::from(u64::MAX) << 8) + 12_345;
    for _ in 0..200 {
        assert!(stream.next_below_wide(bound) < bound);
    }
    assert_eq!(stream.next_below_wide(0), 0);
    // A bound that fits 64 bits is exactly `next_below`.
    let mut narrow = parva_det::RngStream::new(3, 3, 3, 3, 4);
    let mut wide = narrow;
    for _ in 0..50 {
        assert_eq!(
            u128::from(narrow.next_below(1_000)),
            wide.next_below_wide(1_000)
        );
    }
}

#[test]
fn rng_streams_are_asymmetric_and_distinct() {
    assert_ne!(rng_u64(1, 2, 0), rng_u64(2, 1, 0));
    assert_ne!(rng_u64(1, 2, 0), rng_u64(1, 2, 1));
    assert_ne!(rng_u64(1, 2, 0), rng_u64(1, 3, 0));
    assert_eq!(rng_u64(9, 9, 9), rng_u64(9, 9, 9));
}

#[test]
fn xxh64_published_vectors() {
    assert_eq!(hash_bytes(b""), 0xEF46_DB37_51D8_E999);
    assert_eq!(hash_bytes(b"a"), 0xD24E_C4F1_A98C_6E5B);
    assert_eq!(hash_bytes(b"abc"), 0x44BC_2CF5_AD77_0999);
    // 39 bytes: crosses the 32-byte stripe boundary and has a tail.
    assert_eq!(
        hash_bytes(b"Nobody inspects the spammish repetition"),
        0xFBCE_A83C_8A37_8BF1
    );
}

#[test]
fn streaming_matches_one_shot_for_any_chunking() {
    let mut data = [0u8; 200];
    for (index, byte) in data.iter_mut().enumerate() {
        *byte = (index as u8).wrapping_mul(31).wrapping_add(7);
    }
    for len in 0..=data.len() {
        let expected = hash_bytes(&data[..len]);
        for chunk in [1usize, 3, 7, 31, 32, 33, 64] {
            let mut hasher = StableHasher::new();
            for piece in data[..len].chunks(chunk) {
                hasher.write(piece);
            }
            assert_eq!(hasher.finish(), expected, "len {len}, chunk {chunk}");
        }
    }
}

#[test]
fn finish_does_not_consume_the_hasher() {
    let mut hasher = StableHasher::new();
    hasher.write(b"abc");
    let first = hasher.finish();
    assert_eq!(hasher.finish(), first);
    hasher.write(b"d");
    assert_ne!(hasher.finish(), first);
}

#[test]
fn canonical_bytes_vectors() {
    let mut writer = CanonWriter::new_vec();
    writer
        .write_u8(0xAB)
        .write_bool(true)
        .write_bool(false)
        .write_u16(0x0102)
        .write_u32(0x0304_0506)
        .write_u64(0x0708_090A_0B0C_0D0E)
        .write_i32(-2)
        .write_i64(-3)
        .write_fx(Fx::from_raw(500))
        .write_len(3)
        .write_str("hi")
        .write_bytes_prefixed(&[9, 8])
        .write_raw(&[0xFF]);
    let expected: &[u8] = &[
        0xAB, 1, 0, // u8, bool, bool
        0x02, 0x01, // u16
        0x06, 0x05, 0x04, 0x03, // u32
        0x0E, 0x0D, 0x0C, 0x0B, 0x0A, 0x09, 0x08, 0x07, // u64
        0xFE, 0xFF, 0xFF, 0xFF, // i32 -2
        0xFD, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, // i64 -3
        0xF4, 0x01, 0, 0, 0, 0, 0, 0, // Fx 500
        3, 0, 0, 0, 0, 0, 0, 0, // len 3
        2, 0, 0, 0, 0, 0, 0, 0, b'h', b'i', // str "hi"
        2, 0, 0, 0, 0, 0, 0, 0, 9, 8,    // prefixed bytes
        0xFF, // raw
    ];
    assert_eq!(writer.as_bytes(), expected);
}

#[test]
fn canon_writer_feeds_hasher_directly() {
    let mut via_vec = CanonWriter::new_vec();
    via_vec.write_u64(7).write_fx(Fx::ONE).write_str("province");
    let expected = hash_bytes(via_vec.as_bytes());

    let mut via_hasher = CanonWriter::new(StableHasher::new());
    via_hasher
        .write_u64(7)
        .write_fx(Fx::ONE)
        .write_str("province");
    assert_eq!(via_hasher.into_inner().finish(), expected);
}

/// Folds a deterministic workload (RNG draws pushed through `Fx` arithmetic)
/// into a single hash. It exercises all four building blocks together; the
/// printed value is what the CI log shows for each operating system.
#[test]
fn cross_platform_checksum() {
    let mut writer = CanonWriter::new(StableHasher::new());
    let mut acc = Fx::ONE;
    for counter in 0..1_000u64 {
        let draw = rng_u64(2026, 12, counter);
        // Map the draw onto (-50.0000, 50.0000) in raw units.
        let sample = Fx::from_raw((draw % 1_000_000) as i64 - 500_000);
        acc = (acc + sample) * Fx::from_ratio(99, 100) - sample / Fx::from_int(3);
        writer.write_u64(draw).write_fx(acc);
    }
    let checksum = writer.into_inner().finish();
    println!("parva_det cross-platform checksum: {checksum:#018x}");
    assert_eq!(checksum, 0x1934_31EC_C607_17CE);
}

#[test]
fn isqrt_vectors() {
    use parva_det::{isqrt_u64, isqrt_u128};
    let cases: &[(u64, u64)] = &[
        (0, 0),
        (1, 1),
        (2, 1),
        (3, 1),
        (4, 2),
        (15, 3),
        (16, 4),
        (99, 9),
        (100, 10),
        (1_000_000, 1_000),
        (999_999_999_999, 999_999),
        (u64::MAX, 4_294_967_295),
        (4_294_967_295 * 4_294_967_295, 4_294_967_295),
        (4_294_967_295 * 4_294_967_295 - 1, 4_294_967_294),
    ];
    for &(value, root) in cases {
        assert_eq!(isqrt_u64(value), root, "isqrt_u64({value})");
        assert_eq!(isqrt_u128(u128::from(value)), u128::from(root));
    }
    assert_eq!(isqrt_u128(u128::MAX), u128::from(u64::MAX));
    // `r * r <= n < (r + 1)^2` over a spread of wide inputs.
    for counter in 0..2_000u64 {
        let wide = (u128::from(rng_u64(5, 5, counter)) << 64) | u128::from(rng_u64(5, 6, counter));
        for n in [
            wide,
            wide >> (counter % 128),
            u128::from(rng_u64(5, 7, counter)),
        ] {
            let root = isqrt_u128(n);
            assert!(root * root <= n, "isqrt_u128({n}) too large");
            assert!(
                root == u128::from(u64::MAX) || (root + 1) * (root + 1) > n,
                "isqrt_u128({n}) too small"
            );
        }
    }
}

#[test]
fn fx_sqrt_vectors() {
    // (raw input, raw output): sqrt truncates toward zero.
    let cases: &[(i64, i64)] = &[
        (0, 0),
        (10_000, 10_000), // sqrt(1) = 1
        (40_000, 20_000), // sqrt(4) = 2
        (20_000, 14_142), // sqrt(2) = 1.41421356...
        (1, 100),         // sqrt(0.0001) = 0.01
        (25_000, 15_811), // sqrt(2.5) = 1.58113883...
        (-10_000, 0),     // negative -> 0
        (i64::MIN, 0),
        (i64::MAX, 303_700_049_997), // sqrt(9.22e14) = 3.037e7
    ];
    for &(raw, expected) in cases {
        assert_eq!(Fx::from_raw(raw).sqrt().raw(), expected, "sqrt(raw {raw})");
    }
}

#[test]
fn rng_stream_key_vectors() {
    use parva_det::{RngStream, stream_for};
    // Pinned from the first run.
    // (seed, tick, system, entity, purpose, first three draws)
    type StreamCase = (u64, u64, u32, u64, u32, [u64; 3]);
    let cases: &[StreamCase] = &[
        (
            0,
            0,
            0,
            0,
            0,
            [
                15_219_585_022_479_089_558,
                6_250_327_917_798_536_351,
                4_180_816_278_910_139_248,
            ],
        ),
        (
            2026,
            365,
            4,
            77,
            1,
            [
                14_551_353_654_142_251_842,
                18_017_775_738_423_996_554,
                6_958_363_833_490_843_244,
            ],
        ),
        (
            u64::MAX,
            u64::MAX,
            u32::MAX,
            u64::MAX,
            u32::MAX,
            [
                6_052_504_223_862_808_826,
                498_760_847_640_629_666,
                15_005_855_942_915_828_587,
            ],
        ),
    ];
    for &(seed, tick, system, entity, purpose, expected) in cases {
        let mut stream = RngStream::new(seed, tick, system, entity, purpose);
        let got = [stream.next_u64(), stream.next_u64(), stream.next_u64()];
        assert_eq!(
            got, expected,
            "stream ({seed}, {tick}, {system}, {entity}, {purpose})"
        );
    }
    // Every coordinate matters, and the order of coordinates matters.
    let base = stream_for(10, 2, 3, 4);
    assert_ne!(base, stream_for(11, 2, 3, 4));
    assert_ne!(base, stream_for(10, 3, 3, 4));
    assert_ne!(base, stream_for(10, 2, 4, 4));
    assert_ne!(base, stream_for(10, 2, 3, 5));
    assert_ne!(stream_for(1, 2, 3, 4), stream_for(2, 1, 3, 4));
    assert_eq!(base, stream_for(10, 2, 3, 4));
}

#[test]
fn rng_stream_helpers() {
    use parva_det::RngStream;
    let mut stream = RngStream::new(7, 1, 2, 3, 4);
    assert_eq!(stream.counter(), 0);
    assert_eq!(stream.next_below(0), 0);
    assert_eq!(stream.counter(), 0);
    for _ in 0..1_000 {
        assert!(stream.next_below(6) < 6);
        assert!(stream.next_unit() < Fx::ONE);
    }
    assert!(!stream.chance(1, 0));
    assert!(stream.chance(5, 5));
    assert!(!stream.chance(0, 5));
    // Rebuilding the stream from its key replays the same draws.
    let mut a = RngStream::new(7, 1, 2, 3, 4);
    let mut b = RngStream::new(7, 1, 2, 3, 4);
    for _ in 0..16 {
        assert_eq!(a.next_below(1_000), b.next_below(1_000));
    }
}

#[test]
fn sorted_collections() {
    use parva_det::{SortedMap, SortedVec};
    let mut set = SortedVec::from_unsorted(vec![5, 1, 3, 1, 5]);
    assert_eq!(set.as_slice(), &[1, 3, 5]);
    assert!(set.insert(2));
    assert!(!set.insert(2));
    assert_eq!(set.as_slice(), &[1, 2, 3, 5]);
    assert!(set.remove(&3));
    assert!(!set.remove(&3));
    assert!(set.contains(&5) && !set.contains(&3));
    assert_eq!(set.len(), 3);

    let mut map = SortedMap::new();
    assert_eq!(map.insert(30, "c"), None);
    assert_eq!(map.insert(10, "a"), None);
    assert_eq!(map.insert(20, "b"), None);
    assert_eq!(map.insert(20, "B"), Some("b"));
    assert_eq!(map.keys().copied().collect::<Vec<_>>(), [10, 20, 30]);
    assert_eq!(map.get(&20), Some(&"B"));
    *map.get_mut(&10).unwrap() = "A";
    assert_eq!(map.values().copied().collect::<Vec<_>>(), ["A", "B", "c"]);
    assert_eq!(map.remove(&30), Some("c"));
    assert_eq!(map.len(), 2);
}
