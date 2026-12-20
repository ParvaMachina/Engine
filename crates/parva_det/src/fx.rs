//! Decimal fixed-point number.
//!
//! [`Fx`] stores `value * 10^4` in an `i64`, so `0.05` is exactly `500` and a
//! dump of the raw value is readable by humans. The contract (ADR-010):
//!
//! - **Saturating** in every build profile: overflow clamps to [`Fx::MAX`] or
//!   [`Fx::MIN`], never wraps and never panics.
//! - **Truncation toward zero** for multiplication and division, the natural
//!   behavior of Rust integer division.
//! - Multiplication and division use an `i128` intermediate, so precision is
//!   lost only in the final truncation.
//! - Division by zero saturates by the sign of the dividend (`0 / 0 == 0`)
//!   instead of panicking.
//!
//! Range is about ±9.2 * 10^14.

use core::fmt::{self, Write as _};
use core::iter::Sum;
use core::ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Sub, SubAssign};

/// Number of raw units per `1.0`.
pub const SCALE: i64 = 10_000;

const SCALE_WIDE: i128 = SCALE as i128;
const SCALE_UNSIGNED: u64 = SCALE as u64;

/// Clamps a wide intermediate result into the `i64` range.
const fn saturate(value: i128) -> i64 {
    if value > i64::MAX as i128 {
        i64::MAX
    } else if value < i64::MIN as i128 {
        i64::MIN
    } else {
        value as i64
    }
}

/// Integer square root: the largest `r` with `r * r <= n`. Exact, no floating point.
pub const fn isqrt_u128(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let mut remainder = n;
    let mut result = 0u128;
    // Highest power of four that does not exceed `n`.
    let mut bit = 1u128 << ((127 - n.leading_zeros()) & !1);
    while bit != 0 {
        if remainder >= result + bit {
            remainder -= result + bit;
            result = (result >> 1) + bit;
        } else {
            result >>= 1;
        }
        bit >>= 2;
    }
    result
}

/// Integer square root of a `u64`: the largest `r` with `r * r <= n`.
pub const fn isqrt_u64(n: u64) -> u64 {
    // The root of a `u64` always fits in 32 bits.
    isqrt_u128(n as u128) as u64
}

/// Result of dividing by zero: the largest value of the dividend's sign.
const fn div_by_zero(dividend_raw: i64) -> Fx {
    if dividend_raw > 0 {
        Fx::MAX
    } else if dividend_raw < 0 {
        Fx::MIN
    } else {
        Fx::ZERO
    }
}

/// Decimal fixed-point number with scale 10^4. See the [module docs](self).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct Fx(i64);

impl Fx {
    /// `0.0`.
    pub const ZERO: Fx = Fx(0);
    /// `1.0`.
    pub const ONE: Fx = Fx(SCALE);
    /// Largest representable value.
    pub const MAX: Fx = Fx(i64::MAX);
    /// Smallest representable value.
    pub const MIN: Fx = Fx(i64::MIN);

    /// Builds a value from its raw representation (`value * 10^4`).
    pub const fn from_raw(raw: i64) -> Fx {
        Fx(raw)
    }

    /// Returns the raw representation (`value * 10^4`).
    pub const fn raw(self) -> i64 {
        self.0
    }

    /// Converts a whole number, saturating on overflow.
    pub const fn from_int(value: i64) -> Fx {
        Fx(value.saturating_mul(SCALE))
    }

    /// Exact ratio `numerator / denominator`, truncated toward zero.
    pub const fn from_ratio(numerator: i64, denominator: i64) -> Fx {
        if denominator == 0 {
            return div_by_zero(numerator);
        }
        Fx(saturate(
            numerator as i128 * SCALE_WIDE / denominator as i128,
        ))
    }

    /// Whole part, truncated toward zero.
    pub const fn to_int(self) -> i64 {
        self.0 / SCALE
    }

    /// Saturating addition.
    pub const fn saturating_add(self, other: Fx) -> Fx {
        Fx(self.0.saturating_add(other.0))
    }

    /// Saturating subtraction.
    pub const fn saturating_sub(self, other: Fx) -> Fx {
        Fx(self.0.saturating_sub(other.0))
    }

    /// Saturating multiplication, truncated toward zero.
    pub const fn saturating_mul(self, other: Fx) -> Fx {
        Fx(saturate(self.0 as i128 * other.0 as i128 / SCALE_WIDE))
    }

