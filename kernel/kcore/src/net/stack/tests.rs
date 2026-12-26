//! The stack against a scripted far end, and two of them on a wire of frames.

use super::*;
use crate::net::checksum;
use crate::testutil::Rng;
use std::boxed::Box;
use std::collections::VecDeque;
use std::vec;
use std::vec::Vec;

type Net = Stack<AllFeatures, 2, 6, 4096, 4096, 4, 4096, 8, 2, 4096, 8192, 4, 4, 4, 8, 2, 6>;
const MAC_A: [u8; 6] = [0x02, 0, 0, 0, 0, 0xa];
const MAC_B: [u8; 6] = [0x02, 0, 0, 0, 0, 0xb];
const IP_A: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 10);
const IP_B: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 20);
const GATEWAY: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 1);
const FAR: Ipv4Addr = Ipv4Addr::new(8, 8, 8, 8);
const BUDGET: usize = 16;

fn sa(ip: Ipv4Addr, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(ip), port)
}

fn sa6(ip: Ipv6Addr, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V6(ip), port)
}

#[derive(Default)]
struct TestLink {
    incoming: VecDeque<Vec<u8>>,
    sent: Vec<Vec<u8>>,
    busy: bool,
}

impl Link for TestLink {
    fn send(&mut self, frame: &[u8]) -> Result<(), LinkError> {
        if self.busy {
            return Err(LinkError::Busy);
        }
        assert!(frame.len() <= MAX_FRAME, "a frame of {}", frame.len());
        self.sent.push(frame.to_vec());
        Ok(())
    }

    fn receive(&mut self, buffer: &mut [u8]) -> Result<Option<usize>, LinkError> {
        Ok(self.incoming.pop_front().map(|frame| {
            let length = frame.len().min(buffer.len());
            buffer[..length].copy_from_slice(&frame[..length]);
            length
        }))
    }
}

struct Host {
    net: Box<Net>,
    link: TestLink,
    rx: Vec<u8>,
    tx: Vec<u8>,
    reassembly: Vec<u8>,
    now: u64,
}

impl Host {
    fn bare(mac: [u8; 6]) -> Self {
        let mut net = Box::new(Net::new());
        net.set_secret([mac[5].into(), 99]);
        assert_eq!(net.add_interface(mac, 0), Some(0));
        Self {
            net,
            link: TestLink::default(),
            rx: vec![0; MAX_FRAME],
            tx: vec![0; Net::TX_BUFFER],
            reassembly: vec![0; 4096],
            now: 0,
        }
    }

    fn v4(mac: [u8; 6], ip: Ipv4Addr) -> Self {
        let mut host = Self::bare(mac);
        host.net
            .set_ipv4(
                0,
                Some(Ipv4Config {
                    address: ip,
                    prefix: 24,
                    gateway: Some(GATEWAY),
                    dns: None,
                }),
            )
            .unwrap();
        host
    }

    fn poll(&mut self) -> PollReport {
        let mut buffers = Buffers {
            rx: &mut self.rx,
            tx: &mut self.tx,
            reassembly: &mut self.reassembly,
        };
        let mut links: [Option<&mut dyn Link>; 2] = [Some(&mut self.link), None];
        self.net.poll(self.now, &mut links, &mut buffers, BUDGET)
    }

    fn give(&mut self, frame: Vec<u8>) -> PollReport {
        self.link.incoming.push_back(frame);
        self.poll()
    }

    /// What's been sent, without what IPv6 sends for itself on starting.
    fn take_sent(&mut self) -> Vec<Vec<u8>> {
        core::mem::take(&mut self.link.sent)
    }

    fn take_sent_v4(&mut self) -> Vec<Vec<u8>> {
        let mut sent = self.take_sent();
        sent.retain(|frame| Ethernet::parse(frame).unwrap().ethertype != ETHERTYPE_IPV6);
        sent
    }
}

fn eth(dst: [u8; 6], src: [u8; 6], ethertype: u16, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![0; ETHERNET_HEADER];
    write_ethernet(&mut frame, dst, src, ethertype);
    frame.extend_from_slice(payload);
    frame
}

fn ipv4(src: Ipv4Addr, dst: Ipv4Addr, protocol: u8, payload: &[u8]) -> Vec<u8> {
    ipv4_full(src, dst, protocol, 9, false, 0, payload)
}

fn ipv4_full(src: Ipv4Addr, dst: Ipv4Addr, protocol: u8, id: u16, more: bool, offset: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0; IPV4_HEADER];
    out.extend_from_slice(payload);
    write_ipv4(
        &mut out,
        &Ipv4Write {
            src,
            dst,
            protocol,
            ttl: 64,
            id,
            dont_fragment: false,
            more_fragments: more,
            fragment_offset: offset,
            payload_len: payload.len(),
        },
    );
    out
}

fn udp4(src: Ipv4Addr, dst: Ipv4Addr, src_port: u16, dst_port: u16, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0; UDP_HEADER];
    out.extend_from_slice(data);
    write_udp(&mut out, IpAddr::V4(src), IpAddr::V4(dst), src_port, dst_port);
    out
}

fn tcp4(src: Ipv4Addr, dst: Ipv4Addr, header: TcpWrite, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0; header.header_len()];
    out.extend_from_slice(data);
    write_tcp(&mut out, &header, IpAddr::V4(src), IpAddr::V4(dst));
    out
}

fn arp_frame(
    operation: u16,
    from_mac: [u8; 6],
    from_ip: Ipv4Addr,
    dst: [u8; 6],
    to_mac: [u8; 6],
    to_ip: Ipv4Addr,
) -> Vec<u8> {
    let mut payload = [0; ARP_PACKET];
    Arp {
        operation,
        sender_mac: from_mac,
        sender_ip: from_ip,
        target_mac: to_mac,
        target_ip: to_ip,
    }
    .write(&mut payload);
    eth(dst, from_mac, ETHERTYPE_ARP, &payload)
}

fn arp_reply(from_mac: [u8; 6], from_ip: Ipv4Addr, to_mac: [u8; 6], to_ip: Ipv4Addr) -> Vec<u8> {
    arp_frame(ARP_REPLY, from_mac, from_ip, to_mac, to_mac, to_ip)
}

fn arp_request(from_mac: [u8; 6], from_ip: Ipv4Addr, about: Ipv4Addr) -> Vec<u8> {
    arp_frame(ARP_REQUEST, from_mac, from_ip, BROADCAST_MAC, [0; 6], about)
}

/// So that a host knows where the other is, as if it had asked.
fn teach_arp(host: &mut Host, mac: [u8; 6], ip: Ipv4Addr) {
    host.give(arp_request(mac, ip, host.net.ipv4(0).unwrap().address));
    host.take_sent();
}

fn parse_v4(frame: &[u8]) -> (Ethernet<'_>, Ipv4<'_>) {
    let ethernet = Ethernet::parse(frame).unwrap();
    assert_eq!(ethernet.ethertype, ETHERTYPE_IPV4);
    (ethernet, Ipv4::parse(ethernet.payload).unwrap())
}

// ARP.

#[test]
fn arp_requests_for_us_get_an_answer_and_teach_us() {
    let mut host = Host::v4(MAC_A, IP_A);
    host.give(arp_request(MAC_B, IP_B, IP_A));
    let sent = host.take_sent_v4();
    assert_eq!(sent.len(), 1);
    let frame = Ethernet::parse(&sent[0]).unwrap();
    assert_eq!(frame.dst, MAC_B);
    assert_eq!(frame.src, MAC_A);
    let arp = Arp::parse(frame.payload).unwrap();
    assert_eq!(arp.operation, ARP_REPLY);
    assert_eq!(arp.sender_mac, MAC_A);
    assert_eq!(arp.sender_ip, IP_A);
    assert_eq!(arp.target_mac, MAC_B);
    assert_eq!(arp.target_ip, IP_B);
    assert_eq!(host.net.neighbour_v4(0, IP_B), Some(MAC_B));
}

#[test]
fn arp_for_someone_else_gets_nothing_and_teaches_nothing() {
    let mut host = Host::v4(MAC_A, IP_A);
    host.give(arp_request(MAC_B, IP_B, GATEWAY));
    assert!(host.take_sent_v4().is_empty());
    assert_eq!(host.net.neighbour_v4(0, IP_B), None);
}

#[test]
fn a_flood_of_arp_for_others_cant_fill_the_table() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    for last in 0..=255u8 {
        let mut mac = MAC_B;
        mac[4] = last;
        host.give(arp_request(mac, Ipv4Addr::new(192, 168, 2, last), GATEWAY));
    }
    assert_eq!(host.net.neighbour_v4(0, IP_B), Some(MAC_B));
}

#[test]
fn someone_claiming_our_address_is_not_believed() {
    let mut host = Host::v4(MAC_A, IP_A);
    host.give(arp_reply(MAC_B, IP_A, MAC_A, IP_A));
    assert_eq!(host.net.neighbour_v4(0, IP_A), None);
}

#[test]
fn an_arp_sender_with_a_multicast_mac_is_ignored() {
    let mut host = Host::v4(MAC_A, IP_A);
    let mut multicast = MAC_B;
    multicast[0] |= 1;
    let mut frame = arp_request(multicast, IP_B, IP_A);
    frame[6..12].copy_from_slice(&MAC_B);
    host.give(frame);
    assert!(host.take_sent_v4().is_empty());
    assert_eq!(host.net.neighbour_v4(0, IP_B), None);
}

#[test]
fn sending_waits_for_arp_and_goes_when_the_answer_comes() {
    let mut host = Host::v4(MAC_A, IP_A);
    let udp = host.net.udp_open().unwrap();
    host.net.udp_bind(udp, sa(Ipv4Addr::UNSPECIFIED, 1234)).unwrap();
    host.net.udp_send(udp, Some(sa(IP_B, 99)), b"hello").unwrap();
    host.poll();
    let sent = host.take_sent_v4();
    assert_eq!(sent.len(), 1);
    let frame = Ethernet::parse(&sent[0]).unwrap();
    assert_eq!(frame.dst, BROADCAST_MAC);
    assert_eq!(frame.ethertype, ETHERTYPE_ARP);
    assert_eq!(Arp::parse(frame.payload).unwrap().target_ip, IP_B);
    // Not again while it's waiting.
    host.poll();
    assert!(host.take_sent_v4().is_empty());
    host.give(arp_reply(MAC_B, IP_B, MAC_A, IP_A));
    let sent = host.take_sent_v4();
    assert_eq!(sent.len(), 1);
    let (ethernet, ip) = parse_v4(&sent[0]);
    assert_eq!(ethernet.dst, MAC_B);
    assert_eq!((ip.src, ip.dst, ip.protocol), (IP_A, IP_B, PROTO_UDP));
    let parsed = Udp::parse(ip.payload, IpAddr::V4(IP_A), IpAddr::V4(IP_B)).unwrap();
    assert_eq!((parsed.src_port, parsed.dst_port), (1234, 99));
    assert_eq!(parsed.payload, b"hello");
}

#[test]
fn a_neighbour_that_never_answers_gets_given_up_on_and_the_sender_hears() {
    let mut host = Host::v4(MAC_A, IP_A);
    let udp = host.net.udp_open().unwrap();
    host.net.udp_send(udp, Some(sa(IP_B, 99)), b"hello").unwrap();
    host.poll();
    assert_eq!(host.take_sent_v4().len(), 1);
    for second in 1..=3 {
        host.now = second * 1000;
        host.poll();
    }
    assert!(host.net.udp_readiness(udp).failed);
    assert_eq!(host.net.stats().udp_undeliverable, 1);
    assert_eq!(
        host.net.udp_send(udp, Some(sa(IP_B, 99)), b"x"),
        Err(SocketError::TimedOut)
    );
    // Hearing about it once.
    assert_eq!(host.net.udp_send(udp, Some(sa(IP_B, 99)), b"x"), Ok(()));
}

#[test]
fn off_link_addresses_go_through_the_gateway() {
    let mut host = Host::v4(MAC_A, IP_A);
    let udp = host.net.udp_open().unwrap();
    host.net.udp_send(udp, Some(sa(FAR, 99)), b"hello").unwrap();
    host.poll();
    let sent = host.take_sent_v4();
    assert_eq!(
        Arp::parse(Ethernet::parse(&sent[0]).unwrap().payload)
            .unwrap()
            .target_ip,
        GATEWAY
    );
    let gateway_mac = [2, 0, 0, 0, 0, 1];
    host.give(arp_reply(gateway_mac, GATEWAY, MAC_A, IP_A));
    let sent = host.take_sent_v4();
    let (ethernet, ip) = parse_v4(&sent[0]);
    assert_eq!(ethernet.dst, gateway_mac);
    assert_eq!(ip.dst, FAR);
}

#[test]
fn broadcasts_go_to_everyone_with_no_arp() {
    let mut host = Host::v4(MAC_A, IP_A);
    let udp = host.net.udp_open().unwrap();
    for dst in [Ipv4Addr::BROADCAST, Ipv4Addr::new(192, 168, 1, 255)] {
        host.net.udp_send(udp, Some(sa(dst, 99)), b"all").unwrap();
        host.poll();
        let sent = host.take_sent_v4();
        assert_eq!(sent.len(), 1);
        let (ethernet, ip) = parse_v4(&sent[0]);
        assert_eq!(ethernet.dst, BROADCAST_MAC);
        assert_eq!(ip.dst, dst);
    }
}

#[test]
fn with_no_address_theres_no_route() {
    let mut host = Host::bare(MAC_A);
    let tcp = host.net.tcp_open().unwrap();
    assert_eq!(host.net.tcp_connect(tcp, sa(IP_B, 80)), Err(SocketError::NoRoute));
    let udp = host.net.udp_open().unwrap();
    host.net.udp_send(udp, Some(sa(IP_B, 80)), b"x").unwrap();
    host.poll();
    assert!(host.net.udp_readiness(udp).failed);
}

// IPv4 and ICMP.

#[test]
fn a_ping_gets_an_answer_with_its_data() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let mut icmp = vec![0; ICMP_HEADER + 32];
    icmp[ICMP_HEADER..].copy_from_slice(&[0x5a; 32]);
    write_icmp(&mut icmp, ICMP_ECHO_REQUEST, 0, [1, 2, 3, 4], None);
    host.give(eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &ipv4(IP_B, IP_A, PROTO_ICMP, &icmp)));
    let sent = host.take_sent_v4();
    assert_eq!(sent.len(), 1);
    let (_, ip) = parse_v4(&sent[0]);
    assert_eq!((ip.src, ip.dst, ip.protocol), (IP_A, IP_B, PROTO_ICMP));
    let reply = Icmp::parse_v4(ip.payload).unwrap();
    assert_eq!((reply.kind, reply.code, reply.rest), (ICMP_ECHO_REPLY, 0, [1, 2, 3, 4]));
    assert_eq!(reply.payload, [0x5a; 32]);
}

