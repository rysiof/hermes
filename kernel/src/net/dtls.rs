//! DTLS 1.2 on a UDP socket, after Zephyr's DTLS sockets (`NET_SOCKETS_ENABLE_DTLS`), but as a type of its
//! own: `hermes_crypto::tls::dtls` with a `UdpSocket` underneath, its buffers on the heap, its randomness
//! from `hermes::crypto::rng`, and its clock the kernel's uptime. A client connects to one server; a server
//! answers ClientHellos statelessly with cookies until one comes back with a good one, and is then that
//! peer's, as Zephyr's DTLS server socket is (`TLS_DTLS_ROLE_SERVER`). `DtlsConfig`'s timeouts are
//! `TLS_DTLS_HANDSHAKE_TIMEOUT_MIN` and `_MAX`.
//!
//! ```ignore
//! let mut socket = DtlsSocket::connect(server, config, DtlsConfig::DEFAULT, Timeout::from_millis(30_000))?;
//! socket.send(b"hello", Timeout::Forever)?;
//! let count = socket.recv(&mut buffer, Timeout::from_millis(1000))?;  // a datagram's worth
//! ```

extern crate alloc;

use super::Deadline;
use super::socket::{SocketError, UdpSocket};
use super::tls::TlsStreamError;
use crate::crypto::rng;
use crate::time::{self, Timeout};
use alloc::boxed::Box;
use alloc::vec;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
#[cfg(CONFIG_NET_TLS_SERVER)]
use hermes_crypto::tls::ServerConfig;
pub use hermes_crypto::tls::dtls::DtlsConfig;
use hermes_crypto::tls::dtls::{Dtls, DtlsBuffers};
#[cfg(CONFIG_NET_TLS_SERVER)]
use hermes_crypto::tls::dtls::{Hello, check_hello};
use hermes_crypto::tls::{ClientConfig, TlsError};

const HANDSHAKE: usize = hermes_config::NET_TLS_HANDSHAKE_BUFFER as usize;
const OUT: usize = hermes_config::NET_TLS_OUT_BUFFER as usize;
/// The longest datagram taken in: what any peer's records here can come to.
const DATAGRAM: usize = 2048;
/// Application data waiting to be read, a record at a time.
const APP: usize = 4096;

const SERVER: bool = cfg!(CONFIG_NET_TLS_SERVER);

/// A DTLS connection to one peer.
pub struct DtlsSocket<'a> {
    udp: UdpSocket,
    peer: SocketAddr,
    dtls: Dtls<'a, Box<[u8]>, SERVER>,
    datagram: Box<[u8]>,
}

fn buffers() -> Result<DtlsBuffers<Box<[u8]>>, TlsStreamError> {
    let heap = crate::mem::stats();
    let total = 2 * HANDSHAKE + OUT + HANDSHAKE + APP + DATAGRAM + 512;
    if heap.free_bytes < total || heap.largest_free < (OUT + HANDSHAKE).max(APP) {
        return Err(TlsStreamError::NoMemory);
    }
    Ok(DtlsBuffers {
        hs: vec![0; HANDSHAKE].into_boxed_slice(),
        flight: vec![0; HANDSHAKE].into_boxed_slice(),
        tx: vec![0; OUT + HANDSHAKE].into_boxed_slice(),
        app: vec![0; APP].into_boxed_slice(),
    })
}

fn random() -> Result<[u8; 64], TlsStreamError> {
    let mut random = [0; 64];
    rng::fill(&mut random).map_err(TlsStreamError::Random)?;
    Ok(random)
}

fn now() -> u64 {
    time::uptime_millis()
}

