//! Unified diagnostic services, by ISO 14229-1, as a server's machine and a client's codec. A message is a
//! whole request or response, as ISO-TP carries it, and `hermes::uds` has the channel and the clock.
//!
//! The server has the three sessions of the standard, a security access whose seeds and keys are a
//! `SecurityAlgorithm`'s, and the services a tester needs to read and write data by identifier, run routines,
//! reset the ECU and download into it. What it serves is an `Application`'s: identifiers, routines, and where
//! a download goes. Anything that takes a while says `Progress::Pending`, and the server answers "response
//! pending" (0x78) and asks again, with the same request, until it's done.
//!
//! Physical addressing only: there's no functional addressing, so no suppressing of negative responses for it.

/// Service identifiers.
pub mod sid {
    pub const DIAGNOSTIC_SESSION_CONTROL: u8 = 0x10;
    pub const ECU_RESET: u8 = 0x11;
    pub const READ_DATA_BY_IDENTIFIER: u8 = 0x22;
    pub const SECURITY_ACCESS: u8 = 0x27;
    pub const WRITE_DATA_BY_IDENTIFIER: u8 = 0x2e;
    pub const ROUTINE_CONTROL: u8 = 0x31;
    pub const REQUEST_DOWNLOAD: u8 = 0x34;
    pub const TRANSFER_DATA: u8 = 0x36;
    pub const REQUEST_TRANSFER_EXIT: u8 = 0x37;
    pub const TESTER_PRESENT: u8 = 0x3e;
    pub const NEGATIVE_RESPONSE: u8 = 0x7f;
    /// What's added to a request's identifier for its positive response.
    pub const POSITIVE: u8 = 0x40;
}

/// The bit of a sub-function that asks for no positive response.
pub const SUPPRESS_POSITIVE: u8 = 0x80;

/// Negative response codes, as the standard's Annex A has them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Nrc {
    GeneralReject,
    ServiceNotSupported,
    SubFunctionNotSupported,
    IncorrectMessageLength,
    ResponseTooLong,
    BusyRepeatRequest,
    ConditionsNotCorrect,
    RequestSequenceError,
    RequestOutOfRange,
    SecurityAccessDenied,
    InvalidKey,
    ExceededNumberOfAttempts,
    RequiredTimeDelayNotExpired,
    UploadDownloadNotAccepted,
    TransferDataSuspended,
    GeneralProgrammingFailure,
    WrongBlockSequenceCounter,
    ResponsePending,
    SubFunctionNotSupportedInActiveSession,
    ServiceNotSupportedInActiveSession,
    /// Any other, by its number.
    Other(u8),
}

impl Nrc {
    pub const fn code(self) -> u8 {
        match self {
            Self::GeneralReject => 0x10,
            Self::ServiceNotSupported => 0x11,
            Self::SubFunctionNotSupported => 0x12,
            Self::IncorrectMessageLength => 0x13,
            Self::ResponseTooLong => 0x14,
            Self::BusyRepeatRequest => 0x21,
            Self::ConditionsNotCorrect => 0x22,
            Self::RequestSequenceError => 0x24,
            Self::RequestOutOfRange => 0x31,
            Self::SecurityAccessDenied => 0x33,
            Self::InvalidKey => 0x35,
            Self::ExceededNumberOfAttempts => 0x36,
            Self::RequiredTimeDelayNotExpired => 0x37,
            Self::UploadDownloadNotAccepted => 0x70,
            Self::TransferDataSuspended => 0x71,
            Self::GeneralProgrammingFailure => 0x72,
            Self::WrongBlockSequenceCounter => 0x73,
            Self::ResponsePending => 0x78,
            Self::SubFunctionNotSupportedInActiveSession => 0x7e,
            Self::ServiceNotSupportedInActiveSession => 0x7f,
            Self::Other(code) => code,
        }
    }

    pub const fn from_code(code: u8) -> Self {
        match code {
            0x10 => Self::GeneralReject,
            0x11 => Self::ServiceNotSupported,
            0x12 => Self::SubFunctionNotSupported,
            0x13 => Self::IncorrectMessageLength,
            0x14 => Self::ResponseTooLong,
            0x21 => Self::BusyRepeatRequest,
            0x22 => Self::ConditionsNotCorrect,
            0x24 => Self::RequestSequenceError,
            0x31 => Self::RequestOutOfRange,
            0x33 => Self::SecurityAccessDenied,
            0x35 => Self::InvalidKey,
            0x36 => Self::ExceededNumberOfAttempts,
            0x37 => Self::RequiredTimeDelayNotExpired,
            0x70 => Self::UploadDownloadNotAccepted,
            0x71 => Self::TransferDataSuspended,
            0x72 => Self::GeneralProgrammingFailure,
            0x73 => Self::WrongBlockSequenceCounter,
            0x78 => Self::ResponsePending,
            0x7e => Self::SubFunctionNotSupportedInActiveSession,
            0x7f => Self::ServiceNotSupportedInActiveSession,
            other => Self::Other(other),
        }
    }
}

/// A diagnostic session.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Session {
    Default,
    Programming,
    Extended,
}

impl Session {
    pub const fn code(self) -> u8 {
        match self {
            Self::Default => 0x01,
            Self::Programming => 0x02,
            Self::Extended => 0x03,
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0x01 => Some(Self::Default),
            0x02 => Some(Self::Programming),
            0x03 => Some(Self::Extended),
            _ => None,
        }
    }
}

/// The server's times, in milliseconds. P2 is how soon it answers, or says it's still working; P2* how
/// long it can then take before saying so again. S3 is how long a session other than the default lasts
/// with no request.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Timing {
    pub p2_ms: u16,
    pub p2_star_ms: u32,
    pub s3_ms: u32,
}

impl Timing {
    /// The standard's defaults.
    pub const DEFAULT: Self = Self {
        p2_ms: 50,
        p2_star_ms: 5000,
        s3_ms: 5000,
    };
}

/// What security access is, for a level: the server's seed, and whether a key's the one that goes with it.
/// `level` is the odd sub-function that asked for the seed. Pluggable, as a real algorithm is a
/// manufacturer's, and a cryptographic one would come from elsewhere.
pub trait SecurityAlgorithm {
    /// Fills `seed` with a new one for this level, and says how long it is: 1 to 16 bytes. A seed of
    /// all zeros is reserved for saying a level's already unlocked.
    fn seed(&mut self, level: u8, seed: &mut [u8]) -> usize;
    fn key_is_valid(&self, level: u8, seed: &[u8], key: &[u8]) -> bool;
}

/// What a server's state is, for an application to decide by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Context {
    pub session: Session,
    /// The level security access is unlocked at, if it is.
    pub unlocked: Option<u8>,
}

