use super::Uart;
use core::arch::asm;

const LSR: u16 = 5;
const LSR_THRE: u8 = 1 << 5;

pub struct Ns16550Pio {
    port: u16,
}

impl Ns16550Pio {
    pub const fn new(port: usize) -> Self {
        Self { port: port as u16 }
    }
}

impl Uart for Ns16550Pio {
    fn init(&self) {}

    fn putc(&self, byte: u8) {
        // SAFETY: `port` is this device's I/O range, from the devicetree.
        unsafe {
            loop {
                let status: u8;
                asm!("in al, dx", in("dx") self.port + LSR, out("al") status, options(nomem, nostack));
                if status & LSR_THRE != 0 {
                    break;
                }
            }
            asm!("out dx, al", in("dx") self.port, in("al") byte, options(nomem, nostack));
        }
    }
}
