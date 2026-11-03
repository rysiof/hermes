//! An attitude from an IMU, as a drone's flight controller or a headset keeps one, on any board:
//!
//! The IMU, an LSM6DSO on SPI, batches its gyroscope and accelerometer in its FIFO at 104 Hz and raises
//! its interrupt line when there are 13 of each. The sensor thread sleeps until then, never polling:
//! the interrupt wakes it through the system work queue, it reads the whole batch in one go, decodes
//! it, and steps Madgwick's filter once for each sample, at the IMU's fixed rate. Once a second of
//! samples it says where it thinks the body is pointing.
//!
//! There's no real IMU here. The LSM6DSO is a model of one on a simulated SPI controller, and a
//! thread playing the world moves it: a body turning about all three axes, read by a gyroscope that
//! reads a little high and both a little noisily. The filter has to find roll and pitch despite that,
//! and yaw, which gravity can't tell it, drifts as the gyroscope does.
//!
//!     bazel run //samples/attitude:attitude_qemu_riscv64
#![no_std]
#![no_main]

use hermes::sensor::fusion::{self, Euler, Madgwick, Quaternion, Vector3, math};
use hermes::sensor::{self, Attribute, Channel, Frame, SensorValue, Stream, Trigger, TriggerKind, read};
use hermes::sync::Locked;
use hermes::thread::sleep;
use hermes::time::Timeout;
use hermes::{ExitCode, println};
use hermes_drivers::sensor::SensorRef;
use hermes_drivers::spi::sim_sensors::sim_sensor_spi::CONTROLLER;

const RATE_HZ: i64 = 104;
const BATCH: i64 = 13;
const SECONDS: usize = 4;
const SAMPLES: usize = SECONDS * RATE_HZ as usize;
/// As 0.6 degrees a second, on every axis, which is a cheap gyroscope's.
const GYRO_BIAS: f32 = 0.0105;

/// Where the body really was at the end of each second, for the filter to be held to.
static TRUTH: Locked<[Quaternion; SECONDS + 1]> = Locked::new([Quaternion::IDENTITY; SECONDS + 1]);

static IMU_READY: Stream = Stream::new();

fn imu() -> SensorRef {
    sensor::get("imu").expect("the IMU should have started")
}

fn degrees(angles: Euler) -> (f32, f32, f32) {
    (
        angles.roll.to_degrees(),
        angles.pitch.to_degrees(),
        angles.yaw.to_degrees(),
    )
}

/// Up, as the body sees it, from an attitude.
fn up_in_body(attitude: Quaternion) -> Vector3 {
    attitude.conjugate().rotate(Vector3::Z)
}

fn tilt_between(a: Quaternion, b: Quaternion) -> f32 {
    let (a, b) = (up_in_body(a), up_in_body(b));
    math::atan2(a.cross(b).norm(), a.dot(b)).to_degrees()
}

/// The sensor thread. All it does between batches is wait.
fn fuse() {
    let imu = imu();
    let decoder = imu.decoder().expect("the IMU has a decoder");
    let mut filter = Madgwick::for_gyro_error(0.12);
    let dt = 1.0 / RATE_HZ as f32;
    let mut buffer = [0; read::HEADER_LEN + 64 * 7];
    let (mut taken, mut batches, mut worst_tilt) = (0, 0, 0.0f32);
    let (mut accel, mut gyro) = ([Frame::default(); 64], [Frame::default(); 64]);
    while taken < SAMPLES {
        // The last few never reach the watermark, so once the world's stopped they're read anyway.
        let length = match IMU_READY.next(imu, &mut buffer, Timeout::from_millis(500)) {
            Ok(length) => length,
            Err(_) if WORLD.is_finished() => imu.read(&mut buffer).expect("what's left"),
            Err(error) => panic!("no batch: {error:?}"),
        };
        let batch = &buffer[..length];
        let mut count = 0;
        read::for_each_frame(decoder, batch, Channel::AccelXyz, |frame| {
            accel[count] = frame;
            count += 1;
        })
        .expect("accelerometer frames");
        let mut gyros = 0;
        read::for_each_frame(decoder, batch, Channel::GyroXyz, |frame| {
            gyro[gyros] = frame;
            gyros += 1;
        })
        .expect("gyroscope frames");
        batches += 1;
        for (a, g) in accel[..count.min(gyros)].iter().zip(&gyro[..gyros]) {
            let (accel, rate) = (fusion::vector(a.values), fusion::vector(g.values));
            if taken == 0 {
                filter.start_level_from(accel);
            }
            filter.update(rate, accel, dt);
            taken += 1;
            if taken % RATE_HZ as usize == 0 {
                let second = taken / RATE_HZ as usize;
                let truth = TRUTH.lock(Timeout::Forever).unwrap()[second];
                let estimate = filter.attitude();
                let tilt = tilt_between(truth, estimate);
                worst_tilt = worst_tilt.max(tilt);
                let (roll, pitch, yaw) = degrees(estimate.to_euler());
                let (true_roll, true_pitch, true_yaw) = degrees(truth.to_euler());
                println!(
                    "[{} s] roll {:6.1} pitch {:6.1} yaw {:6.1}   truth {:6.1} {:6.1} {:6.1}   tilt off by {:.2}",
                    second, roll, pitch, yaw, true_roll, true_pitch, true_yaw, tilt
                );
            }
        }
    }
    println!("{} samples in {} batches", taken, batches);
    println!(
        "roll and pitch {} within 2 degrees of the truth",
        if worst_tilt < 2.0 { "stayed" } else { "did NOT stay" }
    );
}