/// Whether something that takes a while is done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Progress<T> {
    Done(T),
    /// Not yet: the server answers "response pending" and asks again with the same request.
    Pending,
}

/// What a server serves. Each says what's wrong with a negative response code.
pub trait Application {
    /// An identifier's data, into `out`, with its length.
    fn read_data(&mut self, context: Context, identifier: u16, out: &mut [u8]) -> Result<usize, Nrc>;
    fn write_data(&mut self, context: Context, identifier: u16, data: &[u8]) -> Result<(), Nrc>;
    /// Starts (1), stops (2) or asks for the results of (3) a routine, with what's said about it into `out`.
    fn routine(
        &mut self,
        context: Context,
        control: u8,
        identifier: u16,
        data: &[u8],
        out: &mut [u8],
    ) -> Result<Progress<usize>, Nrc>;
    /// Whether a reset of this kind can be done. It's done once the answer's gone, by whoever runs the
    /// server, as `Reply::Reset` says.
    fn reset(&mut self, context: Context, kind: u8) -> Result<(), Nrc> {
        let _ = (context, kind);
        Ok(())
    }
    /// A download into memory at this address, of this size, as `RequestDownload` asks.
    fn download_start(&mut self, context: Context, address: u32, size: u32) -> Result<Progress<()>, Nrc> {
        let _ = (context, address, size);
        Err(Nrc::RequestOutOfRange)
    }
    /// The next block of it, at this offset from where it started.
    fn download_write(&mut self, offset: u32, data: &[u8]) -> Result<Progress<()>, Nrc> {
        let _ = (offset, data);
        Err(Nrc::GeneralProgrammingFailure)
    }
    /// All of it's there.
    fn download_finish(&mut self) -> Result<Progress<()>, Nrc> {
        Ok(Progress::Done(()))
    }
    /// The session's changed, by a request or by S3 running out.
    fn session_changed(&mut self, session: Session) {
        let _ = session;
    }
}

/// What a server's done with a request, or with time passing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reply {
    /// Nothing to send.
    None,
    /// Send this much of what's been written.
    Send(usize),
    /// Send it, then reset, of this kind.
    SendThenReset(usize, u8),
}

/// How many failed keys before the delay, as is usual.
pub const MAX_ATTEMPTS: u8 = 3;
/// How long a tester is refused seeds after too many wrong keys, in milliseconds.
pub const ATTEMPT_DELAY_MS: u64 = 10_000;
const MAX_SEED: usize = 16;
/// How often "response pending" is said again while something's still going, well inside P2*.
const PENDING_REPEAT_FRACTION: u32 = 2;

#[derive(Clone, Copy, Debug)]
struct Download {
    size: u32,
    received: u32,
    /// The counter the next new block has.
    next_counter: u8,
    /// Whether the last block was written, so that the same again is a repeat.
    any_block: bool,
}

/// A UDS server. `N` is the longest request it takes, which is what it tells a tester a block of a
/// download can be, and what it keeps of one that's pending.
pub struct Server<A, S, const N: usize> {
    app: A,
    security: S,
    timing: Timing,
    session: Session,
    unlocked: Option<u8>,
    /// The level and seed of the last seed asked for, which the next key goes with.
    seed: Option<(u8, [u8; MAX_SEED], usize)>,
    failed: u8,
    delay_until: Option<u64>,
    last_request: u64,
    download: Option<Download>,
    pending: Option<usize>,
    pending_said: u64,
    request: [u8; N],
}

fn negative(out: &mut [u8], service: u8, nrc: Nrc) -> usize {
    out[0] = sid::NEGATIVE_RESPONSE;
    out[1] = service;
    out[2] = nrc.code();
    3
}

/// A big-endian number of `bytes.len()` bytes, of at most four.
fn number(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |value, byte| value << 8 | u32::from(*byte))
}

impl<A: Application, S: SecurityAlgorithm, const N: usize> Server<A, S, N> {
    pub fn new(app: A, security: S, timing: Timing) -> Self {
        assert!(N >= 8, "a server takes requests of at least 8 bytes");
        Self {
            app,
            security,
            timing,
            session: Session::Default,
            unlocked: None,
            seed: None,
            failed: 0,
            delay_until: None,
            last_request: 0,
            download: None,
            pending: None,
            pending_said: 0,
            request: [0; N],
        }
    }

    pub fn app(&mut self) -> &mut A {
        &mut self.app
    }

    pub const fn session(&self) -> Session {
        self.session
    }

    pub const fn unlocked(&self) -> Option<u8> {
        self.unlocked
    }

    pub const fn context(&self) -> Context {
        Context {
            session: self.session,
            unlocked: self.unlocked,
        }
    }

    pub const fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// When `poll` next has something to do, if anything: S3 running out, or asking again about what's pending.
    pub fn next_deadline(&self) -> Option<u64> {
        if self.pending.is_some() {
            return Some(self.pending_said + 1);
        }
        (self.session != Session::Default).then(|| self.last_request + u64::from(self.timing.s3_ms))
    }

    /// Any session but the default ends, and security locks again, with any download.
    fn enter(&mut self, session: Session) {
        if session != self.session || session != Session::Default {
            self.unlocked = None;
            self.seed = None;
        }
        if session == Session::Default {
            self.download = None;
        }
        let changed = session != self.session;
        self.session = session;
        if changed {
            self.app.session_changed(session);
        }
    }

    /// A request. What's answered is written to `out`, which has to be as long as the longest response.
    pub fn request(&mut self, now: u64, request: &[u8], out: &mut [u8]) -> Reply {
        let Some(&service) = request.first() else {
            return Reply::None;
        };
        if self.pending.is_some() {
            return Reply::Send(negative(out, service, Nrc::BusyRepeatRequest));
        }
        self.expire(now);
        self.last_request = now;
        if request.len() > N {
            return Reply::Send(negative(out, service, Nrc::IncorrectMessageLength));
        }
        self.request[..request.len()].copy_from_slice(request);
        self.dispatch(now, request.len(), out)
    }

    /// What time's passing does: S3 ends a session, and what's pending is asked about again.
    pub fn poll(&mut self, now: u64, out: &mut [u8]) -> Reply {
        if let Some(length) = self.pending {
            let reply = self.dispatch(now, length, out);
            if reply != Reply::None {
                return reply;
            }
            // Still going: said again before P2* runs out.
            if now >= self.pending_said + u64::from(self.timing.p2_star_ms / PENDING_REPEAT_FRACTION) {
                self.pending_said = now;
                return Reply::Send(negative(out, self.request[0], Nrc::ResponsePending));
            }
            return Reply::None;
        }
        self.expire(now);
        Reply::None
    }

    fn expire(&mut self, now: u64) {
        if self.session != Session::Default && now.saturating_sub(self.last_request) > u64::from(self.timing.s3_ms) {
            self.enter(Session::Default);
        }
    }

