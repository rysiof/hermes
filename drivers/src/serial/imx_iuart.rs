//! NXP's i.MX UART, as on the i.MX 8M Plus: Zephyr's `uart_mcux_iuart` on `nxp,imx-iuart`, after the reference
//! manual's chapter on UART (IMX8MPRM, 16.2). QEMU's `imx.serial` models it, and none of its clocks.
//!
//! It's reset by UCR2's SRST, which reads back set when the reset's done; then 8 data bits, no parity, one stop
//! bit, both ways on, CTS ignored and UCR3's RXDMUXSEL, which the manual says is always to be set on this part. The
//! baud rate is the reference clock, the root clock divided by UFCR's RFDIV, over 16 times UBMR+1 over UBIR+1. A
//! byte read says in its own bits whether it came with an error. An overrun is USR2's ORE, cleared by writing it: the
//! FIFO was full and what came next was thrown away. URXD's OVRRUN isn't that, for all its name: it marks what's in the
//! last place of a full FIFO, whether or not anything came after it, so it only says where in the stream an overrun was,
//! if there was one.

use super::Uart;
use hermes_dt::chosen::console as node;

const URXD: usize = 0x00;
const UTXD: usize = 0x40;
const UCR1: usize = 0x80;
const UCR2: usize = 0x84;
const UCR3: usize = 0x88;
const UCR4: usize = 0x8c;
const UFCR: usize = 0x90;
const USR2: usize = 0x98;
const UBIR: usize = 0xa4;
const UBMR: usize = 0xa8;
const ONEMS: usize = 0xb0;
const UTS: usize = 0xb4;

const URXD_ERR: u32 = 1 << 14;
const URXD_OVRRUN: u32 = 1 << 13;
const URXD_FRMERR: u32 = 1 << 12;
const URXD_BRK: u32 = 1 << 11;
const URXD_PRERR: u32 = 1 << 10;
const UCR1_UARTEN: u32 = 1 << 0;
const UCR1_RRDYEN: u32 = 1 << 9;
const UCR2_SRST: u32 = 1 << 0;
const UCR2_RXEN: u32 = 1 << 1;
const UCR2_TXEN: u32 = 1 << 2;
/// Eight data bits.
const UCR2_WS: u32 = 1 << 5;
/// CTS ignored.
const UCR2_IRTS: u32 = 1 << 14;
const UCR3_RXDMUXSEL: u32 = 1 << 2;
/// RFDIV of 1, the reference clock undivided, in bits 9 to 7.
const UFCR_RFDIV_1: u32 = 0b101 << 7;
/// The receive FIFO's level that raises RRDY: one byte.
const UFCR_RXTL_1: u32 = 1;
/// The transmit FIFO's level below which TRDY is raised: two bytes, the reset value.
const UFCR_TXTL_2: u32 = 2 << 10;
const USR2_RDR: u32 = 1 << 0;
const USR2_ORE: u32 = 1 << 1;
const USR2_TXDC: u32 = 1 << 3;
const UTS_TXFULL: u32 = 1 << 4;

/// UBMR for `baud` from a reference clock of `clock`, with UBIR at 15: the manual's `baud = clock / (16 *
/// (UBMR + 1) / (UBIR + 1))`, rounded to the nearest.
pub const fn ubmr(clock: u32, baud: u32) -> u32 {
    (clock + baud / 2) / baud - 1
}

pub struct ImxIuart {
    base: usize,
}

impl ImxIuart {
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

    fn set(&self, offset: usize, bits: u32, on: bool) {
        let value = self.read(offset);
        self.write(offset, if on { value | bits } else { value & !bits });
    }

    /// Whether something was lost straight after the byte that came as `word`, which is then said no more.
    fn overrun(&self, word: u32) -> bool {
        let lost = word & URXD_OVRRUN != 0 && self.read(USR2) & USR2_ORE != 0;
        if lost {
            self.write(USR2, USR2_ORE);
        }
        lost
    }

