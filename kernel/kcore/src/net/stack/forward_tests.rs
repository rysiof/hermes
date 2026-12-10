//! A router between two links, with hosts on each written by hand: forwarding, routes and the NAT.

use super::*;
use std::collections::VecDeque;
use std::vec;
use std::vec::Vec;

struct Router;

impl Features for Router {
    const IPV4: bool = true;
    const IPV6: bool = true;
    const UDP: bool = true;
    const TCP: bool = true;
    const LOOPBACK: bool = true;
    const DHCPV4: bool = false;
    const IPV4_FRAGMENT: bool = true;
    const IPV6_FRAGMENT: bool = true;
    const IPV6_DAD: bool = true;
    const IGMP: bool = false;
    const IGMPV3: bool = false;
    const IGMP_ROBUSTNESS: u8 = 2;
    const MLD: bool = false;
    const MLD_V1_COMPAT: bool = false;
    const MLD_ROBUSTNESS: u8 = 2;
    const DHCPV6: bool = false;
    const IPV4_ROUTE: bool = true;
    const IPV6_ROUTE: bool = true;
    const IPV4_FORWARDING: bool = true;
    const IPV6_FORWARDING: bool = true;
    const IPV4_NAT: bool = true;
    const VLAN: bool = true;
    const BRIDGE: bool = true;
    const BRIDGE_AGEING_MS: u64 = 300_000;
    const PACKET: bool = true;
    const CAPTURE: bool = true;
    const IPV4_PMTU: bool = true;
    const IPV6_PMTU: bool = true;
}

type Net = Stack<Router, 4, 4, 2048, 2048, 4, 4096, 8, 2, 4096, 4096, 4, 4, 4, 8, 3, 6>;

const R0: [u8; 6] = [0x02, 0, 0, 0, 1, 0];
const R1: [u8; 6] = [0x02, 0, 0, 0, 1, 1];
const A: [u8; 6] = [0x02, 0, 0, 0, 0, 0xa];
const B: [u8; 6] = [0x02, 0, 0, 0, 0, 0xb];
const GW: [u8; 6] = [0x02, 0, 0, 0, 0, 0xc];
const IP_R0: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const IP_R1: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 2);
const IP_A: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const IP_B: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 1);
const IP_GW: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 9);
const FAR: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 5);
const V6_R0: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 2);
const V6_R1: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 2);
const V6_A: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 1, 0, 0, 0, 0, 1);
const V6_B: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 1);

#[derive(Default)]
struct Wire {
    incoming: VecDeque<Vec<u8>>,
    sent: Vec<Vec<u8>>,
}

impl Link for Wire {
    fn send(&mut self, frame: &[u8]) -> Result<(), LinkError> {
        assert!(frame.len() <= MAX_FRAME);
        self.sent.push(frame.to_vec());
        Ok(())
    }

    fn receive(&mut self, buffer: &mut [u8]) -> Result<Option<usize>, LinkError> {
        Ok(self.incoming.pop_front().map(|frame| {
            buffer[..frame.len()].copy_from_slice(&frame);
            frame.len()
        }))
    }
}

struct Rig {
    net: std::boxed::Box<Net>,
    wires: [Wire; 2],
    rx: Vec<u8>,
    tx: Vec<u8>,
    reassembly: Vec<u8>,
    now: u64,
}

impl Rig {
    fn new() -> Self {
        let mut net = std::boxed::Box::new(Net::new());
        net.set_secret([1, 2]);
        assert_eq!(net.add_interface(R0, 0), Some(0));
        assert_eq!(net.add_interface(R1, 0), Some(1));
        for (index, address) in [(0, IP_R0), (1, IP_R1)] {
            let config = Ipv4Config {
                address,
                prefix: 24,
                gateway: None,
                dns: None,
            };
            net.set_ipv4(index, Some(config)).unwrap();
        }
        net.add_ipv6(0, V6_R0, 64, 0).unwrap();
        net.add_ipv6(1, V6_R1, 64, 0).unwrap();
        let mut rig = Self {
            net,
            wires: [Wire::default(), Wire::default()],
            rx: vec![0; MAX_FRAME],
            tx: vec![0; Net::TX_BUFFER],
            reassembly: vec![0; 4096],
            now: 0,
        };
        rig.poll();
        rig.now = 2 * DAD_WAIT_MS;
        rig.poll();
        assert!(rig.net.has_ipv6(1, V6_R1));
        rig.take(0);
        rig.take(1);
        rig
    }

    fn poll(&mut self) {
        let mut buffers = Buffers {
            rx: &mut self.rx,
            tx: &mut self.tx,
            reassembly: &mut self.reassembly,
        };
        let [zero, one] = &mut self.wires;
        let mut links: [Option<&mut dyn Link>; 4] = [Some(zero), Some(one), None, None];
        self.net.poll(self.now, &mut links, &mut buffers, 16);
    }

    fn give(&mut self, wire: usize, frame: Vec<u8>) {
        self.wires[wire].incoming.push_back(frame);
        self.poll();
    }

    /// What's been sent on a wire, without IPv6's own chatter to routers and neighbours.
    fn take(&mut self, wire: usize) -> Vec<Vec<u8>> {
        let mut sent = core::mem::take(&mut self.wires[wire].sent);
        sent.retain(|frame| {
            let ethernet = Ethernet::parse(frame).unwrap();
            let (ethertype, payload) = match VlanTag::parse(ethernet.payload) {
                Some(tag) if ethernet.ethertype == ETHERTYPE_VLAN => (tag.ethertype, tag.payload),
                _ => (ethernet.ethertype, ethernet.payload),
            };
            if ethertype != ETHERTYPE_IPV6 {
                return true;
            }
            let ip = Ipv6::parse(payload).unwrap();
            !(ip.next_header == PROTO_ICMPV6 && matches!(ip.payload[0], NDP_RS | NDP_NS | NDP_NA))
        });
        sent
    }

    /// The router learns where each host is, as it would from their asking.
    fn neighbours(&mut self) {
        for (wire, mac, ip, router) in [(0, A, IP_A, IP_R0), (1, B, IP_B, IP_R1), (1, GW, IP_GW, IP_R1)] {
            let mut payload = [0; ARP_PACKET];
            Arp {
                operation: ARP_REQUEST,
                sender_mac: mac,
                sender_ip: ip,
                target_mac: [0; 6],
                target_ip: router,
            }
            .write(&mut payload);
            self.give(wire, eth(BROADCAST_MAC, mac, ETHERTYPE_ARP, &payload));
        }
        for (wire, mac, ip, router) in [(0, A, V6_A, V6_R0), (1, B, V6_B, V6_R1)] {
            let mut option = [NDP_OPT_SOURCE_MAC, 1, 0, 0, 0, 0, 0, 0];
            option[2..].copy_from_slice(&mac);
            let mut body = router.octets().to_vec();
            body.extend_from_slice(&option);
            let ns = icmp6(ip, router, NDP_NS, [0; 4], &body, NDP_HOP_LIMIT);
            self.give(wire, eth(if wire == 0 { R0 } else { R1 }, mac, ETHERTYPE_IPV6, &ns));
        }
        self.take(0);
        self.take(1);
    }
}

fn eth(dst: [u8; 6], src: [u8; 6], ethertype: u16, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![0; ETHERNET_HEADER];
    write_ethernet(&mut frame, dst, src, ethertype);
    frame.extend_from_slice(payload);
    frame
}

fn udp_v4(src: (Ipv4Addr, u16), dst: (Ipv4Addr, u16), ttl: u8, dont_fragment: bool, data: &[u8]) -> Vec<u8> {
    let mut packet = vec![0; IPV4_HEADER + UDP_HEADER + data.len()];
    packet[IPV4_HEADER + UDP_HEADER..].copy_from_slice(data);
    write_udp(
        &mut packet[IPV4_HEADER..],
        IpAddr::V4(src.0),
        IpAddr::V4(dst.0),
        src.1,
        dst.1,
    );
    write_ipv4(
        &mut packet,
        &Ipv4Write {
            src: src.0,
            dst: dst.0,
            protocol: PROTO_UDP,
            ttl,
            id: 7,
            dont_fragment,
            more_fragments: false,
            fragment_offset: 0,
            payload_len: UDP_HEADER + data.len(),
        },
    );
    packet
}

fn udp_v6(src: (Ipv6Addr, u16), dst: (Ipv6Addr, u16), hop: u8, data: &[u8]) -> Vec<u8> {
    let mut packet = vec![0; IPV6_HEADER + UDP_HEADER + data.len()];
    packet[IPV6_HEADER + UDP_HEADER..].copy_from_slice(data);
    write_udp(
        &mut packet[IPV6_HEADER..],
        IpAddr::V6(src.0),
        IpAddr::V6(dst.0),
        src.1,
        dst.1,
    );
    write_ipv6(&mut packet, src.0, dst.0, PROTO_UDP, hop, UDP_HEADER + data.len());
    packet
}

