//! Triggers, timestamped and batched reads, and SPI, on every board, against models written by the same
//! hand as their drivers: *model*, in `docs/ZEPHYR_PORT.md`'s terms. The models drive their interrupt
//! lines on a simulated GPIO port as their pins would, and the port calls back the drivers there and
//! then, in the thread that moved the line, rather than in an interrupt handler, which is all a
//! simulated port can do. From there it's as on hardware: the driver notes the time and defers to the
//! system work queue, which asks the part what happened and tells whoever wanted to know.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::sensor::{
    self, Attribute, Channel, Frame, Handler, Sensor, SensorError, SensorValue, Stream, Trigger, TriggerEvent,
    TriggerKind, read,
};
use hermes::time::Timeout;
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::i2c::sim_sensors::sim_sensors::BUS;
use hermes_drivers::sensor::SensorRef;
use hermes_drivers::spi::sim_sensors::sim_sensor_spi::CONTROLLER;

/// Micro-m/s^2 in a milli-g, as the LIS3DH's driver has it.
const MS2: i64 = 9807;

fn found(label: &str) -> SensorRef {
    sensor::get(label).expect("it should have started")
}

fn now_ns() -> u64 {
    hermes::time::now() * 1_000_000_000 / hermes_drivers::timer::TICK_HZ
}

/// Gives the work queue's thread a while to see to it.
fn eventually(done: impl Fn() -> bool) -> bool {
    for _ in 0..200 {
        if done() {
            return true;
        }
        hermes::thread::sleep(1);
    }
    done()
}

fn line(pin: u8) -> bool {
    hermes::gpio::get("sensor_gpio").unwrap().get(pin).unwrap()
}

fn no_violations() {
    assert_eq!(BUS.violations(), Ok(0));
    assert_eq!(CONTROLLER.violations(), Ok(0));
}

static READY_COUNT: AtomicU32 = AtomicU32::new(0);
static READY_X: AtomicU32 = AtomicU32::new(0);
/// When it was told, in microseconds, which fit.
static READY_AT_US: AtomicU32 = AtomicU32::new(0);
static TOLD_IN_HANDLER: AtomicBool = AtomicBool::new(false);

/// Reads the sample, which is what takes the part's line down for the next.
fn on_ready(sensor: &'static dyn Sensor, event: TriggerEvent) {
    if hermes::irq::in_isr() {
        TOLD_IN_HANDLER.store(true, SeqCst);
    }
    assert_eq!(event.trigger, Trigger::new(TriggerKind::DataReady, Channel::AccelXyz));
    sensor.fetch().unwrap();
    READY_X.store(sensor.get(Channel::AccelX).unwrap().as_micro() as u32, SeqCst);
    READY_AT_US.store((event.timestamp_ns / 1000) as u32, SeqCst);
    READY_COUNT.fetch_add(1, SeqCst);
}

static ON_READY: Handler = Handler(on_ready);

static THRESHOLD_COUNT: AtomicU32 = AtomicU32::new(0);

fn on_threshold(_sensor: &'static dyn Sensor, event: TriggerEvent) {
    assert_eq!(event.trigger.kind, TriggerKind::Threshold);
    THRESHOLD_COUNT.fetch_add(1, SeqCst);
}

static ON_THRESHOLD: Handler = Handler(on_threshold);

static IMU_STREAM: Stream = Stream::new();
static ACCEL_STREAM: Stream = Stream::new();

/// Each frame of a channel, with its place, checked as it comes, as small boards haven't the stack
/// for many at once. Says how many there were, which the decoder has to agree with.
fn each(sensor: SensorRef, buffer: &[u8], channel: Channel, mut check: impl FnMut(usize, Frame)) -> usize {
    let decoder = sensor.decoder().unwrap();
    let mut count = 0;
    read::for_each_frame(decoder, buffer, channel, |frame| {
        check(count, frame);
        count += 1;
    })
    .unwrap();
    assert_eq!(decoder.frame_count(buffer, channel), Ok(count));
    count
}

