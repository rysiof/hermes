//! Cycle-accurate measurement, on whichever counter each board has.
#![no_std]
#![no_main]

use hermes::irq;
use hermes::sync::{Semaphore, SpinLock};
use hermes::time::{self, Timeout, millis_to_ticks};
use hermes::timing::{self, Stopwatch, counter, cycles_between};

/// Spins for this much of the kernel's clock, which moves on all boards while spinning.
fn spin_ms(ms: u64) {
    let until = time::now() + millis_to_ticks(ms);
    while time::now() < until {
        core::hint::spin_loop();
    }
}

hermes::ktest! {
    fn the_counter_moves_and_goes_forward() {
        let first = counter();
        spin_ms(5);
        let second = counter();
        let cycles = cycles_between(first, second);
        assert!(cycles > 0, "stuck");
        spin_ms(5);
        let third = counter();
        assert!(cycles_between(first, third) > cycles);
        assert_eq!(cycles_between(first, first), 0);
    }
}

hermes::ktest! {
    // That's what this is for, as opposed to the kernel's clock. Within one tick the count has moved,
    // and the moment a tick goes by isn't what moved it.
    fn it_sees_finer_than_a_tick() {
        let mut changes_within_a_tick = 0;
        for _ in 0..200 {
            let tick = time::now();
            let first = counter();
            let mut second = first;
            for _ in 0..1000 {
                // On the simulator, taking the lock is what a step is.
                let _ = time::now();
                second = counter();
                if second != first {
                    break;
                }
            }
            if time::now() == tick && cycles_between(first, second) > 0 {
                changes_within_a_tick += 1;
            }
            if changes_within_a_tick > 3 {
                return;
            }
        }
        panic!("no change within a tick");
    }
}

hermes::ktest! {
    // Against the clock it was measured with. The wide range is for a host stalling QEMU, as a board
    // that counts ticks by interrupt then loses some, and thinks the counter's faster than it is.
    fn frequency_turns_cycles_into_time() {
        assert!(timing::frequency() > 0);
        assert_eq!(timing::frequency(), timing::frequency());
        let watch = Stopwatch::start();
        spin_ms(30);
        let nanoseconds = watch.nanoseconds();
        assert!(nanoseconds >= 3_000_000, "{}", nanoseconds);
        assert!(nanoseconds < 3_000_000_000, "{}", nanoseconds);
        assert_eq!(timing::cycles_to_nanoseconds(0), 0);
    }
}

hermes::ktest! {
    fn it_works_in_an_interrupt_handler() {
        static DONE: Semaphore = Semaphore::new(0, 1);
        fn handler() {
            let watch = Stopwatch::start();
            let mut moved = false;
            for _ in 0..1_000_000 {
                core::hint::spin_loop();
                if watch.cycles() > 0 {
                    moved = true;
                    break;
                }
            }
            // The simulator's only count is of steps, which interrupt handlers aren't made of.
            assert!(moved || hermes_config::ARCH_POSIX);
            DONE.give();
        }
        irq::connect(irq::SOFT_LINE, 1, handler).unwrap();
        irq::raise_soft();
        DONE.take(Timeout::Ticks(millis_to_ticks(10_000))).unwrap();
        irq::disconnect(irq::SOFT_LINE);
    }
}

hermes::ktest! {
    // With a tick arriving unserved, there's a moment the counter has gone back to its reload value and
    // the kernel hasn't counted that tick. And past the first, the flag can't say how many went by, so
    // the counter wraps with nothing to show for it. Masked for three ticks, it has to get through both.
    fn it_goes_forward_with_interrupts_masked_across_a_tick() {
        static MASK: SpinLock<()> = SpinLock::new(());
        // The simulator's count doesn't move with interrupts masked.
        if hermes_config::ARCH_POSIX {
            return;
        }
        let three_ticks = timing::frequency() * 3 / hermes_drivers::timer::TICK_HZ;
        let guard = MASK.lock();
        let start = counter();
        let mut last = start;
        while cycles_between(start, last) < three_ticks {
            let reading = counter();
            // A jump backwards looks like an enormous one forwards, of nearly the whole counter. A
            // host stalling QEMU makes real ones forwards, of milliseconds or more.
            let moved = cycles_between(last, reading);
            assert!(moved < 1 << 31, "went backwards, or by {} cycles", moved);
            last = reading;
        }
        drop(guard);
    }
}

hermes::ktest_main!("timing");