fn icmp6(src: Ipv6Addr, dst: Ipv6Addr, kind: u8, rest: [u8; 4], body: &[u8], hop: u8) -> Vec<u8> {
    let mut icmp = vec![0; ICMP_HEADER];
    icmp.extend_from_slice(body);
    write_icmp(&mut icmp, kind, 0, rest, Some((src, dst)));
    let mut packet = vec![0; IPV6_HEADER];
    packet.extend_from_slice(&icmp);
    write_ipv6(&mut packet, src, dst, PROTO_ICMPV6, hop, icmp.len());
    packet
}

fn one(frames: Vec<Vec<u8>>) -> Vec<u8> {
    assert_eq!(frames.len(), 1, "{frames:02x?}");
    frames.into_iter().next().unwrap()
}

/// A UDP datagram in a frame: its Ethernet destination and source, who it's from and to, its TTL and its data.
type Datagram = ([u8; 6], [u8; 6], (Ipv4Addr, u16), (Ipv4Addr, u16), u8, Vec<u8>);

/// The UDP datagram in an IPv4 frame, with every checksum checked.
fn read_udp_v4(frame: &[u8]) -> Datagram {
    let ethernet = Ethernet::parse(frame).unwrap();
    assert_eq!(ethernet.ethertype, ETHERTYPE_IPV4);
    let ip = Ipv4::parse(ethernet.payload).expect("a header that checks");
    let udp = Udp::parse(ip.payload, IpAddr::V4(ip.src), IpAddr::V4(ip.dst)).expect("UDP that checks");
    (
        ethernet.dst,
        ethernet.src,
        (ip.src, udp.src_port),
        (ip.dst, udp.dst_port),
        ip.ttl,
        udp.payload.to_vec(),
    )
}

/// The ICMP message in an IPv4 frame: who from, who to, its type, code, rest and what it quotes.
fn read_icmp_v4(frame: &[u8]) -> (Ipv4Addr, Ipv4Addr, u8, u8, [u8; 4], Vec<u8>) {
    let ethernet = Ethernet::parse(frame).unwrap();
    let ip = Ipv4::parse(ethernet.payload).unwrap();
    assert_eq!(ip.protocol, PROTO_ICMP);
    let icmp = Icmp::parse_v4(ip.payload).expect("ICMP that checks");
    (ip.src, ip.dst, icmp.kind, icmp.code, icmp.rest, icmp.payload.to_vec())
}

fn read_icmp_v6(frame: &[u8]) -> (Ipv6Addr, Ipv6Addr, u8, [u8; 4], Vec<u8>) {
    let ethernet = Ethernet::parse(frame).unwrap();
    let ip = Ipv6::parse(ethernet.payload).unwrap();
    assert_eq!(ip.next_header, PROTO_ICMPV6);
    let icmp = Icmp::parse_v6(ip.payload, ip.src, ip.dst).expect("ICMPv6 that checks");
    (ip.src, ip.dst, icmp.kind, icmp.rest, icmp.payload.to_vec())
}

#[test]
fn ipv4_is_forwarded_with_one_less_ttl_to_the_next_hops_address() {
    let mut rig = Rig::new();
    rig.neighbours();
    rig.give(
        0,
        eth(
            R0,
            A,
            ETHERTYPE_IPV4,
            &udp_v4((IP_A, 1000), (IP_B, 2000), 64, false, b"across"),
        ),
    );
    let (dst, src, from, to, ttl, data) = read_udp_v4(&one(rig.take(1)));
    assert_eq!((dst, src, from, to, ttl), (B, R1, (IP_A, 1000), (IP_B, 2000), 63));
    assert_eq!(data, b"across");
    assert!(rig.take(0).is_empty());
    // And back, the other way.
    rig.give(
        1,
        eth(
            R1,
            B,
            ETHERTYPE_IPV4,
            &udp_v4((IP_B, 2000), (IP_A, 1000), 5, false, b"back"),
        ),
    );
    let (dst, src, _, to, ttl, _) = read_udp_v4(&one(rig.take(0)));
    assert_eq!((dst, src, to, ttl), (A, R0, (IP_A, 1000), 4));
    assert_eq!(rig.net.stats().forwarded, 2);
}

#[test]
fn a_ttl_that_runs_out_gets_time_exceeded_from_the_router_quoting_the_packet() {
    let mut rig = Rig::new();
    rig.neighbours();
    let packet = udp_v4((IP_A, 1000), (IP_B, 2000), 1, false, b"too far");
    rig.give(0, eth(R0, A, ETHERTYPE_IPV4, &packet));
    assert!(rig.take(1).is_empty());
    let (from, to, kind, code, _, quoted) = read_icmp_v4(&one(rig.take(0)));
    assert_eq!((from, to, kind, code), (IP_R0, IP_A, 11, 0));
    assert_eq!(quoted, packet[..IPV4_HEADER + 8]);
    assert_eq!(rig.net.stats().ttl_exceeded, 1);
    // Not about an ICMP error, though.
    let mut error = vec![0; ICMP_HEADER + 28];
    write_icmp(&mut error, 3, 3, [0; 4], None);
    let mut packet = vec![0; IPV4_HEADER];
    packet.extend_from_slice(&error);
    write_ipv4(
        &mut packet,
        &Ipv4Write {
            src: IP_A,
            dst: IP_B,
            protocol: PROTO_ICMP,
            ttl: 1,
            id: 1,
            dont_fragment: false,
            more_fragments: false,
            fragment_offset: 0,
            payload_len: error.len(),
        },
    );
    rig.give(0, eth(R0, A, ETHERTYPE_IPV4, &packet));
    assert!(rig.take(0).is_empty());
    assert!(rig.take(1).is_empty());
}

#[test]
fn only_what_is_sent_to_the_routers_own_ethernet_address_is_forwarded() {
    let mut rig = Rig::new();
    rig.neighbours();
    let packet = udp_v4((IP_A, 1000), (IP_B, 2000), 64, false, b"x");
    rig.give(0, eth(BROADCAST_MAC, A, ETHERTYPE_IPV4, &packet));
    rig.give(0, eth([0x02, 9, 9, 9, 9, 9], A, ETHERTYPE_IPV4, &packet));
    assert!(rig.take(1).is_empty());
    assert_eq!(rig.net.stats().forwarded, 0);
}

#[test]
fn nothing_from_nowhere_or_for_one_link_or_to_a_broadcast_is_forwarded() {
    let mut rig = Rig::new();
    rig.neighbours();
    for (src, dst) in [
        (Ipv4Addr::UNSPECIFIED, IP_B),
        (Ipv4Addr::new(169, 254, 1, 1), IP_B),
        (IP_A, Ipv4Addr::new(169, 254, 1, 1)),
        (IP_A, Ipv4Addr::new(198, 51, 100, 255)),
    ] {
        rig.give(
            0,
            eth(R0, A, ETHERTYPE_IPV4, &udp_v4((src, 1), (dst, 2), 64, false, b"x")),
        );
    }
    assert!(rig.take(1).is_empty());
    assert_eq!(rig.net.stats().forwarded, 0);
}

#[test]
fn an_unknown_neighbour_is_asked_for_and_whats_after_goes() {
    let mut rig = Rig::new();
    let packet = udp_v4((IP_A, 1000), (IP_B, 2000), 64, false, b"x");
    rig.give(0, eth(R0, A, ETHERTYPE_IPV4, &packet));
    let asked = one(rig.take(1));
    let arp = Arp::parse(Ethernet::parse(&asked).unwrap().payload).unwrap();
    assert_eq!(
        (arp.operation, arp.sender_ip, arp.target_ip),
        (ARP_REQUEST, IP_R1, IP_B)
    );
    let mut payload = [0; ARP_PACKET];
    Arp {
        operation: ARP_REPLY,
        sender_mac: B,
        sender_ip: IP_B,
        target_mac: R1,
        target_ip: IP_R1,
    }
    .write(&mut payload);
    rig.give(1, eth(R1, B, ETHERTYPE_ARP, &payload));
    rig.give(0, eth(R0, A, ETHERTYPE_IPV4, &packet));
    assert_eq!(read_udp_v4(&one(rig.take(1))).0, B);
}

