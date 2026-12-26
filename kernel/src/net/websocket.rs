//! A WebSocket client, after Zephyr's `net/lib/websocket`, on a TCP stream, with the framing from kcore. A
//! message arriving in several frames comes out as those frames, each saying if it's the last. Pings get
//! answered, and a close is answered and then said to whoever's reading.
//!
//! A frame that time runs out on part way is finished by the next call, whatever that's for, as the server would take
//! anything else for the rest of it. So what `send_text` has timed out on may still arrive.

use super::socket::{SocketError, TcpStream};
use super::stream::{ByteStream, Outgoing};
use crate::net::Deadline;
use crate::time::Timeout;
use core::net::SocketAddr;
use hermes_kcore::net::http::ResponseHead;
use hermes_kcore::net::websocket::{
    Fragments, OPCODE_BINARY, OPCODE_CLOSE, OPCODE_PING, OPCODE_PONG, OPCODE_TEXT, WsError, check_handshake,
    decode_frame, encode_frame, encode_handshake, encode_key,
};

/// Why something didn't work.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WebSocketError {
    Socket(SocketError),
    /// It isn't WebSocket: from the server, or a frame too long for the buffers.
    Protocol(WsError),
    /// The server didn't agree to this.
    Refused,
    /// The connection has ended.
    Closed,
}

impl WebSocketError {
    /// Whether it's only that time ran out.
    fn is_timeout(self) -> bool {
        matches!(self, Self::Socket(SocketError::TimedOut | SocketError::WouldBlock))
    }
}

impl From<SocketError> for WebSocketError {
    fn from(error: SocketError) -> Self {
        Self::Socket(error)
    }
}

impl From<WsError> for WebSocketError {
    fn from(error: WsError) -> Self {
        Self::Protocol(error)
    }
}

/// What came, with its data in the client's buffer until the next call.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Received<'a> {
    /// Whether the message it's of is text, by its first frame. Whether it's UTF-8 is for the reader to see.
    pub text: bool,
    /// Whether it's the end of a message.
    pub last: bool,
    pub data: &'a [u8],
}

/// Who has said it's over. Each end says so once, and neither sends data after (RFC 6455 §5.5.1).
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Open,
    /// This end has, and a ping is still to be answered until the other has too (§5.5.2).
    Closing,
    /// Both have, or the stream's ended.
    Closed,
}

/// A connection, with buffers of `N` bytes each way, as long as the longest frame that's going to be seen. It's over TCP
/// unless it says otherwise.
pub struct WebSocket<const N: usize, S = TcpStream> {
    stream: S,
    rx: [u8; N],
    used: usize,
    handed_over: usize,
    tx: Outgoing<N>,
    fragments: Fragments,
    state: State,
}

fn random_mask() -> [u8; 4] {
    let mut mask = [0; 4];
    crate::random::fill(&mut mask);
    mask
}

impl<const N: usize> WebSocket<N> {
    /// Connects and does the handshake.
    pub fn connect(server: SocketAddr, host: &str, path: &str, timeout: Timeout) -> Result<Self, WebSocketError> {
        let deadline = Deadline::new(timeout);
        let stream = TcpStream::connect(server, deadline.remaining())?;
        Self::start(stream, host, path, deadline)
    }
}

