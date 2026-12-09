//! The nRF51's TIMER1 and TIMER2 as counters, under QEMU's model, `nrf51_timer`, on the micro:bit, with TIMER0
//! the kernel's clock. Each is 16 bits, as on the part, so each goes round in seconds or less, and every
//! difference of counts here is taken round its top. The kernel's clock is the comparison, on other hardware:
//! it can only lose ticks, never gain them, so time it says has gone by has.
//!
//! The M0 has no read-modify-write atomics: what a callback counts it only loads and stores, as only it writes.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::counter::{self, Callback, Counter, CounterError};
use hermes::time;

const LABELS: [&str; 2] = ["timer1", "timer2"];
const GENEROUS_MS: u64 = 10_000;
const JUST_COUNT: usize = usize::MAX;

static ALARMS: AtomicU32 = AtomicU32::new(0);
static ALARM_ARG: AtomicUsize = AtomicUsize::new(0);
static ALARM_READ: AtomicU32 = AtomicU32::new(0);
static WRAPS: AtomicU32 = AtomicU32::new(0);

fn bump(counter: &AtomicU32) {
    counter.store(counter.load(SeqCst) + 1, SeqCst);
}

fn on_alarm(arg: usize) {
    if let Some(label) = LABELS.get(arg) {
        ALARM_READ.store(counter::get(label).unwrap().read() as u32, SeqCst);
    }
    ALARM_ARG.store(arg, SeqCst);
    bump(&ALARMS);
}

