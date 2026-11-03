//! Sensor fusion: an attitude from an IMU's gyroscope and accelerometer, as drones and headsets want
//! one, in `f32`, which every target has, in hardware or in software.
//!
//! `quaternion` has the rotations and their integration at a fixed rate; `madgwick` the filter that
//! brings the accelerometer in; `math` the roots and trigonometry `core` hasn't got. Zephyr's sensing
//! subsystem leaves fusion to its sensors' own algorithms; this is the library one would call.
//!
//! ```ignore
//! let mut filter = Madgwick::new(0.1);
//! filter.update(gyro_rad_per_s, accel_m_per_s2, 1.0 / 104.0);
//! let Euler { roll, pitch, yaw } = filter.attitude().to_euler();
//! ```

pub mod madgwick;
pub mod math;
pub mod quaternion;

pub use madgwick::Madgwick;
pub use quaternion::{Euler, Quaternion, Vector3};

use super::SensorValue;

/// A value in millionths of its unit, as sensors give them, as a float of the unit.
pub fn to_f32(value: SensorValue) -> f32 {
    value.as_micro() as f32 * 1e-6
}

/// Three of them, as a vector.
pub fn vector(values: [SensorValue; 3]) -> Vector3 {
    Vector3::new(to_f32(values[0]), to_f32(values[1]), to_f32(values[2]))
}
