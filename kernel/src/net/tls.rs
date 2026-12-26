//! TLS 1.3 and 1.2 on a TCP stream, after Zephyr's TLS sockets, but as a type of its own: `hermes_crypto::tls`
//! with a `TcpStream` underneath, its buffers on the heap, and its randomness from `hermes::crypto::rng`.
//! Which version is the configuration's suites' (Zephyr's `TLS_CIPHERSUITE_LIST`); the server's name is
//! `TLS_HOSTNAME`'s, and what it's checked against can come from `tls_credentials`' tags
//! (`TLS_SEC_TAG_LIST`), with `PeerVerify` for `TLS_PEER_VERIFY`.
//!
//! ```ignore
//! static ANCHORS: &[&[u8]] = &[include_bytes!("ca.der")];
//! let config = ClientConfig::new("example.test", ANCHORS).at(unix_time);
//! let mut stream = TlsStream::connect(server, config, Timeout::from_millis(10_000))?;
//! stream.write_all(b"hello", Timeout::Forever)?;
//! let count = stream.read(&mut buffer, Timeout::from_millis(1000))?;  // Ok(0) once it's closed
//! stream.close(Timeout::from_millis(1000))?;
//! ```
//!
//! See `hermes_crypto::tls` for what's supported, which is narrow: no RSA certificates, in particular.
//! A certificate's validity is only checked if the configuration has the time, which only the
//! application can know, by SNTP or a real-time clock.

extern crate alloc;

use super::Deadline;
use super::socket::{SocketError, TcpStream};
use super::stream::{ByteStream, LOOK_AGAIN_MS};
use crate::crypto::rng::{self, RngError};
use crate::time::Timeout;
use alloc::boxed::Box;
use alloc::vec;
use core::net::SocketAddr;
pub use hermes_crypto::tls::{
    Alert, BOTH_VERSIONS, CipherSuite, ClientConfig, DEFAULT_SUITES, KeyExchange, PSK_SUITES, PeerVerify, Psk,
    ServerConfig, ServerKey, SignatureScheme, TLS12_SUITES, TlsError, Version,
};
use hermes_crypto::tls::{Buffers, Connection};
pub use hermes_crypto::x509::{Trust, X509Error};

const IN: usize = hermes_config::NET_TLS_IN_BUFFER as usize;
const OUT: usize = hermes_config::NET_TLS_OUT_BUFFER as usize;
const HANDSHAKE: usize = hermes_config::NET_TLS_HANDSHAKE_BUFFER as usize;

/// Why something didn't work.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TlsStreamError {
    /// The connection underneath.
    Socket(SocketError),
    /// TLS itself, which has told the peer, if it could.
    Tls(TlsError),
    /// There's no CSPRNG to make keys with.
    Random(RngError),
    /// No heap for the buffers.
    NoMemory,
    /// The connection ended without the peer's close_notify, so what came may not be all there was.
    Truncated,
}

impl From<SocketError> for TlsStreamError {
    fn from(error: SocketError) -> Self {
        Self::Socket(error)
    }
}

impl From<TlsError> for TlsStreamError {
    fn from(error: TlsError) -> Self {
        Self::Tls(error)
    }
}

/// Without `CONFIG_NET_TLS_SERVER`, the server's half of the handshake isn't built in.
const SERVER: bool = cfg!(CONFIG_NET_TLS_SERVER);

/// A TLS connection over TCP, either end of it.
pub struct TlsStream<'a> {
    tcp: TcpStream,
    tls: Connection<'a, Box<[u8]>, SERVER>,
}

fn buffers() -> Result<Buffers<Box<[u8]>>, TlsStreamError> {
    // An allocation that fails panics, so this asks first, roughly: another thread could get there between.
    let heap = crate::mem::stats();
    if heap.free_bytes < IN + OUT + HANDSHAKE + 256 || heap.largest_free < IN.max(OUT).max(HANDSHAKE) {
        return Err(TlsStreamError::NoMemory);
    }
    Ok(Buffers {
        rx: vec![0; IN].into_boxed_slice(),
        tx: vec![0; OUT].into_boxed_slice(),
        hs: vec![0; HANDSHAKE].into_boxed_slice(),
    })
}