impl<const N: usize, S: ByteStream> WebSocket<N, S>
where
    WebSocketError: From<S::Error>,
{
    /// As [`WebSocket::connect`], over a stream there already is, to a server that's heard nothing on it.
    pub fn connect_over(stream: S, host: &str, path: &str, timeout: Timeout) -> Result<Self, WebSocketError> {
        Self::start(stream, host, path, Deadline::new(timeout))
    }

    fn start(stream: S, host: &str, path: &str, deadline: Deadline) -> Result<Self, WebSocketError> {
        let mut random = [0; 16];
        crate::random::fill(&mut random);
        let key = encode_key(&random);
        let mut client = Self {
            stream,
            rx: [0; N],
            used: 0,
            handed_over: 0,
            tx: Outgoing::new(),
            fragments: Fragments::default(),
            state: State::Open,
        };
        client.tx.put(|out| encode_handshake(out, host, path, &key))?;
        client.tx.send(&mut client.stream, deadline)?;
        loop {
            if let Some(end) = client.rx[..client.used].windows(4).position(|w| w == b"\r\n\r\n") {
                let head = ResponseHead::parse(&client.rx[..end + 4])
                    .map_err(|_| WebSocketError::Refused)?
                    .ok_or(WebSocketError::Refused)?;
                if !check_handshake(&head, &key) {
                    return Err(WebSocketError::Refused);
                }
                client.handed_over = end + 4;
                return Ok(client);
            }
            if client.used == N {
                return Err(WebSocketError::Protocol(WsError::TooLong));
            }
            let count = client
                .stream
                .read(&mut client.rx[client.used..], deadline.remaining())?;
            if count == 0 {
                return Err(WebSocketError::Refused);
            }
            client.used += count;
        }
    }

    /// Sends a frame, once what's before it has gone.
    fn send_frame(&mut self, opcode: u8, data: &[u8], deadline: Deadline) -> Result<(), WebSocketError> {
        self.tx.send(&mut self.stream, deadline)?;
        self.tx.put(|out| encode_frame(out, opcode, random_mask(), data))?;
        Ok(self.tx.send(&mut self.stream, deadline)?)
    }

    /// Has the answer to something go as soon as it can, behind what's still to go, without waiting for it. If there's no
    /// room for it there, waits for that, and says so, for whoever asks to try again.
    fn answer(&mut self, opcode: u8, data: &[u8], deadline: Deadline) -> Result<bool, WebSocketError> {
        match self.tx.put(|out| encode_frame(out, opcode, random_mask(), data)) {
            Err(WsError::TooLong) if !self.tx.is_empty() => {
                self.tx.send(&mut self.stream, deadline)?;
                return Ok(false);
            }
            other => other?,
        }
        self.tx.send_some(&mut self.stream)?;
        Ok(true)
    }

    /// What the application sends, which is nothing once it's over.
    fn send(&mut self, opcode: u8, data: &[u8], timeout: Timeout) -> Result<(), WebSocketError> {
        if self.state != State::Open {
            return Err(WebSocketError::Closed);
        }
        self.send_frame(opcode, data, Deadline::new(timeout))
    }

    pub fn send_text(&mut self, text: &str, timeout: Timeout) -> Result<(), WebSocketError> {
        self.send(OPCODE_TEXT, text.as_bytes(), timeout)
    }

    pub fn send_binary(&mut self, data: &[u8], timeout: Timeout) -> Result<(), WebSocketError> {
        self.send(OPCODE_BINARY, data, timeout)
    }

    /// Asks the server if it's there. A pong, when it comes, is just seen and let go of.
    pub fn ping(&mut self, data: &[u8], timeout: Timeout) -> Result<(), WebSocketError> {
        self.send(OPCODE_PING, data, timeout)
    }

    /// Waits for data, dealing with anything else as it comes. Being closed by the server is [`WebSocketError::Closed`],
    /// from then on, and for what's sent.
    pub fn receive(&mut self, timeout: Timeout) -> Result<Received<'_>, WebSocketError> {
        let deadline = Deadline::new(timeout);
        let mut control = [0; 125];
        if self.state == State::Closed {
            return Err(WebSocketError::Closed);
        }
        loop {
            self.rx.copy_within(self.handed_over..self.used, 0);
            self.used -= self.handed_over;
            self.handed_over = 0;
            let found = decode_frame(&self.rx[..self.used])?.map(|(frame, consumed)| {
                let length = frame.payload.len();
                let start = consumed - length;
                (frame.opcode, frame.fin, start, length, consumed)
            });
            let Some((opcode, fin, start, length, consumed)) = found else {
                if self.used == N {
                    return Err(WebSocketError::Protocol(WsError::TooLong));
                }
                let count = self.tx.read(&mut self.stream, &mut self.rx[self.used..], deadline)?;
                if count == 0 {
                    self.state = State::Closed;
                    return Err(WebSocketError::Closed);
                }
                self.used += count;
                continue;
            };
            // A close is the answer to this end's own, if that has gone, and not to be answered in turn.
            let answer = match opcode {
                OPCODE_PING => Some(OPCODE_PONG),
                OPCODE_CLOSE if self.state == State::Open => Some(OPCODE_CLOSE),
                _ => None,
            };
            if let Some(answer) = answer {
                // It's no more than 125, as has been checked. What isn't answered yet stays in the buffer.
                control[..length].copy_from_slice(&self.rx[start..start + length]);
                match self.answer(answer, &control[..length], deadline) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    // A server that's closing may be gone before it's answered, and has closed all the same.
                    Err(error) if opcode == OPCODE_CLOSE && !error.is_timeout() => {}
                    Err(error) => return Err(error),
                }
            }
            self.handed_over = consumed;
            match opcode {
                OPCODE_PING | OPCODE_PONG => {}
                OPCODE_CLOSE => {
                    self.state = State::Closed;
                    let _ = self.tx.send(&mut self.stream, deadline);
                    return Err(WebSocketError::Closed);
                }
                _ => {
                    return Ok(Received {
                        text: self.fragments.next(opcode, fin)?,
                        last: fin,
                        data: &self.rx[start..start + length],
                    });
                }
            }
        }
    }

    /// Says it's over, and waits for that to be agreed to. If the server said so first, it's only for what's left of the
    /// answer to that to go.
    pub fn close(mut self, timeout: Timeout) -> Result<(), WebSocketError> {
        let deadline = Deadline::new(timeout);
        if self.state == State::Closed {
            let _ = self.tx.send(&mut self.stream, deadline);
            return Ok(());
        }
        self.send_frame(OPCODE_CLOSE, &1000u16.to_be_bytes(), deadline)?;
        self.state = State::Closing;
        loop {
            match self.receive(deadline.remaining()) {
                Ok(_) => {}
                Err(WebSocketError::Closed) => return Ok(()),
                Err(other) => return Err(other),
            }
        }
    }
}
