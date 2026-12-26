//! A WebSocket client, after Zephyr's `net/lib/websocket`, on a TCP stream, with the framing from kcore. A
//! message arriving in several frames comes out as those frames, each saying if it's the last. Pings get
//! answered, and a close is answered and then said to whoever's reading.

use super::socket::{SocketError, TcpStream};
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

/// A connection, with buffers of `N` bytes each way, as long as the longest frame that's going to be seen.
pub struct WebSocket<const N: usize> {
    stream: TcpStream,
    rx: [u8; N],
    used: usize,
    handed_over: usize,
    tx: [u8; N],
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
        let mut random = [0; 16];
        crate::random::fill(&mut random);
        let key = encode_key(&random);
        let mut client = Self {
            stream,
            rx: [0; N],
            used: 0,
            handed_over: 0,
            tx: [0; N],
            fragments: Fragments::default(),
            state: State::Open,
        };
        let length = encode_handshake(&mut client.tx, host, path, &key)?;
        client.stream.write_all(&client.tx[..length], deadline.remaining())?;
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

    fn send_frame(&mut self, opcode: u8, data: &[u8], deadline: Deadline) -> Result<(), WebSocketError> {
        let length = encode_frame(&mut self.tx, opcode, random_mask(), data)?;
        self.stream.write_all(&self.tx[..length], deadline.remaining())?;
        Ok(())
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
                let count = self.stream.read(&mut self.rx[self.used..], deadline.remaining())?;
                if count == 0 {
                    self.state = State::Closed;
                    return Err(WebSocketError::Closed);
                }
                self.used += count;
                continue;
            };
            self.handed_over = consumed;
            match opcode {
                OPCODE_PING => {
                    // It's no more than 125, as has been checked.
                    control[..length].copy_from_slice(&self.rx[start..start + length]);
                    self.send_frame(OPCODE_PONG, &control[..length], deadline)?;
                }
                OPCODE_PONG => {}
                OPCODE_CLOSE => {
                    // The answer to this end's own, if that has gone, and not to be answered in turn.
                    let asked = self.state == State::Open;
                    self.state = State::Closed;
                    if asked {
                        control[..length].copy_from_slice(&self.rx[start..start + length]);
                        let _ = self.send_frame(OPCODE_CLOSE, &control[..length], deadline);
                    }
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

    /// Says it's over, and waits for that to be agreed to, unless the server said so first.
    pub fn close(mut self, timeout: Timeout) -> Result<(), WebSocketError> {
        if self.state == State::Closed {
            return Ok(());
        }
        let deadline = Deadline::new(timeout);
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
