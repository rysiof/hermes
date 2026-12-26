//! HTTP/2 over a TCP stream or TLS: `kcore::net::http2`'s connection with a `ByteStream` under it, its buffers on
//! the heap. A server (`serve`), as Zephyr's `HTTP_SERVER_VERSION_2`, by prior knowledge (h2c) or after TLS's
//! ALPN said `h2`; and a client (`Client`, `HTTP2_CLIENT`), which Zephyr hasn't got, its client being HTTP/1.1's.
//!
//! Requests and responses go by streams, as many at a time as `STREAMS`, each held to the peer's windows: a
//! response's body is pulled from the service a window's worth at a time, by `Service::body`, so it never has
//! to be all in memory, and a stream waiting for a window doesn't hold up the others.
//!
//! ```ignore
//! let (tcp, _) = listener.accept(Timeout::Forever)?;
//! let mut tcp = tcp;
//! http2::serve(&mut tcp, &mut my_service, Timeout::from_millis(30_000))?;
//! ```

extern crate alloc;

use super::Deadline;
use super::stream::{ByteStream, LOOK_AGAIN_MS};
use crate::time::Timeout;
use alloc::boxed::Box;
use alloc::vec;
use hermes_kcore::net::http2::{Buffers, Connection, Handler, MIN_MAX_FRAME_SIZE};
pub use hermes_kcore::net::http2::{ErrorCode, Http2Error, StreamState};

/// Streams at a time, each way.
pub const STREAMS: usize = 8;
/// Room for a whole frame of the most this end takes, and what's after it.
const RX: usize = MIN_MAX_FRAME_SIZE as usize + 9 + 1024;
/// Room for a DATA frame and a header block with theirs.
const TX: usize = MIN_MAX_FRAME_SIZE as usize + 9 + BLOCK + 512;
/// A header block, which is also SETTINGS_MAX_HEADER_LIST_SIZE.
const BLOCK: usize = 4096;
/// A field decoded.
const FIELD: usize = 1024;
/// What a response's body is pulled in.
const CHUNK: usize = MIN_MAX_FRAME_SIZE as usize;

/// Why an exchange stopped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Http2StreamError<E> {
    /// The stream underneath.
    Io(E),
    /// HTTP/2 itself, which has told the peer by GOAWAY if it could.
    Http2(Http2Error),
    /// The peer closed the connection with something still to come.
    Closed,
    /// No heap for the buffers.
    NoMemory,
}

impl<E> From<Http2Error> for Http2StreamError<E> {
    fn from(error: Http2Error) -> Self {
        Self::Http2(error)
    }
}

type Conn = Connection<Box<[u8]>, STREAMS>;

/// The connection and the bytes on their way in.
struct Session {
    connection: Box<Conn>,
    rx: Box<[u8]>,
    rx_length: usize,
    /// The peer has said all it's going to.
    ended: bool,
    chunk: Box<[u8]>,
}

impl Session {
    fn new(server: bool) -> Result<Self, ()> {
        let heap = crate::mem::stats();
        let needed = RX + TX + BLOCK + FIELD + CHUNK + core::mem::size_of::<Conn>() + 512;
        if heap.free_bytes < needed || heap.largest_free < TX.max(core::mem::size_of::<Conn>()) {
            return Err(());
        }
        let buffers = Buffers {
            tx: vec![0; TX].into_boxed_slice(),
            block: vec![0; BLOCK].into_boxed_slice(),
            field: vec![0; FIELD].into_boxed_slice(),
        };
        let connection = Box::new(if server {
            Conn::server(buffers)
        } else {
            Conn::client(buffers)
        });
        Ok(Self {
            connection,
            rx: vec![0; RX].into_boxed_slice(),
            rx_length: 0,
            ended: false,
            chunk: vec![0; CHUNK].into_boxed_slice(),
        })
    }

    /// Sends all that's waiting to go.
    fn flush<S: ByteStream>(&mut self, stream: &mut S, timeout: Timeout) -> Result<(), Http2StreamError<S::Error>> {
        let deadline = Deadline::new(timeout);
        // Counted as it goes, so that a frame time runs out on is gone on with, and not begun again.
        while !self.connection.outgoing().is_empty() {
            let count = stream
                .write(self.connection.outgoing(), deadline.remaining())
                .map_err(Http2StreamError::Io)?;
            self.connection.sent(count);
        }
        Ok(())
    }

