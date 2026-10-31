//! A real-time clock, against whatever the board has: QEMU's model of the hardware, or the simulator's
//! on virtual time. Each case sets the clock for itself, so they don't care what ran before them.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicI32, AtomicU32, Ordering::SeqCst};
use hermes::rtc::{self, DateTime, Rtc, RtcError};
use hermes::time;

// The machine may be busy, so the most it's allowed to take is far longer than it should.
const GENEROUS_MS: u64 = 20_000;

fn clock() -> &'static dyn Rtc {
    rtc::get("rtc0").expect("the board's clock should be there, and started")
}

fn wait_ms(ms: u64) {
    let end = time::uptime_millis() + ms;
    while time::uptime_millis() < end {
        core::hint::spin_loop();
    }
}

fn wait_until(condition: impl Fn() -> bool) -> bool {
    let end = time::uptime_millis() + GENEROUS_MS;
    while time::uptime_millis() < end {
        if condition() {
            return true;
        }
        core::hint::spin_loop();
    }
    condition()
}

fn seconds_since(start: &DateTime) -> u64 {
    clock().get_time().unwrap().to_unix().unwrap() - start.to_unix().unwrap()
}

static ALARMS: AtomicU32 = AtomicU32::new(0);
static ALARM_ARG: AtomicU32 = AtomicU32::new(0);
static ALARM_SAW: AtomicU32 = AtomicU32::new(0);

/// Notes how it was called, and when by the clock itself.
fn on_alarm(arg: usize) {
    ALARMS.fetch_add(1, SeqCst);
    ALARM_ARG.store(arg as u32, SeqCst);
    ALARM_SAW.store(clock().get_time().unwrap().to_unix().unwrap() as u32, SeqCst);
}

static SECOND_ALARMS: AtomicI32 = AtomicI32::new(0);

fn on_second_alarm(_arg: usize) {
    SECOND_ALARMS.fetch_add(1, SeqCst);
}

fn fresh_alarm() {
    clock().cancel_alarm().unwrap();
    ALARMS.store(0, SeqCst);
    SECOND_ALARMS.store(0, SeqCst);
}

const ANY_TIME: DateTime = DateTime::new(2031, 5, 6, 7, 8, 9);

fn in_seconds(start: &DateTime, seconds: u64) -> DateTime {
    DateTime::from_unix(start.to_unix().unwrap() + seconds).unwrap()
}

