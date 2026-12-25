//! The TPM Interface Specification's FIFO interface, as the TCG's PC Client Platform TPM Profile has it for
//! TPM 2.0: a few registers per locality, behind memory on a PC at 0xfed4_0000 and wherever a board puts
//! them elsewhere. Only locality 0 is used, and nothing interrupts: every state is waited for by looking.
//!
//! A command goes as the specification's state machine has it. The locality's asked for and waited on;
//! `commandReady` takes the TPM to Ready, from wherever it was; the command's bytes go into the FIFO, as
//! many at a time as `burstCount` says it has room for, with `Expect` checked to be set before the last
//! byte and clear after it, which is the TPM agreeing about how long the command is; `tpmGo` runs it;
//! `dataAvail` says there's a response, whose first ten bytes say how long it is, and after its last byte
//! `dataAvail` must be clear; and `commandReady` again takes the TPM back to Idle. Anything out of that
//! order, or a wait that runs out, ends with `commandReady` written, which is also how a command that's
//! running is cancelled, so that the next command starts from a known state.

use super::{HEADER, TpmError, Transport, Wait};

/// Locality 0's registers, by offset.
pub mod reg {
    pub const ACCESS: usize = 0x00;
    pub const INT_ENABLE: usize = 0x08;
    pub const INTF_CAPABILITY: usize = 0x14;
    pub const STS: usize = 0x18;
    pub const DATA_FIFO: usize = 0x24;
    pub const DID_VID: usize = 0xf00;
    pub const RID: usize = 0xf04;
}

pub mod access {
    /// The other bits mean something.
    pub const VALID: u8 = 1 << 7;
    /// This locality's the one in use. Written, it gives the locality up.
    pub const ACTIVE_LOCALITY: u8 = 1 << 5;
    pub const REQUEST_USE: u8 = 1 << 1;
}

pub mod sts {
    /// `dataAvail` and `Expect` mean something.
    pub const VALID: u32 = 1 << 7;
    pub const COMMAND_READY: u32 = 1 << 6;
    pub const GO: u32 = 1 << 5;
    pub const DATA_AVAIL: u32 = 1 << 4;
    pub const EXPECT: u32 = 1 << 3;
    pub const BURST_SHIFT: u32 = 8;
    pub const BURST_MASK: u32 = 0xffff;
}

/// INTF_CAPABILITY's interface version, bits 28 to 30: 3 is the TIS for TPM 2.0.
const INTERFACE_VERSION_SHIFT: u32 = 28;
const INTERFACE_VERSION_MASK: u32 = 7;
const INTERFACE_TPM2: u32 = 3;

/// The registers, which are a byte wide where a byte is all there is to them: ACCESS and the FIFO.
pub trait TisBus {
    fn read8(&mut self, offset: usize) -> u8;
    fn write8(&mut self, offset: usize, value: u8);
    fn read32(&mut self, offset: usize) -> u32;
    fn write32(&mut self, offset: usize, value: u32);
}

/// What the interface says the TPM is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Identity {
    pub vendor: u16,
    pub device: u16,
    pub revision: u8,
}

pub struct Tis<B: TisBus> {
    bus: B,
    identity: Option<Identity>,
    /// Commands ended by writing `commandReady` because something went wrong with them.
    aborted: u32,
}

impl<B: TisBus> Tis<B> {
    pub const fn new(bus: B) -> Self {
        Self {
            bus,
            identity: None,
            aborted: 0,
        }
    }

    /// Looks for a TPM 2.0's FIFO interface, and takes locality 0. Nothing there reads as all ones, or as
    /// all zeros where the bus floats low.
    pub fn start(&mut self, wait: &mut dyn Wait) -> Result<Identity, TpmError> {
        self.identity = None;
        let id = self.bus.read32(reg::DID_VID);
        if id == u32::MAX || id == 0 {
            return Err(TpmError::NoDevice);
        }
        // ACCESS means nothing until the TPM's done starting.
        wait.begin();
        while self.bus.read8(reg::ACCESS) & access::VALID == 0 {
            if !wait.wait() {
                return Err(TpmError::NoDevice);
            }
        }
        let capability = self.bus.read32(reg::INTF_CAPABILITY);
        if capability >> INTERFACE_VERSION_SHIFT & INTERFACE_VERSION_MASK != INTERFACE_TPM2 {
            return Err(TpmError::NoDevice);
        }
        // Nothing interrupts: the global enable off, and with it every source.
        self.bus.write32(reg::INT_ENABLE, 0);
        self.request_locality(wait)?;
        let identity = Identity {
            vendor: id as u16,
            device: (id >> 16) as u16,
            revision: self.bus.read8(reg::RID),
        };
        self.identity = Some(identity);
        Ok(identity)
    }

    pub fn identity(&self) -> Option<Identity> {
        self.identity
    }

    pub fn aborted(&self) -> u32 {
        self.aborted
    }

