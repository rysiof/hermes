//! Modbus, after Zephyr's `subsys/modbus`, by the Modbus application protocol v1.1b3: requests and responses, a
//! server's handling of them for a device's coils and registers, and the two ways of carrying them: RTU, with a
//! CRC, for serial lines, and the header that goes in front on TCP. Timing on a serial line, which is how
//! RTU finds where a frame starts, is for whoever has the serial line.

/// What the standard calls an exception, which a server sends back.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Exception {
    IllegalFunction = 1,
    IllegalAddress = 2,
    IllegalValue = 3,
    DeviceFailure = 4,
}

/// Why a message can't be used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModbusError {
    /// Its length, or a CRC, is wrong, or its fields are.
    Malformed,
    TooSmall,
    /// A response from a server saying no.
    Exception(u8),
    /// Not an answer to this request.
    NotOurs,
}

pub const READ_COILS: u8 = 1;
pub const READ_DISCRETE_INPUTS: u8 = 2;
pub const READ_HOLDING_REGISTERS: u8 = 3;
pub const READ_INPUT_REGISTERS: u8 = 4;
pub const WRITE_SINGLE_COIL: u8 = 5;
pub const WRITE_SINGLE_REGISTER: u8 = 6;
pub const WRITE_MULTIPLE_COILS: u8 = 15;
pub const WRITE_MULTIPLE_REGISTERS: u8 = 16;

/// The longest a message can be, without what carries it.
pub const MAX_PDU: usize = 253;
pub const MAX_RTU: usize = 256;
pub const MBAP_LEN: usize = 7;
pub const TCP_PORT: u16 = 502;
const EXCEPTION_FLAG: u8 = 0x80;
const MAX_READ_BITS: u16 = 2000;
const MAX_READ_REGISTERS: u16 = 125;
const MAX_WRITE_BITS: u16 = 1968;
const MAX_WRITE_REGISTERS: u16 = 123;

/// A device's data, as a server sees it. Whatever it doesn't have, the default says so.
pub trait Device {
    fn read_coil(&mut self, _address: u16) -> Result<bool, Exception> {
        Err(Exception::IllegalAddress)
    }
    fn read_discrete_input(&mut self, _address: u16) -> Result<bool, Exception> {
        Err(Exception::IllegalAddress)
    }
    fn read_holding_register(&mut self, _address: u16) -> Result<u16, Exception> {
        Err(Exception::IllegalAddress)
    }
    fn read_input_register(&mut self, _address: u16) -> Result<u16, Exception> {
        Err(Exception::IllegalAddress)
    }
    fn write_coil(&mut self, _address: u16, _value: bool) -> Result<(), Exception> {
        Err(Exception::IllegalAddress)
    }
    fn write_holding_register(&mut self, _address: u16, _value: u16) -> Result<(), Exception> {
        Err(Exception::IllegalAddress)
    }
}

fn be16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*bytes.get(at)?, *bytes.get(at + 1)?]))
}

fn range_ok(start: u16, count: u16, most: u16) -> bool {
    (1..=most).contains(&count) && start.checked_add(count - 1).is_some()
}

/// Answers a request, with the device doing what it says, and returns the response's length. A response is
/// always written: an exception, if that's what it comes to.
pub fn serve<D: Device>(device: &mut D, request: &[u8], response: &mut [u8; MAX_PDU]) -> usize {
    let function = request.first().copied().unwrap_or(0);
    match serve_inner(device, request, response) {
        Ok(length) => length,
        Err(exception) => {
            response[0] = function | EXCEPTION_FLAG;
            response[1] = exception as u8;
            2
        }
    }
}