#[test]
fn a_ping_to_a_broadcast_address_gets_nothing() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let mut icmp = vec![0; ICMP_HEADER + 4];
    write_icmp(&mut icmp, ICMP_ECHO_REQUEST, 0, [0; 4], None);
    for dst in [Ipv4Addr::BROADCAST, Ipv4Addr::new(192, 168, 1, 255)] {
        host.give(eth(
            BROADCAST_MAC,
            MAC_B,
            ETHERTYPE_IPV4,
            &ipv4(IP_B, dst, PROTO_ICMP, &icmp),
        ));
        assert!(host.take_sent_v4().is_empty(), "{dst}");
    }
}

#[test]
fn pinging_someone_works_and_only_their_answer_counts() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let ping = host.net.ping_start(IpAddr::V4(IP_B), 16).unwrap();
    host.poll();
    let sent = host.take_sent_v4();
    let (_, ip) = parse_v4(&sent[0]);
    let request = Icmp::parse_v4(ip.payload).unwrap();
    assert_eq!(request.kind, ICMP_ECHO_REQUEST);
    assert_eq!(host.net.ping_result(ping), None);
    let answer = |payload: &[u8], rest: [u8; 4], from: Ipv4Addr| {
        let mut icmp = vec![0; ICMP_HEADER];
        icmp.extend_from_slice(payload);
        write_icmp(&mut icmp, ICMP_ECHO_REPLY, 0, rest, None);
        eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &ipv4(from, IP_A, PROTO_ICMP, &icmp))
    };
    host.now = 7;
    // The wrong identifier, the wrong data, and someone else.
    host.give(answer(request.payload, [9, 9, 9, 9], IP_B));
    host.give(answer(&[0; 16], request.rest, IP_B));
    host.give(answer(request.payload, request.rest, GATEWAY));
    assert_eq!(host.net.ping_result(ping), None);
    host.give(answer(request.payload, request.rest, IP_B));
    assert_eq!(host.net.ping_result(ping), Some(7));
    assert_eq!(host.net.ping_result(ping), None, "it's been used");
}

#[test]
fn packets_for_someone_else_are_ignored() {
    let mut host = Host::v4(MAC_A, IP_A);
    let udp = host.net.udp_open().unwrap();
    host.net.udp_bind(udp, sa(Ipv4Addr::UNSPECIFIED, 53)).unwrap();
    let data = udp4(IP_B, GATEWAY, 1, 53, b"x");
    // The right MAC, the wrong address.
    host.give(eth(
        MAC_A,
        MAC_B,
        ETHERTYPE_IPV4,
        &ipv4(IP_B, GATEWAY, PROTO_UDP, &data),
    ));
    // The right address, the wrong MAC.
    let data = udp4(IP_B, IP_A, 1, 53, b"x");
    host.give(eth([2; 6], MAC_B, ETHERTYPE_IPV4, &ipv4(IP_B, IP_A, PROTO_UDP, &data)));
    assert_eq!(host.net.udp_recv(udp, &mut [0; 8]), Err(SocketError::WouldBlock));
    assert_eq!(host.net.stats().not_for_us, 2);
}

#[test]
fn impossible_sources_are_dropped() {
    let mut host = Host::v4(MAC_A, IP_A);
    let udp = host.net.udp_open().unwrap();
    host.net.udp_bind(udp, sa(Ipv4Addr::UNSPECIFIED, 53)).unwrap();
    for src in [
        Ipv4Addr::BROADCAST,
        Ipv4Addr::new(224, 0, 0, 1),
        Ipv4Addr::LOCALHOST,
        IP_A,
    ] {
        let data = udp4(src, IP_A, 1, 53, b"x");
        host.give(eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &ipv4(src, IP_A, PROTO_UDP, &data)));
        assert_eq!(
            host.net.udp_recv(udp, &mut [0; 8]),
            Err(SocketError::WouldBlock),
            "{src}"
        );
    }
    // A frame claiming to come from us, or from a group.
    let data = udp4(IP_B, IP_A, 1, 53, b"x");
    host.give(eth(MAC_A, MAC_A, ETHERTYPE_IPV4, &ipv4(IP_B, IP_A, PROTO_UDP, &data)));
    let mut group = MAC_B;
    group[0] |= 1;
    host.give(eth(MAC_A, group, ETHERTYPE_IPV4, &ipv4(IP_B, IP_A, PROTO_UDP, &data)));
    assert_eq!(host.net.udp_recv(udp, &mut [0; 8]), Err(SocketError::WouldBlock));
}

#[test]
fn a_closed_port_gets_an_icmp_error_quoting_the_packet() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let data = udp4(IP_B, IP_A, 1000, 2000, b"knock");
    let packet = ipv4(IP_B, IP_A, PROTO_UDP, &data);
    host.give(eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &packet));
    let sent = host.take_sent_v4();
    assert_eq!(sent.len(), 1);
    let (_, ip) = parse_v4(&sent[0]);
    let icmp = Icmp::parse_v4(ip.payload).unwrap();
    assert_eq!((icmp.kind, icmp.code), (ICMP_UNREACHABLE, ICMP_PORT_UNREACHABLE));
    assert_eq!(*icmp.payload, packet[..IPV4_HEADER + 8]);
}

#[test]
fn a_protocol_nobody_knows_gets_an_icmp_error() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    host.give(eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &ipv4(IP_B, IP_A, 200, b"what")));
    let sent = host.take_sent_v4();
    let (_, ip) = parse_v4(&sent[0]);
    let icmp = Icmp::parse_v4(ip.payload).unwrap();
    assert_eq!((icmp.kind, icmp.code), (ICMP_UNREACHABLE, ICMP_PROTOCOL_UNREACHABLE));
}

#[test]
fn broadcasts_to_a_closed_port_get_nothing() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let data = udp4(IP_B, Ipv4Addr::BROADCAST, 1000, 2000, b"knock");
    host.give(eth(
        BROADCAST_MAC,
        MAC_B,
        ETHERTYPE_IPV4,
        &ipv4(IP_B, Ipv4Addr::BROADCAST, PROTO_UDP, &data),
    ));
    assert!(host.take_sent_v4().is_empty());
}

#[test]
fn errors_are_limited_per_second() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let data = udp4(IP_B, IP_A, 1000, 2000, b"knock");
    let frame = eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &ipv4(IP_B, IP_A, PROTO_UDP, &data));
    for _ in 0..100 {
        host.give(frame.clone());
    }
    assert_eq!(host.take_sent_v4().len(), ICMP_ERRORS_PER_SECOND as usize);
    assert_eq!(host.net.stats().icmp_errors_limited, 100 - ICMP_ERRORS_PER_SECOND);
    host.now += 1000;
    host.give(frame);
    assert_eq!(host.take_sent_v4().len(), 1);
}

// Fragments.

#[test]
fn fragments_come_in_as_one_datagram() {
    let mut host = Host::v4(MAC_A, IP_A);
    let udp = host.net.udp_open().unwrap();
    host.net.udp_bind(udp, sa(Ipv4Addr::UNSPECIFIED, 53)).unwrap();
    let data: Vec<u8> = (0..2000).map(|i| i as u8).collect();
    let whole = udp4(IP_B, IP_A, 1, 53, &data);
    // Out of order.
    let second = ipv4_full(IP_B, IP_A, PROTO_UDP, 7, false, 1480, &whole[1480..]);
    host.give(eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &second));
    assert_eq!(host.net.udp_recv(udp, &mut [0; 8]), Err(SocketError::WouldBlock));
    let first = ipv4_full(IP_B, IP_A, PROTO_UDP, 7, true, 0, &whole[..1480]);
    host.give(eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &first));
    let mut out = vec![0; 3000];
    assert_eq!(host.net.udp_recv(udp, &mut out), Ok((2000, sa(IP_B, 1))));
    assert_eq!(out[..2000], data);
    assert_eq!(host.net.stats().reassembled, 1);
}

#[test]
fn a_long_datagram_goes_out_in_fragments_that_a_host_can_put_back() {
    let mut a = Host::v4(MAC_A, IP_A);
    teach_arp(&mut a, MAC_B, IP_B);
    let udp = a.net.udp_open().unwrap();
    let data: Vec<u8> = (0..3500).map(|i| (i % 251) as u8).collect();
    a.net.udp_send(udp, Some(sa(IP_B, 53)), &data).unwrap();
    a.poll();
    let sent = a.take_sent_v4();
    assert_eq!(sent.len(), 3);
    for frame in &sent {
        assert!(frame.len() <= MAX_FRAME);
        let (_, ip) = parse_v4(frame);
        assert!(ip.is_fragment());
    }
    let mut b = Host::v4(MAC_B, IP_B);
    let receiver = b.net.udp_open().unwrap();
    b.net.udp_bind(receiver, sa(Ipv4Addr::UNSPECIFIED, 53)).unwrap();
    for frame in sent {
        b.give(frame);
    }
    let mut out = vec![0; 4096];
    let (length, from) = b.net.udp_recv(receiver, &mut out).unwrap();
    assert_eq!(length, 3500);
    assert_eq!(from.ip(), IpAddr::V4(IP_A));
    assert_eq!(out[..3500], data);
}

// UDP.

#[test]
fn a_bound_socket_gets_its_datagrams_and_a_full_one_loses_them() {
    let mut host = Host::v4(MAC_A, IP_A);
    let udp = host.net.udp_open().unwrap();
    host.net.udp_bind(udp, sa(Ipv4Addr::UNSPECIFIED, 53)).unwrap();
    assert!(!host.net.udp_readiness(udp).readable);
    let payload = vec![7; 1000];
    let frame = eth(
        MAC_A,
        MAC_B,
        ETHERTYPE_IPV4,
        &ipv4(IP_B, IP_A, PROTO_UDP, &udp4(IP_B, IP_A, 1, 53, &payload)),
    );
    for _ in 0..10 {
        host.give(frame.clone());
    }
    assert!(host.net.udp_readiness(udp).readable);
    assert_eq!(host.net.stats().udp_queue_full, 6);
    let mut out = vec![0; 2000];
    for _ in 0..4 {
        assert_eq!(host.net.udp_recv(udp, &mut out), Ok((1000, sa(IP_B, 1))));
    }
    assert_eq!(host.net.udp_recv(udp, &mut out), Err(SocketError::WouldBlock));
}

#[test]
fn a_bad_checksum_loses_the_datagram() {
    let mut host = Host::v4(MAC_A, IP_A);
    let udp = host.net.udp_open().unwrap();
    host.net.udp_bind(udp, sa(Ipv4Addr::UNSPECIFIED, 53)).unwrap();
    let mut data = udp4(IP_B, IP_A, 1, 53, b"hello");
    data[9] ^= 1;
    host.give(eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &ipv4(IP_B, IP_A, PROTO_UDP, &data)));
    assert_eq!(host.net.udp_recv(udp, &mut [0; 8]), Err(SocketError::WouldBlock));
    assert_eq!(host.net.stats().malformed, 1);
}

#[test]
fn a_connected_socket_only_hears_from_who_it_is_connected_to() {
    let mut host = Host::v4(MAC_A, IP_A);
    let udp = host.net.udp_open().unwrap();
    host.net.udp_bind(udp, sa(Ipv4Addr::UNSPECIFIED, 53)).unwrap();
    host.net.udp_connect(udp, sa(IP_B, 1)).unwrap();
    let from = |ip, port| {
        eth(
            MAC_A,
            MAC_B,
            ETHERTYPE_IPV4,
            &ipv4(ip, IP_A, PROTO_UDP, &udp4(ip, IP_A, port, 53, b"x")),
        )
    };
    host.give(from(GATEWAY, 1));
    host.give(from(IP_B, 2));
    assert_eq!(host.net.udp_recv(udp, &mut [0; 8]), Err(SocketError::WouldBlock));
    host.give(from(IP_B, 1));
    assert_eq!(host.net.udp_recv(udp, &mut [0; 8]), Ok((1, sa(IP_B, 1))));
}

#[test]
fn ports_can_only_be_had_once() {
    let mut host = Host::v4(MAC_A, IP_A);
    let first = host.net.udp_open().unwrap();
    let second = host.net.udp_open().unwrap();
    host.net.udp_bind(first, sa(Ipv4Addr::UNSPECIFIED, 53)).unwrap();
    assert_eq!(
        host.net.udp_bind(second, sa(Ipv4Addr::UNSPECIFIED, 53)),
        Err(SocketError::AddressInUse)
    );
    host.net.udp_close(first, 0).unwrap();
    host.net.udp_bind(second, sa(Ipv4Addr::UNSPECIFIED, 53)).unwrap();
}

#[test]
fn port_zero_picks_a_free_ephemeral_one() {
    let mut host = Host::v4(MAC_A, IP_A);
    let mut seen = Vec::new();
    for _ in 0..4 {
        let udp = host.net.udp_open().unwrap();
        host.net.udp_bind(udp, sa(Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let port = host.net.udp_local_port(udp).unwrap();
        assert!(port >= EPHEMERAL_START);
        assert!(!seen.contains(&port));
        seen.push(port);
    }
}

#[test]
fn sockets_run_out_with_an_error_and_come_back() {
    let mut host = Host::v4(MAC_A, IP_A);
    let all: Vec<_> = (0..4).map(|_| host.net.udp_open().unwrap()).collect();
    assert_eq!(host.net.udp_open(), Err(SocketError::NoSockets));
    host.net.udp_close(all[0], 0).unwrap();
    assert!(host.net.udp_open().is_ok());
    assert_eq!(host.net.udp_close(UdpHandle(99), 0), Err(SocketError::BadHandle));
}

#[test]
fn a_datagram_can_be_too_long_to_send() {
    let mut host = Host::v4(MAC_A, IP_A);
    let udp = host.net.udp_open().unwrap();
    assert_eq!(
        host.net.udp_send(udp, Some(sa(IP_B, 1)), &[0; 5000]),
        Err(SocketError::TooLong)
    );
    assert_eq!(host.net.udp_send(udp, None, b"x"), Err(SocketError::NotConnected));
}

#[test]
fn a_busy_device_only_delays_a_datagram() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let udp = host.net.udp_open().unwrap();
    host.net.udp_send(udp, Some(sa(IP_B, 1)), b"later").unwrap();
    host.link.busy = true;
    assert!(host.poll().blocked);
    assert!(!host.net.udp_sent_all(udp));
    host.link.busy = false;
    assert!(!host.poll().blocked);
    assert_eq!(host.take_sent_v4().len(), 1);
    assert!(host.net.udp_sent_all(udp));
}

// A flood.

#[test]
fn a_poll_takes_no_more_than_its_budget_and_says_theres_more() {
    let mut host = Host::v4(MAC_A, IP_A);
    let frame = eth(
        MAC_A,
        MAC_B,
        ETHERTYPE_IPV4,
        &ipv4(IP_B, IP_A, PROTO_UDP, &udp4(IP_B, IP_A, 1, 53, b"x")),
    );
    for _ in 0..1000 {
        host.link.incoming.push_back(frame.clone());
    }
    let report = host.poll();
    assert_eq!(report.received, BUDGET);
    assert!(report.more);
    assert_eq!(host.link.incoming.len(), 1000 - BUDGET);
    let mut polls = 1;
    while host.poll().received != 0 {
        polls += 1;
    }
    assert!(polls >= 1000 / BUDGET);
    assert_eq!(host.net.stats().frames_in, 1000);
}

// TCP, against a far end written out by hand.

fn seg(seq: u32, ack: u32, flags: u8) -> TcpWrite {
    TcpWrite {
        src_port: 5000,
        dst_port: 80,
        seq,
        ack,
        flags,
        window: 4096,
        mss: None,
    }
}

fn give_tcp(host: &mut Host, header: TcpWrite, data: &[u8]) {
    let packet = ipv4(IP_B, IP_A, PROTO_TCP, &tcp4(IP_B, IP_A, header, data));
    host.give(eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &packet));
}

