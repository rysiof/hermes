//! RFC 6282's IPHC: an IPv6 header in as little as two bytes, with what can be worked out from the link
//! layer's addresses, or from a context shared by the network, left out; and its NHC for UDP, the ports in as
//! little as a byte and the length always left out.
//!
//! A context is a /64 prefix, by its number, 0 to 15. Context 0 is implied when no CID byte is sent.
//! An address is compressed against one only if it's configured and its prefix is the address's, and an
//! address that names a context that isn't configured makes the whole packet unreadable: RFC 6282 §3.1.1
//! says to drop it, as there's no knowing what its address was.
//!
//! Not here: multicast addresses compressed by context (DAC with M, RFC 3306's prefix-based ones), NHC for
//! extension headers, and an elided UDP checksum, which is only allowed where something above says so and
//! nothing here does: one that comes is worked out again.

use crate::ieee802154::frame::Address;
use crate::net::checksum;
use core::net::{IpAddr, Ipv6Addr};

pub const IPV6_HEADER: usize = 40;
pub const UDP_HEADER: usize = 8;
const PROTO_UDP: u8 = 17;

/// The dispatch of an IPHC header is 011 in its top three bits.
pub const DISPATCH_IPHC: u8 = 0b0110_0000;
const DISPATCH_IPHC_MASK: u8 = 0b1110_0000;
/// An uncompressed IPv6 header follows: RFC 4944's IPv6 dispatch.
pub const DISPATCH_IPV6: u8 = 0x41;

const NHC_UDP: u8 = 0b1111_0000;
const NHC_UDP_MASK: u8 = 0b1111_1000;
const NHC_UDP_CHECKSUM_ELIDED: u8 = 0b0000_0100;

/// The prefixes the network has numbered, each a /64.
pub type Contexts = [Option<[u8; 8]>; 16];

pub const NO_CONTEXTS: Contexts = [None; 16];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// Shorter than its fields, or more than there's room for.
    Length,
    /// A form RFC 6282 reserves, or one not done here.
    Unsupported,
    /// It names a context that isn't configured.
    UnknownContext,
    /// Not an IPv6 packet.
    NotIpv6,
}

/// The interface identifier a link-layer address stands for: an EUI-64 with its U/L bit flipped, or a
/// short address as 0000:00ff:fe00:XXXX.
pub fn interface_id(address: Address) -> Option<[u8; 8]> {
    match address {
        Address::Extended(ext) => {
            let mut iid = ext.to_be_bytes();
            iid[0] ^= 0x02;
            Some(iid)
        }
        Address::Short(short) => {
            let [high, low] = short.to_be_bytes();
            Some([0, 0, 0, 0xff, 0xfe, 0, high, low])
        }
        Address::None => None,
    }
}

/// The link-layer address an interface identifier came from, if it came from one.
pub fn link_address(iid: [u8; 8]) -> Address {
    if iid[..6] == [0, 0, 0, 0xff, 0xfe, 0] {
        Address::Short(u16::from_be_bytes([iid[6], iid[7]]))
    } else {
        let mut ext = iid;
        ext[0] ^= 0x02;
        Address::Extended(u64::from_be_bytes(ext))
    }
}

const LINK_LOCAL: [u8; 8] = [0xfe, 0x80, 0, 0, 0, 0, 0, 0];
const SHORT_IID: [u8; 6] = [0, 0, 0, 0xff, 0xfe, 0];

fn split(address: Ipv6Addr) -> ([u8; 8], [u8; 8]) {
    let o = address.octets();
    let (mut prefix, mut iid) = ([0; 8], [0; 8]);
    prefix.copy_from_slice(&o[..8]);
    iid.copy_from_slice(&o[8..]);
    (prefix, iid)
}

/// How a unicast address is sent: the mode bits, and which of its bytes go inline.
fn unicast_mode(iid: [u8; 8], link: Address) -> (u8, core::ops::Range<usize>) {
    if interface_id(link) == Some(iid) {
        (0b11, 16..16)
    } else if iid[..6] == SHORT_IID {
        (0b10, 14..16)
    } else {
        (0b01, 8..16)
    }
}

fn context_for(prefix: [u8; 8], contexts: &Contexts) -> Option<u8> {
    contexts.iter().position(|c| *c == Some(prefix)).map(|i| i as u8)
}

struct Writer<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl Writer<'_> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let end = self.at + bytes.len();
        self.out
            .get_mut(self.at..end)
            .ok_or(Error::Length)?
            .copy_from_slice(bytes);
        self.at = end;
        Ok(())
    }
}

/// What [`compress`] did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Compressed {
    /// Bytes written.
    pub written: usize,
    /// Bytes of the packet the written header stands for: its IPv6 header, and its UDP header if that
    /// was compressed too. The rest goes as it is.
    pub consumed: usize,
}