    /// Does the request that's in `self.request`. A first `Pending` is said at once; later ones are left
    /// to `poll`, which is what `Reply::None` with `self.pending` set means.
    fn dispatch(&mut self, now: u64, length: usize, out: &mut [u8]) -> Reply {
        let request = self.request;
        let request = &request[..length];
        let service = request[0];
        let result = self.serve(now, request, out);
        let first_time = self.pending.is_none();
        match result {
            Ok(Progress::Pending) => {
                self.pending = Some(length);
                if first_time {
                    self.pending_said = now;
                    Reply::Send(negative(out, service, Nrc::ResponsePending))
                } else {
                    Reply::None
                }
            }
            Ok(Progress::Done(reply)) => {
                self.pending = None;
                self.last_request = now;
                reply
            }
            Err(nrc) => {
                self.pending = None;
                self.last_request = now;
                Reply::Send(negative(out, service, nrc))
            }
        }
    }

    fn serve(&mut self, now: u64, request: &[u8], out: &mut [u8]) -> Result<Progress<Reply>, Nrc> {
        let service = request[0];
        let body = &request[1..];
        // Where a service has a sub-function, a positive response can be asked not to be sent.
        let has_sub_function = matches!(
            service,
            sid::DIAGNOSTIC_SESSION_CONTROL
                | sid::ECU_RESET
                | sid::SECURITY_ACCESS
                | sid::ROUTINE_CONTROL
                | sid::TESTER_PRESENT
        );
        let (sub, suppress) = match (has_sub_function, body.first()) {
            (true, Some(&sub)) => (sub & !SUPPRESS_POSITIVE, sub & SUPPRESS_POSITIVE != 0),
            (true, None) => return Err(Nrc::IncorrectMessageLength),
            (false, _) => (0, false),
        };
        out[0] = service.wrapping_add(sid::POSITIVE);
        let length = match service {
            sid::DIAGNOSTIC_SESSION_CONTROL => self.session_control(sub, body, out)?,
            sid::ECU_RESET => {
                if body.len() != 1 {
                    return Err(Nrc::IncorrectMessageLength);
                }
                if !(1..=3).contains(&sub) {
                    return Err(Nrc::SubFunctionNotSupported);
                }
                self.app.reset(self.context(), sub)?;
                out[1] = sub;
                return Ok(Progress::Done(if suppress {
                    // Nothing's said, and the reset still happens.
                    Reply::SendThenReset(0, sub)
                } else {
                    Reply::SendThenReset(2, sub)
                }));
            }
            sid::TESTER_PRESENT => {
                if body.len() != 1 {
                    return Err(Nrc::IncorrectMessageLength);
                }
                if sub != 0 {
                    return Err(Nrc::SubFunctionNotSupported);
                }
                out[1] = 0;
                2
            }
            sid::READ_DATA_BY_IDENTIFIER => self.read_data(body, out)?,
            sid::WRITE_DATA_BY_IDENTIFIER => {
                if body.len() < 3 {
                    return Err(Nrc::IncorrectMessageLength);
                }
                let identifier = u16::from_be_bytes([body[0], body[1]]);
                self.app.write_data(self.context(), identifier, &body[2..])?;
                out[1..3].copy_from_slice(&body[..2]);
                3
            }
            sid::SECURITY_ACCESS => self.security_access(now, sub, body, out)?,
            sid::ROUTINE_CONTROL => {
                if self.session == Session::Default {
                    return Err(Nrc::ServiceNotSupportedInActiveSession);
                }
                if body.len() < 3 {
                    return Err(Nrc::IncorrectMessageLength);
                }
                if !(1..=3).contains(&sub) {
                    return Err(Nrc::SubFunctionNotSupported);
                }
                let identifier = u16::from_be_bytes([body[1], body[2]]);
                out[1] = sub;
                out[2..4].copy_from_slice(&body[1..3]);
                let context = self.context();
                match self.app.routine(context, sub, identifier, &body[3..], &mut out[4..])? {
                    Progress::Pending => return Ok(Progress::Pending),
                    Progress::Done(status) => 4 + status,
                }
            }
            sid::REQUEST_DOWNLOAD => match self.request_download(body, out)? {
                Progress::Pending => return Ok(Progress::Pending),
                Progress::Done(length) => length,
            },
            sid::TRANSFER_DATA => match self.transfer_data(body, out)? {
                Progress::Pending => return Ok(Progress::Pending),
                Progress::Done(length) => length,
            },
            sid::REQUEST_TRANSFER_EXIT => {
                if self.download.is_none() {
                    return Err(Nrc::RequestSequenceError);
                }
                if !body.is_empty() {
                    return Err(Nrc::IncorrectMessageLength);
                }
                let download = self.download.unwrap_or(Download {
                    size: 0,
                    received: 0,
                    next_counter: 1,
                    any_block: false,
                });
                if download.received != download.size {
                    return Err(Nrc::RequestSequenceError);
                }
                if let Progress::Pending = self.app.download_finish()? {
                    return Ok(Progress::Pending);
                }
                self.download = None;
                1
            }
            _ => return Err(Nrc::ServiceNotSupported),
        };
        Ok(Progress::Done(if suppress { Reply::None } else { Reply::Send(length) }))
    }

    fn session_control(&mut self, sub: u8, body: &[u8], out: &mut [u8]) -> Result<usize, Nrc> {
        if body.len() != 1 {
            return Err(Nrc::IncorrectMessageLength);
        }
        let session = Session::from_code(sub).ok_or(Nrc::SubFunctionNotSupported)?;
        // Programming is reached from the extended session, as is usual, and not straight from the default.
        if session == Session::Programming && self.session == Session::Default {
            return Err(Nrc::SubFunctionNotSupportedInActiveSession);
        }
        self.enter(session);
        out[1] = session.code();
        out[2..4].copy_from_slice(&self.timing.p2_ms.to_be_bytes());
        out[4..6].copy_from_slice(&((self.timing.p2_star_ms / 10) as u16).to_be_bytes());
        Ok(6)
    }

    fn read_data(&mut self, body: &[u8], out: &mut [u8]) -> Result<usize, Nrc> {
        if body.is_empty() || !body.len().is_multiple_of(2) {
            return Err(Nrc::IncorrectMessageLength);
        }
        let mut length = 1;
        for pair in body.chunks(2) {
            if out.len() < length + 2 {
                return Err(Nrc::ResponseTooLong);
            }
            let identifier = u16::from_be_bytes([pair[0], pair[1]]);
            out[length..length + 2].copy_from_slice(pair);
            length += 2;
            let context = self.context();
            let data = self.app.read_data(context, identifier, &mut out[length..])?;
            length += data;
        }
        Ok(length)
    }

