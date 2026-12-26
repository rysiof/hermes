//! HTTP/2 (RFC 9113), either end of one connection, with nothing to do with sockets: bytes from the peer go in
//! by `receive`, what's for it comes out of `outgoing`, and the application hears of headers, data and resets
//! through a [`Handler`] and sends with `open`, `send_headers` and `send_data`.
//!
//! After Zephyr's `http_server_http2.c`, which is a server alone, without a dynamic HPACK table, and which
//! keeps no send windows; this is a client too, with both tables (`hpack`) and both directions' windows.
//!
//! - The preface, and SETTINGS both ways, acknowledged; SETTINGS_INITIAL_WINDOW_SIZE moves every open
//!   stream's send window by the difference (§6.9.2), SETTINGS_MAX_FRAME_SIZE how big DATA can be, and
//!   SETTINGS_HEADER_TABLE_SIZE the encoder's table.
//! - Streams: their states (§5.1), ids that only go up and are the right parity, SETTINGS_MAX_CONCURRENT_STREAMS
//!   both ways (a stream past this end's is refused by RST_STREAM REFUSED_STREAM).
//! - Flow control (§5.2, §6.9): a window each way for the connection and for each stream. DATA past what this
//!   end allowed is FLOW_CONTROL_ERROR, of the connection or the stream; a WINDOW_UPDATE of 0 is
//!   PROTOCOL_ERROR, and one past 2^31-1 FLOW_CONTROL_ERROR. What's received is given back by WINDOW_UPDATE
//!   once half the window's used, as the handler has had it by then; what's sent is held to the peer's.
//! - Header blocks over HEADERS and CONTINUATION, with nothing in between (§6.10), decoded by HPACK; a block
//!   that's malformed (§8.2: upper case, a pseudo-header after a field, a connection-specific field, a
//!   request without `:method` or `:path`, a response without `:status`) resets its stream.
//! - PING answered, PRIORITY read and ignored (as RFC 9113 deprecates it), PUSH_PROMISE refused, as push is
//!   turned off by this end's SETTINGS, unknown frames ignored.
//! - Errors of the connection end it with GOAWAY and its code; errors of a stream reset it.

mod frame;
#[cfg(test)]
mod tests;

pub use frame::{ErrorCode, FrameHeader, FrameType};
use frame::{FLAG_ACK, FLAG_END_HEADERS, FLAG_END_STREAM, FLAG_PADDED, FLAG_PRIORITY};

use super::hpack::{self, Decoder, Encoder, HpackError, Indexing};

/// What a client sends first (§3.4).
pub const PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
/// Every frame's header.
pub const FRAME_HEADER: usize = 9;
/// Where every window starts (§6.9.2), and the smallest SETTINGS_MAX_FRAME_SIZE there is (§6.5.2).
pub const DEFAULT_WINDOW: u32 = 65_535;
pub const MIN_MAX_FRAME_SIZE: u32 = 16_384;
/// The most a window may be (§6.9.1).
pub const MAX_WINDOW: i64 = (1 << 31) - 1;
/// The HPACK table each way: what HTTP/2 starts with.
pub const TABLE: usize = 4096;
/// Room kept in the output for what receiving a frame may make this end send.
const CONTROL_ROOM: usize = 64;

const SETTINGS_HEADER_TABLE_SIZE: u16 = 1;
const SETTINGS_ENABLE_PUSH: u16 = 2;
const SETTINGS_MAX_CONCURRENT_STREAMS: u16 = 3;
const SETTINGS_INITIAL_WINDOW_SIZE: u16 = 4;
const SETTINGS_MAX_FRAME_SIZE: u16 = 5;
const SETTINGS_MAX_HEADER_LIST_SIZE: u16 = 6;

/// Why the connection's over, or why something can't be done now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Http2Error {
    /// The peer did something wrong, and was sent GOAWAY with this.
    Sent(ErrorCode),
    /// The peer sent GOAWAY with this, which wasn't NO_ERROR.
    Received(ErrorCode),
    /// The output's too full: send what's in `outgoing` first.
    Busy,
    /// No such stream, or not one this end can send on now.
    Stream,
    /// No more streams now: the peer's SETTINGS_MAX_CONCURRENT_STREAMS, or this end's slots.
    NoStream,
    /// Headers that don't fit in a block.
    TooBig,
    /// The connection's going away and takes no new streams.
    GoingAway,
}

/// A stream's state (§5.1), as far as this end goes: reserved ones never happen, as push is off.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StreamState {
    Idle,
    Open,
    /// This end's sent END_STREAM.
    HalfClosedLocal,
    /// The peer's sent END_STREAM.
    HalfClosedRemote,
    Closed,
}

/// What the application hears of.
pub trait Handler {
    /// A field of a header block, in order. If the block turns out malformed, `reset` follows `headers`.
    fn field(&mut self, stream: u32, name: &[u8], value: &[u8]);
    /// The end of a header block: a request's or response's head, or trailers if there's been one.
    fn headers(&mut self, stream: u32, end_stream: bool);
    /// Data on a stream, given back to the peer's window once handed over.
    fn data(&mut self, stream: u32, data: &[u8], end_stream: bool);
    /// A stream's been reset, by the peer or by this end for something wrong with it.
    fn reset(&mut self, stream: u32, code: ErrorCode);
    /// The peer's going away: streams past `last_stream` weren't, and won't be, processed.
    fn goaway(&mut self, _last_stream: u32, _code: ErrorCode) {}
}