#[test]
fn no_route_is_net_unreachable_and_a_route_goes_through_its_gateway() {
    let mut rig = Rig::new();
    rig.neighbours();
    rig.give(
        0,
        eth(R0, A, ETHERTYPE_IPV4, &udp_v4((IP_A, 1), (FAR, 2), 64, false, b"x")),
    );
    let (from, to, kind, code, _, _) = read_icmp_v4(&one(rig.take(0)));
    assert_eq!((from, to, kind, code), (IP_R0, IP_A, 3, 0));
    rig.net
        .add_route(
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 0)),
            24,
            1,
            Some(IpAddr::V4(IP_GW)),
        )
        .unwrap();
    rig.give(
        0,
        eth(R0, A, ETHERTYPE_IPV4, &udp_v4((IP_A, 1), (FAR, 2), 64, false, b"x")),
    );
    let (dst, _, _, to, _, _) = read_udp_v4(&one(rig.take(1)));
    assert_eq!((dst, to.0), (GW, FAR));
    // The router's own datagrams go by the route too.
    let socket = rig.net.udp_open().unwrap();
    rig.net
        .udp_send(socket, Some(SocketAddr::new(IpAddr::V4(FAR), 9)), b"mine")
        .unwrap();
    rig.poll();
    let (dst, _, from, _, _, _) = read_udp_v4(&one(rig.take(1)));
    assert_eq!((dst, from.0), (GW, IP_R1));
    assert!(rig.net.remove_route(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 0)), 24));
}

#[test]
fn too_big_for_the_way_out_says_how_big_it_can_be_if_it_mustnt_be_cut() {
    let mut rig = Rig::new();
    rig.neighbours();
    rig.net.set_mtu(1, 1280).unwrap();
    let big = vec![0x5a; 1400];
    rig.give(
        0,
        eth(R0, A, ETHERTYPE_IPV4, &udp_v4((IP_A, 1), (IP_B, 2), 64, true, &big)),
    );
    assert!(rig.take(1).is_empty());
    let (from, to, kind, code, rest, _) = read_icmp_v4(&one(rig.take(0)));
    assert_eq!((from, to, kind, code, rest), (IP_R0, IP_A, 3, 4, [0, 0, 0x05, 0x00]));
    // Without DF it's lost quietly: what's forwarded isn't cut up here.
    rig.give(
        0,
        eth(R0, A, ETHERTYPE_IPV4, &udp_v4((IP_A, 1), (IP_B, 2), 64, false, &big)),
    );
    assert!(rig.take(0).is_empty());
    assert!(rig.take(1).is_empty());
    // And what fits goes.
    rig.give(
        0,
        eth(
            R0,
            A,
            ETHERTYPE_IPV4,
            &udp_v4((IP_A, 1), (IP_B, 2), 64, true, &big[..1200]),
        ),
    );
    assert_eq!(rig.take(1).len(), 1);
    assert_eq!(rig.net.set_mtu(1, 1279), Err(SocketError::Unsupported));
    assert_eq!(rig.net.set_mtu(1, 1501), Err(SocketError::Unsupported));
}

#[test]
fn the_routers_own_addresses_on_either_side_are_its_own() {
    let mut rig = Rig::new();
    rig.neighbours();
    let socket = rig.net.udp_open().unwrap();
    rig.net.udp_bind(socket, SocketAddr::new(IpAddr::V4(IP_R1), 7)).unwrap();
    rig.give(
        0,
        eth(
            R0,
            A,
            ETHERTYPE_IPV4,
            &udp_v4((IP_A, 1), (IP_R1, 7), 64, false, b"mine"),
        ),
    );
    let mut out = [0; 8];
    assert_eq!(rig.net.udp_recv(socket, &mut out).map(|(n, _)| n), Ok(4));
    assert!(rig.take(1).is_empty());
}

#[test]
fn ipv6_is_forwarded_with_one_less_hop_and_its_errors_are_icmpv6s() {
    let mut rig = Rig::new();
    rig.neighbours();
    rig.give(
        0,
        eth(R0, A, ETHERTYPE_IPV6, &udp_v6((V6_A, 1000), (V6_B, 2000), 64, b"over")),
    );
    let frame = one(rig.take(1));
    let ethernet = Ethernet::parse(&frame).unwrap();
    assert_eq!((ethernet.dst, ethernet.src), (B, R1));
    let ip = Ipv6::parse(ethernet.payload).unwrap();
    assert_eq!((ip.src, ip.dst, ip.hop_limit), (V6_A, V6_B, 63));
    Udp::parse(ip.payload, IpAddr::V6(V6_A), IpAddr::V6(V6_B)).expect("UDP that checks");

    // Hop limit 1: time exceeded, from the router's address on the way in.
    let packet = udp_v6((V6_A, 1000), (V6_B, 2000), 1, b"too far");
    rig.give(0, eth(R0, A, ETHERTYPE_IPV6, &packet));
    assert!(rig.take(1).is_empty());
    let (from, to, kind, _, quoted) = read_icmp_v6(&one(rig.take(0)));
    assert_eq!((from, to, kind), (V6_R0, V6_A, 3));
    assert_eq!(quoted, packet);

    // Too big: how big it can be. Routers never cut IPv6 up.
    rig.net.set_mtu(1, 1280).unwrap();
    rig.give(
        0,
        eth(R0, A, ETHERTYPE_IPV6, &udp_v6((V6_A, 1), (V6_B, 2), 64, &[1; 1300])),
    );
    assert!(rig.take(1).is_empty());
    let (_, to, kind, rest, _) = read_icmp_v6(&one(rig.take(0)));
    assert_eq!((to, kind, rest), (V6_A, 2, 1280u32.to_be_bytes()));

    // Nowhere to go: no route.
    let far = Ipv6Addr::new(0x2001, 0xdb8, 9, 0, 0, 0, 0, 1);
    rig.give(0, eth(R0, A, ETHERTYPE_IPV6, &udp_v6((V6_A, 1), (far, 2), 64, b"x")));
    let (_, _, kind, _, _) = read_icmp_v6(&one(rig.take(0)));
    assert_eq!(kind, 1);

    // Link-local addresses never leave their link, and errors are never about errors.
    let link_local = ipv6_link_local(A);
    rig.give(
        0,
        eth(R0, A, ETHERTYPE_IPV6, &udp_v6((link_local, 1), (V6_B, 2), 64, b"x")),
    );
    // To someone's link-local address that isn't the router's: not even looked for.
    rig.take(0);
    rig.give(
        0,
        eth(
            R0,
            A,
            ETHERTYPE_IPV6,
            &udp_v6((V6_A, 1), (ipv6_link_local(B), 2), 64, b"x"),
        ),
    );
    for wire in 0..2 {
        assert!(rig.wires[wire].sent.is_empty(), "{:02x?}", rig.wires[wire].sent);
    }
    let error = icmp6(V6_A, V6_B, 1, [0; 4], &[0; 48], 1);
    rig.give(0, eth(R0, A, ETHERTYPE_IPV6, &error));
    assert!(rig.take(1).is_empty());
    assert!(rig.take(0).is_empty());
    assert_eq!(rig.net.stats().forwarded, 1);
}

#[test]
fn an_ipv6_route_goes_through_its_gateway() {
    let mut rig = Rig::new();
    rig.neighbours();
    let far = Ipv6Addr::new(0x2001, 0xdb8, 9, 0, 0, 0, 0, 1);
    rig.net
        .add_route(
            IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 9, 0, 0, 0, 0, 0)),
            48,
            1,
            Some(IpAddr::V6(V6_B)),
        )
        .unwrap();
    rig.give(0, eth(R0, A, ETHERTYPE_IPV6, &udp_v6((V6_A, 1), (far, 2), 64, b"x")));
    let frame = one(rig.take(1));
    let ethernet = Ethernet::parse(&frame).unwrap();
    assert_eq!(ethernet.dst, B);
    assert_eq!(Ipv6::parse(ethernet.payload).unwrap().dst, far);
}

#[test]
fn masquerading_sends_from_the_routers_address_and_lets_only_answers_back() {
    let mut rig = Rig::new();
    rig.neighbours();
    rig.net.set_masquerade(1, true).unwrap();
    rig.give(
        0,
        eth(
            R0,
            A,
            ETHERTYPE_IPV4,
            &udp_v4((IP_A, 40000), (IP_B, 53), 64, false, b"question"),
        ),
    );
    let (_, _, from, to, ttl, data) = read_udp_v4(&one(rig.take(1)));
    assert_eq!((from, to, ttl), ((IP_R1, 40000), (IP_B, 53), 63));
    assert_eq!(data, b"question");
    assert_eq!(rig.net.nat_flows(rig.now), 1);

    rig.give(
        1,
        eth(
            R1,
            B,
            ETHERTYPE_IPV4,
            &udp_v4((IP_B, 53), (IP_R1, 40000), 64, false, b"answer"),
        ),
    );
    let (dst, _, from, to, ttl, data) = read_udp_v4(&one(rig.take(0)));
    assert_eq!((dst, from, to, ttl), (A, (IP_B, 53), (IP_A, 40000), 63));
    assert_eq!(data, b"answer");

    // From anyone else it's the router's own, and no socket of its own has that port.
    rig.give(
        1,
        eth(
            R1,
            B,
            ETHERTYPE_IPV4,
            &udp_v4((IP_B, 54), (IP_R1, 40000), 64, false, b"stranger"),
        ),
    );
    assert!(rig.take(0).is_empty());
    let (from, to, kind, code, _, _) = read_icmp_v4(&one(rig.take(1)));
    assert_eq!((from, to, kind, code), (IP_R1, IP_B, 3, 3));

    // A port a socket of the router's has isn't given to a flow.
    let socket = rig.net.udp_open().unwrap();
    rig.net
        .udp_bind(socket, SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 41000))
        .unwrap();
    rig.give(
        0,
        eth(
            R0,
            A,
            ETHERTYPE_IPV4,
            &udp_v4((IP_A, 41000), (IP_B, 53), 64, false, b"q"),
        ),
    );
    let (_, _, from, _, _, _) = read_udp_v4(&one(rig.take(1)));
    assert_eq!(from, (IP_R1, 41001));

    // And nothing's let in that isn't an answer, even sent straight to an inside address.
    rig.give(
        1,
        eth(R1, B, ETHERTYPE_IPV4, &udp_v4((IP_B, 7), (IP_A, 8), 64, false, b"in")),
    );
    assert!(rig.take(0).is_empty());
}