    /// Saturating division, truncated toward zero; see the module docs for
    /// division by zero.
    pub const fn saturating_div(self, other: Fx) -> Fx {
        if other.0 == 0 {
            return div_by_zero(self.0);
        }
        Fx(saturate(self.0 as i128 * SCALE_WIDE / other.0 as i128))
    }

    /// Multiplies by a whole number, saturating.
    pub const fn saturating_mul_int(self, factor: i64) -> Fx {
        Fx(self.0.saturating_mul(factor))
    }

    /// Divides by a whole number, truncated toward zero; division by zero as in
    /// [`Fx::saturating_div`].
    pub const fn saturating_div_int(self, divisor: i64) -> Fx {
        if divisor == 0 {
            return div_by_zero(self.0);
        }
        Fx(saturate(self.0 as i128 / divisor as i128))
    }

    /// Square root, truncated toward zero. Negative values give [`Fx::ZERO`].
    ///
    /// Exact integer arithmetic: the result is the largest raw value `r` with
    /// `r * r <= raw * SCALE`, so it is identical on every platform.
    pub const fn sqrt(self) -> Fx {
        if self.0 <= 0 {
            return Fx::ZERO;
        }
        // `raw * SCALE` is below 2^77 and its root below 2^39, so both casts are lossless.
        Fx(isqrt_u128(self.0 as u128 * SCALE as u128) as i64)
    }

    /// Saturating negation (`MIN` becomes `MAX`).
    pub const fn saturating_neg(self) -> Fx {
        Fx(self.0.saturating_neg())
    }

    /// Saturating absolute value (`MIN` becomes `MAX`).
    pub const fn saturating_abs(self) -> Fx {
        Fx(self.0.saturating_abs())
    }
}

impl Add for Fx {
    type Output = Fx;
    fn add(self, other: Fx) -> Fx {
        self.saturating_add(other)
    }
}

impl Sub for Fx {
    type Output = Fx;
    fn sub(self, other: Fx) -> Fx {
        self.saturating_sub(other)
    }
}

impl Mul for Fx {
    type Output = Fx;
    fn mul(self, other: Fx) -> Fx {
        self.saturating_mul(other)
    }
}

impl Div for Fx {
    type Output = Fx;
    fn div(self, other: Fx) -> Fx {
        self.saturating_div(other)
    }
}

impl Neg for Fx {
    type Output = Fx;
    fn neg(self) -> Fx {
        self.saturating_neg()
    }
}

impl AddAssign for Fx {
    fn add_assign(&mut self, other: Fx) {
        *self = *self + other;
    }
}

impl SubAssign for Fx {
    fn sub_assign(&mut self, other: Fx) {
        *self = *self - other;
    }
}

impl MulAssign for Fx {
    fn mul_assign(&mut self, other: Fx) {
        *self = *self * other;
    }
}

impl DivAssign for Fx {
    fn div_assign(&mut self, other: Fx) {
        *self = *self / other;
    }
}

impl Sum for Fx {
    fn sum<I: Iterator<Item = Fx>>(iter: I) -> Fx {
        iter.fold(Fx::ZERO, |acc, value| acc + value)
    }
}

impl<'a> Sum<&'a Fx> for Fx {
    fn sum<I: Iterator<Item = &'a Fx>>(iter: I) -> Fx {
        iter.fold(Fx::ZERO, |acc, value| acc + *value)
    }
}

/// Prints the exact decimal value with trailing zeros trimmed: `3`, `0.05`,
/// `-12.3401`.
impl fmt::Display for Fx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let magnitude = self.0.unsigned_abs();
        let whole = magnitude / SCALE_UNSIGNED;
        let mut fraction = magnitude % SCALE_UNSIGNED;
        if self.0 < 0 {
            f.write_char('-')?;
        }
        write!(f, "{whole}")?;
        if fraction == 0 {
            return Ok(());
        }
        let mut digits = [b'0'; 4];
        for slot in digits.iter_mut().rev() {
            *slot = b'0' + (fraction % 10) as u8;
            fraction /= 10;
        }
        let mut len = digits.len();
        while len > 0 && digits[len - 1] == b'0' {
            len -= 1;
        }
        f.write_char('.')?;
        for digit in &digits[..len] {
            f.write_char(char::from(*digit))?;
        }
        Ok(())
    }
}
