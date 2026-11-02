//! Gaisler's APBUART. The baud rate is left alone: QEMU doesn't pace it, and what QEMU's boot code would
//! have set for real is a board's business. Its registers are words, in the CPU's own byte order.

use super::Uart;

const DATA: usize = 0x00;
const STATUS: usize = 0x04;
const CONTROL: usize = 0x08;

const STATUS_DATA_READY: u32 = 1 << 0;
const STATUS_TX_REGISTER_EMPTY: u32 = 1 << 2;
const CONTROL_RX_ENABLE: u32 = 1 << 0;
const CONTROL_TX_ENABLE: u32 = 1 << 1;
const CONTROL_RX_INTERRUPT: u32 = 1 << 2;

pub struct Apbuart {
    base: usize,
}

impl Apbuart {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }

    fn read(&self, offset: usize) -> u32 {
        // SAFETY: this device's register block, from the devicetree.
        unsafe { ((self.base + offset) as *const u32).read_volatile() }
    }

    fn write(&self, offset: usize, value: u32) {
        // SAFETY: this device's register block, from the devicetree.
        unsafe { ((self.base + offset) as *mut u32).write_volatile(value) };
    }
}

impl Uart for Apbuart {
    fn init(&self) {
        self.write(CONTROL, CONTROL_RX_ENABLE | CONTROL_TX_ENABLE);
    }

    fn putc(&self, byte: u8) {
        while self.read(STATUS) & STATUS_TX_REGISTER_EMPTY == 0 {}
        self.write(DATA, byte as u32);
    }

    fn poll_in(&self) -> Option<u8> {
        (self.read(STATUS) & STATUS_DATA_READY != 0).then(|| self.read(DATA) as u8)
    }

    fn rx_interrupt(&self, enable: bool) {
        let control = CONTROL_RX_ENABLE | CONTROL_TX_ENABLE | if enable { CONTROL_RX_INTERRUPT } else { 0 };
        self.write(CONTROL, control);
    }
}
