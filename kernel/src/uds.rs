//! Unified diagnostic services, by ISO 14229-1, over ISO-TP. The machines are in `kcore::can::uds`; this is
//! the waiting. A server runs on a thread of its own with `serve`, and a tester asks with a `Client`.
//!
//! ```ignore
//! let open = CHANNEL.open_with(can, Id::Standard(0x7e0), Id::Standard(0x7e8), Options::FD)?;
//! let client = Client::new(&open);
//! client.session(Session::Extended)?;
//! client.unlock(1, &|level, seed, key| { /* the algorithm */ })?;
//! let length = client.read_data(0xf190, &mut vin)?;
//! ```
//!
//! With `CONFIG_FLASH_MAP`, `FlashDownload` takes a download into a flash partition, erasing a block at a
//! time, so that a tester is told "response pending" rather than kept waiting.

use crate::isotp::{self, Open};
use crate::time::{Timeout, uptime_millis};
use hermes_kcore::can::uds::parse_response;
pub use hermes_kcore::can::uds::{
    Application, Context, Nrc, Progress, Reply, Response, ResponseError, SecurityAlgorithm, Server, Session, Timing,
    XorAlgorithm, max_block_length, request, sid,
};

/// What can go wrong for a tester.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The server said no.
    Negative(Nrc),
    IsoTp(isotp::Error),
    /// What came back isn't an answer to what was asked.
    Malformed,
    /// No answer, or none in time.
    TimedOut,
}

impl From<isotp::Error> for Error {
    fn from(error: isotp::Error) -> Self {
        match error {
            isotp::Error::TimedOut => Self::TimedOut,
            other => Self::IsoTp(other),
        }
    }
}

/// How long a tester waits for an answer, and then for each "response pending", in milliseconds. Well past the
/// server's P2 and P2*, as a host running QEMU can be slow, and the standard only asks that it's more.
pub const P2_CLIENT_MS: u64 = 2000;
pub const P2_STAR_CLIENT_MS: u64 = 6000;
/// The longest response a client takes, as most are short and a download's blocks go the other way.
const RESPONSE: usize = 512;
/// The longest block of a download a client sends, with its service and counter.
const TRANSFER: usize = 1026;

/// What makes a key of a seed, for a level: it writes the key, and says how long it is.
pub type KeyFunction = dyn Fn(u8, &[u8], &mut [u8]) -> usize;

/// A tester's end of a channel.
pub struct Client<'a> {
    open: &'a Open,
}

impl<'a> Client<'a> {
    pub const fn new(open: &'a Open) -> Self {
        Self { open }
    }

    /// Sends a request and waits for its answer, through any "response pending". What's positive is copied to
    /// `response`, without the service's identifier, and its length comes back.
    pub fn request(&self, request: &[u8], response: &mut [u8]) -> Result<usize, Error> {
        let service = *request.first().ok_or(Error::Malformed)?;
        self.open.send(request)?;
        let mut wait = P2_CLIENT_MS;
        let mut answer = [0; RESPONSE];
        loop {
            let length = self.open.receive(&mut answer, 0, 0, Timeout::from_millis(wait))?;
            match parse_response(service, &answer[..length]) {
                Ok(Response::Positive(data)) => {
                    let room = response.get_mut(..data.len()).ok_or(Error::Malformed)?;
                    room.copy_from_slice(data);
                    return Ok(data.len());
                }
                Ok(Response::Negative(nrc)) => return Err(Error::Negative(nrc)),
                Ok(Response::Pending) => wait = P2_STAR_CLIENT_MS,
                // Something late, from before: not this answer.
                Err(ResponseError::Unexpected) => {}
                Err(ResponseError::Malformed) => return Err(Error::Malformed),
            }
        }
    }

    fn simple(&self, request: &[u8]) -> Result<usize, Error> {
        let mut response = [0; RESPONSE];
        self.request(request, &mut response)
    }

    pub fn session(&self, session: Session) -> Result<(), Error> {
        let mut out = [0; 2];
        let length = request::session_control(&mut out, session);
        self.simple(&out[..length]).map(|_| ())
    }

