//! Time finer than a millisecond: microsecond sleeps, timeouts and periodic timers, and spinning on the
//! timer's counter. `micros.conf` runs it at 100,000 ticks a second, ten microseconds each, which a
//! tickless kernel pays for only in arithmetic.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use core::time::Duration;
use hermes::sync::{Semaphore, Timer};
use hermes::time::{self, Timeout};
use hermes::{Arch, Cpu, println, thread};

const TICK_HZ: u64 = hermes_config::SYS_CLOCK_TICKS_PER_SEC as u64;
/// How far past what was asked a wait may run before it's taken as broken, not as QEMU being slow.
const LATE_GATE_US: u64 = 100_000;

fn elapsed_us(start: u64) -> u64 {
    time::cycles_to_micros(time::cycles() - start)
}

static EXPIRIES: AtomicU32 = AtomicU32::new(0);

static FIRST_TICK: AtomicU32 = AtomicU32::new(0);
static LAST_TICK: AtomicU32 = AtomicU32::new(0);

fn count_expiry() {
    let n = EXPIRIES.load(SeqCst);
    let tick = time::now() as u32;
    if n == 0 {
        FIRST_TICK.store(tick, SeqCst);
    }
    LAST_TICK.store(tick, SeqCst);
    EXPIRIES.store(n + 1, SeqCst);
}

static PERIODIC: Timer = Timer::new(Some(count_expiry));
static ALARMS: Timer = Timer::new(None);

