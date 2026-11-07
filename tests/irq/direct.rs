//! Direct interrupts, `irq::connect_direct`: the handler is the line's entry in the vector table, so the
//! hardware calls it with none of the kernel's common handler in between. That handler runs the test
//! hook of `IRQ_TEST_HOOK` for every interrupt it takes, which here counts those of the direct line: it
//! stays at 0 for a direct handler, and counts one for the same line connected the ordinary way.
#![no_std]
#![no_main]

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::{Arch, Cpu, irq};

/// The Software Trigger Interrupt Register: writing a line's number makes it pending.
const STIR: *mut u32 = 0xe000_ef00 as *mut u32;

/// A line no device on any of these boards has.
const LINE: u32 = 27;

/// The interrupts of `LINE` that went through the kernel's common handler.
static THROUGH_THE_WRAPPER: AtomicU32 = AtomicU32::new(0);
static DIRECT_RAN: AtomicU32 = AtomicU32::new(0);
static ORDINARY_RAN: AtomicU32 = AtomicU32::new(0);
static IN_ISR: AtomicBool = AtomicBool::new(false);
/// Whether the waking handler asks for a reschedule on its way out.
static ASK: AtomicBool = AtomicBool::new(false);

static WAKE: Semaphore = Semaphore::new(0, 1);
static WOKEN: AtomicU32 = AtomicU32::new(0);

const THREAD_STACK: usize = 2048;

fn waiter() {
    loop {
        WAKE.take(Timeout::Forever).unwrap();
        WOKEN.fetch_add(1, SeqCst);
    }
}

// Ahead of the test's own thread, so that it runs as soon as it may.
hermes::thread!(WAITER, stack = THREAD_STACK, priority = 2, waiter);

fn count_the_wrappers_interrupts() {
    if hermes_arch::active_irq_line() == LINE {
        THROUGH_THE_WRAPPER.fetch_add(1, SeqCst);
    }
}

hermes::isr_direct_declare!(fn counted() -> bool {
    IN_ISR.store(irq::in_isr(), SeqCst);
    DIRECT_RAN.fetch_add(1, SeqCst);
    false
});

hermes::isr_direct_declare!(fn waking() -> bool {
    irq::direct_pm();
    WAKE.give();
    DIRECT_RAN.fetch_add(1, SeqCst);
    ASK.load(SeqCst)
});

fn ordinary() {
    ORDINARY_RAN.fetch_add(1, SeqCst);
}

fn pend(line: u32) {
    // SAFETY: only makes a line pending that has a handler connected; the barriers have it taken, if it
    // can be, before the next instruction.
    unsafe {
        STIR.write_volatile(line);
        asm!("dsb", "isb", options(nostack, preserves_flags));
    }
}

fn wait_for(counter: &AtomicU32, value: u32, what: &str) {
    let deadline = hermes::time::now() + hermes::time::millis_to_ticks(5_000);
    while counter.load(SeqCst) < value {
        assert!(hermes::time::now() < deadline, "{what} never ran");
    }
}

fn reset() {
    THROUGH_THE_WRAPPER.store(0, SeqCst);
    DIRECT_RAN.store(0, SeqCst);
    ORDINARY_RAN.store(0, SeqCst);
    IN_ISR.store(false, SeqCst);
    irq::set_test_hook(Some(count_the_wrappers_interrupts));
}

hermes::ktest! {
    // verifies: HRM-IRQ-009
    fn a_direct_handler_runs_with_no_wrapper_and_the_ordinary_one_with_it() {
        reset();
        irq::connect_direct(LINE, 1, counted, 0).unwrap();
        for _ in 0..3 {
            pend(LINE);
        }
        wait_for(&DIRECT_RAN, 3, "the direct handler");
        irq::disconnect(LINE);
        let direct = THROUGH_THE_WRAPPER.load(SeqCst);
        // The same line connected as any other, to show the hook does count it.
        irq::connect(LINE, 1, ordinary).unwrap();
        pend(LINE);
        wait_for(&ORDINARY_RAN, 1, "the ordinary handler");
        irq::disconnect(LINE);
        irq::set_test_hook(None);
        assert_eq!(direct, 0, "the direct line's interrupts went through the kernel's common handler");
        assert_eq!(THROUGH_THE_WRAPPER.load(SeqCst), 1, "the hook didn't count the ordinary handler's");
        assert_eq!(DIRECT_RAN.load(SeqCst), 3, "disconnected, the direct handler was still in the table");
        assert!(IN_ISR.load(SeqCst), "the direct handler's header didn't make it an ISR");
    }

    // verifies: HRM-IRQ-009
    fn a_direct_line_is_masked_by_the_lock_as_any_other() {
        reset();
        irq::connect_direct(LINE, 1, counted, 0).unwrap();
        let key = Cpu::irq_lock();
        pend(LINE);
        let inside = DIRECT_RAN.load(SeqCst);
        Cpu::irq_unlock(key);
        wait_for(&DIRECT_RAN, 1, "the direct handler");
        irq::disconnect(LINE);
        irq::set_test_hook(None);
        assert_eq!(inside, 0);
    }

    // verifies: HRM-IRQ-009
    fn a_direct_handler_reschedules_only_when_it_asks() {
        reset();
        irq::set_test_hook(None);
        WAITER.start();
        irq::connect_direct(LINE, 1, waking, 0).unwrap();

        ASK.store(true, SeqCst);
        let before = WOKEN.load(SeqCst);
        pend(LINE);
        // The waiter is ahead of this thread, and the handler asked: it's run before this goes on.
        let asked = WOKEN.load(SeqCst) - before;

        // Not asked, it waits until this thread gives way. A timer interrupt in between reschedules as
        // well, and would say nothing either way, so that's tried again.
        ASK.store(false, SeqCst);
        let mut not_asked = 0;
        for _ in 0..10 {
            let ticks = hermes::time::timer_interrupts();
            let before = WOKEN.load(SeqCst);
            pend(LINE);
            not_asked = WOKEN.load(SeqCst) - before;
            let quiet = hermes::time::timer_interrupts() == ticks;
            hermes::thread::yield_now();
            wait_for(&WOKEN, before + 1, "the waiter");
            if quiet {
                break;
            }
        }
        irq::disconnect(LINE);
        assert_eq!(asked, 1, "the handler asked for a reschedule, and didn't get one");
        assert_eq!(not_asked, 0, "the handler didn't ask for a reschedule, and got one");
    }
}

hermes::ktest_main!("direct");