fn sent_tcp(frame: &[u8]) -> (u32, u32, u8, Vec<u8>) {
    let (_, ip) = parse_v4(frame);
    assert_eq!(ip.protocol, PROTO_TCP);
    let segment = Tcp::parse(ip.payload, IpAddr::V4(ip.src), IpAddr::V4(ip.dst)).expect("a right checksum");
    (segment.seq, segment.ack, segment.flags, segment.payload.to_vec())
}

fn listening_on_80(host: &mut Host) -> TcpHandle {
    let listener = host.net.tcp_open().unwrap();
    host.net.tcp_bind(listener, sa(Ipv4Addr::UNSPECIFIED, 80)).unwrap();
    host.net.tcp_listen(listener, 2).unwrap();
    listener
}

/// Gets connected to the far end at IP_B:5000 from the listener, and says its next sequence number.
fn accept_one(host: &mut Host, listener: TcpHandle) -> (TcpHandle, u32) {
    give_tcp(host, seg(1000, 0, TCP_SYN), &[]);
    let sent = host.take_sent_v4();
    let (seq, ack, flags, _) = sent_tcp(sent.last().unwrap());
    assert_eq!((ack, flags), (1001, TCP_SYN | TCP_ACK));
    assert_eq!(host.net.tcp_accept(listener), Err(SocketError::WouldBlock));
    give_tcp(host, seg(1001, seq.wrapping_add(1), TCP_ACK), &[]);
    assert!(host.net.tcp_readiness(listener).readable);
    (host.net.tcp_accept(listener).unwrap(), seq.wrapping_add(1))
}

#[test]
fn nothing_listening_gets_a_reset() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    give_tcp(&mut host, seg(1000, 0, TCP_SYN), &[]);
    let sent = host.take_sent_v4();
    assert_eq!(sent.len(), 1);
    let (seq, ack, flags, _) = sent_tcp(&sent[0]);
    assert_eq!((seq, ack, flags), (0, 1001, TCP_RST | TCP_ACK));
    assert_eq!(host.net.stats().resets_sent, 1);
    // A reset itself never gets a reset.
    give_tcp(&mut host, seg(1000, 0, TCP_RST), &[]);
    assert!(host.take_sent_v4().is_empty());
}

#[test]
fn a_connection_is_accepted_and_carries_data_both_ways() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let listener = listening_on_80(&mut host);
    let (stream, seq) = accept_one(&mut host, listener);
    assert_eq!(host.net.tcp_remote(stream), Some(sa(IP_B, 5000)));
    give_tcp(&mut host, seg(1001, seq, TCP_ACK | TCP_PSH), b"request");
    let mut out = [0; 16];
    assert_eq!(host.net.tcp_recv(stream, &mut out), Ok(7));
    assert_eq!(&out[..7], b"request");
    assert_eq!(host.net.tcp_send(stream, b"response"), Ok(8));
    host.poll();
    let sent = host.take_sent_v4();
    let (out_seq, out_ack, _, data) = sent_tcp(sent.last().unwrap());
    assert_eq!((out_seq, out_ack), (seq, 1008));
    assert_eq!(data, b"response");
}

#[test]
fn a_full_backlog_turns_away_new_connections_and_half_open_ones_go_by_themselves() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let listener = listening_on_80(&mut host);
    let mut syn = seg(1000, 0, TCP_SYN);
    for port in 0..50 {
        syn.src_port = 5000 + port;
        give_tcp(&mut host, syn, &[]);
    }
    // Two get an answer, as the backlog is that long.
    assert_eq!(host.take_sent_v4().len(), 2);
    assert_eq!(host.net.stats().tcp_refused_syn, 48);
    assert_eq!(host.net.tcp_in_use(), 3);
    // And they go, in the end, if nothing more comes of them, leaving room for someone real.
    for second in 1..30 {
        host.now = second * 1000;
        host.poll();
    }
    assert_eq!(host.net.tcp_in_use(), 1);
    host.take_sent_v4();
    syn.src_port = 6000;
    give_tcp(&mut host, syn, &[]);
    assert_eq!(host.net.stats().tcp_refused_syn, 48);
    let (seq, _, flags, _) = sent_tcp(host.take_sent_v4().last().unwrap());
    assert_eq!(flags, TCP_SYN | TCP_ACK);
    let mut ack = seg(1001, seq.wrapping_add(1), TCP_ACK);
    ack.src_port = 6000;
    give_tcp(&mut host, ack, &[]);
    assert!(host.net.tcp_accept(listener).is_ok());
}

#[test]
fn a_connection_reset_before_being_accepted_frees_its_socket() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let listener = listening_on_80(&mut host);
    give_tcp(&mut host, seg(1000, 0, TCP_SYN), &[]);
    let (seq, ..) = sent_tcp(host.take_sent_v4().last().unwrap());
    give_tcp(&mut host, seg(1001, seq.wrapping_add(1), TCP_ACK), &[]);
    give_tcp(&mut host, seg(1001, 0, TCP_RST), &[]);
    assert_eq!(host.net.tcp_in_use(), 1);
    assert_eq!(host.net.tcp_accept(listener), Err(SocketError::WouldBlock));
}

#[test]
fn an_ack_for_a_listener_gets_a_reset_with_its_number() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let _listener = listening_on_80(&mut host);
    give_tcp(&mut host, seg(1000, 7777, TCP_ACK), &[]);
    let (seq, _, flags, _) = sent_tcp(host.take_sent_v4().last().unwrap());
    assert_eq!((seq, flags), (7777, TCP_RST));
}

#[test]
fn a_tcp_segment_to_a_broadcast_address_does_nothing() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let _listener = listening_on_80(&mut host);
    let dst = Ipv4Addr::new(192, 168, 1, 255);
    let packet = ipv4(IP_B, dst, PROTO_TCP, &tcp4(IP_B, dst, seg(1000, 0, TCP_SYN), &[]));
    host.give(eth(BROADCAST_MAC, MAC_B, ETHERTYPE_IPV4, &packet));
    assert!(host.take_sent_v4().is_empty());
}

#[test]
fn a_bad_tcp_checksum_does_nothing() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let _listener = listening_on_80(&mut host);
    let mut segment = tcp4(IP_B, IP_A, seg(1000, 0, TCP_SYN), &[]);
    segment[16] ^= 1;
    host.give(eth(
        MAC_A,
        MAC_B,
        ETHERTYPE_IPV4,
        &ipv4(IP_B, IP_A, PROTO_TCP, &segment),
    ));
    assert!(host.take_sent_v4().is_empty());
    assert_eq!(host.net.stats().malformed, 1);
}

#[test]
fn closing_a_socket_lets_it_finish_and_then_frees_it() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let listener = listening_on_80(&mut host);
    let (stream, seq) = accept_one(&mut host, listener);
    assert_eq!(host.net.tcp_send(stream, b"last words"), Ok(10));
    host.net.tcp_close(stream, host.now).unwrap();
    assert_eq!(host.net.tcp_send(stream, b"x"), Err(SocketError::BadHandle));
    host.poll();
    let (out_seq, _, flags, data) = sent_tcp(host.take_sent_v4().last().unwrap());
    assert_eq!(data, b"last words");
    assert_ne!(flags & TCP_FIN, 0);
    assert_eq!(out_seq, seq);
    assert_eq!(host.net.tcp_in_use(), 2);
    give_tcp(&mut host, seg(1001, seq.wrapping_add(11), TCP_ACK | TCP_FIN), &[]);
    host.poll();
    assert_eq!(host.net.tcp_in_use(), 2, "in TIME-WAIT");
    host.now += tcp::TIME_WAIT_MS;
    host.poll();
    assert_eq!(host.net.tcp_in_use(), 1);
}

#[test]
fn a_socket_in_time_wait_with_nobody_holding_it_can_be_taken_when_theres_nothing_else() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let listener = listening_on_80(&mut host);
    let (stream, seq) = accept_one(&mut host, listener);
    host.net.tcp_close(stream, host.now).unwrap();
    host.poll();
    give_tcp(&mut host, seg(1001, seq.wrapping_add(1), TCP_ACK | TCP_FIN), &[]);
    assert_eq!(host.net.tcp_in_use(), 2);
    // Use all the rest, with one still in TIME-WAIT.
    for _ in 0..4 {
        host.net.tcp_open().unwrap();
    }
    assert_eq!(host.net.tcp_in_use(), 6);
    host.net.tcp_open().unwrap();
    // Which is the last there can be.
    assert_eq!(host.net.tcp_open(), Err(SocketError::NoSockets));
}

#[test]
fn a_new_connection_to_the_same_port_isnt_confused_with_an_old_one() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let listener = listening_on_80(&mut host);
    let (_first, _) = accept_one(&mut host, listener);
    let mut syn = seg(9000, 0, TCP_SYN);
    syn.src_port = 5001;
    give_tcp(&mut host, syn, &[]);
    let (seq, ack, flags, _) = sent_tcp(host.take_sent_v4().last().unwrap());
    assert_eq!((ack, flags), (9001, TCP_SYN | TCP_ACK));
    let mut third = seg(9001, seq.wrapping_add(1), TCP_ACK);
    third.src_port = 5001;
    give_tcp(&mut host, third, &[]);
    let second = host.net.tcp_accept(listener).unwrap();
    assert_eq!(host.net.tcp_remote(second), Some(sa(IP_B, 5001)));
}

#[test]
fn closing_a_listener_gets_rid_of_those_not_yet_accepted() {
    let mut host = Host::v4(MAC_A, IP_A);
    teach_arp(&mut host, MAC_B, IP_B);
    let listener = listening_on_80(&mut host);
    give_tcp(&mut host, seg(1000, 0, TCP_SYN), &[]);
    host.take_sent_v4();
    assert_eq!(host.net.tcp_in_use(), 2);
    host.net.tcp_close(listener, 0).unwrap();
    host.poll();
    let sent = host.take_sent_v4();
    let (_, _, flags, _) = sent_tcp(sent.last().unwrap());
    assert_ne!(flags & TCP_RST, 0);
    assert_eq!(host.net.tcp_in_use(), 0);
}

#[test]
fn connecting_with_no_answer_to_arp_fails_and_says_so() {
    let mut host = Host::v4(MAC_A, IP_A);
    let tcp = host.net.tcp_open().unwrap();
    host.net.tcp_connect(tcp, sa(IP_B, 80)).unwrap();
    host.poll();
    for second in 1..5 {
        host.now = second * 1000;
        host.poll();
    }
    assert_eq!(host.net.tcp_state(tcp), Some(TcpState::Closed));
    assert_eq!(host.net.tcp_error(tcp), Some(TcpError::TimedOut));
    assert!(host.net.tcp_readiness(tcp).failed);
}

#[test]
fn connecting_nowhere_real_is_refused_at_once() {
    let mut host = Host::v4(MAC_A, IP_A);
    let tcp = host.net.tcp_open().unwrap();
    for remote in [
        sa(Ipv4Addr::UNSPECIFIED, 80),
        sa(Ipv4Addr::BROADCAST, 80),
        sa(Ipv4Addr::new(224, 0, 0, 1), 80),
        sa(IP_B, 0),
    ] {
        assert_eq!(host.net.tcp_connect(tcp, remote), Err(SocketError::NoRoute), "{remote}");
    }
}

#[test]
fn initial_sequence_numbers_differ_by_connection_and_by_secret() {
    let a = Host::v4(MAC_A, IP_A);
    let b = Host::v4(MAC_B, IP_A);
    let (x, y) = (IpAddr::V4(IP_A), IpAddr::V4(IP_B));
    let base = a.net.initial_sequence(x, 1, y, 2);
    assert_ne!(base, a.net.initial_sequence(x, 3, y, 2));
    assert_ne!(base, a.net.initial_sequence(x, 1, y, 4));
    assert_ne!(base, a.net.initial_sequence(y, 1, x, 2));
    assert_ne!(base, b.net.initial_sequence(x, 1, y, 2));
    assert_eq!(base, a.net.initial_sequence(x, 1, y, 2));
}

#[test]
fn siphash_gives_the_answers_of_its_reference() {
    // SipHash-2-4 with the reference's key 000102...0f, from its test vectors, for 8 bytes and none.
    let key = [0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908];
    assert_eq!(siphash(key, &[0x0706_0504_0302_0100]), 0x93f5_f579_9a93_2462);
    assert_eq!(siphash(key, &[]), 0x726f_db47_dd0e_0e31);
}

// IPv6.

fn ll(mac: [u8; 6]) -> Ipv6Addr {
    ipv6_link_local(mac)
}

fn ipv6_packet(src: Ipv6Addr, dst: Ipv6Addr, next: u8, hop: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0; IPV6_HEADER];
    out.extend_from_slice(payload);
    write_ipv6(&mut out, src, dst, next, hop, payload.len());
    out
}

