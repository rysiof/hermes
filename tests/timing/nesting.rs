//! Which ports nest interrupts, by what one does to another: a handler at the least urgent priority
//! spins across a deadline of the timer's, and either the timer's handler gets in, or it waits.
//!
//! On Cortex-M the NVIC preempts a handler with any more urgent exception, and nothing masks them
//! while a handler runs unless it takes the kernel's lock, so the timer gets in. With
//! `NESTED_INTERRUPTS`, or `RISCV_NESTED_INTERRUPTS`, which asks for it, every other port that has it
//! lets the timer in too, as it's the most urgent. Without, a handler runs with interrupts masked to
//! its end, so it doesn't. Sections 7.1 and 7.63 of the design say so, and this is what holds them to
//! that.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::sync::Timer;
use hermes::{irq, println, time};

/// The least urgent priority there is, on every controller.
const LEAST_URGENT: u8 = 6;

static ALARM: Timer = Timer::new(None);
static NESTED: AtomicBool = AtomicBool::new(false);
static DONE: AtomicBool = AtomicBool::new(false);
/// The timer's count when the alarm was set, and whether it had moved by the time the handler began.
static ARMED_AT: AtomicU32 = AtomicU32::new(0);
static LATE: AtomicBool = AtomicBool::new(false);

fn spin_across_the_deadline() {
    let before = time::timer_interrupts();
    LATE.store(before != ARMED_AT.load(SeqCst), SeqCst);
    time::busy_wait_us(6_000);
    NESTED.store(time::timer_interrupts() != before, SeqCst);
    DONE.store(true, SeqCst);
}

hermes::ktest! {
    fn a_handler_takes_the_timer_only_where_interrupts_nest() {
        // QEMU held up by the host between setting the alarm and the handler starting lets the alarm,
        // or a tick, come before the handler does, and then nothing is due inside it: a try that says
        // nothing either way, made again.
        for attempt in 1..=10 {
            let (nested, late) = one_try();
            println!("interrupts nest: {nested}{}", if late { ", but the timer came first" } else { "" });
            if late && !nested && attempt < 10 {
                continue;
            }
            assert_eq!(nested, hermes_config::CPU_CORTEX_M || hermes_config::NESTED_INTERRUPTS);
            return;
        }
    }
}

/// Whether the timer got into the handler, and whether a timer interrupt came before it began.
fn one_try() -> (bool, bool) {
    // With several CPUs, on the one that takes the timer's interrupt.
    #[cfg(CONFIG_SCHED_CPU_MASK)]
    hermes::thread::set_current_cpu_mask(1);
    DONE.store(false, SeqCst);
    irq::connect(irq::SOFT_LINE, LEAST_URGENT, spin_across_the_deadline).unwrap();
    let before = time::timer_interrupts();
    ARMED_AT.store(before, SeqCst);
    // At least a millisecond away, wherever in a tick this is, so that it's due during the handler.
    ALARM.start_us(2_000, 0).unwrap();
    irq::raise_soft();
    let deadline = time::now() + time::millis_to_ticks(5_000);
    while !DONE.load(SeqCst) {
        assert!(time::now() < deadline, "the handler never ran");
    }
    irq::disconnect(irq::SOFT_LINE);
    // Either way the timer's interrupt came, during the handler or just after it.
    while time::timer_interrupts() == before {
        assert!(time::now() < deadline, "the timer never came");
    }
    (NESTED.load(SeqCst), LATE.load(SeqCst))
}

hermes::ktest_main!("nesting");
