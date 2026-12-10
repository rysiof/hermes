//! A queue of whole datagrams, each with an address, in one ring of bytes. What a datagram costs is its
//! length and a fixed header, so a socket with small ones has room for many of them, and with a large
//! one for that. A UDP socket has one each way.

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

/// The version, the address, the port and the length.
const HEADER: usize = 1 + 16 + 2 + 2;

#[derive(Clone, Copy, Debug)]
pub struct DatagramQueue<const N: usize> {
    data: [u8; N],
    start: usize,
    used: usize,
}

fn encode(address: SocketAddr, length: usize) -> [u8; HEADER] {
    let mut out = [0; HEADER];
    match address.ip() {
        IpAddr::V4(ip) => {
            out[0] = 4;
            out[1..5].copy_from_slice(&ip.octets());
        }
        IpAddr::V6(ip) => {
            out[0] = 6;
            out[1..17].copy_from_slice(&ip.octets());
        }
    }
    out[17..19].copy_from_slice(&address.port().to_be_bytes());
    out[19..21].copy_from_slice(&(length as u16).to_be_bytes());
    out
}

fn decode(header: &[u8; HEADER]) -> (SocketAddr, usize) {
    let port = u16::from_be_bytes([header[17], header[18]]);
    let length = usize::from(u16::from_be_bytes([header[19], header[20]]));
    let address = if header[0] == 4 {
        SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::new(header[1], header[2], header[3], header[4]),
            port,
        ))
    } else {
        let mut octets = [0; 16];
        octets.copy_from_slice(&header[1..17]);
        SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::from(octets), port, 0, 0))
    };
    (address, length)
}

impl<const N: usize> DatagramQueue<N> {
    /// The most any one datagram can be.
    pub const MAX_DATAGRAM: usize = N.saturating_sub(HEADER);

    pub const fn new() -> Self {
        Self {
            data: [0; N],
            start: 0,
            used: 0,
        }
    }

    pub fn clear(&mut self) {
        self.start = 0;
        self.used = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.used == 0
    }

    /// Whether a datagram of this length would fit right now.
    pub fn has_room(&self, length: usize) -> bool {
        HEADER + length <= N - self.used
    }

    fn write_at(&mut self, at: usize, bytes: &[u8]) {
        let mut position = (self.start + at) % N.max(1);
        for &byte in bytes {
            self.data[position] = byte;
            position = (position + 1) % N;
        }
    }

    fn read_at(&self, at: usize, out: &mut [u8]) {
        let mut position = (self.start + at) % N.max(1);
        for byte in out {
            *byte = self.data[position];
            position = (position + 1) % N;
        }
    }

    /// Adds a datagram, or says there's no room for it.
    pub fn push(&mut self, address: SocketAddr, data: &[u8]) -> bool {
        if !self.has_room(data.len()) || data.len() > usize::from(u16::MAX) {
            return false;
        }
        self.write_at(self.used, &encode(address, data.len()));
        self.write_at(self.used + HEADER, data);
        self.used += HEADER + data.len();
        true
    }

    /// The address and length of the next one.
    pub fn peek(&self) -> Option<(SocketAddr, usize)> {
        if self.used == 0 {
            return None;
        }
        let mut header = [0; HEADER];
        self.read_at(0, &mut header);
        Some(decode(&header))
    }

    /// Copies out the next one's data, as much as `out` takes, leaving it there.
    pub fn peek_data(&self, out: &mut [u8]) {
        self.read_at(HEADER, out);
    }

    /// The same, from `offset` bytes into it.
    pub fn peek_data_at(&self, offset: usize, out: &mut [u8]) {
        self.read_at(HEADER + offset, out);
    }

    /// Lets the next one go.
    pub fn drop_front(&mut self) {
        if let Some((_, length)) = self.peek() {
            self.start = (self.start + HEADER + length) % N.max(1);
            self.used -= HEADER + length;
        }
    }

