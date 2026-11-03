//! Madgwick's filter, from his report "An efficient orientation filter for inertial and
//! inertial/magnetic sensor arrays" (2010), in its form for a gyroscope and an accelerometer.
//!
//! Each step turns the attitude by what the gyroscope measured, and back a little towards where the
//! accelerometer says up is: by `beta` along the gradient of how far the two disagree. A gyroscope
//! is good over a short time and drifts; an accelerometer at rest knows up and nothing else, and is
//! fooled by every bump. So roll and pitch come right however the gyroscope drifts, and yaw, which
//! gravity can't see, is the gyroscope's alone and drifts with it.

use super::math::{atan2, sqrt};
use super::quaternion::{Euler, Quaternion, Vector3};

pub struct Madgwick {
    attitude: Quaternion,
    beta: f32,
}

impl Madgwick {
    /// The report's 0.1 is a usual `beta`: bigger follows the accelerometer harder, noise and all.
    pub const fn new(beta: f32) -> Self {
        Self {
            attitude: Quaternion::IDENTITY,
            beta,
        }
    }

    /// From how wrong the gyroscope can be on each axis, in rad/s, as the report has it.
    pub fn for_gyro_error(error: f32) -> Self {
        Self::new(sqrt(0.75) * error)
    }

    pub fn attitude(&self) -> Quaternion {
        self.attitude
    }

    pub fn set_attitude(&mut self, attitude: Quaternion) {
        self.attitude = attitude.normalized();
    }

    /// Starts from the tilt an accelerometer at rest says, which saves the filter finding it, and
    /// faces yaw ahead. Nothing measured is no tilt.
    pub fn start_level_from(&mut self, accel: Vector3) {
        let roll = atan2(accel.y, accel.z);
        let pitch = atan2(-accel.x, sqrt(accel.y * accel.y + accel.z * accel.z));
        self.attitude = Quaternion::from_euler(Euler { roll, pitch, yaw: 0.0 });
    }

    /// One step of `dt` seconds: `gyro` in rad/s, and `accel` in any unit, as only which way it
    /// points counts. An accelerometer that measured nothing, as in free fall, is left out.
    pub fn update(&mut self, gyro: Vector3, accel: Vector3, dt: f32) {
        let Quaternion { w, x, y, z } = self.attitude;
        // How it's turning, from the gyroscope: half the attitude times the rate.
        let mut rate = self.attitude * Quaternion::new(0.0, gyro.x, gyro.y, gyro.z) * 0.5;
        if let Some(a) = accel.normalized() {
            // Where the attitude says up is, in the body, less where the accelerometer says it is.
            let f1 = 2.0 * (x * z - w * y) - a.x;
            let f2 = 2.0 * (w * x + y * z) - a.y;
            let f3 = 1.0 - 2.0 * (x * x + y * y) - a.z;
            // The transpose of that's Jacobian, times it.
            let step = Quaternion::new(
                -2.0 * y * f1 + 2.0 * x * f2,
                2.0 * z * f1 + 2.0 * w * f2 - 4.0 * x * f3,
                -2.0 * w * f1 + 2.0 * z * f2 - 4.0 * y * f3,
                2.0 * x * f1 + 2.0 * y * f2,
            );
            let norm = step.norm();
            if norm > 0.0 {
                rate = rate + step * (-self.beta / norm);
            }
        }
        self.attitude = (self.attitude + rate * dt).normalized();
    }
}

#[cfg(test)]
mod tests {
    use super::super::math::{cos, sin};
    use super::*;
    use crate::testutil::Rng;

    const G: f32 = 9.80665;

    /// Up, in the body, at this attitude.
    fn up_in_body(attitude: Quaternion) -> Vector3 {
        attitude.conjugate().rotate(Vector3::Z)
    }

    fn tilt_error(truth: Quaternion, estimate: Quaternion) -> f32 {
        let (a, b) = (up_in_body(truth), up_in_body(estimate));
        // Not by the cosine, which can't tell small angles apart.
        atan2(a.cross(b).norm(), a.dot(b)).to_degrees()
    }