    fn security_access(&mut self, now: u64, sub: u8, body: &[u8], out: &mut [u8]) -> Result<usize, Nrc> {
        if self.session == Session::Default {
            return Err(Nrc::ServiceNotSupportedInActiveSession);
        }
        if sub == 0 || sub > 0x7e {
            return Err(Nrc::SubFunctionNotSupported);
        }
        out[1] = sub;
        if sub % 2 == 1 {
            if body.len() != 1 {
                return Err(Nrc::IncorrectMessageLength);
            }
            if self.delay_until.is_some_and(|until| now < until) {
                return Err(Nrc::RequiredTimeDelayNotExpired);
            }
            self.delay_until = None;
            let mut seed = [0; MAX_SEED];
            let length = if self.unlocked == Some(sub) {
                // Already unlocked: a seed of zeros says so.
                4
            } else {
                let length = self.security.seed(sub, &mut seed).clamp(1, MAX_SEED);
                self.seed = Some((sub, seed, length));
                length
            };
            out[2..2 + length].copy_from_slice(&seed[..length]);
            return Ok(2 + length);
        }
        let level = sub - 1;
        let Some((seeded, seed, length)) = self.seed.take() else {
            return Err(Nrc::RequestSequenceError);
        };
        if seeded != level {
            return Err(Nrc::RequestSequenceError);
        }
        if body.len() < 2 {
            return Err(Nrc::IncorrectMessageLength);
        }
        if !self.security.key_is_valid(level, &seed[..length], &body[1..]) {
            self.failed = self.failed.saturating_add(1);
            if self.failed >= MAX_ATTEMPTS {
                self.failed = 0;
                self.delay_until = Some(now + ATTEMPT_DELAY_MS);
                return Err(Nrc::ExceededNumberOfAttempts);
            }
            return Err(Nrc::InvalidKey);
        }
        self.failed = 0;
        self.unlocked = Some(level);
        Ok(2)
    }

    fn request_download(&mut self, body: &[u8], out: &mut [u8]) -> Result<Progress<usize>, Nrc> {
        if self.session != Session::Programming {
            return Err(Nrc::ServiceNotSupportedInActiveSession);
        }
        if self.unlocked.is_none() {
            return Err(Nrc::SecurityAccessDenied);
        }
        let [format, address_and_length, rest @ ..] = body else {
            return Err(Nrc::IncorrectMessageLength);
        };
        // No compression and no encryption.
        if *format != 0 {
            return Err(Nrc::RequestOutOfRange);
        }
        let address_bytes = usize::from(address_and_length & 0xf);
        let size_bytes = usize::from(address_and_length >> 4);
        if !(1..=4).contains(&address_bytes) || !(1..=4).contains(&size_bytes) {
            return Err(Nrc::RequestOutOfRange);
        }
        if rest.len() != address_bytes + size_bytes {
            return Err(Nrc::IncorrectMessageLength);
        }
        if self.download.is_some() && self.pending.is_none() {
            return Err(Nrc::ConditionsNotCorrect);
        }
        let address = number(&rest[..address_bytes]);
        let size = number(&rest[address_bytes..]);
        if size == 0 {
            return Err(Nrc::RequestOutOfRange);
        }
        let context = self.context();
        if let Progress::Pending = self.app.download_start(context, address, size)? {
            return Ok(Progress::Pending);
        }
        self.download = Some(Download {
            size,
            received: 0,
            next_counter: 1,
            any_block: false,
        });
        // The longest block, with the service and its counter, in two bytes.
        out[1] = 0x20;
        out[2..4].copy_from_slice(&(N.min(0xffff) as u16).to_be_bytes());
        Ok(Progress::Done(4))
    }

    fn transfer_data(&mut self, body: &[u8], out: &mut [u8]) -> Result<Progress<usize>, Nrc> {
        let Some(mut download) = self.download else {
            return Err(Nrc::RequestSequenceError);
        };
        let Some((&counter, data)) = body.split_first() else {
            return Err(Nrc::IncorrectMessageLength);
        };
        out[1] = counter;
        // The block before again, as a tester sends when an answer went missing, is answered and not written.
        if download.any_block && counter == download.next_counter.wrapping_sub(1) {
            return Ok(Progress::Done(2));
        }
        if counter != download.next_counter {
            return Err(Nrc::WrongBlockSequenceCounter);
        }
        if data.is_empty() {
            return Err(Nrc::IncorrectMessageLength);
        }
        if download.received as usize + data.len() > download.size as usize {
            return Err(Nrc::TransferDataSuspended);
        }
        if let Progress::Pending = self.app.download_write(download.received, data)? {
            return Ok(Progress::Pending);
        }
        download.received += data.len() as u32;
        download.next_counter = counter.wrapping_add(1);
        download.any_block = true;
        self.download = Some(download);
        Ok(Progress::Done(2))
    }
}

/// What a response says, to a client.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Response<'a> {
    /// Its data, after the service's identifier.
    Positive(&'a [u8]),
    Negative(Nrc),
    /// The server's still working on it, and the client waits P2* more.
    Pending,
}

/// What can't be a response to a request.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResponseError {
    Malformed,
    /// To another service.
    Unexpected,
}

/// Works out what a response to a request for `service` says.
pub fn parse_response(service: u8, response: &[u8]) -> Result<Response<'_>, ResponseError> {
    match response {
        [] => Err(ResponseError::Malformed),
        [sid::NEGATIVE_RESPONSE, rest @ ..] => {
            let [to, code] = rest else {
                return Err(ResponseError::Malformed);
            };
            if *to != service {
                return Err(ResponseError::Unexpected);
            }
            Ok(match Nrc::from_code(*code) {
                Nrc::ResponsePending => Response::Pending,
                nrc => Response::Negative(nrc),
            })
        }
        [answer, rest @ ..] if *answer == service.wrapping_add(sid::POSITIVE) => Ok(Response::Positive(rest)),
        _ => Err(ResponseError::Unexpected),
    }
}

/// Requests, written into `out`, with their lengths.
pub mod request {
    use super::{Session, sid};

    pub fn session_control(out: &mut [u8], session: Session) -> usize {
        out[..2].copy_from_slice(&[sid::DIAGNOSTIC_SESSION_CONTROL, session.code()]);
        2
    }

    pub fn ecu_reset(out: &mut [u8], kind: u8) -> usize {
        out[..2].copy_from_slice(&[sid::ECU_RESET, kind]);
        2
    }

    /// With no positive response asked for, as a tester keeping a session open sends.
    pub fn tester_present(out: &mut [u8], suppress: bool) -> usize {
        out[..2].copy_from_slice(&[sid::TESTER_PRESENT, if suppress { super::SUPPRESS_POSITIVE } else { 0 }]);
        2
    }