fn on_wrap(_arg: usize) {
    bump(&WRAPS);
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

/// Ticks from `from` to `to`, round the counter's top.
fn since(c: &dyn Counter, from: u64, to: u64) -> u64 {
    let period = c.top_value() + 1;
    (to + period - from) % period
}

/// Not counting, nothing set, at its widest.
fn fresh(c: &dyn Counter) {
    c.cancel_alarm().unwrap();
    c.stop().unwrap();
    c.set_top_value(0xffff, None).unwrap();
    ALARMS.store(0, SeqCst);
    WRAPS.store(0, SeqCst);
}

fn each_counter(mut body: impl FnMut(&'static dyn Counter, usize)) {
    for (index, label) in LABELS.iter().enumerate() {
        let c = counter::get(label).unwrap_or_else(|| panic!("{label} isn't ready"));
        fresh(c);
        body(c, index);
        fresh(c);
    }
}

hermes::ktest! {
    fn each_is_a_16_bit_counter_at_its_prescalers_rate_and_the_clock_is_not_one() {
        assert!(counter::get("timer0").is_none(), "the kernel's clock isn't a counter");
        let rates = [31_250, 125_000];
        each_counter(|c, index| {
            assert_eq!(c.top_value(), 0xffff, "{}", LABELS[index]);
            assert_eq!(c.frequency(), rates[index]);
            assert_eq!(c.set_top_value(0x1_0000, None), Err(CounterError::Invalid));
            assert_eq!(c.set_top_value(0, None), Err(CounterError::Invalid));
        });
    }

    fn stopped_means_stopped_and_it_carries_on_from_there() {
        each_counter(|c, index| {
            let held = c.read();
            wait_ms(50);
            assert_eq!(c.read(), held, "{}", LABELS[index]);
            c.start().unwrap();
            wait_ms(20);
            c.stop().unwrap();
            let held = c.read();
            assert!(held > 0, "{}", LABELS[index]);
            wait_ms(50);
            assert_eq!(c.read(), held);
            c.start().unwrap();
            wait_ms(20);
            assert!(since(c, held, c.read()) > 0, "{}", LABELS[index]);
        });
    }

    fn it_counts_at_the_rate_it_says() {
        each_counter(|c, index| {
            c.start().unwrap();
            let (count, ms) = (c.read(), time::uptime_millis());
            // Under the shorter's half a second round.
            wait_ms(300);
            let counted = since(c, count, c.read());
            let gone = time::uptime_millis() - ms;
            let expected = c.frequency() * gone / 1000;
            assert!(
                counted >= expected * 9 / 10 && counted <= expected * 3 / 2,
                "{}: counted {counted} in {gone} ms at {} Hz",
                LABELS[index],
                c.frequency()
            );
        });
    }

    fn an_alarm_rings_once_and_on_time() {
        each_counter(|c, index| {
            c.start().unwrap();
            let ticks = c.frequency() / 10;
            let before = c.read();
            c.set_alarm(ticks, on_alarm, index).unwrap();
            assert_eq!(c.set_alarm(1, on_alarm, JUST_COUNT), Err(CounterError::Busy));
            assert!(wait_until(|| ALARMS.load(SeqCst) != 0), "{}: it never rang", LABELS[index]);
            assert_eq!(ALARM_ARG.load(SeqCst), index);
            let took = since(c, before, u64::from(ALARM_READ.load(SeqCst)));
            assert!(took >= ticks, "{}: rang after {took} ticks of {ticks}", LABELS[index]);
            assert!(took <= ticks + c.frequency() / 10, "{}: rang after {took} ticks of {ticks}", LABELS[index]);
            // Round once more and it doesn't ring again.
            wait_ms(c.top_value() * 1000 / c.frequency() + 100);
            assert_eq!(ALARMS.load(SeqCst), 1, "{}", LABELS[index]);
        });
    }

    fn short_alarms_still_ring() {
        each_counter(|c, index| {
            c.start().unwrap();
            c.set_alarm(1, on_alarm, JUST_COUNT).unwrap();
            assert!(wait_until(|| ALARMS.load(SeqCst) == 1), "{}", LABELS[index]);
            c.set_alarm(c.frequency() / 1000 + 1, on_alarm, JUST_COUNT).unwrap();
            assert!(wait_until(|| ALARMS.load(SeqCst) == 2), "{}", LABELS[index]);
        });
    }

    fn an_alarm_waits_for_a_stopped_counter_and_a_cancelled_one_never_rings() {
        each_counter(|c, index| {
            c.set_alarm(c.frequency() / 50, on_alarm, JUST_COUNT).unwrap();
            wait_ms(100);
            assert_eq!(ALARMS.load(SeqCst), 0, "{}", LABELS[index]);
            c.start().unwrap();
            assert!(wait_until(|| ALARMS.load(SeqCst) == 1), "{}", LABELS[index]);
            c.set_alarm(c.frequency() / 20, on_alarm, JUST_COUNT).unwrap();
            c.cancel_alarm().unwrap();
            wait_ms(c.top_value() * 1000 / c.frequency() + 100);
            assert_eq!(ALARMS.load(SeqCst), 1, "{}", LABELS[index]);
        });
    }

    fn bad_alarms_are_refused_and_the_top_cant_change_under_one() {
        each_counter(|c, _| {
            assert_eq!(c.set_alarm(0, on_alarm, JUST_COUNT), Err(CounterError::Invalid));
            assert_eq!(c.set_alarm(0x1_0000, on_alarm, JUST_COUNT), Err(CounterError::Invalid));
            c.set_alarm(1000, on_alarm, JUST_COUNT).unwrap();
            assert_eq!(c.set_top_value(1000, None), Err(CounterError::Busy));
            c.cancel_alarm().unwrap();
            c.set_top_value(1000, None).unwrap();
            assert_eq!(c.set_alarm(1001, on_alarm, JUST_COUNT), Err(CounterError::Invalid));
        });
    }

    fn it_wraps_at_its_top_and_says_so() {
        each_counter(|c, index| {
            let top = c.frequency() / 20;
            c.set_top_value(top, Some(Callback::new(on_wrap, 0))).unwrap();
            assert_eq!(c.top_value(), top);
            c.start().unwrap();
            let start = time::uptime_millis();
            let (mut highest, mut seen_wrap, mut last) = (0, false, c.read());
            while time::uptime_millis() - start < 600 {
                let now = c.read();
                assert!(now <= top, "{}: {now} is over the top of {top}", LABELS[index]);
                highest = highest.max(now);
                seen_wrap |= now < last;
                last = now;
            }
            let gone = time::uptime_millis() - start;
            let wraps = u64::from(WRAPS.load(SeqCst));
            assert!(seen_wrap, "{}", LABELS[index]);
            assert!(highest > top * 9 / 10, "{}: got to {highest} of {top}", LABELS[index]);
            // The top itself is a count, for 32 us a time on the slower, which a dozen times round can't all miss:
            // QEMU's clear in the same tick would take it away without the node's word for it.
            if index == 0 {
                assert_eq!(highest, top, "{}: the top was never counted", LABELS[index]);
            }
            // One every 50 ms.
            assert!((gone / 60..=gone / 40 + 1).contains(&wraps), "{}: {wraps} wraps in {gone} ms", LABELS[index]);
        });
    }

    fn an_alarm_goes_past_a_wrap() {
        each_counter(|c, index| {
            let top = c.frequency() / 10;
            c.set_top_value(top, Some(Callback::new(on_wrap, 0))).unwrap();
            c.start().unwrap();
            assert!(wait_until(|| c.read() > top / 2), "{}", LABELS[index]);
            let before = c.read();
            let wraps_then = WRAPS.load(SeqCst);
            c.set_alarm(top * 9 / 10, on_alarm, index).unwrap();
            assert!(wait_until(|| ALARMS.load(SeqCst) != 0), "{}", LABELS[index]);
            assert!(WRAPS.load(SeqCst) > wraps_then, "{}: the alarm came before the wrap", LABELS[index]);
            let took = since(c, before, u64::from(ALARM_READ.load(SeqCst)));
            assert!(took >= top * 9 / 10, "{}: rang after {took}", LABELS[index]);
        });
    }

    fn a_new_top_starts_from_zero() {
        each_counter(|c, index| {
            c.start().unwrap();
            wait_ms(30);
            c.stop().unwrap();
            assert!(c.read() > 100, "{}", LABELS[index]);
            c.set_top_value(50_000, None).unwrap();
            assert_eq!(c.read(), 0, "{}", LABELS[index]);
        });
    }

    fn the_two_dont_disturb_each_other() {
        let a = counter::get(LABELS[0]).unwrap();
        let b = counter::get(LABELS[1]).unwrap();
        fresh(a);
        fresh(b);
        a.start().unwrap();
        let held = b.read();
        a.set_alarm(a.frequency() / 20, on_alarm, JUST_COUNT).unwrap();
        assert!(wait_until(|| ALARMS.load(SeqCst) == 1));
        assert_eq!(b.read(), held, "a stopped counter moved");
        b.start().unwrap();
        a.stop().unwrap();
        let held = a.read();
        wait_ms(50);
        assert_eq!(a.read(), held);
        assert_ne!(b.read(), held);
        fresh(a);
        fresh(b);
    }
}

hermes::ktest_main!("nrf_counter");