hermes::ktest! {
    fn data_ready_on_i2c_reaches_a_handler_in_a_thread_and_each_read_brings_the_line_down() {
        let accel = found("accel_i2c");
        accel.trigger_set(Trigger::new(TriggerKind::DataReady, Channel::AccelXyz), Some(&ON_READY)).unwrap();
        for at in 1..=3u32 {
            let before = now_ns();
            BUS.with_parts(|parts| parts.lis3dh.model.push([at as i16 * 100, 0, 0])).unwrap();
            assert!(eventually(|| READY_COUNT.load(SeqCst) == at), "told {} times", READY_COUNT.load(SeqCst));
            assert_eq!(READY_X.load(SeqCst), (i64::from(at) * 100 * MS2) as u32);
            let told_at = u64::from(READY_AT_US.load(SeqCst)) * 1000;
            assert!(told_at + 1000 >= before && told_at <= now_ns(), "{told_at} {before}");
            assert!(!line(4), "the read took it down");
        }
        assert!(!TOLD_IN_HANDLER.load(SeqCst), "told in an interrupt handler");
        accel.trigger_set(Trigger::new(TriggerKind::DataReady, Channel::AccelXyz), None).unwrap();
        BUS.with_parts(|parts| parts.lis3dh.model.push([1, 0, 0])).unwrap();
        hermes::thread::sleep(20);
        assert_eq!(READY_COUNT.load(SeqCst), 3, "no one to tell, and the part's not asked to");
        assert!(!line(4));
        no_violations();
    }

    fn a_threshold_on_spi_is_told_once_for_each_time_it_is_crossed() {
        let accel = found("accel_spi");
        accel.set_attribute(Channel::AccelXyz, Attribute::UpperThreshold, SensorValue::micro(1000 * MS2)).unwrap();
        accel.trigger_set(Trigger::new(TriggerKind::Threshold, Channel::AccelXyz), Some(&ON_THRESHOLD)).unwrap();
        let push = |axes: [i16; 3]| CONTROLLER.with_parts(|parts| parts.lis3dh.model.push(axes)).unwrap();
        push([500, -900, 0]);
        hermes::thread::sleep(20);
        assert_eq!(THRESHOLD_COUNT.load(SeqCst), 0);
        push([0, 0, -1200]);
        assert!(eventually(|| THRESHOLD_COUNT.load(SeqCst) == 1));
        // Asking what it was cleared what the part latched.
        assert!(eventually(|| !line(5)));
        push([100, 0, 0]);
        hermes::thread::sleep(20);
        assert_eq!(THRESHOLD_COUNT.load(SeqCst), 1);
        push([1100, 0, 0]);
        assert!(eventually(|| THRESHOLD_COUNT.load(SeqCst) == 2));
        accel.trigger_set(Trigger::new(TriggerKind::Threshold, Channel::AccelXyz), None).unwrap();
        no_violations();
    }

    fn a_watermark_wakes_a_stream_once_for_a_batch_of_both_sensors_a_period_apart() {
        let imu = found("imu");
        imu.set_attribute(Channel::AccelXyz, Attribute::FifoWatermark, SensorValue::whole(8)).unwrap();
        IMU_STREAM.start(imu, Trigger::new(TriggerKind::FifoWatermark, Channel::AccelXyz)).unwrap();
        // These all come at once, rather than a period apart, so that the first of them is said to
        // be from before the clock started, unless it's been going a while.
        hermes::thread::sleep(200);
        let before = now_ns();
        let push = |at: i16| CONTROLLER.with_parts(|parts| parts.lsm6dso.model.push([at, 0, 0], [0, 0, -at])).unwrap();
        (0..7).for_each(push);
        assert_eq!(IMU_STREAM.wait(Timeout::from_millis(20)), Err(SensorError::NoData), "not before eight of each");
        (7..11).for_each(push);
        let mut buffer = [0; read::HEADER_LEN + 32 * 7];
        let length = IMU_STREAM.next(imu, &mut buffer, Timeout::from_millis(1000)).unwrap();
        let buffer = &buffer[..length];
        let period = 9_615_384;
        let mut stamps = [0u64; 11];
        let accel = each(imu, buffer, Channel::AccelXyz, |at, frame| {
            assert_eq!(frame.values[0], SensorValue::micro(at as i64 * 61 * 980_665 / 100_000));
            stamps[at] = frame.timestamp_ns;
            if at > 0 {
                assert_eq!(stamps[at] - stamps[at - 1], period);
            }
        });
        assert_eq!(accel, 11);
        let gyro = each(imu, buffer, Channel::GyroXyz, |at, frame| {
            assert_eq!(frame.values[2], SensorValue::micro(-(at as i64) * 8750 * 17_453_293 / 1_000_000_000));
            assert_eq!(frame.timestamp_ns, stamps[at]);
        });
        assert_eq!(gyro, 11);
        // The interrupt came at the eighth, and three more a period apart after it.
        let newest = stamps[10];
        assert!(newest + 1_000_000 >= before + 3 * period, "{newest} {before}");
        assert!(!line(6), "all of it read, so under the watermark");
        // Nothing more came, so nothing more wakes it.
        assert_eq!(IMU_STREAM.wait(Timeout::from_millis(20)), Err(SensorError::NoData));
        IMU_STREAM.stop(imu, Trigger::new(TriggerKind::FifoWatermark, Channel::AccelXyz)).unwrap();
        imu.set_attribute(Channel::AccelXyz, Attribute::FifoWatermark, SensorValue::whole(0)).unwrap();
        no_violations();
    }

    fn the_imu_on_spi_fetches_both_and_its_temperature() {
        let imu = found("imu");
        CONTROLLER.with_parts(|parts| parts.lsm6dso.model.push([0, 0, 16384], [-1000, 0, 0])).unwrap();
        imu.fetch().unwrap();
        assert_eq!(imu.get(Channel::AccelZ), Ok(SensorValue::micro(16384 * 61 * 980_665 / 100_000)));
        assert_eq!(imu.get(Channel::GyroX), Ok(SensorValue::micro(-152_716)));
        assert_eq!(imu.get(Channel::DieTemp), Ok(SensorValue::whole(25)));
        assert_eq!(imu.get(Channel::Pressure), Err(SensorError::NotSupported));
        no_violations();
    }

    fn a_batch_read_after_an_interrupt_goes_by_it_and_one_after_that_by_the_clock() {
        let accel = found("accel_spi");
        let trigger = Trigger::new(TriggerKind::FifoWatermark, Channel::AccelXyz);
        accel.set_attribute(Channel::AccelXyz, Attribute::FifoWatermark, SensorValue::whole(4)).unwrap();
        ACCEL_STREAM.start(accel, trigger).unwrap();
        hermes::thread::sleep(100);
        for _ in 0..4 {
            CONTROLLER.with_parts(|parts| parts.lis3dh.model.push([0, 0, 0])).unwrap();
        }
        let mut buffer = [0; read::HEADER_LEN + 32 * 6];
        ACCEL_STREAM.next(accel, &mut buffer, Timeout::from_millis(1000)).unwrap();
        ACCEL_STREAM.stop(accel, trigger).unwrap();
        // Fewer than the watermark, and a while later, so no interrupt for these.
        for at in 0..3i16 {
            CONTROLLER.with_parts(|parts| parts.lis3dh.model.push([0, at, 0])).unwrap();
        }
        hermes::thread::sleep(100);
        let before = now_ns();
        let length = accel.read(&mut buffer).unwrap();
        let mut first = 0;
        let count = each(accel, &buffer[..length], Channel::AccelY, |at, frame| {
            assert_eq!(frame.values[0], SensorValue::micro(at as i64 * MS2));
            if at == 0 {
                first = frame.timestamp_ns;
            } else if at == 2 {
                assert!(frame.timestamp_ns >= before && frame.timestamp_ns <= now_ns(), "as of now, not of the last interrupt");
                assert_eq!(frame.timestamp_ns - first, 2 * 10_000_000, "100 Hz");
            }
        });
        assert_eq!(count, 3);
        accel.set_attribute(Channel::AccelXyz, Attribute::FifoWatermark, SensorValue::whole(0)).unwrap();
        no_violations();
    }

    fn a_batch_read_with_no_interrupt_is_as_of_now() {
        let accel = found("accel_spi");
        accel.set_attribute(Channel::AccelXyz, Attribute::FifoWatermark, SensorValue::whole(16)).unwrap();
        for at in 0..6i16 {
            CONTROLLER.with_parts(|parts| parts.lis3dh.model.push([0, at, 0])).unwrap();
        }
        hermes::thread::sleep(100);
        let before = now_ns();
        let mut buffer = [0; read::HEADER_LEN + 32 * 6];
        let length = accel.read(&mut buffer).unwrap();
        let mut first = 0;
        let count = each(accel, &buffer[..length], Channel::AccelY, |at, frame| {
            assert_eq!(frame.values[0], SensorValue::micro(at as i64 * MS2));
            if at == 0 {
                first = frame.timestamp_ns;
            } else if at == 5 {
                assert!(frame.timestamp_ns >= before && frame.timestamp_ns <= now_ns());
                assert_eq!(frame.timestamp_ns - first, 5 * 10_000_000, "100 Hz");
            }
        });
        assert_eq!(count, 6);
        accel.set_attribute(Channel::AccelXyz, Attribute::FifoWatermark, SensorValue::whole(0)).unwrap();
        no_violations();
    }

    fn a_bme280_on_spi_gives_its_datasheets_example_and_has_no_triggers() {
        let env = found("env_spi");
        env.fetch().unwrap();
        assert_eq!(env.get(Channel::AmbientTemp), Ok(SensorValue::micro(25_080_000)));
        assert_eq!(env.get(Channel::Pressure).unwrap().as_milli(), 100_653);
        assert_eq!(
            env.trigger_set(Trigger::new(TriggerKind::DataReady, Channel::AmbientTemp), Some(&ON_READY)),
            Err(SensorError::NotSupported)
        );
        assert!(env.decoder().is_none());
        no_violations();
    }

    fn two_chips_selected_at_once_get_no_answer_and_are_counted() {
        let port = hermes::gpio::get("sensor_gpio").unwrap();
        let before = CONTROLLER.violations().unwrap();
        // The LIS3DH's select, held active by something else.
        port.set(1, true).unwrap();
        assert!(found("env_spi").fetch().is_err());
        port.set(1, false).unwrap();
        assert!(CONTROLLER.violations().unwrap() > before);
        // Which the next test shouldn't see.
        CONTROLLER.with_parts(|parts| parts.violations = 0).unwrap();
        found("env_spi").fetch().unwrap();
    }
}

hermes::ktest_main!("sensor_streaming");
