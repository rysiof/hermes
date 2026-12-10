//! What's on the wire: Ethernet, ARP, IPv4, IPv6, ICMP, UDP and TCP headers, parsed from and written to
//! bytes. Parsing takes anything: what comes in is whatever anyone cares to send, so nothing here may
//! panic on it, and a packet that isn't valid is `None`, with no reason given beyond a counter's worth.
//!
//! Writing is into a buffer the stack sized for the purpose, so a slice being too short there is a bug.

use super::checksum;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub const ETHERNET_HEADER: usize = 14;
pub const ETHERTYPE_IPV4: u16 = 0x0800;
pub const ETHERTYPE_ARP: u16 = 0x0806;
pub const ETHERTYPE_IPV6: u16 = 0x86dd;
/// Without its checksum, which a device adds: Ethernet's shortest frame.
pub const MIN_FRAME: usize = 60;
pub const BROADCAST_MAC: [u8; 6] = [0xff; 6];

pub const IPV4_HEADER: usize = 20;
pub const IPV6_HEADER: usize = 40;
pub const UDP_HEADER: usize = 8;
pub const TCP_HEADER: usize = 20;
pub const ICMP_HEADER: usize = 8;

pub const PROTO_ICMP: u8 = 1;
pub const PROTO_TCP: u8 = 6;
pub const PROTO_UDP: u8 = 17;
pub const PROTO_ICMPV6: u8 = 58;

fn be16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *data.get(at)?,
        *data.get(at + 1)?,
        *data.get(at + 2)?,
        *data.get(at + 3)?,
    ]))
}

fn array<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    data.get(at..at + N)?.try_into().ok()
}

/// An Ethernet frame. A tagged one is of type [`ETHERTYPE_VLAN`], with a [`VlanTag`] in front of its payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ethernet<'a> {
    pub dst: [u8; 6],
    pub src: [u8; 6],
    pub ethertype: u16,
    pub payload: &'a [u8],
}

impl<'a> Ethernet<'a> {
    pub fn parse(frame: &'a [u8]) -> Option<Self> {
        Some(Self {
            dst: array(frame, 0)?,
            src: array(frame, 6)?,
            ethertype: be16(frame, 12)?,
            payload: frame.get(ETHERNET_HEADER..)?,
        })
    }
}

pub fn write_ethernet(out: &mut [u8], dst: [u8; 6], src: [u8; 6], ethertype: u16) {
    out[0..6].copy_from_slice(&dst);
    out[6..12].copy_from_slice(&src);
    out[12..14].copy_from_slice(&ethertype.to_be_bytes());
}

/// IEEE 802.1Q's tag protocol identifier, where a tagged frame's type would be.
pub const ETHERTYPE_VLAN: u16 = 0x8100;
/// What a tag adds to a frame's header.
pub const VLAN_TAG: usize = 4;

/// A frame's 802.1Q tag: its VLAN identifier, its priority, and what's in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VlanTag<'a> {
    /// 0 for a frame that's only tagged with a priority, else 1 to 4094.
    pub vid: u16,
    pub priority: u8,
    pub ethertype: u16,
    pub payload: &'a [u8],
}

impl<'a> VlanTag<'a> {
    /// The tag after a frame's addresses and `ETHERTYPE_VLAN`, from the frame's payload. VID 4095 is reserved
    /// and refused.
    pub fn parse(payload: &'a [u8]) -> Option<Self> {
        let control = be16(payload, 0)?;
        let vid = control & 0x0fff;
        if vid == 0x0fff {
            return None;
        }
        Some(Self {
            vid,
            priority: (control >> 13) as u8,
            ethertype: be16(payload, 2)?,
            payload: payload.get(VLAN_TAG..)?,
        })
    }
}

/// Writes an Ethernet header with an 802.1Q tag of `vid`, at priority 0: [`ETHERNET_HEADER`] and
/// [`VLAN_TAG`] bytes.
pub fn write_tagged_ethernet(out: &mut [u8], dst: [u8; 6], src: [u8; 6], vid: u16, ethertype: u16) {
    write_ethernet(out, dst, src, ETHERTYPE_VLAN);
    out[14..16].copy_from_slice(&(vid & 0x0fff).to_be_bytes());
    out[16..18].copy_from_slice(&ethertype.to_be_bytes());
}

pub const ARP_PACKET: usize = 28;
pub const ARP_REQUEST: u16 = 1;
pub const ARP_REPLY: u16 = 2;

/// ARP for IPv4 over Ethernet, the only kind there is here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arp {
    pub operation: u16,
    pub sender_mac: [u8; 6],
    pub sender_ip: Ipv4Addr,
    pub target_mac: [u8; 6],
    pub target_ip: Ipv4Addr,
}