fn icmp6(src: Ipv6Addr, dst: Ipv6Addr, kind: u8, rest: [u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = vec![0; ICMP_HEADER];
    out.extend_from_slice(body);
    write_icmp(&mut out, kind, 0, rest, Some((src, dst)));
    ipv6_packet(src, dst, PROTO_ICMPV6, NDP_HOP_LIMIT, &out)
}

fn ready_v6(mac: [u8; 6]) -> Host {
    let mut host = Host::bare(mac);
    host.poll();
    host.now += DAD_WAIT_MS;
    host.poll();
    assert!(host.net.has_ipv6(0, ll(mac)));
    host.take_sent();
    host
}

fn sent_icmp6(frame: &[u8]) -> (Ipv6Addr, Ipv6Addr, u8, [u8; 4], Vec<u8>) {
    let ethernet = Ethernet::parse(frame).unwrap();
    assert_eq!(ethernet.ethertype, ETHERTYPE_IPV6);
    let ip = Ipv6::parse(ethernet.payload).unwrap();
    assert_eq!(ip.next_header, PROTO_ICMPV6);
    let icmp = Icmp::parse_v6(ip.payload, ip.src, ip.dst).expect("a right checksum");
    (ip.src, ip.dst, icmp.kind, icmp.rest, icmp.payload.to_vec())
}

#[test]
fn a_link_local_address_gets_checked_first_then_used() {
    let mut host = Host::bare(MAC_A);
    let address = ll(MAC_A);
    assert!(!host.net.has_ipv6(0, address));
    host.poll();
    let sent = host.take_sent();
    let (src, dst, kind, _, body) = sent_icmp6(&sent[0]);
    assert_eq!(
        (src, dst, kind),
        (Ipv6Addr::UNSPECIFIED, solicited_node(address), NDP_NS)
    );
    assert_eq!(body, address.octets());
    assert_eq!(
        Ethernet::parse(&sent[0]).unwrap().dst,
        ipv6_multicast_mac(solicited_node(address))
    );
    assert!(!host.net.has_ipv6(0, address));
    host.now = DAD_WAIT_MS - 1;
    host.poll();
    assert!(!host.net.has_ipv6(0, address));
    host.now = DAD_WAIT_MS;
    host.poll();
    assert!(host.net.has_ipv6(0, address));
    // And then, with an address, it asks about routers.
    let sent = host.take_sent();
    let (src, dst, kind, _, _) = sent_icmp6(sent.last().unwrap());
    assert_eq!((src, dst, kind), (address, ALL_ROUTERS, NDP_RS));
}

#[test]
fn someone_already_having_the_address_makes_it_unusable() {
    let mut host = Host::bare(MAC_A);
    let address = ll(MAC_A);
    host.poll();
    let mut body = address.octets().to_vec();
    body.extend_from_slice(&[NDP_OPT_TARGET_MAC, 1]);
    body.extend_from_slice(&MAC_B);
    let answer = icmp6(address, ALL_NODES, NDP_NA, [0x20, 0, 0, 0], &body);
    host.give(eth(ipv6_multicast_mac(ALL_NODES), MAC_B, ETHERTYPE_IPV6, &answer));
    assert!(host.net.ipv6_is_duplicate(0, address));
    host.now = 10 * DAD_WAIT_MS;
    host.poll();
    assert!(!host.net.has_ipv6(0, address));
}

#[test]
fn someone_else_checking_the_same_address_makes_it_unusable() {
    let mut host = Host::bare(MAC_A);
    let address = ll(MAC_A);
    host.poll();
    let question = icmp6(
        Ipv6Addr::UNSPECIFIED,
        solicited_node(address),
        NDP_NS,
        [0; 4],
        &address.octets(),
    );
    host.give(eth(
        ipv6_multicast_mac(solicited_node(address)),
        MAC_B,
        ETHERTYPE_IPV6,
        &question,
    ));
    assert!(host.net.ipv6_is_duplicate(0, address));
}

#[test]
fn a_neighbour_solicitation_gets_an_advertisement() {
    let mut host = ready_v6(MAC_A);
    let mine = ll(MAC_A);
    let theirs = ll(MAC_B);
    let mut body = mine.octets().to_vec();
    body.extend_from_slice(&[NDP_OPT_SOURCE_MAC, 1]);
    body.extend_from_slice(&MAC_B);
    let question = icmp6(theirs, solicited_node(mine), NDP_NS, [0; 4], &body);
    host.give(eth(
        ipv6_multicast_mac(solicited_node(mine)),
        MAC_B,
        ETHERTYPE_IPV6,
        &question,
    ));
    let sent = host.take_sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(Ethernet::parse(&sent[0]).unwrap().dst, MAC_B);
    let (src, dst, kind, rest, answer) = sent_icmp6(&sent[0]);
    assert_eq!((src, dst, kind), (mine, theirs, NDP_NA));
    assert_eq!(rest[0], 0x60, "solicited, overriding");
    assert_eq!(answer[..16], mine.octets());
    assert_eq!(answer[16..18], [NDP_OPT_TARGET_MAC, 1]);
    assert_eq!(answer[18..24], MAC_A);
    assert_eq!(host.net.neighbour_v6(0, theirs), Some(MAC_B));
}

#[test]
fn neighbour_discovery_from_off_the_link_is_ignored() {
    let mut host = ready_v6(MAC_A);
    let mine = ll(MAC_A);
    let theirs = ll(MAC_B);
    let mut body = mine.octets().to_vec();
    body.extend_from_slice(&[NDP_OPT_SOURCE_MAC, 1]);
    body.extend_from_slice(&MAC_B);
    let mut out = vec![0; ICMP_HEADER];
    out.extend_from_slice(&body);
    write_icmp(&mut out, NDP_NS, 0, [0; 4], Some((theirs, mine)));
    // A hop limit of 64 means a router has been involved.
    host.give(eth(
        MAC_A,
        MAC_B,
        ETHERTYPE_IPV6,
        &ipv6_packet(theirs, mine, PROTO_ICMPV6, 64, &out),
    ));
    assert!(host.take_sent().is_empty());
    assert_eq!(host.net.neighbour_v6(0, theirs), None);
}

fn router_advert(router: Ipv6Addr, router_mac: [u8; 6], prefix: [u8; 8], lifetime: u16) -> Vec<u8> {
    let mut body = vec![0; 8]; // Reachable time and retransmit timer.
    body.extend_from_slice(&[NDP_OPT_SOURCE_MAC, 1]);
    body.extend_from_slice(&router_mac);
    let mut option = vec![0; 32];
    option[0] = NDP_OPT_PREFIX;
    option[1] = 4;
    option[2] = 64;
    option[3] = 0xc0;
    option[4..8].copy_from_slice(&86400u32.to_be_bytes());
    option[8..12].copy_from_slice(&14400u32.to_be_bytes());
    option[16..24].copy_from_slice(&prefix);
    body.extend_from_slice(&option);
    let mut dns = vec![NDP_OPT_DNS, 3, 0, 0, 0, 0, 0, 100];
    dns.extend_from_slice(&"fec0::3".parse::<Ipv6Addr>().unwrap().octets());
    body.extend_from_slice(&dns);
    let mut rest = [64, 0, 0, 0];
    rest[2..4].copy_from_slice(&lifetime.to_be_bytes());
    icmp6(router, ALL_NODES, NDP_RA, rest, &body)
}

#[test]
fn a_router_advertisement_gives_an_address_a_router_and_dns() {
    let mut host = ready_v6(MAC_A);
    let router = ll([2, 0, 0, 0, 0, 1]);
    let prefix = [0xfe, 0xc0, 0, 0, 0, 0, 0, 0];
    let advert = router_advert(router, [2, 0, 0, 0, 0, 1], prefix, 1800);
    host.give(eth(
        ipv6_multicast_mac(ALL_NODES),
        [2, 0, 0, 0, 0, 1],
        ETHERTYPE_IPV6,
        &advert,
    ));
    assert_eq!(host.net.ipv6_router(0), Some(router));
    let global = with_interface_id(prefix, MAC_A);
    assert!(!host.net.has_ipv6(0, global), "it has to be checked first");
    host.poll();
    host.now += DAD_WAIT_MS;
    host.poll();
    assert!(host.net.has_ipv6(0, global));
    assert_eq!(host.net.ipv6(0), Some(global));
    assert_eq!(host.net.dns_server(), Some(IpAddr::V6("fec0::3".parse().unwrap())));
    assert_eq!(host.net.neighbour_v6(0, router), Some([2, 0, 0, 0, 0, 1]));
}

#[test]
fn a_router_advertisement_from_a_global_address_is_ignored() {
    let mut host = ready_v6(MAC_A);
    let fake: Ipv6Addr = "2001:db8::1".parse().unwrap();
    let advert = router_advert(fake, [2, 0, 0, 0, 0, 1], [0xfe, 0xc0, 0, 0, 0, 0, 0, 0], 1800);
    host.give(eth(
        ipv6_multicast_mac(ALL_NODES),
        [2, 0, 0, 0, 0, 1],
        ETHERTYPE_IPV6,
        &advert,
    ));
    assert_eq!(host.net.ipv6_router(0), None);
}

#[test]
fn a_router_going_away_stops_being_used() {
    let mut host = ready_v6(MAC_A);
    let router = ll([2, 0, 0, 0, 0, 1]);
    let prefix = [0xfe, 0xc0, 0, 0, 0, 0, 0, 0];
    let frame = |life| {
        let advert = router_advert(router, [2, 0, 0, 0, 0, 1], prefix, life);
        eth(
            ipv6_multicast_mac(ALL_NODES),
            [2, 0, 0, 0, 0, 1],
            ETHERTYPE_IPV6,
            &advert,
        )
    };
    host.give(frame(10));
    assert_eq!(host.net.ipv6_router(0), Some(router));
    host.give(frame(0));
    assert_eq!(host.net.ipv6_router(0), None);
    host.give(frame(10));
    host.now += 10_000;
    host.poll();
    assert_eq!(host.net.ipv6_router(0), None);
}

#[test]
fn prefix_options_that_make_no_sense_add_nothing() {
    let router = ll([2, 0, 0, 0, 0, 1]);
    for (length, flags, valid, preferred, prefix) in [
        (64, 0x80, 100u32, 50u32, [0xfe, 0xc0, 0, 0, 0, 0, 0, 0]), // Not autonomous.
        (48, 0xc0, 100, 50, [0xfe, 0xc0, 0, 0, 0, 0, 0, 0]),       // Not what SLAAC can do.
        (64, 0xc0, 50, 100, [0xfe, 0xc0, 0, 0, 0, 0, 0, 0]),       // Preferred after it's invalid.
        (64, 0xc0, 100, 50, [0xfe, 0x80, 0, 0, 0, 0, 0, 0]),       // Link-local.
    ] {
        let mut host = ready_v6(MAC_A);
        let mut body = vec![0; 8];
        let mut option = vec![0; 32];
        option[0] = NDP_OPT_PREFIX;
        option[1] = 4;
        option[2] = length;
        option[3] = flags;
        option[4..8].copy_from_slice(&valid.to_be_bytes());
        option[8..12].copy_from_slice(&preferred.to_be_bytes());
        option[16..24].copy_from_slice(&prefix);
        body.extend_from_slice(&option);
        let advert = icmp6(router, ALL_NODES, NDP_RA, [64, 0, 0, 0], &body);
        host.give(eth(
            ipv6_multicast_mac(ALL_NODES),
            [2, 0, 0, 0, 0, 1],
            ETHERTYPE_IPV6,
            &advert,
        ));
        host.now += 2 * DAD_WAIT_MS;
        host.poll();
        host.poll();
        assert_eq!(host.net.ipv6(0), Some(ll(MAC_A)), "{length} {flags:#x}");
    }
}

#[test]
fn an_ndp_option_with_no_length_cant_hang_things() {
    let mut host = ready_v6(MAC_A);
    let body = [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0];
    let advert = icmp6(ll(MAC_B), ALL_NODES, NDP_RA, [64, 0, 0, 0], &body);
    host.give(eth(ipv6_multicast_mac(ALL_NODES), MAC_B, ETHERTYPE_IPV6, &advert));
    let mine = ll(MAC_A);
    let mut body = mine.octets().to_vec();
    body.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0]);
    let question = icmp6(ll(MAC_B), solicited_node(mine), NDP_NS, [0; 4], &body);
    host.give(eth(
        ipv6_multicast_mac(solicited_node(mine)),
        MAC_B,
        ETHERTYPE_IPV6,
        &question,
    ));
}

#[test]
fn an_ipv6_ping_gets_an_answer_but_not_to_multicast() {
    let mut host = ready_v6(MAC_A);
    let (mine, theirs) = (ll(MAC_A), ll(MAC_B));
    host.net.ndp.learn((0, theirs), MAC_B, 0);
    let request = icmp6(theirs, mine, ICMPV6_ECHO_REQUEST, [1, 2, 3, 4], b"hello");
    host.give(eth(MAC_A, MAC_B, ETHERTYPE_IPV6, &request));
    let sent = host.take_sent();
    assert_eq!(sent.len(), 1);
    let (src, dst, kind, rest, data) = sent_icmp6(&sent[0]);
    assert_eq!((src, dst, kind, rest), (mine, theirs, ICMPV6_ECHO_REPLY, [1, 2, 3, 4]));
    assert_eq!(data, b"hello");
    let request = icmp6(theirs, ALL_NODES, ICMPV6_ECHO_REQUEST, [1, 2, 3, 4], b"hello");
    host.give(eth(ipv6_multicast_mac(ALL_NODES), MAC_B, ETHERTYPE_IPV6, &request));
    assert!(host.take_sent().is_empty());
}

#[test]
fn a_closed_ipv6_port_gets_an_icmp_error() {
    let mut host = ready_v6(MAC_A);
    let (mine, theirs) = (ll(MAC_A), ll(MAC_B));
    host.net.ndp.learn((0, theirs), MAC_B, 0);
    let mut udp = vec![0; UDP_HEADER];
    udp.extend_from_slice(b"knock");
    write_udp(&mut udp, IpAddr::V6(theirs), IpAddr::V6(mine), 1, 2);
    host.give(eth(
        MAC_A,
        MAC_B,
        ETHERTYPE_IPV6,
        &ipv6_packet(theirs, mine, PROTO_UDP, 64, &udp),
    ));
    let sent = host.take_sent();
    let (src, dst, kind, _, _) = sent_icmp6(&sent[0]);
    assert_eq!((src, dst, kind), (mine, theirs, ICMPV6_UNREACHABLE));
}

#[test]
fn ipv6_fragments_come_in_as_one_datagram() {
    let mut host = ready_v6(MAC_A);
    let (mine, theirs) = (ll(MAC_A), ll(MAC_B));
    let udp = host.net.udp_open().unwrap();
    host.net.udp_bind(udp, sa6(Ipv6Addr::UNSPECIFIED, 53)).unwrap();
    let data: Vec<u8> = (0..2000).map(|i| i as u8).collect();
    let mut whole = vec![0; UDP_HEADER];
    whole.extend_from_slice(&data);
    write_udp(&mut whole, IpAddr::V6(theirs), IpAddr::V6(mine), 1, 53);
    let fragment = |offset: usize, data: &[u8], more: bool| {
        let mut out = vec![PROTO_UDP, 0];
        out.extend_from_slice(&((offset as u16) | u16::from(more)).to_be_bytes());
        out.extend_from_slice(&77u32.to_be_bytes());
        out.extend_from_slice(data);
        eth(
            MAC_A,
            MAC_B,
            ETHERTYPE_IPV6,
            &ipv6_packet(theirs, mine, IPV6_FRAGMENT, 64, &out),
        )
    };
    host.give(fragment(1200, &whole[1200..], false));
    host.give(fragment(0, &whole[..1200], true));
    let mut out = vec![0; 3000];
    assert_eq!(host.net.udp_recv(udp, &mut out), Ok((2000, sa6(theirs, 1))));
    assert_eq!(out[..2000], data);
}

