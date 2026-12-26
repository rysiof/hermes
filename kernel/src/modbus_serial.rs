//! Modbus RTU on a serial line, after Zephyr's `modbus_serial.c`: what `kcore::modbus` makes and reads, in frames that
//! end when the line has been quiet for three and a half characters, over any [`Pipe`], such as the board's modem UART.
//!
//! ```ignore
//! let line = Line::new(hermes::modem::uart::open().unwrap(), 19_200)?;
//! line.serve(17, &mut plc, Timeout::Forever)?;
//! ```
//!
//! It's one unit's end of the line. RS-485's driver enable, ASCII mode and the functions that are only for serial lines
//! (7, 8, 11, 12 and 17) aren't here.

use crate::lock::{KCell, KernelGuard};
use crate::modem::pipe::{self, Deadline, Pipe};
use crate::time::{self, Timeout};
pub use hermes_kcore::modbus::{Device, Exception, ModbusError};
use hermes_kcore::modbus::{
    MAX_PDU, MAX_RTU, READ_COILS, READ_DISCRETE_INPUTS, READ_HOLDING_REGISTERS, READ_INPUT_REGISTERS,
    WRITE_SINGLE_COIL, WRITE_SINGLE_REGISTER, check_echo, check_registers_written, parse_bits, parse_registers,
    parse_rtu, serve, write_read_request, write_registers_request, write_rtu, write_single_request,
};

/// The unit a request to all of them is for, which none of them answers.
pub const BROADCAST: u8 = 0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// Nothing came, or nothing that was for this end, or the line was never quiet.
    TimedOut,
    /// A frame was too long, or its CRC wrong, or the other end said no, or what was asked is more than a request can
    /// say.
    Modbus(ModbusError),
    /// A read from [`BROADCAST`], which nobody would answer, or a line with no speed.
    Invalid,
}

impl From<ModbusError> for Error {
    fn from(error: ModbusError) -> Self {
        Self::Modbus(error)
    }
}

/// A serial line with Modbus RTU on it.
pub struct Line {
    pipe: &'static dyn Pipe,
    /// The quiet that ends a frame, in ticks.
    gap: u64,
    /// How long a character takes, in microseconds, rounded up.
    character: u64,
    /// When the last frame sent has gone, in ticks.
    gone_at: KCell<u64>,
}

impl Line {
    /// The line that `pipe` is, at `baud`. A character is eleven bits, and past 19200 baud the quiet stays 1.75 ms, as
    /// the standard has it (Modbus over serial line v1.02, §2.5.1.1).
    pub const fn new(pipe: &'static dyn Pipe, baud: u32) -> Result<Self, Error> {
        if baud == 0 {
            return Err(Error::Invalid);
        }
        let gap = if baud > 19_200 { 1750 } else { 38_500_000 / baud as u64 };
        Ok(Self {
            pipe,
            // A tick more, as the first can be nearly over.
            gap: time::micros_to_ticks(gap) + 1,
            character: 11_000_000_u64.div_ceil(baud as u64),
            gone_at: KCell::new(0),
        })
    }

    /// The next frame, which has come once the line's quiet: its length in `frame`, or that it was too long.
    fn receive(&self, frame: &mut [u8; MAX_RTU], deadline: Deadline) -> Result<usize, Error> {
        let mut length = pipe::read(self.pipe, frame, deadline.remaining());
        if length == 0 {
            return Err(Error::TimedOut);
        }
        let mut too_long = false;
        loop {
            let mut more = [0; 32];
            let count = pipe::read(self.pipe, &mut more, Timeout::Ticks(self.gap));
            if count == 0 {
                break;
            }
            // No frame is as long as this, so something on the line won't stop.
            if too_long && deadline.passed() {
                return Err(Error::TimedOut);
            }
            match frame.get_mut(length..length + count) {
                Some(rest) => {
                    rest.copy_from_slice(&more[..count]);
                    length += count;
                }
                None => too_long = true,
            }
        }
        if too_long {
            return Err(ModbusError::Malformed.into());
        }
        Ok(length)
    }

    /// Waits for the line to have been quiet for long enough that a frame sent now is told from the one before, which
    /// can be the last sent here, when nobody answers it. Whatever else is still on the line is thrown away.
    fn wait_for_quiet(&self, deadline: Deadline) -> Result<(), Error> {
        let mut scratch = [0; 32];
        loop {
            let gone_at = *self.gone_at.get(&mut KernelGuard::lock().token);
            let quiet = self.gap + gone_at.saturating_sub(time::now());
            if pipe::read(self.pipe, &mut scratch, Timeout::Ticks(quiet)) == 0 {
                return Ok(());
            }
            if deadline.passed() {
                return Err(Error::TimedOut);
            }
        }
    }

    fn send(&self, unit: u8, pdu: &[u8]) -> Result<(), Error> {
        let mut frame = [0; MAX_RTU];
        let length = write_rtu(unit, pdu, &mut frame)?;
        self.pipe.write(&frame[..length]);
        // A pipe can take bytes sooner than the line does, and doesn't say how many it still has: as if it were all.
        let going = time::micros_to_ticks(self.character * length as u64);
        *self.gone_at.get(&mut KernelGuard::lock().token) = time::now() + going;
        Ok(())
    }