    fn noise(rng: &mut Rng, size: f32) -> f32 {
        ((rng.next() >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0) * size
    }

    /// The body turning about all three axes at once, at rates that change, as a drone or a head
    /// does, worked out finely enough to be the truth.
    fn rate_at(t: f32) -> Vector3 {
        Vector3::new(0.6 * sin(0.7 * t), 0.5 * cos(0.43 * t), 0.3 + 0.2 * sin(0.2 * t))
    }

    struct Flight {
        truth: Quaternion,
        estimate: Madgwick,
        worst_after_settling: f32,
        last: f32,
    }

    fn fly(beta: f32, bias: Vector3, gyro_noise: f32, accel_noise: f32, seconds: f32) -> Flight {
        const RATE: usize = 100;
        const FINE: usize = 20;
        let dt = 1.0 / RATE as f32;
        let mut rng = Rng::new(0xf1e5);
        let mut truth = Quaternion::from_euler(Euler {
            roll: 0.4,
            pitch: -0.3,
            yaw: 1.0,
        });
        let mut flight = Flight {
            truth,
            estimate: Madgwick::new(beta),
            worst_after_settling: 0.0,
            last: 0.0,
        };
        for step in 0..(seconds * RATE as f32) as usize {
            let t = step as f32 * dt;
            for fine in 0..FINE {
                let sub = dt / FINE as f32;
                truth = truth.integrate(rate_at(t + (fine as f32 + 0.5) * sub), sub);
            }
            let rate = rate_at(t + dt / 2.0);
            let gyro = rate
                + bias
                + Vector3::new(
                    noise(&mut rng, gyro_noise),
                    noise(&mut rng, gyro_noise),
                    noise(&mut rng, gyro_noise),
                );
            let accel = up_in_body(truth) * G
                + Vector3::new(
                    noise(&mut rng, accel_noise),
                    noise(&mut rng, accel_noise),
                    noise(&mut rng, accel_noise),
                );
            flight.estimate.update(gyro, accel, dt);
            let error = tilt_error(truth, flight.estimate.attitude());
            if t > 15.0 {
                flight.worst_after_settling = flight.worst_after_settling.max(error);
            }
            flight.last = error;
        }
        flight.truth = truth;
        flight
    }

    #[test]
    fn roll_and_pitch_are_found_from_the_wrong_start_and_held_despite_a_drifting_gyroscope() {
        let bias = Vector3::new(0.01, -0.015, 0.02);
        let flight = fly(0.1, bias, 0.005, 0.05, 60.0);
        assert!(
            flight.worst_after_settling < 2.0,
            "{} degrees",
            flight.worst_after_settling
        );
    }

    #[test]
    fn the_gyroscope_alone_drifts_away() {
        let bias = Vector3::new(0.01, -0.015, 0.02);
        let flight = fly(0.0, bias, 0.005, 0.05, 60.0);
        assert!(flight.last > 20.0, "{} degrees", flight.last);
    }

    #[test]
    fn with_a_perfect_gyroscope_and_no_correction_it_follows_the_truth_exactly() {
        let mut estimate = Madgwick::new(0.0);
        let start = Quaternion::from_euler(Euler {
            roll: 0.4,
            pitch: -0.3,
            yaw: 1.0,
        });
        estimate.set_attitude(start);
        let mut truth = start;
        let dt = 0.01;
        for step in 0..1000 {
            let rate = rate_at((step as f32 + 0.5) * dt);
            truth = truth.integrate(rate, dt);
            estimate.update(rate, Vector3::ZERO, dt);
        }
        // Yaw too, as nothing's moved it but the gyroscope.
        assert!(truth.angle_to(estimate.attitude()).to_degrees() < 0.5);
    }

    #[test]
    fn at_rest_it_finds_its_tilt_and_starting_from_it_needs_no_finding() {
        let truth = Quaternion::from_euler(Euler {
            roll: -0.5,
            pitch: 0.7,
            yaw: 0.0,
        });
        let accel = up_in_body(truth) * G;
        let mut filter = Madgwick::new(0.1);
        for _ in 0..3000 {
            filter.update(Vector3::ZERO, accel, 0.01);
        }
        assert!(tilt_error(truth, filter.attitude()) < 0.5);
        let mut started = Madgwick::new(0.1);
        started.start_level_from(accel);
        assert!(tilt_error(truth, started.attitude()) < 0.01);
        assert!(
            started.attitude().angle_to(truth) < 1e-3,
            "and yaw's ahead, as the truth's is"
        );
    }

    #[test]
    fn free_fall_leaves_it_to_the_gyroscope() {
        let mut filter = Madgwick::new(0.5);
        filter.update(Vector3::new(1.0, 0.0, 0.0), Vector3::ZERO, 0.1);
        let expected = Quaternion::IDENTITY.integrate(Vector3::new(1.0, 0.0, 0.0), 0.1);
        assert!(filter.attitude().angle_to(expected) < 1e-3);
    }
}
