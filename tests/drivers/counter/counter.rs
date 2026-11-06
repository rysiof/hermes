//! Each counter on the board, against QEMU's model of the device or the simulator's own. Every case
//! starts them over, and each counter's cases don't depend on another's. The kernel's clock is only
//! ever a rough comparison: where it counts by interrupt, a busy machine makes it lose ticks, so it
//! can say that hardly any time has gone by when plenty has, though never the other way round.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::counter::{self, Callback, Counter, CounterError};
use hermes::time;

#[cfg(CONFIG_COUNTER_CMSDK_TIMER)]
const LABELS: &[&str] = &["timer0", "timer1", "dtimer0"];
#[cfg(CONFIG_COUNTER_HPET)]
const LABELS: &[&str] = &["hpet", "pit"];
#[cfg(CONFIG_COUNTER_SIM)]
const LABELS: &[&str] = &["counter0"];

const GENEROUS_MS: u64 = 20_000;
/// An argument for an alarm that's just to be counted.
const JUST_COUNT: usize = usize::MAX;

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

static ALARMS: AtomicU32 = AtomicU32::new(0);
static ALARM_ARG: AtomicUsize = AtomicUsize::new(0);
/// The low half of what the counter said when its alarm rang.
static ALARM_READ: AtomicU32 = AtomicU32::new(0);
static WRAPS: AtomicU32 = AtomicU32::new(0);

/// `arg` is which of [`LABELS`] it's for, or something past them to read none of them.
fn on_alarm(arg: usize) {
    ALARMS.fetch_add(1, SeqCst);
    ALARM_ARG.store(arg, SeqCst);
    if let Some(label) = LABELS.get(arg) {
        ALARM_READ.store(counter::get(label).unwrap().read() as u32, SeqCst);
    }
}

fn on_wrap(_arg: usize) {
    WRAPS.fetch_add(1, SeqCst);
}

/// Back to how it was: not counting, nothing set.
fn fresh(c: &dyn Counter) {
    c.cancel_alarm().unwrap();
    c.start().unwrap();
    let _ = c.set_top_value(default_top(c), None);
    c.stop().unwrap();
    ALARMS.store(0, SeqCst);
    WRAPS.store(0, SeqCst);
}

/// All of these are 32 bits as seen from here, or an HPET's 64.
fn default_top(c: &dyn Counter) -> u64 {
    c.top_value().max(u64::from(u32::MAX))
}

