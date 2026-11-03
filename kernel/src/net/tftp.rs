//! A TFTP client, after Zephyr's `net/lib/tftp`: RFC 1350, one file at a time, in octet mode.

use super::socket::{SocketError, UdpSocket};
use crate::net::Deadline;
use crate::time::Timeout;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
pub use hermes_kcore::net::tftp::PORT;
use hermes_kcore::net::tftp::{
    BLOCK, MAX_PACKET, Packet, encode_ack, encode_data, encode_read_request, encode_write_request, parse,
};

const RETRY_MS: u64 = 1000;
const TRIES: u32 = 6;

/// Why a transfer didn't work.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TransferError {
    Socket(SocketError),
    /// The file name won't go in a request.
    BadName,
    /// The server said no, with this code.
    Server(u16),
    /// Nothing came back in all its tries.
    TimedOut,
}

fn socket_for(server: SocketAddr) -> Result<UdpSocket, TransferError> {
    let local = match server {
        SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    UdpSocket::bind(SocketAddr::new(local, 0)).map_err(TransferError::Socket)
}

/// Sends what's in `packet`, and waits for something to come back that makes sense from whoever it should be.
/// A server answers from a port of its own, so the first answer says who this is from then on.
fn exchange(
    socket: &UdpSocket,
    to: &mut SocketAddr,
    settled: &mut bool,
    packet: &[u8],
    buffer: &mut [u8; MAX_PACKET + 1],
    deadline: Deadline,
    wanted: impl Fn(&Packet<'_>) -> bool,
) -> Result<usize, TransferError> {
    for _ in 0..TRIES {
        socket
            .send_to(packet, *to, deadline.remaining())
            .map_err(TransferError::Socket)?;
        let this_try = Deadline::new(Timeout::from_millis(RETRY_MS));
        loop {
            let limit = match (this_try.remaining(), deadline.remaining()) {
                (Timeout::Ticks(a), Timeout::Ticks(b)) => Timeout::Ticks(a.min(b)),
                (Timeout::NoWait, _) | (_, Timeout::NoWait) => Timeout::NoWait,
                (Timeout::Forever, other) | (other, Timeout::Forever) => other,
            };
            let (count, from) = match socket.recv_from(&mut buffer[..], limit) {
                Ok(got) => got,
                Err(SocketError::TimedOut | SocketError::WouldBlock) => break,
                Err(other) => return Err(TransferError::Socket(other)),
            };
            if *settled && from != *to {
                continue;
            }
            if !*settled && from.ip() != to.ip() {
                continue;
            }
            let Some(reply) = parse(&buffer[..count]) else {
                continue;
            };
            if let Packet::Error { code, .. } = reply {
                return Err(TransferError::Server(code));
            }
            if wanted(&reply) {
                *settled = true;
                *to = from;
                return Ok(count);
            }
        }
        if deadline.passed() {
            break;
        }
    }
    Err(TransferError::TimedOut)
}

/// Reads a file, handing it over a block at a time. A block's only handed over once, however often it arrives.
pub fn get(server: SocketAddr, name: &str, mut sink: impl FnMut(&[u8]), timeout: Timeout) -> Result<(), TransferError> {
    let socket = socket_for(server)?;
    let deadline = Deadline::new(timeout);
    let mut to = server;
    let mut settled = false;
    let mut request = [0; 300];
    let length = encode_read_request(&mut request, name).ok_or(TransferError::BadName)?;
    let mut packet = [0; 300];
    packet[..length].copy_from_slice(&request[..length]);
    let mut packet_length = length;
    let mut block: u16 = 1;
    let mut buffer = [0; MAX_PACKET + 1];
    loop {
        let wanted = block;
        let count = exchange(
            &socket,
            &mut to,
            &mut settled,
            &packet[..packet_length],
            &mut buffer,
            deadline,
            |reply| matches!(reply, Packet::Data { block, .. } if *block == wanted),
        )?;
        let Some(Packet::Data { data, .. }) = parse(&buffer[..count]) else {
            return Err(TransferError::TimedOut);
        };
        sink(data);
        let last = data.len() < BLOCK;
        let ack = encode_ack(block);
        packet[..4].copy_from_slice(&ack);
        packet_length = 4;
        if last {
            // There's no answer to the last ACK. If it's lost the server will time out by itself.
            let _ = socket.send_to(&ack, to, deadline.remaining());
            // It's only in the queue so far, and closing the socket would throw it away.
            let _ = socket.flush(deadline.remaining());
            return Ok(());
        }
        block = block.wrapping_add(1);
    }
}

/// Writes a file.
pub fn put(server: SocketAddr, name: &str, contents: &[u8], timeout: Timeout) -> Result<(), TransferError> {
    let socket = socket_for(server)?;
    let deadline = Deadline::new(timeout);
    let mut to = server;
    let mut settled = false;
    let mut packet = [0; MAX_PACKET];
    let length = encode_write_request(&mut packet, name).ok_or(TransferError::BadName)?;
    let mut buffer = [0; MAX_PACKET + 1];
    exchange(
        &socket,
        &mut to,
        &mut settled,
        &packet[..length],
        &mut buffer,
        deadline,
        |reply| matches!(reply, Packet::Ack { block: 0 }),
    )?;
    let mut block: u16 = 1;
    let mut chunks = contents.chunks(BLOCK);
    let mut needs_end = contents.len().is_multiple_of(BLOCK);
    loop {
        let chunk = match chunks.next() {
            Some(chunk) => chunk,
            None if needs_end => {
                needs_end = false;
                &[]
            }
            None => return Ok(()),
        };
        let length = encode_data(&mut packet, block, chunk).ok_or(TransferError::BadName)?;
        let wanted = block;
        exchange(
            &socket,
            &mut to,
            &mut settled,
            &packet[..length],
            &mut buffer,
            deadline,
            |reply| matches!(reply, Packet::Ack { block } if *block == wanted),
        )?;
        block = block.wrapping_add(1);
    }
}