/// Compresses the headers of an IPv6 packet sent from `src` to `dst` on the link.
pub fn compress(
    packet: &[u8],
    src: Address,
    dst: Address,
    contexts: &Contexts,
    out: &mut [u8],
) -> Result<Compressed, Error> {
    if packet.len() < IPV6_HEADER || packet[0] >> 4 != 6 {
        return Err(Error::NotIpv6);
    }
    let traffic_class = (packet[0] << 4) | (packet[1] >> 4);
    let flow = u32::from_be_bytes([0, packet[1] & 0x0f, packet[2], packet[3]]);
    let next_header = packet[6];
    let hop_limit = packet[7];
    let source = Ipv6Addr::from(<[u8; 16]>::try_from(&packet[8..24]).map_err(|_| Error::Length)?);
    let destination = Ipv6Addr::from(<[u8; 16]>::try_from(&packet[24..40]).map_err(|_| Error::Length)?);
    let udp = next_header == PROTO_UDP && packet.len() >= IPV6_HEADER + UDP_HEADER;

    let (ecn, dscp) = (traffic_class & 3, traffic_class >> 2);
    let tf: u8 = if traffic_class == 0 && flow == 0 {
        0b11
    } else if flow == 0 {
        0b10
    } else if dscp == 0 {
        0b01
    } else {
        0b00
    };
    let hlim: u8 = match hop_limit {
        1 => 0b01,
        64 => 0b10,
        255 => 0b11,
        _ => 0b00,
    };

    let mut sci = 0;
    let (sac, sam, src_inline) = if source.is_unspecified() {
        (true, 0b00, 0..0)
    } else {
        let (prefix, iid) = split(source);
        if prefix == LINK_LOCAL {
            let (mode, range) = unicast_mode(iid, src);
            (false, mode, range)
        } else if let Some(index) = context_for(prefix, contexts) {
            sci = index;
            let (mode, range) = unicast_mode(iid, src);
            (true, mode, range)
        } else {
            (false, 0b00, 0..16)
        }
    };
    let mut dci = 0;
    let multicast = destination.is_multicast();
    let o = destination.octets();
    let (dac, dam, dst_inline): (bool, u8, &[u8]) = if multicast {
        if o[1] == 0x02 && o[2..15].iter().all(|&b| b == 0) {
            (false, 0b11, &o[15..16])
        } else if o[2..13].iter().all(|&b| b == 0) {
            (false, 0b10, &[])
        } else if o[2..11].iter().all(|&b| b == 0) {
            (false, 0b01, &[])
        } else {
            (false, 0b00, &o[..])
        }
    } else {
        let (prefix, iid) = split(destination);
        if prefix == LINK_LOCAL {
            let (mode, range) = unicast_mode(iid, dst);
            (false, mode, &o[range])
        } else if let Some(index) = context_for(prefix, contexts) {
            dci = index;
            let (mode, range) = unicast_mode(iid, dst);
            (true, mode, &o[range])
        } else {
            (false, 0b00, &o[..])
        }
    };
    if !(sac && sam != 0b00) {
        sci = 0;
    }
    if !dac {
        dci = 0;
    }
    // Context 0 alone needs no CID byte.
    let cid = sci != 0 || dci != 0;

    let mut w = Writer { out, at: 0 };
    let first = DISPATCH_IPHC | tf << 3 | u8::from(udp) << 2 | hlim;
    let second =
        u8::from(cid) << 7 | u8::from(sac) << 6 | sam << 4 | u8::from(multicast) << 3 | u8::from(dac) << 2 | dam;
    w.put(&[first, second])?;
    if cid {
        w.put(&[sci << 4 | dci])?;
    }
    let flow_bytes = flow.to_be_bytes();
    match tf {
        0b00 => w.put(&[ecn << 6 | dscp, flow_bytes[1] & 0x0f, flow_bytes[2], flow_bytes[3]])?,
        0b01 => w.put(&[ecn << 6 | (flow_bytes[1] & 0x0f), flow_bytes[2], flow_bytes[3]])?,
        0b10 => w.put(&[ecn << 6 | dscp])?,
        _ => {}
    }
    if !udp {
        w.put(&[next_header])?;
    }
    if hlim == 0 {
        w.put(&[hop_limit])?;
    }
    w.put(&source.octets()[src_inline])?;
    if multicast && dam == 0b10 {
        w.put(&[o[1], o[13], o[14], o[15]])?;
    } else if multicast && dam == 0b01 {
        w.put(&[o[1], o[11], o[12], o[13], o[14], o[15]])?;
    } else {
        w.put(dst_inline)?;
    }
    let mut consumed = IPV6_HEADER;
    if udp {
        let u = &packet[IPV6_HEADER..];
        let src_port = u16::from_be_bytes([u[0], u[1]]);
        let dst_port = u16::from_be_bytes([u[2], u[3]]);
        if src_port & 0xfff0 == 0xf0b0 && dst_port & 0xfff0 == 0xf0b0 {
            w.put(&[NHC_UDP | 0b11, ((src_port & 0xf) << 4 | (dst_port & 0xf)) as u8])?;
        } else if dst_port & 0xff00 == 0xf000 {
            w.put(&[NHC_UDP | 0b01, u[0], u[1], u[3]])?;
        } else if src_port & 0xff00 == 0xf000 {
            w.put(&[NHC_UDP | 0b10, u[1], u[2], u[3]])?;
        } else {
            w.put(&[NHC_UDP, u[0], u[1], u[2], u[3]])?;
        }
        w.put(&u[6..8])?;
        consumed += UDP_HEADER;
    }
    Ok(Compressed {
        written: w.at,
        consumed,
    })
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Error> {
        let bytes = self.data.get(self.at..self.at + n).ok_or(Error::Length)?;
        self.at += n;
        Ok(bytes)
    }

    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
}

