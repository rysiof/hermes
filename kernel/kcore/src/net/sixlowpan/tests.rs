use super::frag::*;
use super::iphc::*;
use super::*;
use crate::ieee802154::frame::{Address, Frame};
use crate::net::checksum;
use crate::testutil::Rng;
use core::net::{IpAddr, Ipv6Addr};
use std::vec;
use std::vec::Vec;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

const A: Address = Address::Extended(0xf4ce_3600_0000_0001);
const B: Address = Address::Extended(0xf4ce_3600_0000_0002);

// Frames that scapy 2.8.0 compressed: its LoWPAN_IPHC and LoWPAN_NHC_UDP over IPv6 and UDP, in Dot15d4FCS.
// Traffic class is left at 0, as scapy takes its top two bits for ECN where RFC 6282 has the bottom two.
const V1: &str = "61cc01cdab020000000036cef4010000000036cef47e33f013881092fbc868656c6c6f206c6f7770616e433e";
const V2: &str = "61c801cdabffff010000000036cef47f1b123456789abcdef001f3124e1c78787826e4";
const V3: &str = "618801cdab0200010068330123453a118000000000010001709f";
const V4: &str = "61cc01cdab020000000036cef4010000000036cef47e0020010db800000000000000000000000120010db8000000000000000000000002f004d21633c47c636f6170dafd";

/// A datagram from what scapy sent, as this reads it.
fn read(psdu: &str) -> (Vec<u8>, Vec<u8>) {
    let psdu = hex(psdu);
    let frame = Frame::parse(&psdu).unwrap();
    let mut lowpan = Lowpan::<1, 1280>::new();
    let mut got = Vec::new();
    lowpan
        .input(frame.payload, frame.header.src, frame.header.dst, 0, |d| {
            got.extend_from_slice(d)
        })
        .unwrap();
    (got, frame.payload.to_vec())
}

fn udp_packet(src: Ipv6Addr, dst: Ipv6Addr, hop: u8, sport: u16, dport: u16, data: &[u8]) -> Vec<u8> {
    let mut p = vec![0; 48 + data.len()];
    crate::net::wire::write_ipv6(&mut p, src, dst, 17, hop, 8 + data.len());
    p[48..].copy_from_slice(data);
    crate::net::wire::write_udp(&mut p[40..], IpAddr::V6(src), IpAddr::V6(dst), sport, dport);
    p
}

fn ip(text: &str) -> Ipv6Addr {
    text.parse().unwrap()
}

#[test]
fn reads_what_scapy_compressed() {
    let (d, _) = read(V1);
    let want = udp_packet(
        ip("fe80::f6ce:3600:0:1"),
        ip("fe80::f6ce:3600:0:2"),
        64,
        5000,
        4242,
        b"hello lowpan",
    );
    assert_eq!(d, want);

    let (d, _) = read(V2);
    let want = udp_packet(
        ip("fe80::1234:5678:9abc:def0"),
        ip("ff02::1"),
        255,
        0xf0b1,
        0xf0b2,
        b"xxx",
    );
    assert_eq!(d, want);

    let (d, _) = read(V3);
    assert_eq!(d[0..4], [0x60, 0x01, 0x23, 0x45], "flow label 0x12345");
    assert_eq!(d[6], 58);
    assert_eq!(d[7], 17);
    assert_eq!(
        Ipv6Addr::from(<[u8; 16]>::try_from(&d[8..24]).unwrap()),
        ip("fe80::ff:fe00:1")
    );
    assert_eq!(
        Ipv6Addr::from(<[u8; 16]>::try_from(&d[24..40]).unwrap()),
        ip("fe80::ff:fe00:2")
    );
    assert_eq!(d[40..], [0x80, 0, 0, 0, 0, 1, 0, 1]);
    assert_eq!(u16::from_be_bytes([d[4], d[5]]), 8);

    let (d, _) = read(V4);
    assert_eq!(
        d,
        udp_packet(ip("2001:db8::1"), ip("2001:db8::2"), 64, 1234, 5683, b"coap")
    );
}

