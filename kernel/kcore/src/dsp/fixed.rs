//! Fixed point: Q15 is a fraction in an `i16`, from -1 to just under 1 in steps of 2⁻¹⁵, and Q31 the same in
//! an `i32`. Arithmetic saturates rather than wrapping, as a DSP's does: full scale plus a little is full
//! scale, not the most negative number there is. Products are rounded to nearest, not truncated, so that
//! they're within half a step of exact, and don't drift towards minus infinity over many.

use core::ops::{Add, Mul, Neg, Sub};

/// The nearest `i16`, for a sum or product that may have gone past one.
pub const fn sat16(x: i32) -> i16 {
    if x > i16::MAX as i32 {
        i16::MAX
    } else if x < i16::MIN as i32 {
        i16::MIN
    } else {
        x as i16
    }
}

/// The nearest `i32`, as [`sat16`].
pub const fn sat32(x: i64) -> i32 {
    if x > i32::MAX as i64 {
        i32::MAX
    } else if x < i32::MIN as i64 {
        i32::MIN
    } else {
        x as i32
    }
}

/// `x / 2^shift`, rounded to nearest with halves upwards, which is what adding half and shifting does.
pub const fn round_shift(x: i64, shift: u32) -> i64 {
    if shift == 0 {
        x
    } else {
        (x + (1 << (shift - 1))) >> shift
    }
}

/// From `f64`, rounded and saturated, into `bits` fractional bits of an integer of at most 63 bits.
const fn from_f64_bits(x: f64, bits: u32, min: i64, max: i64) -> i64 {
    let scaled = x * (1u64 << bits) as f64;
    if scaled.is_nan() {
        return 0;
    }
    if scaled >= max as f64 {
        return max;
    }
    if scaled <= min as f64 {
        return min;
    }
    if scaled >= 0.0 {
        (scaled + 0.5) as i64
    } else {
        -((-scaled + 0.5) as i64)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default, Hash)]
pub struct Q15(pub i16);

impl Q15 {
    pub const ZERO: Self = Self(0);
    /// As near to 1 as there is.
    pub const MAX: Self = Self(i16::MAX);
    pub const MIN: Self = Self(i16::MIN);

    /// The nearest, saturating at either end.
    pub const fn from_f64(x: f64) -> Self {
        Self(from_f64_bits(x, 15, i16::MIN as i64, i16::MAX as i64) as i16)
    }

    pub fn from_f32(x: f32) -> Self {
        Self::from_f64(x as f64)
    }

    pub fn to_f32(self) -> f32 {
        f32::from(self.0) / 32768.0
    }

    pub const fn saturating_add(self, other: Self) -> Self {
        Self(sat16(self.0 as i32 + other.0 as i32))
    }

    pub const fn saturating_sub(self, other: Self) -> Self {
        Self(sat16(self.0 as i32 - other.0 as i32))
    }

    /// Rounded to nearest. -1 times -1 is the only product that doesn't fit, and comes out as `MAX`.
    pub const fn saturating_mul(self, other: Self) -> Self {
        Self(sat16(round_shift(self.0 as i64 * other.0 as i64, 15) as i32))
    }

    /// -(-1) is `MAX`.
    pub const fn saturating_neg(self) -> Self {
        Self(sat16(-(self.0 as i32)))
    }

    /// The same value with 16 more bits of precision, all of them zero.
    pub const fn to_q31(self) -> Q31 {
        Q31((self.0 as i32) << 16)
    }

    /// A sample scaled by this, rounded and saturated.
    pub const fn scale(self, sample: i16) -> i16 {
        self.saturating_mul(Self(sample)).0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default, Hash)]
pub struct Q31(pub i32);

impl Q31 {
    pub const ZERO: Self = Self(0);
    pub const MAX: Self = Self(i32::MAX);
    pub const MIN: Self = Self(i32::MIN);

    pub const fn from_f64(x: f64) -> Self {
        Self(from_f64_bits(x, 31, i32::MIN as i64, i32::MAX as i64) as i32)
    }

    pub fn from_f32(x: f32) -> Self {
        Self::from_f64(x as f64)
    }

    pub fn to_f32(self) -> f32 {
        self.0 as f32 / 2_147_483_648.0
    }

    pub fn to_f64(self) -> f64 {
        f64::from(self.0) / 2_147_483_648.0
    }

    pub const fn saturating_add(self, other: Self) -> Self {
        Self(self.0.saturating_add(other.0))
    }

