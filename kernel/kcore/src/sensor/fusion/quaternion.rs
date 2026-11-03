//! Vectors and unit quaternions, for rotations in three dimensions.
//!
//! A `Quaternion` here is the rotation from the body's frame to the world's: `rotate` takes what's
//! measured on the body into the world. The world's z is up. Angles are in radians, and Euler
//! angles are the aerospace kind, yaw then pitch then roll, about z, y and x.

use super::math::{asin, atan2, cos, sin, sqrt};
use core::ops::{Add, Mul, Neg, Sub};

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Vector3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vector3 {
    pub const ZERO: Self = Self::new(0.0, 0.0, 0.0);
    pub const X: Self = Self::new(1.0, 0.0, 0.0);
    pub const Y: Self = Self::new(0.0, 1.0, 0.0);
    pub const Z: Self = Self::new(0.0, 0.0, 1.0);

    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn dot(self, other: Self) -> f32 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    pub fn cross(self, other: Self) -> Self {
        Self::new(
            self.y * other.z - self.z * other.y,
            self.z * other.x - self.x * other.z,
            self.x * other.y - self.y * other.x,
        )
    }

    pub fn norm(self) -> f32 {
        sqrt(self.dot(self))
    }

    /// The same direction at a length of one, or nothing for nothing.
    pub fn normalized(self) -> Option<Self> {
        let norm = self.norm();
        (norm > 0.0).then(|| self * (1.0 / norm))
    }
}

impl Add for Vector3 {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }
}

impl Sub for Vector3 {
    type Output = Self;
    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }
}

impl Mul<f32> for Vector3 {
    type Output = Self;
    fn mul(self, by: f32) -> Self {
        Self::new(self.x * by, self.y * by, self.z * by)
    }
}

impl Neg for Vector3 {
    type Output = Self;
    fn neg(self) -> Self {
        self * -1.0
    }
}

