use super::Uart;
use core::arch::asm;

const RBR: u16 = 0;
const IER: u16 = 1;
const FCR: u16 = 2;
const MCR: u16 = 4;
const LSR: u16 = 5;
const IER_RX_READY: u8 = 1 << 0;
/// Enabled and cleared, interrupting at 8 bytes of its 16, as Zephyr's does, or when they've stopped
/// coming with some waiting. At 1 byte there'd be an interrupt for each.
const FCR_ENABLE_AND_CLEAR: u8 = 0b1000_0111;
/// On a PC, OUT2 is what connects the UART's interrupt to the interrupt controller.
const MCR_DTR_RTS_OUT2: u8 = 0b1011;
const LSR_DATA_READY: u8 = 1 << 0;
const LSR_THRE: u8 = 1 << 5;

pub struct Ns16550Pio {
    port: u16,
}

impl Ns16550Pio {
    pub const fn new(port: usize) -> Self {
        Self { port: port as u16 }
    }

    fn read(&self, register: u16) -> u8 {
        let value: u8;
        // SAFETY: `port` is this device's I/O range, from the devicetree.
        unsafe { asm!("in al, dx", in("dx") self.port + register, out("al") value, options(nomem, nostack)) };
        value
    }

    fn write(&self, register: u16, value: u8) {
        // SAFETY: `port` is this device's I/O range, from the devicetree.
        unsafe { asm!("out dx, al", in("dx") self.port + register, in("al") value, options(nomem, nostack)) };
    }
}

impl Uart for Ns16550Pio {
    fn init(&self) {}

    fn putc(&self, byte: u8) {
        while self.read(LSR) & LSR_THRE == 0 {}
        self.write(0, byte);
    }

    fn poll_in(&self) -> Option<u8> {
        (self.read(LSR) & LSR_DATA_READY != 0).then(|| self.read(RBR))
    }

    fn rx_interrupt(&self, enable: bool) {
        if enable {
            self.write(FCR, FCR_ENABLE_AND_CLEAR);
            self.write(MCR, MCR_DTR_RTS_OUT2);
        }
        self.write(IER, if enable { IER_RX_READY } else { 0 });
    }
}