#[test]
fn a_ping_through_the_nat_comes_back_by_its_identifier() {
    let mut rig = Rig::new();
    rig.neighbours();
    rig.net.set_masquerade(1, true).unwrap();
    let echo = |kind, src, dst| {
        let mut icmp = vec![0; ICMP_HEADER + 4];
        icmp[ICMP_HEADER..].copy_from_slice(b"ping");
        write_icmp(&mut icmp, kind, 0, [0xbe, 0xef, 0, 1], None);
        let mut packet = vec![0; IPV4_HEADER];
        packet.extend_from_slice(&icmp);
        write_ipv4(
            &mut packet,
            &Ipv4Write {
                src,
                dst,
                protocol: PROTO_ICMP,
                ttl: 64,
                id: 3,
                dont_fragment: false,
                more_fragments: false,
                fragment_offset: 0,
                payload_len: icmp.len(),
            },
        );
        packet
    };
    rig.give(0, eth(R0, A, ETHERTYPE_IPV4, &echo(8, IP_A, IP_B)));
    let (from, to, kind, _, rest, _) = read_icmp_v4(&one(rig.take(1)));
    assert_eq!((from, to, kind, rest), (IP_R1, IP_B, 8, [0xbe, 0xef, 0, 1]));
    rig.give(1, eth(R1, B, ETHERTYPE_IPV4, &echo(0, IP_B, IP_R1)));
    let (from, to, kind, _, _, payload) = read_icmp_v4(&one(rig.take(0)));
    assert_eq!((from, to, kind), (IP_B, IP_A, 0));
    assert_eq!(payload, b"ping");
}

// VLANs.

fn tagged(dst: [u8; 6], src: [u8; 6], vid: u16, ethertype: u16, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![0; ETHERNET_HEADER + VLAN_TAG];
    write_tagged_ethernet(&mut frame, dst, src, vid, ethertype);
    frame.extend_from_slice(payload);
    frame
}

fn arp_request(from_mac: [u8; 6], from: Ipv4Addr, about: Ipv4Addr) -> [u8; ARP_PACKET] {
    let mut payload = [0; ARP_PACKET];
    Arp {
        operation: ARP_REQUEST,
        sender_mac: from_mac,
        sender_ip: from,
        target_mac: [0; 6],
        target_ip: about,
    }
    .write(&mut payload);
    payload
}

/// A frame's tag, if it has one, and the ARP reply in it.
fn arp_reply_of(frame: &[u8]) -> (Option<u16>, Arp) {
    let ethernet = Ethernet::parse(frame).unwrap();
    let (vid, payload) = if ethernet.ethertype == ETHERTYPE_VLAN {
        let tag = VlanTag::parse(ethernet.payload).unwrap();
        assert_eq!(tag.ethertype, ETHERTYPE_ARP);
        (Some(tag.vid), tag.payload)
    } else {
        assert_eq!(ethernet.ethertype, ETHERTYPE_ARP);
        (None, ethernet.payload)
    };
    let arp = Arp::parse(payload).unwrap();
    assert_eq!(arp.operation, ARP_REPLY);
    (vid, arp)
}

const VLAN_IP: Ipv4Addr = Ipv4Addr::new(10, 10, 0, 2);
const VLAN_PEER: Ipv4Addr = Ipv4Addr::new(10, 10, 0, 1);

fn with_vlan() -> (Rig, usize) {
    let mut rig = Rig::new();
    let vlan = rig.net.add_vlan(0, 10, rig.now).unwrap();
    assert_eq!(vlan, 2);
    let config = Ipv4Config {
        address: VLAN_IP,
        prefix: 24,
        gateway: None,
        dns: None,
    };
    rig.net.set_ipv4(vlan, Some(config)).unwrap();
    rig.take(0);
    (rig, vlan)
}

#[test]
fn a_vlans_frames_are_its_interfaces_and_its_answers_are_tagged() {
    let (mut rig, vlan) = with_vlan();
    assert_eq!(rig.net.vlan(vlan), Some(10));
    assert_eq!(rig.net.mac(vlan), Some(R0));
    rig.give(
        0,
        tagged(BROADCAST_MAC, A, 10, ETHERTYPE_ARP, &arp_request(A, VLAN_PEER, VLAN_IP)),
    );
    let (vid, arp) = arp_reply_of(&one(rig.take(0)));
    assert_eq!((vid, arp.sender_ip, arp.sender_mac), (Some(10), VLAN_IP, R0));
    assert_eq!(rig.net.neighbour_v4(vlan, VLAN_PEER), Some(A));
    assert_eq!(rig.net.neighbour_v4(0, VLAN_PEER), None);

    // A datagram on the VLAN gets to a socket, and an answer goes back tagged, the frame no shorter than 64.
    let socket = rig.net.udp_open().unwrap();
    rig.net
        .udp_bind(socket, SocketAddr::new(IpAddr::V4(VLAN_IP), 9))
        .unwrap();
    rig.give(
        0,
        tagged(
            R0,
            A,
            10,
            ETHERTYPE_IPV4,
            &udp_v4((VLAN_PEER, 5), (VLAN_IP, 9), 64, false, b"tagged"),
        ),
    );
    let mut out = [0; 16];
    let (count, from) = rig.net.udp_recv(socket, &mut out).unwrap();
    assert_eq!(
        (&out[..count], from),
        (&b"tagged"[..], SocketAddr::new(IpAddr::V4(VLAN_PEER), 5))
    );
    rig.net.udp_send(socket, Some(from), b"hi").unwrap();
    rig.poll();
    let frame = one(rig.take(0));
    assert_eq!(frame.len(), MIN_FRAME + VLAN_TAG);
    let ethernet = Ethernet::parse(&frame).unwrap();
    let tag = VlanTag::parse(ethernet.payload).unwrap();
    assert_eq!((ethernet.dst, tag.vid, tag.ethertype), (A, 10, ETHERTYPE_IPV4));
    let ip = Ipv4::parse(tag.payload).unwrap();
    assert_eq!((ip.src, ip.dst), (VLAN_IP, VLAN_PEER));
}

#[test]
fn untagged_frames_stay_the_devices_own_and_unknown_vlans_are_dropped() {
    let (mut rig, _) = with_vlan();
    // The VLAN's address, untagged: not the device's own interface's, so nobody answers.
    rig.give(
        0,
        eth(BROADCAST_MAC, A, ETHERTYPE_ARP, &arp_request(A, VLAN_PEER, VLAN_IP)),
    );
    assert!(rig.take(0).is_empty());
    // Tagged for a VLAN there's no interface on: dropped, and counted.
    rig.give(
        0,
        tagged(BROADCAST_MAC, A, 20, ETHERTYPE_ARP, &arp_request(A, VLAN_PEER, VLAN_IP)),
    );
    rig.give(
        0,
        tagged(BROADCAST_MAC, A, 20, ETHERTYPE_ARP, &arp_request(A, IP_A, IP_R0)),
    );
    assert!(rig.take(0).is_empty());
    assert_eq!(rig.net.stats().vlan_unknown, 2);
    // Only a priority, VID 0: the device's own, and answered untagged.
    rig.give(
        0,
        tagged(BROADCAST_MAC, A, 0, ETHERTYPE_ARP, &arp_request(A, IP_A, IP_R0)),
    );
    let (vid, arp) = arp_reply_of(&one(rig.take(0)));
    assert_eq!((vid, arp.sender_ip), (None, IP_R0));
    // And untagged for the device's own address, as ever.
    rig.give(0, eth(BROADCAST_MAC, A, ETHERTYPE_ARP, &arp_request(A, IP_A, IP_R0)));
    assert_eq!(arp_reply_of(&one(rig.take(0))).0, None);
    // A tag too short to be one.
    rig.give(0, eth(BROADCAST_MAC, A, ETHERTYPE_VLAN, &[0, 10, 8]));
    assert!(rig.take(0).is_empty());
}

