//! A tickless kernel hears from its timer only when something's due, and when the timer's width needs
//! it to keep count, so an idle second is a handful of interrupts. Without `CONFIG_TICKLESS_KERNEL`
//! it's one every tick, which `tickful.conf` checks the same source against.
#![no_std]
#![no_main]

use hermes::println;
use hermes::thread::sleep;
use hermes::time::{self, Timeout};

const TICK_HZ: u32 = hermes_config::SYS_CLOCK_TICKS_PER_SEC;

/// The most interrupts a sleep of `ms` may take, where `least` is right for a slow counter: SysTick has to be
/// heard from at each of its reloads, every 2^24 counts, to keep count, which is more at 80 or 168 MHz, as the
/// real boards on QEMU have it (§7.62). With the wake-up, and one for where in a reload the sleep starts.
fn most_interrupts(ms: u64, least: u32) -> u32 {
    if !hermes_config::TIMER_SYSTICK {
        return least;
    }
    let reloads = (time::cycles_per_sec() * ms).div_ceil(1000 << 24) as u32;
    (2 + reloads).max(least)
}

/// The interrupts a sleep of `ms` took, from just after the tick it started in.
fn interrupts_during(ms: u64) -> u32 {
    // Starting at the start of a tick, so that the count doesn't depend on how far into one this is.
    let tick = time::now();
    while time::now() == tick {}
    let before = time::timer_interrupts();
    sleep(ms);
    time::timer_interrupts().wrapping_sub(before)
}

hermes::ktest! {
    fn an_idle_second_takes_a_handful_of_timer_interrupts() {
        // QEMU held up by the host across a reload, or while an alarm's set, has SysTick's clock start
        // the counter again, and that's an interrupt or two more, as `kcore::clock`'s tests have it. A
        // tick every tick is hundreds, every time, so a second with a few too many is tried again.
        let most = most_interrupts(1000, 4);
        let mut count = interrupts_during(1000);
        for _ in 0..2 {
            if !hermes_config::TICKLESS_KERNEL || count <= most {
                break;
            }
            println!("{count} interrupts in an idle second; again");
            count = interrupts_during(1000);
        }
        println!(
            "tickless={}: timer interrupts in an idle second: {}, on a counter at {} Hz",
            hermes_config::TICKLESS_KERNEL,
            count,
            time::cycles_per_sec()
        );
        if hermes_config::TICKLESS_KERNEL {
            // The wake-up, and the timer's own: SysTick reloads every 2^24 counts, 0.52 s at 32 MHz.
            assert!(count <= most, "{count} interrupts, of {most} at most");
            assert!(count >= 1);
        } else {
            // An interrupt late past the next tick asks for the one after, so a slow emulator sees
            // fewer, but never more.
            assert!(count >= TICK_HZ / 2, "{count} interrupts");
            assert!(count <= TICK_HZ * 11 / 10 + 5, "{count} interrupts");
        }
    }

    fn a_short_sleep_is_one_interrupt() {
        let start = time::uptime_micros();
        let count = interrupts_during(20);
        // And it comes when asked: a timer that waited for its own next interrupt would be late by up
        // to two thirds of a second. Generous, for a busy host.
        let slept = time::uptime_micros() - start;
        assert!(slept < 300_000, "a 20 ms sleep took {slept} us");
        // The wake-up, and perhaps the timer's own reload or the end of the slice it was sleeping in.
        if hermes_config::TICKLESS_KERNEL {
            assert!(count <= 3, "{count} interrupts");
        } else {
            assert!(count >= 10 * TICK_HZ / 1000, "{count} interrupts");
        }
    }

    fn a_wait_that_times_out_is_one_interrupt() {
        static NEVER: hermes::sync::Semaphore = hermes::sync::Semaphore::new(0, 1);
        let tick = time::now();
        while time::now() == tick {}
        let before = time::timer_interrupts();
        assert!(NEVER.take(Timeout::from_millis(300)).is_err());
        let count = time::timer_interrupts().wrapping_sub(before);
        if hermes_config::TICKLESS_KERNEL {
            let most = most_interrupts(300, 3);
            assert!(count <= most, "{count} interrupts, of {most} at most");
        }
    }

    fn time_still_goes_by_at_the_right_rate() {
        // Tickless, nothing counts ticks: they're read from the counter. A second asleep is a second.
        // The two clocks are read one after the other, so QEMU held up by the host between the reads puts
        // the hold-up in one and not the other. A pair of reads that far apart is taken again.
        let read = || {
            for _ in 0..10 {
                let before = time::uptime_micros();
                let ticks = time::now();
                if time::uptime_micros() - before < 1_000 {
                    return (before, ticks);
                }
            }
            panic!("never two reads of the clock within a millisecond");
        };
        let (start, ticks) = read();
        sleep(500);
        let (end, end_ticks) = read();
        let slept = end - start;
        let slept_ticks = end_ticks - ticks;
        assert!(slept >= 499_000, "{slept} us");
        assert!(slept_ticks >= time::millis_to_ticks(499), "{slept_ticks} ticks");
        let micros = time::ticks_to_micros(slept_ticks);
        assert!(micros.abs_diff(slept) <= 2_000, "{micros} us by ticks, {slept} by the counter");
    }
}

hermes::ktest_main!("tickless");
