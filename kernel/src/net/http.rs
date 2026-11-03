//! HTTP/1.1, after Zephyr's `net/lib/http`: a client and a server, one exchange per connection, with
//! the framing from kcore. Keep-alive and pipelining aren't here, nor anything of HTTP/2. With
//! `CONFIG_NET_TLS` the client has `request_tls`, which is HTTPS; the server has no TLS.

use super::socket::{SocketError, TcpStream};
use super::stream::ByteStream;
use crate::net::Deadline;
use crate::time::Timeout;
use core::fmt::Write;
use hermes_kcore::net::http::HttpError;
#[cfg(CONFIG_HTTP_SERVER)]
use hermes_kcore::net::http::RequestHead;
#[cfg(CONFIG_HTTP_CLIENT)]
use hermes_kcore::net::http::{ChunkedDecoder, ResponseHead};

/// The most a head can be.
const MAX_HEAD: usize = 2048;

/// Why something didn't work.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExchangeError {
    Socket(SocketError),
    /// What came isn't HTTP.
    Http(HttpError),
    /// There's more to it than fits in the buffer.
    TooLong,
    /// It ended before it should.
    Truncated,
    /// TLS, or the connection under it.
    #[cfg(CONFIG_NET_TLS)]
    Tls(super::tls::TlsStreamError),
}

impl From<SocketError> for ExchangeError {
    fn from(error: SocketError) -> Self {
        Self::Socket(error)
    }
}

#[cfg(CONFIG_NET_TLS)]
impl From<super::tls::TlsStreamError> for ExchangeError {
    fn from(error: super::tls::TlsStreamError) -> Self {
        Self::Tls(error)
    }
}

impl From<HttpError> for ExchangeError {
    fn from(error: HttpError) -> Self {
        Self::Http(error)
    }
}

/// Reads up to the end of a head, and returns how much was read in all, some of which may be past it.
fn read_head<S: ByteStream>(
    stream: &mut S,
    head: &mut [u8; MAX_HEAD],
    deadline: Deadline,
) -> Result<usize, ExchangeError>
where
    ExchangeError: From<S::Error>,
{
    let mut used = 0;
    loop {
        if head[..used].windows(4).any(|window| window == b"\r\n\r\n") {
            return Ok(used);
        }
        if used == head.len() {
            return Err(ExchangeError::TooLong);
        }
        let count = stream.read(&mut head[used..], deadline.remaining())?;
        if count == 0 {
            return Err(ExchangeError::Truncated);
        }
        used += count;
    }
}

/// A line's worth of text into a buffer, with no allocator to do it, then sent.
struct Writer<'a> {
    buffer: &'a mut [u8],
    used: usize,
}

impl Write for Writer<'_> {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = self.used + text.len();
        self.buffer
            .get_mut(self.used..end)
            .ok_or(core::fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.used = end;
        Ok(())
    }
}

/// Whether what's about to go in a head would stop it being the head it's meant to be.
fn is_clean(text: &str) -> bool {
    !text.contains(['\r', '\n'])
}

#[cfg(CONFIG_HTTP_CLIENT)]
struct Body<'a> {
    out: &'a mut [u8],
    filled: usize,
}

#[cfg(CONFIG_HTTP_CLIENT)]
impl Body<'_> {
    fn put(&mut self, data: &[u8]) -> Result<(), ExchangeError> {
        let end = self.filled + data.len();
        self.out
            .get_mut(self.filled..end)
            .ok_or(ExchangeError::TooLong)?
            .copy_from_slice(data);
        self.filled = end;
        Ok(())
    }
}

/// How a request came out.
#[cfg(CONFIG_HTTP_CLIENT)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Response {
    pub status: u16,
    /// How much of the buffer the body filled.
    pub length: usize,
}

/// Makes a request of `host` at `server`, with the body in `body` and what comes back going in `out`. A
/// response too long for that is an error. There's only ever one exchange on a connection.
#[cfg(CONFIG_HTTP_CLIENT)]
pub fn request(
    server: core::net::SocketAddr,
    method: &str,
    host: &str,
    path: &str,
    body: &[u8],
    out: &mut [u8],
    timeout: Timeout,
) -> Result<Response, ExchangeError> {
    if !is_clean(method) || !is_clean(host) || !is_clean(path) || path.contains(' ') || !path.starts_with('/') {
        return Err(ExchangeError::Http(HttpError::Malformed));
    }
    let deadline = Deadline::new(timeout);
    let mut stream = TcpStream::connect(server, deadline.remaining())?;
    exchange(&mut stream, method, host, path, body, out, deadline)
}