#[test]
fn compresses_as_scapy_does() {
    for (psdu, packet, src, dst) in [
        (
            V1,
            udp_packet(
                ip("fe80::f6ce:3600:0:1"),
                ip("fe80::f6ce:3600:0:2"),
                64,
                5000,
                4242,
                b"hello lowpan",
            ),
            A,
            B,
        ),
        (
            V2,
            udp_packet(
                ip("fe80::1234:5678:9abc:def0"),
                ip("ff02::1"),
                255,
                0xf0b1,
                0xf0b2,
                b"xxx",
            ),
            A,
            Address::Short(0xffff),
        ),
        (
            V4,
            udp_packet(ip("2001:db8::1"), ip("2001:db8::2"), 64, 1234, 5683, b"coap"),
            A,
            B,
        ),
    ] {
        let (_, payload) = read(psdu);
        let mut out = [0; 128];
        let c = compress(&packet, src, dst, &NO_CONTEXTS, &mut out).unwrap();
        assert_eq!(c.consumed, 48);
        let mut mine = out[..c.written].to_vec();
        mine.extend_from_slice(&packet[48..]);
        assert_eq!(mine, payload, "{psdu}");
    }
}

fn round_trip(packet: &[u8], src: Address, dst: Address, contexts: &Contexts) -> (Vec<u8>, usize) {
    let mut out = [0; MAX_COMPRESSED_HEADER];
    let c = compress(packet, src, dst, contexts, &mut out).unwrap();
    let mut payload = out[..c.written].to_vec();
    payload.extend_from_slice(&packet[c.consumed..]);
    let mut lowpan = Lowpan::<1, 1280>::new();
    lowpan.contexts = *contexts;
    let mut got = Vec::new();
    lowpan
        .input(&payload, src, dst, 0, |d| got.extend_from_slice(d))
        .unwrap();
    (got, c.written)
}

const MESH_LOCAL: [u8; 8] = [0xfd, 0xde, 0xad, 0x00, 0xbe, 0xef, 0x00, 0x00];

#[test]
fn context_zero_compresses_mesh_local_addresses_to_nothing() {
    let mut contexts = NO_CONTEXTS;
    contexts[0] = Some(MESH_LOCAL);
    let rloc = |short: u16| {
        let mut o = [0; 16];
        o[..8].copy_from_slice(&MESH_LOCAL);
        o[11] = 0xff;
        o[12] = 0xfe;
        o[14..].copy_from_slice(&short.to_be_bytes());
        Ipv6Addr::from(o)
    };
    let packet = udp_packet(rloc(0x0400), rloc(0x0401), 64, 0xf0b0, 0xf0b1, b"data");
    let (got, written) = round_trip(&packet, Address::Short(0x0400), Address::Short(0x0401), &contexts);
    assert_eq!(got, packet);
    // IPHC's two bytes, and UDP's NHC with its ports in a byte and the checksum: no CID byte, no addresses.
    assert_eq!(written, 2 + 2 + 2);
    // Without the context, the same packet has both prefixes inline and still comes back the same.
    let (got, written) = round_trip(&packet, Address::Short(0x0400), Address::Short(0x0401), &NO_CONTEXTS);
    assert_eq!(got, packet);
    assert_eq!(written, 2 + 32 + 4);
}

#[test]
fn a_context_other_than_zero_needs_its_number_sent() {
    let mut contexts = NO_CONTEXTS;
    contexts[0] = Some([0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0]);
    contexts[5] = Some(MESH_LOCAL);
    let mut src = [0; 16];
    src[..8].copy_from_slice(&MESH_LOCAL);
    src[8..].copy_from_slice(&[0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0]);
    let packet = udp_packet(Ipv6Addr::from(src), ip("2001:db8::f6ce:3600:0:2"), 3, 1000, 2000, b"a");
    let mut out = [0; MAX_COMPRESSED_HEADER];
    let c = compress(&packet, A, B, &contexts, &mut out).unwrap();
    assert_eq!(out[1] & 0x80, 0x80, "CID");
    assert_eq!(out[2], 0x50, "source context 5, destination context 0");
    let (got, _) = round_trip(&packet, A, B, &contexts);
    assert_eq!(got, packet);
    // The receiver without context 5 can't know what the source was, and drops it.
    let mut payload = out[..c.written].to_vec();
    payload.extend_from_slice(&packet[c.consumed..]);
    let mut lowpan = Lowpan::<1, 1280>::new();
    lowpan.contexts[0] = contexts[0];
    let refused = lowpan.input(&payload, A, B, 0, |_| panic!("delivered"));
    assert_eq!(refused, Err(Refused::Header(Error::UnknownContext)));
    // And one with a different context 5 reads a different address, so the checksum fails above.
    lowpan.contexts[5] = Some([0xfd, 0, 0, 0, 0, 0, 0, 1]);
    let mut got = Vec::new();
    lowpan.input(&payload, A, B, 0, |d| got.extend_from_slice(d)).unwrap();
    assert_ne!(got[8..24], packet[8..24]);
}