#[test]
fn a_long_ipv6_datagram_goes_out_in_fragments() {
    let mut a = ready_v6(MAC_A);
    let mut b = ready_v6(MAC_B);
    let (from, to) = (ll(MAC_A), ll(MAC_B));
    a.net.ndp.learn((0, to), MAC_B, 0);
    let sender = a.net.udp_open().unwrap();
    let receiver = b.net.udp_open().unwrap();
    b.net.udp_bind(receiver, sa6(Ipv6Addr::UNSPECIFIED, 53)).unwrap();
    let data: Vec<u8> = (0..3500).map(|i| (i % 251) as u8).collect();
    a.net.udp_send(sender, Some(sa6(to, 53)), &data).unwrap();
    a.poll();
    let sent = a.take_sent();
    assert_eq!(sent.len(), 3);
    for frame in sent {
        assert!(frame.len() <= MAX_FRAME);
        b.give(frame);
    }
    let mut out = vec![0; 4096];
    let (length, source) = b.net.udp_recv(receiver, &mut out).unwrap();
    assert_eq!(length, 3500);
    assert_eq!(source.ip(), IpAddr::V6(from));
    assert_eq!(out[..3500], data);
}

#[test]
fn sending_on_ipv6_asks_where_first() {
    let mut host = ready_v6(MAC_A);
    let theirs = ll(MAC_B);
    let udp = host.net.udp_open().unwrap();
    host.net.udp_send(udp, Some(sa6(theirs, 7)), b"hello").unwrap();
    host.poll();
    let sent = host.take_sent();
    assert_eq!(sent.len(), 1);
    let (src, dst, kind, _, body) = sent_icmp6(&sent[0]);
    assert_eq!((src, dst, kind), (ll(MAC_A), solicited_node(theirs), NDP_NS));
    assert_eq!(body[..16], theirs.octets());
    let mut answer = theirs.octets().to_vec();
    answer.extend_from_slice(&[NDP_OPT_TARGET_MAC, 1]);
    answer.extend_from_slice(&MAC_B);
    let frame = icmp6(theirs, ll(MAC_A), NDP_NA, [0x60, 0, 0, 0], &answer);
    host.give(eth(MAC_A, MAC_B, ETHERTYPE_IPV6, &frame));
    let sent = host.take_sent();
    assert_eq!(sent.len(), 1);
    let ethernet = Ethernet::parse(&sent[0]).unwrap();
    assert_eq!(ethernet.dst, MAC_B);
    let ip = Ipv6::parse(ethernet.payload).unwrap();
    let parsed = Udp::parse(ip.payload, IpAddr::V6(ip.src), IpAddr::V6(ip.dst)).unwrap();
    assert_eq!(parsed.payload, b"hello");
}

// Loopback.

#[test]
fn udp_goes_round_loopback_on_both_versions() {
    let mut host = Host::bare(MAC_A);
    let (a, b) = (host.net.udp_open().unwrap(), host.net.udp_open().unwrap());
    host.net.udp_bind(a, sa(Ipv4Addr::UNSPECIFIED, 1000)).unwrap();
    host.net
        .udp_send(b, Some(sa(Ipv4Addr::LOCALHOST, 1000)), b"round")
        .unwrap();
    for _ in 0..3 {
        host.poll();
    }
    let mut out = [0; 8];
    let (length, from) = host.net.udp_recv(a, &mut out).unwrap();
    assert_eq!(&out[..length], b"round");
    assert_eq!(from.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    host.net
        .udp_send(b, Some(sa6(Ipv6Addr::LOCALHOST, 1000)), b"six")
        .unwrap();
    for _ in 0..3 {
        host.poll();
    }
    let (length, from) = host.net.udp_recv(a, &mut out).unwrap();
    assert_eq!(&out[..length], b"six");
    assert_eq!(from.ip(), IpAddr::V6(Ipv6Addr::LOCALHOST));
    assert!(host.take_sent_v4().is_empty(), "nothing goes near the device");
}

/// The echo server's last reply: queued, and its socket closed before the stack's thread, on another CPU,
/// got round to it. A datagram that `send_to` took goes, as it would from Zephyr's or Linux's, whoever closes
/// what first.
#[test]
fn a_datagram_queued_before_its_socket_closes_still_goes() {
    let mut host = Host::bare(MAC_A);
    let client = host.net.udp_open().unwrap();
    host.net.udp_bind(client, sa6(Ipv6Addr::LOCALHOST, 0)).unwrap();
    let port = host.net.udp_local_port(client).unwrap();
    let server = host.net.udp_open().unwrap();
    host.net.udp_bind(server, sa(Ipv4Addr::UNSPECIFIED, 7)).unwrap();
    host.net
        .udp_send(server, Some(sa6(Ipv6Addr::LOCALHOST, port)), b"goodbye")
        .unwrap();
    host.net.udp_close(server, 0).unwrap();
    assert!(host.net.has_work(), "the thread has to be told to send it");
    // Nobody can open it meanwhile and find it full, nor hear what comes to its port.
    assert_eq!(host.net.udp_recv(server, &mut [0; 8]), Err(SocketError::BadHandle));
    for _ in 0..3 {
        host.poll();
    }
    let mut out = [0; 8];
    let (length, from) = host.net.udp_recv(client, &mut out).unwrap();
    assert_eq!(&out[..length], b"goodbye");
    assert_eq!(from, sa6(Ipv6Addr::LOCALHOST, 7));
    assert!(!host.net.has_work());
}

/// With every socket taken, one only left to finish sending gives way to a new one.
#[test]
fn a_closed_socket_still_sending_gives_way_to_a_new_one() {
    let mut host = Host::v4(MAC_A, IP_A);
    let all: Vec<_> = (0..4).map(|_| host.net.udp_open().unwrap()).collect();
    // Nobody answers ARP, so it waits.
    host.net.udp_send(all[0], Some(sa(IP_B, 1)), b"waiting").unwrap();
    host.poll();
    host.net.udp_close(all[0], 0).unwrap();
    let again = host.net.udp_open().unwrap();
    assert!(host.net.udp_sent_all(again), "a new socket starts empty");
    assert_eq!(host.net.udp_open(), Err(SocketError::NoSockets));
}

#[test]
fn own_addresses_go_round_loopback_too() {
    let mut host = Host::v4(MAC_A, IP_A);
    let (a, b) = (host.net.udp_open().unwrap(), host.net.udp_open().unwrap());
    host.net.udp_bind(a, sa(IP_A, 1000)).unwrap();
    host.net.udp_send(b, Some(sa(IP_A, 1000)), b"me").unwrap();
    for _ in 0..3 {
        host.poll();
    }
    let port = host.net.udp_local_port(b).unwrap();
    assert_eq!(host.net.udp_recv(a, &mut [0; 8]), Ok((2, sa(IP_A, port))));
    assert!(host.take_sent_v4().is_empty(), "nothing goes near the device");
}

#[test]
fn tcp_goes_round_loopback() {
    let mut host = Host::bare(MAC_A);
    let listener = host.net.tcp_open().unwrap();
    host.net.tcp_bind(listener, sa(Ipv4Addr::UNSPECIFIED, 80)).unwrap();
    host.net.tcp_listen(listener, 1).unwrap();
    let client = host.net.tcp_open().unwrap();
    host.net.tcp_connect(client, sa(Ipv4Addr::LOCALHOST, 80)).unwrap();
    let mut server = None;
    for _ in 0..10 {
        host.poll();
        if let Ok(accepted) = host.net.tcp_accept(listener) {
            server = Some(accepted);
        }
    }
    let server = server.expect("accepted");
    assert_eq!(host.net.tcp_send(client, b"over and"), Ok(8));
    for _ in 0..5 {
        host.poll();
    }
    let mut out = [0; 16];
    assert_eq!(host.net.tcp_recv(server, &mut out), Ok(8));
    assert_eq!(&out[..8], b"over and");
}

// With features off.

macro_rules! features_without {
    ($name:ident, $($off:ident),+) => {
        struct $name;
        impl Features for $name {
            const IPV4: bool = !features_without!(@off IPV4, $($off),+);
            const IPV6: bool = !features_without!(@off IPV6, $($off),+);
            const UDP: bool = !features_without!(@off UDP, $($off),+);
            const TCP: bool = !features_without!(@off TCP, $($off),+);
            const LOOPBACK: bool = !features_without!(@off LOOPBACK, $($off),+);
            const DHCPV4: bool = !features_without!(@off DHCPV4, $($off),+);
            const IPV4_FRAGMENT: bool = !features_without!(@off IPV4_FRAGMENT, $($off),+);
            const IPV6_FRAGMENT: bool = !features_without!(@off IPV6_FRAGMENT, $($off),+);
            const IPV6_DAD: bool = !features_without!(@off IPV6_DAD, $($off),+);
            const IGMP: bool = !features_without!(@off IGMP, $($off),+);
            const IGMPV3: bool = !features_without!(@off IGMPV3, $($off),+);
            const IGMP_ROBUSTNESS: u8 = 2;
            const MLD: bool = !features_without!(@off MLD, $($off),+);
            const MLD_V1_COMPAT: bool = !features_without!(@off MLD_V1_COMPAT, $($off),+);
            const MLD_ROBUSTNESS: u8 = 2;
            const DHCPV6: bool = !features_without!(@off DHCPV6, $($off),+);
        }
    };
    (@off $what:ident, $($off:ident),+) => {
        false $(|| const_eq(stringify!($what), stringify!($off)))+
    };
}

const fn const_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut at = 0;
    while at < a.len() {
        if a[at] != b[at] {
            return false;
        }
        at += 1;
    }
    true
}

features_without!(NoV6, IPV6);
features_without!(NoV4, IPV4);
features_without!(NoTcp, TCP);
features_without!(NoUdp, UDP);
features_without!(NoLoopback, LOOPBACK);
features_without!(NoFragments, IPV4_FRAGMENT, IPV6_FRAGMENT);
features_without!(NoDad, IPV6_DAD);
features_without!(NoDhcp, DHCPV4);

type WithFeatures<F> = Stack<F, 1, 2, 512, 512, 2, 4096, 4, 2, 4096, 2048, 4, 0, 0, 0, 0, 0>;

fn drive<F: Features>(net: &mut WithFeatures<F>, link: &mut TestLink, now: u64) -> PollReport {
    let mut rx = vec![0; MAX_FRAME];
    let mut tx = vec![0; WithFeatures::<F>::TX_BUFFER];
    let mut reassembly = vec![0; 4096];
    let mut buffers = Buffers {
        rx: &mut rx,
        tx: &mut tx,
        reassembly: &mut reassembly,
    };
    let mut links: [Option<&mut dyn Link>; 1] = [Some(link)];
    net.poll(now, &mut links, &mut buffers, BUDGET)
}

const A_CONFIG: Option<Ipv4Config> = Some(Ipv4Config {
    address: IP_A,
    prefix: 24,
    gateway: None,
    dns: None,
});

#[test]
fn without_loopback_theres_no_way_to_get_there() {
    let mut net = Box::new(WithFeatures::<NoLoopback>::new());
    let tcp = net.tcp_open().unwrap();
    assert_eq!(
        net.tcp_connect(tcp, sa(Ipv4Addr::LOCALHOST, 80)),
        Err(SocketError::NoRoute)
    );
}

#[test]
fn without_ipv6_it_ignores_ipv6_and_says_so() {
    let mut net = Box::new(WithFeatures::<NoV6>::new());
    net.add_interface(MAC_A, 0).unwrap();
    let mut link = TestLink::default();
    drive(&mut *net, &mut link, 0);
    assert!(link.sent.is_empty(), "no address, so nothing to check");
    assert_eq!(net.ipv6(0), None);
    let udp = net.udp_open().unwrap();
    assert_eq!(
        net.udp_bind(udp, sa6(Ipv6Addr::UNSPECIFIED, 1)),
        Err(SocketError::Unsupported)
    );
    assert_eq!(
        net.udp_send(udp, Some(sa6(Ipv6Addr::LOCALHOST, 1)), b"x"),
        Err(SocketError::Unsupported)
    );
    assert_eq!(
        net.add_ipv6(0, Ipv6Addr::LOCALHOST, 64, 0),
        Err(SocketError::Unsupported)
    );
    let frame = eth(
        MAC_A,
        MAC_B,
        ETHERTYPE_IPV6,
        &ipv6_packet(ll(MAC_B), ll(MAC_A), PROTO_UDP, 64, &[0; 8]),
    );
    link.incoming.push_back(frame);
    drive(&mut *net, &mut link, 1);
    assert_eq!(net.stats().unknown_ethertype, 1);
}

#[test]
fn without_ipv4_it_ignores_ipv4_and_arp() {
    let mut net = Box::new(WithFeatures::<NoV4>::new());
    net.add_interface(MAC_A, 0).unwrap();
    assert_eq!(net.set_ipv4(0, A_CONFIG), Err(SocketError::Unsupported));
    let udp = net.udp_open().unwrap();
    assert_eq!(
        net.udp_bind(udp, sa(Ipv4Addr::UNSPECIFIED, 1)),
        Err(SocketError::Unsupported)
    );
    let mut link = TestLink::default();
    link.incoming.push_back(arp_request(MAC_B, IP_B, IP_A));
    link.incoming
        .push_back(eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &ipv4(IP_B, IP_A, PROTO_UDP, &[0; 8])));
    drive(&mut *net, &mut link, 1);
    assert_eq!(net.stats().unknown_ethertype, 2);
}

#[test]
fn without_tcp_or_udp_their_sockets_arent_there() {
    let mut net = Box::new(WithFeatures::<NoTcp>::new());
    assert_eq!(net.tcp_open(), Err(SocketError::Unsupported));
    net.add_interface(MAC_A, 0).unwrap();
    net.set_ipv4(0, A_CONFIG).unwrap();
    let mut link = TestLink::default();
    net.arp.learn((0, IP_B), MAC_B, 0);
    let packet = ipv4(IP_B, IP_A, PROTO_TCP, &tcp4(IP_B, IP_A, seg(1, 0, TCP_SYN), &[]));
    link.incoming.push_back(eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &packet));
    drive(&mut *net, &mut link, 1);
    assert_eq!(net.stats().unknown_protocol, 1);
    let mut net = Box::new(WithFeatures::<NoUdp>::new());
    assert_eq!(net.udp_open(), Err(SocketError::Unsupported));
    net.add_interface(MAC_A, 0).unwrap();
    assert_eq!(net.start_dhcp(0, 1, 0), Err(SocketError::Unsupported), "DHCP needs UDP");
}