fn serve_inner<D: Device>(device: &mut D, request: &[u8], out: &mut [u8; MAX_PDU]) -> Result<usize, Exception> {
    let function = *request.first().ok_or(Exception::IllegalFunction)?;
    let start = be16(request, 1);
    let second = be16(request, 3);
    out[0] = function;
    match function {
        READ_COILS | READ_DISCRETE_INPUTS => {
            let (start, count) = start
                .zip(second)
                .filter(|_| request.len() == 5)
                .ok_or(Exception::IllegalValue)?;
            if !range_ok(start, count, MAX_READ_BITS) {
                return Err(Exception::IllegalValue);
            }
            let bytes = usize::from(count).div_ceil(8);
            out[1] = bytes as u8;
            out[2..2 + bytes].fill(0);
            for bit in 0..count {
                let address = start + bit;
                let on = if function == READ_COILS {
                    device.read_coil(address)?
                } else {
                    device.read_discrete_input(address)?
                };
                if on {
                    out[2 + usize::from(bit / 8)] |= 1 << (bit % 8);
                }
            }
            Ok(2 + bytes)
        }
        READ_HOLDING_REGISTERS | READ_INPUT_REGISTERS => {
            let (start, count) = start
                .zip(second)
                .filter(|_| request.len() == 5)
                .ok_or(Exception::IllegalValue)?;
            if !range_ok(start, count, MAX_READ_REGISTERS) {
                return Err(Exception::IllegalValue);
            }
            out[1] = (count * 2) as u8;
            for index in 0..count {
                let address = start + index;
                let value = if function == READ_HOLDING_REGISTERS {
                    device.read_holding_register(address)?
                } else {
                    device.read_input_register(address)?
                };
                let at = 2 + usize::from(index) * 2;
                out[at..at + 2].copy_from_slice(&value.to_be_bytes());
            }
            Ok(2 + usize::from(count) * 2)
        }
        WRITE_SINGLE_COIL => {
            let (address, value) = start
                .zip(second)
                .filter(|_| request.len() == 5)
                .ok_or(Exception::IllegalValue)?;
            let on = match value {
                0xff00 => true,
                0x0000 => false,
                _ => return Err(Exception::IllegalValue),
            };
            device.write_coil(address, on)?;
            out[..5].copy_from_slice(request);
            Ok(5)
        }
        WRITE_SINGLE_REGISTER => {
            let (address, value) = start
                .zip(second)
                .filter(|_| request.len() == 5)
                .ok_or(Exception::IllegalValue)?;
            device.write_holding_register(address, value)?;
            out[..5].copy_from_slice(request);
            Ok(5)
        }
        WRITE_MULTIPLE_COILS => {
            let (start, count) = start.zip(second).ok_or(Exception::IllegalValue)?;
            let declared = usize::from(*request.get(5).ok_or(Exception::IllegalValue)?);
            if !range_ok(start, count, MAX_WRITE_BITS)
                || declared != usize::from(count).div_ceil(8)
                || request.len() != 6 + declared
            {
                return Err(Exception::IllegalValue);
            }
            for bit in 0..count {
                let on = request[6 + usize::from(bit / 8)] >> (bit % 8) & 1 != 0;
                device.write_coil(start + bit, on)?;
            }
            out[1..5].copy_from_slice(&request[1..5]);
            Ok(5)
        }
        WRITE_MULTIPLE_REGISTERS => {
            let (start, count) = start.zip(second).ok_or(Exception::IllegalValue)?;
            let declared = usize::from(*request.get(5).ok_or(Exception::IllegalValue)?);
            if !range_ok(start, count, MAX_WRITE_REGISTERS)
                || declared != usize::from(count) * 2
                || request.len() != 6 + declared
            {
                return Err(Exception::IllegalValue);
            }
            for index in 0..count {
                let value = be16(request, 6 + usize::from(index) * 2).ok_or(Exception::IllegalValue)?;
                device.write_holding_register(start + index, value)?;
            }
            out[1..5].copy_from_slice(&request[1..5]);
            Ok(5)
        }
        _ => Err(Exception::IllegalFunction),
    }
}

/// Writes a request to read `count` registers, or bits, by this function, if it's as many as one can ask for.
pub fn write_read_request(function: u8, start: u16, count: usize, out: &mut [u8]) -> Result<usize, ModbusError> {
    let most = match function {
        READ_COILS | READ_DISCRETE_INPUTS => MAX_READ_BITS,
        _ => MAX_READ_REGISTERS,
    };
    let count = u16::try_from(count)
        .ok()
        .filter(|&count| range_ok(start, count, most))
        .ok_or(ModbusError::Malformed)?;
    write_two(function, start, count, out)
}

fn write_two(function: u8, first: u16, second: u16, out: &mut [u8]) -> Result<usize, ModbusError> {
    let out = out.get_mut(..5).ok_or(ModbusError::TooSmall)?;
    out[0] = function;
    out[1..3].copy_from_slice(&first.to_be_bytes());
    out[3..5].copy_from_slice(&second.to_be_bytes());
    Ok(5)
}

