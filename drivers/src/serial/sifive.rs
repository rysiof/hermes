//! The SiFive UART, as on an FU540, and Zephyr's `uart_sifive`. Its baud rate divider is left alone: a
//! real board would want that worked out from PRCI's clocks, and QEMU doesn't pace it.

use super::Uart;

const TXDATA: usize = 0x00;
const RXDATA: usize = 0x04;
const TXCTRL: usize = 0x08;
const RXCTRL: usize = 0x0c;
const IE: usize = 0x10;

const TXDATA_FULL: u32 = 1 << 31;
const RXDATA_EMPTY: u32 = 1 << 31;
const CTRL_ENABLE: u32 = 1 << 0;
const IE_RXWM: u32 = 1 << 1;
const TX_QUEUE: usize = 8;

pub struct Sifive {
    base: usize,
}

impl Sifive {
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

impl Uart for Sifive {
    fn init(&self) {
        self.write(IE, 0);
        self.write(TXCTRL, CTRL_ENABLE);
        // The mark's 0 from reset, so that one byte waiting is enough to raise the line.
        self.write(RXCTRL, CTRL_ENABLE);
    }

    fn putc(&self, byte: u8) {
        while self.read(TXDATA) & TXDATA_FULL != 0 {}
        self.write(TXDATA, u32::from(byte));
    }

    fn poll_in(&self) -> Option<u8> {
        let word = self.read(RXDATA);
        (word & RXDATA_EMPTY == 0).then_some(word as u8)
    }

    fn rx_interrupt(&self, enable: bool) {
        self.write(IE, if enable { IE_RXWM } else { 0 });
    }

    /// Nothing here says the queue has emptied: QEMU's model sends on a timer, and with both the
    /// watermark and a wait, tests under load still lost the 8 bytes queued. So this queues blank
    /// lines behind them, as one more than the queue holds is only accepted once they've gone.
    fn drain(&self) {
        for _ in 0..=TX_QUEUE {
            self.putc(b'\n');
        }
    }
}

#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
mod irq {
    use super::*;
    use crate::serial::UartIrq;

    const IE_TXWM: u32 = 1 << 0;
    /// The watermark: interrupt while fewer than this are queued, which is when it's empty.
    const TXCTRL_TXCNT_1: u32 = 1 << 16;

    impl Sifive {
        fn enable_bit(&self, bit: u32, enable: bool) {
            let ie = self.read(IE);
            self.write(IE, if enable { ie | bit } else { ie & !bit });
        }
    }

    /// The manual's interrupt is while the queue's below its mark. QEMU's raises it whenever it's
    /// enabled, full or not, so on QEMU a handler runs again and again while the queue drains on its
    /// timer, and nothing else does: a handler can't tell, and it's harmless but for the time.
    impl UartIrq for Sifive {
        const TX_FIFO: usize = TX_QUEUE;

        fn irq_init(&self) {
            self.write(IE, 0);
            self.write(TXCTRL, CTRL_ENABLE | TXCTRL_TXCNT_1);
            self.write(RXCTRL, CTRL_ENABLE);
        }

        fn tx_irq(&self, enable: bool) {
            self.enable_bit(IE_TXWM, enable);
        }

        fn rx_irq(&self, enable: bool) {
            self.enable_bit(IE_RXWM, enable);
        }

        fn fifo_fill(&self, data: &[u8]) -> usize {
            let mut count = 0;
            while count < data.len() && self.read(TXDATA) & TXDATA_FULL == 0 {
                self.write(TXDATA, u32::from(data[count]));
                count += 1;
            }
            count
        }
    }
}