impl Arp {
    pub fn parse(packet: &[u8]) -> Option<Self> {
        if be16(packet, 0)? != 1 || be16(packet, 2)? != ETHERTYPE_IPV4 || *packet.get(4)? != 6 || *packet.get(5)? != 4 {
            return None;
        }
        Some(Self {
            operation: be16(packet, 6)?,
            sender_mac: array(packet, 8)?,
            sender_ip: Ipv4Addr::from(array::<4>(packet, 14)?),
            target_mac: array(packet, 18)?,
            target_ip: Ipv4Addr::from(array::<4>(packet, 24)?),
        })
    }

    pub fn write(&self, out: &mut [u8]) {
        out[0..2].copy_from_slice(&1u16.to_be_bytes());
        out[2..4].copy_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
        out[4] = 6;
        out[5] = 4;
        out[6..8].copy_from_slice(&self.operation.to_be_bytes());
        out[8..14].copy_from_slice(&self.sender_mac);
        out[14..18].copy_from_slice(&self.sender_ip.octets());
        out[18..24].copy_from_slice(&self.target_mac);
        out[24..28].copy_from_slice(&self.target_ip.octets());
    }
}

/// A valid IPv4 packet: its checksum is right, and its lengths agree with each other and the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv4<'a> {
    pub src: Ipv4Addr,
    pub dst: Ipv4Addr,
    pub protocol: u8,
    pub ttl: u8,
    pub id: u16,
    pub more_fragments: bool,
    /// In bytes.
    pub fragment_offset: u16,
    /// The header and data, without any padding that came after it.
    pub packet: &'a [u8],
    pub payload: &'a [u8],
}

impl<'a> Ipv4<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        let first = *data.first()?;
        let header = usize::from(first & 0xf) * 4;
        if first >> 4 != 4 || header < IPV4_HEADER {
            return None;
        }
        let total = usize::from(be16(data, 2)?);
        if total < header || total > data.len() {
            return None;
        }
        let packet = data.get(..total)?;
        if checksum::of(packet.get(..header)?) != 0 {
            return None;
        }
        let flags = be16(data, 6)?;
        // The reserved bit is meant to be zero. Nobody has a use for a packet with it set.
        if flags & 0x8000 != 0 {
            return None;
        }
        Some(Self {
            src: Ipv4Addr::from(array::<4>(data, 12)?),
            dst: Ipv4Addr::from(array::<4>(data, 16)?),
            protocol: *data.get(9)?,
            ttl: *data.get(8)?,
            id: be16(data, 4)?,
            more_fragments: flags & 0x2000 != 0,
            fragment_offset: (flags & 0x1fff) << 3,
            packet,
            payload: packet.get(header..)?,
        })
    }

    pub fn is_fragment(&self) -> bool {
        self.more_fragments || self.fragment_offset != 0
    }
}

/// How an IPv4 header is to be written.
#[derive(Clone, Copy, Debug)]
pub struct Ipv4Write {
    pub src: Ipv4Addr,
    pub dst: Ipv4Addr,
    pub protocol: u8,
    pub ttl: u8,
    pub id: u16,
    pub dont_fragment: bool,
    pub more_fragments: bool,
    pub fragment_offset: u16,
    /// Of the data after the header.
    pub payload_len: usize,
}

pub fn write_ipv4(out: &mut [u8], header: &Ipv4Write) {
    write_ipv4_options(out, header, &[]);
}

/// As [`write_ipv4`], with options after the header, which have to be whole words: IGMP's Router Alert.
pub fn write_ipv4_options(out: &mut [u8], header: &Ipv4Write, options: &[u8]) {
    let length = IPV4_HEADER + options.len();
    out[0] = 0x40 | (length / 4) as u8;
    out[1] = 0;
    out[2..4].copy_from_slice(&((length + header.payload_len) as u16).to_be_bytes());
    out[4..6].copy_from_slice(&header.id.to_be_bytes());
    let mut flags = header.fragment_offset >> 3;
    if header.dont_fragment {
        flags |= 0x4000;
    }
    if header.more_fragments {
        flags |= 0x2000;
    }
    out[6..8].copy_from_slice(&flags.to_be_bytes());
    out[8] = header.ttl;
    out[9] = header.protocol;
    out[10..12].fill(0);
    out[12..16].copy_from_slice(&header.src.octets());
    out[16..20].copy_from_slice(&header.dst.octets());
    out[IPV4_HEADER..length].copy_from_slice(options);
    let sum = checksum::of(&out[..length]);
    out[10..12].copy_from_slice(&sum.to_be_bytes());
}

/// A valid IPv6 packet, before anything is known of its extension headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv6<'a> {
    pub src: Ipv6Addr,
    pub dst: Ipv6Addr,
    pub next_header: u8,
    pub hop_limit: u8,
    pub payload: &'a [u8],
}

impl<'a> Ipv6<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if *data.first()? >> 4 != 6 {
            return None;
        }
        let length = usize::from(be16(data, 4)?);
        Some(Self {
            src: Ipv6Addr::from(array::<16>(data, 8)?),
            dst: Ipv6Addr::from(array::<16>(data, 24)?),
            next_header: *data.get(6)?,
            hop_limit: *data.get(7)?,
            payload: data.get(IPV6_HEADER..IPV6_HEADER + length)?,
        })
    }
}

