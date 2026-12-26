//! What HTTP, MQTT and WebSocket run over: a TCP stream, or TLS on one.

#[cfg(any(CONFIG_MQTT_LIB, CONFIG_WEBSOCKET_CLIENT))]
use super::Deadline;
use super::socket::{SocketError, TcpStream};
use crate::time::Timeout;

/// A stream of bytes each way, with timeouts.
pub trait ByteStream {
    type Error: Copy + core::fmt::Debug;

    /// As much as there is, up to `out`'s length. `Ok(0)` is the end of the stream.
    fn read(&mut self, out: &mut [u8], timeout: Timeout) -> Result<usize, Self::Error>;

    /// Takes some of `data`, at least a byte if it has any, and says how much. With an error none of it's taken.
    fn write(&mut self, data: &[u8], timeout: Timeout) -> Result<usize, Self::Error>;

    /// Writes all of it, or says why it can't. With an error, some of it may still have gone.
    fn write_all(&mut self, data: &[u8], timeout: Timeout) -> Result<(), Self::Error>;

    /// Says there'll be no more from this end.
    fn shutdown(&mut self, timeout: Timeout) -> Result<(), Self::Error>;

    /// Whether `error` is only a read of `Timeout::NoWait` finding nothing there yet.
    fn is_would_block(error: Self::Error) -> bool;

    /// Whether `error` is only that time ran out, or that there was none.
    fn is_timeout(error: Self::Error) -> bool;
}

impl ByteStream for TcpStream {
    type Error = SocketError;

    fn read(&mut self, out: &mut [u8], timeout: Timeout) -> Result<usize, SocketError> {
        TcpStream::read(self, out, timeout)
    }

    fn write(&mut self, data: &[u8], timeout: Timeout) -> Result<usize, SocketError> {
        TcpStream::write(self, data, timeout)
    }

    fn write_all(&mut self, data: &[u8], timeout: Timeout) -> Result<(), SocketError> {
        TcpStream::write_all(self, data, timeout)
    }

    fn shutdown(&mut self, _timeout: Timeout) -> Result<(), SocketError> {
        TcpStream::shutdown(self)
    }

    fn is_would_block(error: SocketError) -> bool {
        error == SocketError::WouldBlock
    }

    fn is_timeout(error: SocketError) -> bool {
        matches!(error, SocketError::TimedOut | SocketError::WouldBlock)
    }
}

/// How long to wait at a time, in ms, for one of something to read and room for what's still to go, before looking for the
/// other.
#[cfg(any(
    CONFIG_MQTT_LIB,
    CONFIG_WEBSOCKET_CLIENT,
    CONFIG_NET_TLS,
    CONFIG_HTTP2_CLIENT,
    CONFIG_HTTP_SERVER_VERSION_2
))]
pub(super) const LOOK_AGAIN_MS: u64 = 20;

/// The packets a client sends, in a buffer of `N` bytes. Time can run out on one part way, and what's left of it has to
/// go before anything else does, as the other end would take whatever came for the rest of it.
#[cfg(any(CONFIG_MQTT_LIB, CONFIG_WEBSOCKET_CLIENT))]
pub(super) struct Outgoing<const N: usize> {
    bytes: [u8; N],
    used: usize,
    sent: usize,
}

#[cfg(any(CONFIG_MQTT_LIB, CONFIG_WEBSOCKET_CLIENT))]
impl<const N: usize> Outgoing<N> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            used: 0,
            sent: 0,
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.sent == self.used
    }

    /// Puts a packet behind what's still to go. If `encode` hasn't the room for it, nothing's changed.
    pub fn put<E>(&mut self, encode: impl FnOnce(&mut [u8]) -> Result<usize, E>) -> Result<(), E> {
        self.bytes.copy_within(self.sent..self.used, 0);
        self.used -= self.sent;
        self.sent = 0;
        self.used += encode(&mut self.bytes[self.used..])?;
        Ok(())
    }

    /// Sends all of it, or keeps the rest for the next call.
    pub fn send<S: ByteStream>(&mut self, stream: &mut S, deadline: Deadline) -> Result<(), S::Error> {
        while !self.is_empty() {
            self.sent += stream.write(&self.bytes[self.sent..self.used], deadline.remaining())?;
        }
        Ok(())
    }

    /// Sends what there's room for at the moment.
    pub fn send_some<S: ByteStream>(&mut self, stream: &mut S) -> Result<(), S::Error> {
        match self.send(stream, Deadline::new(Timeout::NoWait)) {
            Err(error) if S::is_timeout(error) => Ok(()),
            other => other,
        }
    }

    /// Reads, while what's still to go does as there's room for it. The other end can be waiting for that, or not be taking
    /// any until what it's said has been read.
    pub fn read<S: ByteStream>(
        &mut self,
        stream: &mut S,
        out: &mut [u8],
        deadline: Deadline,
    ) -> Result<usize, S::Error> {
        loop {
            self.send_some(stream)?;
            let limit = if self.is_empty() {
                deadline
            } else {
                deadline.at_most(LOOK_AGAIN_MS)
            };
            match stream.read(out, limit.remaining()) {
                Err(error) if S::is_timeout(error) && !self.is_empty() && !deadline.passed() => {}
                other => return other,
            }
        }
    }
}
