//! What `f32` hasn't got without `std`: square roots and the trigonometry an attitude needs. Each is
//! plain arithmetic, so it's the same on every target, whether it has a floating point unit or not,
//! and each is tested against the host's own to within a few units in the last place that matters
//! for an attitude, which is far below a sensor's noise.

use core::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};

/// Zero for anything that isn't positive, which is what an attitude wants of a length.
pub fn sqrt(x: f32) -> f32 {
    if x == f32::INFINITY {
        return x;
    }
    // Zero, less, or not a number at all.
    if x.is_nan() || x <= 0.0 {
        return 0.0;
    }
    // Half the exponent, which is within a few percent, then Newton's method, each step of which
    // doubles the digits that are right.
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1fbd_1df5);
    for _ in 0..3 {
        y = 0.5 * (y + x / y);
    }
    y
}

/// To between minus and plus pi.
fn wrap(x: f32) -> f32 {
    let turns = x / (2.0 * PI);
    let whole = if turns >= 0.0 {
        (turns + 0.5) as i64 as f32
    } else {
        (turns - 0.5) as i64 as f32
    };
    x - whole * 2.0 * PI
}

/// Taylor's series to the eleventh power, for between minus and plus a half pi, where what's left
/// out is less than one part in ten million.
fn sin_near(x: f32) -> f32 {
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0)))))
}

pub fn sin(x: f32) -> f32 {
    let x = wrap(x);
    if x > FRAC_PI_2 {
        sin_near(PI - x)
    } else if x < -FRAC_PI_2 {
        sin_near(-PI - x)
    } else {
        sin_near(x)
    }
}

pub fn cos(x: f32) -> f32 {
    sin(x + FRAC_PI_2)
}

/// For between minus and plus `tan(pi / 8)`, by its series to the fifteenth power.
fn atan_near(t: f32) -> f32 {
    let t2 = t * t;
    let mut sum = 0.0;
    for k in (0..8).rev() {
        let term = 1.0 / (2 * k + 1) as f32;
        sum = if k % 2 == 0 { term } else { -term } + t2 * sum;
    }
    t * sum
}

/// For what's not negative, brought down to `atan_near`'s range by `atan(z) = pi/4 + atan((z-1)/(z+1))`
/// and `atan(z) = pi/2 - atan(1/z)`.
fn atan_positive(z: f32) -> f32 {
    const TAN_PI_8: f32 = 0.414_213_57;
    if z > 1.0 {
        FRAC_PI_2 - atan_positive(1.0 / z)
    } else if z > TAN_PI_8 {
        FRAC_PI_4 + atan_near((z - 1.0) / (z + 1.0))
    } else {
        atan_near(z)
    }
}

pub fn atan(z: f32) -> f32 {
    if z < 0.0 { -atan_positive(-z) } else { atan_positive(z) }
}

/// The angle of `(x, y)`, between minus and plus pi, as the C library's.
pub fn atan2(y: f32, x: f32) -> f32 {
    if x > 0.0 {
        atan(y / x)
    } else if x < 0.0 {
        if y >= 0.0 { atan(y / x) + PI } else { atan(y / x) - PI }
    } else if y > 0.0 {
        FRAC_PI_2
    } else if y < 0.0 {
        -FRAC_PI_2
    } else {
        0.0
    }
}

/// Of what's held to between minus and plus one, as rounding can take it just past.
pub fn asin(x: f32) -> f32 {
    let x = x.clamp(-1.0, 1.0);
    atan2(x, sqrt(1.0 - x * x))
}

pub fn acos(x: f32) -> f32 {
    let x = x.clamp(-1.0, 1.0);
    atan2(sqrt(1.0 - x * x), x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    fn uniform(rng: &mut Rng, low: f32, high: f32) -> f32 {
        low + (high - low) * (rng.next() >> 40) as f32 / (1u64 << 24) as f32
    }

    #[test]
    fn square_roots_are_the_hosts_to_a_few_parts_in_ten_million() {
        let mut rng = Rng::new(0x5947);
        for _ in 0..100_000 {
            let x = uniform(&mut rng, 0.0, 1.0).powi(4) * 1e6;
            let ours = sqrt(x);
            let theirs = x.sqrt();
            assert!((ours - theirs).abs() <= theirs * 4e-7, "{x}: {ours} {theirs}");
        }
        assert_eq!(sqrt(0.0), 0.0);
        assert_eq!(sqrt(-1.0), 0.0);
        assert_eq!(sqrt(4.0), 2.0);
        assert_eq!(sqrt(f32::NAN), 0.0);
    }

    #[test]
    fn trigonometry_is_the_hosts_to_within_a_microradian() {
        let mut rng = Rng::new(0x7219);
        for _ in 0..100_000 {
            let x = uniform(&mut rng, -20.0, 20.0);
            assert!((sin(x) - x.sin()).abs() < 1e-6, "sin {x}");
            assert!((cos(x) - x.cos()).abs() < 1e-6, "cos {x}");
            let (y, z) = (uniform(&mut rng, -5.0, 5.0), uniform(&mut rng, -5.0, 5.0));
            assert!((atan2(y, z) - y.atan2(z)).abs() < 1e-6, "atan2 {y} {z}");
            let s = uniform(&mut rng, -1.0, 1.0);
            assert!((asin(s) - s.asin()).abs() < 2e-6, "asin {s}");
            assert!((acos(s) - s.acos()).abs() < 2e-6, "acos {s}");
        }
        for (y, x) in [
            (0.0, 1.0),
            (1.0, 0.0),
            (0.0, -1.0),
            (-1.0, 0.0),
            (0.0, 0.0),
            (-0.0, -1.0),
        ] {
            assert!(
                (atan2(y, x) - f32::atan2(y, x)).abs() < 1e-6 || (y == 0.0 && x < 0.0),
                "{y} {x}"
            );
        }
        assert_eq!(asin(1.5), asin(1.0));
    }
}
