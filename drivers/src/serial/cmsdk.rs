use super::Uart;

// Register offsets, in words.
const DATA: usize = 0;
const STATE: usize = 1;
const CTRL: usize = 2;
const INT_CLEAR: usize = 3;
const BAUDDIV: usize = 4;
const STATE_TX_FULL: u32 = 1 << 0;
const STATE_RX_FULL: u32 = 1 << 1;
const CTRL_TX_EN: u32 = 1 << 0;
const CTRL_RX_EN: u32 = 1 << 1;
const CTRL_RX_IRQ_EN: u32 = 1 << 3;
const INT_RX: u32 = 1 << 1;
const MIN_BAUDDIV: u32 = 16;

pub struct Cmsdk {
    base: usize,
}

impl Cmsdk {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }
}

impl Uart for Cmsdk {
    fn init(&self) {
        let base = self.base as *mut u32;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe {
            base.add(BAUDDIV).write_volatile(MIN_BAUDDIV);
            base.add(CTRL).write_volatile(CTRL_TX_EN | CTRL_RX_EN);
        }
    }

    fn putc(&self, byte: u8) {
        let base = self.base as *mut u32;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe {
            while base.add(STATE).read_volatile() & STATE_TX_FULL != 0 {}
            base.add(DATA).write_volatile(byte as u32);
        }
    }

    fn poll_in(&self) -> Option<u8> {
        let base = self.base as *mut u32;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe {
            // This interrupt stays up until it's told otherwise, and has to be told before looking,
            // so that a byte arriving just after the look raises it again.
            base.add(INT_CLEAR).write_volatile(INT_RX);
            (base.add(STATE).read_volatile() & STATE_RX_FULL != 0).then(|| base.add(DATA).read_volatile() as u8)
        }
    }

    fn rx_interrupt(&self, enable: bool) {
        let base = self.base as *mut u32;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe {
            let ctrl = base.add(CTRL).read_volatile();
            let ctrl = if enable {
                ctrl | CTRL_RX_IRQ_EN
            } else {
                ctrl & !CTRL_RX_IRQ_EN
            };
            base.add(CTRL).write_volatile(ctrl);
        }
    }
}

#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
mod irq {
    use super::*;
    use crate::serial::UartIrq;

    const CTRL_TX_IRQ_EN: u32 = 1 << 2;
    const INT_TX: u32 = 1 << 0;

    impl Cmsdk {
        fn read(&self, word: usize) -> u32 {
            // SAFETY: a register of this device's block, from the devicetree.
            unsafe { (self.base as *mut u32).add(word).read_volatile() }
        }

        fn write(&self, word: usize, value: u32) {
            // SAFETY: as in `read`.
            unsafe { (self.base as *mut u32).add(word).write_volatile(value) }
        }

        fn control(&self, bits: u32, enable: bool) {
            let ctrl = self.read(CTRL);
            self.write(CTRL, if enable { ctrl | bits } else { ctrl & !bits });
        }
    }

    /// One byte of buffer each way. Its transmit interrupt is on a line of its own, the second in the
    /// devicetree, and says the buffer's emptied, staying up until it's cleared.
    impl UartIrq for Cmsdk {
        const TX_FIFO: usize = 1;

        fn irq_init(&self) {
            self.control(CTRL_TX_IRQ_EN | CTRL_RX_IRQ_EN, false);
            self.write(INT_CLEAR, INT_TX | INT_RX);
        }

        /// Its status stays up, and the line with it, until it's cleared, enabled or not.
        fn tx_irq(&self, enable: bool) {
            self.control(CTRL_TX_IRQ_EN, enable);
            if !enable {
                self.write(INT_CLEAR, INT_TX);
            }
        }

        fn rx_irq(&self, enable: bool) {
            self.control(CTRL_RX_IRQ_EN, enable);
            if !enable {
                self.write(INT_CLEAR, INT_RX);
            }
        }

        fn fifo_fill(&self, data: &[u8]) -> usize {
            self.write(INT_CLEAR, INT_TX);
            if data.is_empty() || self.read(STATE) & STATE_TX_FULL != 0 {
                return 0;
            }
            self.write(DATA, u32::from(data[0]));
            1
        }
    }
}
