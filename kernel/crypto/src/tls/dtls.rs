//! DTLS 1.2 (RFC 6347), client and server, on TLS 1.2's handshake (`v12`), with nothing to do with sockets:
//! datagrams from the network go in, datagrams for it come out, and the caller keeps the time. What DTLS
//! adds to TLS is here:
//!
//! - Records with an epoch and a 48-bit sequence number each, which go in the AEAD's additional data, and
//!   a window of the last 64 sequence numbers of each epoch: a record seen before, or older than that, is
//!   dropped before it's opened, and marked as seen only once it's opened. A record that doesn't open is
//!   dropped without a word, as RFC 6347 §4.1.2.7 says, so that no one can end a connection by sending
//!   garbage at it; so is one of an epoch this end isn't reading.
//! - HelloVerifyRequest's cookie, which a server checks before it keeps anything at all: `check_hello`
//!   needs only a secret, the peer's address and the datagram, and either says the cookie's good or
//!   writes the request for one. The cookie is an HMAC of the address and the whole ClientHello but it.
//! - Handshake messages in fragments, put back together in any order, of the message expected next;
//!   anything later is dropped, to come again.
//! - Flights: what each end sends between hearing from the other is kept, and sent again if nothing comes
//!   back within the timeout, which starts at Zephyr's `TLS_DTLS_HANDSHAKE_TIMEOUT_MIN` and doubles each
//!   time, the handshake failing when it would pass `TLS_DTLS_HANDSHAKE_TIMEOUT_MAX`. A message of the
//!   peer's last flight coming again means it lost this end's, which is then sent again at once. The last
//!   flight of all, the server's Finished, waits for nothing and is kept to be sent again that way.
//!
//! Nothing that comes before the peer's Finished has been checked is ever taken as application data: it's
//! dropped. No renegotiation, no resumption, no connection IDs.

use super::codec::{Decode, Full, Reader, Writer};
use super::v12::record::Protection;
use super::v12::{self, Flight};
use super::{
    Alert, CLIENT_HELLO, CONTENT_ALERT, CONTENT_APPLICATION_DATA, CONTENT_CHANGE_CIPHER_SPEC, CONTENT_HANDSHAKE,
    CipherSuite, ClientConfig, DTLS12, MAX_FRAGMENT, ServerConfig, TlsError, Transcript,
};
use crate::hmac::HmacSha256;

/// A record's header: type, version, epoch, sequence number and length.
pub const RECORD_HEADER: usize = 13;
/// A handshake message's: type, length, message_seq, fragment_offset and fragment_length.
pub const HANDSHAKE_HEADER: usize = 12;
/// The length of the cookies `check_hello` makes.
pub const COOKIE_LEN: usize = 32;
/// The highest message_seq a ClientHello `check_hello` answers may have.
pub const MAX_HELLO_SEQ: u16 = 16;
/// One past the last of a record's 48-bit sequence numbers.
const MAX_SEQUENCE: u64 = 1 << 48;

/// How a connection waits and how big what it sends may be.
#[derive(Clone, Copy, Debug)]
pub struct DtlsConfig {
    /// Zephyr's `TLS_DTLS_HANDSHAKE_TIMEOUT_MIN`: how long to wait for the peer's flight before sending
    /// this end's again, the first time.
    pub handshake_timeout_min_ms: u32,
    /// `TLS_DTLS_HANDSHAKE_TIMEOUT_MAX`: the handshake fails rather than wait longer than this.
    pub handshake_timeout_max_ms: u32,
    /// The most a datagram may hold, headers of records included: what's below the path's MTU.
    pub max_datagram: usize,
}

impl DtlsConfig {
    /// mbedTLS's timeouts, which are Zephyr's defaults, and Zephyr's `NET_SOCKETS_DTLS_MAX_FRAGMENT_LENGTH`.
    pub const DEFAULT: Self = Self {
        handshake_timeout_min_ms: 1000,
        handshake_timeout_max_ms: 60_000,
        max_datagram: 1024,
    };
}

impl Default for DtlsConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The memory a connection works in.
pub struct DtlsBuffers<B> {
    /// A handshake message being put back together: the longest the peer sends, its chain, and 12 bytes.
    pub hs: B,
    /// This end's last flight, its certificate chain and all, to send again.
    pub flight: B,
    /// Datagrams waiting to go: a whole flight's, in fragments, with their headers.
    pub tx: B,
    /// Application data that's come, a record at a time.
    pub app: B,
}

/// The last 64 sequence numbers of an epoch, by which a record that comes again is known.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Window {
    /// One past the highest sequence number seen, or nothing yet.
    top: u64,
    /// Bit `n` for whether `top - 1 - n` has been.
    seen: u64,
}

impl Window {
    /// Whether a record of `sequence` might be taken: newer than any, or in the window and not yet seen.
    pub(crate) fn fresh(&self, sequence: u64) -> bool {
        if sequence >= self.top {
            return true;
        }
        let back = self.top - 1 - sequence;
        back < 64 && self.seen & (1 << back) == 0
    }

