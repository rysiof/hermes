//! Which ports nest interrupts, by what one does to another: a handler at the least urgent priority
//! spins across a deadline of the timer's, and either the timer's handler gets in, or it waits.
//!
//! On Cortex-M the NVIC preempts a handler with any more urgent exception, and nothing masks them
//! while a handler runs unless it takes the kernel's lock, so the timer gets in. Every other port runs
//! a handler with interrupts masked to its end, so it doesn't. Section 7.1 of the design says so, and
//! this is what holds it to that.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes::sync::Timer;
use hermes::{irq, println, time};

/// The least urgent priority there is, on every controller.
const LEAST_URGENT: u8 = 6;

static ALARM: Timer = Timer::new(None);
static NESTED: AtomicBool = AtomicBool::new(false);
static DONE: AtomicBool = AtomicBool::new(false);

fn spin_across_the_deadline() {
    let before = time::timer_interrupts();
    time::busy_wait_us(6_000);
    NESTED.store(time::timer_interrupts() != before, SeqCst);
    DONE.store(true, SeqCst);
}

hermes::ktest! {
    fn only_cortex_m_takes_an_interrupt_inside_a_handler() {
        irq::connect(irq::SOFT_LINE, LEAST_URGENT, spin_across_the_deadline).unwrap();
        let before = time::timer_interrupts();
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
        let nested = NESTED.load(SeqCst);
        println!("interrupts nest: {nested}");
        assert_eq!(nested, hermes_config::CPU_CORTEX_M);
    }
}

hermes::ktest_main!("nesting");