fn each_counter(mut body: impl FnMut(&'static dyn Counter, &str)) {
    for label in LABELS {
        let c = counter::get(label).unwrap_or_else(|| panic!("{} isn't ready", label));
        fresh(c);
        body(c, label);
        fresh(c);
    }
}

/// Whether it can do a top of its own. An HPET's main counter can't.
fn has_settable_top(c: &dyn Counter) -> bool {
    c.top_value() != u64::MAX
}

hermes::ktest! {
    fn they_are_registered_by_the_device_model() {
        for label in LABELS {
            let device = hermes::device::get(label).unwrap();
            assert!(device.is_ready());
            assert!(device.api::<&'static dyn Counter>().is_some());
        }
    }

    fn stopped_means_stopped() {
        each_counter(|c, label| {
            let held = c.read();
            wait_ms(100);
            assert_eq!(c.read(), held, "{}", label);
        });
    }

    fn it_counts_at_the_frequency_it_says() {
        each_counter(|c, label| {
            c.start().unwrap();
            let (count, ms) = (c.read(), time::uptime_millis());
            wait_ms(500);
            let counted = c.read() - count;
            let gone = time::uptime_millis() - ms;
            let expected = c.frequency() * gone / 1000;
            assert!(
                counted >= expected / 2 && counted <= expected * 50,
                "{}: counted {} in {} ms, at {} Hz",
                label,
                counted,
                gone,
                c.frequency()
            );
        });
    }

    fn it_only_goes_up_between_wraps() {
        each_counter(|c, label| {
            c.start().unwrap();
            let mut last = c.read();
            for _ in 0..2000 {
                let now = c.read();
                assert!(now >= last, "{}: {} after {}", label, now, last);
                last = now;
            }
        });
    }

    fn it_carries_on_from_where_it_stopped() {
        each_counter(|c, label| {
            c.start().unwrap();
            wait_ms(50);
            c.stop().unwrap();
            let held = c.read();
            assert!(held > 0, "{}", label);
            wait_ms(50);
            c.start().unwrap();
            wait_ms(50);
            let later = c.read();
            assert!(later > held, "{}: {} after {}", label, later, held);
        });
    }

    fn an_alarm_rings_once_and_on_time() {
        for (index, label) in LABELS.iter().enumerate() {
            let c = counter::get(label).unwrap();
            fresh(c);
            c.start().unwrap();
            let ticks = c.frequency() / 5;
            let before = c.read();
            c.set_alarm(ticks, on_alarm, index).unwrap();
            assert!(wait_until(|| ALARMS.load(SeqCst) != 0), "{}: it never rang", label);
            assert_eq!(ALARM_ARG.load(SeqCst), index);
            let took = u64::from(ALARM_READ.load(SeqCst).wrapping_sub(before as u32));
            assert!(took >= ticks, "{}: rang after {} ticks of {}", label, took, ticks);
            // Only a machine that's stopped for ten seconds could make this any longer.
            assert!(took <= ticks + c.frequency() * 10, "{}: rang after {} ticks of {}", label, took, ticks);
            wait_ms(500);
            assert_eq!(ALARMS.load(SeqCst), 1, "{}", label);
            fresh(c);
        }
    }

    fn a_short_alarm_still_rings() {
        each_counter(|c, label| {
            c.start().unwrap();
            c.set_alarm(1, on_alarm, JUST_COUNT).unwrap();
            assert!(wait_until(|| ALARMS.load(SeqCst) != 0), "{}", label);
            wait_ms(10);
            c.set_alarm(c.frequency() / 1000 + 1, on_alarm, JUST_COUNT).unwrap();
            assert!(wait_until(|| ALARMS.load(SeqCst) == 2), "{}", label);
        });
    }

    fn an_alarm_waits_for_a_stopped_counter() {
        each_counter(|c, label| {
            c.set_alarm(c.frequency() / 50, on_alarm, JUST_COUNT).unwrap();
            wait_ms(200);
            assert_eq!(ALARMS.load(SeqCst), 0, "{}", label);
            c.start().unwrap();
            assert!(wait_until(|| ALARMS.load(SeqCst) != 0), "{}", label);
        });
    }

    fn a_cancelled_alarm_doesnt_ring() {
        each_counter(|c, label| {
            c.start().unwrap();
            c.set_alarm(c.frequency() / 10, on_alarm, JUST_COUNT).unwrap();
            c.cancel_alarm().unwrap();
            wait_ms(400);
            assert_eq!(ALARMS.load(SeqCst), 0, "{}", label);
            // And the count hasn't been disturbed.
            let was = c.read();
            wait_ms(20);
            assert!(c.read() > was, "{}", label);
        });
    }

    fn bad_alarms_are_refused() {
        each_counter(|c, label| {
            c.start().unwrap();
            assert_eq!(c.set_alarm(0, on_alarm, JUST_COUNT), Err(CounterError::Invalid), "{}", label);
            if has_settable_top(c) {
                assert_eq!(c.set_alarm(c.top_value() + 1, on_alarm, JUST_COUNT), Err(CounterError::Invalid), "{}", label);
            }
            c.set_alarm(c.frequency() * 10, on_alarm, JUST_COUNT).unwrap();
            assert_eq!(c.set_alarm(1, on_alarm, JUST_COUNT), Err(CounterError::Busy), "{}", label);
            c.cancel_alarm().unwrap();
        });
    }

    fn it_wraps_at_the_top_and_says_so() {
        each_counter(|c, label| {
            if !has_settable_top(c) {
                assert_eq!(c.set_top_value(1000, None), Err(CounterError::NotSupported), "{}", label);
                return;
            }
            let top = c.frequency() / 20;
            c.set_top_value(top, Some(Callback::new(on_wrap, 0))).unwrap();
            assert_eq!(c.top_value(), top);
            c.start().unwrap();
            let start = time::uptime_millis();
            let mut highest = 0;
            let mut wrapped_seen = false;
            let mut last = c.read();
            while time::uptime_millis() - start < 600 {
                let now = c.read();
                assert!(now <= top, "{}: {} is over the top of {}", label, now, top);
                highest = highest.max(now);
                wrapped_seen |= now < last;
                last = now;
            }
            let gone = time::uptime_millis() - start;
            let wraps = u64::from(WRAPS.load(SeqCst));
            assert!(wrapped_seen, "{}", label);
            // It reached well up towards the top, which isn't some other number.
            assert!(highest > top / 2, "{}: got to {} of {}", label, highest, top);
            assert!((gone / 100..=gone / 25 + 1).contains(&wraps), "{}: {} wraps in {} ms", label, wraps, gone);
        });
    }

    fn the_top_cant_change_under_an_alarm() {
        each_counter(|c, label| {
            if !has_settable_top(c) {
                return;
            }
            c.start().unwrap();
            c.set_alarm(c.frequency() * 10, on_alarm, JUST_COUNT).unwrap();
            assert_eq!(c.set_top_value(1000, None), Err(CounterError::Busy), "{}", label);
            c.cancel_alarm().unwrap();
            assert_eq!(c.set_top_value(0, None), Err(CounterError::Invalid), "{}", label);
        });
    }

    fn an_alarm_goes_past_a_wrap() {
        each_counter(|c, label| {
            if !has_settable_top(c) {
                return;
            }
            let top = c.frequency() / 10;
            c.set_top_value(top, Some(Callback::new(on_wrap, 0))).unwrap();
            c.start().unwrap();
            assert!(wait_until(|| c.read() > top / 2), "{}", label);
            // Well over what's left before this wrap, but still within one trip round.
            c.set_alarm(top * 9 / 10, on_alarm, JUST_COUNT).unwrap();
            let wraps_then = WRAPS.load(SeqCst);
            assert!(wait_until(|| ALARMS.load(SeqCst) != 0), "{}", label);
            assert!(WRAPS.load(SeqCst) > wraps_then, "{}: the alarm came before the wrap", label);
            // And wrapping goes on as it was, with the alarm gone.
            let wraps_then = WRAPS.load(SeqCst);
            assert!(wait_until(|| WRAPS.load(SeqCst) > wraps_then + 2), "{}", label);
        });
    }

    fn a_new_top_starts_from_zero() {
        each_counter(|c, label| {
            if !has_settable_top(c) {
                return;
            }
            c.start().unwrap();
            wait_ms(20);
            c.stop().unwrap();
            let top = c.frequency() * 100;
            c.set_top_value(top.min(u64::from(u32::MAX) - 1), None).unwrap();
            let was = c.read();
            assert!(was < c.frequency() / 100, "{}: {}", label, was);
        });
    }
}

// A handler held off finds the hardware already well into its next period, and a count read meanwhile
// has to take that into account. Time doesn't move on the simulator with interrupts masked.
#[cfg(not(CONFIG_ARCH_POSIX))]
hermes::ktest! {
    fn a_count_held_up_by_masked_interrupts_goes_on_counting() {
        use hermes::{Arch, Cpu};
        each_counter(|c, label| {
            c.start().unwrap();
            let ticks = c.frequency() / 100;
            let before = c.read();
            c.set_alarm(ticks, on_alarm, JUST_COUNT).unwrap();
            let key = Cpu::irq_lock();
            let target = before + ticks * 3 / 2;
            let mut last = before;
            let mut reads = 0;
            while last < target && reads < 20_000_000 {
                let now = c.read();
                assert!(now >= last, "{}: {} after {}", label, now, last);
                last = now;
                reads += 1;
            }
            Cpu::irq_unlock(key);
            assert!(last >= target, "{}: stuck at {}, on the way to {}", label, last, target);
            assert!(wait_until(|| ALARMS.load(SeqCst) != 0), "{}", label);
        });
    }
}

// A counter's own word for how long it took proves little. Here another, on different hardware, says.
#[cfg(any(CONFIG_COUNTER_CMSDK_TIMER, CONFIG_COUNTER_HPET))]
hermes::ktest! {
    fn another_counter_agrees_about_how_long_things_take() {
        // Each with one that isn't built on the same hardware, by its index in `LABELS`.
        #[cfg(CONFIG_COUNTER_CMSDK_TIMER)]
        const PAIRS: &[(usize, usize)] = &[(0, 2), (1, 2), (2, 0)];
        #[cfg(CONFIG_COUNTER_HPET)]
        const PAIRS: &[(usize, usize)] = &[(1, 0), (0, 1)];
        for &(subject, witness) in PAIRS {
            let (label, c) = (LABELS[subject], counter::get(LABELS[subject]).unwrap());
            let w = counter::get(LABELS[witness]).unwrap();
            fresh(c);
            fresh(w);
            c.start().unwrap();
            w.start().unwrap();
            // A millisecond and a bit, then what takes more than one period of a short counter.
            for ticks in [c.frequency() / 1000 + 37, c.frequency() / 5 + 37] {
                ALARMS.store(0, SeqCst);
                let before = w.read();
                c.set_alarm(ticks, on_alarm, witness).unwrap();
                assert!(wait_until(|| ALARMS.load(SeqCst) != 0), "{}", label);
                let took = u64::from(ALARM_READ.load(SeqCst).wrapping_sub(before as u32));
                // In the witness's ticks. It can be late, but it can't be early, beyond rounding.
                let due = ticks * w.frequency() / c.frequency();
                assert!(took >= due - due / 20, "{}: {} ticks by {}, due at {}", label, took, LABELS[witness], due);
            }
            // And in the long run, both ways, as a busy machine holds up both alike.
            let (count, witnessed) = (c.read(), w.read());
            wait_ms(500);
            let counted = (c.read() - count) * 1_000_000 / c.frequency();
            let seen = (w.read() - witnessed) * 1_000_000 / w.frequency();
            assert!(
                counted > seen * 4 / 5 && counted < seen * 6 / 5,
                "{}: {} us, by {}: {} us",
                label,
                counted,
                LABELS[witness],
                seen
            );
            fresh(c);
            fresh(w);
        }
    }
}

// Virtual time only moves by jumping to the next event when there's nothing to do, so this is where a
// jump that went straight past a device's event would show: it would ring, but far too late.
#[cfg(CONFIG_COUNTER_SIM)]
hermes::ktest! {
    fn idling_stops_at_an_alarm_rather_than_going_past_it() {
        let c = counter::get("counter0").unwrap();
        fresh(c);
        c.start().unwrap();
        let before = c.read();
        c.set_alarm(10, on_alarm, 0).unwrap();
        sleep_ms(100_000);
        assert_eq!(ALARMS.load(SeqCst), 1);
        let took = u64::from(ALARM_READ.load(SeqCst).wrapping_sub(before as u32));
        assert!((10..=12).contains(&took), "rang after {} ticks", took);
        fresh(c);
    }
}

#[cfg(all(CONFIG_COUNTER_SIM, CONFIG_MULTITHREADING))]
fn sleep_ms(ms: u64) {
    hermes::thread::sleep(ms);
}

#[cfg(all(CONFIG_COUNTER_SIM, not(CONFIG_MULTITHREADING)))]
fn sleep_ms(ms: u64) {
    time::sleep_until(time::now() + time::millis_to_ticks(ms));
}

// The hardware on boards with more than one.
#[cfg(any(CONFIG_COUNTER_CMSDK_TIMER, CONFIG_COUNTER_HPET))]
hermes::ktest! {
    fn counters_dont_disturb_each_other() {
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
        assert!(b.read() != 0);
        fresh(a);
        fresh(b);
    }
}

#[cfg(CONFIG_COUNTER_I8254)]
hermes::ktest! {
    fn a_16_bit_counter_counts_a_long_way() {
        let c = counter::get("pit").unwrap();
        fresh(c);
        assert!(c.top_value() > 0xffff);
        c.start().unwrap();
        let start = time::uptime_millis();
        // Over six times the most that its hardware holds.
        let ticks = 400_000;
        let before = c.read();
        c.set_alarm(ticks, on_alarm, JUST_COUNT).unwrap();
        let mut last = before;
        while ALARMS.load(SeqCst) == 0 {
            assert!(time::uptime_millis() - start < GENEROUS_MS, "it never rang");
            let now = c.read();
            assert!(now >= last, "{} after {}", now, last);
            last = now;
        }
        assert!(c.read() - before >= ticks);
        fresh(c);
    }
}

#[cfg(CONFIG_COUNTER_HPET)]
hermes::ktest! {
    fn the_hpet_is_as_the_machine_says() {
        let c = counter::get("hpet").unwrap();
        // QEMU's period is 10 ns exactly.
        assert_eq!(c.frequency(), 100_000_000);
    }
}

hermes::ktest_main!("counter");