    fn request_locality(&mut self, wait: &mut dyn Wait) -> Result<(), TpmError> {
        const HELD: u8 = access::VALID | access::ACTIVE_LOCALITY;
        if self.bus.read8(reg::ACCESS) & HELD == HELD {
            return Ok(());
        }
        self.bus.write8(reg::ACCESS, access::REQUEST_USE);
        wait.begin();
        while self.bus.read8(reg::ACCESS) & HELD != HELD {
            if !wait.wait() {
                return Err(TpmError::Timeout);
            }
        }
        Ok(())
    }

    /// Gives locality 0 up, for whatever runs next to take.
    pub fn release(&mut self) {
        self.bus.write8(reg::ACCESS, access::ACTIVE_LOCALITY);
    }

    /// Waits for STS to have all of `bits`, and returns it.
    fn status(&mut self, bits: u32, wait: &mut dyn Wait) -> Result<u32, TpmError> {
        wait.begin();
        loop {
            let status = self.bus.read32(reg::STS);
            if status & bits == bits {
                return Ok(status);
            }
            if !wait.wait() {
                return Err(TpmError::Timeout);
            }
        }
    }

    /// Waits for the FIFO to have room, or with `data` something in it, and returns for how many bytes.
    fn burst(&mut self, data: bool, wait: &mut dyn Wait) -> Result<usize, TpmError> {
        wait.begin();
        loop {
            let status = self.bus.read32(reg::STS);
            let burst = (status >> sts::BURST_SHIFT & sts::BURST_MASK) as usize;
            if data && status & sts::VALID != 0 && status & sts::DATA_AVAIL == 0 {
                // It's given all it has, which is less than it said.
                return Err(TpmError::Interface);
            }
            if burst != 0 && (!data || status & (sts::VALID | sts::DATA_AVAIL) == sts::VALID | sts::DATA_AVAIL) {
                return Ok(burst);
            }
            if !wait.wait() {
                return Err(TpmError::Timeout);
            }
        }
    }

    fn send(&mut self, bytes: &[u8], wait: &mut dyn Wait) -> Result<(), TpmError> {
        let mut left = bytes;
        while !left.is_empty() {
            let burst = self.burst(false, wait)?.min(left.len());
            let (now, rest) = left.split_at(burst);
            for byte in now {
                self.bus.write8(reg::DATA_FIFO, *byte);
            }
            left = rest;
        }
        Ok(())
    }

    fn receive(&mut self, out: &mut [u8], wait: &mut dyn Wait) -> Result<(), TpmError> {
        let mut at = 0;
        while at < out.len() {
            let burst = self.burst(true, wait)?.min(out.len() - at);
            for byte in &mut out[at..at + burst] {
                *byte = self.bus.read8(reg::DATA_FIFO);
            }
            at += burst;
        }
        Ok(())
    }

    fn exchange(&mut self, command: &[u8], response: &mut [u8], wait: &mut dyn Wait) -> Result<usize, TpmError> {
        let (last, body) = command.split_last().ok_or(TpmError::Malformed)?;
        if response.len() < HEADER {
            return Err(TpmError::TooLong);
        }
        self.request_locality(wait)?;
        self.bus.write32(reg::STS, sts::COMMAND_READY);
        self.status(sts::COMMAND_READY, wait)?;
        self.send(body, wait)?;
        // With all but its last byte, it has to want more: if it doesn't, it's read a shorter length.
        if !body.is_empty() && self.status(sts::VALID, wait)? & sts::EXPECT == 0 {
            return Err(TpmError::Interface);
        }
        self.send(&[*last], wait)?;
        // And with that, no more.
        if self.status(sts::VALID, wait)? & sts::EXPECT != 0 {
            return Err(TpmError::Interface);
        }
        self.bus.write32(reg::STS, sts::GO);
        // The command's own time, however long the wait gives one.
        self.status(sts::VALID | sts::DATA_AVAIL, wait)?;
        let (header, rest) = response.split_at_mut(HEADER);
        self.receive(header, wait)?;
        let length = u32::from_be_bytes([header[2], header[3], header[4], header[5]]) as usize;
        if length < HEADER {
            return Err(TpmError::Malformed);
        }
        let rest = rest.get_mut(..length - HEADER).ok_or(TpmError::TooLong)?;
        self.receive(rest, wait)?;
        // Having given that many, it has to have no more.
        if self.status(sts::VALID, wait)? & sts::DATA_AVAIL != 0 {
            return Err(TpmError::Interface);
        }
        Ok(length)
    }
}

impl<B: TisBus> Transport for Tis<B> {
    fn transact(&mut self, command: &[u8], response: &mut [u8], wait: &mut dyn Wait) -> Result<usize, TpmError> {
        if self.identity.is_none() {
            return Err(TpmError::NoDevice);
        }
        let result = self.exchange(command, response, wait);
        if result.is_err() {
            self.aborted += 1;
        }
        // Back to Idle after a response, and out of whatever state it's in after anything else: this cancels
        // a command still running.
        self.bus.write32(reg::STS, sts::COMMAND_READY);
        result
    }
}