/// Roll, pitch and yaw.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Euler {
    pub roll: f32,
    pub pitch: f32,
    pub yaw: f32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Quaternion {
    pub w: f32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Default for Quaternion {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quaternion {
    pub const IDENTITY: Self = Self::new(1.0, 0.0, 0.0, 0.0);

    pub const fn new(w: f32, x: f32, y: f32, z: f32) -> Self {
        Self { w, x, y, z }
    }

    /// Turning by `angle` about `axis`, the right-handed way. The axis needn't be of length one; one
    /// of no length is no turn at all.
    pub fn from_axis_angle(axis: Vector3, angle: f32) -> Self {
        let Some(axis) = axis.normalized() else {
            return Self::IDENTITY;
        };
        let (s, c) = (sin(angle / 2.0), cos(angle / 2.0));
        Self::new(c, axis.x * s, axis.y * s, axis.z * s)
    }

    /// Yaw about z, then pitch about the new y, then roll about the newer x.
    pub fn from_euler(angles: Euler) -> Self {
        let roll = Self::from_axis_angle(Vector3::X, angles.roll);
        let pitch = Self::from_axis_angle(Vector3::Y, angles.pitch);
        let yaw = Self::from_axis_angle(Vector3::Z, angles.yaw);
        yaw * pitch * roll
    }

    pub fn to_euler(self) -> Euler {
        let Self { w, x, y, z } = self;
        Euler {
            roll: atan2(2.0 * (w * x + y * z), 1.0 - 2.0 * (x * x + y * y)),
            pitch: asin(2.0 * (w * y - z * x)),
            yaw: atan2(2.0 * (w * z + x * y), 1.0 - 2.0 * (y * y + z * z)),
        }
    }

    pub fn conjugate(self) -> Self {
        Self::new(self.w, -self.x, -self.y, -self.z)
    }

    pub fn dot(self, other: Self) -> f32 {
        self.w * other.w + self.x * other.x + self.y * other.y + self.z * other.z
    }

    pub fn norm(self) -> f32 {
        sqrt(self.dot(self))
    }

    /// Back to a length of one, which rounding moves it away from. One of no length is taken to be
    /// no rotation.
    pub fn normalized(self) -> Self {
        let norm = self.norm();
        if norm > 0.0 {
            self.scaled(1.0 / norm)
        } else {
            Self::IDENTITY
        }
    }

    fn scaled(self, by: f32) -> Self {
        Self::new(self.w * by, self.x * by, self.y * by, self.z * by)
    }

    fn vector(self) -> Vector3 {
        Vector3::new(self.x, self.y, self.z)
    }

    /// What `v`, in the body's frame, is in the world's.
    pub fn rotate(self, v: Vector3) -> Vector3 {
        // q v q*, without the products that come to nothing: v + 2w(u x v) + 2u x (u x v).
        let u = self.vector();
        let t = u.cross(v) * 2.0;
        v + t * self.w + u.cross(t)
    }

    /// The angle between two attitudes, however they're turned from each other.
    pub fn angle_to(self, other: Self) -> f32 {
        // By the turn between them, as its sine and cosine, as a cosine alone can't tell small
        // angles apart in a float.
        let turn = self.conjugate() * other;
        2.0 * atan2(turn.vector().norm(), turn.w.abs())
    }

    /// Turned on by a body rate held for `dt` seconds: by `|rate| dt` about `rate`, exactly, rather
    /// than by a first-order step. A rate measured in the body's frame turns it from the body's side.
    pub fn integrate(self, rate: Vector3, dt: f32) -> Self {
        let angle = rate.norm() * dt;
        (self * Self::from_axis_angle(rate, angle)).normalized()
    }
}

impl Mul for Quaternion {
    type Output = Self;
    /// Hamilton's product: `a * b` is `b` first, then `a`.
    fn mul(self, b: Self) -> Self {
        let a = self;
        Self::new(
            a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z,
            a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
            a.w * b.y - a.x * b.z + a.y * b.w + a.z * b.x,
            a.w * b.z + a.x * b.y - a.y * b.x + a.z * b.w,
        )
    }
}

impl Add for Quaternion {
    type Output = Self;
    fn add(self, b: Self) -> Self {
        Self::new(self.w + b.w, self.x + b.x, self.y + b.y, self.z + b.z)
    }
}

impl Mul<f32> for Quaternion {
    type Output = Self;
    fn mul(self, by: f32) -> Self {
        self.scaled(by)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use core::f32::consts::{FRAC_PI_2, PI};

    fn close(a: Vector3, b: Vector3) -> bool {
        (a - b).norm() < 1e-5
    }

    fn random_quaternion(rng: &mut Rng) -> Quaternion {
        let mut uniform = || (rng.next() >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0;
        Quaternion::new(uniform(), uniform(), uniform(), uniform()).normalized()
    }

    #[test]
    fn a_quarter_turn_about_each_axis_goes_where_the_right_hand_says() {
        let about_z = Quaternion::from_axis_angle(Vector3::Z, FRAC_PI_2);
        assert!(close(about_z.rotate(Vector3::X), Vector3::Y));
        assert!(close(about_z.rotate(Vector3::Y), -Vector3::X));
        assert!(close(about_z.rotate(Vector3::Z), Vector3::Z));
        let about_x = Quaternion::from_axis_angle(Vector3::X, FRAC_PI_2);
        assert!(close(about_x.rotate(Vector3::Y), Vector3::Z));
        let about_y = Quaternion::from_axis_angle(Vector3::Y, FRAC_PI_2);
        assert!(close(about_y.rotate(Vector3::Z), Vector3::X));
        // A half turn is two quarters, and four is all the way round, which is minus the identity.
        assert!(close((about_z * about_z).rotate(Vector3::X), -Vector3::X));
        let round = about_z * about_z * about_z * about_z;
        assert!(round.angle_to(Quaternion::IDENTITY) < 1e-3);
    }

    #[test]
    fn products_are_the_second_then_the_first_and_do_not_commute() {
        let x = Quaternion::from_axis_angle(Vector3::X, FRAC_PI_2);
        let z = Quaternion::from_axis_angle(Vector3::Z, FRAC_PI_2);
        let v = Vector3::new(0.3, -0.7, 0.2);
        assert!(close((x * z).rotate(v), x.rotate(z.rotate(v))));
        assert!(!close((x * z).rotate(Vector3::X), (z * x).rotate(Vector3::X)));
        // And the conjugate undoes it.
        assert!(close((z.conjugate() * z).rotate(v), v));
    }

    #[test]
    fn random_rotations_keep_lengths_and_angles_and_compose() {
        let mut rng = Rng::new(0x9a7);
        for _ in 0..10_000 {
            let (p, q) = (random_quaternion(&mut rng), random_quaternion(&mut rng));
            let a = Vector3::new(0.5, -1.0, 2.0);
            let b = Vector3::new(-0.25, 0.75, 1.0);
            assert!((p.rotate(a).norm() - a.norm()).abs() < 1e-5);
            assert!((p.rotate(a).dot(p.rotate(b)) - a.dot(b)).abs() < 1e-4);
            assert!((p.rotate(q.rotate(a)) - (p * q).rotate(a)).norm() < 1e-4);
            assert!(((p * q).norm() - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn euler_angles_come_back_as_they_went_in() {
        let mut rng = Rng::new(0xe17);
        for _ in 0..10_000 {
            let mut uniform = |range: f32| ((rng.next() >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0) * range;
            let angles = Euler {
                roll: uniform(PI * 0.999),
                // Away from straight up or down, where roll and yaw are the same thing.
                pitch: uniform(FRAC_PI_2 * 0.95),
                yaw: uniform(PI * 0.999),
            };
            let back = Quaternion::from_euler(angles).to_euler();
            for (a, b) in [
                (angles.roll, back.roll),
                (angles.pitch, back.pitch),
                (angles.yaw, back.yaw),
            ] {
                assert!((a - b).abs() < 2e-4, "{angles:?} {back:?}");
            }
        }
        // Pitched up a quarter turn, the nose, which is x, points up.
        let up = Quaternion::from_euler(Euler {
            pitch: -FRAC_PI_2,
            ..Euler::default()
        });
        assert!(close(up.rotate(Vector3::X), Vector3::Z));
    }

    #[test]
    fn a_constant_rate_integrates_to_exactly_its_angle_at_any_step() {
        let rate = Vector3::new(0.3, -0.4, 1.2);
        let seconds = 2.0;
        let exact = Quaternion::from_axis_angle(rate, rate.norm() * seconds);
        for steps in [1, 10, 100, 1000] {
            let dt = seconds / steps as f32;
            let mut q = Quaternion::IDENTITY;
            for _ in 0..steps {
                q = q.integrate(rate, dt);
            }
            assert!(q.angle_to(exact) < 1e-3, "{steps}: {}", q.angle_to(exact));
        }
    }

    /// A rate about a fixed axis that varies, `a sin t`, comes to `a (1 - cos t)`; held each step at
    /// its value halfway through, the error falls with the square of the step.
    #[test]
    fn a_varying_rate_converges_on_its_integral_as_the_step_shrinks() {
        let axis = Vector3::new(1.0, 2.0, -2.0).normalized().unwrap();
        let (amplitude, seconds) = (3.0f32, 2.0f32);
        let exact = Quaternion::from_axis_angle(axis, amplitude * (1.0 - cos(seconds)));
        let mut errors = std::vec::Vec::new();
        for rate_hz in [25, 100, 400] {
            let dt = 1.0 / rate_hz as f32;
            let mut q = Quaternion::IDENTITY;
            for step in 0..(seconds * rate_hz as f32) as usize {
                let mid = (step as f32 + 0.5) * dt;
                q = q.integrate(axis * (amplitude * sin(mid)), dt);
            }
            errors.push(q.angle_to(exact));
        }
        assert!(errors[0] < 2e-3, "{errors:?}");
        assert!(errors[1] < errors[0] / 8.0 + 2e-4, "{errors:?}");
        assert!(errors[2] < 2e-4, "{errors:?}");
    }

    /// Two turns about different axes, taken in order, aren't the same as one about their sum, and
    /// integrating has to keep them in order.
    #[test]
    fn rates_about_different_axes_are_taken_in_the_order_they_came() {
        let quarter = FRAC_PI_2;
        let mut q = Quaternion::IDENTITY;
        for _ in 0..100 {
            q = q.integrate(Vector3::X * quarter, 0.01);
        }
        for _ in 0..100 {
            q = q.integrate(Vector3::Z * quarter, 0.01);
        }
        let expected =
            Quaternion::from_axis_angle(Vector3::X, quarter) * Quaternion::from_axis_angle(Vector3::Z, quarter);
        assert!(q.angle_to(expected) < 1e-4);
        // The second turn is about the body's z as it was after the first: so the nose goes to the
        // body's y, which the first had turned up.
        assert!(close(q.rotate(Vector3::X), Vector3::Z));
    }
}
