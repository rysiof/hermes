//! A TPM 2.0, from the TCG's TPM 2.0 Library specification, part 3: the few commands a small system wants,
//! over whatever carries them. Zephyr has no TPM driver at all, so nothing here is after it. [`tis`] is the
//! PC Client's FIFO interface, the transport QEMU's `tpm-tis` and `tpm-tis-device` are.
//!
//! A command is a tag, its whole length, a command code and what the command takes, all big-endian; the
//! response a tag, its length, a response code and what it gives. Every length a response claims is checked
//! against what came, as a TPM is on the far side of a bus that can be tapped. PCRs are extended in the
//! SHA-256 bank and read from it; authorization is the empty password, which is all a PCR wants.

pub mod tis;

#[cfg(test)]
mod model;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TpmError {
    /// It's in the middle of another command, and whoever asked can't wait.
    Busy,
    /// It didn't do something in the time it had.
    Timeout,
    /// Nothing answers where it should be, or what does isn't a TPM 2.0.
    NoDevice,
    /// The interface didn't behave as its specification says: it wanted more of a command than there was,
    /// or less, or had more to give than it said.
    Interface,
    /// A response that isn't what the command's should be: its tag, its length, or what's in it.
    Malformed,
    /// A response longer than there's room for.
    TooLong,
    /// A PCR a TPM hasn't got, which isn't asked of it.
    NoSuchPcr,
    /// The TPM's own response code, when it isn't success.
    Code(u32),
}

/// Says whether to go on waiting: `begin` when a wait starts, and `wait` each time what's waited for hasn't
/// happened yet, false once it's been too long.
pub trait Wait {
    fn begin(&mut self);
    fn wait(&mut self) -> bool;
}

/// What carries a command to a TPM and its response back.
pub trait Transport {
    /// Sends all of `command` and returns how much of `response` was filled.
    fn transact(&mut self, command: &[u8], response: &mut [u8], wait: &mut dyn Wait) -> Result<usize, TpmError>;
}

pub const SHA256_SIZE: usize = 32;
/// PCRs 0 to 23, which a PC Client TPM has.
pub const PCRS: u32 = 24;

const TAG_NO_SESSIONS: u16 = 0x8001;
const TAG_SESSIONS: u16 = 0x8002;
const HEADER: usize = 10;

mod cc {
    pub const STARTUP: u32 = 0x144;
    pub const SHUTDOWN: u32 = 0x145;
    pub const GET_CAPABILITY: u32 = 0x17a;
    pub const GET_RANDOM: u32 = 0x17b;
    pub const PCR_READ: u32 = 0x17e;
    pub const PCR_EXTEND: u32 = 0x182;
}

/// TPM_RC_INITIALIZE: Startup when it's already been started, which whatever ran before may have done.
pub const RC_INITIALIZE: u32 = 0x100;
const ALG_SHA256: u16 = 0x000b;
/// The password session, which needs no setting up.
const RS_PW: u32 = 0x4000_0009;
const CAP_TPM_PROPERTIES: u32 = 6;
const PT_MANUFACTURER: u32 = 0x105;
/// The most random bytes asked for at once: a TPM gives no more than its largest digest, and every one has
/// SHA-256.
const RANDOM_AT_ONCE: usize = 32;
/// Askings for random bytes that gave none before it's taken as broken.
const RANDOM_TRIES: u32 = 4;

/// The largest command and response here: PCR_Extend's command is 65 bytes and PCR_Read's response 62.
const BUFFER: usize = 96;

struct Writer {
    bytes: [u8; BUFFER],
    at: usize,
}

impl Writer {
    fn new(tag: u16, code: u32) -> Self {
        let mut writer = Self {
            bytes: [0; BUFFER],
            at: 0,
        };
        writer.u16(tag);
        writer.u32(0);
        writer.u32(code);
        writer
    }

    fn put(&mut self, bytes: &[u8]) {
        self.bytes[self.at..self.at + bytes.len()].copy_from_slice(bytes);
        self.at += bytes.len();
    }

    fn u8(&mut self, value: u8) {
        self.put(&[value]);
    }

    fn u16(&mut self, value: u16) {
        self.put(&value.to_be_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.put(&value.to_be_bytes());
    }

    /// The command, with its length filled in.
    fn finish(&mut self) -> &[u8] {
        let length = self.at as u32;
        self.bytes[2..6].copy_from_slice(&length.to_be_bytes());
        &self.bytes[..self.at]
    }
}

/// What's left of a response, taken from the front. Running out is the response being malformed.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], TpmError> {
        if self.0.len() < length {
            return Err(TpmError::Malformed);
        }
        let (taken, rest) = self.0.split_at(length);
        self.0 = rest;
        Ok(taken)
    }

    fn u8(&mut self) -> Result<u8, TpmError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, TpmError> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap_or_default()))
    }

    fn u32(&mut self) -> Result<u32, TpmError> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap_or_default()))
    }

    fn done(&self) -> Result<(), TpmError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(TpmError::Malformed)
        }
    }
}