pub fn write_ipv6(out: &mut [u8], src: Ipv6Addr, dst: Ipv6Addr, next_header: u8, hop_limit: u8, payload_len: usize) {
    out[0..4].copy_from_slice(&[0x60, 0, 0, 0]);
    out[4..6].copy_from_slice(&(payload_len as u16).to_be_bytes());
    out[6] = next_header;
    out[7] = hop_limit;
    out[8..24].copy_from_slice(&src.octets());
    out[24..40].copy_from_slice(&dst.octets());
}

pub const IPV6_HOP_BY_HOP: u8 = 0;
pub const IPV6_ROUTING: u8 = 43;
pub const IPV6_FRAGMENT: u8 = 44;
pub const IPV6_NO_NEXT: u8 = 59;
pub const IPV6_DESTINATION: u8 = 60;
pub const IPV6_FRAGMENT_HEADER: usize = 8;

/// What a fragment header says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv6Fragment {
    pub id: u32,
    pub offset: u16,
    pub more: bool,
}

/// What's left of an IPv6 packet once its extension headers have been gone through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv6Upper<'a> {
    pub protocol: u8,
    pub fragment: Option<Ipv6Fragment>,
    pub payload: &'a [u8],
}

/// Goes through a packet's extension headers. Each is at least 8 bytes, so a chain of them can't take
/// long however it's built. Options that must be understood, and aren't, make the packet invalid, and
/// so does a routing header with segments left, as this is no router. After a fragment header it stops:
/// what's behind that isn't all here.
pub fn ipv6_upper_layer(first: u8, payload: &[u8]) -> Option<Ipv6Upper<'_>> {
    let mut next = first;
    let mut data = payload;
    let mut position = 0usize;
    loop {
        match next {
            IPV6_HOP_BY_HOP | IPV6_DESTINATION | IPV6_ROUTING => {
                // RFC 8200 has hop-by-hop options only first.
                if next == IPV6_HOP_BY_HOP && position != 0 {
                    return None;
                }
                let length = (usize::from(*data.get(1)?) + 1) * 8;
                let header = data.get(..length)?;
                if next == IPV6_ROUTING {
                    if header[3] != 0 {
                        return None;
                    }
                } else {
                    check_ipv6_options(header.get(2..)?)?;
                }
                next = header[0];
                data = data.get(length..)?;
            }
            IPV6_FRAGMENT => {
                let bits = be16(data, 2)?;
                return Some(Ipv6Upper {
                    protocol: *data.first()?,
                    fragment: Some(Ipv6Fragment {
                        id: be32(data, 4)?,
                        offset: bits & 0xfff8,
                        more: bits & 1 != 0,
                    }),
                    payload: data.get(IPV6_FRAGMENT_HEADER..)?,
                });
            }
            IPV6_NO_NEXT => return None,
            protocol => {
                return Some(Ipv6Upper {
                    protocol,
                    fragment: None,
                    payload: data,
                });
            }
        }
        position += 1;
    }
}

fn check_ipv6_options(mut options: &[u8]) -> Option<()> {
    while let Some(&kind) = options.first() {
        if kind == 0 {
            options = &options[1..];
            continue;
        }
        let length = usize::from(*options.get(1)?);
        // The top two bits say what to do if it's not understood, and only 00 says to carry on.
        if kind >> 6 != 0 {
            return None;
        }
        options = options.get(2 + length..)?;
    }
    Some(())
}

/// A valid ICMP message of either version, with its checksum checked by whoever knows which it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Icmp<'a> {
    pub kind: u8,
    pub code: u8,
    /// The four bytes after the checksum: an echo's identifier and sequence number, for example.
    pub rest: [u8; 4],
    pub payload: &'a [u8],
}

impl<'a> Icmp<'a> {
    fn fields(data: &'a [u8]) -> Option<Self> {
        Some(Self {
            kind: *data.first()?,
            code: *data.get(1)?,
            rest: array(data, 4)?,
            payload: data.get(ICMP_HEADER..)?,
        })
    }

    pub fn parse_v4(data: &'a [u8]) -> Option<Self> {
        if checksum::of(data) != 0 {
            return None;
        }
        Self::fields(data)
    }

    pub fn parse_v6(data: &'a [u8], src: Ipv6Addr, dst: Ipv6Addr) -> Option<Self> {
        if checksum::transport(IpAddr::V6(src), IpAddr::V6(dst), PROTO_ICMPV6, data) != 0 {
            return None;
        }
        Self::fields(data)
    }
}

