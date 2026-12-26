//! What HTTP and MQTT run over: a TCP stream, or TLS on one.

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
}
