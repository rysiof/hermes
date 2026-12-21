//! WireGuard on a UDP socket, Zephyr's `WIREGUARD`: `hermes_crypto::wireguard`'s tunnel to one peer, its handshakes
//! and timers run here, its randomness from `hermes::crypto::rng` and its timestamps from the uptime past a base the
//! application gives. Inner packets are the application's, whole IP packets in and out: there's no virtual interface
//! here for the stack to route through, as Zephyr has.
//!
//! ```ignore
//! let mut tunnel = WgTunnel::new(socket, peer_endpoint, &config, wall_clock_seconds)?;
//! tunnel.send(&ipv4_packet, Timeout::from_millis(10_000))?; // a handshake first, if there's no session
//! let packet = tunnel.recv(&mut buffer, Timeout::from_millis(10_000))?;
//! ```

extern crate alloc;

use super::socket::{SocketError, UdpSocket};
use crate::crypto::rng::{self, RngError};
use crate::time::Timeout;
use alloc::boxed::Box;
use core::net::SocketAddr;
pub use hermes_crypto::wireguard::{Action, Config, WgError};
use hermes_crypto::wireguard::{DATA_OVERHEAD, INITIATION_LEN, Received, Tunnel};

/// The biggest datagram taken: an inner packet of 1420 bytes, WireGuard's MTU, and its overhead.
pub const MAX_DATAGRAM: usize = 1420 + DATA_OVERHEAD + 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WgTunnelError {
    Socket(SocketError),
    WireGuard(WgError),
    Random(RngError),
    /// No handshake finished in the time given.
    NoHandshake,
}

impl From<SocketError> for WgTunnelError {
    fn from(error: SocketError) -> Self {
        Self::Socket(error)
    }
}

impl From<WgError> for WgTunnelError {
    fn from(error: WgError) -> Self {
        Self::WireGuard(error)
    }
}

/// A tunnel to one peer at `endpoint`, over its own UDP socket.
pub struct WgTunnel {
    socket: UdpSocket,
    endpoint: SocketAddr,
    tunnel: Box<Tunnel>,
    datagram: Box<[u8; MAX_DATAGRAM]>,
    /// TAI64N's seconds at boot.
    base_seconds: u64,
    /// Datagrams dropped, as WireGuard drops what isn't right, silently.
    pub dropped: u32,
    pub handshakes: u32,
}

fn random<const N: usize>() -> Result<[u8; N], WgTunnelError> {
    let mut out = [0; N];
    rng::fill(&mut out).map_err(WgTunnelError::Random)?;
    Ok(out)
}

fn now() -> u64 {
    crate::time::uptime_millis()
}

impl WgTunnel {
    /// `seconds_at_boot` is the Unix time at boot, as far as the application knows it: initiations' timestamps have
    /// to go up from one boot to the next, as the peer remembers the last.
    pub fn new(
        socket: UdpSocket,
        endpoint: SocketAddr,
        config: &Config,
        seconds_at_boot: u64,
    ) -> Result<Self, WgTunnelError> {
        Ok(Self {
            socket,
            endpoint,
            tunnel: Box::new(Tunnel::new(config)?),
            datagram: Box::new([0; MAX_DATAGRAM]),
            base_seconds: seconds_at_boot,
            dropped: 0,
            handshakes: 0,
        })
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.tunnel.public_key()
    }

    /// TAI64N of now (whitepaper §5.4.2): TAI's seconds with 2^62 and 10 added, then nanoseconds.
    fn timestamp(&self) -> [u8; 12] {
        let micros = crate::time::uptime_micros();
        let seconds = self.base_seconds + micros / 1_000_000;
        let nanos = (micros % 1_000_000) * 1000;
        let mut out = [0; 12];
        out[..8].copy_from_slice(&(0x4000_0000_0000_000a + seconds).to_be_bytes());
        out[8..].copy_from_slice(&(nanos as u32).to_be_bytes());
        out
    }

    fn initiate(&mut self, timeout: Timeout) -> Result<(), WgTunnelError> {
        let mut message = [0; INITIATION_LEN];
        let timestamp = self.timestamp();
        self.tunnel.initiate(now(), timestamp, random()?, &mut message);
        self.socket.send_to(&message, self.endpoint, timeout)?;
        Ok(())
    }

    /// Does what the timers want: a handshake again, or a keepalive.
    pub fn tick(&mut self, timeout: Timeout) -> Result<(), WgTunnelError> {
        match self.tunnel.tick(now()) {
            Action::Nothing => Ok(()),
            Action::Initiate => self.initiate(timeout),
            Action::Keepalive => {
                let mut out = [0; DATA_OVERHEAD];
                let length = self.tunnel.encrypt(now(), &[], &mut out)?;
                Ok(self.socket.send_to(&out[..length], self.endpoint, timeout)?)
            }
        }
    }