    /// Waits for a request to `unit`, or to every unit, has the device do what it says and, unless it was to them all,
    /// answers. Says which function it was. What's for other units, or was spoilt on the way, is passed over, as the
    /// standard has it: whoever asked will ask again.
    pub fn serve<D: Device>(&self, unit: u8, device: &mut D, timeout: Timeout) -> Result<u8, Error> {
        let deadline = Deadline::new(timeout);
        loop {
            let mut frame = [0; MAX_RTU];
            let length = match self.receive(&mut frame, deadline) {
                Ok(length) => length,
                Err(Error::TimedOut) => return Err(Error::TimedOut),
                Err(_) => continue,
            };
            let Ok((to, request)) = parse_rtu(&frame[..length]) else {
                continue;
            };
            if to != unit && to != BROADCAST {
                continue;
            }
            let mut response = [0; MAX_PDU];
            let answer = serve(device, request, &mut response);
            // The line's been quiet for as long as it has to be, or this would still be receiving.
            if to != BROADCAST {
                self.send(unit, &response[..answer])?;
            }
            return Ok(request[0]);
        }
    }

    /// Asks `unit`, and waits for its answer, in `timeout` altogether, passing over anyone else's: another unit can be
    /// late with what it was asked before.
    fn exchange(
        &self,
        unit: u8,
        request: &[u8],
        response: &mut [u8; MAX_PDU],
        timeout: Timeout,
    ) -> Result<usize, Error> {
        let deadline = Deadline::new(timeout);
        self.wait_for_quiet(deadline)?;
        self.send(unit, request)?;
        loop {
            let mut frame = [0; MAX_RTU];
            let length = self.receive(&mut frame, deadline)?;
            let (from, answer) = parse_rtu(&frame[..length])?;
            if from == unit {
                response[..answer.len()].copy_from_slice(answer);
                return Ok(answer.len());
            }
        }
    }

    /// Tells every unit, which none of them answers.
    fn tell_all(&self, request: &[u8], timeout: Timeout) -> Result<(), Error> {
        self.wait_for_quiet(Deadline::new(timeout))?;
        self.send(BROADCAST, request)
    }

    /// Asks `unit` for `count` of what `function` reads.
    fn read(
        &self,
        function: u8,
        unit: u8,
        start: u16,
        count: usize,
        response: &mut [u8; MAX_PDU],
        timeout: Timeout,
    ) -> Result<usize, Error> {
        if unit == BROADCAST {
            return Err(Error::Invalid);
        }
        let mut request = [0; 5];
        write_read_request(function, start, count, &mut request)?;
        self.exchange(unit, &request, response, timeout)
    }

    fn read_registers(
        &self,
        function: u8,
        unit: u8,
        start: u16,
        out: &mut [u16],
        timeout: Timeout,
    ) -> Result<(), Error> {
        let mut response = [0; MAX_PDU];
        let answer = self.read(function, unit, start, out.len(), &mut response, timeout)?;
        if parse_registers(function, &response[..answer], out)? != out.len() {
            return Err(ModbusError::Malformed.into());
        }
        Ok(())
    }

    /// Reads `out.len()` holding registers of `unit`'s from `start`.
    pub fn read_holding_registers(&self, unit: u8, start: u16, out: &mut [u16], timeout: Timeout) -> Result<(), Error> {
        self.read_registers(READ_HOLDING_REGISTERS, unit, start, out, timeout)
    }

    /// Reads `out.len()` input registers.
    pub fn read_input_registers(&self, unit: u8, start: u16, out: &mut [u16], timeout: Timeout) -> Result<(), Error> {
        self.read_registers(READ_INPUT_REGISTERS, unit, start, out, timeout)
    }

    fn read_bits(&self, function: u8, unit: u8, start: u16, out: &mut [bool], timeout: Timeout) -> Result<(), Error> {
        let mut response = [0; MAX_PDU];
        let answer = self.read(function, unit, start, out.len(), &mut response, timeout)?;
        Ok(parse_bits(function, &response[..answer], out)?)
    }

    /// Reads `out.len()` coils.
    pub fn read_coils(&self, unit: u8, start: u16, out: &mut [bool], timeout: Timeout) -> Result<(), Error> {
        self.read_bits(READ_COILS, unit, start, out, timeout)
    }

    /// Reads `out.len()` discrete inputs.
    pub fn read_discrete_inputs(&self, unit: u8, start: u16, out: &mut [bool], timeout: Timeout) -> Result<(), Error> {
        self.read_bits(READ_DISCRETE_INPUTS, unit, start, out, timeout)
    }

    fn write_single(&self, function: u8, unit: u8, address: u16, value: u16, timeout: Timeout) -> Result<(), Error> {
        let mut request = [0; 5];
        write_single_request(function, address, value, &mut request)?;
        if unit == BROADCAST {
            return self.tell_all(&request, timeout);
        }
        let mut response = [0; MAX_PDU];
        let answer = self.exchange(unit, &request, &mut response, timeout)?;
        Ok(check_echo(&request, &response[..answer])?)
    }

    /// Sets a coil of `unit`'s, or of every unit's by [`BROADCAST`], which nobody answers.
    pub fn write_coil(&self, unit: u8, address: u16, on: bool, timeout: Timeout) -> Result<(), Error> {
        self.write_single(WRITE_SINGLE_COIL, unit, address, if on { 0xff00 } else { 0 }, timeout)
    }

    /// Sets a register, or everyone's.
    pub fn write_register(&self, unit: u8, address: u16, value: u16, timeout: Timeout) -> Result<(), Error> {
        self.write_single(WRITE_SINGLE_REGISTER, unit, address, value, timeout)
    }

    /// Sets registers from `start`, or everyone's.
    pub fn write_registers(&self, unit: u8, start: u16, values: &[u16], timeout: Timeout) -> Result<(), Error> {
        let mut request = [0; MAX_PDU];
        let length = write_registers_request(start, values, &mut request)?;
        if unit == BROADCAST {
            return self.tell_all(&request[..length], timeout);
        }
        let mut response = [0; MAX_PDU];
        let answer = self.exchange(unit, &request[..length], &mut response, timeout)?;
        Ok(check_registers_written(&request[..length], &response[..answer])?)
    }
}
