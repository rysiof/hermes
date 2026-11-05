//! The priority asked for is the one a line gets, whichever line that is and however many bits of
//! priority the CPU has. With equal priorities the NVIC takes the lowest line first, so each case has
//! the higher line more urgent, which only that priority can explain.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::{Arch, Cpu, irq};

/// Interrupt set-pending registers, for raising lines with nothing attached.
const ISPR: *mut u32 = 0xe000_e200 as *mut u32;

static NEXT: AtomicU32 = AtomicU32::new(1);
static LOWER_LINE_RAN: AtomicU32 = AtomicU32::new(0);
static HIGHER_LINE_RAN: AtomicU32 = AtomicU32::new(0);

// Handlers don't nest here, so plain loads and stores do.
fn take_turn() -> u32 {
    let turn = NEXT.load(SeqCst);
    NEXT.store(turn + 1, SeqCst);
    turn
}
fn lower_line() {
    LOWER_LINE_RAN.store(take_turn(), SeqCst);
}
fn higher_line() {
    HIGHER_LINE_RAN.store(take_turn(), SeqCst);
}

/// Two lines in the same priority register, and one each side of a register's edge.
fn more_urgent_goes_first(lower: u32, higher: u32) {
    NEXT.store(1, SeqCst);
    LOWER_LINE_RAN.store(0, SeqCst);
    HIGHER_LINE_RAN.store(0, SeqCst);
    irq::connect(lower, 2, lower_line).unwrap();
    irq::connect(higher, 1, higher_line).unwrap();
    let key = Cpu::irq_lock();
    // SAFETY: only makes these two lines pending, which have the handlers above.
    unsafe { ISPR.write_volatile(1 << lower | 1 << higher) };
    Cpu::irq_unlock(key);
    let deadline = hermes::time::now() + hermes::time::millis_to_ticks(10_000);
    while LOWER_LINE_RAN.load(SeqCst) == 0 {
        assert!(hermes::time::now() < deadline, "the interrupts never ran");
    }
    irq::disconnect(lower);
    irq::disconnect(higher);
    assert_eq!(HIGHER_LINE_RAN.load(SeqCst), 1, "line {higher} should have gone first");
    assert_eq!(LOWER_LINE_RAN.load(SeqCst), 2);
}

hermes::ktest! {
    // verifies: HRM-IRQ-007
    fn the_more_urgent_line_goes_first_within_a_register() {
        more_urgent_goes_first(29, 30);
    }

    // verifies: HRM-IRQ-007
    fn the_more_urgent_line_goes_first_across_registers() {
        more_urgent_goes_first(27, 28);
    }
}

hermes::ktest_main!("irq_priority");