/// A side's SETTINGS (§6.5.2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Settings {
    pub header_table_size: u32,
    pub enable_push: bool,
    pub max_concurrent_streams: u32,
    pub initial_window_size: u32,
    pub max_frame_size: u32,
    pub max_header_list_size: u32,
}

impl Settings {
    /// What a peer's are until it says otherwise.
    pub const DEFAULT: Self = Self {
        header_table_size: 4096,
        enable_push: true,
        max_concurrent_streams: u32::MAX,
        initial_window_size: DEFAULT_WINDOW,
        max_frame_size: MIN_MAX_FRAME_SIZE,
        max_header_list_size: u32::MAX,
    };
}

#[derive(Clone, Copy)]
struct Stream {
    id: u32,
    state: StreamState,
    /// What the peer may still send, and what's been received since the last WINDOW_UPDATE.
    receive_window: i64,
    unacknowledged: u32,
    /// What this end may still send, which SETTINGS can make negative.
    send_window: i64,
    /// Whether a header block's come yet, so the next is trailers.
    had_headers: bool,
}

const NO_STREAM: Stream = Stream {
    id: 0,
    state: StreamState::Idle,
    receive_window: 0,
    unacknowledged: 0,
    send_window: 0,
    had_headers: false,
};

/// The buffers a connection works in: the output, a header block as it comes in pieces, and a field decoded.
pub struct Buffers<B> {
    pub tx: B,
    pub block: B,
    pub field: B,
}

/// Where a connection's up to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// A server, before the client's preface.
    Preface,
    /// Before the peer's first SETTINGS.
    Settings,
    Open,
    Failed(Http2Error),
}

/// A header block coming over HEADERS and CONTINUATION.
#[derive(Clone, Copy)]
struct Continuing {
    stream: u32,
    length: usize,
    end_stream: bool,
    /// Only decoded for the table's sake: its stream's been refused or reset.
    discard: bool,
}

/// One HTTP/2 connection, either end, with up to `STREAMS` streams at a time.
pub struct Connection<B, const STREAMS: usize> {
    server: bool,
    phase: Phase,
    streams: [Stream; STREAMS],
    ours: Settings,
    peers: Settings,
    decoder: Decoder<TABLE>,
    encoder: Encoder<TABLE>,
    buffers: Buffers<B>,
    tx_length: usize,
    continuing: Option<Continuing>,
    /// The connection's windows, as the streams' are.
    receive_window: i64,
    unacknowledged: u32,
    send_window: i64,
    /// The highest stream the peer's opened, and the next this end will.
    last_peer_stream: u32,
    next_stream: u32,
    /// GOAWAY's: from the peer, the last stream it'll process; whether this end's sent one.
    peer_goaway: Option<u32>,
    sent_goaway: bool,
    /// SETTINGS this end has sent that the peer's yet to acknowledge.
    settings_unacknowledged: u32,
    /// For tests: PINGs acknowledged.
    pings_acknowledged: u32,
}

impl<B: AsRef<[u8]> + AsMut<[u8]>, const STREAMS: usize> Connection<B, STREAMS> {
    fn new(server: bool, ours: Settings, buffers: Buffers<B>) -> Self {
        let mut connection = Self {
            server,
            phase: if server { Phase::Preface } else { Phase::Settings },
            streams: [NO_STREAM; STREAMS],
            ours,
            peers: Settings::DEFAULT,
            decoder: Decoder::new(),
            encoder: Encoder::new(true),
            buffers,
            tx_length: 0,
            continuing: None,
            receive_window: i64::from(DEFAULT_WINDOW),
            unacknowledged: 0,
            send_window: i64::from(DEFAULT_WINDOW),
            last_peer_stream: 0,
            next_stream: if server { 2 } else { 1 },
            peer_goaway: None,
            sent_goaway: false,
            settings_unacknowledged: 0,
            pings_acknowledged: 0,
        };
        if !server {
            connection.push(PREFACE);
        }
        connection.send_settings();
        connection
    }

    /// The settings this end says: `STREAMS` streams, and a header list no bigger than its block buffer.
    fn our_settings(buffers: &Buffers<B>) -> Settings {
        Settings {
            header_table_size: TABLE as u32,
            enable_push: false,
            max_concurrent_streams: STREAMS as u32,
            initial_window_size: DEFAULT_WINDOW,
            max_frame_size: MIN_MAX_FRAME_SIZE,
            max_header_list_size: buffers.block.as_ref().len() as u32,
        }
    }

    /// A server, waiting for a client's preface, with its own SETTINGS ready to go.
    pub fn server(buffers: Buffers<B>) -> Self {
        let ours = Self::our_settings(&buffers);
        Self::new(true, ours, buffers)
    }

    /// A client, with its preface and SETTINGS ready to go: by prior knowledge (§3.3), or after ALPN's h2.
    pub fn client(buffers: Buffers<B>) -> Self {
        let ours = Self::our_settings(&buffers);
        Self::new(false, ours, buffers)
    }

    /// What's waiting to go to the peer.
    pub fn outgoing(&self) -> &[u8] {
        &self.buffers.tx.as_ref()[..self.tx_length]
    }

    /// `count` bytes of `outgoing` have gone.
    pub fn sent(&mut self, count: usize) {
        self.buffers.tx.as_mut().copy_within(count..self.tx_length, 0);
        self.tx_length -= count;
    }

    fn room(&self) -> usize {
        self.buffers.tx.as_ref().len() - self.tx_length
    }

