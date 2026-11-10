//! CDC ACM, `USBD_CDC_ACM_CLASS`: a serial port for the host, as Zephyr's `usbd_cdc_acm`, with
//! `USBD_CDC_ACM_RX_SIZE` and `USBD_CDC_ACM_TX_SIZE` bytes waiting each way. [`port`] is a
//! [`hermes_drivers::serial::Uart`], so anything that writes to a UART can write to the host.

use super::{kick, lock, wait_until};
use hermes_kcore::usbd::cdc_acm::{CdcAcm, LineCoding};

const RX: usize = hermes_config::USBD_CDC_ACM_RX_SIZE as usize;
const TX: usize = hermes_config::USBD_CDC_ACM_TX_SIZE as usize;

pub(crate) type Acm = CdcAcm<RX, TX>;

/// The device's serial port.
pub struct Port;

static PORT: Port = Port;

pub fn port() -> &'static Port {
    &PORT
}

impl Port {
    /// Writes as much of `data` as there's room for within `millis`, saying how much that was.
    pub fn write(&self, data: &[u8], millis: u64) -> usize {
        let mut written = 0;
        wait_until(millis, |stack| {
            written += stack.functions.acm.write(&data[written..]);
            written == data.len()
        });
        written
    }

    /// Waits up to `millis` for something from the host, and takes as much as fits in `out`.
    pub fn read(&self, out: &mut [u8], millis: u64) -> usize {
        let mut read = 0;
        wait_until(millis, |stack| {
            read = stack.functions.acm.read(out);
            read > 0
        });
        read
    }

    /// Waits up to `millis` for everything written to have been taken by the host.
    pub fn flush(&self, millis: u64) -> bool {
        wait_until(millis, |stack| stack.functions.acm.drained())
    }

    /// What the host last set the line to.
    pub fn line_coding(&self) -> LineCoding {
        lock().functions.acm.line_coding()
    }

    /// DTR and RTS, as the host last set them.
    pub fn control_lines(&self) -> u16 {
        lock().functions.acm.control_lines()
    }

    /// Tells the host the line's inputs: bit 0 DCD, 1 DSR, 2 a break, 3 ring.
    pub fn set_serial_state(&self, state: u16) {
        lock().functions.acm.set_serial_state(state);
        kick();
    }

    pub fn breaks(&self) -> u32 {
        lock().functions.acm.breaks()
    }
}

impl hermes_drivers::serial::Uart for Port {
    fn init(&self) {}

    /// Waits for room, for as long as it takes.
    fn putc(&self, byte: u8) {
        while self.write(&[byte], 1000) == 0 {}
    }

    fn poll_in(&self) -> Option<u8> {
        let mut byte = [0u8; 1];
        let read = lock().functions.acm.read(&mut byte);
        kick();
        (read == 1).then_some(byte[0])
    }

    /// There's no interrupt for a byte from the host: [`Port::read`] waits for one instead.
    fn rx_interrupt(&self, _enable: bool) {}
}