#[test]
fn vlans_are_one_per_tag_on_a_real_device_with_a_smaller_mtu() {
    let (mut rig, vlan) = with_vlan();
    assert_eq!(rig.net.add_vlan(0, 10, 0), Err(SocketError::AddressInUse));
    assert_eq!(rig.net.add_vlan(0, 0, 0), Err(SocketError::Unsupported));
    assert_eq!(rig.net.add_vlan(0, 4095, 0), Err(SocketError::Unsupported));
    assert_eq!(rig.net.add_vlan(vlan, 11, 0), Err(SocketError::Unsupported));
    assert_eq!(rig.net.mtu(vlan), Some(1496));
    assert_eq!(rig.net.set_mtu(vlan, 1500), Err(SocketError::Unsupported));
    assert!(rig.net.has_vlans(0));
    assert!(!rig.net.has_vlans(1));
    // The same tag on another device is another VLAN.
    assert_eq!(rig.net.add_vlan(1, 10, 0), Ok(3));
}

#[test]
fn a_router_on_a_stick_forwards_between_a_vlan_and_its_device() {
    let (mut rig, _) = with_vlan();
    rig.neighbours();
    rig.give(
        0,
        tagged(
            BROADCAST_MAC,
            GW,
            10,
            ETHERTYPE_ARP,
            &arp_request(GW, VLAN_PEER, VLAN_IP),
        ),
    );
    rig.take(0);
    // From A, untagged, to the VLAN's host, on the same wire: out again tagged.
    rig.give(
        0,
        eth(
            R0,
            A,
            ETHERTYPE_IPV4,
            &udp_v4((IP_A, 1), (VLAN_PEER, 2), 64, false, b"x"),
        ),
    );
    let frame = one(rig.take(0));
    let ethernet = Ethernet::parse(&frame).unwrap();
    let tag = VlanTag::parse(ethernet.payload).unwrap();
    assert_eq!((ethernet.dst, tag.vid), (GW, 10));
    assert_eq!(Ipv4::parse(tag.payload).unwrap().ttl, 63);
}

// A bridge.

const BRIDGE_MAC: [u8; 6] = [0x02, 0, 0, 0, 2, 0];
const BRIDGE_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const IP_B_SAME: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 3);

fn bridged() -> (Rig, usize) {
    let mut rig = Rig::new();
    let bridge = rig.net.add_bridge(BRIDGE_MAC, rig.now).unwrap();
    rig.net.bridge_add_port(bridge, 0).unwrap();
    rig.net.bridge_add_port(bridge, 1).unwrap();
    let config = Ipv4Config {
        address: BRIDGE_IP,
        prefix: 24,
        gateway: None,
        dns: None,
    };
    rig.net.set_ipv4(bridge, Some(config)).unwrap();
    assert!(rig.net.is_bridge_port(0) && rig.net.is_bridge_port(1) && !rig.net.is_bridge_port(bridge));
    assert_eq!(rig.net.ipv4(0), None, "a port has no address of its own");
    rig.take(0);
    rig.take(1);
    (rig, bridge)
}

fn unicast(dst: [u8; 6], src: [u8; 6]) -> Vec<u8> {
    eth(
        dst,
        src,
        ETHERTYPE_IPV4,
        &udp_v4((IP_A, 1), (IP_B_SAME, 2), 64, false, b"bridged"),
    )
}

#[test]
fn a_bridge_floods_what_it_doesnt_know_and_learns_where_each_address_is() {
    let (mut rig, _) = bridged();
    // Nobody's known: out of every other port, unchanged, and never back out of the one it came in by.
    let frame = unicast(B, A);
    rig.give(0, frame.clone());
    assert_eq!(rig.take(1), vec![frame.clone()]);
    assert!(rig.take(0).is_empty());
    // B answers: A is known to be on port 0 now, so that goes there alone.
    let answer = unicast(A, B);
    rig.give(1, answer.clone());
    assert_eq!(rig.take(0), vec![answer]);
    assert!(rig.take(1).is_empty());
    // And B is known on port 1.
    rig.give(0, frame.clone());
    assert_eq!(rig.take(1), vec![frame]);
    assert_eq!(rig.net.bridge_known(rig.now), 2);
    assert_eq!(rig.net.stats().bridged, 3);
    // Something for an address on the port it came in by is already where it's going.
    let local = unicast(A, GW);
    rig.give(0, local);
    assert!(rig.take(1).is_empty());
    assert!(rig.take(0).is_empty());
}

#[test]
fn learned_addresses_age_and_a_station_that_moves_is_followed() {
    let (mut rig, _) = bridged();
    rig.give(0, unicast(BROADCAST_MAC, A));
    rig.take(1);
    rig.give(1, unicast(A, B));
    assert_eq!(rig.take(0).len(), 1);
    // A moves to port 1: what's for it goes there now, and not back to where it was.
    rig.give(1, unicast(B, A));
    rig.take(0);
    rig.give(0, unicast(A, GW));
    assert_eq!(rig.take(1).len(), 1);
    // After the ageing time with nothing from it, it's flooded again.
    rig.now += Router::BRIDGE_AGEING_MS + 1;
    rig.give(0, unicast(A, GW));
    assert_eq!(rig.take(1).len(), 1);
    rig.give(1, unicast(A, GW));
    assert_eq!(rig.take(0).len(), 1, "GW's now on port 1, and A unknown");
}

#[test]
fn the_bridge_has_its_own_address_and_answers_on_whichever_port() {
    let (mut rig, bridge) = bridged();
    // ARP, broadcast: flooded on, and answered by the bridge to port 0 alone.
    let mut payload = [0; ARP_PACKET];
    Arp {
        operation: ARP_REQUEST,
        sender_mac: A,
        sender_ip: IP_A,
        target_mac: [0; 6],
        target_ip: BRIDGE_IP,
    }
    .write(&mut payload);
    rig.give(0, eth(BROADCAST_MAC, A, ETHERTYPE_ARP, &payload));
    let flooded = one(rig.take(1));
    assert_eq!(Ethernet::parse(&flooded).unwrap().src, A);
    let answer = one(rig.take(0));
    let ethernet = Ethernet::parse(&answer).unwrap();
    assert_eq!((ethernet.dst, ethernet.src), (A, BRIDGE_MAC));
    assert_eq!(Arp::parse(ethernet.payload).unwrap().sender_ip, BRIDGE_IP);
    // The bridge's own datagrams go to the port the far end is on.
    let socket = rig.net.udp_open().unwrap();
    rig.net
        .udp_send(socket, Some(SocketAddr::new(IpAddr::V4(IP_A), 9)), b"from the bridge")
        .unwrap();
    rig.poll();
    let (dst, src, from, _, _, _) = read_udp_v4(&one(rig.take(0)));
    assert_eq!((dst, src, from.0), (A, BRIDGE_MAC, BRIDGE_IP));
    assert!(rig.take(1).is_empty());
    // Frames to the bridge's address aren't sent on anywhere.
    rig.give(
        1,
        eth(
            BRIDGE_MAC,
            B,
            ETHERTYPE_IPV4,
            &udp_v4((IP_B_SAME, 5), (BRIDGE_IP, 6), 64, false, b"x"),
        ),
    );
    // (Only the bridge asking where B is, to tell it the port's closed.)
    assert!(
        rig.take(0)
            .iter()
            .all(|frame| Ethernet::parse(frame).unwrap().src == BRIDGE_MAC)
    );
    assert_eq!(rig.net.bridge_add_port(bridge, 0), Err(SocketError::Unsupported));
    assert_eq!(rig.net.bridge_add_port(0, 3), Err(SocketError::BadHandle));
}

// Packet sockets.

const EXPERIMENTAL: u16 = 0x88b5;
const OTHER_EXPERIMENTAL: u16 = 0x88b6;

#[test]
fn a_raw_packet_socket_takes_only_its_protocols_frames_whole_and_sends_frames_as_given() {
    let mut rig = Rig::new();
    let raw = rig.net.packet_open(PacketKind::Raw, EXPERIMENTAL, Some(0)).unwrap();
    let all = rig.net.packet_open(PacketKind::Raw, ETH_P_ALL, None).unwrap();
    let mine = eth(R0, A, EXPERIMENTAL, b"for the raw socket");
    rig.give(0, mine.clone());
    rig.give(0, eth(R0, A, OTHER_EXPERIMENTAL, b"not its protocol"));
    rig.give(1, eth(R1, B, EXPERIMENTAL, b"not its interface"));
    let mut out = [0; 128];
    let (count, from) = rig.net.packet_recv(raw, &mut out).unwrap();
    assert_eq!(&out[..count], &mine[..]);
    assert_eq!(
        from,
        LinkAddr {
            iface: 0,
            protocol: EXPERIMENTAL,
            mac: A
        }
    );
    assert_eq!(rig.net.packet_recv(raw, &mut out), Err(SocketError::WouldBlock));
    // ETH_P_ALL on any interface: all three.
    let mut seen = 0;
    while rig.net.packet_recv(all, &mut out).is_ok() {
        seen += 1;
    }
    assert_eq!(seen, 3);
    assert!(rig.net.packet_readiness(raw).writable);
    // Out, whole, padded to the least a frame can be.
    rig.net
        .packet_send(raw, None, &eth(A, R0, EXPERIMENTAL, b"back"))
        .unwrap();
    rig.poll();
    let sent = one(rig.take(0));
    assert_eq!(sent.len(), MIN_FRAME);
    assert_eq!(&sent[..ETHERNET_HEADER + 4], &eth(A, R0, EXPERIMENTAL, b"back")[..]);
    assert_eq!(rig.net.packet_send(raw, None, &[0; 10]), Err(SocketError::TooLong));
    rig.net.packet_close(raw);
    assert_eq!(rig.net.packet_recv(raw, &mut out), Err(SocketError::BadHandle));
}

