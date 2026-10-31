//! An Intel ICH SMBus controller as an I2C bus, from the ICH9 datasheet (section 18.2) and Linux's
//! `i2c-i801`. Zephyr's `intel,pch-smbus` gives these a class of their own, but they're used here
//! for what's on the far side of one, which is EEPROMs.
//!
//! It's a controller of fixed-form transactions, so it can only do some of what `I2cBus` offers: at
//! most one command byte before a read, and at most 33 bytes in a write. Anything else is refused.

use super::{I2cError, I2cMsg, check_transfer};
use crate::regs::Regs;

const HST_STS: usize = 0x00;
const HST_CNT: usize = 0x02;
const HST_CMD: usize = 0x03;
const XMIT_SLVA: usize = 0x04;
const HST_D0: usize = 0x05;
const HST_D1: usize = 0x06;
const HOST_BLOCK_DB: usize = 0x07;
const AUX_CTL: usize = 0x0d;

const STS_HOST_BUSY: u32 = 1 << 0;
const STS_INTR: u32 = 1 << 1;
const STS_DEV_ERR: u32 = 1 << 2;
const STS_BUS_ERR: u32 = 1 << 3;
const STS_FAILED: u32 = 1 << 4;
const STS_BYTE_DONE: u32 = 1 << 7;
const STS_ALL: u32 = 0xff;

const CNT_KILL: u32 = 1 << 1;
const CNT_LAST_BYTE: u32 = 1 << 5;
const CNT_START: u32 = 1 << 6;

const PROTOCOL_SHIFT: u32 = 2;
const PROTOCOL_QUICK: u32 = 0;
const PROTOCOL_BYTE: u32 = 1;
const PROTOCOL_BYTE_DATA: u32 = 2;
const PROTOCOL_BLOCK: u32 = 5;
const PROTOCOL_I2C_BLOCK_READ: u32 = 6;

/// Use the 32-byte buffer for a block, rather than a byte at a time.
const AUX_E32B: u32 = 1 << 1;
const BUFFER_SIZE: usize = 32;

const READ_BIT: u32 = 1;

/// How often to look before giving up. Each look is a port read, which takes a microsecond even on
/// real hardware, and at 100 kHz nothing takes more than a few milliseconds.
const POLLS: u32 = 1_000_000;

pub struct Smbus<R> {
    regs: R,
}

impl<R: Regs> Smbus<R> {
    pub const fn new(regs: R) -> Self {
        Self { regs }
    }

    /// Kills whatever is under way, and clears what's left of it.
    fn abort(&mut self) {
        self.regs.write(HST_CNT, CNT_KILL);
        self.regs.write(HST_CNT, 0);
        self.regs.write(HST_STS, STS_ALL);
    }

    fn begin(&mut self, address: u32, command: u32, protocol: u32) {
        self.regs.write(HST_STS, STS_ALL);
        self.regs.write(XMIT_SLVA, address);
        self.regs.write(HST_CMD, command);
        self.regs.write(HST_CNT, CNT_START | protocol << PROTOCOL_SHIFT);
    }

    /// Waits for any of these bits, or for a problem.
    fn wait_for(&mut self, wanted: u32) -> Result<u32, I2cError> {
        for _ in 0..POLLS {
            let status = self.regs.read(HST_STS);
            if status & STS_DEV_ERR != 0 {
                return Err(I2cError::AddressNack);
            }
            if status & (STS_BUS_ERR | STS_FAILED) != 0 {
                return Err(I2cError::Device);
            }
            if status & wanted != 0 {
                return Ok(status);
            }
        }
        self.abort();
        Err(I2cError::Timeout)
    }

    /// Waits until a whole transaction has finished.
    fn finish(&mut self) -> Result<(), I2cError> {
        let result = self.wait_for(STS_INTR).map(|_| ());
        self.regs.write(HST_STS, STS_ALL);
        result
    }

    fn write_block(&mut self, address: u32, data: &[u8]) -> Result<(), I2cError> {
        // With I2C mode on, what the SMBus block protocol has as a count byte is left out, so that this
        // goes out as a plain write: its first byte in the command register, and the rest in the buffer.
        self.regs.write(AUX_CTL, AUX_E32B);
        // Reading this register is what starts the buffer's pointer again.
        self.regs.read(HST_CNT);
        self.regs.write(HST_D0, data.len() as u32 - 1);
        for byte in &data[1..] {
            self.regs.write(HOST_BLOCK_DB, u32::from(*byte));
        }
        self.begin(address, u32::from(data[0]), PROTOCOL_BLOCK);
        let result = self.finish();
        self.regs.write(AUX_CTL, 0);
        result
    }