    /// Why it's over, if it is.
    pub fn error(&self) -> Option<Http2Error> {
        match self.phase {
            Phase::Failed(error) => Some(error),
            _ => None,
        }
    }

    /// Whether both prefaces and SETTINGS are done with.
    pub fn is_open(&self) -> bool {
        self.phase == Phase::Open
    }

    /// The peer's SETTINGS, as they are now.
    pub fn peer_settings(&self) -> Settings {
        self.peers
    }

    /// Whether this end's SETTINGS have all been acknowledged.
    pub fn settings_acknowledged(&self) -> bool {
        self.settings_unacknowledged == 0
    }

    pub fn pings_acknowledged(&self) -> u32 {
        self.pings_acknowledged
    }

    /// The last stream the peer said it would process, if it's sent GOAWAY.
    pub fn peer_goaway(&self) -> Option<u32> {
        self.peer_goaway
    }

    pub fn stream_state(&self, id: u32) -> StreamState {
        match self.slot(id) {
            Some(slot) => self.streams[slot].state,
            None if self.is_own(id) && id < self.next_stream => StreamState::Closed,
            None if !self.is_own(id) && id <= self.last_peer_stream => StreamState::Closed,
            None => StreamState::Idle,
        }
    }

    /// What this end may send now on `stream`, by both windows.
    pub fn send_window(&self, stream: u32) -> i64 {
        self.slot(stream)
            .map_or(0, |slot| self.streams[slot].send_window.min(self.send_window))
    }

    /// The connection's send window alone.
    pub fn connection_send_window(&self) -> i64 {
        self.send_window
    }

    /// How many streams are open in either direction.
    pub fn active_streams(&self) -> usize {
        self.streams.iter().filter(|stream| stream.id != 0).count()
    }

    fn is_own(&self, id: u32) -> bool {
        id.is_multiple_of(2) == self.server
    }

    fn slot(&self, id: u32) -> Option<usize> {
        if id == 0 {
            return None;
        }
        self.streams.iter().position(|stream| stream.id == id)
    }

    fn push(&mut self, bytes: &[u8]) {
        let end = self.tx_length + bytes.len();
        self.buffers.tx.as_mut()[self.tx_length..end].copy_from_slice(bytes);
        self.tx_length = end;
    }

    fn frame(&mut self, kind: FrameType, flags: u8, stream: u32, payload: &[u8]) {
        let header = FrameHeader {
            length: payload.len() as u32,
            kind,
            flags,
            stream,
        };
        self.push(&header.encode());
        self.push(payload);
    }

    fn send_settings(&mut self) {
        let ours = self.ours;
        let mut payload = [0u8; 30];
        for (at, (id, value)) in [
            (SETTINGS_HEADER_TABLE_SIZE, ours.header_table_size),
            (SETTINGS_ENABLE_PUSH, u32::from(ours.enable_push)),
            (SETTINGS_MAX_CONCURRENT_STREAMS, ours.max_concurrent_streams),
            (SETTINGS_MAX_FRAME_SIZE, ours.max_frame_size),
            (SETTINGS_MAX_HEADER_LIST_SIZE, ours.max_header_list_size),
        ]
        .into_iter()
        .enumerate()
        {
            payload[at * 6..at * 6 + 2].copy_from_slice(&id.to_be_bytes());
            payload[at * 6 + 2..at * 6 + 6].copy_from_slice(&value.to_be_bytes());
        }
        self.frame(FrameType::Settings, 0, 0, &payload);
        self.settings_unacknowledged += 1;
    }

    fn window_update(&mut self, stream: u32, increment: u32) {
        self.frame(FrameType::WindowUpdate, 0, stream, &increment.to_be_bytes());
    }

    fn rst_stream(&mut self, stream: u32, code: ErrorCode) {
        self.frame(FrameType::RstStream, 0, stream, &code.code().to_be_bytes());
    }

    /// Ends the connection for something the peer did, telling it why.
    fn fail(&mut self, code: ErrorCode) -> Http2Error {
        if !self.sent_goaway {
            self.send_goaway(code);
        }
        let error = Http2Error::Sent(code);
        self.phase = Phase::Failed(error);
        error
    }

    fn send_goaway(&mut self, code: ErrorCode) {
        let mut payload = [0; 8];
        payload[..4].copy_from_slice(&self.last_peer_stream.to_be_bytes());
        payload[4..].copy_from_slice(&code.code().to_be_bytes());
        // GOAWAY goes even into a full buffer's last room: there's always CONTROL_ROOM for it.
        if self.room() >= FRAME_HEADER + 8 {
            self.frame(FrameType::GoAway, 0, 0, &payload);
        }
        self.sent_goaway = true;
    }

    /// Says this end is going away, gracefully with NO_ERROR: no new streams, the ones there are finish.
    pub fn goaway(&mut self, code: ErrorCode) {
        self.send_goaway(code);
    }

    /// Sends a PING, whose acknowledgment `pings_acknowledged` counts.
    pub fn ping(&mut self, data: [u8; 8]) -> Result<(), Http2Error> {
        self.usable()?;
        if self.room() < FRAME_HEADER + 8 + CONTROL_ROOM {
            return Err(Http2Error::Busy);
        }
        self.frame(FrameType::Ping, 0, 0, &data);
        Ok(())
    }

    /// Resets a stream of either end's, with `code`.
    pub fn reset(&mut self, stream: u32, code: ErrorCode) -> Result<(), Http2Error> {
        self.usable()?;
        let slot = self.slot(stream).ok_or(Http2Error::Stream)?;
        if self.room() < FRAME_HEADER + 4 + CONTROL_ROOM {
            return Err(Http2Error::Busy);
        }
        self.rst_stream(stream, code);
        self.close(slot);
        Ok(())
    }

