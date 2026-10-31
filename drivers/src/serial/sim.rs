use super::Uart;

pub struct SimConsole;

impl SimConsole {
    pub const fn new(_base: usize) -> Self {
        Self
    }
}

impl Uart for SimConsole {
    fn init(&self) {}

    fn putc(&self, byte: u8) {
        hermes_arch::console_write(byte);
    }

    fn poll_in(&self) -> Option<u8> {
        hermes_arch::console_read()
    }

    fn rx_interrupt(&self, enable: bool) {
        hermes_arch::console_rx_line(enable.then_some(hermes_dt::chosen::console::IRQ));
    }
}