/// PCR_Extend's command for one SHA-256 digest: public so that a test can hold it to the specification's bytes.
pub fn pcr_extend_command(pcr: u32, digest: &[u8; SHA256_SIZE]) -> ([u8; BUFFER], usize) {
    let mut command = Writer::new(TAG_SESSIONS, cc::PCR_EXTEND);
    command.u32(pcr);
    // The authorization area: its size, then the password session with no nonce, no attributes and an empty
    // password.
    command.u32(9);
    command.u32(RS_PW);
    command.u16(0);
    command.u8(0);
    command.u16(0);
    // One digest, in the SHA-256 bank.
    command.u32(1);
    command.u16(ALG_SHA256);
    command.put(digest);
    let length = command.finish().len();
    (command.bytes, length)
}

/// A PCR's selection in the SHA-256 bank, as PCR_Read takes and gives back: three bytes of bits, PCR 0 the
/// lowest of the first.
fn selection(pcr: u32) -> [u8; 10] {
    let mut bytes = [0, 0, 0, 1, 0, 0x0b, 3, 0, 0, 0];
    bytes[7 + (pcr / 8) as usize] = 1 << (pcr % 8);
    bytes
}

/// A TPM 2.0 behind a transport.
pub struct Tpm2<T: Transport> {
    transport: T,
}

impl<T: Transport> Tpm2<T> {
    pub const fn new(transport: T) -> Self {
        Self { transport }
    }

