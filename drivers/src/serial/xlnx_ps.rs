//! The Cadence UART on Xilinx's Zynq and ZynqMP, as Zephyr's `uart_xlnx_ps`.
//!
//! Its baud rate is whatever a boot loader left, or reset, which nothing here depends on, as QEMU
//! doesn't pace it. A real one's clock would want setting up by a board that knew it.

use super::Uart;

const CR: usize = 0x00;
const MR: usize = 0x04;
const IER: usize = 0x08;
const IDR: usize = 0x0c;
const ISR: usize = 0x14;
const RXWM: usize = 0x20;
const SR: usize = 0x2c;
const FIFO: usize = 0x30;

const CR_RX_EN: u32 = 1 << 2;
const CR_RX_DIS: u32 = 1 << 3;
const CR_TX_EN: u32 = 1 << 4;
const CR_TX_DIS: u32 = 1 << 5;
const SR_RX_EMPTY: u32 = 1 << 1;
const SR_TX_FULL: u32 = 1 << 4;
/// The receive FIFO has reached its mark, at the same place in `SR`, `ISR` and `IER`.
const INT_RX_TRIGGER: u32 = 1 << 0;
const INT_ALL: u32 = 0x1fff;

pub struct XlnxPs {
    base: usize,
}

impl XlnxPs {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }

    fn read(&self, offset: usize) -> u32 {
        // SAFETY: this device's register block, from the devicetree.
        unsafe { ((self.base + offset) as *const u32).read_volatile() }
    }

    fn write(&self, offset: usize, value: u32) {
        // SAFETY: this device's register block, from the devicetree.
        unsafe { ((self.base + offset) as *mut u32).write_volatile(value) }
    }
}

impl Uart for XlnxPs {
    /// Reset has both directions off, and both "disable" bits set, which win over their "enable" bits.
    fn init(&self) {
        let control = self.read(CR) & !(CR_RX_DIS | CR_TX_DIS);
        self.write(CR, control | CR_RX_EN | CR_TX_EN);
        // Eight bits, no parity, one stop bit, and not in a loopback mode.
        self.write(MR, 0x20);
        self.write(IDR, INT_ALL);
    }

    fn putc(&self, byte: u8) {
        while self.read(SR) & SR_TX_FULL != 0 {}
        self.write(FIFO, u32::from(byte));
    }

    fn poll_in(&self) -> Option<u8> {
        if self.read(SR) & SR_RX_EMPTY != 0 {
            // The status it's latched has to go once there's really nothing left, or the line stays up.
            self.write(ISR, INT_RX_TRIGGER);
            return None;
        }
        Some(self.read(FIFO) as u8)
    }

    fn rx_interrupt(&self, enable: bool) {
        if enable {
            self.write(RXWM, 1);
            self.write(ISR, INT_RX_TRIGGER);
            self.write(IER, INT_RX_TRIGGER);
        } else {
            self.write(IDR, INT_RX_TRIGGER);
        }
    }
}

#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
mod irq {
    use super::*;
    use crate::serial::{RxStop, UartIrq};

    /// The transmit FIFO's empty, latched in `ISR`.
    const INT_TX_EMPTY: u32 = 1 << 3;
    /// Receive overrun, latched in `ISR`.
    const INT_RX_OVERRUN: u32 = 1 << 5;
    const INT_RX_FRAMING: u32 = 1 << 6;
    const INT_RX_PARITY: u32 = 1 << 7;

    /// A real one's FIFOs are 64 bytes each way; QEMU's 16, as §7.24 of the design found.
    impl UartIrq for XlnxPs {
        const TX_FIFO: usize = 16;

        fn irq_init(&self) {
            self.write(IDR, INT_ALL);
            self.write(RXWM, 1);
            self.write(ISR, INT_ALL);
        }

        fn tx_irq(&self, enable: bool) {
            self.write(if enable { IER } else { IDR }, INT_TX_EMPTY);
        }

        fn rx_irq(&self, enable: bool) {
            self.write(if enable { IER } else { IDR }, INT_RX_TRIGGER);
        }

        fn fifo_fill(&self, data: &[u8]) -> usize {
            self.write(ISR, INT_TX_EMPTY);
            let mut count = 0;
            while count < data.len().min(Self::TX_FIFO) && self.read(SR) & SR_TX_FULL == 0 {
                self.write(FIFO, u32::from(data[count]));
                count += 1;
            }
            count
        }

        fn fifo_read(&self, buf: &mut [u8]) -> (usize, Option<RxStop>) {
            let errors = self.read(ISR) & (INT_RX_OVERRUN | INT_RX_FRAMING | INT_RX_PARITY);
            if errors != 0 {
                self.write(ISR, errors);
                let error = if errors & INT_RX_OVERRUN != 0 {
                    RxStop::Overrun
                } else if errors & INT_RX_PARITY != 0 {
                    RxStop::Parity
                } else {
                    RxStop::Framing
                };
                return (0, Some(error));
            }
            let mut count = 0;
            while count < buf.len() {
                let Some(byte) = self.poll_in() else { break };
                buf[count] = byte;
                count += 1;
            }
            (count, None)
        }
    }
}