    /// That a record of `sequence` has been taken, once it's opened.
    pub(crate) fn mark(&mut self, sequence: u64) {
        if sequence >= self.top {
            let shift = sequence + 1 - self.top;
            self.seen = if shift >= 64 { 0 } else { self.seen << shift };
            self.seen |= 1;
            self.top = sequence + 1;
        } else {
            self.seen |= 1 << (self.top - 1 - sequence);
        }
    }
}

/// What `check_hello` made of a datagram.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hello {
    /// A ClientHello with a good cookie: a connection may start with it, its handshake messages numbered
    /// from `message_seq`, and its records from `record_seq`, the hello's, as the request's was.
    Verified { message_seq: u16, record_seq: u64 },
    /// Anything else that's a ClientHello: a HelloVerifyRequest of this many bytes is in `out`, for the peer.
    Answer(usize),
    /// Not a ClientHello, or not one this could answer: nothing to do.
    Ignore,
}

/// What a cookie is for `peer` and a ClientHello's body, `before` and `after` its cookie.
fn cookie(secret: &[u8; 32], peer: &[u8], before: &[u8], after: &[u8]) -> [u8; COOKIE_LEN] {
    let mut mac = HmacSha256::new(secret);
    mac.update(&(peer.len() as u16).to_be_bytes());
    mac.update(peer);
    mac.update(before);
    mac.update(after);
    mac.finish()
}

fn u24(bytes: &[u8]) -> usize {
    usize::from(bytes[0]) << 16 | usize::from(bytes[1]) << 8 | usize::from(bytes[2])
}

/// A server's check of a datagram from `peer` (its address and port, in any form, as long as it's always
/// the same for a peer) before anything is kept: RFC 6347 §4.2.1's stateless cookie exchange.
pub fn check_hello(secret: &[u8; 32], peer: &[u8], datagram: &[u8], out: &mut [u8]) -> Hello {
    let Some(header) = datagram.get(..RECORD_HEADER) else {
        return Hello::Ignore;
    };
    let length = usize::from(u16::from_be_bytes([header[11], header[12]]));
    // A handshake record of epoch 0 in DTLS's versions, holding one whole ClientHello.
    if header[0] != CONTENT_HANDSHAKE || header[1] != 0xfe || header[3..5] != [0, 0] {
        return Hello::Ignore;
    }
    let Some(record) = datagram.get(RECORD_HEADER..RECORD_HEADER + length) else {
        return Hello::Ignore;
    };
    let Some(message) = record.get(..HANDSHAKE_HEADER) else {
        return Hello::Ignore;
    };
    let message_length = u24(&message[1..4]);
    let message_seq = u16::from_be_bytes([message[4], message[5]]);
    if message[0] != CLIENT_HELLO || u24(&message[6..9]) != 0 || u24(&message[9..12]) != message_length {
        return Hello::Ignore;
    }
    // A client's first hello is 0 and the one with the cookie 1: anything much past that is no real
    // client's, and would have the server's numbers start near where they wrap.
    if message_seq > MAX_HELLO_SEQ {
        return Hello::Ignore;
    }
    let mut record_seq = [0u8; 8];
    record_seq[2..].copy_from_slice(&header[5..11]);
    let record_seq = u64::from_be_bytes(record_seq);
    // The server's records go on from the hello's, which has to leave room for them.
    if record_seq.checked_add(1).is_none_or(|next| next >= MAX_SEQUENCE) {
        return Hello::Ignore;
    }
    let Some(body) = record.get(HANDSHAKE_HEADER..HANDSHAKE_HEADER + message_length) else {
        return Hello::Ignore;
    };
    let mut reader = Reader::new(body);
    let parsed = (|| {
        let _version = reader.u16()?;
        let _random: [u8; 32] = reader.array()?;
        let _session = reader.vec8()?;
        let start = body.len() - reader.remaining();
        let given = reader.vec8()?;
        Ok::<_, Decode>((start, given))
    })();
    let Ok((start, given)) = parsed else {
        return Hello::Ignore;
    };
    let end = start + 1 + given.len();
    let want = cookie(secret, peer, &body[..start], &body[end..]);
    if crate::ct::eq(given, &want) {
        return Hello::Verified {
            message_seq,
            record_seq,
        };
    }
    // The request: DTLS 1.0's version, as RFC 6347 §4.2.1 says, and the ClientHello's record sequence
    // number and message_seq, so that answers to a hello sent twice can't be told apart.
    let total = RECORD_HEADER + HANDSHAKE_HEADER + 3 + COOKIE_LEN;
    let Some(out) = out.get_mut(..total) else {
        return Hello::Ignore;
    };
    out[..RECORD_HEADER].copy_from_slice(header);
    out[1..3].copy_from_slice(&[0xfe, 0xff]);
    out[11..13].copy_from_slice(&((total - RECORD_HEADER) as u16).to_be_bytes());
    let body_length = (3 + COOKIE_LEN) as u32;
    let message = &mut out[RECORD_HEADER..];
    message[0] = v12::HELLO_VERIFY_REQUEST;
    message[1..4].copy_from_slice(&body_length.to_be_bytes()[1..]);
    message[4..6].copy_from_slice(&message_seq.to_be_bytes());
    message[6..9].fill(0);
    message[9..12].copy_from_slice(&body_length.to_be_bytes()[1..]);
    message[12..14].copy_from_slice(&[0xfe, 0xff]);
    message[14] = COOKIE_LEN as u8;
    message[15..15 + COOKIE_LEN].copy_from_slice(&want);
    Hello::Answer(total)
}

