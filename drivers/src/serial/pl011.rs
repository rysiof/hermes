use super::Uart;

// Register offsets, in words.
const FR: usize = 0x18 / 4;
const CR: usize = 0x30 / 4;
const IMSC: usize = 0x38 / 4;
const ICR: usize = 0x44 / 4;
const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;
const CR_UARTEN: u32 = 1 << 0;
const CR_TXE: u32 = 1 << 8;
const CR_RXE: u32 = 1 << 9;
/// A byte arriving, and with a FIFO on, bytes sitting there for a while.
const INT_RX_AND_TIMEOUT: u32 = 1 << 4 | 1 << 6;

pub struct Pl011 {
    base: usize,
}

impl Pl011 {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }
}

impl Uart for Pl011 {
    fn init(&self) {}

    fn putc(&self, byte: u8) {
        let base = self.base as *mut u32;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe {
            while base.add(FR).read_volatile() & FR_TXFF != 0 {}
            base.write_volatile(byte as u32);
        }
    }

    fn poll_in(&self) -> Option<u8> {
        let base = self.base as *mut u32;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe { (base.add(FR).read_volatile() & FR_RXFE == 0).then(|| base.read_volatile() as u8) }
    }

    fn rx_interrupt(&self, enable: bool) {
        let base = self.base as *mut u32;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe {
            if enable {
                let control = base.add(CR).read_volatile();
                base.add(CR).write_volatile(control | CR_UARTEN | CR_TXE | CR_RXE);
                base.add(ICR).write_volatile(INT_RX_AND_TIMEOUT);
            }
            base.add(IMSC)
                .write_volatile(if enable { INT_RX_AND_TIMEOUT } else { 0 });
        }
    }
}

#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
mod irq {
    use super::*;
    use crate::serial::{RxStop, UartIrq};

    const INT_TX: u32 = 1 << 5;
    const DR_FE: u32 = 1 << 8;
    const DR_PE: u32 = 1 << 9;
    const DR_BE: u32 = 1 << 10;
    const DR_OE: u32 = 1 << 11;

    impl Pl011 {
        fn read(&self, word: usize) -> u32 {
            // SAFETY: a register of this device's block, from the devicetree.
            unsafe { (self.base as *mut u32).add(word).read_volatile() }
        }

        fn write(&self, word: usize, value: u32) {
            // SAFETY: as in `read`.
            unsafe { (self.base as *mut u32).add(word).write_volatile(value) }
        }

        fn mask(&self, bits: u32, enable: bool) {
            let mask = self.read(IMSC);
            self.write(IMSC, if enable { mask | bits } else { mask & !bits });
        }
    }

    impl UartIrq for Pl011 {
        /// Its FIFOs are left off, in character mode, so that each byte is an interrupt and none sits
        /// waiting for a timeout, which QEMU's model doesn't have. On a real one that's one byte at a
        /// time; QEMU's takes them as fast as they come.
        const TX_FIFO: usize = 16;

        fn irq_init(&self) {
            self.write(IMSC, 0);
            let control = self.read(CR);
            self.write(CR, control | CR_UARTEN | CR_TXE | CR_RXE);
            self.write(ICR, INT_RX_AND_TIMEOUT | INT_TX);
        }

        fn tx_irq(&self, enable: bool) {
            self.mask(INT_TX, enable);
        }

        fn rx_irq(&self, enable: bool) {
            self.mask(INT_RX_AND_TIMEOUT, enable);
        }

        fn fifo_fill(&self, data: &[u8]) -> usize {
            // What it said is dealt with, and writing more is what sets it off again.
            self.write(ICR, INT_TX);
            let mut count = 0;
            while count < data.len().min(Self::TX_FIFO) && self.read(FR) & FR_TXFF == 0 {
                self.write(0, u32::from(data[count]));
                count += 1;
            }
            count
        }

        /// Reading is what clears the receive interrupt, in the model and the TRM alike.
        fn fifo_read(&self, buf: &mut [u8]) -> (usize, Option<RxStop>) {
            let mut count = 0;
            while count < buf.len() && self.read(FR) & FR_RXFE == 0 {
                let word = self.read(0);
                // In the order the TRM gives them, as one byte can have several.
                let error = if word & DR_OE != 0 {
                    Some(RxStop::Overrun)
                } else if word & DR_BE != 0 {
                    Some(RxStop::Break)
                } else if word & DR_PE != 0 {
                    Some(RxStop::Parity)
                } else if word & DR_FE != 0 {
                    Some(RxStop::Framing)
                } else {
                    None
                };
                if error.is_some() {
                    return (count, error);
                }
                buf[count] = word as u8;
                count += 1;
            }
            (count, None)
        }
    }
}