    /// As `flush`, of what there's room for at the moment.
    fn flush_some<S: ByteStream>(&mut self, stream: &mut S) -> Result<(), Http2StreamError<S::Error>> {
        match self.flush(stream, Timeout::NoWait) {
            Err(Http2StreamError::Io(error)) if S::is_timeout(error) => Ok(()),
            other => other,
        }
    }

    /// Whether there's room for `want` bytes of a body in one frame, once what's waiting has gone as far as it can.
    fn has_room<S: ByteStream>(&mut self, stream: &mut S, want: usize) -> Result<bool, Http2StreamError<S::Error>> {
        if self.connection.data_room() < want {
            self.flush_some(stream)?;
        }
        Ok(self.connection.data_room() >= want)
    }

    /// Waits up to `timeout` for something to change: for more from the peer, which is taken in, or for the last of what's
    /// waiting to go. Neither holds up the other, as the peer can be taking nothing until what it's said has been read.
    fn turn<S: ByteStream>(
        &mut self,
        stream: &mut S,
        handler: &mut impl Handler,
        timeout: Timeout,
    ) -> Result<(), Http2StreamError<S::Error>> {
        let deadline = Deadline::new(timeout);
        loop {
            // While there's something to go it's room for that which is waited for, as a long body wants it soonest.
            let was_going = !self.connection.outgoing().is_empty();
            let left = match self.flush(stream, deadline.at_most(LOOK_AGAIN_MS).remaining()) {
                Ok(()) => None,
                Err(Http2StreamError::Io(error)) if S::is_timeout(error) => Some(error),
                Err(error) => return Err(error),
            };
            // There may be whole frames here that the output had no room to answer.
            if self.take(handler)? {
                return Ok(());
            }
            if self.ended || self.rx_length == RX {
                // There's nothing more to read, or no room for it until some of the output's gone.
                match left {
                    Some(error) if deadline.passed() => return Err(Http2StreamError::Io(error)),
                    None if self.ended && was_going => return Ok(()),
                    None if self.ended => return Err(Http2StreamError::Closed),
                    _ => continue,
                }
            }
            let limit = if was_going {
                Timeout::NoWait
            } else {
                deadline.remaining()
            };
            match stream.read(&mut self.rx[self.rx_length..], limit) {
                Ok(0) => {
                    // That's all from the peer, which may still be reading.
                    self.ended = true;
                    if was_going && left.is_none() {
                        return Ok(());
                    }
                }
                Ok(count) => {
                    self.rx_length += count;
                    self.take(handler)?;
                    return Ok(());
                }
                Err(error) if S::is_timeout(error) && was_going && left.is_none() => return Ok(()),
                Err(error) if S::is_timeout(error) && left.is_some() && !deadline.passed() => {}
                Err(error) => return Err(Http2StreamError::Io(error)),
            }
        }
    }

    /// Takes in what's whole of what's come, answering as it goes: whether there was any.
    fn take<E>(&mut self, handler: &mut impl Handler) -> Result<bool, Http2StreamError<E>> {
        let before = self.rx_length;
        // Taking less than a whole frame's worth means more has to come, or the output's full.
        while self.rx_length > 0 && self.connection.outgoing().len() <= TX / 2 {
            let taken = self.connection.receive(&self.rx[..self.rx_length], handler)?;
            self.rx.copy_within(taken..self.rx_length, 0);
            self.rx_length -= taken;
            if taken == 0 {
                break;
            }
        }
        Ok(self.rx_length != before)
    }
}

/// What a server's application does with requests.
pub trait Service {
    /// A field of a request's head, `:method` and `:path` among them, or of its trailers.
    fn field(&mut self, stream: u32, name: &[u8], value: &[u8]);
    /// Some of a request's body.
    fn data(&mut self, stream: u32, data: &[u8]);
    /// The request on `stream` is all here: how to answer it.
    fn respond(&mut self, stream: u32) -> Response;
    /// The response's body from `offset`, as much as fits in `out`: how much that was. Asked for exactly
    /// `Response::length` in all.
    fn body(&mut self, stream: u32, offset: usize, out: &mut [u8]) -> usize;
    /// The stream's been reset, by the peer or for something wrong with it, and won't be answered.
    fn reset(&mut self, _stream: u32, _code: ErrorCode) {}
}

