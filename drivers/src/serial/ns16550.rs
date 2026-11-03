use super::Uart;

/// A board's bus can put these further apart than a byte each.
const SHIFT: usize = hermes_config::UART_NS16550_REG_SHIFT as usize;
const RBR: usize = 0;
const IER: usize = 1 << SHIFT;
const FCR: usize = 2 << SHIFT;
const MCR: usize = 4 << SHIFT;
const LSR: usize = 5 << SHIFT;
const IER_RX_READY: u8 = 1 << 0;
/// Enabled and cleared, interrupting at 8 bytes of its 16, as Zephyr's does, or when they've stopped
/// coming with some waiting. At 1 byte there'd be an interrupt for each.
const FCR_ENABLE_AND_CLEAR: u8 = 0b1000_0111;
/// OUT2 is what connects the interrupt to the outside world on a PC, and is harmless elsewhere.
const MCR_DTR_RTS_OUT2: u8 = 0b1011;
const LSR_DATA_READY: u8 = 1 << 0;
const LSR_THRE: u8 = 1 << 5;

pub struct Ns16550 {
    base: usize,
}

impl Ns16550 {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }
}

impl Uart for Ns16550 {
    fn init(&self) {}

    fn putc(&self, byte: u8) {
        let base = self.base as *mut u8;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe {
            while base.add(LSR).read_volatile() & LSR_THRE == 0 {}
            base.write_volatile(byte);
        }
    }

    fn poll_in(&self) -> Option<u8> {
        let base = self.base as *mut u8;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe { (base.add(LSR).read_volatile() & LSR_DATA_READY != 0).then(|| base.add(RBR).read_volatile()) }
    }

    fn rx_interrupt(&self, enable: bool) {
        let base = self.base as *mut u8;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe {
            if enable {
                base.add(FCR).write_volatile(FCR_ENABLE_AND_CLEAR);
                base.add(MCR).write_volatile(MCR_DTR_RTS_OUT2);
            }
            base.add(IER).write_volatile(if enable { IER_RX_READY } else { 0 });
        }
    }
}

#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
mod irq {
    use super::*;
    use crate::serial::{RxStop, UartIrq, ns16550_line_error as line_error};

    impl Ns16550 {
        fn read(&self, offset: usize) -> u8 {
            // SAFETY: a register of this device's block, from the devicetree.
            unsafe { (self.base as *mut u8).add(offset).read_volatile() }
        }

        fn write(&self, offset: usize, value: u8) {
            // SAFETY: as in `read`.
            unsafe { (self.base as *mut u8).add(offset).write_volatile(value) }
        }
    }

    impl UartIrq for Ns16550 {
        const TX_FIFO: usize = 16;

        fn irq_init(&self) {
            self.write(IER, 0);
            self.write(FCR, FCR_ENABLE_AND_CLEAR);
            self.write(MCR, MCR_DTR_RTS_OUT2);
        }

        fn tx_irq(&self, enable: bool) {
            let ier = self.read(IER);
            self.write(
                IER,
                if enable {
                    ier | IER_THR_EMPTY
                } else {
                    ier & !IER_THR_EMPTY
                },
            );
        }

        fn rx_irq(&self, enable: bool) {
            let ier = self.read(IER);
            self.write(
                IER,
                if enable {
                    ier | IER_RX_READY
                } else {
                    ier & !IER_RX_READY
                },
            );
        }

        /// Only when it's empty, as nothing says how full it is, and then a whole FIFO's worth.
        fn fifo_fill(&self, data: &[u8]) -> usize {
            if self.read(LSR) & LSR_THRE == 0 {
                return 0;
            }
            let count = data.len().min(Self::TX_FIFO);
            for &byte in &data[..count] {
                self.write(RBR, byte);
            }
            count
        }

        fn fifo_read(&self, buf: &mut [u8]) -> (usize, Option<RxStop>) {
            let mut count = 0;
            while count < buf.len() {
                // Reading this clears what it says, so it's read once a byte.
                let status = self.read(LSR);
                if let Some(error) = line_error(status) {
                    // The byte at the head of the FIFO is the one it's about.
                    if status & LSR_DATA_READY != 0 {
                        self.read(RBR);
                    }
                    return (count, Some(error));
                }
                if status & LSR_DATA_READY == 0 {
                    break;
                }
                buf[count] = self.read(RBR);
                count += 1;
            }
            (count, None)
        }
    }
}

/// Transmit holding register empty, as an interrupt.
#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
const IER_THR_EMPTY: u8 = 1 << 1;