/// Fills in an ICMP header in front of data already at `out[ICMP_HEADER..]`. With an IPv6 pair given
/// its checksum takes in the pseudo-header, and without one it's ICMPv4's.
pub fn write_icmp(out: &mut [u8], kind: u8, code: u8, rest: [u8; 4], v6: Option<(Ipv6Addr, Ipv6Addr)>) {
    out[0] = kind;
    out[1] = code;
    out[2..4].fill(0);
    out[4..8].copy_from_slice(&rest);
    let sum = match v6 {
        Some((src, dst)) => checksum::transport(IpAddr::V6(src), IpAddr::V6(dst), PROTO_ICMPV6, out),
        None => checksum::of(out),
    };
    out[2..4].copy_from_slice(&sum.to_be_bytes());
}

/// A valid UDP datagram, with its checksum checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Udp<'a> {
    pub src_port: u16,
    pub dst_port: u16,
    pub payload: &'a [u8],
}

impl<'a> Udp<'a> {
    pub fn parse(data: &'a [u8], src: IpAddr, dst: IpAddr) -> Option<Self> {
        let length = usize::from(be16(data, 4)?);
        if length < UDP_HEADER {
            return None;
        }
        let datagram = data.get(..length)?;
        let carried = be16(data, 6)?;
        // Zero says there's no checksum, which only IPv4 allows.
        if (carried != 0 || src.is_ipv6()) && checksum::transport(src, dst, PROTO_UDP, datagram) != 0 {
            return None;
        }
        Some(Self {
            src_port: be16(data, 0)?,
            dst_port: be16(data, 2)?,
            payload: datagram.get(UDP_HEADER..)?,
        })
    }
}

/// Fills in a UDP header in front of data already at `out[UDP_HEADER..]`, all of which is the datagram.
pub fn write_udp(out: &mut [u8], src: IpAddr, dst: IpAddr, src_port: u16, dst_port: u16) {
    let length = out.len() as u16;
    out[0..2].copy_from_slice(&src_port.to_be_bytes());
    out[2..4].copy_from_slice(&dst_port.to_be_bytes());
    out[4..6].copy_from_slice(&length.to_be_bytes());
    out[6..8].fill(0);
    let sum = match checksum::transport(src, dst, PROTO_UDP, out) {
        // What would be zero is sent as all ones, since zero means there's none.
        0 => 0xffff,
        sum => sum,
    };
    out[6..8].copy_from_slice(&sum.to_be_bytes());
}

pub const TCP_FIN: u8 = 0x01;
pub const TCP_SYN: u8 = 0x02;
pub const TCP_RST: u8 = 0x04;
pub const TCP_PSH: u8 = 0x08;
pub const TCP_ACK: u8 = 0x10;
pub const TCP_URG: u8 = 0x20;

/// A valid TCP segment, with its checksum and options checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tcp<'a> {
    pub src_port: u16,
    pub dst_port: u16,
    pub seq: u32,
    pub ack: u32,
    pub flags: u8,
    pub window: u16,
    pub mss: Option<u16>,
    pub payload: &'a [u8],
}

impl<'a> Tcp<'a> {
    pub fn parse(data: &'a [u8], src: IpAddr, dst: IpAddr) -> Option<Self> {
        if checksum::transport(src, dst, PROTO_TCP, data) != 0 {
            return None;
        }
        Self::parse_unchecked(data)
    }

    /// The same, for what's already known to have a right checksum, or doesn't need one.
    pub fn parse_unchecked(data: &'a [u8]) -> Option<Self> {
        let header = usize::from(*data.get(12)? >> 4) * 4;
        if header < TCP_HEADER {
            return None;
        }
        let mss = parse_tcp_options(data.get(TCP_HEADER..header)?)?;
        Some(Self {
            src_port: be16(data, 0)?,
            dst_port: be16(data, 2)?,
            seq: be32(data, 4)?,
            ack: be32(data, 8)?,
            flags: *data.get(13)?,
            window: be16(data, 14)?,
            mss,
            payload: data.get(header..)?,
        })
    }

    pub fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }
}

/// The only option that matters here is the maximum segment size. A length that runs off the end, or
/// that's too short to have included itself, makes the segment invalid.
fn parse_tcp_options(mut options: &[u8]) -> Option<Option<u16>> {
    let mut mss = None;
    while let Some(&kind) = options.first() {
        match kind {
            0 => break,
            1 => options = &options[1..],
            _ => {
                let length = usize::from(*options.get(1)?);
                if length < 2 {
                    return None;
                }
                let option = options.get(..length)?;
                if kind == 2 {
                    if length != 4 {
                        return None;
                    }
                    mss = Some(u16::from_be_bytes([option[2], option[3]]));
                }
                options = &options[length..];
            }
        }
    }
    Some(mss)
}

/// How a TCP header is to be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TcpWrite {
    pub src_port: u16,
    pub dst_port: u16,
    pub seq: u32,
    pub ack: u32,
    pub flags: u8,
    pub window: u16,
    pub mss: Option<u16>,
}

impl TcpWrite {
    /// How long the header is going to be.
    pub fn header_len(&self) -> usize {
        TCP_HEADER + if self.mss.is_some() { 4 } else { 0 }
    }
}