    fn write_bytes(&mut self, address: u32, data: &[u8]) -> Result<(), I2cError> {
        match data {
            [] => self.begin(address, 0, PROTOCOL_QUICK),
            [command] => self.begin(address, u32::from(*command), PROTOCOL_BYTE),
            [command, value] => {
                self.regs.write(HST_D0, u32::from(*value));
                self.begin(address, u32::from(*command), PROTOCOL_BYTE_DATA);
            }
            _ => return self.write_block(address, data),
        }
        self.finish()
    }

    fn receive_bytes(&mut self, address: u32, buffer: &mut [u8]) -> Result<(), I2cError> {
        for byte in buffer {
            self.begin(address | READ_BIT, 0, PROTOCOL_BYTE);
            self.finish()?;
            *byte = self.regs.read(HST_D0) as u8;
        }
        Ok(())
    }

    /// The controller's I2C read, with a repeated START after the command, handing over a byte at a
    /// time. The controller is told which is the last, just before asking for it.
    fn read_after_command(&mut self, address: u32, command: u8, buffer: &mut [u8]) -> Result<(), I2cError> {
        if let [byte] = buffer {
            self.begin(address | READ_BIT, u32::from(command), PROTOCOL_BYTE_DATA);
            self.finish()?;
            *byte = self.regs.read(HST_D0) as u8;
            return Ok(());
        }
        let protocol = PROTOCOL_I2C_BLOCK_READ << PROTOCOL_SHIFT;
        self.regs.write(HST_D1, u32::from(command));
        // The address has its read bit clear, as the datasheet has it, and this sets it itself.
        self.begin(address, 0, PROTOCOL_I2C_BLOCK_READ);
        let last = buffer.len() - 1;
        for (at, byte) in buffer.iter_mut().enumerate() {
            let wanted = if at == last { STS_INTR } else { STS_BYTE_DONE };
            if let Err(error) = self.wait_for(wanted) {
                self.regs.write(HST_STS, STS_ALL);
                return Err(error);
            }
            *byte = self.regs.read(HOST_BLOCK_DB) as u8;
            if at == last {
                break;
            }
            if at + 1 == last {
                self.regs.write(HST_CNT, CNT_LAST_BYTE | protocol);
            }
            // Clearing this is what sets off the next byte.
            self.regs.write(HST_STS, STS_BYTE_DONE);
        }
        self.regs.write(HST_STS, STS_ALL);
        Ok(())
    }