    pub fn transport(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Sends a command and checks the response's header against what came: returns how long it is, in
    /// `response`, after a response code of success.
    fn run(
        &mut self,
        command: &[u8],
        tag: u16,
        response: &mut [u8; BUFFER],
        wait: &mut dyn Wait,
    ) -> Result<usize, TpmError> {
        let length = self.transport.transact(command, response, wait)?;
        let mut header = Reader(response.get(..length).ok_or(TpmError::Malformed)?);
        let got_tag = header.u16()?;
        let size = header.u32()?;
        let code = header.u32()?;
        if size as usize != length {
            return Err(TpmError::Malformed);
        }
        if code != 0 {
            // An error's response is its header and no more, without sessions whatever the command had.
            return if got_tag == TAG_NO_SESSIONS && length == HEADER {
                Err(TpmError::Code(code))
            } else {
                Err(TpmError::Malformed)
            };
        }
        if got_tag != tag {
            return Err(TpmError::Malformed);
        }
        Ok(length)
    }

    /// TPM2_Startup, of a cleared state or the one Shutdown saved. Returns whether this was what started it:
    /// false if something before had, which is no failure.
    pub fn startup(&mut self, saved_state: bool, wait: &mut dyn Wait) -> Result<bool, TpmError> {
        let mut command = Writer::new(TAG_NO_SESSIONS, cc::STARTUP);
        command.u16(u16::from(saved_state));
        let mut response = [0; BUFFER];
        match self.run(command.finish(), TAG_NO_SESSIONS, &mut response, wait) {
            Ok(HEADER) => Ok(true),
            Ok(_) => Err(TpmError::Malformed),
            Err(TpmError::Code(RC_INITIALIZE)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// TPM2_Shutdown, which has it save what a Startup of saved state brings back, PCRs among it, or with
    /// `saved_state` false just put its house in order.
    pub fn shutdown(&mut self, saved_state: bool, wait: &mut dyn Wait) -> Result<(), TpmError> {
        let mut command = Writer::new(TAG_NO_SESSIONS, cc::SHUTDOWN);
        command.u16(u16::from(saved_state));
        let mut response = [0; BUFFER];
        match self.run(command.finish(), TAG_NO_SESSIONS, &mut response, wait)? {
            HEADER => Ok(()),
            _ => Err(TpmError::Malformed),
        }
    }

    /// The manufacturer's four characters, as TPM_PT_MANUFACTURER has them: "IBM " for swtpm's libtpms.
    pub fn manufacturer(&mut self, wait: &mut dyn Wait) -> Result<[u8; 4], TpmError> {
        let mut command = Writer::new(TAG_NO_SESSIONS, cc::GET_CAPABILITY);
        command.u32(CAP_TPM_PROPERTIES);
        command.u32(PT_MANUFACTURER);
        command.u32(1);
        let mut response = [0; BUFFER];
        let length = self.run(command.finish(), TAG_NO_SESSIONS, &mut response, wait)?;
        let mut body = Reader(&response[HEADER..length]);
        // Whether there's more, which of one property there may be and isn't wanted.
        body.u8()?;
        if body.u32()? != CAP_TPM_PROPERTIES || body.u32()? != 1 || body.u32()? != PT_MANUFACTURER {
            return Err(TpmError::Malformed);
        }
        let value = body.take(4)?;
        body.done()?;
        Ok(value.try_into().unwrap_or_default())
    }

    /// TPM2_GetRandom, as many times as fills `buffer`: a TPM may give fewer bytes than asked, and never more.
    pub fn get_random(&mut self, buffer: &mut [u8], wait: &mut dyn Wait) -> Result<(), TpmError> {
        let mut at = 0;
        let mut empty = 0;
        while at < buffer.len() {
            let asked = (buffer.len() - at).min(RANDOM_AT_ONCE);
            let mut command = Writer::new(TAG_NO_SESSIONS, cc::GET_RANDOM);
            command.u16(asked as u16);
            let mut response = [0; BUFFER];
            let length = self.run(command.finish(), TAG_NO_SESSIONS, &mut response, wait)?;
            let mut body = Reader(&response[HEADER..length]);
            let given = usize::from(body.u16()?);
            let bytes = body.take(given)?;
            body.done()?;
            if given > asked {
                return Err(TpmError::Malformed);
            }
            if given == 0 {
                empty += 1;
                if empty == RANDOM_TRIES {
                    return Err(TpmError::Malformed);
                }
            }
            buffer[at..at + given].copy_from_slice(bytes);
            at += given;
        }
        Ok(())
    }

    /// TPM2_PCR_Extend of one PCR's SHA-256 bank: the PCR becomes SHA-256 of what it was and `digest`.
    pub fn pcr_extend(&mut self, pcr: u32, digest: &[u8; SHA256_SIZE], wait: &mut dyn Wait) -> Result<(), TpmError> {
        if pcr >= PCRS {
            return Err(TpmError::NoSuchPcr);
        }
        let (command, length) = pcr_extend_command(pcr, digest);
        let mut response = [0; BUFFER];
        let length = self.run(&command[..length], TAG_SESSIONS, &mut response, wait)?;
        let mut body = Reader(&response[HEADER..length]);
        // No parameters, and the password session's answer: no nonce, attributes, no HMAC.
        if body.u32()? != 0 {
            return Err(TpmError::Malformed);
        }
        if body.u16()? != 0 {
            return Err(TpmError::Malformed);
        }
        body.u8()?;
        if body.u16()? != 0 {
            return Err(TpmError::Malformed);
        }
        body.done()
    }

    /// TPM2_PCR_Read of one PCR's SHA-256 bank.
    pub fn pcr_read(&mut self, pcr: u32, wait: &mut dyn Wait) -> Result<[u8; SHA256_SIZE], TpmError> {
        if pcr >= PCRS {
            return Err(TpmError::NoSuchPcr);
        }
        let mut command = Writer::new(TAG_NO_SESSIONS, cc::PCR_READ);
        command.put(&selection(pcr));
        let mut response = [0; BUFFER];
        let length = self.run(command.finish(), TAG_NO_SESSIONS, &mut response, wait)?;
        let mut body = Reader(&response[HEADER..length]);
        // How many times PCRs have changed, which says nothing of this one.
        body.u32()?;
        // What it read is what was asked for, and one digest of it: a bank it hasn't got comes back as a
        // selection of nothing, and no digest.
        if body.take(10)? != selection(pcr) || body.u32()? != 1 || usize::from(body.u16()?) != SHA256_SIZE {
            return Err(TpmError::Malformed);
        }
        let digest = body.take(SHA256_SIZE)?;
        body.done()?;
        Ok(digest.try_into().unwrap_or_default())
    }
}

/// What a PCR holds after `digests` are extended into it from `start`, in order: for knowing what a
/// measurement should have come to. `sha256` is the hash, of two pieces end to end.
pub fn extended(
    start: [u8; SHA256_SIZE],
    digests: &[[u8; SHA256_SIZE]],
    sha256: impl Fn(&[u8], &[u8]) -> [u8; SHA256_SIZE],
) -> [u8; SHA256_SIZE] {
    digests.iter().fold(start, |pcr, digest| sha256(&pcr, digest))
}