hermes::thread!(FUSION, stack = 8192, priority = 5, fuse);

/// The world, which isn't part of the application: a body turning, and the IMU on it sampling at its
/// rate, with what a real one would measure, in a thread of its own rather than in the IMU's clock.
fn world() {
    let rate_at = |t: f32| {
        Vector3::new(
            0.5 * math::sin(1.1 * t),
            0.4 * math::cos(0.7 * t),
            0.3 + 0.2 * math::sin(0.5 * t),
        )
    };
    let start = Quaternion::from_euler(Euler {
        roll: 0.2,
        pitch: -0.1,
        yaw: 0.0,
    });
    let mut truth = start;
    TRUTH.lock(Timeout::Forever).unwrap()[0] = start;
    let dt = 1.0 / RATE_HZ as f32;
    let mut noise_state = 0x2545_f491_u32;
    let mut noise = |size: f32| {
        noise_state ^= noise_state << 13;
        noise_state ^= noise_state >> 17;
        noise_state ^= noise_state << 5;
        (noise_state as f32 / u32::MAX as f32 * 2.0 - 1.0) * size
    };
    let micro = |value: f32| (value * 1e6) as i64;
    for sample in 0..SAMPLES {
        let t = sample as f32 * dt;
        for fine in 0..4 {
            truth = truth.integrate(rate_at(t + (fine as f32 + 0.5) * dt / 4.0), dt / 4.0);
        }
        let rate = rate_at(t + dt / 2.0);
        let gyro = [rate.x, rate.y, rate.z].map(|axis| micro(axis + GYRO_BIAS + noise(0.003)));
        let up = up_in_body(truth) * 9.80665;
        let accel = [up.x, up.y, up.z].map(|axis| micro(axis + noise(0.05)));
        if (sample + 1) % RATE_HZ as usize == 0 {
            TRUTH.lock(Timeout::Forever).unwrap()[(sample + 1) / RATE_HZ as usize] = truth;
        }
        CONTROLLER
            .with_parts(|parts| parts.lsm6dso.model.push_micro(accel, gyro))
            .unwrap();
        sleep(10);
    }
}

hermes::thread!(WORLD, stack = 4096, priority = 8, world);

fn entry() {
    println!("Hermes attitude sample: an IMU's batches, woken by its interrupt, through Madgwick's filter");
    let imu = imu();
    imu.set_attribute(Channel::GyroXyz, Attribute::FullScale, SensorValue::micro(8_726_646))
        .unwrap();
    imu.set_attribute(Channel::AccelXyz, Attribute::FullScale, SensorValue::whole(40))
        .unwrap();
    imu.set_attribute(
        Channel::AccelXyz,
        Attribute::SamplingFrequency,
        SensorValue::whole(RATE_HZ),
    )
    .unwrap();
    imu.set_attribute(Channel::AccelXyz, Attribute::FifoWatermark, SensorValue::whole(BATCH))
        .unwrap();
    IMU_READY
        .start(imu, Trigger::new(TriggerKind::FifoWatermark, Channel::AccelXyz))
        .unwrap();
    println!("{} Hz, batches of {}, for {} seconds", RATE_HZ, BATCH, SECONDS);
    FUSION.start();
    WORLD.start();
    while !(FUSION.is_finished() && WORLD.is_finished()) {
        sleep(50);
    }
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
