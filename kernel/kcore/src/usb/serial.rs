//! Serial ports on USB: FTDI's FT232, which is what QEMU's `usb-serial` is, and CDC's abstract control
//! model, which is what most other USB serial ports are. Both are bulk endpoints each way once they're set
//! up; an FT232 starts every packet it sends with two bytes of its line's status, which are taken out here.

use super::request_type::{CLASS, INTERFACE, VENDOR};
use super::{Pipes, Setup, UsbError};

const FTDI_RESET: u8 = 0;
const FTDI_MODEM_CTRL: u8 = 1;
const FTDI_SET_FLOW_CTRL: u8 = 2;
const FTDI_SET_BAUD_RATE: u8 = 3;
const FTDI_SET_DATA: u8 = 4;
const FTDI_SET_LATENCY_TIMER: u8 = 9;
/// DTR and RTS on, each with its enable bit.
const FTDI_DTR_RTS_ON: u16 = 0x0303;
const FTDI_BASE_CLOCK: u32 = 48_000_000;
/// Two bytes of status at the start of every packet an FT232 sends.
pub const FTDI_STATUS_LENGTH: usize = 2;

const SET_LINE_CODING: u8 = 0x20;
const SET_CONTROL_LINE_STATE: u8 = 0x22;
/// DTR and RTS.
const CONTROL_LINES_ON: u16 = 0x0003;

/// What a line's set to: Zephyr's `uart_config`, for the parts USB serial ports have.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LineCoding {
    pub baud: u32,
    pub data_bits: u8,
    /// 0 none, 1 odd, 2 even.
    pub parity: u8,
    /// 1 or 2.
    pub stop_bits: u8,
}

impl Default for LineCoding {
    fn default() -> Self {
        Self {
            baud: 115_200,
            data_bits: 8,
            parity: 0,
            stop_bits: 1,
        }
    }
}

impl LineCoding {
    /// CDC's 7 bytes: the rate, stop bits as 0 for one and 2 for two, parity, and data bits.
    pub fn to_cdc(self) -> [u8; 7] {
        let [a, b, c, d] = self.baud.to_le_bytes();
        [
            a,
            b,
            c,
            d,
            if self.stop_bits == 2 { 2 } else { 0 },
            self.parity,
            self.data_bits,
        ]
    }
}

/// An FT232's divisor for a rate, as `wValue` and `wIndex`: Linux's `ftdi_232bm_baud_base_to_divisor`,
/// eighths of the 3 MHz clock with the fraction in the top two bits and the next one in the index.
pub fn ftdi_divisor(baud: u32) -> Result<(u16, u16), UsbError> {
    const FRACTIONS: [u32; 8] = [0, 3, 2, 4, 1, 5, 6, 7];
    if baud == 0 || baud > 3_000_000 {
        return Err(UsbError::Unsupported);
    }
    let eighths = (FTDI_BASE_CLOCK + baud) / (2 * baud);
    let mut divisor = eighths >> 3 | FRACTIONS[(eighths & 7) as usize] << 14;
    // The two the chip treats as special: 3 MHz itself, and 2 MHz.
    if divisor == 1 {
        divisor = 0;
    } else if divisor == 0x4001 {
        divisor = 1;
    }
    Ok((divisor as u16, (divisor >> 16) as u16))
}

/// Resets an FT232, sets its line and turns DTR and RTS on.
pub fn start_ftdi<P: Pipes>(pipes: &mut P, line: LineCoding) -> Result<(), UsbError> {
    let out = |request: u8, value: u16, index: u16| Setup::new(VENDOR, request, value, index, 0);
    // Index 0 is the only port there is, which some chips number 1.
    pipes.control_out(out(FTDI_RESET, 0, 0), &[])?;
    let (value, index) = ftdi_divisor(line.baud)?;
    pipes.control_out(out(FTDI_SET_BAUD_RATE, value, index), &[])?;
    let parity = u16::from(line.parity.min(2));
    let stop = if line.stop_bits == 2 { 2u16 } else { 0 };
    pipes.control_out(
        out(FTDI_SET_DATA, u16::from(line.data_bits) | parity << 8 | stop << 11, 0),
        &[],
    )?;
    pipes.control_out(out(FTDI_SET_FLOW_CTRL, 0, 0), &[])?;
    pipes.control_out(out(FTDI_MODEM_CTRL, FTDI_DTR_RTS_ON, 0), &[])?;
    // Data that's waiting is sent within a millisecond, rather than the default 16.
    pipes.control_out(out(FTDI_SET_LATENCY_TIMER, 1, 0), &[])
}

