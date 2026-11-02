//! Asking DNS servers for addresses, after Zephyr's `net/lib/dns`: over UDP, to the server DHCP or a router
//! advertisement said, or one that's been set. No cache, no TCP for long answers, and no mDNS.

use super::socket::{SocketError, UdpSocket};
use super::{Deadline, dns_server};
use crate::time::Timeout;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use hermes_kcore::net::dns::{DnsError, MAX_MESSAGE, PORT, TYPE_A, TYPE_AAAA, encode_query, find_address};

/// How long to wait for each try, doubling, before asking again: three tries.
const FIRST_WAIT_MS: u64 = 1000;
const TRIES: u32 = 3;

/// Why there's no address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResolveError {
    /// Nothing's said what server to ask.
    NoServer,
    /// No answer that could be made sense of, or none at all, in time.
    TimedOut,
    /// A socket couldn't be had, or nothing could be sent.
    Socket(SocketError),
    /// What the server said.
    Dns(DnsError),
}

/// Which addresses are wanted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Family {
    V4,
    V6,
}

/// What a server's going to be asked for a name, when told which server. Says what it finds.
pub fn resolve_at(server: SocketAddr, name: &str, family: Family, timeout: Timeout) -> Result<IpAddr, ResolveError> {
    if let Ok(address) = name.parse::<IpAddr>() {
        return Ok(address);
    }
    let local = match server {
        SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    let socket = UdpSocket::bind(SocketAddr::new(local, 0)).map_err(ResolveError::Socket)?;
    socket.connect(server).map_err(ResolveError::Socket)?;
    let kind = match family {
        Family::V4 => TYPE_A,
        Family::V6 => TYPE_AAAA,
    };
    let deadline = Deadline::new(timeout);
    let mut wait = FIRST_WAIT_MS;
    let mut id_bytes = [0; 2];
    crate::random::fill(&mut id_bytes);
    let id = u16::from_le_bytes(id_bytes);
    let mut query = [0; MAX_MESSAGE];
    let length = encode_query(&mut query, id, name, kind).map_err(ResolveError::Dns)?;
    let mut answer = [0; MAX_MESSAGE];
    for _ in 0..TRIES {
        socket
            .send(&query[..length], deadline.remaining())
            .map_err(ResolveError::Socket)?;
        let this_try = Deadline::new(Timeout::from_millis(wait));
        loop {
            let limit = match (this_try.remaining(), deadline.remaining()) {
                (Timeout::Ticks(a), Timeout::Ticks(b)) => Timeout::Ticks(a.min(b)),
                (Timeout::NoWait, _) | (_, Timeout::NoWait) => Timeout::NoWait,
                (Timeout::Forever, other) | (other, Timeout::Forever) => other,
            };
            match socket.recv_from(&mut answer, limit) {
                Ok((count, _)) => match find_address(&answer[..count], id, name, kind) {
                    // Not an answer to this, which anyone can send: wait for the real one.
                    Err(DnsError::Malformed) => {}
                    other => return other.map_err(ResolveError::Dns),
                },
                Err(SocketError::TimedOut | SocketError::WouldBlock) => break,
                Err(other) => return Err(ResolveError::Socket(other)),
            }
        }
        if deadline.passed() {
            break;
        }
        wait *= 2;
    }
    Err(ResolveError::TimedOut)
}

/// Finds an address for a name, from the server this host has been told about. An address given as text
/// comes straight back.
pub fn resolve(name: &str, family: Family, timeout: Timeout) -> Result<IpAddr, ResolveError> {
    if let Ok(address) = name.parse::<IpAddr>() {
        return Ok(address);
    }
    let server = dns_server().ok_or(ResolveError::NoServer)?;
    resolve_at(SocketAddr::new(server, PORT), name, family, timeout)
}