    /// Keeps a session open, asking for no answer, as testers do.
    pub fn tester_present(&self) -> Result<(), Error> {
        let mut out = [0; 2];
        let length = request::tester_present(&mut out, true);
        Ok(self.open.send(&out[..length])?)
    }

    pub fn reset(&self, kind: u8) -> Result<(), Error> {
        let mut out = [0; 2];
        let length = request::ecu_reset(&mut out, kind);
        self.simple(&out[..length]).map(|_| ())
    }

    /// An identifier's data, into `out`, with its length.
    pub fn read_data(&self, identifier: u16, out: &mut [u8]) -> Result<usize, Error> {
        let mut ask = [0; 3];
        let length = request::read_data(&mut ask, &[identifier]);
        let mut response = [0; RESPONSE];
        let got = self.request(&ask[..length], &mut response)?;
        if got < 2 || response[..2] != identifier.to_be_bytes() {
            return Err(Error::Malformed);
        }
        let data = &response[2..got];
        out.get_mut(..data.len()).ok_or(Error::Malformed)?.copy_from_slice(data);
        Ok(data.len())
    }

    pub fn write_data(&self, identifier: u16, data: &[u8]) -> Result<(), Error> {
        let mut ask = [0; RESPONSE];
        if data.len() + 3 > ask.len() {
            return Err(Error::Malformed);
        }
        let length = request::write_data(&mut ask, identifier, data);
        self.simple(&ask[..length]).map(|_| ())
    }

    /// Security access at a level, an odd number: a seed, and the key `key` makes of it, which it writes and
    /// says the length of. A seed of zeros means it's unlocked already.
    pub fn unlock(&self, level: u8, key: &KeyFunction) -> Result<(), Error> {
        let mut seed = [0; RESPONSE];
        let length = self.request(&[sid::SECURITY_ACCESS, level], &mut seed)?;
        if length < 2 || seed[0] != level {
            return Err(Error::Malformed);
        }
        let seed = &seed[1..length];
        if seed.iter().all(|byte| *byte == 0) {
            return Ok(());
        }
        let mut made = [0; 64];
        let made_length = key(level, seed, &mut made).min(made.len());
        let mut ask = [0; 66];
        let length = request::send_key(&mut ask, level, &made[..made_length]);
        self.simple(&ask[..length]).map(|_| ())
    }

    /// Runs a routine, and returns how long what it said is, which is in `out`.
    pub fn routine(&self, control: u8, identifier: u16, data: &[u8], out: &mut [u8]) -> Result<usize, Error> {
        let mut ask = [0; RESPONSE];
        if data.len() + 4 > ask.len() {
            return Err(Error::Malformed);
        }
        let length = request::routine(&mut ask, control, identifier, data);
        let mut response = [0; RESPONSE];
        let got = self.request(&ask[..length], &mut response)?;
        if got < 3 || response[0] != control || response[1..3] != identifier.to_be_bytes() {
            return Err(Error::Malformed);
        }
        let status = &response[3..got];
        out.get_mut(..status.len())
            .ok_or(Error::Malformed)?
            .copy_from_slice(status);
        Ok(status.len())
    }

    /// Downloads `image` to `address`, in the blocks the server says it takes, and ends the transfer. Says how
    /// many blocks it took.
    pub fn download(&self, address: u32, image: &[u8]) -> Result<usize, Error> {
        let mut ask = [0; 16];
        let length = request::request_download(&mut ask, address, image.len() as u32);
        let mut response = [0; RESPONSE];
        let got = self.request(&ask[..length], &mut response)?;
        let block = max_block_length(&response[..got]).ok_or(Error::Malformed)?;
        // What's sent is the service, the counter and the data, and no more than this client keeps.
        let data_per_block = block
            .min(TRANSFER)
            .checked_sub(2)
            .filter(|data| *data > 0)
            .ok_or(Error::Malformed)?;
        let mut counter = 1u8;
        let mut blocks = 0;
        let mut transfer = [0; TRANSFER];
        for chunk in image.chunks(data_per_block) {
            let length = request::transfer_data(&mut transfer, counter, chunk);
            let got = self.request(&transfer[..length], &mut response)?;
            if got < 1 || response[0] != counter {
                return Err(Error::Malformed);
            }
            counter = counter.wrapping_add(1);
            blocks += 1;
        }
        let length = request::transfer_exit(&mut ask);
        self.simple(&ask[..length])?;
        Ok(blocks)
    }
}

