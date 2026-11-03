//! A port handed to the caller's own interrupt handler, as Zephyr's `uart_irq_callback_set`: the
//! handler empties the receive FIFO and fills the transmit one itself, echoing each line in capitals.
//! What's typed comes from the runner, as `irq_driven.session` says.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::uart::{CONSOLE as PORT, ConsoleDevice, IrqUart, PortError};
use hermes::{Arch, Cpu, ExitCode, println, test};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const CASES: usize = 3;
const RING: usize = 128;

/// What's to be echoed, from the handler to itself: written at `HEAD`, sent from `TAIL`.
static OUT: [core::sync::atomic::AtomicU8; RING] = [const { core::sync::atomic::AtomicU8::new(0) }; RING];
static HEAD: AtomicUsize = AtomicUsize::new(0);
static TAIL: AtomicUsize = AtomicUsize::new(0);
static INTERRUPTS: AtomicU32 = AtomicU32::new(0);
static LINES: AtomicU32 = AtomicU32::new(0);
static SENDING: AtomicBool = AtomicBool::new(false);
static LINE_DONE: Semaphore = Semaphore::new(0, u32::MAX);

fn handler(uart: &IrqUart<ConsoleDevice>) {
    INTERRUPTS.fetch_add(1, SeqCst);
    let mut byte = [0];
    while uart.fifo_read(&mut byte).0 == 1 {
        let out = match byte[0] {
            b'\r' => {
                LINES.fetch_add(1, SeqCst);
                b'\n'
            }
            other => other.to_ascii_uppercase(),
        };
        let head = HEAD.load(SeqCst);
        OUT[head % RING].store(out, SeqCst);
        HEAD.store(head + 1, SeqCst);
        if !SENDING.swap(true, SeqCst) {
            uart.tx_irq(true);
        }
    }
    // As much as the FIFO takes, from where it got to.
    loop {
        let (tail, head) = (TAIL.load(SeqCst), HEAD.load(SeqCst));
        if tail == head {
            uart.tx_irq(false);
            SENDING.store(false, SeqCst);
            break;
        }
        let byte = [OUT[tail % RING].load(SeqCst)];
        if uart.fifo_fill(&byte) == 0 {
            break;
        }
        TAIL.store(tail + 1, SeqCst);
        // A line's echoed once its end has gone.
        if byte[0] == b'\n' {
            LINE_DONE.give();
        }
    }
}

fn entry() {
    test::begin("uart_irq_driven", CASES);
    let mut uart = None;
    test::case("the_port_is_handed_over_once", || {
        uart = Some(PORT.irq_driven(handler).unwrap());
        assert_eq!(PORT.irq_driven(handler).err(), Some(PortError::InUse));
    });
    let uart = uart.unwrap();
    // On before saying so: a CMSDK UART says nothing of a byte that came while it was off.
    uart.rx_irq(true);
    println!("ready");
    test::case("each_line_comes_back_by_the_handler_alone", || {
        for _ in 0..2 {
            LINE_DONE.take(Timeout::from_millis(5000)).expect("a line echoed");
        }
        // Each byte may come with an interrupt of its own, or several at once.
        assert!(INTERRUPTS.load(SeqCst) > 0);
        assert_eq!(LINES.load(SeqCst), 2);
    });
    test::case("letting_go_turns_both_off", || {
        PORT.release();
        // It can be had again, the same way or the other.
        let again = PORT.irq_driven(handler).unwrap();
        again.rx_irq(false);
        PORT.release();
    });
    println!(
        "interrupts: {}",
        if INTERRUPTS.load(SeqCst) > 0 { "some" } else { "none" }
    );
    test::finish(CASES);
    Cpu::exit(ExitCode::Success)
}

hermes::main!(entry);