#[test]
fn a_prefix_that_isnt_a_contexts_is_sent_whole() {
    let mut contexts = NO_CONTEXTS;
    contexts[0] = Some(MESH_LOCAL);
    let packet = udp_packet(
        ip("fdde:ad00:beef:1::1"),
        ip("fdde:ad00:beef:0:f6ce:3600:0:2"),
        64,
        1,
        2,
        b"z",
    );
    let mut out = [0; MAX_COMPRESSED_HEADER];
    compress(&packet, A, B, &contexts, &mut out).unwrap();
    assert_eq!(out[1] & 0x40, 0, "no SAC for a source off the context's prefix");
    assert_eq!(out[1] & 0x30, 0, "and all 128 bits of it");
    assert_eq!(out[1] & 0x04, 0x04, "the destination by context");
    assert_eq!(round_trip(&packet, A, B, &contexts).0, packet);
}

#[test]
fn every_form_comes_back_as_it_went() {
    let mut rng = Rng::new(0x6282);
    let mut contexts = NO_CONTEXTS;
    contexts[0] = Some(MESH_LOCAL);
    contexts[9] = Some([0x20, 0x01, 0x0d, 0xb8, 0, 1, 0, 0]);
    let prefixes = [
        [0xfe, 0x80, 0, 0, 0, 0, 0, 0],
        MESH_LOCAL,
        [0x20, 0x01, 0x0d, 0xb8, 0, 1, 0, 0],
        [0x20, 0x01, 0x0d, 0xb8, 0, 2, 0, 0],
    ];
    let links = [A, B, Address::Short(0x1234), Address::Short(0x0400)];
    for _ in 0..4000 {
        let pick = |rng: &mut Rng, n: usize| (rng.next() as usize) % n;
        let src_link = links[pick(&mut rng, 4)];
        let dst_link = links[pick(&mut rng, 4)];
        let address = |rng: &mut Rng, link: Address| -> Ipv6Addr {
            let mut o = [0; 16];
            o[..8].copy_from_slice(&prefixes[pick(rng, 4)]);
            match pick(rng, 3) {
                0 => o[8..].copy_from_slice(&interface_id(link).unwrap()),
                1 => {
                    o[11] = 0xff;
                    o[12] = 0xfe;
                    o[14] = rng.next() as u8;
                    o[15] = rng.next() as u8;
                }
                _ => o[8..].iter_mut().for_each(|b| *b = rng.next() as u8),
            }
            Ipv6Addr::from(o)
        };
        let src = if pick(&mut rng, 20) == 0 {
            Ipv6Addr::UNSPECIFIED
        } else {
            address(&mut rng, src_link)
        };
        let dst = match pick(&mut rng, 5) {
            0 => ip("ff02::1"),
            1 => Ipv6Addr::from([0xff, 0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 3]),
            2 => Ipv6Addr::from([0xff, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xfc, 0, 0, 0, 1]),
            _ => address(&mut rng, dst_link),
        };
        let data: Vec<u8> = (0..pick(&mut rng, 60)).map(|_| rng.next() as u8).collect();
        let ports = [5683, 0xf0b3, 0xf012, 19788, 0xf0bf];
        let mut packet = udp_packet(
            src,
            dst,
            [1, 64, 255, 7][pick(&mut rng, 4)],
            ports[pick(&mut rng, 5)],
            ports[pick(&mut rng, 5)],
            &data,
        );
        if pick(&mut rng, 3) == 0 {
            // Some other next header, with its traffic class and flow label set.
            packet[6] = 58;
            let tc = rng.next() as u8;
            let flow = rng.next() & [0, 0xfffff][pick(&mut rng, 2)];
            packet[0] = 0x60 | tc >> 4;
            packet[1] = tc << 4 | (flow >> 16) as u8 & 0xf;
            packet[2] = (flow >> 8) as u8;
            packet[3] = flow as u8;
        }
        assert_eq!(
            round_trip(&packet, src_link, dst_link, &contexts).0,
            packet,
            "{src} -> {dst}"
        );
    }
}

#[test]
fn an_elided_udp_checksum_is_worked_out() {
    let packet = udp_packet(
        ip("fe80::f6ce:3600:0:1"),
        ip("fe80::f6ce:3600:0:2"),
        64,
        5000,
        4242,
        b"sum",
    );
    let mut out = [0; MAX_COMPRESSED_HEADER];
    let c = compress(&packet, A, B, &NO_CONTEXTS, &mut out).unwrap();
    // The NHC byte is the third, after IPHC's two: set C and take the checksum out.
    out[2] |= 0x04;
    let mut payload = out[..c.written - 2].to_vec();
    payload.extend_from_slice(&packet[48..]);
    let mut lowpan = Lowpan::<1, 1280>::new();
    let mut got = Vec::new();
    lowpan.input(&payload, A, B, 0, |d| got.extend_from_slice(d)).unwrap();
    assert_eq!(got, packet);
    let src = IpAddr::V6(ip("fe80::f6ce:3600:0:1"));
    let dst = IpAddr::V6(ip("fe80::f6ce:3600:0:2"));
    assert_eq!(checksum::transport(src, dst, 17, &got[40..]), 0);
}