/// A response's head.
#[derive(Clone, Copy, Debug)]
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    /// The body's length, as `content-length` too.
    pub length: usize,
}

/// What a connection served.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ServeStats {
    pub requests: u32,
    /// The most streams it answered at once.
    pub most_at_once: usize,
    pub resets: u32,
}

/// Streams whose requests are all in, waiting to be answered, and those being answered.
struct ServerSide<'s, T: Service> {
    service: &'s mut T,
    ready: [u32; STREAMS],
    stats: ServeStats,
}

impl<T: Service> ServerSide<'_, T> {
    fn forget(&mut self, stream: u32) {
        for slot in self.ready.iter_mut().filter(|slot| **slot == stream) {
            *slot = 0;
        }
    }
}

impl<T: Service> Handler for ServerSide<'_, T> {
    fn field(&mut self, stream: u32, name: &[u8], value: &[u8]) {
        self.service.field(stream, name, value);
    }

    fn headers(&mut self, stream: u32, end_stream: bool) {
        if end_stream {
            self.data(stream, &[], true);
        }
    }

    fn data(&mut self, stream: u32, data: &[u8], end_stream: bool) {
        if !data.is_empty() {
            self.service.data(stream, data);
        }
        if end_stream && let Some(slot) = self.ready.iter_mut().find(|slot| **slot == 0) {
            *slot = stream;
        }
    }

    fn reset(&mut self, stream: u32, code: ErrorCode) {
        self.forget(stream);
        self.stats.resets += 1;
        self.service.reset(stream, code);
    }
}

/// A response going out.
#[derive(Clone, Copy)]
struct Outgoing {
    stream: u32,
    offset: usize,
    length: usize,
}

/// Serves one connection until the client closes it or goes away, or goes quiet for `idle`: the preface,
/// requests on as many streams at once as `STREAMS`, each answered by `service`.
pub fn serve<S: ByteStream>(
    stream: &mut S,
    service: &mut impl Service,
    idle: Timeout,
) -> Result<ServeStats, Http2StreamError<S::Error>> {
    let mut session = Session::new(true).map_err(|()| Http2StreamError::NoMemory)?;
    let mut side = ServerSide {
        service,
        ready: [0; STREAMS],
        stats: ServeStats::default(),
    };
    let mut outgoing: [Option<Outgoing>; STREAMS] = [None; STREAMS];
    loop {
        // Heads for what's ready.
        for at in 0..STREAMS {
            let id = side.ready[at];
            if id == 0 {
                continue;
            }
            let Some(free) = outgoing.iter().position(Option::is_none) else {
                break;
            };
            if session.connection.stream_state(id) == StreamState::Closed {
                side.ready[at] = 0;
                continue;
            }
            let response = side.service.respond(id);
            let mut status = [0u8; 3];
            let mut value = response.status;
            for digit in status.iter_mut().rev() {
                *digit = b'0' + (value % 10) as u8;
                value /= 10;
            }
            let mut length = [0u8; 20];
            let length = decimal(response.length, &mut length);
            let fields: [(&[u8], &[u8]); 3] = [
                (b":status", &status),
                (b"content-type", response.content_type.as_bytes()),
                (b"content-length", length),
            ];
            match session.connection.send_headers(id, &fields, response.length == 0) {
                Err(Http2Error::Busy) => break,
                other => other?,
            }
            side.ready[at] = 0;
            side.stats.requests += 1;
            if response.length > 0 {
                outgoing[free] = Some(Outgoing {
                    stream: id,
                    offset: 0,
                    length: response.length,
                });
            }
        }
        side.stats.most_at_once = side.stats.most_at_once.max(outgoing.iter().flatten().count());
        // Bodies, each as far as its windows go.
        let mut progressed = false;
        for slot in outgoing.iter_mut() {
            let Some(going) = slot else { continue };
            if session.connection.stream_state(going.stream) == StreamState::Closed {
                *slot = None;
                continue;
            }
            while going.offset < going.length {
                let window = session.connection.send_window(going.stream).max(0) as usize;
                let want = CHUNK.min(going.length - going.offset).min(window);
                // All that's asked of the service has room to go, so that none of it's asked for twice.
                if want == 0 || !session.has_room(stream, want)? {
                    break;
                }
                let count = side
                    .service
                    .body(going.stream, going.offset, &mut session.chunk[..want]);
                let last = going.offset + count == going.length;
                let sent = session
                    .connection
                    .send_data(going.stream, &session.chunk[..count], last)?;
                going.offset += sent;
                progressed |= sent > 0;
                if sent == 0 || count == 0 {
                    break;
                }
            }
            if going.offset == going.length {
                *slot = None;
            }
        }
        let waiting = outgoing.iter().any(Option::is_some) || side.ready.iter().any(|id| *id != 0);
        if !waiting && session.connection.peer_goaway().is_some() && session.connection.outgoing().is_empty() {
            return Ok(side.stats);
        }
        let timeout = if progressed { Timeout::NoWait } else { idle };
        match session.turn(stream, &mut side, timeout) {
            Ok(()) => {}
            Err(Http2StreamError::Io(error)) if progressed && S::is_timeout(error) => {}
            Err(Http2StreamError::Closed) if !waiting && session.connection.outgoing().is_empty() => {
                return Ok(side.stats);
            }
            Err(error) => return Err(error),
        }
    }
}

