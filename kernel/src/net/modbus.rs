//! Modbus TCP on a socket, by the MBAP header in front of what `kcore::modbus` makes and reads. The client has
//! function codes 1 to 6 and 16; the server, those and 15.

use super::SocketError;
use super::socket::TcpStream;
use crate::time::Timeout;
use core::net::SocketAddr;
pub use hermes_kcore::modbus::{Device, Exception, ModbusError};
use hermes_kcore::modbus::{
    MAX_PDU, MBAP_LEN, READ_COILS, READ_DISCRETE_INPUTS, READ_HOLDING_REGISTERS, READ_INPUT_REGISTERS,
    WRITE_SINGLE_COIL, WRITE_SINGLE_REGISTER, check_echo, check_registers_written, parse_bits, parse_mbap,
    parse_registers, serve, write_mbap, write_read_request, write_registers_request, write_single_request,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    Socket(SocketError),
    Modbus(ModbusError),
    /// The connection ended part way through a message, or an earlier request left it no use for another.
    Closed,
}

impl From<SocketError> for Error {
    fn from(error: SocketError) -> Self {
        Self::Socket(error)
    }
}

impl From<ModbusError> for Error {
    fn from(error: ModbusError) -> Self {
        Self::Modbus(error)
    }
}

fn read_exact(stream: &mut TcpStream, out: &mut [u8], timeout: Timeout) -> Result<(), Error> {
    if stream.read_full(out, timeout)? == out.len() {
        Ok(())
    } else {
        Err(Error::Closed)
    }
}

/// Answers requests on a connection for as long as it lasts, which is `Ok` when the other end ends it. After an error the
/// connection is to be dropped and not served again: it can be part way through a request, or an answer.
pub fn serve_connection<D: Device>(stream: &mut TcpStream, device: &mut D, timeout: Timeout) -> Result<(), Error> {
    loop {
        let mut header = [0; MBAP_LEN];
        if stream.read(&mut header[..1], timeout)? == 0 {
            return Ok(());
        }
        read_exact(stream, &mut header[1..], timeout)?;
        let (transaction, unit, length) = parse_mbap(&header)?;
        let mut request = [0; MAX_PDU];
        read_exact(stream, &mut request[..length], timeout)?;
        let mut response = [0; MAX_PDU];
        let answer = serve(device, &request[..length], &mut response);
        write_mbap(transaction, unit, answer, &mut header);
        stream.write_all(&header, timeout)?;
        stream.write_all(&response[..answer], timeout)?;
    }
}

/// Asks a server for things, one at a time.
///
/// A request that got no answer, for want of time or whatever else, is the last one: half of it may have gone, or its
/// answer may still come where the next one's should. Every one after it is [`Error::Closed`], and what's left is to
/// connect again. An answer that says no, [`ModbusError::Exception`], is an answer.
pub struct Client {
    stream: TcpStream,
    /// Between an answer and the next request.
    in_step: bool,
    transaction: u16,
    unit: u8,
}

impl Client {
    pub fn connect(to: SocketAddr, unit: u8, timeout: Timeout) -> Result<Self, Error> {
        Ok(Self {
            stream: TcpStream::connect(to, timeout)?,
            in_step: true,
            transaction: 0,
            unit,
        })
    }

    fn exchange(&mut self, request: &[u8], response: &mut [u8; MAX_PDU], timeout: Timeout) -> Result<usize, Error> {
        if !core::mem::take(&mut self.in_step) {
            return Err(Error::Closed);
        }
        self.transaction = self.transaction.wrapping_add(1);
        let mut header = [0; MBAP_LEN];
        write_mbap(self.transaction, self.unit, request.len(), &mut header);
        self.stream.write_all(&header, timeout)?;
        self.stream.write_all(request, timeout)?;
        read_exact(&mut self.stream, &mut header, timeout)?;
        let (transaction, unit, length) = parse_mbap(&header)?;
        if transaction != self.transaction || unit != self.unit {
            return Err(Error::Modbus(ModbusError::NotOurs));
        }
        read_exact(&mut self.stream, &mut response[..length], timeout)?;
        self.in_step = true;
        Ok(length)
    }

    /// Reads registers into `out`, as many as it has room for.
    pub fn read_holding_registers(&mut self, start: u16, out: &mut [u16], timeout: Timeout) -> Result<usize, Error> {
        let mut request = [0; 5];
        let length = write_read_request(READ_HOLDING_REGISTERS, start, out.len(), &mut request)?;
        let mut response = [0; MAX_PDU];
        let answer = self.exchange(&request[..length], &mut response, timeout)?;
        Ok(parse_registers(READ_HOLDING_REGISTERS, &response[..answer], out)?)
    }

    /// Reads input registers into `out`, as many as it has room for.
    pub fn read_input_registers(&mut self, start: u16, out: &mut [u16], timeout: Timeout) -> Result<usize, Error> {
        let mut request = [0; 5];
        let length = write_read_request(READ_INPUT_REGISTERS, start, out.len(), &mut request)?;
        let mut response = [0; MAX_PDU];
        let answer = self.exchange(&request[..length], &mut response, timeout)?;
        Ok(parse_registers(READ_INPUT_REGISTERS, &response[..answer], out)?)
    }

    /// Reads `out.len()` coils from `start`.
    pub fn read_coils(&mut self, start: u16, out: &mut [bool], timeout: Timeout) -> Result<(), Error> {
        self.read_bits(READ_COILS, start, out, timeout)
    }

    /// Reads `out.len()` discrete inputs from `start`.
    pub fn read_discrete_inputs(&mut self, start: u16, out: &mut [bool], timeout: Timeout) -> Result<(), Error> {
        self.read_bits(READ_DISCRETE_INPUTS, start, out, timeout)
    }

    fn read_bits(&mut self, function: u8, start: u16, out: &mut [bool], timeout: Timeout) -> Result<(), Error> {
        let mut request = [0; 5];
        let length = write_read_request(function, start, out.len(), &mut request)?;
        let mut response = [0; MAX_PDU];
        let answer = self.exchange(&request[..length], &mut response, timeout)?;
        Ok(parse_bits(function, &response[..answer], out)?)
    }

    pub fn write_coil(&mut self, address: u16, on: bool, timeout: Timeout) -> Result<(), Error> {
        self.write_single(WRITE_SINGLE_COIL, address, if on { 0xff00 } else { 0 }, timeout)
    }

    pub fn write_register(&mut self, address: u16, value: u16, timeout: Timeout) -> Result<(), Error> {
        self.write_single(WRITE_SINGLE_REGISTER, address, value, timeout)
    }

    fn write_single(&mut self, function: u8, address: u16, value: u16, timeout: Timeout) -> Result<(), Error> {
        let mut request = [0; 5];
        let length = write_single_request(function, address, value, &mut request)?;
        let mut response = [0; MAX_PDU];
        let answer = self.exchange(&request[..length], &mut response, timeout)?;
        Ok(check_echo(&request[..length], &response[..answer])?)
    }

    pub fn write_registers(&mut self, start: u16, values: &[u16], timeout: Timeout) -> Result<(), Error> {
        let mut request = [0; MAX_PDU];
        let length = write_registers_request(start, values, &mut request)?;
        let mut response = [0; MAX_PDU];
        let answer = self.exchange(&request[..length], &mut response, timeout)?;
        Ok(check_registers_written(&request[..length], &response[..answer])?)
    }
}