/// Sets a CDC ACM port's line, and turns DTR and RTS on.
pub fn start_cdc_acm<P: Pipes>(pipes: &mut P, control: u8, line: LineCoding) -> Result<(), UsbError> {
    let index = u16::from(control);
    pipes.control_out(
        Setup::new(CLASS | INTERFACE, SET_LINE_CODING, 0, index, 7),
        &line.to_cdc(),
    )?;
    pipes.control_out(
        Setup::new(CLASS | INTERFACE, SET_CONTROL_LINE_STATE, CONTROL_LINES_ON, index, 0),
        &[],
    )
}

/// An FT232's bulk IN data with the status taken out of each packet: `packet` is the endpoint's packet
/// size. Returns the bytes left in `data`, at its start. A packet with nothing but status is nothing.
pub fn ftdi_strip(data: &mut [u8], packet: usize) -> usize {
    let mut written = 0;
    let mut at = 0;
    while at < data.len() {
        let end = (at + packet).min(data.len());
        let start = (at + FTDI_STATUS_LENGTH).min(end);
        data.copy_within(start..end, written);
        written += end - start;
        at = end;
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::fake::{Descriptors, FakeDevice};

    #[test]
    fn divisors_are_ftdis() {
        // As FTDI's application note AN232B-05 lists them.
        assert_eq!(ftdi_divisor(115_200), Ok((0x001a, 0)));
        assert_eq!(ftdi_divisor(9600), Ok((0x4138, 0)));
        assert_eq!(ftdi_divisor(38_400), Ok((0xc04e, 0)));
        assert_eq!(ftdi_divisor(3_000_000), Ok((0, 0)));
        assert_eq!(ftdi_divisor(2_000_000), Ok((1, 0)));
        assert_eq!(ftdi_divisor(0), Err(UsbError::Unsupported));
    }

    #[test]
    fn status_comes_out_of_every_packet() {
        let mut data = [0x01, 0x60, b'a', b'b', 0x01, 0x60, b'c'];
        assert_eq!(ftdi_strip(&mut data, 4), 3);
        assert_eq!(&data[..3], b"abc");
        let mut empty = [0x01, 0x60];
        assert_eq!(ftdi_strip(&mut empty, 64), 0);
        let mut nothing = [];
        assert_eq!(ftdi_strip(&mut nothing, 64), 0);
        // One byte of a packet is less than its status, and nothing.
        let mut torn = [0x01, 0x60, b'x', 0x01];
        assert_eq!(ftdi_strip(&mut torn, 3), 1);
        assert_eq!(torn[0], b'x');
    }

    #[test]
    fn an_ftdi_is_set_up() {
        let mut device = FakeDevice::new(Descriptors::ftdi());
        start_ftdi(&mut device, LineCoding::default()).unwrap();
        let requests: std::vec::Vec<(u8, u16)> = device.requests.iter().map(|s| (s.request, s.value)).collect();
        assert_eq!(requests, [(0, 0), (3, 0x1a), (4, 8), (2, 0), (1, 0x0303), (9, 1)]);
    }

    #[test]
    fn cdc_line_coding() {
        let line = LineCoding {
            baud: 9600,
            data_bits: 7,
            parity: 2,
            stop_bits: 2,
        };
        assert_eq!(line.to_cdc(), [0x80, 0x25, 0, 0, 2, 2, 7]);
        let mut device = FakeDevice::new(Descriptors::cdc_acm());
        start_cdc_acm(&mut device, 0, line).unwrap();
        assert_eq!(device.requests[0].request, 0x20);
        assert_eq!(device.requests[0].length, 7);
        assert_eq!((device.requests[1].request, device.requests[1].value), (0x22, 3));
    }
}
