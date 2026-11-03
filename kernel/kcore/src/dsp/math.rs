//! What `core` leaves out: `sin`, `cos`, `exp` and `sqrt`, in `f64` and in `const fn`, so that tables can be
//! made by the compiler. They're for designing filters and making tables, not for a sample at a time.
//!
//! Each is within a few units in the last place of `f64` over the ranges audio uses: arguments of a few
//! hundred radians at most, and `exp` of what a gain in decibels comes to. The tests compare with the
//! host's `std`, which is correctly rounded or close to it.

pub const PI: f64 = core::f64::consts::PI;
pub const TAU: f64 = core::f64::consts::TAU;
const FRAC_PI_2: f64 = core::f64::consts::FRAC_PI_2;
/// π/2 in two parts, the first with its low bits clear, so that taking multiples of it off loses nothing.
const FRAC_PI_2_HIGH: f64 = 1.570_796_326_734_125_6;
const FRAC_PI_2_LOW: f64 = 6.077_100_506_506_192e-11;
const LN_2: f64 = core::f64::consts::LN_2;
/// ln 2 in two parts, as π/2 is above.
const LN_2_HIGH: f64 = 6.931_471_803_691_238e-1;
const LN_2_LOW: f64 = 1.908_214_929_270_587_7e-10;
const LN_10: f64 = core::f64::consts::LN_10;

/// The nearest integer, halves away from zero, for values that fit in an `i64`.
const fn round(x: f64) -> i64 {
    if x >= 0.0 { (x + 0.5) as i64 } else { (x - 0.5) as i64 }
}

/// For |r| ≤ π/4, by Taylor's series to the 17th power, whose next term is under 10⁻¹⁹.
const fn sin_kernel(r: f64) -> f64 {
    let r2 = r * r;
    let mut term = r;
    let mut sum = r;
    let mut n = 1;
    while n < 9 {
        term = -term * r2 / ((2 * n) as f64 * (2 * n + 1) as f64);
        sum += term;
        n += 1;
    }
    sum
}

const fn cos_kernel(r: f64) -> f64 {
    let r2 = r * r;
    let mut term = 1.0;
    let mut sum = 1.0;
    let mut n = 1;
    while n < 10 {
        term = -term * r2 / ((2 * n - 1) as f64 * (2 * n) as f64);
        sum += term;
        n += 1;
    }
    sum
}

/// Which quarter turn `x` is nearest, and how far it is from it.
const fn reduce(x: f64) -> (i64, f64) {
    let k = round(x / FRAC_PI_2);
    let kf = k as f64;
    (k, (x - kf * FRAC_PI_2_HIGH) - kf * FRAC_PI_2_LOW)
}

pub const fn sin(x: f64) -> f64 {
    let (k, r) = reduce(x);
    match k.rem_euclid(4) {
        0 => sin_kernel(r),
        1 => cos_kernel(r),
        2 => -sin_kernel(r),
        _ => -cos_kernel(r),
    }
}

pub const fn cos(x: f64) -> f64 {
    let (k, r) = reduce(x);
    match k.rem_euclid(4) {
        0 => cos_kernel(r),
        1 => -sin_kernel(r),
        2 => -cos_kernel(r),
        _ => sin_kernel(r),
    }
}

/// eˣ, as 2ᵏ·eʳ with |r| ≤ ln 2 / 2. Underflows to 0 and overflows to infinity as `f64` would.
pub const fn exp(x: f64) -> f64 {
    if x > 709.0 {
        return f64::INFINITY;
    }
    if x < -708.0 {
        return 0.0;
    }
    let k = round(x / LN_2);
    let r = (x - k as f64 * LN_2_HIGH) - k as f64 * LN_2_LOW;
    let mut term = 1.0;
    let mut sum = 1.0;
    let mut n = 1;
    while n < 20 {
        term = term * r / n as f64;
        sum += term;
        n += 1;
    }
    sum * f64::from_bits(((k + 1023) as u64) << 52)
}

/// The square root, by Newton's method from a guess made of the exponent. 0 for anything not above 0.
pub const fn sqrt(x: f64) -> f64 {
    if x <= 0.0 || x.is_nan() {
        return 0.0;
    }
    if x == f64::INFINITY {
        return x;
    }
    let mut guess = f64::from_bits((x.to_bits() >> 1) + (1023u64 << 51));
    let mut i = 0;
    while i < 8 {
        guess = 0.5 * (guess + x / guess);
        i += 1;
    }
    guess
}

/// A gain in decibels as a factor of amplitude: 10^(dB/20).
pub const fn db_to_gain(db: f64) -> f64 {
    exp(db * LN_10 / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(ours: f64, theirs: f64, ulps: f64) {
        let scale = theirs.abs().max(1e-300);
        assert!(
            (ours - theirs).abs() <= ulps * f64::EPSILON * scale.max(1.0),
            "{ours} against {theirs}"
        );
    }

    #[test]
    fn sine_and_cosine_are_the_hosts_to_a_few_units_in_the_last_place() {
        let mut x: f64 = -400.0;
        while x < 400.0 {
            close(sin(x), x.sin(), 1024.0);
            close(cos(x), x.cos(), 1024.0);
            x += 0.0137;
        }
        // Near zero what matters is relative.
        for x in [1e-9, 1e-5, 0.1, 0.785] {
            assert!((sin(x) - x.sin()).abs() <= 4.0 * f64::EPSILON * x);
        }
        assert_eq!(sin(0.0), 0.0);
        assert_eq!(cos(0.0), 1.0);
    }

    #[test]
    fn exp_and_sqrt_are_the_hosts_to_a_few_units_in_the_last_place() {
        let mut x: f64 = -60.0;
        while x < 60.0 {
            let theirs = x.exp();
            assert!((exp(x) - theirs).abs() <= 8.0 * f64::EPSILON * theirs, "exp({x})");
            x += 0.0731;
        }
        for x in [1e-12, 0.25, 2.0, 3.0, 1e6, 12345.678] {
            assert!((sqrt(x) - x.sqrt()).abs() <= 2.0 * f64::EPSILON * x.sqrt(), "sqrt({x})");
        }
        assert_eq!(sqrt(-1.0), 0.0);
        assert_eq!(exp(-1000.0), 0.0);
    }

    #[test]
    fn decibels_are_as_defined() {
        assert!((db_to_gain(-6.0) - 0.501_187_233_627_272_2).abs() < 1e-15);
        assert!((db_to_gain(20.0) - 10.0).abs() < 1e-13);
        assert_eq!(db_to_gain(0.0), 1.0);
    }
}