    pub fn transfer(&mut self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        check_transfer(address, messages)?;
        if self.regs.read(HST_STS) & STS_HOST_BUSY != 0 {
            self.abort();
        }
        let address = u32::from(address) << 1;
        // What's written first, gathered up, as the controller takes it all in one go.
        let mut gathered = [0; BUFFER_SIZE + 1];
        let mut count = 0;
        let mut messages = messages.iter_mut().peekable();
        while let Some(I2cMsg::Write(data)) = messages.peek() {
            let end = count + data.len();
            gathered
                .get_mut(count..end)
                .ok_or(I2cError::Unsupported)?
                .copy_from_slice(data);
            count = end;
            messages.next();
        }
        let Some(message) = messages.next() else {
            return self.write_bytes(address, &gathered[..count]);
        };
        let I2cMsg::Read(buffer) = message else {
            return Err(I2cError::Unsupported);
        };
        // More than one read in a row is one the far end sees as one, and neither protocol below can
        // be told so.
        if messages.next().is_some() {
            return Err(I2cError::Unsupported);
        }
        match gathered[..count] {
            [] => self.receive_bytes(address, buffer),
            [command] => self.read_after_command(address, command, buffer),
            _ => Err(I2cError::Unsupported),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::sim::{At24Params, At24Target, I2cTarget};
    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    /// The controller as the datasheet has it, in front of a target.
    struct Controller<T> {
        target: T,
        address: u8,
        status: u32,
        control: u32,
        command: u8,
        d0: u8,
        d1: u8,
        aux: u32,
        buffer: Vec<u8>,
        block_byte: u8,
        reading_block: bool,
        kills: u32,
        wedged: bool,
    }

    impl<T: I2cTarget> Controller<T> {
        fn new(target: T) -> Self {
            Self {
                target,
                address: 0,
                status: 0,
                control: 0,
                command: 0,
                d0: 0,
                d1: 0,
                aux: 0,
                buffer: Vec::new(),
                block_byte: 0,
                reading_block: false,
                kills: 0,
                wedged: false,
            }
        }

        fn select(&mut self, address: u8, read: bool) -> bool {
            self.target.matches(address) && self.target.start(address, read)
        }

        fn run(&mut self) {
            if self.wedged {
                self.status |= STS_HOST_BUSY;
                return;
            }
            let protocol = (self.control >> PROTOCOL_SHIFT) & 7;
            let read = self.address & 1 != 0;
            let address = self.address >> 1;
            let mut ok;
            match protocol {
                PROTOCOL_QUICK => {
                    ok = self.select(address, read);
                    if ok {
                        self.target.end(true);
                    }
                }
                PROTOCOL_BYTE if read => {
                    ok = self.select(address, true);
                    if ok {
                        self.d0 = self.target.read();
                        self.target.read_done(false);
                        self.target.end(true);
                    }
                }
                PROTOCOL_BYTE => {
                    ok = self.select(address, false) && self.target.write(self.command);
                    self.target.end(true);
                }
                PROTOCOL_BYTE_DATA if read => {
                    ok = self.select(address, false) && self.target.write(self.command);
                    if ok {
                        self.target.end(false);
                        ok = self.select(address, true);
                        self.d0 = self.target.read();
                        self.target.read_done(false);
                        self.target.end(true);
                    }
                }
                PROTOCOL_BYTE_DATA => {
                    ok = self.select(address, false) && self.target.write(self.command) && self.target.write(self.d0);
                    self.target.end(true);
                }
                PROTOCOL_BLOCK => {
                    assert_ne!(self.aux & AUX_E32B, 0, "this code only uses the 32-byte buffer");
                    assert_eq!(
                        self.buffer.len(),
                        self.d0 as usize,
                        "a count byte has to match what's buffered"
                    );
                    ok = self.select(address, false) && self.target.write(self.command);
                    let data = core::mem::take(&mut self.buffer);
                    for byte in data {
                        ok = ok && self.target.write(byte);
                    }
                    self.target.end(true);
                }
                PROTOCOL_I2C_BLOCK_READ => {
                    ok = self.select(address, false) && self.target.write(self.d1);
                    if ok {
                        self.target.end(false);
                        ok = self.select(address, true);
                    }
                    if ok {
                        self.block_byte = self.target.read();
                        self.reading_block = true;
                        self.status |= STS_BYTE_DONE | STS_HOST_BUSY;
                        return;
                    }
                }
                other => panic!("protocol {other}"),
            }
            self.status |= if ok { STS_INTR } else { STS_DEV_ERR };
        }
    }

    impl<T: I2cTarget> Regs for &mut Controller<T> {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                HST_STS => self.status,
                HST_CNT => {
                    self.buffer.clear();
                    self.control & 0x1f
                }
                HST_D0 => u32::from(self.d0),
                HOST_BLOCK_DB => u32::from(self.block_byte),
                _ => panic!("no reading {offset:#x}"),
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                HST_STS => {
                    let done_cleared = self.status & value & STS_BYTE_DONE != 0;
                    self.status &= !(value & !STS_HOST_BUSY);
                    if done_cleared && self.reading_block {
                        self.block_byte = self.target.read();
                        if self.control & CNT_LAST_BYTE != 0 {
                            self.target.read_done(false);
                            self.target.end(true);
                            self.reading_block = false;
                            self.status = (self.status | STS_INTR) & !STS_HOST_BUSY;
                        } else {
                            self.target.read_done(true);
                            self.status |= STS_BYTE_DONE;
                        }
                    } else if value & STS_HOST_BUSY != 0 && !self.reading_block {
                        self.status &= !STS_HOST_BUSY;
                    }
                }
                HST_CNT => {
                    if value & CNT_KILL != 0 {
                        self.kills += 1;
                        self.wedged = false;
                        self.status = (self.status | STS_FAILED) & !STS_HOST_BUSY;
                    }
                    self.control = value & !CNT_START;
                    if value & CNT_START != 0 {
                        self.run();
                    }
                }
                HST_CMD => self.command = value as u8,
                XMIT_SLVA => self.address = value as u8,
                HST_D0 => self.d0 = value as u8,
                HST_D1 => self.d1 = value as u8,
                HOST_BLOCK_DB => self.buffer.push(value as u8),
                AUX_CTL => self.aux = value,
                _ => panic!("no writing {offset:#x}"),
            }
        }
    }

    fn chip() -> Controller<At24Target<[u8; 256]>> {
        Controller::new(At24Target::new(
            [0; 256],
            At24Params {
                address: 0x50,
                page_size: 16,
                address_bytes: 1,
                write_cycle_polls: 0,
            },
        ))
    }