    fn usable(&self) -> Result<(), Http2Error> {
        match self.phase {
            Phase::Failed(error) => Err(error),
            _ => Ok(()),
        }
    }

    fn close(&mut self, slot: usize) {
        self.streams[slot] = NO_STREAM;
    }

    fn new_stream(&mut self, id: u32) -> Option<usize> {
        let slot = self.streams.iter().position(|stream| stream.id == 0)?;
        self.streams[slot] = Stream {
            id,
            state: StreamState::Open,
            receive_window: i64::from(self.ours.initial_window_size),
            unacknowledged: 0,
            send_window: i64::from(self.peers.initial_window_size),
            had_headers: false,
        };
        Some(slot)
    }

    /// Opens a stream of this end's with a header block, a client's request: its id.
    pub fn open(&mut self, fields: &[(&[u8], &[u8])], end_stream: bool) -> Result<u32, Http2Error> {
        self.usable()?;
        if self.sent_goaway || self.peer_goaway.is_some() {
            return Err(Http2Error::GoingAway);
        }
        let ours = self
            .streams
            .iter()
            .filter(|stream| stream.id != 0 && self.is_own(stream.id))
            .count();
        if ours as u32 >= self.peers.max_concurrent_streams {
            return Err(Http2Error::NoStream);
        }
        self.check_block_room()?;
        let id = self.next_stream;
        let slot = self.new_stream(id).ok_or(Http2Error::NoStream)?;
        self.next_stream += 2;
        self.write_headers(slot, fields, end_stream)?;
        Ok(id)
    }

    /// Sends a header block on an open stream: a server's response, or trailers with `end_stream`.
    pub fn send_headers(&mut self, stream: u32, fields: &[(&[u8], &[u8])], end_stream: bool) -> Result<(), Http2Error> {
        self.usable()?;
        let slot = self.slot(stream).ok_or(Http2Error::Stream)?;
        if !matches!(
            self.streams[slot].state,
            StreamState::Open | StreamState::HalfClosedRemote
        ) {
            return Err(Http2Error::Stream);
        }
        self.check_block_room()?;
        self.write_headers(slot, fields, end_stream)
    }

    /// The output has to take a whole block before any of it's encoded, as encoding changes the table.
    fn check_block_room(&self) -> Result<(), Http2Error> {
        let block = self.buffers.block.as_ref().len();
        let frames = block.div_ceil(self.peers.max_frame_size as usize);
        if self.room() < block + frames * FRAME_HEADER + CONTROL_ROOM {
            return Err(Http2Error::Busy);
        }
        Ok(())
    }

    fn write_headers(&mut self, slot: usize, fields: &[(&[u8], &[u8])], end_stream: bool) -> Result<(), Http2Error> {
        let stream = self.streams[slot].id;
        let mut out = hpack::Out::new(self.buffers.block.as_mut());
        let encoded = self.encoder.encode(
            fields.iter().map(|(name, value)| {
                // Cookies and authorization are secrets, which no intermediary should index (§7.1.3).
                let indexing = if *name == b"authorization" || *name == b"set-cookie" {
                    Indexing::Never
                } else {
                    Indexing::Incremental
                };
                (*name, *value, indexing)
            }),
            &mut out,
        );
        let length = out.len();
        if encoded.is_err() {
            // Part of it went into the table, and the peer's will never match it now.
            return Err(self.fail_internally());
        }
        let max = self.peers.max_frame_size as usize;
        let mut at = 0;
        let mut first = true;
        loop {
            let end = (at + max).min(length);
            let mut flags = if end == length { FLAG_END_HEADERS } else { 0 };
            let kind = if first {
                if end_stream {
                    flags |= FLAG_END_STREAM;
                }
                FrameType::Headers
            } else {
                FrameType::Continuation
            };
            let header = FrameHeader {
                length: (end - at) as u32,
                kind,
                flags,
                stream,
            };
            self.push(&header.encode());
            let tx_end = self.tx_length + end - at;
            self.buffers.tx.as_mut()[self.tx_length..tx_end].copy_from_slice(&self.buffers.block.as_ref()[at..end]);
            self.tx_length = tx_end;
            at = end;
            first = false;
            if at == length {
                break;
            }
        }
        if end_stream {
            self.local_end(slot);
        }
        Ok(())
    }

    fn fail_internally(&mut self) -> Http2Error {
        self.send_goaway(ErrorCode::Internal);
        self.phase = Phase::Failed(Http2Error::TooBig);
        Http2Error::TooBig
    }

    /// This end's sent END_STREAM on the stream in `slot`.
    fn local_end(&mut self, slot: usize) {
        let stream = &mut self.streams[slot];
        stream.state = match stream.state {
            StreamState::HalfClosedRemote => StreamState::Closed,
            _ => StreamState::HalfClosedLocal,
        };
        if stream.state == StreamState::Closed {
            self.close(slot);
        }
    }

    /// How much of a body the output has room for at the moment, in one frame.
    pub fn data_room(&self) -> usize {
        self.room().saturating_sub(FRAME_HEADER + CONTROL_ROOM)
    }