/// What made `serve` return.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Served {
    /// `stop` said so.
    Stopped,
    /// The tester asked for a reset of this kind, which has been answered. Doing it is the caller's.
    Reset(u8),
}

/// How long a server waits for a request at a time when nothing else is due.
const IDLE_MS: u64 = 100;

/// Runs a server on a channel: each request answered, S3 kept, and what's pending asked about again, until
/// `stop` says to stop or a reset's been asked for. `request` and `response` are its buffers, as long as the
/// longest of each.
pub fn serve<A: Application, S: SecurityAlgorithm, const N: usize>(
    open: &Open,
    server: &mut Server<A, S, N>,
    request: &mut [u8],
    response: &mut [u8],
    stop: &dyn Fn() -> bool,
) -> Served {
    loop {
        if stop() {
            return Served::Stopped;
        }
        let now = uptime_millis();
        let wait = server
            .next_deadline()
            .map_or(IDLE_MS, |deadline| deadline.saturating_sub(now))
            .clamp(1, IDLE_MS);
        let reply = match open.receive(request, 0, 0, Timeout::from_millis(wait)) {
            Ok(length) => server.request(uptime_millis(), &request[..length], response),
            Err(isotp::Error::TimedOut) => server.poll(uptime_millis(), response),
            // A message that didn't make it whole isn't a request, and the tester will ask again.
            Err(_) => Reply::None,
        };
        match reply {
            Reply::None => {}
            Reply::Send(length) => {
                let _ = open.send(&response[..length]);
            }
            Reply::SendThenReset(length, kind) => {
                if length > 0 {
                    let _ = open.send(&response[..length]);
                }
                return Served::Reset(kind);
            }
        }
    }
}

/// A download into a flash partition, for an `Application` to hand its `download_*` to. The partition is
/// the memory from `base`, so a download's address is `base` and up. Erasing goes a block at a time, each
/// call another, so that the server says "response pending" while it goes, and writes keep to the flash's
/// write size, with whatever's left over kept back until the next block or the end.
#[cfg(CONFIG_FLASH_MAP)]
pub struct FlashDownload {
    name: &'static str,
    base: u32,
    partition: Option<crate::flash_map::Partition<crate::flash_map::FlashDevice>>,
    /// Where it's going, from the partition's start, and how much.
    start: usize,
    size: usize,
    erased: usize,
    /// Whether a start's being asked about again, as it erases.
    erasing: bool,
    /// What's been written, and what's waiting for more to make up a whole write.
    written: usize,
    tail: [u8; 16],
    tail_length: usize,
}

#[cfg(CONFIG_FLASH_MAP)]
impl FlashDownload {
    pub const fn new(name: &'static str, base: u32) -> Self {
        Self {
            name,
            base,
            partition: None,
            start: 0,
            size: 0,
            erased: 0,
            erasing: false,
            written: 0,
            tail: [0; 16],
            tail_length: 0,
        }
    }

    fn geometry(&self) -> Option<hermes_kcore::storage::FlashGeometry> {
        use hermes_kcore::storage::Flash;
        self.partition.as_ref().map(|partition| partition.geometry())
    }

    /// Where the last download went, and how long it is, from the partition's start.
    pub const fn image(&self) -> (usize, usize) {
        (self.start, self.size)
    }

    /// Reads back from the partition, for checking what's been downloaded.
    pub fn read(&mut self, offset: usize, out: &mut [u8]) -> Result<(), Nrc> {
        use hermes_kcore::storage::Flash;
        let partition = self.partition.as_mut().ok_or(Nrc::ConditionsNotCorrect)?;
        partition.read(offset, out).map_err(|_| Nrc::GeneralProgrammingFailure)
    }