    /// The next byte, if one has come, and whether it came with an error, which drops it. An overrun, which lost what
    /// came after it, is cleared, and the byte is good.
    fn take(&self) -> Option<(u8, bool)> {
        if self.read(USR2) & USR2_RDR == 0 {
            return None;
        }
        let word = self.read(URXD);
        self.overrun(word);
        let error = word & URXD_ERR != 0 && word & (URXD_FRMERR | URXD_BRK | URXD_PRERR) != 0;
        Some((word as u8, error))
    }
}

impl Uart for ImxIuart {
    fn init(&self) {
        self.write(UCR1, 0);
        // A soft reset, done when SRST reads back set.
        self.write(UCR2, 0);
        while self.read(UCR2) & UCR2_SRST == 0 {}
        self.write(UCR3, UCR3_RXDMUXSEL);
        self.write(UCR4, 0);
        self.write(UFCR, UFCR_RFDIV_1 | UFCR_TXTL_2 | UFCR_RXTL_1);
        self.write(UBIR, 15);
        self.write(UBMR, ubmr(node::CLOCK_FREQUENCY, node::CURRENT_SPEED));
        self.write(ONEMS, node::CLOCK_FREQUENCY / 1000);
        self.write(UCR2, UCR2_SRST | UCR2_RXEN | UCR2_TXEN | UCR2_WS | UCR2_IRTS);
        self.write(UCR1, UCR1_UARTEN);
        // Anything said before now is of no interest.
        self.write(USR2, USR2_ORE);
    }

    fn putc(&self, byte: u8) {
        while self.read(UTS) & UTS_TXFULL != 0 {}
        self.write(UTXD, u32::from(byte));
    }

    fn poll_in(&self) -> Option<u8> {
        loop {
            match self.take()? {
                (byte, false) => return Some(byte),
                (_, true) => continue,
            }
        }
    }

    fn rx_interrupt(&self, enable: bool) {
        self.set(UCR1, UCR1_RRDYEN, enable);
    }

    fn drain(&self) {
        while self.read(USR2) & USR2_TXDC == 0 {}
    }
}

#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
mod irq {
    use super::*;
    use crate::serial::{RxStop, UartIrq};

    const UCR1_TRDYEN: u32 = 1 << 13;

    impl UartIrq for ImxIuart {
        const TX_FIFO: usize = 32;

        fn irq_init(&self) {
            self.set(UCR1, UCR1_RRDYEN | UCR1_TRDYEN, false);
        }

        fn tx_irq(&self, enable: bool) {
            self.set(UCR1, UCR1_TRDYEN, enable);
        }

        fn rx_irq(&self, enable: bool) {
            self.set(UCR1, UCR1_RRDYEN, enable);
        }

        fn fifo_fill(&self, data: &[u8]) -> usize {
            let mut count = 0;
            while count < data.len().min(Self::TX_FIFO) && self.read(UTS) & UTS_TXFULL == 0 {
                self.write(UTXD, u32::from(data[count]));
                count += 1;
            }
            count
        }

        /// A byte with an overrun is kept, and the overrun said after it; one with a framing or parity error or a
        /// break is dropped, and reading stops there.
        fn fifo_read(&self, buf: &mut [u8]) -> (usize, Option<RxStop>) {
            let mut count = 0;
            while count < buf.len() {
                if self.read(USR2) & USR2_RDR == 0 {
                    break;
                }
                let word = self.read(URXD);
                if word & URXD_ERR != 0 {
                    let why = if word & URXD_BRK != 0 {
                        Some(RxStop::Break)
                    } else if word & URXD_PRERR != 0 {
                        Some(RxStop::Parity)
                    } else if word & URXD_FRMERR != 0 {
                        Some(RxStop::Framing)
                    } else {
                        None
                    };
                    if self.overrun(word) {
                        buf[count] = word as u8;
                        return (count + 1, Some(RxStop::Overrun));
                    }
                    if why.is_some() {
                        return (count, why);
                    }
                }
                buf[count] = word as u8;
                count += 1;
            }
            (count, None)
        }
    }
}
