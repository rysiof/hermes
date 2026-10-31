use super::Uart;

// Register offsets, in words.
const FR: usize = 0x18 / 4;
const CR: usize = 0x30 / 4;
const IMSC: usize = 0x38 / 4;
const ICR: usize = 0x44 / 4;
const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;
const CR_UARTEN: u32 = 1 << 0;
const CR_TXE: u32 = 1 << 8;
const CR_RXE: u32 = 1 << 9;
/// A byte arriving, and with a FIFO on, bytes sitting there for a while.
const INT_RX_AND_TIMEOUT: u32 = 1 << 4 | 1 << 6;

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

    fn poll_in(&self) -> Option<u8> {
        let base = self.base as *mut u32;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe { (base.add(FR).read_volatile() & FR_RXFE == 0).then(|| base.read_volatile() as u8) }
    }

    fn rx_interrupt(&self, enable: bool) {
        let base = self.base as *mut u32;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe {
            if enable {
                let control = base.add(CR).read_volatile();
                base.add(CR).write_volatile(control | CR_UARTEN | CR_TXE | CR_RXE);
                base.add(ICR).write_volatile(INT_RX_AND_TIMEOUT);
            }
            base.add(IMSC)
                .write_volatile(if enable { INT_RX_AND_TIMEOUT } else { 0 });
        }
    }
}
