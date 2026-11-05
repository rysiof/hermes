//! 6LoWPAN, IPv6 over IEEE 802.15.4, after Zephyr's `subsys/net/ip/6lo.c` and its L2's fragmentation:
//! RFC 6282's header compression in [`iphc`], RFC 4944's fragments in [`frag`], and here what a link does
//! with both, [`Lowpan`]: an IPv6 datagram out as frames' payloads, and frames' payloads in as datagrams.
//!
//! Nothing here sends a frame. The link layer's addresses come in with each payload, and go out as
//! [`next_hop`] works them out from an IPv6 address: there's no neighbour discovery on this link, as
//! RFC 6775 has none for a host whose addresses come from its link-layer ones, and a node that hears from
//! an address that doesn't remembers which link-layer address it came from.
//!
//! What isn't here: RFC 4944's mesh and broadcast headers, and so forwarding of any kind; HC1, which RFC
//! 6282 replaced; RFC 6775's registration with a router.

pub mod frag;
pub mod iphc;

#[cfg(test)]
mod tests;

use crate::ieee802154::frame::{Address, BROADCAST};
use core::net::Ipv6Addr;
pub use frag::{Fragmenter, Reassembler, Refused};
pub use iphc::{Contexts, Error, NO_CONTEXTS};

/// RFC 4944's reassembly timeout is at most 60 seconds; Zephyr's default is 5.
pub const REASSEMBLY_TIMEOUT_MS: u64 = 5000;
/// The longest a compressed header can be: IPHC's two bytes and CID, four of traffic class and flow
/// label, next header, hop limit, two whole addresses, and UDP's NHC with both ports and a checksum.
pub const MAX_COMPRESSED_HEADER: usize = 3 + 4 + 1 + 1 + 16 + 16 + 7;

/// Where on the link a datagram for `dst` goes: multicast is broadcast, and anything else is the
/// link-layer address its interface identifier came from, unless `known` says otherwise.
pub fn next_hop(dst: Ipv6Addr, known: impl Fn(Ipv6Addr) -> Option<Address>) -> Address {
    if dst.is_multicast() {
        return Address::Short(BROADCAST);
    }
    if let Some(address) = known(dst) {
        return address;
    }
    let mut iid = [0; 8];
    iid.copy_from_slice(&dst.octets()[8..]);
    iphc::link_address(iid)
}

/// The IPv6 addresses heard from that their link-layer addresses don't say, and where they were.
pub struct Neighbours<const N: usize> {
    entries: [Option<(Ipv6Addr, Address)>; N],
    next: usize,
}

impl<const N: usize> Default for Neighbours<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Neighbours<N> {
    pub const fn new() -> Self {
        Neighbours {
            entries: [None; N],
            next: 0,
        }
    }

    /// Remembers where a datagram from `ip` came from on the link, if that's not what its address says.
    pub fn heard(&mut self, ip: Ipv6Addr, link: Address) {
        if ip.is_unspecified() || ip.is_multicast() || link == Address::None {
            return;
        }
        let mut iid = [0; 8];
        iid.copy_from_slice(&ip.octets()[8..]);
        if iphc::link_address(iid) == link {
            return;
        }
        if let Some(entry) = self.entries.iter_mut().flatten().find(|(address, _)| *address == ip) {
            entry.1 = link;
            return;
        }
        self.entries[self.next] = Some((ip, link));
        self.next = (self.next + 1) % N;
    }

    pub fn get(&self, ip: Ipv6Addr) -> Option<Address> {
        self.entries
            .iter()
            .flatten()
            .find(|(address, _)| *address == ip)
            .map(|(_, link)| *link)
    }
}

/// A 6LoWPAN link's state: its contexts, the datagrams coming in in pieces, and the next tag.
pub struct Lowpan<const SLOTS: usize, const SIZE: usize> {
    pub contexts: Contexts,
    reassembler: Reassembler<SLOTS, SIZE>,
    scratch: [u8; SIZE],
    tag: u16,
}

impl<const SLOTS: usize, const SIZE: usize> Default for Lowpan<SLOTS, SIZE> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const SLOTS: usize, const SIZE: usize> Lowpan<SLOTS, SIZE> {
    pub const fn new() -> Self {
        Lowpan {
            contexts: NO_CONTEXTS,
            reassembler: Reassembler::new(),
            scratch: [0; SIZE],
            tag: 0,
        }
    }

    /// Takes a frame's payload from `src` to `dst`, and gives `deliver` the datagram it finishes, if it
    /// finishes one.
    pub fn input(
        &mut self,
        payload: &[u8],
        src: Address,
        dst: Address,
        now: u64,
        deliver: impl FnOnce(&[u8]),
    ) -> Result<(), Refused> {
        self.reassembler.expire(now);
        let Some(&dispatch) = payload.first() else {
            return Err(Refused::Header(Error::Length));
        };
        if frag::header(payload).is_some() {
            return self
                .reassembler
                .input(payload, src, dst, &self.contexts, now, REASSEMBLY_TIMEOUT_MS, deliver);
        }
        if dispatch == iphc::DISPATCH_IPV6 {
            let datagram = &payload[1..];
            if datagram.len() < iphc::IPV6_HEADER {
                return Err(Refused::Header(Error::Length));
            }
            deliver(datagram);
            return Ok(());
        }
        let header = iphc::decompress(payload, src, dst, &self.contexts, &mut self.scratch).map_err(Refused::Header)?;
        let rest = &payload[header.consumed..];
        let size = header.written + rest.len();
        if size > SIZE {
            return Err(Refused::TooBig);
        }
        self.scratch[header.written..size].copy_from_slice(rest);
        let datagram = &mut self.scratch[..size];
        iphc::finish(datagram, &header).map_err(Refused::Header)?;
        deliver(datagram);
        Ok(())
    }

    /// Compresses a datagram from `src` to `dst` on the link into `header`, and gives what makes its frames'
    /// payloads, each up to `room` bytes.
    pub fn output<'a>(
        &mut self,
        datagram: &'a [u8],
        src: Address,
        dst: Address,
        room: usize,
        header: &'a mut [u8; MAX_COMPRESSED_HEADER],
    ) -> Result<Fragmenter<'a>, Error> {
        let compressed = iphc::compress(datagram, src, dst, &self.contexts, header)?;
        self.tag = self.tag.wrapping_add(1);
        Fragmenter::new(
            &header[..compressed.written],
            compressed.consumed,
            datagram,
            self.tag,
            room,
        )
    }

    /// How many datagrams are part done.
    pub fn reassembling(&self) -> usize {
        self.reassembler.in_progress()
    }
}