#[test]
fn reserved_and_short_headers_are_refused() {
    let mut out = [0; 64];
    // DAC with DAM 00 is reserved, and so is M with DAC.
    assert_eq!(
        decompress(&[0x7b, 0x34, 17], A, B, &NO_CONTEXTS, &mut out),
        Err(Error::Unsupported)
    );
    assert_eq!(
        decompress(&[0x7b, 0x3c, 17, 0, 0, 0, 0, 0], A, B, &NO_CONTEXTS, &mut out),
        Err(Error::Unsupported)
    );
    // A 64-bit source with only 3 bytes of it.
    assert_eq!(
        decompress(&[0x7b, 0x13, 1, 2, 3], A, B, &NO_CONTEXTS, &mut out),
        Err(Error::Length)
    );
    // NHC for an extension header isn't done.
    assert_eq!(
        decompress(&[0x7f, 0x33, 0xe0, 0], A, B, &NO_CONTEXTS, &mut out),
        Err(Error::Unsupported)
    );
    // A stateless address from a link-layer address that isn't there.
    assert_eq!(
        decompress(&[0x7b, 0x33, 17], Address::None, B, &NO_CONTEXTS, &mut out),
        Err(Error::Unsupported)
    );
    assert_eq!(compress(&[0x45; 60], A, B, &NO_CONTEXTS, &mut out), Err(Error::NotIpv6));
}

fn fragments(packet: &[u8], room: usize, tag: u16) -> Vec<Vec<u8>> {
    let mut header = [0; MAX_COMPRESSED_HEADER];
    let c = compress(packet, A, B, &NO_CONTEXTS, &mut header).unwrap();
    let mut f = Fragmenter::new(&header[..c.written], c.consumed, packet, tag, room).unwrap();
    let mut all = Vec::new();
    let mut out = [0; 127];
    while let Some(length) = f.next(&mut out) {
        assert!(length <= room);
        all.push(out[..length].to_vec());
    }
    all
}

fn big(length: usize) -> Vec<u8> {
    let data: Vec<u8> = (0..length).map(|i| (i * 7 + 3) as u8).collect();
    udp_packet(
        ip("fe80::f6ce:3600:0:1"),
        ip("fe80::f6ce:3600:0:2"),
        64,
        5000,
        4242,
        &data,
    )
}

#[test]
fn fragments_go_back_together_in_any_order() {
    let mut rng = Rng::new(4944);
    for length in [0, 1, 50, 53, 54, 100, 200, 333, 1000, 1232] {
        let packet = big(length);
        for room in [60, 81, 102, 108] {
            let mut pieces = fragments(&packet, room, 9);
            if packet.len() > room + 48 {
                assert!(pieces.len() > 1);
                // Each fragment's offset is in eighths, and all but the last cover a whole number of them.
                for p in &pieces[1..] {
                    let (first, size, tag, _) = header(p).unwrap();
                    assert!(!first);
                    assert_eq!((size, tag), (packet.len(), 9));
                }
            }
            for _ in 0..3 {
                let n = pieces.len();
                for i in 0..n {
                    pieces.swap(i, (rng.next() as usize) % n);
                }
                let mut r = Reassembler::<2, 1280>::new();
                let mut got = Vec::new();
                for p in &pieces {
                    if header(p).is_some() {
                        r.input(p, A, B, &NO_CONTEXTS, 0, 5000, |d| got.extend_from_slice(d))
                            .unwrap();
                    } else {
                        let mut l = Lowpan::<1, 1280>::new();
                        l.input(p, A, B, 0, |d| got.extend_from_slice(d)).unwrap();
                    }
                }
                assert_eq!(got, packet, "length {length} room {room}");
                assert_eq!(r.in_progress(), 0);
            }
        }
    }
}