    /// Sends what of `data` the windows, the peer's frame size and the output let it, with END_STREAM if
    /// that's all of it and `end_stream`: how much went. Zero bytes with END_STREAM always go.
    pub fn send_data(&mut self, stream: u32, data: &[u8], end_stream: bool) -> Result<usize, Http2Error> {
        self.usable()?;
        let slot = self.slot(stream).ok_or(Http2Error::Stream)?;
        if !matches!(
            self.streams[slot].state,
            StreamState::Open | StreamState::HalfClosedRemote
        ) {
            return Err(Http2Error::Stream);
        }
        let window = self.streams[slot].send_window.min(self.send_window).max(0) as usize;
        let room = self.data_room();
        let count = data.len().min(window).min(self.peers.max_frame_size as usize).min(room);
        if count == 0 && !(data.is_empty() && end_stream) {
            return Ok(0);
        }
        let last = end_stream && count == data.len();
        self.frame(
            FrameType::Data,
            if last { FLAG_END_STREAM } else { 0 },
            stream,
            &data[..count],
        );
        self.streams[slot].send_window -= count as i64;
        self.send_window -= count as i64;
        if last {
            self.local_end(slot);
        }
        Ok(count)
    }

    /// Takes in what's whole of `data`: the preface and frames, as many as there are, answering what needs
    /// answering and telling `handler` the rest. Returns how much it took; the rest has to come again with
    /// more after it. Takes less than there is when the output's full, which `sent` makes room in.
    pub fn receive(&mut self, data: &[u8], handler: &mut impl Handler) -> Result<usize, Http2Error> {
        self.usable()?;
        let mut taken = 0;
        if self.phase == Phase::Preface {
            let length = data.len().min(PREFACE.len());
            if data[..length] != PREFACE[..length] {
                return Err(self.fail(ErrorCode::Protocol));
            }
            if length < PREFACE.len() {
                return Ok(0);
            }
            taken = PREFACE.len();
            self.phase = Phase::Settings;
        }
        while data.len() - taken >= FRAME_HEADER {
            if self.room() < CONTROL_ROOM * 2 {
                break;
            }
            let header = FrameHeader::decode(data[taken..taken + FRAME_HEADER].try_into().unwrap());
            if header.length > self.ours.max_frame_size {
                return Err(self.fail(ErrorCode::FrameSize));
            }
            let end = taken + FRAME_HEADER + header.length as usize;
            if data.len() < end {
                break;
            }
            self.on_frame(header, &data[taken + FRAME_HEADER..end], handler)?;
            taken = end;
        }
        Ok(taken)
    }

    fn on_frame(&mut self, header: FrameHeader, payload: &[u8], handler: &mut impl Handler) -> Result<(), Http2Error> {
        if self.phase == Phase::Settings && (header.kind != FrameType::Settings || header.flags & FLAG_ACK != 0) {
            // The first frame of a peer's is its SETTINGS (§3.4).
            return Err(self.fail(ErrorCode::Protocol));
        }
        if let Some(continuing) = self.continuing
            && (header.kind != FrameType::Continuation || header.stream != continuing.stream)
        {
            // Nothing but the block's CONTINUATION may come between its frames (§6.10).
            return Err(self.fail(ErrorCode::Protocol));
        }
        match header.kind {
            FrameType::Settings => self.on_settings(header, payload),
            FrameType::Ping => self.on_ping(header, payload),
            FrameType::GoAway => self.on_goaway(header, payload, handler),
            FrameType::WindowUpdate => self.on_window_update(header, payload, handler),
            FrameType::RstStream => self.on_rst_stream(header, payload, handler),
            FrameType::Priority => self.on_priority(header, payload, handler),
            FrameType::Headers => self.on_headers(header, payload, handler),
            FrameType::Continuation => self.on_continuation(header, payload, handler),
            FrameType::Data => self.on_data(header, payload, handler),
            // Push is off by this end's SETTINGS, and a server is never sent one (§8.4).
            FrameType::PushPromise => Err(self.fail(ErrorCode::Protocol)),
            FrameType::Unknown(_) => Ok(()),
        }
    }

