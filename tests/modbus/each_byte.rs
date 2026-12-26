//! A 16550 with Modbus RTU on it asks for an interrupt for each byte, not for eight at a time: at 19200 baud those are
//! 4.6 ms apart, and 2 ms of nothing ends a frame. The UART is QEMU's, with its line looped back.
#![no_std]
#![no_main]

use core::arch::asm;
use hermes_drivers::serial::ns16550_pio::Ns16550Pio;
use hermes_drivers::serial::{Uart, UartIrq};

const PORT: usize = hermes_dt::chosen::modem_uart::REG_ADDR;
const IIR: u16 = 2;
const MCR: u16 = 4;
const LSR: u16 = 5;
const HAS_COME: u8 = 1 << 0;
const LOOPED_BACK: u8 = 1 << 4;
/// Of the low four bits: as many bytes as were asked for have come. Fewer, and a while ago, is 0b1100.
const ENOUGH_HAS_COME: u8 = 0b0100;

fn read(register: u16) -> u8 {
    let value: u8;
    // SAFETY: this UART's register, from the devicetree, and nobody else has it.
    unsafe { asm!("in al, dx", in("dx") PORT as u16 + register, out("al") value, options(nomem, nostack)) };
    value
}

hermes::ktest! {
    fn one_byte_is_enough_for_an_interrupt() {
        let uart = Ns16550Pio::new(PORT);
        uart.irq_init();
        // SAFETY: as in `read`.
        unsafe { asm!("out dx, al", in("dx") PORT as u16 + MCR, in("al") LOOPED_BACK, options(nomem, nostack)) };
        // Nothing's connected to its line, so it's only asked.
        uart.rx_irq(true);
        // A host that's busy can have it be a while ago by the time it's looked at, so more than once.
        let seen = (0..50).any(|_| {
            uart.putc(0x5a);
            while read(LSR) & HAS_COME == 0 {}
            let enough = read(IIR) & 0xf == ENOUGH_HAS_COME;
            assert_eq!(uart.poll_in(), Some(0x5a));
            enough
        });
        assert!(seen, "it waits for more");
    }
}

hermes::ktest_main!("modbus_each_byte");
