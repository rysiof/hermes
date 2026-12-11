//! TI's Stellaris UART, as on the LM3S6965: Zephyr's `uart_stellaris`. It's a PL011 with Luminary's IDs, which
//! QEMU's `lm3s6965evb` models as one. What it does with its registers is `hermes_kcore::stellaris_uart`'s,
//! tested there against a model of it; this opens them, after its clock and pins, from `crate::soc::stellaris`.
//! Its FIFOs are on, and an overrun is said and cleared. Every Stellaris UART runs at the console's rate, from
//! the console's clock, which are the devicetree's.

use super::Uart;
use crate::bus::Mmio;
use crate::soc::stellaris;
use hermes_dt::chosen::console as node;
use hermes_kcore::regs::Regs;
use hermes_kcore::stellaris_uart as logic;

pub struct Stellaris {
    base: usize,
}

impl Stellaris {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }

    fn regs(&self) -> Mmio {
        Mmio(self.base)
    }
}

impl Uart for Stellaris {
    fn init(&self) {
        stellaris::uart_clock_enable(self.base);
        stellaris::pinmux(&node::PINMUX);
        logic::start(&mut self.regs(), node::CLOCK_FREQUENCY, node::CURRENT_SPEED);
    }

    fn putc(&self, byte: u8) {
        let mut regs = self.regs();
        while regs.read(logic::FR) & logic::FR_TXFF != 0 {}
        regs.write(logic::DR, u32::from(byte));
    }

    fn poll_in(&self) -> Option<u8> {
        logic::poll_in(&mut self.regs())
    }

    fn rx_interrupt(&self, enable: bool) {
        logic::mask(&mut self.regs(), logic::INT_RECEIVE, enable);
    }

    fn drain(&self) {
        let mut regs = self.regs();
        while regs.read(logic::FR) & logic::FR_BUSY != 0 {}
    }
}

#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
mod irq {
    use super::*;
    use crate::serial::{RxStop, UartIrq};

    impl UartIrq for Stellaris {
        const TX_FIFO: usize = logic::FIFO;

        fn irq_init(&self) {
            let mut regs = self.regs();
            regs.write(logic::IM, 0);
            regs.write(logic::ICR, logic::INT_ALL);
        }

        fn tx_irq(&self, enable: bool) {
            logic::mask(&mut self.regs(), logic::INT_TX, enable);
        }

        fn rx_irq(&self, enable: bool) {
            logic::mask(&mut self.regs(), logic::INT_RECEIVE, enable);
        }

        fn fifo_fill(&self, data: &[u8]) -> usize {
            logic::fifo_fill(&mut self.regs(), data)
        }

        fn fifo_read(&self, buf: &mut [u8]) -> (usize, Option<RxStop>) {
            logic::read_fifo(&mut self.regs(), buf)
        }
    }
}
