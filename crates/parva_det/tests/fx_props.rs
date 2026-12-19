//! Property tests for `Fx` arithmetic against an `i128` reference model.

use parva_det::Fx;
use proptest::prelude::*;

const SCALE: i128 = 10_000;

fn clamp(value: i128) -> i64 {
    value.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

fn any_fx() -> impl Strategy<Value = Fx> {
    prop_oneof![
        // Full range, including the extremes.
        any::<i64>().prop_map(Fx::from_raw),
        // Small magnitudes where truncation matters.
        (-100_000i64..=100_000).prop_map(Fx::from_raw),
        Just(Fx::MAX),
        Just(Fx::MIN),
        Just(Fx::ZERO),
    ]
}

proptest! {
    #[test]
    fn add_matches_reference(a in any_fx(), b in any_fx()) {
        let expected = clamp(i128::from(a.raw()) + i128::from(b.raw()));
        prop_assert_eq!((a + b).raw(), expected);
    }

    #[test]
    fn sub_matches_reference(a in any_fx(), b in any_fx()) {
        let expected = clamp(i128::from(a.raw()) - i128::from(b.raw()));
        prop_assert_eq!((a - b).raw(), expected);
    }

    #[test]
    fn mul_matches_reference(a in any_fx(), b in any_fx()) {
        let expected = clamp(i128::from(a.raw()) * i128::from(b.raw()) / SCALE);
        prop_assert_eq!((a * b).raw(), expected);
    }

    #[test]
    fn div_matches_reference(a in any_fx(), b in any_fx()) {
        prop_assume!(b != Fx::ZERO);
        let expected = clamp(i128::from(a.raw()) * SCALE / i128::from(b.raw()));
        prop_assert_eq!((a / b).raw(), expected);
    }

    #[test]
    fn add_and_mul_commute(a in any_fx(), b in any_fx()) {
        prop_assert_eq!(a + b, b + a);
        prop_assert_eq!(a * b, b * a);
    }

    #[test]
    fn identities(a in any_fx()) {
        prop_assert_eq!(a + Fx::ZERO, a);
        prop_assert_eq!(a - Fx::ZERO, a);
        prop_assert_eq!(a * Fx::ONE, a);
        prop_assert_eq!(a / Fx::ONE, a);
        prop_assert_eq!(a * Fx::ZERO, Fx::ZERO);
    }

    #[test]
    fn multiplication_truncates_toward_zero(a in any_fx(), b in any_fx()) {
        let exact = i128::from(a.raw()) * i128::from(b.raw());
        let result = i128::from((a * b).raw());
        prop_assume!(result != i128::from(i64::MAX) && result != i128::from(i64::MIN));
        // |result * SCALE| <= |exact| < |result * SCALE| + SCALE, same sign.
        prop_assert!((result * SCALE).abs() <= exact.abs());
        prop_assert!(exact.abs() < (result * SCALE).abs() + SCALE);
        prop_assert!(exact == 0 || result == 0 || (exact < 0) == (result < 0));
    }

    #[test]
    fn division_truncates_toward_zero(a in any_fx(), b in any_fx()) {
        prop_assume!(b != Fx::ZERO);
        let exact = i128::from(a.raw()) * SCALE;
        let divisor = i128::from(b.raw());
        let quotient = i128::from((a / b).raw());
        prop_assume!(quotient != i128::from(i64::MAX) && quotient != i128::from(i64::MIN));
        // |q * b| <= |a * SCALE| < |q * b| + |b|: the remainder is smaller than
        // the divisor and has the dividend's sign, which is truncation toward zero.
        prop_assert!((quotient * divisor).abs() <= exact.abs());
        prop_assert!(exact.abs() < (quotient * divisor).abs() + divisor.abs());
        prop_assert!(quotient == 0 || ((exact < 0) != (divisor < 0)) == (quotient < 0));
    }

    #[test]
    fn negation_is_an_involution_except_at_min(a in any_fx()) {
        if a == Fx::MIN {
            prop_assert_eq!(-a, Fx::MAX);
        } else {
            prop_assert_eq!(-(-a), a);
        }
    }

    #[test]
    fn addition_is_monotonic(a in any_fx(), b in any_fx(), c in any_fx()) {
        if a <= b {
            prop_assert!(a + c <= b + c);
        }
    }

    #[test]
    fn whole_numbers_round_trip(n in -900_000_000_000_000i64..=900_000_000_000_000) {
        prop_assert_eq!(Fx::from_int(n).to_int(), n);
    }

    #[test]
    fn display_round_trips_through_integer_parts(a in any_fx()) {
        let text = a.to_string();
        let negative = text.starts_with('-');
        let body = text.trim_start_matches('-');
        let (whole, fraction) = body.split_once('.').unwrap_or((body, ""));
        let whole: i128 = whole.parse().unwrap();
        let mut padded = fraction.to_string();
        while padded.len() < 4 {
            padded.push('0');
        }
        let fraction: i128 = padded.parse().unwrap();
        let magnitude = whole * SCALE + fraction;
        let value = if negative { -magnitude } else { magnitude };
        prop_assert_eq!(value, i128::from(a.raw()));
    }
}