/// What [`decompress`] did: the headers it wrote, which want their lengths put in by [`finish`] once the
/// whole datagram is there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Decompressed {
    /// Bytes read of the compressed header.
    pub consumed: usize,
    /// Bytes of IPv6 and UDP header written.
    pub written: usize,
    /// Whether the UDP header was compressed, so its length is to be put in.
    pub udp: bool,
    /// And whether its checksum was left out, so it's to be worked out.
    pub udp_checksum_elided: bool,
}

fn unicast(mode: u8, r: &mut Reader<'_>, prefix: [u8; 8], link: Address) -> Result<[u8; 16], Error> {
    let mut o = [0; 16];
    o[..8].copy_from_slice(&prefix);
    match mode {
        0b01 => o[8..].copy_from_slice(r.take(8)?),
        0b10 => {
            o[8..14].copy_from_slice(&SHORT_IID);
            o[14..].copy_from_slice(r.take(2)?);
        }
        _ => o[8..].copy_from_slice(&interface_id(link).ok_or(Error::Unsupported)?),
    }
    Ok(o)
}

fn context(contexts: &Contexts, index: u8) -> Result<[u8; 8], Error> {
    contexts[usize::from(index & 0xf)].ok_or(Error::UnknownContext)
}

/// Reads an IPHC header at the front of `data`, which came from `src` to `dst` on the link, and writes the
/// IPv6 header it stands for, and the UDP header if that was compressed too, to the front of `out`.
pub fn decompress(
    data: &[u8],
    src: Address,
    dst: Address,
    contexts: &Contexts,
    out: &mut [u8],
) -> Result<Decompressed, Error> {
    let mut r = Reader { data, at: 0 };
    let first = r.byte()?;
    if first & DISPATCH_IPHC_MASK != DISPATCH_IPHC {
        return Err(Error::Unsupported);
    }
    let second = r.byte()?;
    let (tf, nh, hlim) = ((first >> 3) & 3, first & 4 != 0, first & 3);
    let (cid, sac, sam) = (second & 0x80 != 0, second & 0x40 != 0, (second >> 4) & 3);
    let (m, dac, dam) = (second & 0x08 != 0, second & 0x04 != 0, second & 3);
    let (sci, dci) = if cid {
        let byte = r.byte()?;
        (byte >> 4, byte & 0xf)
    } else {
        (0, 0)
    };
    let (mut ecn, mut dscp, mut flow) = (0u8, 0u8, 0u32);
    match tf {
        0b00 => {
            let b = r.take(4)?;
            ecn = b[0] >> 6;
            dscp = b[0] & 0x3f;
            flow = u32::from_be_bytes([0, b[1] & 0x0f, b[2], b[3]]);
        }
        0b01 => {
            let b = r.take(3)?;
            ecn = b[0] >> 6;
            flow = u32::from_be_bytes([0, b[0] & 0x0f, b[1], b[2]]);
        }
        0b10 => {
            let b = r.byte()?;
            ecn = b >> 6;
            dscp = b & 0x3f;
        }
        _ => {}
    }
    let next_header = if nh { PROTO_UDP } else { r.byte()? };
    let hop_limit = match hlim {
        0b01 => 1,
        0b10 => 64,
        0b11 => 255,
        _ => r.byte()?,
    };
    let source = match (sac, sam) {
        (false, 0b00) => <[u8; 16]>::try_from(r.take(16)?).map_err(|_| Error::Length)?,
        (false, mode) => unicast(mode, &mut r, LINK_LOCAL, src)?,
        (true, 0b00) => [0; 16],
        (true, mode) => {
            let prefix = context(contexts, sci)?;
            unicast(mode, &mut r, prefix, src)?
        }
    };
    let destination = match (m, dac, dam) {
        (false, false, 0b00) => <[u8; 16]>::try_from(r.take(16)?).map_err(|_| Error::Length)?,
        (false, false, mode) => unicast(mode, &mut r, LINK_LOCAL, dst)?,
        (false, true, 0b00) => return Err(Error::Unsupported),
        (false, true, mode) => {
            let prefix = context(contexts, dci)?;
            unicast(mode, &mut r, prefix, dst)?
        }
        (true, false, 0b00) => <[u8; 16]>::try_from(r.take(16)?).map_err(|_| Error::Length)?,
        (true, false, 0b01) => {
            let b = r.take(6)?;
            let mut o = [0; 16];
            o[0] = 0xff;
            o[1] = b[0];
            o[11..].copy_from_slice(&b[1..]);
            o
        }
        (true, false, 0b10) => {
            let b = r.take(4)?;
            let mut o = [0; 16];
            o[0] = 0xff;
            o[1] = b[0];
            o[13..].copy_from_slice(&b[1..]);
            o
        }
        (true, false, _) => {
            let mut o = [0; 16];
            o[0] = 0xff;
            o[1] = 0x02;
            o[15] = r.byte()?;
            o
        }
        (true, true, _) => return Err(Error::Unsupported),
    };
    if out.len() < IPV6_HEADER {
        return Err(Error::Length);
    }
    let traffic_class = dscp << 2 | ecn;
    out[0] = 0x60 | traffic_class >> 4;
    out[1] = (traffic_class << 4) | ((flow >> 16) as u8 & 0x0f);
    out[2] = (flow >> 8) as u8;
    out[3] = flow as u8;
    out[4..6].fill(0);
    out[6] = next_header;
    out[7] = hop_limit;
    out[8..24].copy_from_slice(&source);
    out[24..40].copy_from_slice(&destination);
    let mut done = Decompressed {
        consumed: 0,
        written: IPV6_HEADER,
        udp: false,
        udp_checksum_elided: false,
    };
    if nh {
        let nhc = r.byte()?;
        if nhc & NHC_UDP_MASK != NHC_UDP {
            return Err(Error::Unsupported);
        }
        let (src_port, dst_port) = match nhc & 3 {
            0b00 => {
                let b = r.take(4)?;
                ([b[0], b[1]], [b[2], b[3]])
            }
            0b01 => {
                let b = r.take(3)?;
                ([b[0], b[1]], [0xf0, b[2]])
            }
            0b10 => {
                let b = r.take(3)?;
                ([0xf0, b[0]], [b[1], b[2]])
            }
            _ => {
                let b = r.byte()?;
                ([0xf0, 0xb0 | b >> 4], [0xf0, 0xb0 | (b & 0xf)])
            }
        };
        let elided = nhc & NHC_UDP_CHECKSUM_ELIDED != 0;
        let sum = if elided {
            [0, 0]
        } else {
            <[u8; 2]>::try_from(r.take(2)?).map_err(|_| Error::Length)?
        };
        let u = out
            .get_mut(IPV6_HEADER..IPV6_HEADER + UDP_HEADER)
            .ok_or(Error::Length)?;
        u[0..2].copy_from_slice(&src_port);
        u[2..4].copy_from_slice(&dst_port);
        u[4..6].fill(0);
        u[6..8].copy_from_slice(&sum);
        done.written += UDP_HEADER;
        done.udp = true;
        done.udp_checksum_elided = elided;
    }
    done.consumed = r.at;
    Ok(done)
}