#[test]
fn without_fragments_they_are_dropped_and_too_long_is_lost() {
    let mut net = Box::new(WithFeatures::<NoFragments>::new());
    net.add_interface(MAC_A, 0).unwrap();
    net.set_ipv4(0, A_CONFIG).unwrap();
    let mut link = TestLink::default();
    let udp = net.udp_open().unwrap();
    net.udp_bind(udp, sa(Ipv4Addr::UNSPECIFIED, 53)).unwrap();
    let fragment = ipv4_full(IP_B, IP_A, PROTO_UDP, 7, true, 0, &[0; 800]);
    link.incoming.push_back(eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &fragment));
    drive(&mut *net, &mut link, 1);
    assert_eq!(net.stats().fragments_dropped, 1);
    net.arp.learn((0, IP_B), MAC_B, 0);
    link.sent.clear();
    net.udp_send(udp, Some(sa(IP_B, 53)), &[0; 2000]).unwrap();
    drive(&mut *net, &mut link, 2);
    assert!(link.sent.is_empty());
    assert!(net.udp_sent_all(udp));
}

#[test]
fn without_duplicate_address_detection_addresses_are_ready_at_once() {
    let mut net = Box::new(WithFeatures::<NoDad>::new());
    net.add_interface(MAC_A, 0).unwrap();
    assert!(net.has_ipv6(0, ll(MAC_A)));
    let mut link = TestLink::default();
    drive(&mut *net, &mut link, 0);
    // Only a router solicitation, and no neighbour solicitation.
    assert_eq!(link.sent.len(), 1);
    assert_eq!(sent_icmp6(&link.sent[0]).2, NDP_RS);
}

#[test]
fn without_dhcp_it_cant_be_started() {
    let mut net = Box::new(WithFeatures::<NoDhcp>::new());
    net.add_interface(MAC_A, 0).unwrap();
    assert_eq!(net.start_dhcp(0, 1, 0), Err(SocketError::Unsupported));
}

// DHCP through the whole stack.

#[test]
fn dhcp_gets_an_address_from_a_server() {
    let mut host = Host::bare(MAC_A);
    host.net.start_dhcp(0, 42, 0).unwrap();
    host.poll();
    let sent = host.take_sent_v4();
    assert_eq!(sent.len(), 1);
    let (ethernet, ip) = parse_v4(&sent[0]);
    assert_eq!(ethernet.dst, BROADCAST_MAC);
    assert_eq!((ip.src, ip.dst), (Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST));
    let udp = Udp::parse(ip.payload, IpAddr::V4(ip.src), IpAddr::V4(ip.dst)).expect("a right checksum");
    assert_eq!((udp.src_port, udp.dst_port), (dhcpv4::CLIENT_PORT, dhcpv4::SERVER_PORT));
    assert_eq!(udp.payload.len(), dhcpv4::MESSAGE);
    // A server's answers, to the address it's offering, which nobody's got yet.
    let answer = |kind: u8, asked: &[u8]| {
        let mut message = vec![0; 236];
        message[0] = 2;
        message[1] = 1;
        message[2] = 6;
        message[4..8].copy_from_slice(&asked[4..8]);
        message[16..20].copy_from_slice(&IP_A.octets());
        message[28..34].copy_from_slice(&MAC_A);
        message.extend_from_slice(&[99, 130, 83, 99, 53, 1, kind, 54, 4]);
        message.extend_from_slice(&GATEWAY.octets());
        message.extend_from_slice(&[51, 4, 0, 0, 14, 16, 1, 4, 255, 255, 255, 0, 3, 4]);
        message.extend_from_slice(&GATEWAY.octets());
        message.extend_from_slice(&[6, 4, 9, 9, 9, 9, 255]);
        let datagram = udp4(GATEWAY, IP_A, dhcpv4::SERVER_PORT, dhcpv4::CLIENT_PORT, &message);
        eth(
            MAC_A,
            [2, 0, 0, 0, 0, 1],
            ETHERTYPE_IPV4,
            &ipv4(GATEWAY, IP_A, PROTO_UDP, &datagram),
        )
    };
    let frame = answer(2, udp.payload);
    host.give(frame);
    // The request follows from the same poll.
    let sent = host.take_sent_v4();
    assert_eq!(sent.len(), 1);
    let (_, ip) = parse_v4(&sent[0]);
    let udp = Udp::parse(ip.payload, IpAddr::V4(ip.src), IpAddr::V4(ip.dst)).unwrap();
    let frame = answer(5, udp.payload);
    host.link.incoming.push_back(frame);
    let report = host.poll();
    assert!(report.addresses_changed);
    assert_eq!(
        host.net.ipv4(0),
        Some(Ipv4Config {
            address: IP_A,
            prefix: 24,
            gateway: Some(GATEWAY),
            dns: Some(Ipv4Addr::new(9, 9, 9, 9)),
        })
    );
    assert_eq!(host.net.dns_server(), Some(IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9))));
    assert_eq!(host.net.dhcp_state(0), Some(dhcpv4::State::Bound));
}

// Two stacks, with everything going over a wire, which isn't kind to it.

struct Wire {
    rng: Rng,
    a_to_b: Vec<(u64, Vec<u8>)>,
    b_to_a: Vec<(u64, Vec<u8>)>,
    loss: u64,
    reorder: u64,
    duplicate: u64,
    corrupt: u64,
    now: u64,
}

impl Wire {
    fn carry(&mut self, frames: Vec<Vec<u8>>, to_b: bool) {
        for mut frame in frames {
            if self.rng.below(100) < self.loss {
                continue;
            }
            // Not ARP, which has no checksum, and relies on Ethernet's own, which is beyond this wire.
            if self.rng.below(100) < self.corrupt && frame[12..14] != ETHERTYPE_ARP.to_be_bytes() {
                let at = self.rng.below(frame.len() as u64) as usize;
                frame[at] ^= 1 << self.rng.below(8);
            }
            let mut at = self.now + 1;
            if self.rng.below(100) < self.reorder {
                at += self.rng.below(40);
            }
            if self.rng.below(100) < self.duplicate {
                let copy = (at + self.rng.below(20), frame.clone());
                if to_b {
                    self.a_to_b.push(copy);
                } else {
                    self.b_to_a.push(copy);
                }
            }
            if to_b {
                self.a_to_b.push((at, frame));
            } else {
                self.b_to_a.push((at, frame));
            }
        }
    }

    fn due(queue: &mut Vec<(u64, Vec<u8>)>, now: u64) -> Vec<Vec<u8>> {
        let mut due = Vec::new();
        queue.retain(|(at, frame)| {
            if *at <= now {
                due.push(frame.clone());
                false
            } else {
                true
            }
        });
        due
    }
}

struct Pair {
    a: Host,
    b: Host,
    wire: Wire,
}

impl Pair {
    fn new(seed: u64, loss: u64, reorder: u64, duplicate: u64, corrupt: u64) -> Self {
        Self {
            a: Host::v4(MAC_A, IP_A),
            b: Host::v4(MAC_B, IP_B),
            wire: Wire {
                rng: Rng::new(seed),
                a_to_b: Vec::new(),
                b_to_a: Vec::new(),
                loss,
                reorder,
                duplicate,
                corrupt,
                now: 0,
            },
        }
    }

    fn step(&mut self) {
        self.wire.now += 1;
        let now = self.wire.now;
        self.a.now = now;
        self.b.now = now;
        for frame in Wire::due(&mut self.wire.b_to_a, now) {
            self.a.link.incoming.push_back(frame);
        }
        for frame in Wire::due(&mut self.wire.a_to_b, now) {
            self.b.link.incoming.push_back(frame);
        }
        self.a.poll();
        self.b.poll();
        let (sent_a, sent_b) = (self.a.take_sent(), self.b.take_sent());
        self.wire.carry(sent_a, true);
        self.wire.carry(sent_b, false);
    }
}

fn data_for(seed: u64, length: usize) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    (0..length).map(|_| rng.next() as u8).collect()
}

/// A whole connection in both directions, in spite of what the wire does, including flipping bits that
/// only checksums can catch.
fn transfer_over_wire(pair: &mut Pair, length: usize, server: SocketAddr) {
    let listener = pair.b.net.tcp_open().unwrap();
    pair.b.net.tcp_bind(listener, server).unwrap();
    pair.b.net.tcp_listen(listener, 2).unwrap();
    let client = pair.a.net.tcp_open().unwrap();
    pair.a.net.tcp_connect(client, server).unwrap();
    let out_a = data_for(1, length);
    let out_b = data_for(2, length);
    let (mut sent_a, mut sent_b, mut got_a, mut got_b) = (0, 0, Vec::new(), Vec::new());
    let mut accepted = None;
    let mut closed_a = false;
    let mut closed_b = false;
    let mut buffer = vec![0; 2048];
    let mut steps = 0;
    loop {
        steps += 1;
        assert!(
            steps < 3_000_000,
            "stuck after {} and {} bytes: {:?} {:?} {:?} {:?} {:?}",
            got_a.len(),
            got_b.len(),
            pair.a.net.tcp_state(client),
            pair.a.net.tcp_error(client),
            accepted.map(|stream| pair.b.net.tcp_state(stream)),
            accepted.map(|stream| pair.b.net.tcp_error(stream)),
            pair.b.net.neighbour_v4(0, IP_A),
        );
        pair.step();
        if accepted.is_none()
            && let Ok(stream) = pair.b.net.tcp_accept(listener)
        {
            accepted = Some(stream);
        }
        if sent_a < length {
            if let Ok(count) = pair.a.net.tcp_send(client, &out_a[sent_a..]) {
                sent_a += count;
            }
        } else if !closed_a {
            pair.a.net.tcp_shutdown(client).unwrap();
            closed_a = true;
        }
        while let Ok(count) = pair.a.net.tcp_recv(client, &mut buffer) {
            if count == 0 {
                break;
            }
            got_a.extend_from_slice(&buffer[..count]);
        }
        if let Some(stream) = accepted {
            if sent_b < length {
                if let Ok(count) = pair.b.net.tcp_send(stream, &out_b[sent_b..]) {
                    sent_b += count;
                }
            } else if !closed_b {
                pair.b.net.tcp_shutdown(stream).unwrap();
                closed_b = true;
            }
            while let Ok(count) = pair.b.net.tcp_recv(stream, &mut buffer) {
                if count == 0 {
                    break;
                }
                got_b.extend_from_slice(&buffer[..count]);
            }
            let finished = |state| matches!(state, Some(TcpState::Closed | TcpState::TimeWait));
            if finished(pair.a.net.tcp_state(client)) && finished(pair.b.net.tcp_state(stream)) && closed_a && closed_b
            {
                break;
            }
        }
    }
    assert_eq!(pair.a.net.tcp_error(client), None);
    assert!(got_a == out_b, "{} bytes back, of {length}", got_a.len());
    assert!(got_b == out_a, "{} bytes there, of {length}", got_b.len());
}

#[test]
fn a_transfer_works_over_a_perfect_wire() {
    let mut pair = Pair::new(1, 0, 0, 0, 0);
    transfer_over_wire(&mut pair, 50_000, sa(IP_B, 80));
}

#[test]
fn a_transfer_works_over_a_terrible_wire() {
    let mut thrown_out = 0;
    for seed in 0..20 {
        let mut pair = Pair::new(seed, 5, 20, 5, 5);
        transfer_over_wire(&mut pair, 20_000, sa(IP_B, 80));
        thrown_out += pair.a.net.stats().malformed + pair.b.net.stats().malformed;
    }
    // Nothing corrupted can have got as far as the transfer, or it would have shown. That's only
    // meaningful if some did arrive and get thrown out.
    assert!(thrown_out > 0, "{thrown_out}");
}

#[test]
fn a_transfer_works_over_ipv6_on_a_terrible_wire() {
    for seed in 0..5 {
        let mut pair = Pair::new(seed, 3, 20, 5, 1);
        pair.a = Host::bare(MAC_A);
        pair.b = Host::bare(MAC_B);
        for _ in 0..(3 * DAD_WAIT_MS) {
            pair.step();
        }
        assert!(pair.a.net.has_ipv6(0, ll(MAC_A)));
        assert!(pair.b.net.has_ipv6(0, ll(MAC_B)));
        transfer_over_wire(&mut pair, 20_000, sa6(ll(MAC_B), 80));
    }
}

// Anything at all.

fn mutate(frame: &mut Vec<u8>, rng: &mut Rng) {
    match rng.below(6) {
        0 => {
            for _ in 0..1 + rng.below(4) {
                if !frame.is_empty() {
                    let at = rng.below(frame.len() as u64) as usize;
                    frame[at] = rng.next() as u8;
                }
            }
        }
        1 => frame.truncate(rng.below(frame.len() as u64 + 1) as usize),
        2 => frame.extend((0..rng.below(100)).map(|_| rng.next() as u8)),
        // Past the Ethernet header, so that it gets as far as the protocol's own checks.
        3 if frame.len() > ETHERNET_HEADER => {
            let at = ETHERNET_HEADER + rng.below((frame.len() - ETHERNET_HEADER) as u64) as usize;
            frame[at] ^= 1 << rng.below(8);
        }
        _ => {}
    }
}

/// With the IPv4 header's checksum made right again, so that what's in it gets looked at.
fn fix_ipv4(frame: &mut [u8]) {
    if frame.len() >= ETHERNET_HEADER + IPV4_HEADER && frame[12..14] == ETHERTYPE_IPV4.to_be_bytes() {
        let header = usize::from(frame[ETHERNET_HEADER] & 0xf) * 4;
        let end = ETHERNET_HEADER + header;
        if header >= IPV4_HEADER && end <= frame.len() {
            frame[ETHERNET_HEADER + 10..ETHERNET_HEADER + 12].fill(0);
            let sum = checksum::of(&frame[ETHERNET_HEADER..end]);
            frame[ETHERNET_HEADER + 10..ETHERNET_HEADER + 12].copy_from_slice(&sum.to_be_bytes());
        }
    }
}

