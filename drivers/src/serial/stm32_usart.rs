//! STM32 USART: Zephyr's `uart_stm32`. Two layouts of it, by the SoC's series. The F1, F2 and F4 have a status
//! register and one data register for both directions, and what went wrong with a byte is cleared by reading the
//! status and then the data. The L4, as the F7 and later, has a register each for the status, for clearing it, for
//! what came in and for what goes out, and its enable bit at the other end of CR1. The bits of the status and the
//! enables are where they were. It has to be clocked and its pins given to it first, which `crate::soc::stm32` does
//! from the devicetree, and its divider is worked out from the clock of its bus.
//!
//! A byte that came with an error is read and dropped.

use super::Uart;
use crate::soc::stm32;
use hermes_dt::chosen::console as node;

/// The F1, F2 and F4's.
#[cfg(not(CONFIG_SOC_SERIES_STM32L4X))]
mod layout {
    pub const SR: usize = 0x00;
    pub const RDR: usize = 0x04;
    pub const TDR: usize = 0x04;
    pub const BRR: usize = 0x08;
    pub const CR1: usize = 0x0c;
    pub const CR2: usize = 0x10;
    pub const CR3: usize = 0x14;
    pub const CR1_UE: u32 = 1 << 13;
}

/// The L4's, as RM0351 has it.
#[cfg(CONFIG_SOC_SERIES_STM32L4X)]
mod layout {
    pub const CR1: usize = 0x00;
    pub const CR2: usize = 0x04;
    pub const CR3: usize = 0x08;
    pub const BRR: usize = 0x0c;
    pub const SR: usize = 0x1c;
    /// Writing a status bit's place here clears it.
    pub const ICR: usize = 0x20;
    pub const RDR: usize = 0x24;
    pub const TDR: usize = 0x28;
    pub const CR1_UE: u32 = 1 << 0;
    /// The transmitter and the receiver, saying they've seen TE and RE.
    pub const SR_TEACK: u32 = 1 << 21;
    pub const SR_REACK: u32 = 1 << 22;
}

use layout::*;

const SR_PE: u32 = 1 << 0;
const SR_FE: u32 = 1 << 1;
const SR_NE: u32 = 1 << 2;
const SR_ORE: u32 = 1 << 3;
const SR_RXNE: u32 = 1 << 5;
const SR_TC: u32 = 1 << 6;
const SR_TXE: u32 = 1 << 7;
/// What says the byte that came with it is bad.
pub(crate) const SR_ERRORS: u32 = SR_PE | SR_FE | SR_NE | SR_ORE;

const CR1_RE: u32 = 1 << 2;
const CR1_TE: u32 = 1 << 3;
const CR1_RXNEIE: u32 = 1 << 5;

/// The divider for `baud` from a clock at `clock`, oversampling by 16: the 12 bits of mantissa and 4 of
/// fraction that BRR holds are the clock over the rate, rounded to the nearest sixteenth.
pub const fn divider(clock: u32, baud: u32) -> u32 {
    (clock + baud / 2) / baud
}

pub struct Stm32Usart {
    base: usize,
}

impl Stm32Usart {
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

    /// The byte that's arrived, with what the status said of it.
    fn take(&self) -> Option<(u8, u32)> {
        let status = self.read(SR);
        if status & (SR_RXNE | SR_ORE) == 0 {
            return None;
        }
        // Reading the data after the status is what clears RXNE, and on the F1 and F4 the errors too. The L4's
        // are cleared by ICR, and until they are, an overrun keeps the interrupt raised.
        let byte = self.read(RDR) as u8;
        #[cfg(CONFIG_SOC_SERIES_STM32L4X)]
        if status & SR_ERRORS != 0 {
            self.write(ICR, status & SR_ERRORS);
        }
        Some((byte, status & SR_ERRORS))
    }
}

impl Uart for Stm32Usart {
    fn init(&self) {
        stm32::clock_enable(node::CLOCK_GATE[0], node::CLOCK_GATE[1]);
        stm32::pinmux(&node::PINMUX);
        self.write(CR1, 0);
        // 8 data bits, no parity, 1 stop bit, no flow control: CR2 and CR3 as reset leaves them.
        self.write(CR2, 0);
        self.write(CR3, 0);
        self.write(BRR, divider(node::CLOCK_FREQUENCY, node::CURRENT_SPEED));
        self.write(CR1, CR1_UE | CR1_TE | CR1_RE);
        // The L4's transmitter and receiver take a moment to see that they're on.
        #[cfg(CONFIG_SOC_SERIES_STM32L4X)]
        while self.read(SR) & (SR_TEACK | SR_REACK) != SR_TEACK | SR_REACK {}
    }

    fn putc(&self, byte: u8) {
        while self.read(SR) & SR_TXE == 0 {}
        self.write(TDR, u32::from(byte));
    }

    /// A byte with a parity, framing or noise error is thrown away, and so is what an overrun left: what
    /// comes back is the next good byte, if there is one.
    fn poll_in(&self) -> Option<u8> {
        loop {
            let (byte, errors) = self.take()?;
            if errors == 0 {
                return Some(byte);
            }
        }
    }

    fn rx_interrupt(&self, enable: bool) {
        let cr1 = self.read(CR1);
        self.write(CR1, if enable { cr1 | CR1_RXNEIE } else { cr1 & !CR1_RXNEIE });
    }

    /// TXE only says the data register's free: the byte before may still be going out of the shift
    /// register, and would be lost if the machine stopped now.
    fn drain(&self) {
        while self.read(SR) & SR_TC == 0 {}
    }
}