#[test]
fn a_datagram_packet_socket_has_its_header_taken_off_and_written_for_it() {
    let mut rig = Rig::new();
    let socket = rig.net.packet_open(PacketKind::Datagram, EXPERIMENTAL, None).unwrap();
    rig.give(1, eth(R1, B, EXPERIMENTAL, b"payload"));
    let mut out = [0; 64];
    let (count, from) = rig.net.packet_recv(socket, &mut out).unwrap();
    assert_eq!(
        (&out[..count], from),
        (
            &b"payload"[..],
            LinkAddr {
                iface: 1,
                protocol: EXPERIMENTAL,
                mac: B
            }
        )
    );
    rig.net.packet_send(socket, Some(from), b"answer").unwrap();
    rig.poll();
    let sent = one(rig.take(1));
    let ethernet = Ethernet::parse(&sent).unwrap();
    assert_eq!((ethernet.dst, ethernet.src, ethernet.ethertype), (B, R1, EXPERIMENTAL));
    assert_eq!(&ethernet.payload[..6], b"answer");
    assert_eq!(
        rig.net.packet_send(socket, None, b"to whom?"),
        Err(SocketError::NotConnected)
    );
    // A frame too short for a header is still taken, with nothing after it.
    rig.give(1, vec![0x02, 0, 0, 0, 1, 1, 0x02, 0, 0, 0, 0, 0xb, 0x88, 0xb5]);
    assert_eq!(rig.net.packet_recv(socket, &mut out).map(|(n, _)| n), Ok(0));
}

// Capture.

#[test]
fn every_frame_in_and_out_goes_to_the_collector_but_the_captures_own() {
    let mut rig = Rig::new();
    rig.neighbours();
    let socket = rig.net.udp_open().unwrap();
    rig.net
        .udp_connect(socket, SocketAddr::new(IpAddr::V4(IP_A), 4242))
        .unwrap();
    assert_eq!(rig.net.capture_start(UdpHandle(3), None), Err(SocketError::BadHandle));
    rig.net.capture_start(socket, Some(1)).unwrap();
    let incoming = eth(
        R1,
        B,
        ETHERTYPE_IPV4,
        &udp_v4((IP_B, 5), (IP_R1, 6), 64, false, b"closed port"),
    );
    rig.give(1, incoming.clone());
    // Out on 1: the error. Out on 0: each frame, in a datagram of its own to the collector.
    let error = one(rig.take(1));
    let captured: Vec<Vec<u8>> = rig
        .take(0)
        .iter()
        .map(|frame| {
            let (_, _, _, to, _, data) = read_udp_v4(frame);
            assert_eq!(to, (IP_A, 4242));
            data
        })
        .collect();
    assert_eq!(captured, vec![incoming, error]);
    // Interface 0's frames aren't asked for.
    rig.give(
        0,
        eth(R0, A, ETHERTYPE_IPV4, &udp_v4((IP_A, 5), (IP_R0, 6), 64, false, b"x")),
    );
    let protocol = |frame: &Vec<u8>| Ipv4::parse(Ethernet::parse(frame).unwrap().payload).unwrap().protocol;
    assert!(
        rig.take(0).iter().all(|frame| protocol(frame) != PROTO_UDP),
        "only its port unreachable"
    );
    rig.net.capture_stop();
    rig.give(
        1,
        eth(R1, B, ETHERTYPE_IPV4, &udp_v4((IP_B, 5), (IP_R1, 6), 64, false, b"x")),
    );
    assert!(rig.take(0).is_empty());
}

#[test]
fn a_capture_of_everything_doesnt_capture_itself() {
    let mut rig = Rig::new();
    rig.neighbours();
    let socket = rig.net.udp_open().unwrap();
    rig.net
        .udp_connect(socket, SocketAddr::new(IpAddr::V4(IP_A), 4242))
        .unwrap();
    rig.net.capture_start(socket, None).unwrap();
    rig.give(
        1,
        eth(R1, B, ETHERTYPE_IPV4, &udp_v4((IP_B, 5), (IP_R1, 6), 64, false, b"one")),
    );
    for _ in 0..5 {
        rig.poll();
    }
    // The frame in, the error out: two, and then nothing more however long it goes on.
    assert_eq!(rig.take(0).len(), 2);
    rig.take(1);
}

// Path MTU.

/// An ICMPv6 packet too big from `from`, about `packet`, saying `mtu`.
fn too_big(from: Ipv6Addr, to: Ipv6Addr, mtu: u32, packet: &[u8]) -> Vec<u8> {
    icmp6(from, to, 2, mtu.to_be_bytes(), &packet[..packet.len().min(1000)], 64)
}

fn fragmentation_needed(from: Ipv4Addr, to: Ipv4Addr, mtu: u16, packet: &[u8]) -> Vec<u8> {
    let mut icmp = vec![0; ICMP_HEADER];
    icmp.extend_from_slice(&packet[..IPV4_HEADER + 8]);
    let [high, low] = mtu.to_be_bytes();
    write_icmp(&mut icmp, 3, 4, [0, 0, high, low], None);
    let mut out = vec![0; IPV4_HEADER];
    out.extend_from_slice(&icmp);
    write_ipv4(
        &mut out,
        &Ipv4Write {
            src: from,
            dst: to,
            protocol: PROTO_ICMP,
            ttl: 64,
            id: 1,
            dont_fragment: false,
            more_fragments: false,
            fragment_offset: 0,
            payload_len: icmp.len(),
        },
    );
    out
}

/// The IPv6 frames sent, by whether each is a fragment and how long its packet is.
fn v6_sizes(frames: &[Vec<u8>]) -> Vec<(bool, usize)> {
    frames
        .iter()
        .map(|frame| {
            let ip = Ipv6::parse(Ethernet::parse(frame).unwrap().payload).unwrap();
            (ip.next_header == IPV6_FRAGMENT, IPV6_HEADER + ip.payload.len())
        })
        .collect()
}

#[test]
fn packet_too_big_lowers_the_path_mtu_and_what_follows_goes_in_pieces_that_fit() {
    let mut rig = Rig::new();
    rig.neighbours();
    let socket = rig.net.udp_open().unwrap();
    let to = SocketAddr::new(IpAddr::V6(V6_B), 9);
    rig.net.udp_send(socket, Some(to), &[7; 1400]).unwrap();
    rig.poll();
    let sent = rig.take(1);
    assert_eq!(v6_sizes(&sent), [(false, 1448)]);
    let packet = Ethernet::parse(&sent[0]).unwrap().payload.to_vec();
    rig.give(1, eth(R1, B, ETHERTYPE_IPV6, &too_big(V6_B, V6_R1, 1280, &packet)));
    assert_eq!(rig.net.path_mtu(IpAddr::V6(V6_B), rig.now), Some(1280));
    rig.net.udp_send(socket, Some(to), &[7; 1400]).unwrap();
    rig.poll();
    let pieces = v6_sizes(&rig.take(1));
    assert!(
        pieces.len() == 2 && pieces.iter().all(|&(fragment, length)| fragment && length <= 1280),
        "{pieces:?}"
    );
    // Only ever lower: a bigger one is no news.
    rig.give(1, eth(R1, B, ETHERTYPE_IPV6, &too_big(V6_B, V6_R1, 1400, &packet)));
    assert_eq!(rig.net.path_mtu(IpAddr::V6(V6_B), rig.now), Some(1280));
    // And it's forgotten after ten minutes.
    rig.now += PMTU_LIFETIME_MS;
    rig.poll();
    assert_eq!(rig.net.path_mtu(IpAddr::V6(V6_B), rig.now), None);
}