    pub fn read_data(out: &mut [u8], identifiers: &[u16]) -> usize {
        out[0] = sid::READ_DATA_BY_IDENTIFIER;
        for (at, identifier) in identifiers.iter().enumerate() {
            out[1 + at * 2..3 + at * 2].copy_from_slice(&identifier.to_be_bytes());
        }
        1 + identifiers.len() * 2
    }

    pub fn write_data(out: &mut [u8], identifier: u16, data: &[u8]) -> usize {
        out[0] = sid::WRITE_DATA_BY_IDENTIFIER;
        out[1..3].copy_from_slice(&identifier.to_be_bytes());
        out[3..3 + data.len()].copy_from_slice(data);
        3 + data.len()
    }

    pub fn request_seed(out: &mut [u8], level: u8) -> usize {
        out[..2].copy_from_slice(&[sid::SECURITY_ACCESS, level]);
        2
    }

    pub fn send_key(out: &mut [u8], level: u8, key: &[u8]) -> usize {
        out[..2].copy_from_slice(&[sid::SECURITY_ACCESS, level + 1]);
        out[2..2 + key.len()].copy_from_slice(key);
        2 + key.len()
    }

    pub fn routine(out: &mut [u8], control: u8, identifier: u16, data: &[u8]) -> usize {
        out[0] = sid::ROUTINE_CONTROL;
        out[1] = control;
        out[2..4].copy_from_slice(&identifier.to_be_bytes());
        out[4..4 + data.len()].copy_from_slice(data);
        4 + data.len()
    }

    /// No compression or encryption, and four bytes each of address and size.
    pub fn request_download(out: &mut [u8], address: u32, size: u32) -> usize {
        out[..3].copy_from_slice(&[sid::REQUEST_DOWNLOAD, 0x00, 0x44]);
        out[3..7].copy_from_slice(&address.to_be_bytes());
        out[7..11].copy_from_slice(&size.to_be_bytes());
        11
    }

    pub fn transfer_data(out: &mut [u8], counter: u8, data: &[u8]) -> usize {
        out[0] = sid::TRANSFER_DATA;
        out[1] = counter;
        out[2..2 + data.len()].copy_from_slice(data);
        2 + data.len()
    }

    pub fn transfer_exit(out: &mut [u8]) -> usize {
        out[0] = sid::REQUEST_TRANSFER_EXIT;
        1
    }
}

/// The longest block a download can be, from a positive response to `RequestDownload`: with the service and its
/// counter in it, as the standard has it.
pub fn max_block_length(response: &[u8]) -> Option<usize> {
    let (&format, rest) = response.split_first()?;
    let bytes = usize::from(format >> 4);
    if bytes == 0 || bytes > 4 || rest.len() < bytes {
        return None;
    }
    Some(number(&rest[..bytes]) as usize)
}

/// A seed and key that are only an example, and protect nothing: the seed counts up, and the key is the
/// seed's bytes exclusive-ored with a secret of four. A real one is a manufacturer's, or a crypto library's.
pub struct XorAlgorithm {
    pub secret: [u8; 4],
    next: u32,
}

impl XorAlgorithm {
    pub const fn new(secret: [u8; 4], first_seed: u32) -> Self {
        Self {
            secret,
            next: first_seed,
        }
    }

    /// What a tester sends for a seed.
    pub fn key_for(secret: [u8; 4], level: u8, seed: &[u8]) -> [u8; 4] {
        let mut key = [0; 4];
        for (at, byte) in key.iter_mut().enumerate() {
            *byte = seed.get(at).copied().unwrap_or(0) ^ secret[at] ^ level;
        }
        key
    }
}

impl SecurityAlgorithm for XorAlgorithm {
    fn seed(&mut self, _level: u8, seed: &mut [u8]) -> usize {
        // Never all zeros, which means unlocked.
        self.next = self.next.wrapping_add(0x9e37_79b9) | 1;
        seed[..4].copy_from_slice(&self.next.to_be_bytes());
        4
    }