    fn on_settings(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Http2Error> {
        if header.stream != 0 {
            return Err(self.fail(ErrorCode::Protocol));
        }
        if header.flags & FLAG_ACK != 0 {
            if !payload.is_empty() {
                return Err(self.fail(ErrorCode::FrameSize));
            }
            self.settings_unacknowledged = self.settings_unacknowledged.saturating_sub(1);
            return Ok(());
        }
        if !payload.len().is_multiple_of(6) {
            return Err(self.fail(ErrorCode::FrameSize));
        }
        for setting in payload.chunks(6) {
            let id = u16::from_be_bytes([setting[0], setting[1]]);
            let value = u32::from_be_bytes([setting[2], setting[3], setting[4], setting[5]]);
            match id {
                SETTINGS_HEADER_TABLE_SIZE => {
                    self.peers.header_table_size = value;
                    self.encoder.peer_allows(value as usize);
                }
                SETTINGS_ENABLE_PUSH => {
                    // A server sending this at all, or anything but 0 or 1, is wrong (§6.5.2).
                    if value > 1 || (!self.server && value != 0) {
                        return Err(self.fail(ErrorCode::Protocol));
                    }
                    self.peers.enable_push = value == 1;
                }
                SETTINGS_MAX_CONCURRENT_STREAMS => self.peers.max_concurrent_streams = value,
                SETTINGS_INITIAL_WINDOW_SIZE => {
                    if i64::from(value) > MAX_WINDOW {
                        return Err(self.fail(ErrorCode::FlowControl));
                    }
                    // Every stream's send window moves by the difference, and may go negative (§6.9.2).
                    let delta = i64::from(value) - i64::from(self.peers.initial_window_size);
                    for stream in self.streams.iter_mut().filter(|stream| stream.id != 0) {
                        stream.send_window += delta;
                        if stream.send_window > MAX_WINDOW {
                            return Err(self.fail(ErrorCode::FlowControl));
                        }
                    }
                    self.peers.initial_window_size = value;
                }
                SETTINGS_MAX_FRAME_SIZE => {
                    if !(MIN_MAX_FRAME_SIZE..=(1 << 24) - 1).contains(&value) {
                        return Err(self.fail(ErrorCode::Protocol));
                    }
                    self.peers.max_frame_size = value;
                }
                SETTINGS_MAX_HEADER_LIST_SIZE => self.peers.max_header_list_size = value,
                // Unknown settings are ignored (§6.5.2).
                _ => {}
            }
        }
        self.frame(FrameType::Settings, FLAG_ACK, 0, &[]);
        if self.phase == Phase::Settings {
            self.phase = Phase::Open;
        }
        Ok(())
    }

    fn on_ping(&mut self, header: FrameHeader, payload: &[u8]) -> Result<(), Http2Error> {
        if header.stream != 0 {
            return Err(self.fail(ErrorCode::Protocol));
        }
        if payload.len() != 8 {
            return Err(self.fail(ErrorCode::FrameSize));
        }
        if header.flags & FLAG_ACK != 0 {
            self.pings_acknowledged += 1;
        } else {
            self.frame(FrameType::Ping, FLAG_ACK, 0, payload);
        }
        Ok(())
    }

    fn on_goaway(&mut self, header: FrameHeader, payload: &[u8], handler: &mut impl Handler) -> Result<(), Http2Error> {
        if header.stream != 0 {
            return Err(self.fail(ErrorCode::Protocol));
        }
        if payload.len() < 8 {
            return Err(self.fail(ErrorCode::FrameSize));
        }
        let last = u32::from_be_bytes(payload[..4].try_into().unwrap()) & 0x7fff_ffff;
        let code = ErrorCode::from_code(u32::from_be_bytes(payload[4..8].try_into().unwrap()));
        self.peer_goaway = Some(last);
        handler.goaway(last, code);
        // This end's streams past `last` were never seen, and can be tried again elsewhere.
        for slot in 0..STREAMS {
            let id = self.streams[slot].id;
            if id != 0 && self.is_own(id) && id > last {
                self.close(slot);
                handler.reset(id, ErrorCode::RefusedStream);
            }
        }
        if code != ErrorCode::NoError {
            self.phase = Phase::Failed(Http2Error::Received(code));
        }
        Ok(())
    }

    fn on_window_update(
        &mut self,
        header: FrameHeader,
        payload: &[u8],
        handler: &mut impl Handler,
    ) -> Result<(), Http2Error> {
        if payload.len() != 4 {
            return Err(self.fail(ErrorCode::FrameSize));
        }
        let increment = i64::from(u32::from_be_bytes(payload.try_into().unwrap()) & 0x7fff_ffff);
        if header.stream == 0 {
            if increment == 0 {
                return Err(self.fail(ErrorCode::Protocol));
            }
            self.send_window += increment;
            if self.send_window > MAX_WINDOW {
                return Err(self.fail(ErrorCode::FlowControl));
            }
            return Ok(());
        }
        let Some(slot) = self.slot(header.stream) else {
            // On a closed stream it may have crossed this end's END_STREAM or reset; on an idle one, it's wrong.
            return match self.stream_state(header.stream) {
                StreamState::Idle => Err(self.fail(ErrorCode::Protocol)),
                _ => Ok(()),
            };
        };
        if increment == 0 {
            self.local_reset(slot, ErrorCode::Protocol, handler);
            return Ok(());
        }
        self.streams[slot].send_window += increment;
        if self.streams[slot].send_window > MAX_WINDOW {
            self.local_reset(slot, ErrorCode::FlowControl, handler);
        }
        Ok(())
    }

    fn on_rst_stream(
        &mut self,
        header: FrameHeader,
        payload: &[u8],
        handler: &mut impl Handler,
    ) -> Result<(), Http2Error> {
        if header.stream == 0 {
            return Err(self.fail(ErrorCode::Protocol));
        }
        if payload.len() != 4 {
            return Err(self.fail(ErrorCode::FrameSize));
        }
        let code = ErrorCode::from_code(u32::from_be_bytes(payload.try_into().unwrap()));
        match self.slot(header.stream) {
            Some(slot) => {
                self.close(slot);
                handler.reset(header.stream, code);
                Ok(())
            }
            None if self.stream_state(header.stream) == StreamState::Idle => Err(self.fail(ErrorCode::Protocol)),
            None => Ok(()),
        }
    }

    fn on_priority(
        &mut self,
        header: FrameHeader,
        payload: &[u8],
        handler: &mut impl Handler,
    ) -> Result<(), Http2Error> {
        if header.stream == 0 {
            return Err(self.fail(ErrorCode::Protocol));
        }
        if payload.len() != 5 {
            // A stream error (§6.3).
            match self.slot(header.stream) {
                Some(slot) => self.local_reset(slot, ErrorCode::FrameSize, handler),
                None => self.rst_stream(header.stream, ErrorCode::FrameSize),
            }
        }
        Ok(())
    }

    /// Resets a stream for something wrong with it, telling the peer and the handler both: a stream the application
    /// is waiting on never goes quiet unheard of.
    fn local_reset(&mut self, slot: usize, code: ErrorCode, handler: &mut impl Handler) {
        let id = self.streams[slot].id;
        self.rst_stream(id, code);
        self.close(slot);
        handler.reset(id, code);
    }

    /// A frame's payload without its padding, if `FLAG_PADDED`.
    fn unpadded(&mut self, header: FrameHeader, payload: &'_ [u8]) -> Result<core::ops::Range<usize>, Http2Error> {
        if header.flags & FLAG_PADDED == 0 {
            return Ok(0..payload.len());
        }
        let Some(&pad) = payload.first() else {
            return Err(self.fail(ErrorCode::FrameSize));
        };
        if usize::from(pad) >= payload.len() {
            return Err(self.fail(ErrorCode::Protocol));
        }
        Ok(1..payload.len() - usize::from(pad))
    }

    fn on_headers(
        &mut self,
        header: FrameHeader,
        payload: &[u8],
        handler: &mut impl Handler,
    ) -> Result<(), Http2Error> {
        let id = header.stream;
        if id == 0 {
            return Err(self.fail(ErrorCode::Protocol));
        }
        let mut range = self.unpadded(header, payload)?;
        if header.flags & FLAG_PRIORITY != 0 {
            if range.len() < 5 {
                return Err(self.fail(ErrorCode::FrameSize));
            }
            range.start += 5;
        }
        let end_stream = header.flags & FLAG_END_STREAM != 0;
        match self.slot(id) {
            Some(slot) => {
                let stream = self.streams[slot];
                if matches!(stream.state, StreamState::HalfClosedRemote | StreamState::Closed) {
                    self.local_reset(slot, ErrorCode::StreamClosed, handler);
                    // Its block still has to be decoded, for the table's sake.
                    return self.start_block(id, &payload[range], header.flags, true, handler);
                }
                // A response to this end's request, or trailers.
                if stream.had_headers && !end_stream {
                    // Trailers end the stream (§8.1).
                    self.local_reset(slot, ErrorCode::Protocol, handler);
                    return self.start_block(id, &payload[range], header.flags, true, handler);
                }
            }
            None => {
                if self.is_own(id) {
                    // One of this end's that's gone, or that it never opened (§5.1.1).
                    let code = if id < self.next_stream {
                        ErrorCode::StreamClosed
                    } else {
                        ErrorCode::Protocol
                    };
                    return Err(self.fail(code));
                }
                if id <= self.last_peer_stream {
                    // One of the peer's that's closed: maybe this end reset it and this crossed that. Its
                    // block's decoded for the table, and nothing else is done with it.
                    self.rst_stream(id, ErrorCode::StreamClosed);
                    return self.start_block(id, &payload[range], header.flags, true, handler);
                }
                if !self.server {
                    // A stream a server starts is a push, which is off.
                    return Err(self.fail(ErrorCode::Protocol));
                }
                self.last_peer_stream = id;
                let peers = self
                    .streams
                    .iter()
                    .filter(|stream| stream.id != 0 && !self.is_own(stream.id))
                    .count();
                let refused = self.sent_goaway || peers as u32 >= self.ours.max_concurrent_streams;
                if refused || self.new_stream(id).is_none() {
                    self.rst_stream(id, ErrorCode::RefusedStream);
                    return self.start_block(id, &payload[range], header.flags, true, handler);
                }
            }
        }
        self.start_block(id, &payload[range], header.flags, false, handler)
    }

    /// The first fragment of a block: kept until END_HEADERS, and only decoded for the table if `discard`.
    fn start_block(
        &mut self,
        stream: u32,
        fragment: &[u8],
        flags: u8,
        discard: bool,
        handler: &mut impl Handler,
    ) -> Result<(), Http2Error> {
        self.continuing = Some(Continuing {
            stream,
            length: 0,
            end_stream: flags & FLAG_END_STREAM != 0,
            discard,
        });
        self.append_block(fragment)?;
        if flags & FLAG_END_HEADERS != 0 {
            return self.end_block(handler);
        }
        Ok(())
    }

    fn append_block(&mut self, fragment: &[u8]) -> Result<(), Http2Error> {
        let continuing = self.continuing.as_mut().unwrap();
        let end = continuing.length + fragment.len();
        let Some(room) = self.buffers.block.as_mut().get_mut(continuing.length..end) else {
            // A block past what this end said it'd take, which it can't decode, and so can't keep its table
            // in step with the peer's.
            return Err(self.fail(ErrorCode::EnhanceYourCalm));
        };
        room.copy_from_slice(fragment);
        continuing.length = end;
        Ok(())
    }

    fn on_continuation(
        &mut self,
        header: FrameHeader,
        payload: &[u8],
        handler: &mut impl Handler,
    ) -> Result<(), Http2Error> {
        if self.continuing.is_none() {
            return Err(self.fail(ErrorCode::Protocol));
        }
        self.append_block(payload)?;
        if header.flags & FLAG_END_HEADERS != 0 {
            return self.end_block(handler);
        }
        Ok(())
    }

    /// The whole of a header block: decoded, checked, and handed over, unless it's only for the table.
    fn end_block(&mut self, handler: &mut impl Handler) -> Result<(), Http2Error> {
        let Continuing {
            stream: id,
            length,
            end_stream,
            discard,
        } = self.continuing.take().unwrap();
        let slot = if discard { None } else { self.slot(id) };
        let had_headers = slot.is_some_and(|slot| self.streams[slot].had_headers);
        let mut check = Check::new(self.server, had_headers);
        let Buffers { block, field, .. } = &mut self.buffers;
        let decoded = self
            .decoder
            .decode(&block.as_ref()[..length], field.as_mut(), |name, value| {
                check.field(name, value);
                if slot.is_some() {
                    handler.field(id, name, value);
                }
                Ok(())
            });
        if let Err(error) = decoded {
            return Err(self.fail(match error {
                HpackError::TooLong => ErrorCode::EnhanceYourCalm,
                _ => ErrorCode::Compression,
            }));
        }
        let Some(slot) = slot else {
            return Ok(());
        };
        handler.headers(id, end_stream);
        if !check.is_good() {
            self.rst_stream(id, ErrorCode::Protocol);
            self.close(slot);
            handler.reset(id, ErrorCode::Protocol);
            return Ok(());
        }
        // A 1xx response comes before the final one, which may still follow (§8.1).
        if !check.informational {
            self.streams[slot].had_headers = true;
        }
        if end_stream {
            self.remote_end(slot);
        }
        Ok(())
    }

    /// The peer's sent END_STREAM on the stream in `slot`.
    fn remote_end(&mut self, slot: usize) {
        let stream = &mut self.streams[slot];
        stream.state = match stream.state {
            StreamState::HalfClosedLocal => StreamState::Closed,
            _ => StreamState::HalfClosedRemote,
        };
        if stream.state == StreamState::Closed {
            self.close(slot);
        }
    }

    fn on_data(&mut self, header: FrameHeader, payload: &[u8], handler: &mut impl Handler) -> Result<(), Http2Error> {
        let id = header.stream;
        if id == 0 {
            return Err(self.fail(ErrorCode::Protocol));
        }
        let range = self.unpadded(header, payload)?;
        // All of it counts against the windows, padding too (§6.9.1).
        let length = payload.len() as u32;
        self.receive_window -= i64::from(length);
        if self.receive_window < 0 {
            return Err(self.fail(ErrorCode::FlowControl));
        }
        self.unacknowledged += length;
        let slot = match self.slot(id) {
            Some(slot)
                if matches!(
                    self.streams[slot].state,
                    StreamState::Open | StreamState::HalfClosedLocal
                ) =>
            {
                Some(slot)
            }
            Some(slot) => {
                self.local_reset(slot, ErrorCode::StreamClosed, handler);
                None
            }
            None if self.stream_state(id) == StreamState::Idle => return Err(self.fail(ErrorCode::Protocol)),
            None => {
                self.rst_stream(id, ErrorCode::StreamClosed);
                None
            }
        };
        if let Some(slot) = slot {
            self.streams[slot].receive_window -= i64::from(length);
            if self.streams[slot].receive_window < 0 {
                self.rst_stream(id, ErrorCode::FlowControl);
                self.close(slot);
                handler.reset(id, ErrorCode::FlowControl);
            } else {
                let end_stream = header.flags & FLAG_END_STREAM != 0;
                handler.data(id, &payload[range], end_stream);
                self.streams[slot].unacknowledged += length;
                if end_stream {
                    self.remote_end(slot);
                } else {
                    self.give_back(slot);
                }
            }
        }
        // The connection's window, given back once half of it's used.
        if self.unacknowledged >= DEFAULT_WINDOW / 2 {
            let increment = self.unacknowledged;
            self.window_update(0, increment);
            self.receive_window += i64::from(increment);
            self.unacknowledged = 0;
        }
        Ok(())
    }

    /// A stream's window, given back once half of it's used.
    fn give_back(&mut self, slot: usize) {
        let stream = self.streams[slot];
        if stream.unacknowledged >= self.ours.initial_window_size / 2 {
            self.window_update(stream.id, stream.unacknowledged);
            self.streams[slot].receive_window += i64::from(stream.unacknowledged);
            self.streams[slot].unacknowledged = 0;
        }
    }
}

/// Whether a header block is well formed (RFC 9113 §8.2, §8.3).
struct Check {
    server: bool,
    trailers: bool,
    regular_seen: bool,
    method: bool,
    path: bool,
    status: bool,
    /// A 1xx status: informational, before the response itself.
    informational: bool,
    bad: bool,
}

impl Check {
    fn new(server: bool, trailers: bool) -> Self {
        Self {
            server,
            trailers,
            regular_seen: false,
            method: false,
            path: false,
            status: false,
            informational: false,
            bad: false,
        }
    }

    fn field(&mut self, name: &[u8], value: &[u8]) {
        if name.is_empty() || name.iter().any(u8::is_ascii_uppercase) {
            self.bad = true;
            return;
        }
        if name[0] == b':' {
            // Pseudo-headers come first, are never in trailers, and are the ones for this direction.
            if self.regular_seen || self.trailers {
                self.bad = true;
            }
            match name {
                b":method" if self.server => self.method = true,
                b":path" if self.server => self.path = !value.is_empty(),
                b":scheme" | b":authority" if self.server => {}
                b":status" if !self.server => {
                    self.status = true;
                    self.informational = value.first() == Some(&b'1');
                }
                _ => self.bad = true,
            }
            return;
        }
        self.regular_seen = true;
        // Connection-specific fields are HTTP/1.1's (§8.2.2).
        let connection_specific = matches!(
            name,
            b"connection" | b"keep-alive" | b"proxy-connection" | b"transfer-encoding" | b"upgrade"
        );
        if connection_specific || (name == b"te" && value != b"trailers") {
            self.bad = true;
        }
    }

    fn is_good(&self) -> bool {
        let required = self.trailers
            || if self.server {
                self.method && self.path
            } else {
                self.status
            };
        !self.bad && required
    }
}