#[test]
fn a_fragment_past_its_datagrams_end_drops_the_datagram() {
    let packet = big(300);
    let pieces = fragments(&packet, 100, 1);
    let mut r = Reassembler::<1, 1280>::new();
    r.input(&pieces[0], A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()).unwrap();
    // The last fragment, moved one eighth further on, runs past the size.
    let mut late = pieces.last().unwrap().clone();
    late[4] += 1;
    assert_eq!(
        r.input(&late, A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()),
        Err(Refused::OutOfBounds)
    );
    assert_eq!(r.in_progress(), 0);
    // A middle one, a whole number of eighths, put where it ends past the size.
    r.input(&pieces[0], A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()).unwrap();
    let mut beyond = pieces[1].clone();
    let eighths = (beyond.len() - FRAGN_HEADER) / 8;
    beyond[4] = (packet.len() / 8 - eighths + 1) as u8;
    assert_eq!(
        r.input(&beyond, A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()),
        Err(Refused::OutOfBounds)
    );
    assert_eq!(r.in_progress(), 0);
    // A middle one that isn't a whole number of eighths.
    r.input(&pieces[0], A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()).unwrap();
    let mut odd = pieces[1].clone();
    odd.pop();
    assert_eq!(
        r.input(&odd, A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()),
        Err(Refused::OutOfBounds)
    );
    // A size the slot hasn't room for is never started.
    let mut huge = pieces[1].clone();
    huge[0] = DISPATCH_FRAGN | 0x07;
    huge[1] = 0xff;
    let mut small = Reassembler::<1, 256>::new();
    assert_eq!(
        small.input(&huge, A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()),
        Err(Refused::TooBig)
    );
    assert_eq!(small.in_progress(), 0);
    // A first fragment whose header and data say more than the size.
    let mut short = pieces[0].clone();
    short[1] = 60;
    short[0] &= 0xf8;
    assert_eq!(
        r.input(&short, A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()),
        Err(Refused::OutOfBounds)
    );
}

#[test]
fn overlapping_fragments_drop_the_datagram() {
    let packet = big(400);
    let pieces = fragments(&packet, 100, 2);
    let mut r = Reassembler::<1, 1280>::new();
    r.input(&pieces[1], A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()).unwrap();
    // The same eighths again, from a fragment one eighth earlier.
    let mut earlier = pieces[2].clone();
    earlier[4] -= 1;
    assert_eq!(
        r.input(&earlier, A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()),
        Err(Refused::Overlap)
    );
    assert_eq!(r.in_progress(), 0);
    // So what came before is gone: the rest alone never finishes it.
    for p in &pieces[2..] {
        r.input(p, A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()).unwrap();
    }
    r.input(&pieces[0], A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()).unwrap();
}

#[test]
fn another_size_under_the_same_tag_starts_again_and_time_runs_out() {
    let one = big(300);
    let two = big(260);
    let p1 = fragments(&one, 100, 5);
    let p2 = fragments(&two, 100, 5);
    let mut r = Reassembler::<1, 1280>::new();
    for p in &p1[..p1.len() - 1] {
        r.input(p, A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()).unwrap();
    }
    let mut got = Vec::new();
    for p in &p2 {
        r.input(p, A, B, &NO_CONTEXTS, 0, 5000, |d| got.extend_from_slice(d))
            .unwrap();
    }
    assert_eq!(got, two);
    // The first datagram's last fragment alone is nothing now.
    r.input(p1.last().unwrap(), A, B, &NO_CONTEXTS, 0, 5000, |_| panic!())
        .unwrap();
    assert_eq!(r.in_progress(), 1);
    r.expire(4999);
    assert_eq!(r.in_progress(), 1);
    r.expire(5000);
    assert_eq!(r.in_progress(), 0);
    // Two senders with the same tag are two datagrams, and with one slot the second waits.
    r.input(&p1[0], A, B, &NO_CONTEXTS, 0, 5000, |_| panic!()).unwrap();
    assert_eq!(
        r.input(&p1[0], B, A, &NO_CONTEXTS, 0, 5000, |_| panic!()),
        Err(Refused::NoSlot)
    );
}

#[test]
fn next_hops_come_from_interface_identifiers_unless_heard_otherwise() {
    assert_eq!(next_hop(ip("ff02::1"), |_| None), Address::Short(0xffff));
    assert_eq!(next_hop(ip("fe80::f6ce:3600:0:2"), |_| None), B);
    assert_eq!(
        next_hop(ip("fdde:ad00:beef:0:0:ff:fe00:401"), |_| None),
        Address::Short(0x0401)
    );
    let mut n = Neighbours::<2>::new();
    let eid = ip("fdde:ad00:beef:0:1234:5678:9abc:def0");
    n.heard(eid, Address::Short(0x0401));
    n.heard(ip("fe80::f6ce:3600:0:2"), B);
    assert_eq!(
        n.get(ip("fe80::f6ce:3600:0:2")),
        None,
        "nothing to remember when the address says it"
    );
    assert_eq!(next_hop(eid, |a| n.get(a)), Address::Short(0x0401));
}
