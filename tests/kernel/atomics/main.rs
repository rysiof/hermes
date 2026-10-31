//! `hermes_arch_api::atomic`, on a CPU where `core` has none of it.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::{Arch, Cpu, irq};
use hermes_arch_api::atomic::*;

/// Enough interrupts that one will land inside an unprotected update, many times over.
const INTERRUPTS: u32 = 300;

static TOTAL: AtomicU32 = AtomicU32::new(0);
static BITS: AtomicU32 = AtomicU32::new(0);
static BY_INTERRUPTS: AtomicU32 = AtomicU32::new(0);

fn interrupt_counts() {
    // This handler is the only thing writing this one, and nothing can preempt it.
    BY_INTERRUPTS.store(BY_INTERRUPTS.load(SeqCst) + 1, SeqCst);
    TOTAL.fetch_add(1, SeqCst);
    BITS.fetch_or(1, SeqCst);
    let _ = TOTAL.compare_exchange(u32::MAX, 0, SeqCst, SeqCst);
}

/// Runs `body`, which adds what it returns to `TOTAL`, alongside interrupts adding to it too,
/// and checks that nothing's been lost.
fn nothing_lost(mut body: impl FnMut() -> u32) {
    TOTAL.store(0, SeqCst);
    let start = BY_INTERRUPTS.load(SeqCst);
    irq::set_test_hook(Some(interrupt_counts));
    let mut added = 0u32;
    while BY_INTERRUPTS.load(SeqCst) - start < INTERRUPTS {
        added += body();
    }
    irq::set_test_hook(None);
    let key = Cpu::irq_lock();
    let interrupts = BY_INTERRUPTS.load(SeqCst) - start;
    let total = TOTAL.load(SeqCst);
    Cpu::irq_unlock(key);
    assert_eq!(total, added + interrupts, "updates were lost");
}

hermes::ktest! {
    fn each_operation_says_what_was_there() {
        let value = AtomicU32::new(5);
        assert_eq!(value.fetch_add(3, SeqCst), 5);
        assert_eq!(value.fetch_sub(1, SeqCst), 8);
        assert_eq!(value.fetch_or(0x10, SeqCst), 7);
        assert_eq!(value.fetch_and(0x11, SeqCst), 0x17);
        assert_eq!(value.swap(9, SeqCst), 0x11);
        assert_eq!(value.compare_exchange(9, 10, SeqCst, SeqCst), Ok(9));
        assert_eq!(value.compare_exchange(9, 11, SeqCst, SeqCst), Err(10));
        assert_eq!(value.compare_exchange_weak(10, 12, SeqCst, SeqCst), Ok(10));
        assert_eq!(value.load(SeqCst), 12);
        value.store(u32::MAX, SeqCst);
        assert_eq!(value.fetch_add(1, SeqCst), u32::MAX);
        assert_eq!(value.fetch_sub(1, SeqCst), 0);
        assert_eq!(value.load(SeqCst), u32::MAX);
    }

    fn flags_swap_and_compare() {
        let flag = AtomicBool::new(false);
        assert!(!flag.swap(true, SeqCst));
        assert_eq!(flag.compare_exchange(false, true, SeqCst, SeqCst), Err(true));
        assert_eq!(flag.compare_exchange(true, false, SeqCst, SeqCst), Ok(true));
        assert!(!flag.load(SeqCst));
    }

    fn adding_alongside_interrupts_loses_nothing() {
        nothing_lost(|| {
            TOTAL.fetch_add(1, SeqCst);
            1
        });
    }

    fn compare_and_swap_alongside_interrupts_loses_nothing() {
        nothing_lost(|| {
            let mut current = TOTAL.load(SeqCst);
            while let Err(now) = TOTAL.compare_exchange_weak(current, current + 2, SeqCst, SeqCst) {
                current = now;
            }
            2
        });
    }

    fn bits_set_alongside_interrupts_stay_set() {
        BITS.store(0, SeqCst);
        let start = BY_INTERRUPTS.load(SeqCst);
        irq::set_test_hook(Some(interrupt_counts));
        while BY_INTERRUPTS.load(SeqCst) - start < INTERRUPTS {
            BITS.fetch_or(2, SeqCst);
            assert_eq!(BITS.fetch_and(!4, SeqCst) & 2, 2);
            BITS.fetch_or(4, SeqCst);
        }
        irq::set_test_hook(None);
        assert_eq!(BITS.load(SeqCst) & 1, 1);
    }
}

hermes::ktest_main!("atomics");
