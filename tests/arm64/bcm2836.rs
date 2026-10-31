//! Lines of real peripherals of the BCM2837, by way of the BCM2835's controller, in each of its
//! banks. The local lines are what the arch conformance suite and the kernel's timer already use.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::irq;

fn read(address: usize) -> u32 {
    // SAFETY: only called with registers of the devices below, on the kernel's map.
    unsafe { (address as *const u32).read_volatile() }
}

fn write(address: usize, value: u32) {
    // SAFETY: as above.
    unsafe { (address as *mut u32).write_volatile(value) }
}

fn wait_for(count: &AtomicU32) {
    let deadline = hermes::time::now() + hermes::time::millis_to_ticks(10_000);
    while count.load(SeqCst) == 0 {
        assert!(hermes::time::now() < deadline, "the interrupt never came");
    }
}

// The system timer: its compare register 1 is the BCM2835's interrupt 1, in the first bank.
const SYSTEM_TIMER: usize = 0x3f00_3000;
const SYSTEM_TIMER_CS: usize = SYSTEM_TIMER;
const SYSTEM_TIMER_CLO: usize = SYSTEM_TIMER + 0x04;
const SYSTEM_TIMER_C1: usize = SYSTEM_TIMER + 0x10;
const SYSTEM_TIMER_MATCH_1: u32 = 1 << 1;
const SYSTEM_TIMER_LINE: u32 = 32 + 1;

static SYSTEM_TIMER_COUNT: AtomicU32 = AtomicU32::new(0);

/// Waits for a match, which needs setting up again if this was held up long enough for the time
/// asked for to have passed before it was asked for: then the timer only matches on wrapping round.
fn system_timer_until(mut done: impl FnMut() -> bool) {
    let deadline = hermes::time::now() + hermes::time::millis_to_ticks(10_000);
    while !done() {
        assert!(hermes::time::now() < deadline, "the system timer never matched");
        let armed_at = read(SYSTEM_TIMER_CLO);
        write(SYSTEM_TIMER_C1, armed_at.wrapping_add(1000));
        while !done() && read(SYSTEM_TIMER_CLO).wrapping_sub(armed_at) < 5000 {}
    }
}

fn on_system_timer() {
    SYSTEM_TIMER_COUNT.fetch_add(1, SeqCst);
    write(SYSTEM_TIMER_CS, SYSTEM_TIMER_MATCH_1);
}

// The PL011's transmit interrupt, which is set by sending and cleared by the handler. In the second.
const UART: usize = hermes_dt::chosen::console::REG_ADDR;
const UART_DR: usize = UART;
const UART_IMSC: usize = UART + 0x38;
const UART_ICR: usize = UART + 0x44;
const UART_TX: u32 = 1 << 5;
const UART_LINE: u32 = hermes_dt::chosen::console::IRQ;

static UART_COUNT: AtomicU32 = AtomicU32::new(0);

fn on_uart() {
    UART_COUNT.fetch_add(1, SeqCst);
    write(UART_IMSC, read(UART_IMSC) & !UART_TX);
    write(UART_ICR, UART_TX);
}

hermes::ktest! {
    fn the_first_bank_interrupts() {
        irq::connect(SYSTEM_TIMER_LINE, 1, on_system_timer).unwrap();
        system_timer_until(|| SYSTEM_TIMER_COUNT.load(SeqCst) > 0);
        irq::disconnect(SYSTEM_TIMER_LINE);
    }

    fn the_second_bank_interrupts() {
        assert!(UART_LINE >= 64);
        irq::connect(UART_LINE, 1, on_uart).unwrap();
        write(UART_ICR, UART_TX);
        write(UART_IMSC, read(UART_IMSC) | UART_TX);
        write(UART_DR, b'\n' as u32);
        wait_for(&UART_COUNT);
        irq::disconnect(UART_LINE);
    }

    fn a_disabled_line_stays_quiet_until_enabled_again() {
        irq::connect(SYSTEM_TIMER_LINE, 1, on_system_timer).unwrap();
        irq::disconnect(SYSTEM_TIMER_LINE);
        SYSTEM_TIMER_COUNT.store(0, SeqCst);
        system_timer_until(|| read(SYSTEM_TIMER_CS) & SYSTEM_TIMER_MATCH_1 != 0);
        assert_eq!(SYSTEM_TIMER_COUNT.load(SeqCst), 0);
        irq::connect(SYSTEM_TIMER_LINE, 1, on_system_timer).unwrap();
        wait_for(&SYSTEM_TIMER_COUNT);
        irq::disconnect(SYSTEM_TIMER_LINE);
    }
}

hermes::ktest_main!("bcm2836");