/// As [`request`], over TLS: HTTPS. The host is the name the certificate has to be for.
#[cfg(all(CONFIG_HTTP_CLIENT, CONFIG_NET_TLS))]
pub fn request_tls(
    server: core::net::SocketAddr,
    tls: super::tls::ClientConfig<'_>,
    method: &str,
    path: &str,
    body: &[u8],
    out: &mut [u8],
    timeout: Timeout,
) -> Result<Response, ExchangeError> {
    let host = tls.server_name;
    if !is_clean(method) || !is_clean(host) || !is_clean(path) || path.contains(' ') || !path.starts_with('/') {
        return Err(ExchangeError::Http(HttpError::Malformed));
    }
    let deadline = Deadline::new(timeout);
    let mut stream = super::tls::TlsStream::connect(server, tls, deadline.remaining())?;
    let response = exchange(&mut stream, method, host, path, body, out, deadline)?;
    // The server's close_notify has already been read, or the body would have been truncated.
    let _ = stream.close(Timeout::from_millis(100));
    Ok(response)
}

/// One request and its response, on a stream that's connected.
#[cfg(CONFIG_HTTP_CLIENT)]
fn exchange<S: ByteStream>(
    stream: &mut S,
    method: &str,
    host: &str,
    path: &str,
    body: &[u8],
    out: &mut [u8],
    deadline: Deadline,
) -> Result<Response, ExchangeError>
where
    ExchangeError: From<S::Error>,
{
    let mut head = [0; MAX_HEAD];
    let mut writer = Writer {
        buffer: &mut head,
        used: 0,
    };
    write!(
        writer,
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .map_err(|_| ExchangeError::TooLong)?;
    let used = writer.used;
    stream.write_all(&head[..used], deadline.remaining())?;
    stream.write_all(body, deadline.remaining())?;
    let used = read_head(stream, &mut head, deadline)?;
    let parsed = ResponseHead::parse(&head[..used])?.ok_or(ExchangeError::Truncated)?;
    let status = parsed.status;
    let chunked = parsed.headers.is_chunked();
    let length = parsed.headers.content_length()?;
    let extra = &head[parsed.length..used];
    let mut body = Body { out, filled: 0 };
    if chunked {
        read_chunked(stream, extra, &mut body, deadline)?;
    } else if status == 204 || status == 304 {
        // These never have a body, whatever it says.
    } else {
        read_plain(stream, extra, length, &mut body, deadline)?;
    }
    Ok(Response {
        status,
        length: body.filled,
    })
}

#[cfg(CONFIG_HTTP_CLIENT)]
fn read_chunked<S: ByteStream>(
    stream: &mut S,
    extra: &[u8],
    body: &mut Body<'_>,
    deadline: Deadline,
) -> Result<(), ExchangeError>
where
    ExchangeError: From<S::Error>,
{
    let mut decoder = ChunkedDecoder::new();
    let mut take = |decoder: &mut ChunkedDecoder, mut piece: &[u8]| -> Result<(), ExchangeError> {
        while !piece.is_empty() && !decoder.is_done() {
            let decoded = decoder.feed(piece)?;
            body.put(&piece[decoded.data.0..decoded.data.1])?;
            piece = &piece[decoded.consumed..];
        }
        Ok(())
    };
    take(&mut decoder, extra)?;
    let mut buffer = [0; 1024];
    while !decoder.is_done() {
        let count = stream.read(&mut buffer, deadline.remaining())?;
        if count == 0 {
            return Err(ExchangeError::Truncated);
        }
        take(&mut decoder, &buffer[..count])?;
    }
    Ok(())
}

#[cfg(CONFIG_HTTP_CLIENT)]
fn read_plain<S: ByteStream>(
    stream: &mut S,
    extra: &[u8],
    length: Option<usize>,
    body: &mut Body<'_>,
    deadline: Deadline,
) -> Result<(), ExchangeError>
where
    ExchangeError: From<S::Error>,
{
    let first = length.map_or(extra.len(), |total| total.min(extra.len()));
    body.put(&extra[..first])?;
    let mut buffer = [0; 1024];
    loop {
        let wanted = match length {
            Some(total) if body.filled >= total => return Ok(()),
            Some(total) => (total - body.filled).min(buffer.len()),
            None => buffer.len(),
        };
        let count = stream.read(&mut buffer[..wanted], deadline.remaining())?;
        if count == 0 {
            // Only one with no length is meant to end like this.
            return if length.is_some() {
                Err(ExchangeError::Truncated)
            } else {
                Ok(())
            };
        }
        body.put(&buffer[..count])?;
    }
}

/// A request that's come to a server, with its head and body in `Server`'s buffers.
#[cfg(CONFIG_HTTP_SERVER)]
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub method: &'a str,
    pub target: &'a str,
    pub head: RequestHead<'a>,
    pub body: &'a [u8],
}