    fn key_is_valid(&self, level: u8, seed: &[u8], key: &[u8]) -> bool {
        key == Self::key_for(self.secret, level, seed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    const SECRET: [u8; 4] = [0x12, 0x34, 0x56, 0x78];
    const VIN: &[u8] = b"WVWZZZ1JZXW000001";

    /// An ECU with a VIN, a writable identifier, a routine that takes a few looks to finish, and memory to
    /// download into whose erasing takes two.
    #[derive(Default)]
    struct Ecu {
        name: Vec<u8>,
        memory: Vec<u8>,
        erase_looks: u32,
        routine_looks: u32,
        /// How many looks the routine takes, 3 unless a test says.
        routine_needs: Option<u32>,
        sessions: Vec<Session>,
        finished: bool,
    }

    impl Application for Ecu {
        fn read_data(&mut self, _context: Context, identifier: u16, out: &mut [u8]) -> Result<usize, Nrc> {
            let data: &[u8] = match identifier {
                0xf190 => VIN,
                0xf18c => &self.name,
                _ => return Err(Nrc::RequestOutOfRange),
            };
            out.get_mut(..data.len())
                .ok_or(Nrc::ResponseTooLong)?
                .copy_from_slice(data);
            Ok(data.len())
        }

        fn write_data(&mut self, context: Context, identifier: u16, data: &[u8]) -> Result<(), Nrc> {
            if identifier != 0xf18c {
                return Err(Nrc::RequestOutOfRange);
            }
            if context.unlocked.is_none() {
                return Err(Nrc::SecurityAccessDenied);
            }
            self.name = data.to_vec();
            Ok(())
        }

        fn routine(
            &mut self,
            _context: Context,
            control: u8,
            identifier: u16,
            _data: &[u8],
            out: &mut [u8],
        ) -> Result<Progress<usize>, Nrc> {
            if identifier != 0xff00 || control != 1 {
                return Err(Nrc::RequestOutOfRange);
            }
            self.routine_looks += 1;
            if self.routine_looks < self.routine_needs.unwrap_or(3) {
                return Ok(Progress::Pending);
            }
            out[0] = 0x00;
            Ok(Progress::Done(1))
        }

        fn download_start(&mut self, _context: Context, address: u32, size: u32) -> Result<Progress<()>, Nrc> {
            if address != 0x1000 || size > 4096 {
                return Err(Nrc::RequestOutOfRange);
            }
            self.erase_looks += 1;
            if self.erase_looks < 2 {
                return Ok(Progress::Pending);
            }
            self.memory = std::vec![0xff; size as usize];
            Ok(Progress::Done(()))
        }

        fn download_write(&mut self, offset: u32, data: &[u8]) -> Result<Progress<()>, Nrc> {
            self.memory[offset as usize..offset as usize + data.len()].copy_from_slice(data);
            Ok(Progress::Done(()))
        }

        fn download_finish(&mut self) -> Result<Progress<()>, Nrc> {
            self.finished = true;
            Ok(Progress::Done(()))
        }

        fn session_changed(&mut self, session: Session) {
            self.sessions.push(session);
        }
    }

    type TestServer = Server<Ecu, XorAlgorithm, 66>;

    fn server() -> TestServer {
        Server::new(Ecu::default(), XorAlgorithm::new(SECRET, 7), Timing::DEFAULT)
    }

    /// A request at a time, and what came back.
    fn ask(server: &mut TestServer, now: u64, request: &[u8]) -> Vec<u8> {
        let mut out = [0; 128];
        match server.request(now, request, &mut out) {
            Reply::None => Vec::new(),
            Reply::Send(length) | Reply::SendThenReset(length, _) => out[..length].to_vec(),
        }
    }

    fn unlock(server: &mut TestServer, now: u64) {
        assert_eq!(ask(server, now, &[0x10, 0x03])[0], 0x50);
        let seed = ask(server, now, &[0x27, 0x01]);
        assert_eq!(&seed[..2], &[0x67, 0x01]);
        let key = XorAlgorithm::key_for(SECRET, 1, &seed[2..]);
        let mut request = std::vec![0x27, 0x02];
        request.extend_from_slice(&key);
        assert_eq!(ask(server, now, &request), [0x67, 0x02]);
    }

    #[test]
    fn a_session_is_changed_and_says_its_times() {
        let mut server = server();
        assert_eq!(ask(&mut server, 0, &[0x10, 0x03]), [0x50, 0x03, 0x00, 0x32, 0x01, 0xf4]);
        assert_eq!(server.session(), Session::Extended);
        assert_eq!(ask(&mut server, 0, &[0x10, 0x02])[..2], [0x50, 0x02]);
        assert_eq!(ask(&mut server, 0, &[0x10, 0x01])[..2], [0x50, 0x01]);
        assert_eq!(
            server.app().sessions,
            [Session::Extended, Session::Programming, Session::Default]
        );
        // Programming isn't straight from the default session.
        assert_eq!(ask(&mut server, 0, &[0x10, 0x02]), [0x7f, 0x10, 0x7e]);
        assert_eq!(ask(&mut server, 0, &[0x10, 0x04]), [0x7f, 0x10, 0x12]);
        assert_eq!(ask(&mut server, 0, &[0x10]), [0x7f, 0x10, 0x13]);
        assert_eq!(ask(&mut server, 0, &[0x10, 0x03, 0x00]), [0x7f, 0x10, 0x13]);
        // Asked to say nothing, it says nothing, and still does it.
        assert_eq!(ask(&mut server, 0, &[0x10, 0x83]), []);
        assert_eq!(server.session(), Session::Extended);
    }

    #[test]
    fn s3_ends_a_session_unless_a_tester_is_present() {
        let mut server = server();
        let mut out = [0; 64];
        unlock(&mut server, 0);
        assert_eq!(server.next_deadline(), Some(5000));
        // A tester present before S3 is up keeps it.
        assert_eq!(server.poll(4999, &mut out), Reply::None);
        assert_eq!(ask(&mut server, 4999, &[0x3e, 0x80]), []);
        assert_eq!(server.poll(9998, &mut out), Reply::None);
        assert_eq!(server.session(), Session::Extended);
        assert_eq!(server.unlocked(), Some(1));
        assert_eq!(ask(&mut server, 9998, &[0x3e, 0x00]), [0x7e, 0x00]);
        assert_eq!(ask(&mut server, 9998, &[0x3e, 0x01]), [0x7f, 0x3e, 0x12]);
        // And with nothing for longer than S3, it's the default session, locked.
        server.poll(14_998, &mut out);
        assert_eq!(server.session(), Session::Extended);
        server.poll(14_999, &mut out);
        assert_eq!(server.session(), Session::Default);
        assert_eq!(server.unlocked(), None);
        assert_eq!(server.next_deadline(), None);
        // A request after S3's up finds the default session too.
        unlock(&mut server, 20_000);
        assert_eq!(ask(&mut server, 25_001, &[0x22, 0xf1, 0x8c])[0], 0x62);
        assert_eq!(server.session(), Session::Default);
    }

    #[test]
    fn data_is_read_by_identifier_several_at_once() {
        let mut server = server();
        let answer = ask(&mut server, 0, &[0x22, 0xf1, 0x90]);
        assert_eq!(&answer[..3], &[0x62, 0xf1, 0x90]);
        assert_eq!(&answer[3..], VIN);
        let both = ask(&mut server, 0, &[0x22, 0xf1, 0x90, 0xf1, 0x8c]);
        assert_eq!(both.len(), 3 + VIN.len() + 2);
        assert_eq!(&both[3 + VIN.len()..], &[0xf1, 0x8c]);
        assert_eq!(ask(&mut server, 0, &[0x22, 0x12, 0x34]), [0x7f, 0x22, 0x31]);
        assert_eq!(ask(&mut server, 0, &[0x22, 0x12]), [0x7f, 0x22, 0x13]);
        assert_eq!(ask(&mut server, 0, &[0x22]), [0x7f, 0x22, 0x13]);
        // More than fits in a response.
        let mut many = std::vec![0x22];
        for _ in 0..8 {
            many.extend_from_slice(&[0xf1, 0x90]);
        }
        assert_eq!(ask(&mut server, 0, &many), [0x7f, 0x22, 0x14]);
    }

    #[test]
    fn writing_needs_security_access() {
        let mut server = server();
        assert_eq!(ask(&mut server, 0, &[0x2e, 0xf1, 0x8c, b'A']), [0x7f, 0x2e, 0x33]);
        unlock(&mut server, 0);
        assert_eq!(ask(&mut server, 0, &[0x2e, 0xf1, 0x8c, b'A', b'B']), [0x6e, 0xf1, 0x8c]);
        assert_eq!(&ask(&mut server, 0, &[0x22, 0xf1, 0x8c])[3..], b"AB");
        assert_eq!(ask(&mut server, 0, &[0x2e, 0xf1, 0x8c]), [0x7f, 0x2e, 0x13]);
    }

    #[test]
    fn security_access_by_seed_and_key_with_attempts_and_a_delay() {
        let mut server = server();
        // Not in the default session.
        assert_eq!(ask(&mut server, 0, &[0x27, 0x01]), [0x7f, 0x27, 0x7f]);
        ask(&mut server, 0, &[0x10, 0x03]);
        // A key with no seed asked for.
        assert_eq!(ask(&mut server, 0, &[0x27, 0x02, 0, 0, 0, 0]), [0x7f, 0x27, 0x24]);
        for attempt in 1..=MAX_ATTEMPTS {
            let seed = ask(&mut server, 0, &[0x27, 0x01]);
            assert_eq!(seed.len(), 6);
            let expected = if attempt == MAX_ATTEMPTS { 0x36 } else { 0x35 };
            assert_eq!(ask(&mut server, 0, &[0x27, 0x02, 1, 2, 3, 4]), [0x7f, 0x27, expected]);
        }
        // Now no seed for a while.
        assert_eq!(ask(&mut server, 100, &[0x27, 0x01]), [0x7f, 0x27, 0x37]);
        assert_eq!(ask(&mut server, 4000, &[0x27, 0x01]), [0x7f, 0x27, 0x37]);
        // Kept in the session meanwhile.
        assert_eq!(ask(&mut server, 8000, &[0x3e, 0x80]), []);
        let seed = ask(&mut server, ATTEMPT_DELAY_MS, &[0x27, 0x01]);
        assert_eq!(&seed[..2], &[0x67, 0x01]);
        // A key for another level's seed is out of sequence.
        assert_eq!(
            ask(&mut server, ATTEMPT_DELAY_MS, &[0x27, 0x04, 1, 2, 3, 4]),
            [0x7f, 0x27, 0x24]
        );
        let seed = ask(&mut server, ATTEMPT_DELAY_MS, &[0x27, 0x01]);
        let mut request = std::vec![0x27, 0x02];
        request.extend_from_slice(&XorAlgorithm::key_for(SECRET, 1, &seed[2..]));
        assert_eq!(ask(&mut server, ATTEMPT_DELAY_MS, &request), [0x67, 0x02]);
        assert_eq!(server.unlocked(), Some(1));
        // Unlocked, the seed's zeros, and a key can't be sent twice for one seed.
        assert_eq!(
            ask(&mut server, ATTEMPT_DELAY_MS, &[0x27, 0x01]),
            [0x67, 0x01, 0, 0, 0, 0]
        );
        assert_eq!(ask(&mut server, ATTEMPT_DELAY_MS, &request), [0x7f, 0x27, 0x24]);
        // A seed is new each time.
        let one = ask(&mut server, ATTEMPT_DELAY_MS, &[0x27, 0x03]);
        let two = ask(&mut server, ATTEMPT_DELAY_MS, &[0x27, 0x03]);
        assert_ne!(one, two);
        // Changing session locks it.
        ask(&mut server, ATTEMPT_DELAY_MS, &[0x10, 0x02]);
        assert_eq!(server.unlocked(), None);
    }

    #[test]
    fn a_routine_that_takes_a_while_says_so_until_it_is_done() {
        let mut server = server();
        let mut out = [0; 64];
        assert_eq!(ask(&mut server, 0, &[0x31, 0x01, 0xff, 0x00]), [0x7f, 0x31, 0x7f]);
        ask(&mut server, 0, &[0x10, 0x03]);
        assert_eq!(ask(&mut server, 0, &[0x31, 0x01, 0xff, 0x00]), [0x7f, 0x31, 0x78]);
        assert!(server.is_pending());
        // While it's going, anything else is refused as busy.
        assert_eq!(ask(&mut server, 1, &[0x22, 0xf1, 0x90]), [0x7f, 0x22, 0x21]);
        // A poll that finds it still going says nothing until P2* is half up.
        assert_eq!(server.poll(1, &mut out), Reply::None);
        let Reply::Send(length) = server.poll(2, &mut out) else {
            panic!("it's done by the third look");
        };
        assert_eq!(&out[..length], &[0x71, 0x01, 0xff, 0x00, 0x00]);
        assert!(!server.is_pending());
        assert_eq!(ask(&mut server, 3, &[0x31, 0x04, 0xff, 0x00]), [0x7f, 0x31, 0x12]);
        assert_eq!(ask(&mut server, 3, &[0x31, 0x02, 0xff, 0x00]), [0x7f, 0x31, 0x31]);
    }

    #[test]
    fn response_pending_is_said_again_well_before_p2_star_runs_out() {
        let mut server = server();
        let mut out = [0; 64];
        ask(&mut server, 0, &[0x10, 0x03]);
        // A look a millisecond, for 20 seconds.
        server.app().routine_needs = Some(20_000);
        let mut said = std::vec![0];
        assert_eq!(ask(&mut server, 0, &[0x31, 0x01, 0xff, 0x00]), [0x7f, 0x31, 0x78]);
        for now in 1..19_990 {
            if let Reply::Send(length) = server.poll(now, &mut out) {
                if out[..length] == [0x7f, 0x31, 0x78] {
                    said.push(now);
                }
            }
        }
        assert!(said.len() > 5);
        for pair in said.windows(2) {
            assert!(pair[1] - pair[0] < u64::from(Timing::DEFAULT.p2_star_ms), "{pair:?}");
        }
    }

    #[test]
    fn a_reset_is_answered_and_then_done() {
        let mut server = server();
        let mut out = [0; 64];
        assert_eq!(server.request(0, &[0x11, 0x01], &mut out), Reply::SendThenReset(2, 1));
        assert_eq!(&out[..2], &[0x51, 0x01]);
        assert_eq!(server.request(0, &[0x11, 0x83], &mut out), Reply::SendThenReset(0, 3));
        assert_eq!(ask(&mut server, 0, &[0x11, 0x09]), [0x7f, 0x11, 0x12]);
    }

    #[test]
    fn what_is_not_a_service_is_said_to_be_not_supported() {
        let mut server = server();
        assert_eq!(ask(&mut server, 0, &[0x85, 0x01]), [0x7f, 0x85, 0x11]);
        assert_eq!(ask(&mut server, 0, &[]), []);
        assert_eq!(ask(&mut server, 0, &[0u8; 67]), [0x7f, 0x00, 0x13]);
    }

    /// Unlocked in the programming session, and a download asked for and going.
    fn downloading(server: &mut TestServer, size: u32) -> usize {
        unlock(server, 0);
        ask(server, 0, &[0x10, 0x02]);
        // That locked it again.
        let mut request = [0; 16];
        let length = request::request_download(&mut request, 0x1000, size);
        assert_eq!(ask(server, 0, &request[..length]), [0x7f, 0x34, 0x33]);
        let seed = ask(server, 0, &[0x27, 0x01]);
        let mut unlock = std::vec![0x27, 0x02];
        unlock.extend_from_slice(&XorAlgorithm::key_for(SECRET, 1, &seed[2..]));
        assert_eq!(ask(server, 0, &unlock), [0x67, 0x02]);
        // Erasing takes a second look.
        assert_eq!(ask(server, 0, &request[..length]), [0x7f, 0x34, 0x78]);
        let mut out = [0; 64];
        let Reply::Send(length) = server.poll(1, &mut out) else {
            panic!("erased by the second look");
        };
        assert_eq!(&out[..2], &[0x74, 0x20]);
        max_block_length(&out[1..length]).unwrap()
    }

    #[test]
    fn a_download_goes_in_blocks_in_order_and_is_all_there_at_the_end() {
        let mut server = server();
        let image: Vec<u8> = (0..1000u32).map(|at| (at * 7 + 3) as u8).collect();
        let block = downloading(&mut server, image.len() as u32);
        assert_eq!(block, 66);
        // The wrong counter, and a block before any.
        assert_eq!(ask(&mut server, 2, &[0x36, 0x02, 1]), [0x7f, 0x36, 0x73]);
        assert_eq!(ask(&mut server, 2, &[0x36, 0x00, 1]), [0x7f, 0x36, 0x73]);
        // Not finished yet.
        assert_eq!(ask(&mut server, 2, &[0x37]), [0x7f, 0x37, 0x24]);
        let mut counter = 1u8;
        let mut request = [0; 66];
        for (index, chunk) in image.chunks(block - 2).enumerate() {
            let length = request::transfer_data(&mut request, counter, chunk);
            assert_eq!(ask(&mut server, 3, &request[..length]), [0x76, counter]);
            if index == 3 {
                // The same block again, as when an answer went missing, is answered and not written twice.
                assert_eq!(ask(&mut server, 3, &request[..length]), [0x76, counter]);
            }
            counter = counter.wrapping_add(1);
        }
        // Past the size asked for.
        let length = request::transfer_data(&mut request, counter, &[1]);
        assert_eq!(ask(&mut server, 4, &request[..length]), [0x7f, 0x36, 0x71]);
        assert_eq!(ask(&mut server, 4, &[0x37]), [0x77]);
        assert!(server.app().finished);
        assert_eq!(server.app().memory, image);
        // And it's over.
        assert_eq!(ask(&mut server, 4, &[0x37]), [0x7f, 0x37, 0x24]);
        assert_eq!(ask(&mut server, 4, &[0x36, 0x01, 1]), [0x7f, 0x36, 0x24]);
    }

    #[test]
    fn the_block_counter_goes_round_past_255_to_0() {
        let mut server = server();
        let image = std::vec![0x5a; 300];
        downloading(&mut server, image.len() as u32);
        let mut counter = 1u8;
        for chunk in image.chunks(1) {
            let mut request = [0; 4];
            let length = request::transfer_data(&mut request, counter, chunk);
            assert_eq!(ask(&mut server, 2, &request[..length]), [0x76, counter]);
            counter = counter.wrapping_add(1);
        }
        assert_eq!(counter, 45);
        assert_eq!(ask(&mut server, 2, &[0x37]), [0x77]);
        assert_eq!(server.app().memory, image);
    }

    #[test]
    fn a_download_is_refused_where_it_cannot_be() {
        let mut server = server();
        // Not in the programming session.
        assert_eq!(
            ask(&mut server, 0, &[0x34, 0x00, 0x44, 0, 0, 0x10, 0, 0, 0, 0, 1]),
            [0x7f, 0x34, 0x7f]
        );
        downloading(&mut server, 10);
        let refused = |server: &mut TestServer, request: &[u8]| ask(server, 5, request)[2];
        // Another while one's going.
        assert_eq!(
            refused(&mut server, &[0x34, 0x00, 0x44, 0, 0, 0x10, 0, 0, 0, 0, 1]),
            0x22
        );
        let mut server = self::server();
        downloading(&mut server, 10);
        server.download = None;
        // Compressed, lengths of nothing or too much, cut short, and somewhere the ECU has nothing.
        assert_eq!(
            refused(&mut server, &[0x34, 0x11, 0x44, 0, 0, 0x10, 0, 0, 0, 0, 1]),
            0x31
        );
        assert_eq!(refused(&mut server, &[0x34, 0x00, 0x04, 0, 0, 0x10, 0]), 0x31);
        assert_eq!(
            refused(&mut server, &[0x34, 0x00, 0x54, 0, 0, 0x10, 0, 0, 0, 0, 0, 1]),
            0x31
        );
        assert_eq!(refused(&mut server, &[0x34, 0x00, 0x44, 0, 0, 0x10]), 0x13);
        assert_eq!(
            refused(&mut server, &[0x34, 0x00, 0x44, 0, 0, 0x20, 0, 0, 0, 0, 1]),
            0x31
        );
        assert_eq!(
            refused(&mut server, &[0x34, 0x00, 0x44, 0, 0, 0x10, 0, 0, 0, 0, 0]),
            0x31
        );
        // Leaving the session ends it.
        let mut server = self::server();
        downloading(&mut server, 10);
        ask(&mut server, 6, &[0x10, 0x01]);
        assert_eq!(ask(&mut server, 6, &[0x36, 0x01, 1]), [0x7f, 0x36, 0x24]);
    }

    #[test]
    fn responses_are_read_as_the_standard_has_them() {
        assert_eq!(
            parse_response(0x22, &[0x62, 0xf1, 0x90, 1]),
            Ok(Response::Positive(&[0xf1, 0x90, 1]))
        );
        assert_eq!(
            parse_response(0x22, &[0x7f, 0x22, 0x31]),
            Ok(Response::Negative(Nrc::RequestOutOfRange))
        );
        assert_eq!(parse_response(0x31, &[0x7f, 0x31, 0x78]), Ok(Response::Pending));
        assert_eq!(
            parse_response(0x22, &[0x7f, 0x2e, 0x31]),
            Err(ResponseError::Unexpected)
        );
        assert_eq!(parse_response(0x22, &[0x6e]), Err(ResponseError::Unexpected));
        assert_eq!(parse_response(0x22, &[0x7f, 0x22]), Err(ResponseError::Malformed));
        assert_eq!(parse_response(0x22, &[]), Err(ResponseError::Malformed));
        for code in 0..=255u8 {
            assert_eq!(Nrc::from_code(code).code(), code);
        }
        assert_eq!(max_block_length(&[0x20, 0x01, 0x02]), Some(0x102));
        assert_eq!(max_block_length(&[0x00]), None);
        assert_eq!(max_block_length(&[0x30, 1]), None);
    }

    #[test]
    fn nonsense_requests_are_answered_and_never_a_panic() {
        let mut rng = crate::testutil::Rng::new(91);
        let mut server = server();
        let mut out = [0; 128];
        let services = [0x10, 0x11, 0x22, 0x27, 0x2e, 0x31, 0x34, 0x36, 0x37, 0x3e, 0x99];
        for now in 0..50_000u64 {
            let mut request = [0; 66];
            let length = rng.below(67) as usize;
            for byte in &mut request[..length] {
                *byte = rng.next() as u8;
            }
            if length > 0 {
                request[0] = services[rng.below(services.len() as u64) as usize];
            }
            match server.request(now, &request[..length], &mut out) {
                Reply::Send(length) | Reply::SendThenReset(length, _) => assert!(length <= out.len()),
                Reply::None => {}
            }
            let _ = server.poll(now, &mut out);
        }
    }
}