/// `value` in decimal at the end of `out`.
fn decimal(mut value: usize, out: &mut [u8; 20]) -> &[u8] {
    let mut at = out.len();
    loop {
        at -= 1;
        out[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            return &out[at..];
        }
    }
}

/// What a client's application hears of its responses.
pub trait Responses {
    /// A field of a response's head, `:status` among them, or of its trailers.
    fn field(&mut self, stream: u32, name: &[u8], value: &[u8]);
    /// Some of a response's body.
    fn data(&mut self, stream: u32, data: &[u8]);
    /// The response on `stream` is all here.
    fn done(&mut self, stream: u32);
    /// The stream's been reset, and has no more of a response to come.
    fn reset(&mut self, stream: u32, code: ErrorCode);
}

struct ClientSide<'r, R: Responses> {
    responses: &'r mut R,
    finished: [u32; STREAMS],
}

impl<R: Responses> ClientSide<'_, R> {
    fn finish(&mut self, stream: u32) {
        if let Some(slot) = self.finished.iter_mut().find(|slot| **slot == 0) {
            *slot = stream;
        }
    }
}

impl<R: Responses> Handler for ClientSide<'_, R> {
    fn field(&mut self, stream: u32, name: &[u8], value: &[u8]) {
        self.responses.field(stream, name, value);
    }

    fn headers(&mut self, stream: u32, end_stream: bool) {
        if end_stream {
            self.responses.done(stream);
            self.finish(stream);
        }
    }

    fn data(&mut self, stream: u32, data: &[u8], end_stream: bool) {
        if !data.is_empty() {
            self.responses.data(stream, data);
        }
        if end_stream {
            self.responses.done(stream);
            self.finish(stream);
        }
    }

    fn reset(&mut self, stream: u32, code: ErrorCode) {
        self.responses.reset(stream, code);
        self.finish(stream);
    }
}

/// A request in flight: its stream, and the body still to send.
#[derive(Clone, Copy)]
struct Request<'b> {
    stream: u32,
    body: &'b [u8],
    sent: usize,
}

/// An HTTP/2 client of one connection, by prior knowledge or after ALPN's `h2`: requests go out with
/// `request`, as many at once as the server allows, and `finish` sees them all answered.
pub struct Client<'b, S: ByteStream> {
    stream: S,
    session: Session,
    requests: [Option<Request<'b>>; STREAMS],
}

impl<'b, S: ByteStream> Client<'b, S> {
    /// Starts with the preface and SETTINGS, and waits for the server's.
    pub fn new(stream: S, timeout: Timeout) -> Result<Self, Http2StreamError<S::Error>> {
        let session = Session::new(false).map_err(|()| Http2StreamError::NoMemory)?;
        let mut client = Self {
            stream,
            session,
            requests: [None; STREAMS],
        };
        while !client.session.connection.is_open() {
            client.session.turn(&mut client.stream, &mut Nobody, timeout)?;
        }
        client.session.flush_some(&mut client.stream)?;
        Ok(client)
    }