fn fix_transport(frame: &mut [u8]) {
    let Some(ip) = Ipv4::parse(frame.get(ETHERNET_HEADER..).unwrap_or(&[])) else {
        return;
    };
    let (src, dst, protocol) = (IpAddr::V4(ip.src), IpAddr::V4(ip.dst), ip.protocol);
    let offset = ETHERNET_HEADER + ip.packet.len() - ip.payload.len();
    let end = ETHERNET_HEADER + ip.packet.len();
    let segment = &mut frame[offset..end];
    match protocol {
        PROTO_TCP if segment.len() >= TCP_HEADER => {
            segment[16..18].fill(0);
            let sum = checksum::transport(src, dst, PROTO_TCP, segment);
            segment[16..18].copy_from_slice(&sum.to_be_bytes());
        }
        PROTO_UDP if segment.len() >= UDP_HEADER => segment[6..8].fill(0),
        PROTO_ICMP if segment.len() >= ICMP_HEADER => {
            segment[2..4].fill(0);
            let sum = checksum::of(segment);
            segment[2..4].copy_from_slice(&sum.to_be_bytes());
        }
        _ => {}
    }
}

fn ndp_seeds(mine: [u8; 6]) -> Vec<Vec<u8>> {
    let them = ll(MAC_B);
    let me = ll(mine);
    let mut with_option = me.octets().to_vec();
    with_option.extend_from_slice(&[NDP_OPT_SOURCE_MAC, 1]);
    with_option.extend_from_slice(&MAC_B);
    let frag = {
        let mut out = vec![PROTO_UDP, 0, 0, 9, 0, 0, 0, 1];
        out.extend_from_slice(&[1; 16]);
        ipv6_packet(them, me, IPV6_FRAGMENT, 64, &out)
    };
    let advert = router_advert(them, MAC_B, [0xfe, 0xc0, 0, 0, 0, 0, 0, 0], 1800);
    vec![
        eth(mine, MAC_B, ETHERTYPE_IPV6, &advert),
        eth(
            mine,
            MAC_B,
            ETHERTYPE_IPV6,
            &icmp6(them, me, NDP_NS, [0; 4], &with_option),
        ),
        eth(
            mine,
            MAC_B,
            ETHERTYPE_IPV6,
            &icmp6(them, me, NDP_NA, [0x60, 0, 0, 0], &with_option),
        ),
        eth(
            mine,
            MAC_B,
            ETHERTYPE_IPV6,
            &icmp6(them, me, ICMPV6_ECHO_REQUEST, [1; 4], b"ping"),
        ),
        eth(mine, MAC_B, ETHERTYPE_IPV6, &frag),
    ]
}

fn v4_seeds() -> Vec<Vec<u8>> {
    let mut with_mss = seg(1000, 0, TCP_SYN);
    with_mss.mss = Some(1460);
    let mut icmp = vec![0; ICMP_HEADER + 8];
    write_icmp(&mut icmp, ICMP_ECHO_REQUEST, 0, [1; 4], None);
    let frame = |protocol, payload: &[u8]| eth(MAC_A, MAC_B, ETHERTYPE_IPV4, &ipv4(IP_B, IP_A, protocol, payload));
    vec![
        arp_request(MAC_B, IP_B, IP_A),
        arp_reply(MAC_B, IP_B, MAC_A, IP_A),
        frame(PROTO_UDP, &udp4(IP_B, IP_A, 1, 53, b"hello")),
        frame(PROTO_TCP, &tcp4(IP_B, IP_A, with_mss, &[])),
        frame(PROTO_TCP, &tcp4(IP_B, IP_A, seg(1001, 5, TCP_ACK), b"data")),
        frame(PROTO_ICMP, &icmp),
        frame(200, b"who"),
        eth(
            MAC_A,
            MAC_B,
            ETHERTYPE_IPV4,
            &ipv4_full(IP_B, IP_A, PROTO_UDP, 7, true, 0, &[1; 800]),
        ),
        eth(
            MAC_A,
            MAC_B,
            ETHERTYPE_IPV4,
            &ipv4_full(IP_B, IP_A, PROTO_UDP, 7, false, 800, &[2; 400]),
        ),
    ]
}

#[test]
fn no_frame_anyone_can_send_breaks_anything() {
    let mut rng = Rng::new(0xbad);
    for round in 0..40 {
        let mut host = if round % 2 == 0 {
            Host::v4(MAC_A, IP_A)
        } else {
            ready_v6(MAC_A)
        };
        // Everything it might be asked to be doing.
        let listener = listening_on_80(&mut host);
        let udp = host.net.udp_open().unwrap();
        host.net.udp_bind(udp, sa(Ipv4Addr::UNSPECIFIED, 53)).unwrap();
        host.net.start_dhcp(0, 1, 0).unwrap();
        if round % 2 == 0 {
            let config = Ipv4Config {
                address: IP_A,
                prefix: 24,
                gateway: Some(GATEWAY),
                dns: None,
            };
            host.net.set_ipv4(0, Some(config)).unwrap();
        }
        let client = host.net.tcp_open().unwrap();
        let _ = host.net.tcp_connect(client, sa(IP_B, 80));
        let mut seeds = v4_seeds();
        seeds.extend(ndp_seeds(MAC_A));
        for _ in 0..4000 {
            let mut frame = seeds[rng.below(seeds.len() as u64) as usize].clone();
            mutate(&mut frame, &mut rng);
            if rng.below(2) == 0 {
                fix_transport(&mut frame);
                fix_ipv4(&mut frame);
            }
            host.now += rng.below(50);
            host.give(frame);
            if rng.below(8) == 0 {
                let mut buffer = [0; 256];
                let _ = host.net.udp_recv(udp, &mut buffer);
                if let Ok(stream) = host.net.tcp_accept(listener) {
                    let _ = host.net.tcp_recv(stream, &mut buffer);
                    let _ = host.net.tcp_send(stream, b"reply");
                    if rng.below(2) == 0 {
                        let _ = host.net.tcp_close(stream, host.now);
                    }
                }
                let _ = host.net.tcp_recv(client, &mut buffer);
            }
            for frame in host.take_sent() {
                // Whatever comes out has to have been built properly, whatever went in.
                assert!(frame.len() <= MAX_FRAME);
                let ethernet = Ethernet::parse(&frame).expect("an Ethernet frame");
                match ethernet.ethertype {
                    ETHERTYPE_ARP => assert!(Arp::parse(ethernet.payload).is_some()),
                    ETHERTYPE_IPV4 => {
                        let ip = Ipv4::parse(ethernet.payload).expect("a good IPv4 header");
                        let (src, dst) = (IpAddr::V4(ip.src), IpAddr::V4(ip.dst));
                        match ip.protocol {
                            PROTO_TCP => assert!(Tcp::parse(ip.payload, src, dst).is_some()),
                            PROTO_ICMP => assert!(Icmp::parse_v4(ip.payload).is_some()),
                            _ => {}
                        }
                    }
                    ETHERTYPE_IPV6 => {
                        let ip = Ipv6::parse(ethernet.payload).expect("a good IPv6 header");
                        if ip.next_header == PROTO_ICMPV6 {
                            assert!(Icmp::parse_v6(ip.payload, ip.src, ip.dst).is_some());
                        }
                    }
                    other => panic!("sent an Ethertype of {other:#x}"),
                }
            }
        }
    }
}

#[test]
fn pure_noise_breaks_nothing_either() {
    let mut rng = Rng::new(0xfeed);
    let mut host = Host::v4(MAC_A, IP_A);
    host.net.start_dhcp(0, 1, 0).unwrap();
    for _ in 0..200_000 {
        let frame: Vec<u8> = (0..rng.below(200)).map(|_| rng.next() as u8).collect();
        host.give(frame);
        host.take_sent();
    }
}

/// A link that carries no IPv6 can be one that couldn't, whatever else is built in: PPP's far end may take 128 bytes at a
/// time, and no more than 40 of those are headers.
#[test]
fn a_link_for_ipv4_alone_can_take_less_than_ipv6_needs() {
    let mut net = Box::new(Net::new());
    net.set_secret([1, 2]);
    net.add_point_to_point().unwrap();
    let local = Ipv4Addr::new(10, 64, 0, 2);
    net.set_ipv4(
        0,
        Some(Ipv4Config {
            address: local,
            prefix: 32,
            gateway: Some(Ipv4Addr::new(10, 64, 0, 1)),
            dns: None,
        }),
    )
    .unwrap();
    assert_eq!(net.set_mtu(0, 67), Err(SocketError::Unsupported));
    assert_eq!(net.set_mtu(0, 68), Ok(()));
    assert_eq!(net.set_mtu(0, 128), Ok(()));
    // The other sort of point-to-point link is for IPv6.
    let lowpan = net.add_ip_interface("fe80::1".parse().unwrap()).unwrap();
    assert_eq!(net.set_mtu(lowpan, 1279), Err(SocketError::Unsupported));
    assert_eq!(net.set_mtu(lowpan, 1280), Ok(()));
    let mut host = Host {
        net,
        link: TestLink::default(),
        rx: vec![0; MAX_FRAME],
        tx: vec![0; Net::TX_BUFFER],
        reassembly: vec![0; 4096],
        now: 0,
    };
    host.poll();
    host.take_sent();
    let udp = host.net.udp_open().unwrap();
    host.net.udp_send(udp, Some(sa(FAR, 7)), &[7; 300]).unwrap();
    host.poll();
    let pieces: Vec<usize> = host.take_sent().iter().map(Vec::len).collect();
    // Twenty of each are its header, and what's in all but the last is a multiple of eight.
    assert_eq!(pieces, [124, 124, 120]);
    let tcp = host.net.tcp_open().unwrap();
    host.net.tcp_connect(tcp, sa(FAR, 80)).unwrap();
    host.poll();
    let sent = host.take_sent();
    let ip = Ipv4::parse(&sent[0]).unwrap();
    let syn = Tcp::parse(ip.payload, IpAddr::V4(local), IpAddr::V4(FAR)).unwrap();
    assert_eq!(syn.mss, Some(128 - 40));
}

/// A PPP link's interface: IP packets with nothing in front, no ARP, and everything to the far end.
#[test]
fn a_point_to_point_interface_sends_and_takes_bare_ip() {
    let mut net = Box::new(Net::new());
    net.set_secret([1, 2]);
    assert_eq!(net.add_point_to_point(), Some(0));
    let local = Ipv4Addr::new(10, 64, 0, 2);
    let peer = Ipv4Addr::new(10, 64, 0, 1);
    net.set_ipv4(
        0,
        Some(Ipv4Config {
            address: local,
            prefix: 32,
            gateway: Some(peer),
            dns: None,
        }),
    )
    .unwrap();
    let mut host = Host {
        net,
        link: TestLink::default(),
        rx: vec![0; MAX_FRAME],
        tx: vec![0; Net::TX_BUFFER],
        reassembly: vec![0; 4096],
        now: 0,
    };
    let udp = host.net.udp_open().unwrap();
    host.net.udp_bind(udp, sa(Ipv4Addr::UNSPECIFIED, 4000)).unwrap();
    // To the far end itself, and to somewhere beyond it, both straight out with no ARP.
    host.net.udp_send(udp, Some(sa(peer, 7)), b"near").unwrap();
    host.net.udp_send(udp, Some(sa(FAR, 7)), b"far").unwrap();
    host.poll();
    let sent = host.take_sent();
    assert_eq!(sent.len(), 2, "{sent:02x?}");
    for (packet, (dst, data)) in sent.iter().zip([(peer, &b"near"[..]), (FAR, &b"far"[..])]) {
        let ip = Ipv4::parse(packet).unwrap();
        assert_eq!((ip.src, ip.dst, ip.protocol), (local, dst, PROTO_UDP));
        assert_eq!(&ip.payload[UDP_HEADER..], data);
    }
    // And what comes back is IP too, with no Ethernet header to look for.
    host.give(ipv4(FAR, local, PROTO_UDP, &udp4(FAR, local, 7, 4000, b"back")));
    let mut out = [0; 16];
    assert_eq!(host.net.udp_recv(udp, &mut out), Ok((4, sa(FAR, 7))));
    // Nothing of IPv6 starts on it.
    host.now = 10_000;
    host.poll();
    assert!(host.take_sent().is_empty());
}

/// 6LoWPAN's interface: IPv6 packets with nothing in front, every address usable at once, and nothing
/// resolved, as the link works out where each goes from its interface identifier.
#[test]
fn an_ip_interface_sends_and_takes_bare_ipv6_with_nothing_resolved() {
    let mut net = Box::new(Net::new());
    net.set_secret([1, 2]);
    let mine: Ipv6Addr = "fe80::f6ce:3600:0:1".parse().unwrap();
    let theirs: Ipv6Addr = "fe80::f6ce:3600:0:2".parse().unwrap();
    let mesh: Ipv6Addr = "fdde:ad00:beef:0:0:ff:fe00:401".parse().unwrap();
    let far_mesh: Ipv6Addr = "fdde:ad00:beef:0:0:ff:fe00:400".parse().unwrap();
    assert_eq!(net.add_ip_interface(mine), Some(0));
    // No duplicate address detection, as there's no neighbour discovery to do it with.
    net.add_ipv6(0, mesh, 64, 0).unwrap();
    assert!(net.has_ipv6(0, mine));
    assert!(net.has_ipv6(0, mesh));
    let mut host = Host {
        net,
        link: TestLink::default(),
        rx: vec![0; MAX_FRAME],
        tx: vec![0; Net::TX_BUFFER],
        reassembly: vec![0; 4096],
        now: 0,
    };
    let udp = host.net.udp_open().unwrap();
    host.net.udp_bind(udp, sa6(Ipv6Addr::UNSPECIFIED, 4000)).unwrap();
    host.net.udp_send(udp, Some(sa6(theirs, 7)), b"near").unwrap();
    host.net.udp_send(udp, Some(sa6(far_mesh, 7)), b"mesh").unwrap();
    host.net
        .udp_send(udp, Some(sa6("ff02::1".parse().unwrap(), 7)), b"all")
        .unwrap();
    host.poll();
    let sent = host.take_sent();
    assert_eq!(sent.len(), 3, "{sent:02x?}");
    let expect = [
        (mine, theirs, &b"near"[..]),
        (mesh, far_mesh, &b"mesh"[..]),
        (mine, "ff02::1".parse().unwrap(), &b"all"[..]),
    ];
    for (packet, (src, dst, data)) in sent.iter().zip(expect) {
        let ip = Ipv6::parse(packet).unwrap();
        assert_eq!((ip.src, ip.dst, ip.next_header), (src, dst, PROTO_UDP));
        assert_eq!(&ip.payload[UDP_HEADER..], data);
    }
    let mut back = vec![0; UDP_HEADER];
    back.extend_from_slice(b"back");
    write_udp(&mut back, IpAddr::V6(far_mesh), IpAddr::V6(mesh), 7, 4000);
    host.give(ipv6_packet(far_mesh, mesh, PROTO_UDP, 64, &back));
    let mut out = [0; 16];
    assert_eq!(host.net.udp_recv(udp, &mut out), Ok((4, sa6(far_mesh, 7))));
    // And no neighbour discovery or router solicitation, ever.
    host.now = 20_000;
    host.poll();
    assert!(host.take_sent().is_empty());
}