fn random() -> Result<[u8; 64], TlsStreamError> {
    let mut random = [0; 64];
    rng::fill(&mut random).map_err(TlsStreamError::Random)?;
    Ok(random)
}

impl<'a> TlsStream<'a> {
    /// Connects to `server` and makes a TLS client of it.
    pub fn connect(server: SocketAddr, config: ClientConfig<'a>, timeout: Timeout) -> Result<Self, TlsStreamError> {
        let deadline = Deadline::new(timeout);
        let tcp = TcpStream::connect(server, deadline.remaining())?;
        Self::client(tcp, config, deadline.remaining())
    }

    /// A TLS client on a connection there already is.
    pub fn client(tcp: TcpStream, config: ClientConfig<'a>, timeout: Timeout) -> Result<Self, TlsStreamError> {
        let tls = Connection::client(config, random()?, buffers()?)?;
        Self::handshake(tcp, tls, timeout)
    }

    /// A TLS server on a connection that's been accepted.
    #[cfg(CONFIG_NET_TLS_SERVER)]
    pub fn accept(tcp: TcpStream, config: ServerConfig<'a>, timeout: Timeout) -> Result<Self, TlsStreamError> {
        let tls = Connection::server(config, random()?, buffers()?);
        Self::handshake(tcp, tls, timeout)
    }

    fn handshake(
        tcp: TcpStream,
        tls: Connection<'a, Box<[u8]>, SERVER>,
        timeout: Timeout,
    ) -> Result<Self, TlsStreamError> {
        let deadline = Deadline::new(timeout);
        let mut stream = Self { tcp, tls };
        let result = (|| {
            while stream.tls.is_handshaking() {
                stream.flush(deadline)?;
                stream.fill(deadline)?;
            }
            stream.flush(deadline)
        })();
        match result.and(stream.tls.error().map_or(Ok(()), |error| Err(error.into()))) {
            Ok(()) => Ok(stream),
            Err(error) => {
                // An alert may be waiting to tell the peer why. Dropping the stream closes it after.
                let _ = stream.flush(Deadline::new(Timeout::from_millis(100)));
                Err(error)
            }
        }
    }

    /// Sends all that's waiting.
    fn flush(&mut self, deadline: Deadline) -> Result<(), TlsStreamError> {
        while !self.tls.outgoing().is_empty() {
            let count = self.tcp.write(self.tls.outgoing(), deadline.remaining())?;
            self.tls.sent(count);
        }
        Ok(())
    }

    /// As `flush`, of what there's room for at the moment.
    fn flush_some(&mut self) -> Result<(), TlsStreamError> {
        match self.flush(Deadline::new(Timeout::NoWait)) {
            Err(error) if Self::is_timeout(error) => Ok(()),
            other => other,
        }
    }

    /// Reads what TCP has, at least a byte, and gives it to TLS. What a write ran out of time on goes meanwhile, as there's
    /// room for it: the peer can be waiting for that, or not be taking any until what it's said has been read.
    fn fill(&mut self, deadline: Deadline) -> Result<(), TlsStreamError> {
        let count = loop {
            self.flush_some()?;
            let going = !self.tls.outgoing().is_empty();
            let limit = if going {
                deadline.at_most(LOOK_AGAIN_MS)
            } else {
                deadline
            };
            let room = self.tls.incoming();
            if room.is_empty() {
                return Err(TlsStreamError::Tls(TlsError::TooBig));
            }
            match self.tcp.read(room, limit.remaining()) {
                Err(error) if TcpStream::is_timeout(error) && going && !deadline.passed() => {}
                other => break other?,
            }
        };
        if count == 0 {
            return Err(if self.tls.is_peer_closed() {
                TlsStreamError::Socket(SocketError::NotConnected)
            } else {
                TlsStreamError::Truncated
            });
        }
        let result = self.tls.received(count);
        // Whatever it has to say back, such as an alert or a KeyUpdate, goes now, or with the next call.
        self.flush_some()?;
        Ok(result?)
    }