    #[test]
    fn nobody_there_is_an_address_nack_on_every_protocol() {
        let mut controller = chip();
        let mut bus = Smbus::new(&mut controller);
        assert_eq!(
            bus.transfer(0x51, &mut [I2cMsg::Write(&[])]),
            Err(I2cError::AddressNack)
        );
        assert_eq!(
            bus.transfer(0x51, &mut [I2cMsg::Write(&[1])]),
            Err(I2cError::AddressNack)
        );
        assert_eq!(
            bus.transfer(0x51, &mut [I2cMsg::Write(&[1, 2])]),
            Err(I2cError::AddressNack)
        );
        assert_eq!(
            bus.transfer(0x51, &mut [I2cMsg::Write(&[1, 2, 3])]),
            Err(I2cError::AddressNack)
        );
        assert_eq!(
            bus.transfer(0x51, &mut [I2cMsg::Read(&mut [0])]),
            Err(I2cError::AddressNack)
        );
        assert_eq!(
            bus.transfer(0x51, &mut [I2cMsg::Write(&[1]), I2cMsg::Read(&mut [0])]),
            Err(I2cError::AddressNack)
        );
        assert_eq!(
            bus.transfer(0x51, &mut [I2cMsg::Write(&[1]), I2cMsg::Read(&mut [0, 0])]),
            Err(I2cError::AddressNack)
        );
    }

    #[test]
    fn shapes_it_cannot_do_are_refused_before_anything_moves() {
        let mut controller = chip();
        let mut bus = Smbus::new(&mut controller);
        assert_eq!(
            bus.transfer(0x50, &mut [I2cMsg::Write(&[1, 2]), I2cMsg::Read(&mut [0])]),
            Err(I2cError::Unsupported)
        );
        assert_eq!(
            bus.transfer(0x50, &mut [I2cMsg::Read(&mut [0]), I2cMsg::Read(&mut [0])]),
            Err(I2cError::Unsupported)
        );
        assert_eq!(
            bus.transfer(0x50, &mut [I2cMsg::Read(&mut [0]), I2cMsg::Write(&[1])]),
            Err(I2cError::Unsupported)
        );
        assert_eq!(
            bus.transfer(0x50, &mut [I2cMsg::Write(&[0; 34])]),
            Err(I2cError::Unsupported)
        );
        bus.transfer(0x50, &mut [I2cMsg::Write(&[0; 33])]).unwrap();
    }

    #[test]
    fn a_controller_that_never_finishes_is_killed_and_reported() {
        let mut controller = chip();
        controller.wedged = true;
        let mut bus = Smbus::new(&mut controller);
        assert_eq!(bus.transfer(0x50, &mut [I2cMsg::Write(&[1])]), Err(I2cError::Timeout));
        assert_eq!(controller.kills, 1);
    }

    #[test]
    fn random_transfers_match_a_plain_memory() {
        let mut rng = Rng::new(0x5b05);
        let mut controller = chip();
        let mut model = vec![0u8; 256];
        for _ in 0..20_000 {
            let at = rng.below(256) as usize;
            let mut bus = Smbus::new(&mut controller);
            match rng.below(5) {
                0 => {
                    let length = rng.below(16 - (at as u64 % 16)) as usize + 1;
                    let data: Vec<u8> = (0..length).map(|_| rng.next() as u8).collect();
                    bus.transfer(0x50, &mut [I2cMsg::Write(&[at as u8]), I2cMsg::Write(&data)])
                        .unwrap();
                    model[at..at + length].copy_from_slice(&data);
                }
                1 => {
                    let value = rng.next() as u8;
                    bus.transfer(0x50, &mut [I2cMsg::Write(&[at as u8, value])]).unwrap();
                    model[at] = value;
                }
                2 => {
                    let mut back = [0];
                    bus.transfer(0x50, &mut [I2cMsg::Write(&[at as u8]), I2cMsg::Read(&mut back)])
                        .unwrap();
                    assert_eq!(back[0], model[at]);
                }
                3 => {
                    let length = (rng.below(40) as usize + 2).min(256 - at).max(1);
                    let mut back = vec![0; length];
                    bus.transfer(0x50, &mut [I2cMsg::Write(&[at as u8]), I2cMsg::Read(&mut back)])
                        .unwrap();
                    assert_eq!(back, model[at..at + length]);
                }
                _ => {
                    let length = (rng.below(3) as usize + 1).min(256 - at);
                    bus.transfer(0x50, &mut [I2cMsg::Write(&[at as u8])]).unwrap();
                    let mut back = vec![0; length];
                    bus.transfer(0x50, &mut [I2cMsg::Read(&mut back)]).unwrap();
                    assert_eq!(back, model[at..at + length]);
                }
            }
        }
    }
}