impl<'a> DtlsSocket<'a> {
    /// A client of `peer`, on a port of its own, connected once the handshake is done.
    pub fn connect(
        peer: SocketAddr,
        config: ClientConfig<'a>,
        dtls: DtlsConfig,
        timeout: Timeout,
    ) -> Result<Self, TlsStreamError> {
        let udp = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))?;
        let connection = Dtls::client(config, dtls, random()?, buffers()?, now())?;
        let mut socket = Self {
            udp,
            peer,
            dtls: connection,
            datagram: vec![0; DATAGRAM].into_boxed_slice(),
        };
        socket.handshake(Deadline::new(timeout))?;
        Ok(socket)
    }

    /// A server on `udp`, already bound: answers ClientHellos with cookies until one comes back with a good
    /// one, then does the handshake with that peer, and is then its.
    #[cfg(CONFIG_NET_TLS_SERVER)]
    pub fn accept(
        udp: UdpSocket,
        config: ServerConfig<'a>,
        dtls: DtlsConfig,
        timeout: Timeout,
    ) -> Result<Self, TlsStreamError> {
        let deadline = Deadline::new(timeout);
        let mut secret = [0; 32];
        rng::fill(&mut secret).map_err(TlsStreamError::Random)?;
        let mut datagram = vec![0u8; DATAGRAM].into_boxed_slice();
        let mut answer = [0u8; 128];
        loop {
            let (length, peer) = udp.recv_from(&mut datagram, deadline.remaining())?;
            let mut address = [0u8; 18];
            let address = peer_bytes(peer, &mut address);
            match check_hello(&secret, address, &datagram[..length], &mut answer) {
                Hello::Answer(answer_length) => {
                    let _ = udp.send_to(&answer[..answer_length], peer, Timeout::from_millis(1000));
                }
                verified @ Hello::Verified { .. } => {
                    let connection = Dtls::server(config, dtls, random()?, buffers()?, verified)?;
                    let mut socket = Self {
                        udp,
                        peer,
                        dtls: connection,
                        datagram,
                    };
                    let length_now = now();
                    let (dtls, datagram) = (&mut socket.dtls, &mut socket.datagram);
                    dtls.receive(&mut datagram[..length], length_now)?;
                    socket.handshake(deadline)?;
                    return Ok(socket);
                }
                Hello::Ignore => {}
            }
        }
    }

    fn handshake(&mut self, deadline: Deadline) -> Result<(), TlsStreamError> {
        let result = (|| {
            while self.dtls.is_handshaking() {
                self.flush()?;
                self.fill(deadline)?;
            }
            self.flush()
        })();
        if result.is_err() {
            // An alert may be waiting to say why.
            let _ = self.flush();
        }
        result
    }

    /// Sends every datagram waiting.
    fn flush(&mut self) -> Result<(), TlsStreamError> {
        while let Some(length) = self.dtls.next_datagram(&mut self.datagram) {
            match self
                .udp
                .send_to(&self.datagram[..length], self.peer, Timeout::from_millis(1000))
            {
                // As good as lost on the way, which DTLS allows for.
                Ok(()) | Err(SocketError::WouldBlock | SocketError::TimedOut) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// Waits for a datagram from the peer, or the connection's deadline, or the caller's, whichever's
    /// first: the first two are DTLS's business, the last a `TimedOut`.
    fn fill(&mut self, deadline: Deadline) -> Result<(), TlsStreamError> {
        let wait = match self.dtls.deadline() {
            Some(at) => sooner(
                Timeout::from_millis(at.saturating_sub(now()).max(1)),
                deadline.remaining(),
            ),
            None => deadline.remaining(),
        };
        match self.udp.recv_from(&mut self.datagram, wait) {
            Ok((length, from)) => {
                if from == self.peer {
                    self.dtls.receive(&mut self.datagram[..length], now())?;
                }
            }
            Err(SocketError::TimedOut | SocketError::WouldBlock) => {
                if deadline.passed() {
                    return Err(SocketError::TimedOut.into());
                }
                self.dtls.on_timeout(now())?;
            }
            Err(error) => return Err(error.into()),
        }
        self.flush()
    }

    /// One datagram's worth of application data, as much as fits in `out`, waiting up to `timeout` for
    /// one. `Ok(0)` once the peer's closed.
    pub fn recv(&mut self, out: &mut [u8], timeout: Timeout) -> Result<usize, TlsStreamError> {
        let deadline = Deadline::new(timeout);
        loop {
            if let Some(count) = self.dtls.read(out)? {
                return Ok(count);
            }
            if self.dtls.is_peer_closed() {
                return Ok(0);
            }
            self.fill(deadline)?;
        }
    }

    /// `data` in a record of its own, which is a datagram of its own: at most `max_send` bytes.
    pub fn send(&mut self, data: &[u8], _timeout: Timeout) -> Result<(), TlsStreamError> {
        self.dtls.write(data)?;
        self.flush()
    }

    /// The most `send` takes at once.
    pub fn max_send(&self) -> usize {
        self.dtls.max_write()
    }

    /// Sends close_notify.
    pub fn close(mut self) -> Result<(), TlsStreamError> {
        self.dtls.close();
        self.flush()
    }

    pub fn peer_addr(&self) -> SocketAddr {
        self.peer
    }

    pub fn suite(&self) -> Option<hermes_crypto::tls::CipherSuite> {
        self.dtls.suite()
    }

    pub fn error(&self) -> Option<TlsError> {
        self.dtls.error()
    }
}

/// Whichever of two waits ends first.
fn sooner(a: Timeout, b: Timeout) -> Timeout {
    match (a, b) {
        (Timeout::NoWait, _) | (_, Timeout::NoWait) => Timeout::NoWait,
        (Timeout::Forever, other) | (other, Timeout::Forever) => other,
        (Timeout::Ticks(a), Timeout::Ticks(b)) => Timeout::Ticks(a.min(b)),
    }
}

/// A peer's address and port as bytes, for its cookie.
#[cfg_attr(not(CONFIG_NET_TLS_SERVER), allow(dead_code))]
fn peer_bytes(peer: SocketAddr, out: &mut [u8; 18]) -> &[u8] {
    let length = match peer.ip() {
        IpAddr::V4(v4) => {
            out[..4].copy_from_slice(&v4.octets());
            4
        }
        IpAddr::V6(v6) => {
            out[..16].copy_from_slice(&v6.octets());
            16
        }
    };
    out[length..length + 2].copy_from_slice(&peer.port().to_be_bytes());
    &out[..length + 2]
}