hermes::ktest! {
    // verifies: HRM-TIME-002
    fn durations_round_up_to_whole_ticks() {
        assert_eq!(TICK_HZ, 100_000, "micros.conf sets the rate");
        assert_eq!(Timeout::from_micros(10), Timeout::Ticks(1));
        assert_eq!(Timeout::from_micros(11), Timeout::Ticks(2));
        assert_eq!(Timeout::from_micros(0), Timeout::Ticks(0));
        assert_eq!(Timeout::from_duration(Duration::from_nanos(1)), Timeout::Ticks(1));
        assert_eq!(Timeout::from(Duration::from_millis(3)), Timeout::from_millis(3));
        assert_eq!(Timeout::from_micros(u64::MAX), Timeout::Ticks(u64::MAX / 10 + 1));
        assert_eq!(time::micros_to_ticks(1_000_000), TICK_HZ);
        assert_eq!(time::ticks_to_micros(25), 250);
    }

    // verifies: HRM-TIME-002
    fn a_microsecond_sleep_is_never_short() {
        for us in [15, 50, 120, 1000, 2500] {
            let start = time::cycles();
            time::sleep_us(us);
            let slept = elapsed_us(start);
            println!("sleep_us({us}) took {slept} us");
            assert!(slept >= us, "sleep_us({us}) took {slept} us");
            assert!(slept <= us + LATE_GATE_US, "sleep_us({us}) took {slept} us");
        }
        let start = time::cycles();
        time::sleep_for(Duration::from_micros(333));
        assert!(elapsed_us(start) >= 333);
    }

    fn a_busy_wait_spins_for_as_long_as_asked() {
        for us in [1, 10, 100, 2000] {
            let start = time::cycles();
            time::busy_wait_us(us);
            let waited = elapsed_us(start);
            assert!(waited >= us, "busy_wait_us({us}) took {waited} us");
            assert!(waited <= us + LATE_GATE_US, "busy_wait_us({us}) took {waited} us");
        }
        // With interrupts masked, too, which is what it's for. Not on the simulator, where time only
        // passes as interrupts are let in.
        if !hermes_config::ARCH_POSIX {
            let start = time::cycles();
            let key = Cpu::irq_lock();
            time::busy_wait(Duration::from_micros(300));
            Cpu::irq_unlock(key);
            assert!(elapsed_us(start) >= 300);
        }
    }

    // verifies: HRM-TIME-002
    fn a_microsecond_timeout_times_out_in_time() {
        static NEVER: Semaphore = Semaphore::new(0, 1);
        let start = time::cycles();
        assert!(NEVER.take(Timeout::from_micros(400)).is_err());
        let waited = elapsed_us(start);
        // Counted from the start of the tick it began in, as a timeout in ticks always is.
        assert!(waited + 10 >= 400, "{waited} us");
        assert!(waited <= 400 + LATE_GATE_US, "{waited} us");
    }

    fn a_microsecond_period_comes_round_as_often_as_asked() {
        EXPIRIES.store(0, SeqCst);
        let period = time::micros_to_ticks(250);
        let start = time::now();
        PERIODIC.start_us(250, 250).unwrap();
        thread::sleep(100);
        PERIODIC.stop();
        let count = u64::from(EXPIRIES.load(SeqCst));
        let (first, last) = (u64::from(FIRST_TICK.load(SeqCst)), u64::from(LAST_TICK.load(SeqCst)));
        println!(
            "a 250 us timer came round {count} times in {} us, from tick {first} to {last}, started at {start}",
            time::ticks_to_micros(last - first),
        );
        // Kept to its deadlines, so however late each one is, it doesn't drift: the count is how many
        // deadlines, `start` plus whole periods, had come by the last. One that rearmed from when it ran
        // would lose a few percent at least. Up to the last expiry, as QEMU can be held up anywhere, such
        // as just after the stop; and from `start`, not the first, as QEMU held up before the first makes
        // it late, and the deadlines it missed come at once after it, all as late as it.
        let expected = (last - start) / period;
        assert!(
            count.abs_diff(expected) <= expected / 50 + 2,
            "{count} expiries by tick {last}, of deadlines every {period} from {start} (first ran at {first})"
        );
    }

    fn sleeping_until_each_deadline_keeps_to_them() {
        let period = time::micros_to_ticks(500);
        let first = time::now() + period;
        let mut tick = first;
        for _ in 0..100 {
            thread::sleep_until(tick);
            assert!(time::now() >= tick);
            tick += period;
        }
        let late = time::now() - (tick - period);
        assert!(time::ticks_to_micros(late) <= LATE_GATE_US, "{late} ticks late at the end");
    }

    // verifies: HRM-TIME-002
    fn a_sleep_waits_for_the_first_tick_after_it_ends() {
        for us in [1, 7, 10, 15, 333, 1_000] {
            for _ in 0..20 {
                let at = time::cycles() + time::micros_to_cycles(us);
                let tick = time::tick_after_us(us);
                assert!(time::cycles_at_tick(tick) >= at, "tick_after_us({us}) begins before then");
                assert!(time::cycles_at_tick(tick.saturating_sub(1)) < at + time::micros_to_cycles(5_000));
            }
        }
    }

    // verifies: HRM-TIME-001
    fn the_clock_never_goes_back_while_alarms_are_set() {
        // A timer started sets an alarm, which on SysTick can start the counter again: read straight
        // after, it mustn't look like the end of a period.
        let mut last = time::cycles();
        for i in 0..300 {
            ALARMS.start_us(200 + (i * 37) % 700, 0).unwrap();
            for _ in 0..3 {
                let now = time::cycles();
                assert!(now >= last, "back from {last} to {now}");
                assert!(time::cycles_to_micros(now - last) < 100_000, "jumped from {last} to {now}");
                last = now;
            }
        }
        ALARMS.stop();
    }

    // verifies: HRM-TIME-001
    fn the_counter_and_the_ticks_agree() {
        for _ in 0..1000 {
            let ticks = time::now();
            let micros = time::uptime_micros();
            let after = time::now();
            assert!(time::ticks_to_micros(ticks) <= micros + 10);
            assert!(micros <= time::ticks_to_micros(after + 1));
        }
        let a = time::uptime();
        let b = time::uptime();
        assert!(b >= a);
    }
}

hermes::ktest_main!("micros");