    pub const fn saturating_sub(self, other: Self) -> Self {
        Self(self.0.saturating_sub(other.0))
    }

    pub const fn saturating_mul(self, other: Self) -> Self {
        Self(sat32(round_shift(self.0 as i64 * other.0 as i64, 31)))
    }

    pub const fn saturating_neg(self) -> Self {
        Self(self.0.saturating_neg())
    }

    /// Rounded to the nearest Q15, saturating.
    pub const fn to_q15(self) -> Q15 {
        Q15(sat16(round_shift(self.0 as i64, 16) as i32))
    }
}

macro_rules! saturating_ops {
    ($q:ident) => {
        impl Add for $q {
            type Output = Self;
            fn add(self, other: Self) -> Self {
                self.saturating_add(other)
            }
        }

        impl Sub for $q {
            type Output = Self;
            fn sub(self, other: Self) -> Self {
                self.saturating_sub(other)
            }
        }

        impl Mul for $q {
            type Output = Self;
            fn mul(self, other: Self) -> Self {
                self.saturating_mul(other)
            }
        }

        impl Neg for $q {
            type Output = Self;
            fn neg(self) -> Self {
                self.saturating_neg()
            }
        }
    };
}

saturating_ops!(Q15);
saturating_ops!(Q31);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_saturate_rather_than_wrap() {
        assert_eq!(Q15(30000) + Q15(30000), Q15::MAX);
        assert_eq!(Q15(-30000) + Q15(-30000), Q15::MIN);
        assert_eq!(Q15(-30000) - Q15(30000), Q15::MIN);
        assert_eq!(Q31(i32::MAX - 5) + Q31(10), Q31::MAX);
        assert_eq!(Q31(i32::MIN + 5) - Q31(10), Q31::MIN);
        assert_eq!(-Q15::MIN, Q15::MAX);
        assert_eq!(-Q31::MIN, Q31::MAX);
        assert_eq!(Q15(100) + Q15(-300), Q15(-200));
    }

    #[test]
    fn products_round_to_nearest_and_minus_one_squared_saturates() {
        assert_eq!(Q15::MIN * Q15::MIN, Q15::MAX);
        assert_eq!(Q31::MIN * Q31::MIN, Q31::MAX);
        // A half times a half is a quarter, exactly.
        assert_eq!(Q15(16384) * Q15(16384), Q15(8192));
        // 3 × 3 / 2¹⁵ is 0.000275 of a step: rounds to 0, and 181 × 181 / 2¹⁵ = 0.99979 rounds to 1.
        assert_eq!(Q15(3) * Q15(3), Q15(0));
        assert_eq!(Q15(181) * Q15(181), Q15(1));
        // Truncating would give -1 for this, which is the drift rounding avoids.
        assert_eq!(Q15(-3) * Q15(3), Q15(0));
        // Every product is within half a step of exact, over a sweep of both.
        for a in (-32768..32768).step_by(97) {
            for b in (-32768..32768).step_by(89) {
                let exact = f64::from(a) * f64::from(b) / 32768.0;
                let ours = f64::from((Q15(a as i16) * Q15(b as i16)).0);
                assert!((ours - exact).abs() <= 0.5 || (a == -32768 && b == -32768), "{a} × {b}");
            }
        }
    }

    #[test]
    fn conversions_round_and_saturate() {
        assert_eq!(Q15::from_f64(0.5), Q15(16384));
        assert_eq!(Q15::from_f64(-1.0), Q15::MIN);
        assert_eq!(Q15::from_f64(1.0), Q15::MAX);
        assert_eq!(Q15::from_f64(7.0), Q15::MAX);
        assert_eq!(Q15::from_f64(-0.25), Q15(-8192));
        assert_eq!(Q15::from_f64(f64::NAN), Q15(0));
        assert_eq!(Q31::from_f64(0.5), Q31(1 << 30));
        assert_eq!(Q31::from_f64(-2.0), Q31::MIN);
        assert_eq!(Q15(1234).to_q31().to_q15(), Q15(1234));
        assert_eq!(Q31(0x7fff_ffff).to_q15(), Q15::MAX);
        assert_eq!(Q31(0x0000_8000).to_q15(), Q15(1));
        assert_eq!(Q15(-16384).to_f32(), -0.5);
        assert_eq!(Q15(1000).scale(2000), 61);
    }
}