/// Fills in a TCP header in front of data already behind it, all of `out` being the segment.
pub fn write_tcp(out: &mut [u8], header: &TcpWrite, src: IpAddr, dst: IpAddr) {
    out[0..2].copy_from_slice(&header.src_port.to_be_bytes());
    out[2..4].copy_from_slice(&header.dst_port.to_be_bytes());
    out[4..8].copy_from_slice(&header.seq.to_be_bytes());
    out[8..12].copy_from_slice(&header.ack.to_be_bytes());
    out[12] = (header.header_len() as u8 / 4) << 4;
    out[13] = header.flags;
    out[14..16].copy_from_slice(&header.window.to_be_bytes());
    out[16..20].fill(0);
    if let Some(mss) = header.mss {
        out[20] = 2;
        out[21] = 4;
        out[22..24].copy_from_slice(&mss.to_be_bytes());
    }
    let sum = checksum::transport(src, dst, PROTO_TCP, out);
    out[16..18].copy_from_slice(&sum.to_be_bytes());
}

/// The multicast Ethernet address an IPv6 multicast address goes to: RFC 2464.
pub fn ipv6_multicast_mac(address: Ipv6Addr) -> [u8; 6] {
    let octets = address.octets();
    [0x33, 0x33, octets[12], octets[13], octets[14], octets[15]]
}

/// The multicast Ethernet address an IPv4 multicast address goes to: RFC 1112.
pub fn ipv4_multicast_mac(address: Ipv4Addr) -> [u8; 6] {
    let octets = address.octets();
    [0x01, 0x00, 0x5e, octets[1] & 0x7f, octets[2], octets[3]]
}

/// The solicited-node multicast address an address is looked up by: RFC 4291.
pub fn solicited_node(address: Ipv6Addr) -> Ipv6Addr {
    let octets = address.octets();
    Ipv6Addr::from([
        0xff, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xff, octets[13], octets[14], octets[15],
    ])
}

/// The link-local address that comes from a MAC address by EUI-64: RFC 4291, appendix A.
pub fn ipv6_link_local(mac: [u8; 6]) -> Ipv6Addr {
    with_interface_id([0xfe, 0x80, 0, 0, 0, 0, 0, 0], mac)
}