/// Datagrams going out, each with its length before it, and the one being filled with records.
struct Out<B> {
    buffer: B,
    length: usize,
    /// Where the datagram being filled starts, at its length.
    open: Option<usize>,
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> Out<B> {
    /// One record, in the datagram being filled if it fits there and in a new one if not, its plaintext
    /// written by `body`, sealed with `keys` if there are any.
    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        max_datagram: usize,
        epoch: u16,
        sequence: u64,
        keys: Option<&Protection>,
        content: u8,
        plain: usize,
        body: impl FnOnce(&mut [u8]),
    ) -> Result<(), TlsError> {
        let (explicit, overhead) = keys.map_or((0, 0), |keys| (keys.bulk().explicit_len(), keys.bulk().overhead()));
        let size = RECORD_HEADER + overhead + plain;
        if size > max_datagram || sequence >= MAX_SEQUENCE {
            return Err(TlsError::TooBig);
        }
        let (start, new) = match self.open {
            Some(start) if self.length - start - 2 + size <= max_datagram => (start, false),
            _ => (self.length, true),
        };
        let at = if new { start + 2 } else { self.length };
        let end = at + size;
        let buffer = self.buffer.as_mut();
        if end > buffer.len() {
            return Err(TlsError::TooBig);
        }
        self.open = Some(start);
        buffer[at] = content;
        buffer[at + 1..at + 3].copy_from_slice(&DTLS12.to_be_bytes());
        buffer[at + 3..at + 5].copy_from_slice(&epoch.to_be_bytes());
        buffer[at + 5..at + 11].copy_from_slice(&sequence.to_be_bytes()[2..]);
        buffer[at + 11..at + 13].copy_from_slice(&((overhead + plain) as u16).to_be_bytes());
        let plain_at = at + RECORD_HEADER + explicit;
        body(&mut buffer[plain_at..plain_at + plain]);
        if let Some(keys) = keys {
            let full = u64::from(epoch) << 48 | sequence;
            keys.seal(full, content, DTLS12, &mut buffer[at + RECORD_HEADER..end], plain);
        }
        self.length = end;
        buffer[start..start + 2].copy_from_slice(&((end - start - 2) as u16).to_be_bytes());
        Ok(())
    }

    /// The datagram being filled is done: the next record starts another.
    fn close(&mut self) {
        self.open = None;
    }
}

