//! Analog Devices MAX32 UART, as on the MAX78000: Zephyr's `uart_max32`. Its clock is gated in GCR, which
//! `crate::soc::max32` opens from the node's `clock-gate`, and its baud clock, the peripheral clock, has to be
//! turned on in its own CTRL and said to be ready before it sends. Bytes go both ways through 8-byte FIFOs, at
//! one register.
//!
//! What it says of errors, a framing or parity error or an overrun, is in its interrupt flags, about the FIFO
//! rather than about a byte: so they're cleared, and what's in the FIFO is kept.

use super::Uart;
use crate::soc::max32;
use hermes_dt::chosen::console as node;

const CTRL: usize = 0x00;
const STATUS: usize = 0x04;
const INT_EN: usize = 0x08;
const INT_FL: usize = 0x0c;
const CLKDIV: usize = 0x10;
const FIFO: usize = 0x20;

/// How many bytes in the receive FIFO raise RX_THD: one.
const CTRL_RX_THD_1: u32 = 1;
const CTRL_TX_FLUSH: u32 = 1 << 8;
const CTRL_RX_FLUSH: u32 = 1 << 9;
/// CHAR_SIZE: 8 bits.
const CTRL_CHAR_8: u32 = 0b11 << 10;
const CTRL_BCLKEN: u32 = 1 << 15;
const CTRL_BCLKRDY: u32 = 1 << 19;

const STATUS_TX_BUSY: u32 = 1 << 0;
const STATUS_RX_EM: u32 = 1 << 4;
const STATUS_TX_EM: u32 = 1 << 6;
const STATUS_TX_FULL: u32 = 1 << 7;

const INT_RX_FERR: u32 = 1 << 0;
const INT_RX_PAR: u32 = 1 << 1;
const INT_RX_OV: u32 = 1 << 3;
const INT_RX_THD: u32 = 1 << 4;
/// What the receiver says, all cleared together.
const INT_RX: u32 = INT_RX_FERR | INT_RX_PAR | INT_RX_OV | INT_RX_THD;

/// The divider for `baud` from the baud clock at `clock`, rounded to the nearest: the user guide's CLKDIV.
pub const fn divider(clock: u32, baud: u32) -> u32 {
    (clock + baud / 2) / baud
}

pub struct Max32Uart {
    base: usize,
}

impl Max32Uart {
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

impl Uart for Max32Uart {
    fn init(&self) {
        max32::clock_enable(node::CLOCK_GATE[0], node::CLOCK_GATE[1]);
        max32::pinmux(&node::PINMUX);
        self.write(INT_EN, 0);
        self.write(CTRL, CTRL_TX_FLUSH | CTRL_RX_FLUSH);
        self.write(INT_FL, !0);
        self.write(CLKDIV, divider(node::CLOCK_FREQUENCY, node::CURRENT_SPEED));
        // 8 data bits, no parity, 1 stop bit, no flow control, from the peripheral clock.
        self.write(CTRL, CTRL_CHAR_8 | CTRL_RX_THD_1 | CTRL_BCLKEN);
        while self.read(CTRL) & CTRL_BCLKRDY == 0 {}
    }

    fn putc(&self, byte: u8) {
        while self.read(STATUS) & STATUS_TX_FULL != 0 {}
        self.write(FIFO, u32::from(byte));
    }

    /// The flags are cleared before the FIFO is looked at, so a byte that comes after it's found empty sets them
    /// again, and its interrupt with them: RX_THD stays set until it's cleared, whatever the FIFO holds.
    fn poll_in(&self) -> Option<u8> {
        self.write(INT_FL, INT_RX);
        if self.read(STATUS) & STATUS_RX_EM != 0 {
            return None;
        }
        Some(self.read(FIFO) as u8)
    }

    fn rx_interrupt(&self, enable: bool) {
        let int_en = self.read(INT_EN);
        self.write(INT_EN, if enable { int_en | INT_RX_THD } else { int_en & !INT_RX_THD });
    }

    fn drain(&self) {
        while self.read(STATUS) & (STATUS_TX_EM | STATUS_TX_BUSY) != STATUS_TX_EM {}
    }
}
