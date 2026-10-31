//! Nordic nRF51 UART. Each thing it can do is a register to write a 1 to, and each thing that's
//! happened is a register that has to be written a 0 to, which doesn't happen by itself.

use super::Uart;
use core::ptr::{read_volatile, write_volatile};

// Register offsets, in bytes.
const TASKS_STARTRX: usize = 0x000;
const TASKS_STARTTX: usize = 0x008;
const EVENTS_RXDRDY: usize = 0x108;
const EVENTS_TXDRDY: usize = 0x11c;
const INTENSET: usize = 0x304;
const INTENCLR: usize = 0x308;
const ENABLE: usize = 0x500;
const RXD: usize = 0x518;
const TXD: usize = 0x51c;
const ENABLE_ENABLED: u32 = 4;
const INT_RXDRDY: u32 = 1 << 2;

pub struct NrfUart {
    base: usize,
}

impl NrfUart {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }

    fn read(&self, offset: usize) -> u32 {
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe { read_volatile((self.base + offset) as *const u32) }
    }

    fn write(&self, offset: usize, value: u32) {
        // SAFETY: as above.
        unsafe { write_volatile((self.base + offset) as *mut u32, value) };
    }
}

impl Uart for NrfUart {
    fn init(&self) {
        self.write(ENABLE, ENABLE_ENABLED);
        self.write(TASKS_STARTTX, 1);
        self.write(TASKS_STARTRX, 1);
    }

    fn putc(&self, byte: u8) {
        self.write(EVENTS_TXDRDY, 0);
        self.write(TXD, u32::from(byte));
        while self.read(EVENTS_TXDRDY) == 0 {}
    }

    fn poll_in(&self) -> Option<u8> {
        if self.read(EVENTS_RXDRDY) == 0 {
            return None;
        }
        // In that order: a byte behind this one sets it again as this one is read.
        self.write(EVENTS_RXDRDY, 0);
        Some(self.read(RXD) as u8)
    }

    fn rx_interrupt(&self, enable: bool) {
        self.write(if enable { INTENSET } else { INTENCLR }, INT_RXDRDY);
    }
}
