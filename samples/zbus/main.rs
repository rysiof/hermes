//! A message bus: a sensor publishes temperature readings on a channel, and three observers hear
//! of each one in their own way. A validator keeps impossible readings off the channel.
//!
//! - a listener updates the display, in the publisher's own context, before `publish` returns;
//! - a subscriber thread is told the channel changed, and reads the latest reading itself;
//! - a message subscriber thread gets its own copy of every reading, and raises the alarm.
//!
//!     bazel run //samples/zbus:zbus_qemu_riscv64
#![no_std]
#![no_main]

use core::fmt;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
// Cortex-M0 and RV32E can't add atomically by themselves, and this does it for them.
use hermes::sync::SpinLock;
use hermes::time::Timeout;
use hermes::zbus::{ChannelRef, Listener, MsgSubscriber, Subscriber, ZbusError};
use hermes::{ExitCode, println};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

/// A temperature in tenths of a degree Celsius.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Reading {
    tenths: i32,
}

impl fmt::Display for Reading {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let sign = if self.tenths < 0 { "-" } else { "" };
        let abs = self.tenths.unsigned_abs();
        write!(f, "{}{}.{} C", sign, abs / 10, abs % 10)
    }
}

/// What the sensor reports, a bad one included.
const READINGS: [i32; 6] = [215, 223, 9999, 318, -55, 240];
const GOOD_READINGS: u32 = 5;
const ALARM_ABOVE: i32 = 300;

/// What a real thermometer could say.
fn plausible(reading: &Reading) -> bool {
    (-400..=1250).contains(&reading.tenths)
}

/// The listener: called by `publish`, with the channel locked, so it mustn't block.
fn show(_: ChannelRef, reading: &Reading) {
    println!("  display: {}", reading);
    DISPLAYED.fetch_add(1, SeqCst);
}

static DISPLAYED: AtomicU32 = AtomicU32::new(0);
static DISPLAY: Listener<Reading> = Listener::new(show);
static LOGGER: Subscriber<8> = Subscriber::new();
static ALARM: MsgSubscriber<Reading, 8> = MsgSubscriber::new();

hermes::zbus_chan!(TEMPERATURE: Reading = Reading { tenths: 0 },
    validator = plausible,
    observers = [&DISPLAY, &LOGGER, &ALARM]);

/// What the subscriber threads found, for main to report once they're done.
static LOGGED: SpinLock<(u32, Option<Reading>)> = SpinLock::new((0, None));
static ALARMS: SpinLock<(u32, Option<Reading>)> = SpinLock::new((0, None));

/// Told only that something changed: by the time it reads, there may be something newer still.
fn log_changes() {
    for _ in 0..GOOD_READINGS {
        let channel = LOGGER.wait(Timeout::Forever).unwrap();
        let latest = TEMPERATURE.read(Timeout::Forever).unwrap();
        println!("  logger: {} changed, now {}", channel.name(), latest);
        let mut logged = LOGGED.lock();
        logged.0 += 1;
        logged.1 = Some(latest);
    }
}

/// Gets each reading as it was published, however late it gets to it.
fn watch_for_overheating() {
    for _ in 0..GOOD_READINGS {
        let (_, reading) = ALARM.wait(Timeout::Forever).unwrap();
        if reading.tenths > ALARM_ABOVE {
            println!("  alarm: {} is too hot", reading);
            let mut alarms = ALARMS.lock();
            alarms.0 += 1;
            alarms.1 = Some(reading);
        }
    }
}

// More urgent than the sensor, so on one CPU each reacts within the publish that tells it.
hermes::thread!(LOGGER_THREAD, stack = 3072, priority = 6, log_changes);
hermes::thread!(ALARM_THREAD, stack = 3072, priority = 5, watch_for_overheating);

/// The sensor is the main thread, less urgent than its observers.
fn sense() {
    for tenths in READINGS {
        let reading = Reading { tenths };
        println!("sensor: {}", reading);
        match TEMPERATURE.publish(&reading, Timeout::Forever) {
            Ok(()) => {}
            Err(ZbusError::Invalid) => println!("  rejected by the validator"),
            Err(error) => panic!("publish failed: {:?}", error),
        }
    }
}

fn entry() {
    println!("Hermes zbus sample, {} readings", READINGS.len());
    LOGGER_THREAD.start();
    ALARM_THREAD.start();
    sense();
    LOGGER_THREAD.join();
    ALARM_THREAD.join();

    let last = TEMPERATURE.read(Timeout::Forever).unwrap();
    assert_eq!(last, Reading { tenths: 240 });
    assert_eq!(TEMPERATURE.published(), GOOD_READINGS);
    assert_eq!(DISPLAYED.load(SeqCst), GOOD_READINGS);
    let (logged, logged_last) = *LOGGED.lock();
    let (alarms, alarm_reading) = *ALARMS.lock();
    assert_eq!((logged, logged_last), (GOOD_READINGS, Some(last)));
    assert_eq!((alarms, alarm_reading), (1, Some(Reading { tenths: 318 })));
    println!(
        "published {} of {}, last {}",
        TEMPERATURE.published(),
        READINGS.len(),
        last
    );
    println!(
        "display: {} updates; logger: {} changes; alarm: {} raised",
        GOOD_READINGS, logged, alarms
    );
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
