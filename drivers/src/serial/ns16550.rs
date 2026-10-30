use super::Uart;

const LSR: usize = 5;
const LSR_THRE: u8 = 1 << 5;

pub struct Ns16550 {
    base: usize,
}

impl Ns16550 {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }
}

impl Uart for Ns16550 {
    fn init(&self) {}

    fn putc(&self, byte: u8) {
        let base = self.base as *mut u8;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe {
            while base.add(LSR).read_volatile() & LSR_THRE == 0 {}
            base.write_volatile(byte);
        }
    }
}