    /// The server's SETTINGS_MAX_CONCURRENT_STREAMS, as it said.
    pub fn server_streams(&self) -> u32 {
        self.session.connection.peer_settings().max_concurrent_streams
    }

    /// Sends a request's head, and its body as the windows let it, by `finish`: its stream.
    pub fn request(
        &mut self,
        method: &str,
        authority: &str,
        path: &str,
        scheme: &str,
        body: &'b [u8],
    ) -> Result<u32, Http2StreamError<S::Error>> {
        let slot = self
            .requests
            .iter()
            .position(Option::is_none)
            .ok_or(Http2StreamError::Http2(Http2Error::NoStream))?;
        let fields: [(&[u8], &[u8]); 4] = [
            (b":method", method.as_bytes()),
            (b":scheme", scheme.as_bytes()),
            (b":path", path.as_bytes()),
            (b":authority", authority.as_bytes()),
        ];
        let stream = loop {
            match self.session.connection.open(&fields, body.is_empty()) {
                Err(Http2Error::Busy) => self.session.flush(&mut self.stream, Timeout::Forever)?,
                other => break other?,
            }
        };
        self.requests[slot] = Some(Request { stream, body, sent: 0 });
        Ok(stream)
    }

    /// Sends the requests' bodies and reads responses until every request's been answered or reset, waiting
    /// up to `timeout` at a time for the server.
    pub fn finish(
        &mut self,
        responses: &mut impl Responses,
        timeout: Timeout,
    ) -> Result<(), Http2StreamError<S::Error>> {
        let mut side = ClientSide {
            responses,
            finished: [0; STREAMS],
        };
        while self.requests.iter().any(Option::is_some) {
            let mut progressed = false;
            for slot in self.requests.iter_mut() {
                let Some(request) = slot else { continue };
                while request.sent < request.body.len() {
                    // Whole frames, however little there's room for at a time.
                    let window = self.session.connection.send_window(request.stream).max(0) as usize;
                    let want = CHUNK.min(request.body.len() - request.sent).min(window);
                    if want == 0 || !self.session.has_room(&mut self.stream, want)? {
                        break;
                    }
                    let sent =
                        self.session
                            .connection
                            .send_data(request.stream, &request.body[request.sent..], true)?;
                    request.sent += sent;
                    progressed |= sent > 0;
                }
            }
            let result = self.session.turn(
                &mut self.stream,
                &mut side,
                if progressed { Timeout::NoWait } else { timeout },
            );
            // Before anything that can fail, as nothing says it again.
            for finished in side.finished.iter_mut().filter(|id| **id != 0) {
                for slot in self.requests.iter_mut() {
                    if slot.is_some_and(|request| request.stream == *finished) {
                        *slot = None;
                    }
                }
                *finished = 0;
            }
            match result {
                Err(Http2StreamError::Io(error)) if progressed && S::is_timeout(error) => {}
                other => other?,
            }
        }
        // What there's no room for now goes with the next call.
        self.session.flush_some(&mut self.stream)
    }

    /// Sends a PING and waits for its acknowledgment.
    pub fn ping(&mut self, timeout: Timeout) -> Result<(), Http2StreamError<S::Error>> {
        let before = self.session.connection.pings_acknowledged();
        self.session.connection.ping(*b"hermes!!")?;
        while self.session.connection.pings_acknowledged() == before {
            self.session.turn(&mut self.stream, &mut Nobody, timeout)?;
        }
        Ok(())
    }

    /// Says GOAWAY with NO_ERROR and hands back the stream, which the caller closes.
    pub fn close(mut self, timeout: Timeout) -> Result<S, Http2StreamError<S::Error>> {
        self.session.connection.goaway(ErrorCode::NoError);
        self.session.flush(&mut self.stream, timeout)?;
        Ok(self.stream)
    }
}

/// A handler for when nothing's expected but SETTINGS and PINGs.
struct Nobody;

impl Handler for Nobody {
    fn field(&mut self, _stream: u32, _name: &[u8], _value: &[u8]) {}
    fn headers(&mut self, _stream: u32, _end_stream: bool) {}
    fn data(&mut self, _stream: u32, _data: &[u8], _end_stream: bool) {}
    fn reset(&mut self, _stream: u32, _code: ErrorCode) {}
}