    pub fn start(&mut self, address: u32, size: u32) -> Result<Progress<()>, Nrc> {
        use hermes_kcore::storage::Flash;
        if !self.erasing {
            let partition = crate::flash_map::open(self.name).map_err(|_| Nrc::ConditionsNotCorrect)?;
            let geometry = partition.geometry();
            let start = address.checked_sub(self.base).ok_or(Nrc::RequestOutOfRange)? as usize;
            let size = size as usize;
            if start
                .checked_add(size.next_multiple_of(geometry.erase_size))
                .is_none_or(|end| end > geometry.size)
                || !start.is_multiple_of(geometry.erase_size)
                || geometry.write_size > self.tail.len()
            {
                return Err(Nrc::RequestOutOfRange);
            }
            self.partition = Some(partition);
            self.start = start;
            self.size = size;
            self.erased = 0;
            self.written = 0;
            self.tail_length = 0;
            self.erasing = true;
        }
        let erase_size = self.geometry().map_or(1, |geometry| geometry.erase_size);
        if self.erased < self.size {
            let at = self.start + self.erased;
            let partition = self.partition.as_mut().ok_or(Nrc::ConditionsNotCorrect)?;
            partition
                .erase(at, erase_size)
                .map_err(|_| Nrc::GeneralProgrammingFailure)?;
            self.erased += erase_size;
            if self.erased < self.size {
                return Ok(Progress::Pending);
            }
        }
        self.erasing = false;
        Ok(Progress::Done(()))
    }

    pub fn write(&mut self, offset: u32, data: &[u8]) -> Result<Progress<()>, Nrc> {
        use hermes_kcore::storage::Flash;
        let write_size = self.geometry().ok_or(Nrc::ConditionsNotCorrect)?.write_size;
        if offset as usize != self.written + self.tail_length {
            return Err(Nrc::GeneralProgrammingFailure);
        }
        let partition = self.partition.as_mut().ok_or(Nrc::ConditionsNotCorrect)?;
        let mut data = data;
        // First what makes up the last whole write.
        if self.tail_length > 0 {
            let take = (write_size - self.tail_length).min(data.len());
            self.tail[self.tail_length..self.tail_length + take].copy_from_slice(&data[..take]);
            self.tail_length += take;
            data = &data[take..];
            if self.tail_length < write_size {
                return Ok(Progress::Done(()));
            }
            partition
                .write(self.start + self.written, &self.tail[..write_size])
                .map_err(|_| Nrc::GeneralProgrammingFailure)?;
            self.written += write_size;
            self.tail_length = 0;
        }
        let whole = data.len() / write_size * write_size;
        if whole > 0 {
            partition
                .write(self.start + self.written, &data[..whole])
                .map_err(|_| Nrc::GeneralProgrammingFailure)?;
            self.written += whole;
        }
        let rest = &data[whole..];
        self.tail[..rest.len()].copy_from_slice(rest);
        self.tail_length = rest.len();
        Ok(Progress::Done(()))
    }

    /// What's left over goes, filled out as erased flash is.
    pub fn finish(&mut self) -> Result<Progress<()>, Nrc> {
        use hermes_kcore::storage::Flash;
        let write_size = self.geometry().ok_or(Nrc::ConditionsNotCorrect)?.write_size;
        if self.tail_length > 0 {
            self.tail[self.tail_length..write_size].fill(0xff);
            let partition = self.partition.as_mut().ok_or(Nrc::ConditionsNotCorrect)?;
            partition
                .write(self.start + self.written, &self.tail[..write_size])
                .map_err(|_| Nrc::GeneralProgrammingFailure)?;
            self.written += self.tail_length;
            self.tail_length = 0;
        }
        // Ready for the next, which starts by erasing again.
        self.erased = 0;
        Ok(Progress::Done(()))
    }
}