hermes::ktest! {
    fn it_is_registered_by_the_device_model() {
        let device = hermes::device::get("rtc0").unwrap();
        assert!(device.is_ready());
        assert!(device.api::<&'static dyn Rtc>().is_some());
    }

    fn what_was_set_is_what_comes_back() {
        for date in [
            DateTime::new(1970, 1, 1, 0, 0, 0),
            DateTime::new(1999, 12, 31, 23, 59, 50),
            DateTime::new(2000, 2, 29, 12, 34, 56),
            DateTime::new(2024, 2, 29, 23, 0, 0),
            DateTime::new(2038, 1, 19, 3, 14, 7),
            DateTime::new(2099, 12, 31, 1, 2, 3),
        ] {
            clock().set_time(&date).unwrap();
            let got = clock().get_time().unwrap();
            let gone = got.to_unix().unwrap() - date.to_unix().unwrap();
            assert!(gone <= 5, "set {:?} and got {:?}", date, got);
            assert_eq!((got.year, got.month, got.day), (date.year, date.month, date.day));
        }
    }

    fn it_keeps_time() {
        clock().set_time(&ANY_TIME).unwrap();
        // Truncating at both ends can lose a second. A stalled machine can gain any number, up to
        // the point that makes for a clock obviously running fast.
        wait_ms(3000);
        let gone = seconds_since(&ANY_TIME);
        assert!((2..=60).contains(&gone), "{} seconds", gone);
    }

    fn it_stands_still_for_nobody() {
        clock().set_time(&ANY_TIME).unwrap();
        let mut last = ANY_TIME;
        for _ in 0..3 {
            let previous = last;
            assert!(
                wait_until(|| clock().get_time().unwrap() > previous),
                "stuck at {:?}",
                previous
            );
            last = clock().get_time().unwrap();
        }
    }

    fn a_leap_day_comes_and_goes() {
        clock().set_time(&DateTime::new(2024, 2, 28, 23, 59, 59)).unwrap();
        assert!(wait_until(|| clock().get_time().unwrap().day == 29));
        let got = clock().get_time().unwrap();
        assert_eq!((got.year, got.month, got.day), (2024, 2, 29));
        clock().set_time(&DateTime::new(2024, 2, 29, 23, 59, 59)).unwrap();
        assert!(wait_until(|| clock().get_time().unwrap().month == 3));
        let got = clock().get_time().unwrap();
        assert_eq!((got.year, got.month, got.day), (2024, 3, 1));
    }

    fn a_century_is_not_a_leap_year_but_2000_is() {
        clock().set_time(&DateTime::new(2100, 2, 28, 23, 59, 59)).unwrap();
        assert!(wait_until(|| clock().get_time().unwrap().day != 28));
        let got = clock().get_time().unwrap();
        assert_eq!((got.month, got.day), (3, 1));
        clock().set_time(&DateTime::new(2000, 2, 28, 23, 59, 59)).unwrap();
        assert!(wait_until(|| clock().get_time().unwrap().day != 28));
        let got = clock().get_time().unwrap();
        assert_eq!((got.month, got.day), (2, 29));
    }

    fn the_year_turns_over() {
        clock().set_time(&DateTime::new(2023, 12, 31, 23, 59, 59)).unwrap();
        assert!(wait_until(|| clock().get_time().unwrap().year == 2024));
        let got = clock().get_time().unwrap();
        assert_eq!((got.month, got.day), (1, 1));
    }

    fn what_isnt_a_date_is_refused() {
        clock().set_time(&ANY_TIME).unwrap();
        for bad in [
            DateTime::new(2023, 2, 29, 0, 0, 0),
            DateTime::new(2024, 13, 1, 0, 0, 0),
            DateTime::new(2024, 1, 1, 24, 0, 0),
            DateTime::new(1969, 12, 31, 23, 59, 59),
        ] {
            assert_eq!(clock().set_time(&bad), Err(RtcError::InvalidTime));
        }
        assert!(seconds_since(&ANY_TIME) < 5, "a refusal must leave the time alone");
    }

    fn an_alarm_rings_once_and_on_time() {
        fresh_alarm();
        clock().set_time(&ANY_TIME).unwrap();
        let at = in_seconds(&ANY_TIME, 2);
        clock().set_alarm(&at, on_alarm, 0x5a).unwrap();
        assert!(wait_until(|| ALARMS.load(SeqCst) != 0), "it never rang");
        assert_eq!(ALARM_ARG.load(SeqCst), 0x5a);
        let rang_at = u64::from(ALARM_SAW.load(SeqCst));
        let due = at.to_unix().unwrap();
        assert!(rang_at >= due, "rang at {}, due at {}", rang_at, due);
        assert!(rang_at <= due + 30, "rang at {}, due at {}", rang_at, due);
        wait_ms(2500);
        assert_eq!(ALARMS.load(SeqCst), 1);
    }

    fn an_alarm_doesnt_ring_again_when_its_time_comes_round() {
        fresh_alarm();
        clock().set_time(&ANY_TIME).unwrap();
        clock().set_alarm(&in_seconds(&ANY_TIME, 1), on_alarm, 0).unwrap();
        assert!(wait_until(|| ALARMS.load(SeqCst) != 0), "it never rang");
        clock().set_time(&ANY_TIME).unwrap();
        wait_ms(2500);
        assert_eq!(ALARMS.load(SeqCst), 1);
    }

    fn an_alarm_wakes_a_machine_with_nothing_to_do() {
        fresh_alarm();
        clock().set_time(&ANY_TIME).unwrap();
        clock().set_alarm(&in_seconds(&ANY_TIME, 1), on_alarm, 0).unwrap();
        let end = time::uptime_millis() + GENEROUS_MS;
        while ALARMS.load(SeqCst) == 0 && time::uptime_millis() < end {
            sleep_ms(50);
        }
        assert_eq!(ALARMS.load(SeqCst), 1);
    }

    fn an_alarm_that_has_gone_is_refused() {
        fresh_alarm();
        clock().set_time(&ANY_TIME).unwrap();
        wait_ms(10);
        assert_eq!(
            clock().set_alarm(&DateTime::new(2030, 1, 1, 0, 0, 0), on_alarm, 0),
            Err(RtcError::InPast)
        );
        assert_eq!(
            clock().set_alarm(&DateTime::new(2031, 2, 30, 0, 0, 0), on_alarm, 0),
            Err(RtcError::InvalidTime)
        );
        wait_ms(1500);
        assert_eq!(ALARMS.load(SeqCst), 0);
    }

    fn a_cancelled_alarm_doesnt_ring() {
        fresh_alarm();
        clock().set_time(&ANY_TIME).unwrap();
        clock().set_alarm(&in_seconds(&ANY_TIME, 2), on_alarm, 0).unwrap();
        clock().cancel_alarm().unwrap();
        wait_ms(3500);
        assert_eq!(ALARMS.load(SeqCst), 0);
    }

    fn a_new_alarm_replaces_the_old() {
        fresh_alarm();
        clock().set_time(&ANY_TIME).unwrap();
        clock().set_alarm(&in_seconds(&ANY_TIME, 5), on_alarm, 0).unwrap();
        clock().set_alarm(&in_seconds(&ANY_TIME, 2), on_second_alarm, 0).unwrap();
        assert!(wait_until(|| SECOND_ALARMS.load(SeqCst) != 0), "it never rang");
        wait_ms(4500);
        assert_eq!(ALARMS.load(SeqCst), 0);
        assert_eq!(SECOND_ALARMS.load(SeqCst), 1);
    }
}

#[cfg(CONFIG_MULTITHREADING)]
fn sleep_ms(ms: u64) {
    hermes::thread::sleep(ms);
}

#[cfg(not(CONFIG_MULTITHREADING))]
fn sleep_ms(ms: u64) {
    time::sleep_until(time::now() + time::millis_to_ticks(ms));
}

// With every thread waiting for ever, the kernel has no timeout of its own, so on the simulator all that
// can move time on is this device's event, and otherwise it would stop, saying nothing can happen.
#[cfg(all(CONFIG_RTC_SIM, CONFIG_MULTITHREADING))]
hermes::ktest! {
    fn with_everything_waiting_for_ever_an_alarm_still_comes() {
        fresh_alarm();
        clock().set_time(&ANY_TIME).unwrap();
        clock().set_alarm(&in_seconds(&ANY_TIME, 1), give_semaphore, 0).unwrap();
        ALARM_DONE.take(time::Timeout::Forever).unwrap();
    }
}

#[cfg(all(CONFIG_RTC_SIM, CONFIG_MULTITHREADING))]
static ALARM_DONE: hermes::sync::Semaphore = hermes::sync::Semaphore::new(0, 1);

#[cfg(all(CONFIG_RTC_SIM, CONFIG_MULTITHREADING))]
fn give_semaphore(_arg: usize) {
    ALARM_DONE.give();
}

#[cfg(CONFIG_RTC_GOLDFISH)]
hermes::ktest! {
    // The driver ignoring what comes in afterwards isn't enough: this asks the device.
    fn cancelling_stops_the_hardware() {
        const ALARM_STATUS: usize = 0x18;
        let status = (hermes_dt::labels::rtc0::REG_ADDR + ALARM_STATUS) as *const u32;
        fresh_alarm();
        clock().set_time(&ANY_TIME).unwrap();
        clock().set_alarm(&in_seconds(&ANY_TIME, 100), on_alarm, 0).unwrap();
        // SAFETY: a register of this device, at the address the devicetree gives.
        assert_eq!(unsafe { status.read_volatile() }, 1);
        clock().cancel_alarm().unwrap();
        // SAFETY: as above.
        assert_eq!(unsafe { status.read_volatile() }, 0);
    }
}

// What only some hardware has to say no to.
#[cfg(CONFIG_RTC_PL031)]
hermes::ktest! {
    fn a_32_bit_count_runs_out_in_2106() {
        clock().set_time(&ANY_TIME).unwrap();
        assert!(clock().set_time(&DateTime::new(2106, 2, 7, 6, 28, 15)).is_ok());
        assert_eq!(clock().set_time(&DateTime::new(2106, 2, 7, 6, 28, 16)), Err(RtcError::OutOfRange));
        clock().set_time(&ANY_TIME).unwrap();
        assert_eq!(
            clock().set_alarm(&DateTime::new(2200, 1, 1, 0, 0, 0), on_alarm, 0),
            Err(RtcError::OutOfRange)
        );
    }
}

#[cfg(CONFIG_RTC_MC146818)]
hermes::ktest! {
    fn an_alarm_with_no_date_cant_be_more_than_a_day_off() {
        fresh_alarm();
        clock().set_time(&ANY_TIME).unwrap();
        assert_eq!(
            clock().set_alarm(&in_seconds(&ANY_TIME, 2 * 86_400), on_alarm, 0),
            Err(RtcError::OutOfRange)
        );
    }

    fn hours_are_right_past_midday_whatever_the_format() {
        for hour in [0, 1, 11, 12, 13, 23] {
            let date = DateTime::new(2031, 5, 6, hour, 30, 0);
            clock().set_time(&date).unwrap();
            assert_eq!(clock().get_time().unwrap().hour, hour);
        }
    }
}

hermes::ktest_main!("rtc");
