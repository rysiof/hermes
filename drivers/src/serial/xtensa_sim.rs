//! What QEMU's `sim` has for a console: asking the simulator. There's no interrupt, and nothing here
//! reads, as that would stop everything till something came.

use super::Uart;

pub struct XtensaSimConsole;

impl XtensaSimConsole {
    pub const fn new(_base: usize) -> Self {
        Self
    }
}

impl Uart for XtensaSimConsole {
    fn init(&self) {}

    fn putc(&self, byte: u8) {
        hermes_arch::console_write(byte);
    }

    fn poll_in(&self) -> Option<u8> {
        None
    }

    fn rx_interrupt(&self, _enable: bool) {}
}