/// An address on a /64 with the interface identifier that comes from a MAC address.
pub fn with_interface_id(prefix: [u8; 8], mac: [u8; 6]) -> Ipv6Addr {
    let mut octets = [0; 16];
    octets[..8].copy_from_slice(&prefix);
    octets[8] = mac[0] ^ 2;
    octets[9] = mac[1];
    octets[10] = mac[2];
    octets[11] = 0xff;
    octets[12] = 0xfe;
    octets[13] = mac[3];
    octets[14] = mac[4];
    octets[15] = mac[5];
    Ipv6Addr::from(octets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    const A: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
    const B: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
    const A6: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);
    const B6: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 2);

    fn ipv4_packet(payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0; IPV4_HEADER + payload.len()];
        write_ipv4(
            &mut out,
            &Ipv4Write {
                src: A,
                dst: B,
                protocol: PROTO_UDP,
                ttl: 64,
                id: 7,
                dont_fragment: true,
                more_fragments: false,
                fragment_offset: 0,
                payload_len: payload.len(),
            },
        );
        out[IPV4_HEADER..].copy_from_slice(payload);
        out
    }

    #[test]
    fn ethernet_takes_a_frame_apart() {
        let mut frame = vec![0; 20];
        write_ethernet(&mut frame, [1; 6], [2; 6], ETHERTYPE_ARP);
        let parsed = Ethernet::parse(&frame).unwrap();
        assert_eq!(parsed.dst, [1; 6]);
        assert_eq!(parsed.src, [2; 6]);
        assert_eq!(parsed.ethertype, ETHERTYPE_ARP);
        assert_eq!(parsed.payload.len(), 6);
        assert!(Ethernet::parse(&frame[..13]).is_none());
    }

    #[test]
    fn arp_goes_there_and_back_and_only_for_ipv4_on_ethernet() {
        let arp = Arp {
            operation: ARP_REQUEST,
            sender_mac: [1; 6],
            sender_ip: A,
            target_mac: [0; 6],
            target_ip: B,
        };
        let mut bytes = [0; ARP_PACKET];
        arp.write(&mut bytes);
        assert_eq!(Arp::parse(&bytes), Some(arp));
        assert_eq!(Arp::parse(&bytes[..ARP_PACKET - 1]), None);
        for at in [1, 3, 4, 5] {
            let mut wrong = bytes;
            wrong[at] ^= 0x40;
            assert_eq!(Arp::parse(&wrong), None, "byte {at}");
        }
    }

    #[test]
    fn ipv4_goes_there_and_back() {
        let packet = ipv4_packet(b"hello");
        let parsed = Ipv4::parse(&packet).unwrap();
        assert_eq!(parsed.src, A);
        assert_eq!(parsed.dst, B);
        assert_eq!(parsed.protocol, PROTO_UDP);
        assert_eq!(parsed.ttl, 64);
        assert_eq!(parsed.id, 7);
        assert!(!parsed.is_fragment());
        assert_eq!(parsed.payload, b"hello");
    }

    #[test]
    fn padding_behind_an_ipv4_packet_isnt_part_of_it() {
        let mut packet = ipv4_packet(b"hi");
        packet.extend_from_slice(&[0; 20]);
        assert_eq!(Ipv4::parse(&packet).unwrap().payload, b"hi");
    }

    #[test]
    fn ipv4_with_anything_wrong_in_its_header_is_refused() {
        let good = ipv4_packet(b"hello");
        // Any change to a header byte shows in its checksum, or breaks its lengths.
        for at in 0..IPV4_HEADER {
            let mut bad = good.clone();
            bad[at] ^= 0x55;
            assert!(Ipv4::parse(&bad).is_none(), "byte {at}");
        }
        // A version or header length that's wrong with a right checksum.
        for first in [0x65, 0x44, 0x40, 0x4f] {
            let mut bad = good.clone();
            bad[0] = first;
            bad[10..12].fill(0);
            let sum = checksum::of(&bad[..IPV4_HEADER]);
            bad[10..12].copy_from_slice(&sum.to_be_bytes());
            assert!(Ipv4::parse(&bad).is_none(), "{first:#x}");
        }
        // Lengths that don't fit the buffer, or the header, with a right checksum.
        for total in [0u16, 19, 26, 0xffff] {
            let mut bad = good.clone();
            bad[2..4].copy_from_slice(&total.to_be_bytes());
            bad[10..12].fill(0);
            let sum = checksum::of(&bad[..IPV4_HEADER]);
            bad[10..12].copy_from_slice(&sum.to_be_bytes());
            assert!(Ipv4::parse(&bad).is_none(), "{total}");
        }
        assert!(Ipv4::parse(&good[..good.len() - 1]).is_none());
    }

    #[test]
    fn ipv4_fragment_fields_come_out_in_bytes() {
        let mut out = vec![0; IPV4_HEADER + 8];
        write_ipv4(
            &mut out,
            &Ipv4Write {
                src: A,
                dst: B,
                protocol: PROTO_UDP,
                ttl: 1,
                id: 9,
                dont_fragment: false,
                more_fragments: true,
                fragment_offset: 1480,
                payload_len: 8,
            },
        );
        let parsed = Ipv4::parse(&out).unwrap();
        assert!(parsed.more_fragments);
        assert_eq!(parsed.fragment_offset, 1480);
        assert!(parsed.is_fragment());
    }

    #[test]
    fn ipv6_goes_there_and_back() {
        let mut out = vec![0; IPV6_HEADER + 3];
        write_ipv6(&mut out, A6, B6, PROTO_UDP, 64, 3);
        out[IPV6_HEADER..].copy_from_slice(&[7, 8, 9]);
        let parsed = Ipv6::parse(&out).unwrap();
        assert_eq!((parsed.src, parsed.dst), (A6, B6));
        assert_eq!(parsed.next_header, PROTO_UDP);
        assert_eq!(parsed.hop_limit, 64);
        assert_eq!(parsed.payload, [7, 8, 9]);
        assert!(Ipv6::parse(&out[..IPV6_HEADER + 2]).is_none());
        out[0] = 0x40;
        assert!(Ipv6::parse(&out).is_none());
    }

    #[test]
    fn extension_headers_are_walked_to_the_protocol() {
        // Hop-by-hop with padding, then destination options, then UDP.
        let mut chain = vec![IPV6_DESTINATION, 0, 1, 4, 0, 0, 0, 0];
        chain.extend_from_slice(&[PROTO_UDP, 0, 0, 0, 0, 0, 0, 0]);
        chain.extend_from_slice(b"data");
        let upper = ipv6_upper_layer(IPV6_HOP_BY_HOP, &chain).unwrap();
        assert_eq!(upper.protocol, PROTO_UDP);
        assert_eq!(upper.payload, b"data");
        assert_eq!(upper.fragment, None);
    }

    #[test]
    fn a_fragment_header_stops_the_walk() {
        let mut chain = vec![PROTO_TCP, 0];
        chain.extend_from_slice(&0x0009u16.to_be_bytes());
        chain.extend_from_slice(&5u32.to_be_bytes());
        chain.extend_from_slice(b"more");
        let upper = ipv6_upper_layer(IPV6_FRAGMENT, &chain).unwrap();
        assert_eq!(upper.protocol, PROTO_TCP);
        assert_eq!(
            upper.fragment,
            Some(Ipv6Fragment {
                id: 5,
                offset: 8,
                more: true
            })
        );
        assert_eq!(upper.payload, b"more");
    }

    #[test]
    fn bad_extension_chains_are_refused() {
        // Hop-by-hop anywhere but first.
        assert!(
            ipv6_upper_layer(
                IPV6_DESTINATION,
                &[0, 0, 1, 4, 0, 0, 0, 0, PROTO_UDP, 0, 0, 0, 0, 0, 0, 0]
            )
            .is_none()
        );
        // A header running off the end.
        assert!(ipv6_upper_layer(IPV6_DESTINATION, &[PROTO_UDP, 200, 0, 0]).is_none());
        // An option that must be understood.
        assert!(ipv6_upper_layer(IPV6_DESTINATION, &[PROTO_UDP, 0, 0x80, 4, 0, 0, 0, 0]).is_none());
        // An option running off the end of its header.
        assert!(ipv6_upper_layer(IPV6_DESTINATION, &[PROTO_UDP, 0, 1, 200, 0, 0, 0, 0]).is_none());
        // A routing header with segments left.
        assert!(ipv6_upper_layer(IPV6_ROUTING, &[PROTO_UDP, 0, 0, 1, 0, 0, 0, 0]).is_none());
        assert!(ipv6_upper_layer(IPV6_NO_NEXT, &[]).is_none());
    }

    #[test]
    fn a_long_chain_of_extension_headers_comes_to_an_end() {
        let mut chain = Vec::new();
        for _ in 0..8000 {
            chain.extend_from_slice(&[IPV6_DESTINATION, 0, 1, 4, 0, 0, 0, 0]);
        }
        assert_eq!(ipv6_upper_layer(IPV6_DESTINATION, &chain), None);
    }

    #[test]
    fn icmp_checks_its_checksum() {
        let mut out = vec![0; ICMP_HEADER + 4];
        out[ICMP_HEADER..].copy_from_slice(b"ping");
        write_icmp(&mut out, 8, 0, [0, 1, 0, 2], None);
        let parsed = Icmp::parse_v4(&out).unwrap();
        assert_eq!((parsed.kind, parsed.code, parsed.rest), (8, 0, [0, 1, 0, 2]));
        assert_eq!(parsed.payload, b"ping");
        out[9] ^= 1;
        assert!(Icmp::parse_v4(&out).is_none());
    }

    #[test]
    fn icmpv6s_checksum_includes_the_addresses() {
        let mut out = vec![0; ICMP_HEADER + 4];
        write_icmp(&mut out, 128, 0, [0; 4], Some((A6, B6)));
        assert!(Icmp::parse_v6(&out, A6, B6).is_some());
        assert!(
            Icmp::parse_v6(&out, B6, A6).is_some(),
            "the sum doesn't depend on the order"
        );
        assert!(Icmp::parse_v6(&out, A6, A6).is_none());
        assert!(Icmp::parse_v4(&out).is_none());
    }

    fn udp_datagram(src: IpAddr, dst: IpAddr, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0; UDP_HEADER + payload.len()];
        out[UDP_HEADER..].copy_from_slice(payload);
        write_udp(&mut out, src, dst, 1000, 2000);
        out
    }

    #[test]
    fn udp_goes_there_and_back() {
        let (a, b) = (IpAddr::V4(A), IpAddr::V4(B));
        let out = udp_datagram(a, b, b"abc");
        let parsed = Udp::parse(&out, a, b).unwrap();
        assert_eq!((parsed.src_port, parsed.dst_port), (1000, 2000));
        assert_eq!(parsed.payload, b"abc");
        assert!(Udp::parse(&out, b, IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4))).is_none());
    }

    #[test]
    fn udp_with_no_checksum_is_for_ipv4_only() {
        let (a, b) = (IpAddr::V4(A), IpAddr::V4(B));
        let mut out = udp_datagram(a, b, b"abc");
        out[6..8].fill(0);
        assert!(Udp::parse(&out, a, b).is_some());
        let (a, b) = (IpAddr::V6(A6), IpAddr::V6(B6));
        let mut out = udp_datagram(a, b, b"abc");
        out[6..8].fill(0);
        assert!(Udp::parse(&out, a, b).is_none());
    }

    #[test]
    fn a_udp_checksum_that_comes_to_zero_is_sent_as_all_ones() {
        // Find data whose checksum is zero, by making the last word make it so.
        let (a, b) = (IpAddr::V4(A), IpAddr::V4(B));
        let mut seen = false;
        for fill in 0..=0xffffu16 {
            let out = udp_datagram(a, b, &fill.to_be_bytes());
            if u16::from_be_bytes([out[6], out[7]]) == 0xffff {
                seen = true;
                assert!(Udp::parse(&out, a, b).is_some());
            }
            assert_ne!(u16::from_be_bytes([out[6], out[7]]), 0);
        }
        assert!(seen);
    }

    #[test]
    fn udp_lengths_that_dont_add_up_are_refused() {
        let (a, b) = (IpAddr::V4(A), IpAddr::V4(B));
        let good = udp_datagram(a, b, b"abcd");
        for length in [0u16, 7, 13, 0xffff] {
            let mut bad = good.clone();
            bad[4..6].copy_from_slice(&length.to_be_bytes());
            bad[6..8].fill(0);
            assert!(Udp::parse(&bad, a, b).is_none(), "{length}");
        }
    }

    #[test]
    fn tcp_goes_there_and_back_with_its_options() {
        let (a, b) = (IpAddr::V4(A), IpAddr::V4(B));
        let header = TcpWrite {
            src_port: 1,
            dst_port: 2,
            seq: 3,
            ack: 4,
            flags: TCP_SYN | TCP_ACK,
            window: 5,
            mss: Some(1460),
        };
        let mut out = vec![0; header.header_len() + 2];
        out[header.header_len()..].copy_from_slice(b"hi");
        write_tcp(&mut out, &header, a, b);
        let parsed = Tcp::parse(&out, a, b).unwrap();
        assert_eq!((parsed.src_port, parsed.dst_port, parsed.seq, parsed.ack), (1, 2, 3, 4));
        assert!(parsed.has(TCP_SYN) && parsed.has(TCP_ACK) && !parsed.has(TCP_FIN));
        assert_eq!(parsed.window, 5);
        assert_eq!(parsed.mss, Some(1460));
        assert_eq!(parsed.payload, b"hi");
        out[25] ^= 1;
        assert!(Tcp::parse(&out, a, b).is_none());
    }

    fn with_options(options: &[u8]) -> Vec<u8> {
        let mut out = vec![0; TCP_HEADER];
        out[12] = ((TCP_HEADER + options.len()) as u8 / 4) << 4;
        out.extend_from_slice(options);
        out
    }

    #[test]
    fn tcp_options_are_walked_with_care() {
        let found = |options: &[u8]| Tcp::parse_unchecked(&with_options(options)).map(|t| t.mss);
        // Padding, an unknown option, then the one that matters.
        assert_eq!(found(&[1, 1, 8, 4, 0, 0, 2, 4, 5, 0, 1, 1]), Some(Some(1280)));
        assert_eq!(found(&[8, 4, 0, 0, 2, 4, 5, 0]), Some(Some(1280)));
        assert_eq!(found(&[0, 2, 4, 5]), Some(None), "nothing counts after the end");
        assert_eq!(found(&[8, 0, 0, 0]), None, "length 0 would never end");
        assert_eq!(found(&[8, 1, 0, 0]), None, "length 1 would never end");
        assert_eq!(found(&[8, 5, 0, 0]), None, "runs off the end");
        assert_eq!(found(&[2, 3, 0, 0]), None, "the wrong size for what it is");
        assert_eq!(found(&[2, 6, 0, 0, 0, 0, 1, 1]), None);
    }

    #[test]
    fn a_tcp_header_length_too_short_or_past_the_data_is_refused() {
        let mut bad = vec![0; TCP_HEADER];
        for offset in [0u8, 4] {
            bad[12] = offset << 4;
            assert!(Tcp::parse_unchecked(&bad).is_none());
        }
        bad[12] = 6 << 4;
        assert!(Tcp::parse_unchecked(&bad).is_none());
        bad[12] = 5 << 4;
        assert!(Tcp::parse_unchecked(&bad).is_some());
        assert!(Tcp::parse_unchecked(&bad[..19]).is_none());
    }

    #[test]
    fn addresses_derived_from_a_mac_are_those_of_the_rfcs() {
        let mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        assert_eq!(
            ipv6_link_local(mac),
            "fe80::5054:ff:fe12:3456".parse::<Ipv6Addr>().unwrap()
        );
        assert_eq!(
            solicited_node("fe80::5054:ff:fe12:3456".parse().unwrap()),
            "ff02::1:ff12:3456".parse::<Ipv6Addr>().unwrap()
        );
        assert_eq!(
            ipv6_multicast_mac("ff02::1:ff12:3456".parse().unwrap()),
            [0x33, 0x33, 0xff, 0x12, 0x34, 0x56]
        );
        assert_eq!(
            ipv4_multicast_mac(Ipv4Addr::new(239, 129, 2, 3)),
            [0x01, 0x00, 0x5e, 0x01, 0x02, 0x03]
        );
    }

    #[test]
    fn parsers_dont_panic_on_anything() {
        let mut rng = Rng::new(2);
        let (a, b) = (IpAddr::V4(A), IpAddr::V4(B));
        for _ in 0..200_000 {
            let len = rng.below(100) as usize;
            let mut data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            // Half of them start out looking like what each parser wants.
            if rng.below(2) == 0 && !data.is_empty() {
                data[0] = if rng.below(2) == 0 { 0x45 } else { 0x60 };
            }
            let _ = Ethernet::parse(&data);
            let _ = Arp::parse(&data);
            let _ = Ipv4::parse(&data);
            let _ = Ipv6::parse(&data);
            let _ = Icmp::parse_v4(&data);
            let _ = Icmp::parse_v6(&data, A6, B6);
            let _ = Udp::parse(&data, a, b);
            let _ = Tcp::parse_unchecked(&data);
            let _ = ipv6_upper_layer(rng.next() as u8, &data);
        }
    }
}