/// This end's side of the records: what's sent, in which epoch, with what sequence numbers.
struct Sender<B> {
    max_datagram: usize,
    epoch: u16,
    /// The next sequence number of epochs 0 and 1.
    sequence: [u64; 2],
    keys: Option<Protection>,
    next_message_seq: u16,
    /// Entries of this end's last flight: the epoch it goes in, its content type, its length, then a
    /// handshake message with its header, or ChangeCipherSpec's byte.
    flight: B,
    flight_length: usize,
    /// Whether messages have been added since it was last sent.
    flight_new: bool,
    /// Whether the peer has been heard from since, so that the next message starts a new flight.
    flight_answered: bool,
    out: Out<B>,
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> Sender<B> {
    fn new(config: &DtlsConfig, flight: B, tx: B) -> Self {
        Self {
            max_datagram: config.max_datagram,
            epoch: 0,
            sequence: [0; 2],
            keys: None,
            next_message_seq: 0,
            flight,
            flight_length: 0,
            flight_new: false,
            flight_answered: false,
            out: Out {
                buffer: tx,
                length: 0,
                open: None,
            },
        }
    }

    /// One record of `content` now, in the current epoch, in a datagram of its own.
    fn now(&mut self, content: u8, body: &[u8]) -> Result<(), TlsError> {
        let epoch = self.epoch;
        let slot = usize::from(epoch.min(1));
        let sequence = self.sequence[slot];
        self.out.close();
        self.out.record(
            self.max_datagram,
            epoch,
            sequence,
            if epoch > 0 { self.keys.as_ref() } else { None },
            content,
            body.len(),
            |out| out.copy_from_slice(body),
        )?;
        self.out.close();
        self.sequence[slot] += 1;
        Ok(())
    }

    /// Starts a new flight if the peer's been heard from since the last.
    fn entry(&mut self) {
        if self.flight_answered {
            self.flight_length = 0;
            self.flight_answered = false;
        }
    }

    /// The whole of the last flight, as datagrams, its messages in fragments that fit.
    fn send_flight(&mut self) -> Result<(), TlsError> {
        self.out.close();
        let flight = self.flight.as_ref();
        let mut at = 0;
        while at < self.flight_length {
            let entry = &flight[at..at + 4];
            let (epoch, content) = (u16::from(entry[0]), entry[1]);
            let length = usize::from(u16::from_be_bytes([entry[2], entry[3]]));
            let data = &flight[at + 4..at + 4 + length];
            at += 4 + length;
            let slot = usize::from(epoch.min(1));
            let keys = if epoch > 0 { self.keys.as_ref() } else { None };
            if content == CONTENT_CHANGE_CIPHER_SPEC {
                self.out
                    .record(self.max_datagram, epoch, self.sequence[slot], keys, content, 1, |out| {
                        out[0] = 1
                    })?;
                self.sequence[slot] += 1;
                continue;
            }
            let total = length - HANDSHAKE_HEADER;
            let overhead = keys.map_or(0, |keys| keys.bulk().overhead());
            let room = self
                .max_datagram
                .saturating_sub(RECORD_HEADER + overhead + HANDSHAKE_HEADER);
            if room == 0 {
                return Err(TlsError::TooBig);
            }
            let mut offset = 0;
            loop {
                let piece = room.min(total - offset);
                // A fragment that won't fit in what's left of this datagram starts the next, whole.
                if let Some(start) = self.out.open
                    && self.out.length - start - 2 + RECORD_HEADER + overhead + HANDSHAKE_HEADER + piece
                        > self.max_datagram
                {
                    self.out.close();
                }
                let fragment = &data[HANDSHAKE_HEADER + offset..HANDSHAKE_HEADER + offset + piece];
                self.out.record(
                    self.max_datagram,
                    epoch,
                    self.sequence[slot],
                    keys,
                    CONTENT_HANDSHAKE,
                    HANDSHAKE_HEADER + piece,
                    |out| {
                        out[..6].copy_from_slice(&data[..6]);
                        out[6..9].copy_from_slice(&(offset as u32).to_be_bytes()[1..]);
                        out[9..12].copy_from_slice(&(piece as u32).to_be_bytes()[1..]);
                        out[HANDSHAKE_HEADER..].copy_from_slice(fragment);
                    },
                )?;
                self.sequence[slot] += 1;
                offset += piece;
                if offset >= total {
                    break;
                }
            }
        }
        self.out.close();
        self.flight_new = false;
        Ok(())
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> Flight for Sender<B> {
    fn message(
        &mut self,
        transcript: &mut Transcript,
        kind: u8,
        body: impl FnOnce(&mut Writer) -> Result<(), Full>,
    ) -> Result<(), TlsError> {
        self.entry();
        let at = self.flight_length;
        let message = at + 4;
        let mut writer = Writer::new(self.flight.as_mut(), message + HANDSHAKE_HEADER);
        body(&mut writer)?;
        let end = writer.position();
        let length = end - message - HANDSHAKE_HEADER;
        if end - message > usize::from(u16::MAX) {
            return Err(TlsError::TooBig);
        }
        let flight = self.flight.as_mut();
        flight[at] = self.epoch as u8;
        flight[at + 1] = CONTENT_HANDSHAKE;
        flight[at + 2..at + 4].copy_from_slice(&((end - message) as u16).to_be_bytes());
        let header = &mut flight[message..message + HANDSHAKE_HEADER];
        header[0] = kind;
        header[1..4].copy_from_slice(&(length as u32).to_be_bytes()[1..]);
        header[4..6].copy_from_slice(&self.next_message_seq.to_be_bytes());
        header[6..9].fill(0);
        header[9..12].copy_from_slice(&(length as u32).to_be_bytes()[1..]);
        // As RFC 6347 §4.2.6 has it: each message whole, with its DTLS header, as if never in fragments.
        transcript.update(&flight[message..end]);
        self.next_message_seq += 1;
        self.flight_length = end;
        self.flight_new = true;
        Ok(())
    }

    fn change_cipher_spec(&mut self, keys: Protection) -> Result<(), TlsError> {
        self.entry();
        let at = self.flight_length;
        let flight = self.flight.as_mut();
        if at + 5 > flight.len() {
            return Err(TlsError::TooBig);
        }
        flight[at..at + 5].copy_from_slice(&[self.epoch as u8, CONTENT_CHANGE_CIPHER_SPEC, 0, 1, 1]);
        self.flight_length = at + 5;
        self.flight_new = true;
        self.epoch = 1;
        self.sequence[1] = 0;
        self.keys = Some(keys);
        Ok(())
    }

    fn warn(&mut self, alert: Alert) -> Result<(), TlsError> {
        self.now(CONTENT_ALERT, &[1, alert.code()])
    }
}

/// What came in the last datagram, as far as what's to be done about it.
#[derive(Default)]
struct Heard {
    /// A message of the peer's last flight, again: it's lost this end's.
    again: bool,
}

/// A DTLS connection, as either end. With `SERVER` false it can only be a client.
pub struct Dtls<'a, B, const SERVER: bool = true> {
    engine: v12::Handshake<'a>,
    sender: Sender<B>,
    config: DtlsConfig,
    read_epoch: u16,
    read_keys: Option<Protection>,
    /// Epoch 1's: epoch 0, in the clear, has none.
    window: Window,
    next_receive_seq: u16,
    /// The message being put back together: its header's first six bytes, as they'll be in the transcript,
    /// and which of its bytes have come, as up to `MAX_PIECES` ranges.
    hs: B,
    hs_seq: Option<u16>,
    pieces: [(u32, u32); MAX_PIECES],
    piece_count: usize,
    app: B,
    app_length: usize,
    timeout_ms: u32,
    deadline: Option<u64>,
    /// When the flight last went again because the peer's came again.
    resent_at: Option<u64>,
    /// The last alert that came in the clear, which ends nothing.
    heard_alert: Option<Alert>,
    closed: bool,
    peer_closed: bool,
    error: Option<TlsError>,
}

/// How many separate runs of a message's bytes can be held before more fragments are dropped.
const MAX_PIECES: usize = 8;

impl<'a, B: AsRef<[u8]> + AsMut<[u8]>> Dtls<'a, B, true> {
    /// A server, for a ClientHello `check_hello` has verified, which is then to be given to `receive`.
    /// `random` is as for a client.
    pub fn server(
        config: ServerConfig<'a>,
        dtls: DtlsConfig,
        random: [u8; 64],
        buffers: DtlsBuffers<B>,
        verified: Hello,
    ) -> Result<Self, TlsError> {
        let Hello::Verified {
            message_seq,
            record_seq,
        } = verified
        else {
            return Err(TlsError::Unsupported);
        };
        let (hello, ephemeral) = split(random);
        let mut sender = Sender::new(&dtls, buffers.flight, buffers.tx);
        sender.next_message_seq = message_seq;
        // On from the request's, which the client has seen and would take this record for again.
        sender.sequence[0] = record_seq
            .checked_add(1)
            .filter(|next| *next < MAX_SEQUENCE)
            .ok_or(TlsError::Unsupported)?;
        let engine = v12::Handshake::dtls_server(config, hello, ephemeral);
        let mut connection = Self::new(engine, sender, dtls, buffers.hs, buffers.app);
        connection.next_receive_seq = message_seq;
        Ok(connection)
    }
}

fn split(random: [u8; 64]) -> ([u8; 32], [u8; 32]) {
    let mut hello = [0; 32];
    let mut ephemeral = [0; 32];
    hello.copy_from_slice(&random[..32]);
    ephemeral.copy_from_slice(&random[32..]);
    (hello, ephemeral)
}

impl<'a, B: AsRef<[u8]> + AsMut<[u8]>, const SERVER: bool> Dtls<'a, B, SERVER> {
    fn new(engine: v12::Handshake<'a>, sender: Sender<B>, config: DtlsConfig, hs: B, app: B) -> Self {
        Self {
            engine,
            sender,
            config,
            read_epoch: 0,
            read_keys: None,
            window: Window::default(),
            next_receive_seq: 0,
            hs,
            hs_seq: None,
            pieces: [(0, 0); MAX_PIECES],
            piece_count: 0,
            app,
            app_length: 0,
            timeout_ms: config.handshake_timeout_min_ms,
            deadline: None,
            resent_at: None,
            heard_alert: None,
            closed: false,
            peer_closed: false,
            error: None,
        }
    }

    /// A client, its first ClientHello waiting to go, at `now` in milliseconds of any clock that only goes
    /// forward. `random` has to come from a CSPRNG: it's the hello's random and the ephemeral key.
    pub fn client(
        config: ClientConfig<'a>,
        dtls: DtlsConfig,
        random: [u8; 64],
        buffers: DtlsBuffers<B>,
        now: u64,
    ) -> Result<Self, TlsError> {
        let (hello, ephemeral) = split(random);
        if !config.offers_where(true, |_| true) {
            return Err(TlsError::Unsupported);
        }
        // The engine writes its hello into the flight as it's made, so it's made with a sender.
        let mut sender = Sender::new(&dtls, buffers.flight, buffers.tx);
        let engine = v12::Handshake::dtls_client(config, hello, ephemeral, &mut sender)?;
        let mut connection = Self::new(engine, sender, dtls, buffers.hs, buffers.app);
        connection.transmit(now)?;
        Ok(connection)
    }

    pub fn is_handshaking(&self) -> bool {
        self.error.is_none() && !self.engine.is_connected()
    }

    pub fn is_connected(&self) -> bool {
        self.error.is_none() && self.engine.is_connected()
    }

    /// Whether the peer has sent close_notify.
    pub fn is_peer_closed(&self) -> bool {
        self.peer_closed
    }

    pub fn error(&self) -> Option<TlsError> {
        self.error
    }

    /// The last alert that came in the clear, during the handshake: perhaps the peer's reason for not
    /// going on, perhaps anyone's. It ends nothing.
    pub fn heard_alert(&self) -> Option<Alert> {
        self.heard_alert
    }

    /// The suite agreed on, once the peer's said.
    pub fn suite(&self) -> Option<CipherSuite> {
        (self.engine.is_connected() || self.read_epoch > 0 || self.sender.epoch > 0).then(|| self.engine.suite())
    }

    /// When `on_timeout` is next wanted, in the same milliseconds as `now`: while there's a flight that
    /// hasn't been answered.
    pub fn deadline(&self) -> Option<u64> {
        self.deadline.filter(|_| self.error.is_none())
    }

    /// The next datagram to go, into `out`: how long it is, or nothing if there's none. One too big for
    /// `out` is dropped, as the network would.
    pub fn next_datagram(&mut self, out: &mut [u8]) -> Option<usize> {
        let out_buffer = &mut self.sender.out;
        if out_buffer.length == 0 {
            return None;
        }
        out_buffer.close();
        let buffer = out_buffer.buffer.as_mut();
        let length = usize::from(u16::from_be_bytes([buffer[0], buffer[1]]));
        let copied = out.len().min(length);
        out[..copied].copy_from_slice(&buffer[2..2 + copied]);
        buffer.copy_within(2 + length..out_buffer.length, 0);
        out_buffer.length -= 2 + length;
        (copied == length).then_some(length)
    }

    /// What's waiting to go, in datagrams and bytes.
    pub fn outgoing(&self) -> usize {
        self.sender.out.length
    }

    fn fail(&mut self, error: TlsError) -> TlsError {
        if let Some(first) = self.error {
            return first;
        }
        if let Some(alert) = super::alert_for(error)
            && !self.closed
        {
            let _ = self.sender.now(CONTENT_ALERT, &[2, alert.code()]);
        }
        self.closed = true;
        self.error = Some(error);
        self.deadline = None;
        self.app_length = 0;
        error
    }

    /// Sends the flight if there's anything new in it, and waits for an answer unless the handshake's
    /// over, as it is when this end's sent the last flight of all.
    fn transmit(&mut self, now: u64) -> Result<(), TlsError> {
        if !self.sender.flight_new {
            return Ok(());
        }
        self.sender.send_flight()?;
        self.timeout_ms = self.config.handshake_timeout_min_ms;
        self.deadline = (!self.engine.is_connected()).then(|| now + u64::from(self.timeout_ms));
        Ok(())
    }

    /// The deadline's passed: the flight goes again, and the next wait is twice as long, unless that's
    /// longer than the most, when the handshake has failed.
    pub fn on_timeout(&mut self, now: u64) -> Result<(), TlsError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        match self.deadline {
            Some(deadline) if now >= deadline => {}
            _ => return Ok(()),
        }
        let next = self.timeout_ms.saturating_mul(2);
        if next > self.config.handshake_timeout_max_ms {
            return Err(self.fail(TlsError::TimedOut));
        }
        self.timeout_ms = next;
        if let Err(error) = self.sender.send_flight() {
            return Err(self.fail(error));
        }
        self.deadline = Some(now + u64::from(next));
        Ok(())
    }

    /// A datagram from the peer, at `now`, opened in place.
    pub fn receive(&mut self, datagram: &mut [u8], now: u64) -> Result<(), TlsError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let mut heard = Heard::default();
        let result = self.records(datagram, &mut heard).and_then(|()| {
            if heard.again
                && self.sender.flight_length > 0
                && !self.sender.flight_new
                && !self.sender.flight_answered
                && self.resent_at.is_none_or(|at| now >= at + u64::from(self.timeout_ms))
            {
                // The peer's sending its last flight again: it never got this end's, which it hasn't
                // answered. (One it has answered, it can't be waiting for.) At most once a timer's
                // period, as RFC 6347 §4.2.4 asks, however many of the peer's messages come again.
                self.resent_at = Some(now);
                self.sender.send_flight()?;
            }
            self.transmit(now)
        });
        result.map_err(|error| self.fail(error))
    }