    /// Takes the next one, as much of it as `out` holds, with the rest lost, as UDP sockets do. Says
    /// how much there was of it, which can be more than fitted.
    pub fn pop(&mut self, out: &mut [u8]) -> Option<(SocketAddr, usize)> {
        let (address, length) = self.peek()?;
        let count = length.min(out.len());
        self.peek_data(&mut out[..count]);
        self.drop_front();
        Some((address, length))
    }
}

impl<const N: usize> Default for DatagramQueue<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::collections::VecDeque;
    use std::vec;
    use std::vec::Vec;

    fn v4(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 15)), port)
    }

    fn v6(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port)
    }

    #[test]
    fn datagrams_keep_their_edges_and_addresses() {
        let mut queue = DatagramQueue::<256>::new();
        assert!(queue.push(v4(1), b"hello"));
        assert!(queue.push(v6(2), b""));
        assert!(queue.push(v4(3), b"x"));
        let mut out = [0; 16];
        assert_eq!(queue.pop(&mut out), Some((v4(1), 5)));
        assert_eq!(&out[..5], b"hello");
        assert_eq!(queue.pop(&mut out), Some((v6(2), 0)));
        assert_eq!(queue.pop(&mut out), Some((v4(3), 1)));
        assert_eq!(queue.pop(&mut out), None);
    }

    #[test]
    fn what_doesnt_fit_the_buffer_is_lost_and_not_left_behind() {
        let mut queue = DatagramQueue::<256>::new();
        assert!(queue.push(v4(1), b"hello"));
        assert!(queue.push(v4(2), b"again"));
        let mut out = [0; 2];
        assert_eq!(queue.pop(&mut out), Some((v4(1), 5)));
        assert_eq!(&out, b"he");
        let mut out = [0; 8];
        assert_eq!(queue.pop(&mut out), Some((v4(2), 5)));
        assert_eq!(&out[..5], b"again");
    }

    #[test]
    fn what_doesnt_fit_the_queue_is_refused_whole() {
        let mut queue = DatagramQueue::<64>::new();
        let max = DatagramQueue::<64>::MAX_DATAGRAM;
        assert!(!queue.push(v4(1), &vec![1; max + 1]));
        assert!(queue.is_empty());
        assert!(queue.push(v4(1), &vec![1; max]));
        assert!(!queue.push(v4(1), b""));
        let mut out = vec![0; max];
        assert_eq!(queue.pop(&mut out), Some((v4(1), max)));
        assert!(queue.is_empty());
    }

    #[test]
    fn an_empty_buffer_with_nothing_in_it_is_harmless() {
        let mut queue = DatagramQueue::<0>::new();
        assert!(!queue.push(v4(1), b""));
        assert_eq!(queue.pop(&mut []), None);
        queue.drop_front();
    }

    #[test]
    fn it_agrees_with_a_reference() {
        let mut rng = Rng::new(7);
        let mut queue = DatagramQueue::<512>::new();
        let mut reference: VecDeque<(SocketAddr, Vec<u8>)> = VecDeque::new();
        let mut used = 0;
        for _ in 0..50_000 {
            if rng.below(2) == 0 {
                let data: Vec<u8> = (0..rng.below(200)).map(|_| rng.next() as u8).collect();
                let address = if rng.below(2) == 0 {
                    v4(rng.next() as u16)
                } else {
                    v6(rng.next() as u16)
                };
                let fits = used + HEADER + data.len() <= 512;
                assert_eq!(queue.push(address, &data), fits);
                if fits {
                    used += HEADER + data.len();
                    reference.push_back((address, data));
                }
            } else {
                let mut out = [0; 200];
                let got = queue.pop(&mut out);
                match reference.pop_front() {
                    Some((address, data)) => {
                        used -= HEADER + data.len();
                        assert_eq!(got, Some((address, data.len())));
                        assert_eq!(out[..data.len()], data);
                    }
                    None => assert_eq!(got, None),
                }
            }
        }
    }
}