/// What a handler has to say back.
#[cfg(CONFIG_HTTP_SERVER)]
#[derive(Clone, Copy, Debug)]
pub struct Answer<'a> {
    pub status: u16,
    pub reason: &'a str,
    pub content_type: &'a str,
    pub body: &'a [u8],
}

/// Takes one connection from a listener, reads a request of at most `body.len()` bytes into `body`, gives it to
/// `handler` with `reply` to put what it's making up in, and sends what it says. A request it can't make sense
/// of gets a 400, and one too long a 413.
#[cfg(CONFIG_HTTP_SERVER)]
pub fn serve_one(
    listener: &super::socket::TcpListener,
    body: &mut [u8],
    reply: &mut [u8],
    handler: impl for<'a> FnOnce(&Request<'a>, &'a mut [u8]) -> Answer<'a>,
    timeout: Timeout,
) -> Result<(), ExchangeError> {
    let deadline = Deadline::new(timeout);
    let (mut stream, _) = listener.accept(deadline.remaining())?;
    let mut head = [0; MAX_HEAD];
    let used = match read_head(&mut stream, &mut head, deadline) {
        Ok(used) => used,
        Err(ExchangeError::TooLong) => {
            return send_answer(&mut stream, &plain(431, "Request Header Fields Too Large"), deadline);
        }
        Err(other) => return Err(other),
    };
    let Ok(Some(parsed)) = RequestHead::parse(&head[..used]) else {
        return send_answer(&mut stream, &plain(400, "Bad Request"), deadline);
    };
    let Ok(length) = parsed.headers.content_length() else {
        return send_answer(&mut stream, &plain(400, "Bad Request"), deadline);
    };
    // A body that doesn't say how long it is can't be told from what's next. Without keep-alive that's no
    // risk to anyone, but there's also no way of reading it, as this only ever takes the one way.
    if parsed.headers.is_chunked() {
        return send_answer(&mut stream, &plain(501, "Not Implemented"), deadline);
    }
    let length = length.unwrap_or(0);
    if length > body.len() {
        return send_answer(&mut stream, &plain(413, "Content Too Large"), deadline);
    }
    let extra = &head[parsed.length..used];
    let first = extra.len().min(length);
    body[..first].copy_from_slice(&extra[..first]);
    if stream.read_full(&mut body[first..length], deadline.remaining())? != length - first {
        return Err(ExchangeError::Truncated);
    }
    let request = Request {
        method: parsed.method,
        target: parsed.target,
        head: parsed,
        body: &body[..length],
    };
    let answer = handler(&request, reply);
    send_answer(&mut stream, &answer, deadline)
}

#[cfg(CONFIG_HTTP_SERVER)]
fn plain(status: u16, reason: &'static str) -> Answer<'static> {
    Answer {
        status,
        reason,
        content_type: "text/plain",
        body: reason.as_bytes(),
    }
}

#[cfg(CONFIG_HTTP_SERVER)]
fn send_answer(stream: &mut TcpStream, answer: &Answer<'_>, deadline: Deadline) -> Result<(), ExchangeError> {
    if !is_clean(answer.reason) || !is_clean(answer.content_type) {
        return Err(ExchangeError::Http(HttpError::Malformed));
    }
    let mut head = [0; 512];
    let mut writer = Writer {
        buffer: &mut head,
        used: 0,
    };
    write!(
        writer,
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        answer.status,
        answer.reason,
        answer.content_type,
        answer.body.len()
    )
    .map_err(|_| ExchangeError::TooLong)?;
    let used = writer.used;
    stream.write_all(&head[..used], deadline.remaining())?;
    stream.write_all(answer.body, deadline.remaining())?;
    Ok(())
}