    /// Application data, as much as there is up to `out`'s length, waiting up to `timeout` for some.
    /// `Ok(0)` once the peer has closed.
    pub fn read(&mut self, out: &mut [u8], timeout: Timeout) -> Result<usize, TlsStreamError> {
        let deadline = Deadline::new(timeout);
        loop {
            let count = self.tls.read(out)?;
            if count > 0 || self.tls.is_peer_closed() || out.is_empty() {
                return Ok(count);
            }
            self.fill(deadline)?;
        }
    }

    /// Takes some of `data` and says how much. What of that can't be sent in time goes with the next read or write.
    pub fn write(&mut self, data: &[u8], timeout: Timeout) -> Result<usize, TlsStreamError> {
        let deadline = Deadline::new(timeout);
        self.flush(deadline)?;
        let count = self.tls.write(data)?;
        match self.flush(deadline) {
            Err(error) if !Self::is_timeout(error) => Err(error),
            _ => Ok(count),
        }
    }

    pub fn write_all(&mut self, mut data: &[u8], timeout: Timeout) -> Result<(), TlsStreamError> {
        let deadline = Deadline::new(timeout);
        while !data.is_empty() {
            let count = self.tls.write(data)?;
            data = &data[count..];
            if count == 0 || !data.is_empty() {
                self.flush(deadline)?;
            }
        }
        self.flush(deadline)
    }

    /// Sends close_notify, and then closes the connection underneath.
    pub fn close(mut self, timeout: Timeout) -> Result<(), TlsStreamError> {
        self.tls.close();
        self.flush(Deadline::new(timeout))?;
        self.tcp.shutdown()?;
        Ok(())
    }

    /// Moves this end's keys on, and if `ask_peer`, asks the peer to move on its own.
    pub fn update_keys(&mut self, ask_peer: bool, timeout: Timeout) -> Result<(), TlsStreamError> {
        let deadline = Deadline::new(timeout);
        // What a write ran out of time on may have left no room for it.
        self.flush(deadline)?;
        self.tls.update_keys(ask_peer)?;
        self.flush(deadline)
    }

    pub fn suite(&self) -> Option<CipherSuite> {
        self.tls.suite()
    }

    pub fn version(&self) -> Option<Version> {
        self.tls.version()
    }

    /// The application protocol ALPN agreed on, if it did: one of the config's `alpn`.
    pub fn alpn(&self) -> Option<&'a [u8]> {
        self.tls.alpn()
    }

    pub fn peer_addr(&self) -> Option<SocketAddr> {
        self.tcp.peer_addr()
    }
}

impl ByteStream for TlsStream<'_> {
    type Error = TlsStreamError;

    fn read(&mut self, out: &mut [u8], timeout: Timeout) -> Result<usize, TlsStreamError> {
        TlsStream::read(self, out, timeout)
    }

    fn write(&mut self, data: &[u8], timeout: Timeout) -> Result<usize, TlsStreamError> {
        TlsStream::write(self, data, timeout)
    }

    fn write_all(&mut self, data: &[u8], timeout: Timeout) -> Result<(), TlsStreamError> {
        TlsStream::write_all(self, data, timeout)
    }

    fn shutdown(&mut self, timeout: Timeout) -> Result<(), TlsStreamError> {
        self.tls.close();
        self.flush(Deadline::new(timeout))?;
        Ok(self.tcp.shutdown()?)
    }

    fn is_would_block(error: TlsStreamError) -> bool {
        error == TlsStreamError::Socket(SocketError::WouldBlock)
    }

    fn is_timeout(error: TlsStreamError) -> bool {
        matches!(error, TlsStreamError::Socket(error) if TcpStream::is_timeout(error))
    }
}
