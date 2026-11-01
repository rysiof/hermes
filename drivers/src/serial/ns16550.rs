use super::Uart;

/// A board's bus can put these further apart than a byte each.
const SHIFT: usize = hermes_config::UART_NS16550_REG_SHIFT as usize;
const RBR: usize = 0;
const IER: usize = 1 << SHIFT;
const FCR: usize = 2 << SHIFT;
const MCR: usize = 4 << SHIFT;
const LSR: usize = 5 << SHIFT;
const IER_RX_READY: u8 = 1 << 0;
/// Enabled and cleared, interrupting at 8 bytes of its 16, as Zephyr's does, or when they've stopped
/// coming with some waiting. At 1 byte there'd be an interrupt for each.
const FCR_ENABLE_AND_CLEAR: u8 = 0b1000_0111;
/// OUT2 is what connects the interrupt to the outside world on a PC, and is harmless elsewhere.
const MCR_DTR_RTS_OUT2: u8 = 0b1011;
const LSR_DATA_READY: u8 = 1 << 0;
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

    fn poll_in(&self) -> Option<u8> {
        let base = self.base as *mut u8;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe { (base.add(LSR).read_volatile() & LSR_DATA_READY != 0).then(|| base.add(RBR).read_volatile()) }
    }

    fn rx_interrupt(&self, enable: bool) {
        let base = self.base as *mut u8;
        // SAFETY: `base` is this device's register block, from the devicetree.
        unsafe {
            if enable {
                base.add(FCR).write_volatile(FCR_ENABLE_AND_CLEAR);
                base.add(MCR).write_volatile(MCR_DTR_RTS_OUT2);
            }
            base.add(IER).write_volatile(if enable { IER_RX_READY } else { 0 });
        }
    }
}