/// Writes a request to set registers.
pub fn write_registers_request(start: u16, values: &[u16], out: &mut [u8]) -> Result<usize, ModbusError> {
    if values.is_empty() || values.len() > usize::from(MAX_WRITE_REGISTERS) {
        return Err(ModbusError::Malformed);
    }
    let length = 6 + values.len() * 2;
    let out = out.get_mut(..length).ok_or(ModbusError::TooSmall)?;
    out[0] = WRITE_MULTIPLE_REGISTERS;
    out[1..3].copy_from_slice(&start.to_be_bytes());
    out[3..5].copy_from_slice(&(values.len() as u16).to_be_bytes());
    out[5] = (values.len() * 2) as u8;
    for (value, to) in values.iter().zip(out[6..].as_chunks_mut::<2>().0.iter_mut()) {
        to.copy_from_slice(&value.to_be_bytes());
    }
    Ok(length)
}

/// Writes a request that carries one address and one value: writing a single coil, whose value is 0xff00 for on
/// and 0 for off, or a single register.
pub fn write_single_request(function: u8, address: u16, value: u16, out: &mut [u8]) -> Result<usize, ModbusError> {
    write_two(function, address, value, out)
}

/// Checks that the answer to a single write is its echo, as the standard has a server answer.
pub fn check_echo(request: &[u8], response: &[u8]) -> Result<(), ModbusError> {
    check_response(request.first().copied().unwrap_or(0), response)?;
    if response == request {
        Ok(())
    } else {
        Err(ModbusError::Malformed)
    }
}

/// Checks that the answer to [`write_registers_request`]'s says it set those it was told to: where from, and how many.
pub fn check_registers_written(request: &[u8], response: &[u8]) -> Result<(), ModbusError> {
    check_echo(request.get(..5).ok_or(ModbusError::Malformed)?, response)
}

/// Reads the bits out of a response to reading `out.len()` coils or discrete inputs, the first in the lowest
/// bit of the first byte.
pub fn parse_bits(function: u8, response: &[u8], out: &mut [bool]) -> Result<(), ModbusError> {
    let rest = check_response(function, response)?;
    let (&bytes, data) = rest.split_first().ok_or(ModbusError::Malformed)?;
    if usize::from(bytes) != data.len() || data.len() != out.len().div_ceil(8) {
        return Err(ModbusError::Malformed);
    }
    for (index, bit) in out.iter_mut().enumerate() {
        *bit = data[index / 8] >> (index % 8) & 1 != 0;
    }
    Ok(())
}

/// Checks a response is to this function, and returns what's in it after the function code.
pub fn check_response(function: u8, response: &[u8]) -> Result<&[u8], ModbusError> {
    let (&got, rest) = response.split_first().ok_or(ModbusError::Malformed)?;
    if got == function | EXCEPTION_FLAG {
        return Err(ModbusError::Exception(*rest.first().ok_or(ModbusError::Malformed)?));
    }
    if got != function {
        return Err(ModbusError::NotOurs);
    }
    Ok(rest)
}

/// Reads the registers out of a response to reading them.
pub fn parse_registers(function: u8, response: &[u8], out: &mut [u16]) -> Result<usize, ModbusError> {
    let rest = check_response(function, response)?;
    let (&bytes, data) = rest.split_first().ok_or(ModbusError::Malformed)?;
    let bytes = usize::from(bytes);
    if bytes != data.len() || !bytes.is_multiple_of(2) {
        return Err(ModbusError::Malformed);
    }
    let count = bytes / 2;
    if count > out.len() {
        return Err(ModbusError::TooSmall);
    }
    for (pair, to) in data.as_chunks::<2>().0.iter().zip(out.iter_mut()) {
        *to = u16::from_be_bytes(*pair);
    }
    Ok(count)
}

/// Modbus's CRC, which goes low byte first.
pub fn crc(data: &[u8]) -> u16 {
    crate::crc::crc16_reflect(0xa001, 0xffff, data)
}

/// Writes an RTU frame: unit, message, CRC.
pub fn write_rtu(unit: u8, pdu: &[u8], out: &mut [u8]) -> Result<usize, ModbusError> {
    let length = 1 + pdu.len() + 2;
    if pdu.len() > MAX_PDU {
        return Err(ModbusError::Malformed);
    }
    let out = out.get_mut(..length).ok_or(ModbusError::TooSmall)?;
    out[0] = unit;
    out[1..=pdu.len()].copy_from_slice(pdu);
    let check = crc(&out[..=pdu.len()]);
    out[pdu.len() + 1..].copy_from_slice(&check.to_le_bytes());
    Ok(length)
}