/// Puts the lengths into a whole datagram whose headers [`decompress`] wrote: the IPv6 payload length, and
/// the UDP length and, if it was left out, the checksum.
pub fn finish(datagram: &mut [u8], done: &Decompressed) -> Result<(), Error> {
    let payload = datagram.len().checked_sub(IPV6_HEADER).ok_or(Error::Length)?;
    let payload = u16::try_from(payload).map_err(|_| Error::Length)?;
    datagram[4..6].copy_from_slice(&payload.to_be_bytes());
    if done.udp {
        if usize::from(payload) < UDP_HEADER {
            return Err(Error::Length);
        }
        datagram[IPV6_HEADER + 4..IPV6_HEADER + 6].copy_from_slice(&payload.to_be_bytes());
        if done.udp_checksum_elided {
            let src = Ipv6Addr::from(<[u8; 16]>::try_from(&datagram[8..24]).map_err(|_| Error::Length)?);
            let dst = Ipv6Addr::from(<[u8; 16]>::try_from(&datagram[24..40]).map_err(|_| Error::Length)?);
            let sum = match checksum::transport(IpAddr::V6(src), IpAddr::V6(dst), PROTO_UDP, &datagram[IPV6_HEADER..]) {
                0 => 0xffff,
                sum => sum,
            };
            datagram[IPV6_HEADER + 6..IPV6_HEADER + 8].copy_from_slice(&sum.to_be_bytes());
        }
    }
    Ok(())
}
