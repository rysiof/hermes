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