/// Checks an RTU frame, and returns its unit and message.
pub fn parse_rtu(frame: &[u8]) -> Result<(u8, &[u8]), ModbusError> {
    if frame.len() < 4 || frame.len() > MAX_RTU {
        return Err(ModbusError::Malformed);
    }
    let (body, check) = frame.split_at(frame.len() - 2);
    if crc(body) != u16::from_le_bytes([check[0], check[1]]) {
        return Err(ModbusError::Malformed);
    }
    Ok((body[0], &body[1..]))
}

/// Writes what goes before a message on TCP.
pub fn write_mbap(transaction: u16, unit: u8, pdu_length: usize, out: &mut [u8; MBAP_LEN]) {
    out[0..2].copy_from_slice(&transaction.to_be_bytes());
    out[2..4].fill(0);
    out[4..6].copy_from_slice(&((pdu_length + 1) as u16).to_be_bytes());
    out[6] = unit;
}

/// What goes before a message on TCP: its transaction number, its unit, and how long the message is.
pub fn parse_mbap(header: &[u8; MBAP_LEN]) -> Result<(u16, u8, usize), ModbusError> {
    let length = usize::from(u16::from_be_bytes([header[4], header[5]]));
    if header[2..4] != [0, 0] || length < 2 || length - 1 > MAX_PDU {
        return Err(ModbusError::Malformed);
    }
    Ok((u16::from_be_bytes([header[0], header[1]]), header[6], length - 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::{vec, vec::Vec};

    struct Bank {
        coils: [bool; 64],
        registers: [u16; 64],
        fail_at: Option<u16>,
    }

    impl Bank {
        fn new() -> Self {
            Self {
                coils: [false; 64],
                registers: [0; 64],
                fail_at: None,
            }
        }
    }

    impl Device for Bank {
        fn read_coil(&mut self, address: u16) -> Result<bool, Exception> {
            self.coils
                .get(usize::from(address))
                .copied()
                .ok_or(Exception::IllegalAddress)
        }
        fn read_holding_register(&mut self, address: u16) -> Result<u16, Exception> {
            self.registers
                .get(usize::from(address))
                .copied()
                .ok_or(Exception::IllegalAddress)
        }
        fn write_coil(&mut self, address: u16, value: bool) -> Result<(), Exception> {
            *self
                .coils
                .get_mut(usize::from(address))
                .ok_or(Exception::IllegalAddress)? = value;
            Ok(())
        }
        fn write_holding_register(&mut self, address: u16, value: u16) -> Result<(), Exception> {
            if self.fail_at == Some(address) {
                return Err(Exception::DeviceFailure);
            }
            *self
                .registers
                .get_mut(usize::from(address))
                .ok_or(Exception::IllegalAddress)? = value;
            Ok(())
        }
    }

    fn ask(bank: &mut Bank, request: &[u8]) -> Vec<u8> {
        let mut out = [0; MAX_PDU];
        let length = serve(bank, request, &mut out);
        out[..length].to_vec()
    }

    // The examples in the application protocol document, section 6.
    #[test]
    fn the_standards_own_examples() {
        let mut bank = Bank::new();
        // 6.1: read coils 20 to 38, with 0xcd, 0x6b, 0x05.
        let pattern = [0xcdu8, 0x6b, 0x05];
        for bit in 0..19 {
            bank.coils[19 + bit] = pattern[bit / 8] >> (bit % 8) & 1 != 0;
        }
        assert_eq!(ask(&mut bank, &[1, 0, 0x13, 0, 0x13]), [1, 3, 0xcd, 0x6b, 0x05]);
        // 6.3: read holding registers 108 to 110, here shifted into what this bank has.
        bank.registers[8] = 0x022b;
        bank.registers[9] = 0;
        bank.registers[10] = 0x64;
        assert_eq!(ask(&mut bank, &[3, 0, 8, 0, 3]), [3, 6, 0x02, 0x2b, 0, 0, 0, 0x64]);
        // 6.5: write coil 173, on.
        assert_eq!(ask(&mut bank, &[5, 0, 0x2d, 0xff, 0]), [5, 0, 0x2d, 0xff, 0]);
        assert!(bank.coils[0x2d]);
        // 6.6: write register 2, 3.
        assert_eq!(ask(&mut bank, &[6, 0, 1, 0, 3]), [6, 0, 1, 0, 3]);
        assert_eq!(bank.registers[1], 3);
        // 6.11: write coils 20 to 29, with 0xcd, 0x01.
        assert_eq!(
            ask(&mut bank, &[15, 0, 0x13, 0, 0x0a, 2, 0xcd, 0x01]),
            [15, 0, 0x13, 0, 0x0a]
        );
        assert!(bank.coils[0x13] && !bank.coils[0x14] && bank.coils[0x15]);
        assert!(bank.coils[0x1b] && !bank.coils[0x1c]);
        // 6.12: write 2 registers, 0x000a and 0x0102.
        assert_eq!(ask(&mut bank, &[16, 0, 1, 0, 2, 4, 0, 0x0a, 1, 2]), [16, 0, 1, 0, 2]);
        assert_eq!(bank.registers[1..3], [0x0a, 0x102]);
    }

    #[test]
    fn exceptions_for_what_it_cant_do() {
        let mut bank = Bank::new();
        assert_eq!(ask(&mut bank, &[0x2b, 0]), [0xab, 1], "a function that isn't");
        assert_eq!(ask(&mut bank, &[3, 0, 200, 0, 1]), [0x83, 2], "an address past the end");
        assert_eq!(ask(&mut bank, &[3, 0, 0, 0, 0]), [0x83, 3], "reading none");
        assert_eq!(ask(&mut bank, &[3, 0, 0, 0, 126]), [0x83, 3], "reading too many");
        assert_eq!(ask(&mut bank, &[3, 0xff, 0xff, 0, 2]), [0x83, 3], "wrapping round");
        assert_eq!(ask(&mut bank, &[1, 0, 0, 7, 0xd1]), [0x81, 3], "too many bits");
        assert_eq!(ask(&mut bank, &[5, 0, 0, 0x12, 0x34]), [0x85, 3], "a coil is on or off");
        assert_eq!(ask(&mut bank, &[3, 0, 0, 0]), [0x83, 3], "cut short");
        assert_eq!(ask(&mut bank, &[3, 0, 0, 0, 1, 9]), [0x83, 3], "with more after it");
        assert_eq!(
            ask(&mut bank, &[16, 0, 0, 0, 2, 3, 0, 1, 0]),
            [0x90, 3],
            "bytes don't match registers"
        );
        assert_eq!(
            ask(&mut bank, &[16, 0, 0, 0, 2, 4, 0, 1]),
            [0x90, 3],
            "fewer bytes than it says"
        );
        assert_eq!(
            ask(&mut bank, &[15, 0, 0, 0, 9, 1, 0]),
            [0x8f, 3],
            "fewer bytes than bits"
        );
        assert_eq!(ask(&mut bank, &[]), [0x80, 1], "nothing");
        assert_eq!(ask(&mut bank, &[2, 0, 0, 0, 1]), [0x82, 2], "not a thing this one has");
        bank.fail_at = Some(1);
        assert_eq!(ask(&mut bank, &[6, 0, 1, 0, 1]), [0x86, 4], "the device itself");
    }

    #[test]
    fn the_largest_reads_fit() {
        struct Everything;
        impl Device for Everything {
            fn read_coil(&mut self, address: u16) -> Result<bool, Exception> {
                Ok(address.is_multiple_of(2))
            }
            fn read_input_register(&mut self, address: u16) -> Result<u16, Exception> {
                Ok(address)
            }
        }
        let mut out = [0; MAX_PDU];
        assert_eq!(serve(&mut Everything, &[1, 0, 0, 0x07, 0xd0], &mut out), 2 + 250);
        assert_eq!(out[1], 250);
        assert_eq!(out[2], 0x55);
        assert_eq!(serve(&mut Everything, &[4, 0, 0, 0, 125], &mut out), 252);
        assert_eq!(out[1], 250);
        assert_eq!(&out[250..252], &[0, 124]);
    }

    #[test]
    fn rtu_as_the_serial_line_guide_has_it() {
        // Reading 3 registers at 0x6b from unit 0x11, as a well known worked example has it.
        let mut out = [0; 16];
        let length = write_rtu(0x11, &[3, 0, 0x6b, 0, 3], &mut out).unwrap();
        assert_eq!(&out[..length], &[0x11, 3, 0, 0x6b, 0, 3, 0x76, 0x87]);
        let (unit, pdu) = parse_rtu(&out[..length]).unwrap();
        assert_eq!(unit, 0x11);
        assert_eq!(pdu, &[3, 0, 0x6b, 0, 3]);
        assert_eq!(crc(&[1, 4, 2, 0xff, 0xff]), 0x80b8);
        for at in 0..length {
            let mut bad = out;
            bad[at] ^= 1;
            assert_eq!(parse_rtu(&bad[..length]), Err(ModbusError::Malformed), "byte {at}");
        }
        assert_eq!(parse_rtu(&out[..3]), Err(ModbusError::Malformed));
        assert_eq!(parse_rtu(&[0; 300]), Err(ModbusError::Malformed));
        assert_eq!(write_rtu(1, &[0; 254], &mut [0; 300]), Err(ModbusError::Malformed));
        assert_eq!(write_rtu(1, &[0; 4], &mut [0; 6]), Err(ModbusError::TooSmall));
    }

    #[test]
    fn the_tcp_header() {
        let mut header = [0; MBAP_LEN];
        write_mbap(0x1234, 9, 5, &mut header);
        assert_eq!(header, [0x12, 0x34, 0, 0, 0, 6, 9]);
        assert_eq!(parse_mbap(&header), Ok((0x1234, 9, 5)));
        assert_eq!(
            parse_mbap(&[0, 0, 0, 1, 0, 6, 9]),
            Err(ModbusError::Malformed),
            "another protocol"
        );
        assert_eq!(
            parse_mbap(&[0, 0, 0, 0, 0, 1, 9]),
            Err(ModbusError::Malformed),
            "nothing in it"
        );
        assert_eq!(
            parse_mbap(&[0, 0, 0, 0, 0xff, 0xff, 9]),
            Err(ModbusError::Malformed),
            "too long"
        );
    }

    #[test]
    fn a_client_reads_what_a_server_says() {
        let mut bank = Bank::new();
        let mut request = [0; 64];
        let length = write_registers_request(4, &[11, 22, 33], &mut request).unwrap();
        let answer = ask(&mut bank, &request[..length]);
        assert_eq!(check_registers_written(&request[..length], &answer), Ok(()));
        for (at, other) in [(2, 5), (4, 2)] {
            let mut answer = answer.clone();
            answer[at] = other;
            assert_eq!(
                check_registers_written(&request[..length], &answer),
                Err(ModbusError::Malformed),
                "others than those asked"
            );
        }
        assert_eq!(
            check_registers_written(&request[..length], &[0x90, 2]),
            Err(ModbusError::Exception(2))
        );
        let length = write_read_request(READ_HOLDING_REGISTERS, 4, 3, &mut request).unwrap();
        let response = ask(&mut bank, &request[..length]);
        let mut out = [0; 3];
        assert_eq!(parse_registers(READ_HOLDING_REGISTERS, &response, &mut out), Ok(3));
        assert_eq!(out, [11, 22, 33]);
        assert_eq!(
            parse_registers(READ_HOLDING_REGISTERS, &response, &mut [0; 2]),
            Err(ModbusError::TooSmall)
        );
        assert_eq!(
            parse_registers(READ_INPUT_REGISTERS, &response, &mut out),
            Err(ModbusError::NotOurs)
        );
        let length = write_read_request(READ_HOLDING_REGISTERS, 900, 1, &mut request).unwrap();
        let response = ask(&mut bank, &request[..length]);
        assert_eq!(
            parse_registers(READ_HOLDING_REGISTERS, &response, &mut out),
            Err(ModbusError::Exception(2))
        );
        assert_eq!(
            parse_registers(READ_HOLDING_REGISTERS, &[3, 3, 0, 1, 2], &mut out),
            Err(ModbusError::Malformed)
        );
        assert_eq!(
            parse_registers(READ_HOLDING_REGISTERS, &[3, 9, 0, 1], &mut out),
            Err(ModbusError::Malformed)
        );
        for (function, start, count) in [
            (READ_HOLDING_REGISTERS, 0, 0),
            (READ_HOLDING_REGISTERS, 0, 126),
            (READ_INPUT_REGISTERS, 0, 0x1_0001),
            (READ_INPUT_REGISTERS, 0xffff, 2),
            (READ_COILS, 0, 2001),
            (READ_DISCRETE_INPUTS, 0, 0x1_0001),
        ] {
            assert_eq!(
                write_read_request(function, start, count, &mut request),
                Err(ModbusError::Malformed),
                "{count} from {start} by function {function}"
            );
        }
        assert_eq!(
            write_registers_request(0, &[], &mut request),
            Err(ModbusError::Malformed)
        );
        assert_eq!(
            write_registers_request(0, &[0; 124], &mut [0; 300]),
            Err(ModbusError::Malformed)
        );
    }

    #[test]
    fn a_client_s_requests_and_what_it_reads_are_the_standard_s_examples() {
        let mut request = [0; 8];
        // §6.1: coils 20 to 38, and the five bytes of them, the first in the lowest bit.
        let length = write_read_request(READ_COILS, 19, 19, &mut request).unwrap();
        assert_eq!(request[..length], [0x01, 0x00, 0x13, 0x00, 0x13]);
        let mut coils = [false; 19];
        parse_bits(READ_COILS, &[0x01, 0x03, 0xcd, 0x6b, 0x05], &mut coils).unwrap();
        let expected = [
            1, 0, 1, 1, 0, 0, 1, 1, /* 0xcd */ 1, 1, 0, 1, 0, 1, 1, 0, /* 0x6b */ 1, 0, 1, /* 0x05 */
        ];
        assert_eq!(coils.map(u8::from), expected);
        // §6.2: discrete inputs 197 to 218.
        let mut inputs = [false; 22];
        parse_bits(READ_DISCRETE_INPUTS, &[0x02, 0x03, 0xac, 0xdb, 0x35], &mut inputs).unwrap();
        assert!(!inputs[0] && !inputs[1] && inputs[2] && inputs[3] && inputs[20] && inputs[21]);
        // A byte too few, or too many, for the count asked for.
        assert_eq!(
            parse_bits(READ_COILS, &[0x01, 0x02, 0xcd, 0x6b], &mut coils),
            Err(ModbusError::Malformed)
        );
        assert_eq!(
            parse_bits(READ_COILS, &[0x01, 0x04, 0xcd, 0x6b, 0x05, 0], &mut coils),
            Err(ModbusError::Malformed)
        );
        // §6.4: input register 9 holds 10.
        let length = write_read_request(READ_INPUT_REGISTERS, 8, 1, &mut request).unwrap();
        assert_eq!(request[..length], [0x04, 0x00, 0x08, 0x00, 0x01]);
        let mut registers = [0; 1];
        assert_eq!(
            parse_registers(READ_INPUT_REGISTERS, &[0x04, 0x02, 0x00, 0x0a], &mut registers),
            Ok(1)
        );
        assert_eq!(registers, [10]);
        // §6.5 and §6.6: single writes, answered by their echo.
        let length = write_single_request(WRITE_SINGLE_COIL, 172, 0xff00, &mut request).unwrap();
        assert_eq!(request[..length], [0x05, 0x00, 0xac, 0xff, 0x00]);
        assert_eq!(check_echo(&request[..length], &[0x05, 0x00, 0xac, 0xff, 0x00]), Ok(()));
        assert_eq!(
            check_echo(&request[..length], &[0x05, 0x00, 0xac, 0x00, 0x00]),
            Err(ModbusError::Malformed)
        );
        assert_eq!(
            check_echo(&request[..length], &[0x85, 0x02]),
            Err(ModbusError::Exception(2))
        );
        let length = write_single_request(WRITE_SINGLE_REGISTER, 1, 3, &mut request).unwrap();
        assert_eq!(request[..length], [0x06, 0x00, 0x01, 0x00, 0x03]);
    }

    #[test]
    fn anything_at_all_is_survived() {
        let mut rng = Rng::new(61);
        let mut bank = Bank::new();
        for _ in 0..300_000 {
            let length = rng.below(40) as usize;
            let mut request = vec![0u8; length];
            for byte in &mut request {
                *byte = rng.next() as u8;
            }
            if length > 0 {
                request[0] = [1, 2, 3, 4, 5, 6, 15, 16, 99][rng.below(9) as usize];
            }
            let mut out = [0; MAX_PDU];
            let answer = serve(&mut bank, &request, &mut out);
            assert!(answer <= MAX_PDU);
            let _ = parse_rtu(&request);
        }
    }
}
