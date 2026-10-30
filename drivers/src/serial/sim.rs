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
}