    fn records(&mut self, datagram: &mut [u8], heard: &mut Heard) -> Result<(), TlsError> {
        let mut at = 0;
        while at + RECORD_HEADER <= datagram.len() {
            let header: [u8; RECORD_HEADER] = datagram[at..at + RECORD_HEADER].try_into().expect("13 bytes");
            let length = usize::from(u16::from_be_bytes([header[11], header[12]]));
            let body = at + RECORD_HEADER..at + RECORD_HEADER + length;
            if body.end > datagram.len() {
                // What's left can't be a record: the rest of the datagram goes.
                break;
            }
            at = body.end;
            self.record(header, &mut datagram[body], heard)?;
            if self.error.is_some() || self.peer_closed {
                break;
            }
        }
        Ok(())
    }

    /// One record. What can't be authentic, or isn't wanted now, is dropped without a word.
    fn record(&mut self, header: [u8; RECORD_HEADER], body: &mut [u8], heard: &mut Heard) -> Result<(), TlsError> {
        let content = header[0];
        if header[1] != 0xfe {
            return Ok(());
        }
        let epoch = u16::from_be_bytes([header[3], header[4]]);
        let mut sequence = [0u8; 8];
        sequence[2..].copy_from_slice(&header[5..11]);
        let sequence = u64::from_be_bytes(sequence);
        if epoch != self.read_epoch {
            // The peer's last flight again, from before its ChangeCipherSpec: worth knowing, in the clear.
            if epoch == 0 && content == CONTENT_HANDSHAKE && body.len() >= HANDSHAKE_HEADER {
                let seq = u16::from_be_bytes([body[4], body[5]]);
                heard.again |= seq < self.next_receive_seq;
            }
            return Ok(());
        }
        // Epoch 0 is in the clear, so anyone can send a record of it with any number: it has no window, as
        // one would let them move it past the peer's, and nothing in it is taken but what the handshake
        // expects next. Only an epoch with keys has a window, marked once a record has opened.
        let authentic = epoch > 0;
        let plain = match &self.read_keys {
            Some(keys) if authentic => {
                let window = &mut self.window;
                if !window.fresh(sequence) {
                    return Ok(());
                }
                let full = u64::from(epoch) << 48 | sequence;
                // The version as the record says, which is authenticated with the rest.
                let version = u16::from_be_bytes([header[1], header[2]]);
                match keys.open(full, content, version, body) {
                    Ok(range) => {
                        // Only now is it known to be the peer's, and only now is its number taken.
                        window.mark(sequence);
                        range
                    }
                    Err(_) => return Ok(()),
                }
            }
            _ => 0..body.len(),
        };
        if plain.len() > MAX_FRAGMENT {
            return if authentic {
                Err(TlsError::Sent(Alert::RecordOverflow))
            } else {
                Ok(())
            };
        }
        let plain = &body[plain];
        match content {
            CONTENT_CHANGE_CIPHER_SPEC => {
                if plain == [1] && self.read_epoch == 0 && self.engine.wants_change_cipher_spec() {
                    self.read_keys = Some(self.engine.on_change_cipher_spec()?);
                    self.read_epoch = 1;
                    // Nothing of the clear epoch may become part of a message of the next.
                    self.hs_seq = None;
                    self.piece_count = 0;
                }
                Ok(())
            }
            CONTENT_ALERT => {
                let [level, code] = plain else {
                    return if authentic {
                        Err(TlsError::Sent(Alert::DecodeError))
                    } else {
                        Ok(())
                    };
                };
                // An alert in the clear might be anyone's, so it ends nothing: it's heard, and the handshake
                // goes on until it finishes or times out. The peer's own fatal alert before its keys is
                // only as good as its timeout, then, which is DTLS's price for not being ended by forgery.
                if !authentic {
                    self.heard_alert = Some(Alert::from_code(*code));
                    return Ok(());
                }
                match Alert::from_code(*code) {
                    Alert::CloseNotify => {
                        self.peer_closed = true;
                        Ok(())
                    }
                    _ if *level == 1 => Ok(()),
                    alert => Err(TlsError::Received(alert)),
                }
            }
            CONTENT_HANDSHAKE => {
                let mut rest = plain;
                while rest.len() >= HANDSHAKE_HEADER {
                    let (header, after) = rest.split_at(HANDSHAKE_HEADER);
                    let fragment_length = u24(&header[9..12]);
                    if after.len() < fragment_length {
                        return Ok(());
                    }
                    let (fragment, next) = after.split_at(fragment_length);
                    self.fragment(header.try_into().expect("12 bytes"), fragment, authentic, heard)?;
                    rest = next;
                }
                Ok(())
            }
            CONTENT_APPLICATION_DATA => {
                // Only once the peer's Finished has been checked, and anything before it is dropped.
                if !self.engine.is_connected() || epoch == 0 {
                    return Ok(());
                }
                let app = self.app.as_mut();
                if self.app_length + 2 + plain.len() > app.len() {
                    // No room: as if lost on the way, which the application has to allow for anyway.
                    return Ok(());
                }
                app[self.app_length..self.app_length + 2].copy_from_slice(&(plain.len() as u16).to_be_bytes());
                app[self.app_length + 2..self.app_length + 2 + plain.len()].copy_from_slice(plain);
                self.app_length += 2 + plain.len();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// A fragment of a handshake message.
    /// What's wrong with it ends the connection only if it came `authentic`, in an epoch with keys: in the
    /// clear, it could be anyone's, and is dropped.
    fn fragment(
        &mut self,
        header: [u8; HANDSHAKE_HEADER],
        fragment: &[u8],
        authentic: bool,
        heard: &mut Heard,
    ) -> Result<(), TlsError> {
        let refuse = |error| if authentic { Err(error) } else { Ok(()) };
        let kind = header[0];
        let length = u24(&header[1..4]);
        let seq = u16::from_be_bytes([header[4], header[5]]);
        let offset = u24(&header[6..9]);
        if offset + fragment.len() > length {
            return refuse(TlsError::Sent(Alert::DecodeError));
        }
        if seq < self.next_receive_seq {
            heard.again = true;
            return Ok(());
        }
        if seq > self.next_receive_seq {
            return Ok(());
        }
        // A HelloVerifyRequest is never in fragments, nor in the transcript.
        if kind == v12::HELLO_VERIFY_REQUEST && self.engine.is_client() {
            // Only where one's expected, whole, and well made; anything else is dropped.
            if authentic || !self.engine.wants_hello_verify_request() || offset != 0 || fragment.len() != length {
                return Ok(());
            }
            let mut reader = Reader::new(fragment);
            let cookie = (|| {
                let _version = reader.u16()?;
                let cookie = reader.vec8()?;
                reader.finish()?;
                Ok::<_, Decode>(cookie)
            })();
            let Ok(cookie) = cookie else {
                return Ok(());
            };
            if cookie.is_empty() || cookie.len() > v12::MAX_COOKIE {
                return Ok(());
            }
            self.sender.flight_answered = true;
            self.engine.hello_verify_request(cookie, &mut self.sender)?;
            self.next_receive_seq += 1;
            return Ok(());
        }
        // A ChangeCipherSpec is what's wanted, so a message in the clear now can only be someone else's;
        // and a new ClientHello to a server that's done is renegotiation, which DTLS drops, as mbedTLS does.
        if !authentic && self.engine.wants_change_cipher_spec()
            || SERVER && kind == super::CLIENT_HELLO && self.engine.is_connected()
        {
            return Ok(());
        }
        let hs = self.hs.as_mut();
        if HANDSHAKE_HEADER + length > hs.len() {
            return refuse(TlsError::TooBig);
        }
        if self.hs_seq == Some(seq) && hs[..6] != header[..6] {
            // The same message, said to be another kind or length: not one this can put together. In the
            // clear, either could be someone else's, so the newer starts the message again; with keys, it's
            // the peer's mistake.
            if authentic {
                return Err(TlsError::Sent(Alert::IllegalParameter));
            }
            self.hs_seq = None;
        }
        if self.hs_seq != Some(seq) {
            self.hs_seq = Some(seq);
            self.piece_count = 0;
            hs[..6].copy_from_slice(&header[..6]);
        }
        hs[HANDSHAKE_HEADER + offset..HANDSHAKE_HEADER + offset + fragment.len()].copy_from_slice(fragment);
        if !self.add_piece(offset as u32, (offset + fragment.len()) as u32) {
            return Ok(());
        }
        if !(self.piece_count == 1 && self.pieces[0] == (0, length as u32)) {
            return Ok(());
        }
        // Whole: in the transcript as if it had come in one piece.
        let hs = self.hs.as_mut();
        hs[6..9].fill(0);
        hs[9..12].copy_from_slice(&header[1..4]);
        self.hs_seq = None;
        self.piece_count = 0;
        self.next_receive_seq += 1;
        // The peer's moved on, so this end's last flight has been heard: its timer stops, and anything
        // sent now is a new flight.
        self.sender.flight_answered = true;
        self.deadline = None;
        let message = &self.hs.as_ref()[..HANDSHAKE_HEADER + length];
        self.engine
            .on_message::<SERVER>(kind, &message[HANDSHAKE_HEADER..], &[message], &mut self.sender)
    }

    /// Adds `start..end` to what's come of the message, merging runs: false if there's no room for
    /// another run, when the fragment is as good as lost.
    fn add_piece(&mut self, start: u32, end: u32) -> bool {
        let (mut start, mut end) = (start, end);
        let mut kept = 0;
        for index in 0..self.piece_count {
            let (a, b) = self.pieces[index];
            if b < start || a > end {
                self.pieces[kept] = (a, b);
                kept += 1;
            } else {
                start = start.min(a);
                end = end.max(b);
            }
        }
        if kept == MAX_PIECES {
            self.piece_count = kept;
            return false;
        }
        self.pieces[kept] = (start, end);
        self.piece_count = kept + 1;
        true
    }

    /// The next record of application data, as much as fits in `out`: how much that was, or nothing if
    /// none's come. What doesn't fit is lost, as with any datagram.
    pub fn read(&mut self, out: &mut [u8]) -> Result<Option<usize>, TlsError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if self.app_length == 0 {
            return Ok(None);
        }
        let app = self.app.as_mut();
        let length = usize::from(u16::from_be_bytes([app[0], app[1]]));
        let count = length.min(out.len());
        out[..count].copy_from_slice(&app[2..2 + count]);
        app.copy_within(2 + length..self.app_length, 0);
        self.app_length -= 2 + length;
        Ok(Some(count))
    }

    /// The most `write` takes at once: what fits in a datagram with the record's header and protection.
    pub fn max_write(&self) -> usize {
        let overhead = self.sender.keys.as_ref().map_or(0, |keys| keys.bulk().overhead());
        self.config
            .max_datagram
            .saturating_sub(RECORD_HEADER + overhead)
            .min(MAX_FRAGMENT)
    }

    /// `data` as a record of its own, in a datagram of its own.
    pub fn write(&mut self, data: &[u8]) -> Result<(), TlsError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if !self.engine.is_connected() || self.closed {
            return Err(TlsError::Closed);
        }
        if data.len() > self.max_write() {
            return Err(TlsError::TooBig);
        }
        self.sender.now(CONTENT_APPLICATION_DATA, data)
    }

    /// Sends close_notify.
    pub fn close(&mut self) {
        if !self.closed && self.error.is_none() {
            self.closed = true;
            let _ = self.sender.now(CONTENT_ALERT, &[1, Alert::CloseNotify.code()]);
        }
    }

    /// For tests of the other end: this end's Finished will be wrong.
    #[cfg(test)]
    pub(crate) fn break_finished(&mut self) {
        self.engine.wrong_finished = true;
    }
}

#[cfg(test)]
mod tests;
