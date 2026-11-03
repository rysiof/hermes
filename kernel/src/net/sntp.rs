//! Asking for the time, after Zephyr's `net/lib/sntp`. It says what the server said, and setting any clock from
//! that is for whoever asked.

use super::socket::{SocketError, UdpSocket};
use crate::net::Deadline;
use crate::time::Timeout;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use hermes_kcore::net::sntp::{MESSAGE, SntpError, encode_request, parse_response};
pub use hermes_kcore::net::sntp::{PORT, Time};

/// Why there's no time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QueryError {
    TimedOut,
    Socket(SocketError),
    /// The server says not to believe it.
    NotSynchronised,
}

/// Asks a server for the time, again every so often until it answers or time runs out. Answers that aren't to
/// this request are ignored.
pub fn query(server: SocketAddr, timeout: Timeout) -> Result<Time, QueryError> {
    let local = match server {
        SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    let socket = UdpSocket::bind(SocketAddr::new(local, 0)).map_err(QueryError::Socket)?;
    socket.connect(server).map_err(QueryError::Socket)?;
    let deadline = Deadline::new(timeout);
    let mut origin_bytes = [0; 8];
    crate::random::fill(&mut origin_bytes);
    let origin = u64::from_le_bytes(origin_bytes);
    let mut request = [0; MESSAGE];
    encode_request(&mut request, origin);
    let mut answer = [0; 256];
    loop {
        socket
            .send(&request, deadline.remaining())
            .map_err(QueryError::Socket)?;
        // A second should do on any network this is going to work on.
        match socket.recv_from(&mut answer, Timeout::from_millis(1000)) {
            Ok((count, _)) => match parse_response(&answer[..count], origin) {
                Ok(time) => return Ok(time),
                Err(SntpError::NotSynchronised) => return Err(QueryError::NotSynchronised),
                Err(_) => {}
            },
            Err(SocketError::TimedOut | SocketError::WouldBlock) => {}
            Err(other) => return Err(QueryError::Socket(other)),
        }
        if deadline.passed() {
            return Err(QueryError::TimedOut);
        }
    }
}