#[test]
fn a_path_mtu_is_never_believed_below_the_least_of_its_version() {
    let mut rig = Rig::new();
    rig.neighbours();
    let ours = udp_v6((V6_R1, 5), (V6_B, 9), 64, &[0; 64]);
    rig.give(1, eth(R1, B, ETHERTYPE_IPV6, &too_big(V6_B, V6_R1, 600, &ours)));
    assert_eq!(rig.net.path_mtu(IpAddr::V6(V6_B), rig.now), Some(PMTU_LEAST_V6));
    let ours = udp_v4((IP_R1, 5), (IP_B, 9), 64, true, &[0; 64]);
    rig.give(
        1,
        eth(R1, B, ETHERTYPE_IPV4, &fragmentation_needed(IP_B, IP_R1, 100, &ours)),
    );
    assert_eq!(rig.net.path_mtu(IpAddr::V4(IP_B), rig.now), Some(PMTU_LEAST_V4));
    // About a packet that isn't this host's: not believed.
    let theirs = udp_v4((IP_A, 5), (IP_GW, 9), 64, true, &[0; 64]);
    rig.give(
        1,
        eth(R1, B, ETHERTYPE_IPV4, &fragmentation_needed(IP_B, IP_R1, 1000, &theirs)),
    );
    assert_eq!(rig.net.path_mtu(IpAddr::V4(IP_GW), rig.now), None);
}

#[test]
fn a_tcp_connection_sends_smaller_segments_once_told_and_sends_again_what_was_lost() {
    let mut rig = Rig::new();
    rig.neighbours();
    let socket = rig.net.tcp_open().unwrap();
    rig.net
        .tcp_connect(socket, SocketAddr::new(IpAddr::V4(IP_B), 80))
        .unwrap();
    rig.poll();
    let syn = one(rig.take(1));
    let ip = Ipv4::parse(Ethernet::parse(&syn).unwrap().payload).unwrap();
    let syn = Tcp::parse(ip.payload, IpAddr::V4(IP_R1), IpAddr::V4(IP_B)).unwrap();
    let segment = |seq, ack, flags, mss| {
        let header = TcpWrite {
            src_port: 80,
            dst_port: syn.src_port,
            seq,
            ack,
            flags,
            window: 60000,
            mss,
        };
        let mut tcp = vec![0; header.header_len()];
        write_tcp(&mut tcp, &header, IpAddr::V4(IP_B), IpAddr::V4(IP_R1));
        let mut packet = vec![0; IPV4_HEADER];
        packet.extend_from_slice(&tcp);
        write_ipv4(
            &mut packet,
            &Ipv4Write {
                src: IP_B,
                dst: IP_R1,
                protocol: PROTO_TCP,
                ttl: 64,
                id: 1,
                dont_fragment: true,
                more_fragments: false,
                fragment_offset: 0,
                payload_len: tcp.len(),
            },
        );
        eth(R1, B, ETHERTYPE_IPV4, &packet)
    };
    rig.give(1, segment(1000, syn.seq.wrapping_add(1), TCP_SYN | TCP_ACK, Some(1460)));
    rig.take(1);
    assert_eq!(rig.net.tcp_send(socket, &[9; 2000]), Ok(2000));
    rig.poll();
    let sent = rig.take(1);
    let first = Ethernet::parse(&sent[0]).unwrap().payload.to_vec();
    assert_eq!(first.len(), 1500, "a full segment, which won't get there");
    rig.give(
        1,
        eth(R1, B, ETHERTYPE_IPV4, &fragmentation_needed(IP_GW, IP_R1, 1000, &first)),
    );
    rig.poll();
    let again = rig.take(1);
    assert!(!again.is_empty(), "what was lost goes again at once");
    for frame in &again {
        let ip = Ipv4::parse(Ethernet::parse(frame).unwrap().payload).unwrap();
        assert!(ip.packet.len() <= 1000, "{}", ip.packet.len());
        assert!(!ip.is_fragment());
    }
}

// What review found.

/// A TCP segment from `from` to `to`, as an IPv4 packet.
fn tcp_packet(from: SocketAddr, to: SocketAddr, seq: u32, ack: u32, flags: u8, mss: Option<u16>) -> Vec<u8> {
    let (IpAddr::V4(src), IpAddr::V4(dst)) = (from.ip(), to.ip()) else {
        panic!("IPv4 only");
    };
    let header = TcpWrite {
        src_port: from.port(),
        dst_port: to.port(),
        seq,
        ack,
        flags,
        window: 60000,
        mss,
    };
    let mut tcp = vec![0; header.header_len()];
    write_tcp(&mut tcp, &header, from.ip(), to.ip());
    let mut packet = vec![0; IPV4_HEADER];
    packet.extend_from_slice(&tcp);
    write_ipv4(
        &mut packet,
        &Ipv4Write {
            src,
            dst,
            protocol: PROTO_TCP,
            ttl: 64,
            id: 1,
            dont_fragment: true,
            more_fragments: false,
            fragment_offset: 0,
            payload_len: tcp.len(),
        },
    );
    packet
}

/// The IPv4 packet in a frame, tagged or not.
fn ip_of(frame: &[u8]) -> Vec<u8> {
    let ethernet = Ethernet::parse(frame).unwrap();
    let payload = match VlanTag::parse(ethernet.payload) {
        Some(tag) if ethernet.ethertype == ETHERTYPE_VLAN => tag.payload,
        _ => ethernet.payload,
    };
    Ipv4::parse(payload).unwrap().packet.to_vec()
}

#[test]
fn tcp_on_a_vlan_offers_and_sends_segments_that_fit_its_mtu() {
    let (mut rig, vlan) = with_vlan();
    rig.give(
        0,
        tagged(BROADCAST_MAC, A, 10, ETHERTYPE_ARP, &arp_request(A, VLAN_PEER, VLAN_IP)),
    );
    rig.take(0);
    let socket = rig.net.tcp_open().unwrap();
    let far = SocketAddr::new(IpAddr::V4(VLAN_PEER), 80);
    rig.net.tcp_connect(socket, far).unwrap();
    rig.poll();
    let syn_packet = ip_of(&one(rig.take(0)));
    let syn = Tcp::parse(&syn_packet[IPV4_HEADER..], IpAddr::V4(VLAN_IP), IpAddr::V4(VLAN_PEER)).unwrap();
    assert_eq!(syn.mss, Some(1496 - 40), "its MSS is its MTU's, not Ethernet's");
    let ours = SocketAddr::new(IpAddr::V4(VLAN_IP), syn.src_port);
    let syn_ack = tcp_packet(far, ours, 5000, syn.seq.wrapping_add(1), TCP_SYN | TCP_ACK, Some(1460));
    rig.give(0, tagged(R0, A, 10, ETHERTYPE_IPV4, &syn_ack));
    rig.take(0);
    assert_eq!(rig.net.tcp_send(socket, &[3; 2000]), Ok(2000));
    rig.poll();
    let sent = rig.take(0);
    assert!(!sent.is_empty());
    for frame in &sent {
        let packet = ip_of(frame);
        assert!(packet.len() <= 1496, "{}", packet.len());
        assert!(!Ipv4::parse(&packet).unwrap().is_fragment(), "a segment cut in pieces");
    }
    let _ = vlan;
}

#[test]
fn a_path_mtu_learned_while_connecting_isnt_undone_by_the_syn_ack() {
    let mut rig = Rig::new();
    rig.neighbours();
    let socket = rig.net.tcp_open().unwrap();
    let far = SocketAddr::new(IpAddr::V4(IP_B), 80);
    rig.net.tcp_connect(socket, far).unwrap();
    rig.poll();
    let syn = ip_of(&one(rig.take(1)));
    rig.give(
        1,
        eth(R1, B, ETHERTYPE_IPV4, &fragmentation_needed(IP_GW, IP_R1, 1000, &syn)),
    );
    let parsed = Tcp::parse(&syn[IPV4_HEADER..], IpAddr::V4(IP_R1), IpAddr::V4(IP_B)).unwrap();
    let ours = SocketAddr::new(IpAddr::V4(IP_R1), parsed.src_port);
    let syn_ack = tcp_packet(
        far,
        ours,
        5000,
        parsed.seq.wrapping_add(1),
        TCP_SYN | TCP_ACK,
        Some(1460),
    );
    rig.give(1, eth(R1, B, ETHERTYPE_IPV4, &syn_ack));
    rig.take(1);
    assert_eq!(rig.net.tcp_send(socket, &[3; 2000]), Ok(2000));
    rig.poll();
    for frame in rig.take(1) {
        let packet = ip_of(&frame);
        assert!(packet.len() <= 1000);
        assert!(
            !Ipv4::parse(&packet).unwrap().is_fragment(),
            "segments that fit, not pieces of ones that don't"
        );
    }
    // A connection begun after it's known offers no more than fits.
    let second = rig.net.tcp_open().unwrap();
    rig.net.tcp_connect(second, far).unwrap();
    rig.poll();
    let syn = ip_of(&one(rig.take(1)));
    let syn = Tcp::parse(&syn[IPV4_HEADER..], IpAddr::V4(IP_R1), IpAddr::V4(IP_B)).unwrap();
    assert_eq!(syn.mss, Some(1000 - 40));
}

