use super::Uart;

// Register offsets, in words.
const DATA: usize = 0;
const STATE: usize = 1;
const CTRL: usize = 2;
const BAUDDIV: usize = 4;
const STATE_TX_FULL: u32 = 1 << 0;
const CTRL_TX_EN: u32 = 1 << 0;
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
            base.add(CTRL).write_volatile(CTRL_TX_EN);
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
}