    /// Handshakes until there's a session, as the initiator, waiting up to `timeout` in all.
    pub fn connect(&mut self, timeout: Timeout) -> Result<(), WgTunnelError> {
        let deadline = super::Deadline::new(timeout);
        if !self.tunnel.has_session() {
            self.initiate(deadline.remaining())?;
        }
        while !self.tunnel.has_session() {
            if deadline.passed() {
                return Err(WgTunnelError::NoHandshake);
            }
            self.tick(deadline.remaining())?;
            let _ = self.take_one(Timeout::from_millis(200), &mut [])?;
        }
        // The initiator sends first on a new session: a keepalive confirms it to the responder.
        let mut out = [0; DATA_OVERHEAD];
        let length = self.tunnel.encrypt(now(), &[], &mut out)?;
        self.socket
            .send_to(&out[..length], self.endpoint, deadline.remaining())?;
        Ok(())
    }

    /// Sends one inner packet, with a handshake first if there's no session.
    pub fn send(&mut self, packet: &[u8], timeout: Timeout) -> Result<(), WgTunnelError> {
        let deadline = super::Deadline::new(timeout);
        if !self.tunnel.has_session() {
            self.connect(deadline.remaining())?;
        }
        let mut out = [0; MAX_DATAGRAM];
        let length = match self.tunnel.encrypt(now(), packet, &mut out) {
            Err(WgError::NoSession) => {
                self.connect(deadline.remaining())?;
                self.tunnel.encrypt(now(), packet, &mut out)?
            }
            other => other?,
        };
        Ok(self
            .socket
            .send_to(&out[..length], self.endpoint, deadline.remaining())?)
    }

    /// Waits up to `timeout` for an inner packet, answering handshakes and doing what the timers want meanwhile:
    /// how long the packet is, in `out`. Keepalives aren't packets.
    pub fn recv(&mut self, out: &mut [u8], timeout: Timeout) -> Result<usize, WgTunnelError> {
        let deadline = super::Deadline::new(timeout);
        loop {
            self.tick(deadline.remaining())?;
            let wait = if deadline.passed() {
                Timeout::NoWait
            } else {
                Timeout::from_millis(500)
            };
            match self.take_one(wait, out) {
                Ok(Some(length)) => return Ok(length),
                Ok(None) => {}
                Err(WgTunnelError::Socket(SocketError::TimedOut | SocketError::WouldBlock)) => {}
                Err(error) => return Err(error),
            }
            if deadline.passed() {
                return Err(WgTunnelError::Socket(SocketError::TimedOut));
            }
        }
    }

    /// One datagram, if one comes in `timeout`: a packet into `out`, or a handshake answered. Datagrams that aren't
    /// right are dropped and counted, as WireGuard says nothing of them.
    fn take_one(&mut self, timeout: Timeout, out: &mut [u8]) -> Result<Option<usize>, WgTunnelError> {
        let (length, from) = match self.socket.recv_from(&mut self.datagram[..], timeout) {
            Ok(got) => got,
            Err(SocketError::TimedOut | SocketError::WouldBlock) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut source = [0u8; 18];
        let source_length = match from {
            SocketAddr::V4(v4) => {
                source[..4].copy_from_slice(&v4.ip().octets());
                source[4..6].copy_from_slice(&v4.port().to_be_bytes());
                6
            }
            SocketAddr::V6(v6) => {
                source[..16].copy_from_slice(&v6.ip().octets());
                source[16..].copy_from_slice(&v6.port().to_be_bytes());
                18
            }
        };
        let mut reply = [0; INITIATION_LEN];
        let random = random()?;
        match self.tunnel.receive(
            now(),
            &source[..source_length],
            &mut self.datagram[..length],
            random,
            &mut reply,
        ) {
            // Authentic data from somewhere new: the peer's moved, and replies follow it (whitepaper §2.1).
            Ok(Received::Packet([])) => {
                self.endpoint = from;
                Ok(None)
            }
            Ok(Received::Packet(packet)) => {
                self.endpoint = from;
                // The inner packet's own length is the application's to read; the padding comes with it.
                let count = packet.len().min(out.len());
                out[..count].copy_from_slice(&packet[..count]);
                Ok(Some(count))
            }
            Ok(Received::Reply(reply_length)) => {
                // A response to the peer's initiation: it's now the peer that has to send first.
                self.handshakes += 1;
                self.endpoint = from;
                self.socket.send_to(&reply[..reply_length], from, timeout)?;
                Ok(None)
            }
            Ok(Received::Nothing) => {
                if self.tunnel.has_session() {
                    self.handshakes += 1;
                }
                Ok(None)
            }
            Err(WgError::NeedsCookie) => {
                self.socket.send_to(&reply[..64], from, timeout)?;
                Ok(None)
            }
            Err(_) => {
                self.dropped += 1;
                Ok(None)
            }
        }
    }
}