// Multicast groups: IGMP, MLD and what's delivered.

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 1, 2, 3);
const GROUP6: Ipv6Addr = Ipv6Addr::new(0xff12, 0, 0, 0, 0, 0, 0, 0x4321);

/// The IGMP messages sent, each checked for its TTL, Router Alert option and checksums, with where it went.
fn sent_igmp(frames: &[Vec<u8>]) -> Vec<(Ipv4Addr, Vec<u8>)> {
    frames
        .iter()
        .filter_map(|frame| {
            let ethernet = Ethernet::parse(frame).unwrap();
            if ethernet.ethertype != ETHERTYPE_IPV4 {
                return None;
            }
            let ip = Ipv4::parse(ethernet.payload).filter(|ip| ip.protocol == mcast::PROTO_IGMP)?;
            assert_eq!(ip.ttl, 1, "IGMP stays on the link");
            assert_eq!(ip.packet[0], 0x46, "a 24-byte header");
            assert_eq!(&ip.packet[20..24], &mcast::IPV4_ROUTER_ALERT);
            assert_eq!(ethernet.dst, ipv4_multicast_mac(ip.dst));
            assert_eq!(checksum::of(ip.payload), 0);
            Some((ip.dst, ip.payload.to_vec()))
        })
        .collect()
}

fn sent_mld(frames: &[Vec<u8>]) -> Vec<(Ipv6Addr, Ipv6Addr, Vec<u8>)> {
    frames
        .iter()
        .filter_map(|frame| {
            let ethernet = Ethernet::parse(frame).unwrap();
            if ethernet.ethertype != ETHERTYPE_IPV6 {
                return None;
            }
            let ip = Ipv6::parse(ethernet.payload)?;
            if ip.next_header != IPV6_HOP_BY_HOP {
                return None;
            }
            assert_eq!(ip.hop_limit, 1);
            assert_eq!(&ip.payload[..8], &mcast::IPV6_ROUTER_ALERT);
            assert_eq!(ethernet.dst, ipv6_multicast_mac(ip.dst));
            let message = &ip.payload[8..];
            assert_eq!(
                checksum::transport(IpAddr::V6(ip.src), IpAddr::V6(ip.dst), PROTO_ICMPV6, message),
                0
            );
            Some((ip.src, ip.dst, message.to_vec()))
        })
        .collect()
}

#[test]
fn joining_a_group_is_reported_by_igmpv3_and_mldv2_and_leaving_too() {
    let mut host = ready_v6(MAC_A);
    host.net.set_ipv4(0, A_CONFIG).unwrap();
    host.net.join(0, IpAddr::V4(GROUP), host.now).unwrap();
    host.net.join(0, IpAddr::V6(GROUP6), host.now).unwrap();
    host.poll();
    let sent = host.take_sent();
    let igmp = sent_igmp(&sent);
    assert_eq!(igmp.len(), 1);
    assert_eq!(igmp[0].0, mcast::IGMPV3_ROUTERS);
    assert_eq!(igmp[0].1[0], mcast::IGMPV3_REPORT);
    assert_eq!(igmp[0].1[8], mcast::CHANGE_TO_EXCLUDE);
    assert_eq!(&igmp[0].1[12..16], &GROUP.octets());
    let mld = sent_mld(&sent);
    assert_eq!(mld.len(), 1);
    assert_eq!(mld[0].0, ll(MAC_A), "from its link-local address");
    assert_eq!(mld[0].1, mcast::MLDV2_ROUTERS);
    assert_eq!(mld[0].2[0], mcast::MLDV2_REPORT);
    assert_eq!(&mld[0].2[12..28], &GROUP6.octets());
    // Once more each within a second, then quiet.
    for _ in 0..2000 {
        host.now += 1;
        host.poll();
    }
    let sent = host.take_sent();
    assert_eq!((sent_igmp(&sent).len(), sent_mld(&sent).len()), (1, 1));

    host.net.leave(0, IpAddr::V4(GROUP), host.now).unwrap();
    host.poll();
    let igmp = sent_igmp(&host.take_sent());
    assert_eq!(igmp[0].1[8], mcast::CHANGE_TO_INCLUDE);
    assert_eq!(
        host.net.leave(0, IpAddr::V4(GROUP), host.now),
        Err(SocketError::InvalidState)
    );
}

#[test]
fn datagrams_to_a_group_come_in_only_while_its_joined() {
    let mut host = Host::v4(MAC_A, IP_A);
    let first = host.net.udp_open().unwrap();
    host.net.udp_bind(first, sa(Ipv4Addr::UNSPECIFIED, 5000)).unwrap();
    let datagram = || {
        eth(
            ipv4_multicast_mac(GROUP),
            MAC_B,
            ETHERTYPE_IPV4,
            &ipv4(IP_B, GROUP, PROTO_UDP, &udp4(IP_B, GROUP, 7, 5000, b"to all")),
        )
    };
    host.give(datagram());
    assert_eq!(host.net.stats().not_for_us, 1, "not joined, not heard");
    host.net.udp_join(first, 0, IpAddr::V4(GROUP), host.now).unwrap();
    assert_eq!(
        host.net.udp_join(first, 0, IpAddr::V4(GROUP), host.now),
        Err(SocketError::AddressInUse)
    );
    host.give(datagram());
    let mut out = [0; 16];
    assert_eq!(host.net.udp_recv(first, &mut out), Ok((6, sa(IP_B, 7))));
    assert_eq!(&out[..6], b"to all");
    assert_eq!(
        host.take_sent_v4().len(),
        1,
        "only the join's report: no ICMP error to a group"
    );
    // Closing it leaves the group, so the next isn't heard.
    host.net.udp_close(first, host.now).unwrap();
    assert!(!host.net.hears_group(0, IpAddr::V4(GROUP)));
    host.give(datagram());
    assert_eq!(host.net.stats().not_for_us, 2);
    // Everyone's group is always heard; with no socket it's no error either.
    host.give(eth(
        ipv4_multicast_mac(mcast::ALL_SYSTEMS),
        MAC_B,
        ETHERTYPE_IPV4,
        &ipv4(
            IP_B,
            mcast::ALL_SYSTEMS,
            PROTO_UDP,
            &udp4(IP_B, mcast::ALL_SYSTEMS, 7, 5000, b"x"),
        ),
    ));
    assert_eq!(host.net.stats().udp_no_socket, 1);
    assert!(
        sent_igmp(&host.take_sent())
            .iter()
            .all(|(_, m)| m[8] == mcast::CHANGE_TO_INCLUDE)
    );
}

#[test]
fn a_group_joined_twice_is_counted() {
    let mut host = Host::v4(MAC_A, IP_A);
    let socket = host.net.udp_open().unwrap();
    host.net.udp_bind(socket, sa(Ipv4Addr::UNSPECIFIED, 5000)).unwrap();
    host.net.join(0, IpAddr::V4(GROUP), 0).unwrap();
    host.net.udp_join(socket, 0, IpAddr::V4(GROUP), 0).unwrap();
    host.net.udp_close(socket, 0).unwrap();
    assert!(
        host.net.hears_group(0, IpAddr::V4(GROUP)),
        "the interface's own join holds it"
    );
    assert_eq!(host.net.join(1, IpAddr::V4(GROUP), 0), Err(SocketError::BadHandle));
    assert_eq!(
        host.net.join(0, IpAddr::V4(IP_B), 0),
        Err(SocketError::Unsupported),
        "not a group"
    );
}

#[test]
fn a_datagram_to_a_group_goes_with_a_ttl_of_one_unless_asked_and_with_no_arp() {
    let mut host = Host::v4(MAC_A, IP_A);
    let socket = host.net.udp_open().unwrap();
    host.net.udp_send(socket, Some(sa(GROUP, 5353)), b"hi").unwrap();
    host.poll();
    let sent = host.take_sent_v4();
    let (ethernet, ip) = parse_v4(&sent[0]);
    assert_eq!(ethernet.dst, ipv4_multicast_mac(GROUP));
    assert_eq!(ip.ttl, 1);
    teach_arp(&mut host, MAC_B, IP_B);
    host.net.udp_set_multicast_ttl(socket, 255).unwrap();
    host.net.udp_send(socket, Some(sa(GROUP, 5353)), b"hi").unwrap();
    host.net.udp_send(socket, Some(sa(IP_B, 5353)), b"hi").unwrap();
    host.poll();
    let sent = host.take_sent_v4();
    assert_eq!(sent.len(), 2);
    assert_eq!(parse_v4(&sent[0]).1.ttl, 255);
    assert_eq!(parse_v4(&sent[1]).1.ttl, TTL, "unicast keeps its own");
}

/// Gives a host an IGMP message from the gateway to `dst`, and says what IGMP it sends in the second after.
fn igmp_exchange(host: &mut Host, mut message: Vec<u8>, dst: Ipv4Addr) -> Vec<(Ipv4Addr, Vec<u8>)> {
    let sum = checksum::of(&message);
    message[2..4].copy_from_slice(&sum.to_be_bytes());
    let packet = ipv4(GATEWAY, dst, mcast::PROTO_IGMP, &message);
    host.give(eth(ipv4_multicast_mac(dst), MAC_B, ETHERTYPE_IPV4, &packet));
    let mut answers = Vec::new();
    for _ in 0..1000 {
        host.now += 1;
        host.poll();
        answers.extend(sent_igmp(&host.take_sent()));
    }
    answers
}

#[test]
fn a_general_query_gets_every_group_and_a_v2_querier_gets_version_2() {
    let mut host = Host::v4(MAC_A, IP_A);
    host.net.join(0, IpAddr::V4(GROUP), 0).unwrap();
    for _ in 0..2000 {
        host.now += 1;
        host.poll();
    }
    host.take_sent();
    // A version 3 general query, allowing 1 s.
    let query = vec![mcast::IGMP_QUERY, 10, 0, 0, 0, 0, 0, 0, 2, 125, 0, 0];
    let answers = igmp_exchange(&mut host, query, mcast::ALL_SYSTEMS);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0].1[8], mcast::MODE_IS_EXCLUDE);
    // A version 2 one, which is 8 bytes long.
    let query = vec![mcast::IGMP_QUERY, 10, 0, 0, 0, 0, 0, 0];
    let answers = igmp_exchange(&mut host, query, mcast::ALL_SYSTEMS);
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].0, GROUP);
    assert_eq!(answers[0].1[0], mcast::IGMPV2_REPORT);
}

#[test]
fn an_mld_query_is_answered_with_the_solicited_node_groups_too() {
    let mut host = ready_v6(MAC_A);
    host.net.join(0, IpAddr::V6(GROUP6), host.now).unwrap();
    for _ in 0..2000 {
        host.now += 1;
        host.poll();
    }
    host.take_sent();
    let router = ll(MAC_B);
    let mut message = vec![0; ICMP_HEADER];
    message.extend_from_slice(&Ipv6Addr::UNSPECIFIED.octets());
    message.extend_from_slice(&[2, 125, 0, 0]);
    write_icmp(
        &mut message,
        mcast::MLD_QUERY,
        0,
        [0x03, 0xe8, 0, 0],
        Some((router, ALL_NODES)),
    );
    let mut payload = mcast::IPV6_ROUTER_ALERT.to_vec();
    payload.extend_from_slice(&message);
    let packet = ipv6_packet(router, ALL_NODES, IPV6_HOP_BY_HOP, 1, &payload);
    host.give(eth(ipv6_multicast_mac(ALL_NODES), MAC_B, ETHERTYPE_IPV6, &packet));
    let mut answers = Vec::new();
    for _ in 0..1000 {
        host.now += 1;
        host.poll();
        answers.extend(sent_mld(&host.take_sent()));
    }
    assert_eq!(answers.len(), 1);
    let message = &answers[0].2;
    assert_eq!(u16::from_be_bytes([message[6], message[7]]), 2);
    assert_eq!(&message[12..28], &GROUP6.octets());
    assert_eq!(&message[32..48], &solicited_node(ll(MAC_A)).octets());
    // The same query with a hop limit that's been through a router is no query.
    let packet = ipv6_packet(router, ALL_NODES, IPV6_HOP_BY_HOP, 2, &payload);
    host.give(eth(ipv6_multicast_mac(ALL_NODES), MAC_B, ETHERTYPE_IPV6, &packet));
    for _ in 0..1000 {
        host.now += 1;
        host.poll();
    }
    assert!(sent_mld(&host.take_sent()).is_empty());
}

#[test]
fn the_filter_has_every_group_heard_and_nothing_else() {
    let mut host = ready_v6(MAC_A);
    host.net.set_ipv4(0, A_CONFIG).unwrap();
    let mut macs = [[0; 6]; Net::MULTICAST_MACS];
    let count = host.net.multicast_macs(0, &mut macs).unwrap();
    assert_eq!(
        &macs[..count],
        &[
            ipv4_multicast_mac(mcast::ALL_SYSTEMS),
            ipv6_multicast_mac(ALL_NODES),
            ipv6_multicast_mac(solicited_node(ll(MAC_A))),
        ]
    );
    host.net.join(0, IpAddr::V4(GROUP), 0).unwrap();
    host.net.join(0, IpAddr::V6(GROUP6), 0).unwrap();
    let count = host.net.multicast_macs(0, &mut macs).unwrap();
    assert_eq!(count, 5);
    assert!(macs[..count].contains(&ipv4_multicast_mac(GROUP)));
    assert!(macs[..count].contains(&ipv6_multicast_mac(GROUP6)));
    host.net.leave(0, IpAddr::V4(GROUP), 0).unwrap();
    assert_eq!(host.net.multicast_macs(0, &mut macs), Some(4));
    assert_eq!(host.net.multicast_macs(1, &mut macs), None);
}

features_without!(NoMembership, IGMP, MLD);

#[test]
fn without_igmp_or_mld_groups_are_heard_but_nothing_is_said() {
    let mut net = Box::new(WithFeatures::<NoMembership>::new());
    net.add_interface(MAC_A, 0).unwrap();
    net.set_ipv4(0, A_CONFIG).unwrap();
    let mut link = TestLink::default();
    drive(&mut *net, &mut link, 0);
    net.join(0, IpAddr::V4(GROUP), 0).unwrap();
    net.join(0, IpAddr::V6(GROUP6), 0).unwrap();
    for now in 0..3000 {
        drive(&mut *net, &mut link, now);
    }
    assert!(sent_igmp(&link.sent).is_empty());
    assert!(sent_mld(&link.sent).is_empty());
    assert!(net.hears_group(0, IpAddr::V4(GROUP)));
}