#[test]
fn an_icmp_error_about_no_segment_in_flight_is_not_believed() {
    let mut rig = Rig::new();
    rig.neighbours();
    let socket = rig.net.tcp_open().unwrap();
    let far = SocketAddr::new(IpAddr::V4(IP_B), 80);
    rig.net.tcp_connect(socket, far).unwrap();
    rig.poll();
    let syn = ip_of(&one(rig.take(1)));
    let parsed = Tcp::parse(&syn[IPV4_HEADER..], IpAddr::V4(IP_R1), IpAddr::V4(IP_B)).unwrap();
    let ours = SocketAddr::new(IpAddr::V4(IP_R1), parsed.src_port);
    // A forger's guesses: a sequence number not in flight, then another port.
    let wrong_seq = tcp_packet(ours, far, parsed.seq.wrapping_add(100_000), 0, TCP_ACK, None);
    rig.give(
        1,
        eth(
            R1,
            B,
            ETHERTYPE_IPV4,
            &fragmentation_needed(IP_GW, IP_R1, 600, &wrong_seq),
        ),
    );
    let other_port = SocketAddr::new(far.ip(), 81);
    let wrong_port = tcp_packet(ours, other_port, parsed.seq, 0, TCP_SYN, None);
    rig.give(
        1,
        eth(
            R1,
            B,
            ETHERTYPE_IPV4,
            &fragmentation_needed(IP_GW, IP_R1, 600, &wrong_port),
        ),
    );
    assert_eq!(rig.net.path_mtu(IpAddr::V4(IP_B), rig.now), None);
    let syn_ack = tcp_packet(
        far,
        ours,
        5000,
        parsed.seq.wrapping_add(1),
        TCP_SYN | TCP_ACK,
        Some(1460),
    );
    rig.give(1, eth(R1, B, ETHERTYPE_IPV4, &syn_ack));
    rig.take(1);
    rig.net.tcp_send(socket, &[3; 2000]).unwrap();
    rig.poll();
    assert_eq!(ip_of(&rig.take(1)[0]).len(), 1500, "segments as big as ever");
}

#[test]
fn two_inside_pings_with_one_identifier_each_get_their_own_replies() {
    let mut rig = Rig::new();
    rig.neighbours();
    rig.net.set_masquerade(1, true).unwrap();
    let second_inside = Ipv4Addr::new(192, 0, 2, 7);
    let second_mac = [0x02, 0, 0, 0, 0, 0x7];
    let mut payload = [0; ARP_PACKET];
    Arp {
        operation: ARP_REQUEST,
        sender_mac: second_mac,
        sender_ip: second_inside,
        target_mac: [0; 6],
        target_ip: IP_R0,
    }
    .write(&mut payload);
    rig.give(0, eth(BROADCAST_MAC, second_mac, ETHERTYPE_ARP, &payload));
    rig.take(0);
    let echo = |kind, src, dst, id: u16| {
        let mut icmp = vec![0; ICMP_HEADER + 4];
        icmp[ICMP_HEADER..].copy_from_slice(b"ping");
        let [high, low] = id.to_be_bytes();
        write_icmp(&mut icmp, kind, 0, [high, low, 0, 1], None);
        let mut packet = vec![0; IPV4_HEADER];
        packet.extend_from_slice(&icmp);
        write_ipv4(
            &mut packet,
            &Ipv4Write {
                src,
                dst,
                protocol: PROTO_ICMP,
                ttl: 64,
                id: 3,
                dont_fragment: false,
                more_fragments: false,
                fragment_offset: 0,
                payload_len: icmp.len(),
            },
        );
        packet
    };
    rig.give(0, eth(R0, A, ETHERTYPE_IPV4, &echo(8, IP_A, IP_B, 0x1234)));
    rig.give(
        0,
        eth(R0, second_mac, ETHERTYPE_IPV4, &echo(8, second_inside, IP_B, 0x1234)),
    );
    let out: Vec<_> = rig.take(1).iter().map(|frame| read_icmp_v4(frame).4).collect();
    assert_eq!(out.len(), 2);
    assert_ne!(
        out[0][..2],
        out[1][..2],
        "the second has an identifier of its own outside"
    );
    for (index, rest) in out.iter().enumerate() {
        let id = u16::from_be_bytes([rest[0], rest[1]]);
        rig.give(1, eth(R1, B, ETHERTYPE_IPV4, &echo(0, IP_B, IP_R1, id)));
        let (_, to, kind, _, rest, _) = read_icmp_v4(&one(rig.take(0)));
        assert_eq!(
            (to, kind, rest[..2].to_vec()),
            ([IP_A, second_inside][index], 0, vec![0x12, 0x34])
        );
    }
}

#[test]
fn from_outside_nothing_goes_inside_that_isnt_an_answer() {
    let mut rig = Rig::new();
    rig.neighbours();
    rig.net.set_masquerade(1, true).unwrap();
    // Sent to the router's Ethernet address, for an inside address, by someone who knows it.
    rig.give(
        1,
        eth(
            R1,
            B,
            ETHERTYPE_IPV4,
            &udp_v4((IP_B, 53), (IP_A, 40000), 64, false, b"uninvited"),
        ),
    );
    assert!(rig.take(0).is_empty());
    assert_eq!(rig.net.stats().forwarded, 0);
    // Not masquerading, it's forwarded as ever.
    rig.net.set_masquerade(1, false).unwrap();
    rig.give(
        1,
        eth(
            R1,
            B,
            ETHERTYPE_IPV4,
            &udp_v4((IP_B, 53), (IP_A, 40000), 64, false, b"routed"),
        ),
    );
    assert_eq!(rig.take(0).len(), 1);
}

#[test]
fn a_closed_capture_socket_takes_its_capture_with_it() {
    let mut rig = Rig::new();
    rig.neighbours();
    let socket = rig.net.udp_open().unwrap();
    rig.net
        .udp_connect(socket, SocketAddr::new(IpAddr::V4(IP_A), 4242))
        .unwrap();
    rig.net.capture_start(socket, Some(1)).unwrap();
    rig.net.udp_close(socket, rig.now).unwrap();
    // The next socket gets the slot: it's sent nothing it didn't ask for.
    let next = rig.net.udp_open().unwrap();
    assert_eq!(next, socket);
    rig.net
        .udp_connect(next, SocketAddr::new(IpAddr::V4(IP_A), 53))
        .unwrap();
    rig.give(
        1,
        eth(R1, B, ETHERTYPE_IPV4, &udp_v4((IP_B, 5), (IP_R1, 6), 64, false, b"x")),
    );
    let protocol = |frame: &Vec<u8>| Ipv4::parse(Ethernet::parse(frame).unwrap().payload).unwrap().protocol;
    assert!(rig.take(0).iter().all(|frame| protocol(frame) != PROTO_UDP));
}

#[test]
fn a_vlan_or_a_bridge_port_has_no_device_for_a_vlan_and_a_port_loses_its_routes() {
    let mut rig = Rig::new();
    rig.net
        .add_route(
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 0)),
            24,
            1,
            Some(IpAddr::V4(IP_GW)),
        )
        .unwrap();
    assert_eq!(rig.net.routes().count(), 1);
    let bridge = rig.net.add_bridge(BRIDGE_MAC, 0).unwrap();
    rig.net.bridge_add_port(bridge, 1).unwrap();
    assert_eq!(rig.net.routes().count(), 0, "the port's route went with its addresses");
    assert_eq!(rig.net.add_vlan(bridge, 10, 0), Err(SocketError::Unsupported));
    assert_eq!(rig.net.add_vlan(1, 10, 0), Err(SocketError::Unsupported));
    let config = Ipv4Config {
        address: IP_R0,
        prefix: 24,
        gateway: None,
        dns: None,
    };
    rig.net.set_ipv4(bridge, Some(config)).unwrap();
    let socket = rig.net.udp_open().unwrap();
    rig.net
        .udp_send(socket, Some(SocketAddr::new(IpAddr::V4(FAR), 9)), b"x")
        .unwrap();
    rig.poll();
    assert!(rig.take(1).is_empty(), "no route by the port");
}

#[test]
fn a_bridge_keeps_8021ds_reserved_groups_to_itself_and_240_slash_4_isnt_forwarded() {
    let (mut rig, _) = bridged();
    rig.give(0, eth([0x01, 0x80, 0xc2, 0, 0, 0], A, 0x0026, &[0x42; 46]));
    assert!(rig.take(1).is_empty());
    rig.give(0, eth([0x01, 0x80, 0xc2, 0, 0, 0x10], A, 0x0026, &[0x42; 46]));
    assert_eq!(rig.take(1).len(), 1, "01-80-C2-00-00-10 isn't reserved");
    let mut rig = Rig::new();
    rig.neighbours();
    rig.give(
        0,
        eth(
            R0,
            A,
            ETHERTYPE_IPV4,
            &udp_v4((Ipv4Addr::new(240, 0, 0, 1), 1), (IP_B, 2), 64, false, b"x"),
        ),
    );
    assert!(rig.take(1).is_empty());
}
