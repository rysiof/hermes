use super::Uart;

const FR: usize = 0x18 / 4;
const FR_TXFF: u32 = 1 << 5;

pub struct Pl011 {
    base: usize,
}

impl Pl011 {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }
}

impl Uart for Pl011 {
    fn init(&self) {}

    fn putc(&self, byte: u8) {
        let base = self.base as *mut u32;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe {
            while base.add(FR).read_volatile() & FR_TXFF != 0 {}
            base.write_volatile(byte as u32);
        }
    }
}
