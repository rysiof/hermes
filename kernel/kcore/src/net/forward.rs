//! What a router has that a host hasn't: a table of routes, and IPv4's network address translation, after
//! Zephyr's `net/ip/route.c` and `ipv4_nat.c`. The stack decides what's forwarded, and where; this is the
//! table it asks, and the rewriting of a packet's addresses and ports, with nothing in it that knows of a
//! device or a clock.
//!
//! **Routes** are a destination prefix, an interface, and a gateway or none (on that link). The longest
//! prefix wins, as everywhere, and an on-link network of an interface's own is longer than any route
//! that covers it, as the stack looks at those first.
//!
//! **NAT** is masquerading, as Linux's `MASQUERADE` and Zephyr's rules with an output interface do: what
//! goes out of an interface that has it on goes from that interface's address, with a port of its own,
//! and only answers to it come back in. Each flow is a connection tracked by protocol, the inside's
//! address and port, and the far end's, as RFC 4787 and RFC 5382 want: one inside address and port keeps
//! the same outside port to whoever it talks to (endpoint-independent mapping), the inside port is kept
//! when it's free (port preservation), else the next free one of the same range, and only the far end
//! it went to is let back in (address and port dependent filtering). ICMP echo goes by its identifier,
//! as RFC 5508 says. A flow nobody has answered lasts 5 s, and one that has been answered 60 s, idle,
//! which are Zephyr's defaults.

use super::checksum;
use super::wire::{IPV4_HEADER, PROTO_ICMP, PROTO_TCP, PROTO_UDP};
use core::net::{IpAddr, Ipv4Addr};

/// One route: where to, by which interface, and through what, if not straight there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Route {
    pub destination: IpAddr,
    pub prefix: u8,
    pub iface: u8,
    pub gateway: Option<IpAddr>,
}

/// Why a route can't be added.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RouteError {
    /// The table's full.
    Full,
    /// A prefix longer than the address, or a gateway of the other version.
    Invalid,
}

/// Whether two addresses are the same up to `prefix` bits. Addresses of different versions never are.
pub fn same_prefix(a: IpAddr, b: IpAddr, prefix: u8) -> bool {
    match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(prefix.min(32))).unwrap_or(0);
            u32::from(a) & mask == u32::from(b) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(prefix.min(128))).unwrap_or(0);
            u128::from(a) & mask == u128::from(b) & mask
        }
        _ => false,
    }
}

/// `N` routes, of both versions.
#[derive(Clone, Copy, Debug)]
pub struct Routes<const N: usize> {
    entries: [Option<Route>; N],
}

impl<const N: usize> Routes<N> {
    pub const fn new() -> Self {
        Self { entries: [None; N] }
    }

    /// Adds a route, or changes the one there is to the same prefix.
    pub fn add(&mut self, route: Route) -> Result<(), RouteError> {
        let bits = if route.destination.is_ipv4() { 32 } else { 128 };
        if route.prefix > bits
            || route
                .gateway
                .is_some_and(|gateway| gateway.is_ipv4() != route.destination.is_ipv4())
        {
            return Err(RouteError::Invalid);
        }
        let same = |entry: &Route| {
            entry.prefix == route.prefix && same_prefix(entry.destination, route.destination, route.prefix)
        };
        let slot = self
            .entries
            .iter()
            .position(|entry| entry.as_ref().is_some_and(same))
            .or_else(|| self.entries.iter().position(Option::is_none))
            .ok_or(RouteError::Full)?;
        self.entries[slot] = Some(route);
        Ok(())
    }

    /// Takes away the route to a prefix, and says whether there was one.
    pub fn remove(&mut self, destination: IpAddr, prefix: u8) -> bool {
        let mut found = false;
        for entry in &mut self.entries {
            if entry.is_some_and(|e| e.prefix == prefix && same_prefix(e.destination, destination, prefix)) {
                *entry = None;
                found = true;
            }
        }
        found
    }

    /// Every route by an interface goes, as the interface has.
    pub fn forget(&mut self, iface: u8) {
        for entry in &mut self.entries {
            if entry.is_some_and(|e| e.iface == iface) {
                *entry = None;
            }
        }
    }

    /// The route with the longest prefix that covers `destination`, of those whose interface is `usable`.
    pub fn lookup(&self, destination: IpAddr, usable: impl Fn(u8) -> bool) -> Option<Route> {
        self.entries
            .iter()
            .flatten()
            .filter(|e| same_prefix(e.destination, destination, e.prefix) && usable(e.iface))
            .max_by_key(|e| e.prefix)
            .copied()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Route> {
        self.entries.iter().flatten()
    }
}

impl<const N: usize> Default for Routes<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// An IPv4 header's length, from its first byte.
fn header_length(packet: &[u8]) -> usize {
    usize::from(packet[0] & 0xf) * 4
}

/// Writes an IPv4 header's checksum again, after a change.
pub fn reseal_ipv4(packet: &mut [u8]) {
    let length = header_length(packet);
    packet[10..12].fill(0);
    let sum = checksum::of(&packet[..length]);
    packet[10..12].copy_from_slice(&sum.to_be_bytes());
}

/// Takes one off a packet's TTL, which has to be more than 1, and mends its checksum.
pub fn decrement_ttl(packet: &mut [u8]) {
    packet[8] -= 1;
    reseal_ipv4(packet);
}

/// Changes a 16-bit one's complement checksum, at `at`, for 16-bit words having changed from `old` to `new`,
/// as RFC 1624 says, so that it's right without the rest of what it covers: as it has to be for a packet
/// in pieces. UDP's checksum of 0, for none, is left alone, and one that comes to 0 is written as all ones.
fn adjust(data: &mut [u8], at: usize, old: &[u8], new: &[u8], udp: bool) {
    let carried = u16::from_be_bytes([data[at], data[at + 1]]);
    if udp && carried == 0 {
        return;
    }
    let mut sum = u64::from(!carried);
    for word in old.chunks(2) {
        sum += u64::from(!u16::from_be_bytes([word[0], word[1]]));
    }
    sum = checksum::add(sum, new);
    let mut result = checksum::finish(sum);
    if udp && result == 0 {
        result = 0xffff;
    }
    data[at..at + 2].copy_from_slice(&result.to_be_bytes());
}

/// What's tracked of one flow through the NAT.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Flow {
    protocol: u8,
    inside: (Ipv4Addr, u16),
    remote: (Ipv4Addr, u16),
    iface: u8,
    outside: (Ipv4Addr, u16),
    replied: bool,
    until: u64,
}

/// How long a flow lasts idle before it's answered: Zephyr's `DEFAULT_UNREPLY_TIMEOUT_MS`.
pub const UNREPLIED_MS: u64 = 5_000;
/// And after: `DEFAULT_REPLY_TIMEOUT_MS`.
pub const REPLIED_MS: u64 = 60_000;

/// Why a packet can't go through the NAT.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NatError {
    /// Not TCP, UDP or an echo request, or a piece of a datagram after its first: there's no port to go by.
    Untranslatable,
    /// Every flow there's room for is in use, or there's no port left.
    Full,
}

/// A packet's protocol and ports as the NAT sees them: for an echo, its identifier as the source port and 0.
fn ports(packet: &[u8]) -> Option<(u8, usize, u16, u16)> {
    let header = header_length(packet);
    let protocol = packet[9];
    let flags = u16::from_be_bytes([packet[6], packet[7]]);
    if flags & 0x1fff != 0 {
        return None;
    }
    let l4 = packet.get(header..)?;
    match protocol {
        PROTO_TCP | PROTO_UDP => {
            let src = u16::from_be_bytes([*l4.first()?, *l4.get(1)?]);
            let dst = u16::from_be_bytes([*l4.get(2)?, *l4.get(3)?]);
            Some((protocol, header, src, dst))
        }
        // An echo's identifier is its source port, as it were, and it has no other.
        PROTO_ICMP => {
            let id = u16::from_be_bytes([*l4.get(4)?, *l4.get(5)?]);
            Some((protocol, header, id, 0))
        }
        _ => None,
    }
}

const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_ECHO_REPLY: u8 = 0;

/// Masquerading's connection tracking: `N` flows at once.
#[derive(Clone, Copy, Debug)]
pub struct Nat<const N: usize> {
    flows: [Option<Flow>; N],
}

impl<const N: usize> Nat<N> {
    pub const fn new() -> Self {
        Self { flows: [None; N] }
    }

    fn live(&self, now: u64) -> impl Iterator<Item = &Flow> {
        self.flows.iter().flatten().filter(move |flow| flow.until > now)
    }

    /// How many flows are being tracked.
    pub fn flows(&self, now: u64) -> usize {
        self.live(now).count()
    }

    /// The outside port for a new flow, as RFC 4787's REQ-1 to REQ-4 and RFC 5382's REQ-7 say: the same as
    /// another flow from the same place has, else the inside port if it's free, else the next free one in
    /// its range (below 1024 or not), or any for an echo. `taken` says which of the router's own sockets
    /// have a port, as nothing of theirs can be had.
    fn allocate(
        &self,
        protocol: u8,
        inside: (Ipv4Addr, u16),
        iface: u8,
        external: Ipv4Addr,
        now: u64,
        taken: &impl Fn(u8, u16) -> bool,
    ) -> Option<u16> {
        if let Some(flow) = self
            .live(now)
            .find(|f| f.protocol == protocol && f.inside == inside && f.iface == iface && f.outside.0 == external)
        {
            return Some(flow.outside.1);
        }
        let in_use = |port: u16| {
            taken(protocol, port)
                || self
                    .live(now)
                    .any(|f| f.protocol == protocol && f.outside == (external, port))
        };
        let icmp = protocol == PROTO_ICMP;
        let (first, span): (u32, u32) = if icmp {
            (0, 65536)
        } else if inside.1 < 1024 {
            (0, 1024)
        } else {
            (1024, 65536 - 1024)
        };
        let start = u32::from(inside.1).saturating_sub(first);
        (0..span)
            .map(|step| (first + (start + step) % span) as u16)
            .find(|&port| (icmp || port != 0) && !in_use(port))
    }

    /// For a packet about to go out of interface `iface`, whose address is `external`: finds its flow, or
    /// starts one, and rewrites its source address and port to the outside's, with every checksum mended.
    pub fn outbound(
        &mut self,
        packet: &mut [u8],
        iface: u8,
        external: Ipv4Addr,
        now: u64,
        taken: impl Fn(u8, u16) -> bool,
    ) -> Result<(), NatError> {
        let (protocol, header, sport, dport) = ports(packet).ok_or(NatError::Untranslatable)?;
        if protocol == PROTO_ICMP && packet[header] != ICMP_ECHO_REQUEST {
            return Err(NatError::Untranslatable);
        }
        let src = Ipv4Addr::from(<[u8; 4]>::try_from(&packet[12..16]).map_err(|_| NatError::Untranslatable)?);
        let dst = Ipv4Addr::from(<[u8; 4]>::try_from(&packet[16..20]).map_err(|_| NatError::Untranslatable)?);
        let inside = (src, sport);
        let remote = (dst, dport);
        let existing = self.flows.iter().position(|f| {
            f.is_some_and(|f| {
                f.until > now && f.protocol == protocol && f.inside == inside && f.remote == remote && f.iface == iface
            })
        });
        let index = match existing {
            Some(index) => index,
            None => {
                let port = self
                    .allocate(protocol, inside, iface, external, now, &taken)
                    .ok_or(NatError::Full)?;
                let index = self
                    .flows
                    .iter()
                    .position(|f| f.is_none_or(|f| f.until <= now))
                    .ok_or(NatError::Full)?;
                self.flows[index] = Some(Flow {
                    protocol,
                    inside,
                    remote,
                    iface,
                    outside: (external, port),
                    replied: false,
                    until: 0,
                });
                index
            }
        };
        let Some(flow) = &mut self.flows[index] else {
            return Err(NatError::Full);
        };
        flow.until = now + if flow.replied { REPLIED_MS } else { UNREPLIED_MS };
        let (address, port) = flow.outside;
        rewrite(packet, header, protocol, 12, address, port, true);
        Ok(())
    }

    /// For a packet that came in on interface `iface`: if it's an answer to a flow that went out of it, puts
    /// back the inside's address and port as its destination, mends its checksums, and says so.
    pub fn inbound(&mut self, packet: &mut [u8], iface: u8, now: u64) -> bool {
        let Some((protocol, header, sport, dport)) = ports(packet) else {
            return false;
        };
        if protocol == PROTO_ICMP && packet[header] != ICMP_ECHO_REPLY {
            return false;
        }
        // A reply's identifier is the one the request went out with: the outside's.
        let (sport, dport) = if protocol == PROTO_ICMP {
            (0, sport)
        } else {
            (sport, dport)
        };
        let (Ok(src), Ok(dst)) = (
            <[u8; 4]>::try_from(&packet[12..16]),
            <[u8; 4]>::try_from(&packet[16..20]),
        ) else {
            return false;
        };
        let (src, dst) = (Ipv4Addr::from(src), Ipv4Addr::from(dst));
        let Some(flow) = self.flows.iter_mut().flatten().find(|f| {
            f.until > now
                && f.protocol == protocol
                && f.iface == iface
                && f.outside == (dst, dport)
                && f.remote == (src, sport)
        }) else {
            return false;
        };
        flow.replied = true;
        flow.until = now + REPLIED_MS;
        let (address, port) = flow.inside;
        rewrite(packet, header, protocol, 16, address, port, false);
        true
    }
}

impl<const N: usize> Default for Nat<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Puts `address` in the IPv4 header at `at` (12 for the source, 16 for the destination), and `port` as
/// the source port (or the destination port if not `source`), or an echo's identifier, mending the header's
/// checksum and the transport's, whose pseudo-header has the address in it.
fn rewrite(packet: &mut [u8], header: usize, protocol: u8, at: usize, address: Ipv4Addr, port: u16, source: bool) {
    let old_address: [u8; 4] = [packet[at], packet[at + 1], packet[at + 2], packet[at + 3]];
    let new_address = address.octets();
    packet[at..at + 4].copy_from_slice(&new_address);
    reseal_ipv4(packet);
    let (port_at, checksum_at, pseudo) = match protocol {
        PROTO_TCP => (if source { 0 } else { 2 }, 16, true),
        PROTO_UDP => (if source { 0 } else { 2 }, 6, true),
        // ICMP's checksum has no pseudo-header.
        _ => (4, 2, false),
    };
    let l4 = &mut packet[header..];
    if l4.len() < checksum_at + 2 || l4.len() < port_at + 2 {
        return;
    }
    let old_port = [l4[port_at], l4[port_at + 1]];
    l4[port_at..port_at + 2].copy_from_slice(&port.to_be_bytes());
    let udp = protocol == PROTO_UDP;
    adjust(l4, checksum_at, &old_port, &port.to_be_bytes(), udp);
    if pseudo {
        adjust(l4, checksum_at, &old_address, &new_address, udp);
    }
}

/// Whether an IPv4 packet is one an ICMP error mustn't be sent about, as RFC 1812 §4.3.2.7 says: an ICMP
/// error itself, or a piece of a datagram after its first.
pub fn no_error_about(packet: &[u8]) -> bool {
    if packet.len() < IPV4_HEADER {
        return true;
    }
    let flags = u16::from_be_bytes([packet[6], packet[7]]);
    if flags & 0x1fff != 0 {
        return true;
    }
    let header = header_length(packet);
    packet[9] == PROTO_ICMP
        && packet
            .get(header)
            .is_none_or(|&kind| !matches!(kind, 0 | 8 | 13 | 14 | 15 | 16 | 17 | 18))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::wire::{Ipv4Write, write_ipv4, write_udp};
    use std::vec;
    use std::vec::Vec;

    const INSIDE: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
    const OTHER_INSIDE: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 7);
    const EXTERNAL: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 2);
    const REMOTE: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 1);

    fn udp(src: (Ipv4Addr, u16), dst: (Ipv4Addr, u16), data: &[u8]) -> Vec<u8> {
        let mut packet = vec![0; IPV4_HEADER + 8 + data.len()];
        packet[IPV4_HEADER + 8..].copy_from_slice(data);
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
                ttl: 64,
                id: 1,
                dont_fragment: false,
                more_fragments: false,
                fragment_offset: 0,
                payload_len: 8 + data.len(),
            },
        );
        packet
    }

    fn parse(packet: &[u8]) -> (Ipv4Addr, u16, Ipv4Addr, u16) {
        let ip = crate::net::wire::Ipv4::parse(packet).expect("a valid header");
        let udp = crate::net::wire::Udp::parse(ip.payload, IpAddr::V4(ip.src), IpAddr::V4(ip.dst))
            .expect("a valid UDP checksum");
        (ip.src, udp.src_port, ip.dst, udp.dst_port)
    }

    fn free(_: u8, _: u16) -> bool {
        false
    }

    #[test]
    fn longest_prefix_wins_and_unusable_interfaces_are_passed_over() {
        let mut routes = Routes::<4>::new();
        let net = |a, b, c, d| IpAddr::V4(Ipv4Addr::new(a, b, c, d));
        routes
            .add(Route {
                destination: net(10, 0, 0, 0),
                prefix: 8,
                iface: 0,
                gateway: Some(net(192, 0, 2, 9)),
            })
            .unwrap();
        routes
            .add(Route {
                destination: net(10, 1, 0, 0),
                prefix: 16,
                iface: 1,
                gateway: None,
            })
            .unwrap();
        assert_eq!(routes.lookup(net(10, 1, 2, 3), |_| true).unwrap().iface, 1);
        assert_eq!(routes.lookup(net(10, 2, 2, 3), |_| true).unwrap().iface, 0);
        assert_eq!(routes.lookup(net(10, 1, 2, 3), |i| i != 1).unwrap().iface, 0);
        assert_eq!(routes.lookup(net(11, 1, 2, 3), |_| true), None);
        // The same prefix again replaces it.
        routes
            .add(Route {
                destination: net(10, 1, 9, 9),
                prefix: 16,
                iface: 0,
                gateway: None,
            })
            .unwrap();
        assert_eq!(routes.iter().count(), 2);
        assert!(routes.remove(net(10, 1, 0, 0), 16));
        assert_eq!(routes.lookup(net(10, 1, 2, 3), |_| true).unwrap().prefix, 8);
        assert_eq!(
            routes.add(Route {
                destination: net(10, 0, 0, 0),
                prefix: 33,
                iface: 0,
                gateway: None
            }),
            Err(RouteError::Invalid)
        );
        let v6 = IpAddr::V6(core::net::Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 0));
        assert_eq!(
            routes.add(Route {
                destination: v6,
                prefix: 64,
                iface: 0,
                gateway: Some(net(1, 1, 1, 1))
            }),
            Err(RouteError::Invalid)
        );
        routes
            .add(Route {
                destination: v6,
                prefix: 48,
                iface: 1,
                gateway: None,
            })
            .unwrap();
        let inside = IpAddr::V6(core::net::Ipv6Addr::new(0x2001, 0xdb8, 2, 5, 0, 0, 0, 1));
        assert_eq!(routes.lookup(inside, |_| true).unwrap().iface, 1);
        routes.forget(1);
        assert_eq!(routes.lookup(inside, |_| true), None);
    }

    #[test]
    fn a_full_table_says_so() {
        let mut routes = Routes::<1>::new();
        let route = |third| Route {
            destination: IpAddr::V4(Ipv4Addr::new(10, 0, third, 0)),
            prefix: 24,
            iface: 0,
            gateway: None,
        };
        routes.add(route(1)).unwrap();
        assert_eq!(routes.add(route(2)), Err(RouteError::Full));
    }

    #[test]
    fn a_ttl_taken_down_leaves_a_header_that_checks() {
        let mut packet = udp((INSIDE, 1000), (REMOTE, 2000), b"x");
        decrement_ttl(&mut packet);
        let ip = crate::net::wire::Ipv4::parse(&packet).unwrap();
        assert_eq!(ip.ttl, 63);
    }

    #[test]
    fn masquerading_keeps_ports_and_lets_only_answers_back() {
        let mut nat = Nat::<4>::new();
        let mut out = udp((INSIDE, 40000), (REMOTE, 53), b"question");
        nat.outbound(&mut out, 1, EXTERNAL, 0, free).unwrap();
        assert_eq!(parse(&out), (EXTERNAL, 40000, REMOTE, 53));
        // The answer comes back to the inside.
        let mut back = udp((REMOTE, 53), (EXTERNAL, 40000), b"answer");
        assert!(nat.inbound(&mut back, 1, 10));
        assert_eq!(parse(&back), (REMOTE, 53, INSIDE, 40000));
        // From somewhere else, or another port, or on the other interface, it isn't an answer.
        for (from, iface) in [
            ((REMOTE, 54), 1),
            ((Ipv4Addr::new(203, 0, 113, 1), 53), 1),
            ((REMOTE, 53), 0),
        ] {
            let mut stranger = udp(from, (EXTERNAL, 40000), b"hello");
            assert!(!nat.inbound(&mut stranger, iface, 10));
            assert_eq!(parse(&stranger), (from.0, from.1, EXTERNAL, 40000));
        }
    }

    #[test]
    fn one_inside_port_keeps_its_outside_port_and_another_inside_host_gets_the_next() {
        let mut nat = Nat::<4>::new();
        let mut first = udp((INSIDE, 5000), (REMOTE, 53), b"a");
        nat.outbound(&mut first, 1, EXTERNAL, 0, free).unwrap();
        let mut other_remote = udp((INSIDE, 5000), (Ipv4Addr::new(203, 0, 113, 1), 99), b"a");
        nat.outbound(&mut other_remote, 1, EXTERNAL, 0, free).unwrap();
        assert_eq!(parse(&other_remote).1, 5000, "endpoint-independent mapping");
        let mut clash = udp((OTHER_INSIDE, 5000), (REMOTE, 53), b"b");
        nat.outbound(&mut clash, 1, EXTERNAL, 0, free).unwrap();
        assert_eq!(parse(&clash).1, 5001, "the next free port");
        // The router's own socket has 5002.
        let mut third = udp((Ipv4Addr::new(192, 0, 2, 8), 5000), (REMOTE, 53), b"c");
        nat.outbound(&mut third, 1, EXTERNAL, 0, |protocol, port| {
            protocol == PROTO_UDP && port == 5002
        })
        .unwrap();
        assert_eq!(parse(&third).1, 5003);
        // Both get their own answers.
        let mut back = udp((REMOTE, 53), (EXTERNAL, 5001), b"b");
        assert!(nat.inbound(&mut back, 1, 1));
        assert_eq!(parse(&back).2, OTHER_INSIDE);
        // A privileged port stays below 1024.
        let mut nat = Nat::<2>::new();
        let mut low = udp((INSIDE, 1023), (REMOTE, 53), b"a");
        nat.outbound(&mut low, 1, EXTERNAL, 0, free).unwrap();
        let mut low_clash = udp((OTHER_INSIDE, 1023), (REMOTE, 53), b"a");
        nat.outbound(&mut low_clash, 1, EXTERNAL, 0, free).unwrap();
        assert_eq!(parse(&low_clash).1, 1);
    }

    #[test]
    fn flows_end_unanswered_after_5_s_and_answered_after_60_idle() {
        let mut nat = Nat::<1>::new();
        let mut out = udp((INSIDE, 7000), (REMOTE, 53), b"a");
        nat.outbound(&mut out, 1, EXTERNAL, 0, free).unwrap();
        // Full: another flow has no room until this one's done.
        let mut other = udp((INSIDE, 7001), (REMOTE, 53), b"a");
        assert_eq!(
            nat.outbound(&mut other.clone(), 1, EXTERNAL, 4_999, free),
            Err(NatError::Full)
        );
        nat.outbound(&mut other, 1, EXTERNAL, UNREPLIED_MS, free).unwrap();
        let mut back = udp((REMOTE, 53), (EXTERNAL, 7001), b"b");
        assert!(nat.inbound(&mut back, 1, UNREPLIED_MS + 1));
        let mut later = udp((REMOTE, 53), (EXTERNAL, 7001), b"b");
        assert!(nat.inbound(&mut later, 1, UNREPLIED_MS + REPLIED_MS));
        let mut too_late = udp((REMOTE, 53), (EXTERNAL, 7001), b"b");
        assert!(!nat.inbound(&mut too_late, 1, UNREPLIED_MS + 2 * REPLIED_MS + 1));
        assert_eq!(nat.flows(UNREPLIED_MS + 2 * REPLIED_MS + 1), 0);
    }

    #[test]
    fn tcp_and_echo_are_rewritten_with_checksums_that_check() {
        use crate::net::wire::{Icmp, Tcp, TcpWrite, write_icmp, write_tcp};
        let mut nat = Nat::<4>::new();
        let header = TcpWrite {
            src_port: 33000,
            dst_port: 80,
            seq: 1,
            ack: 0,
            flags: 2,
            window: 100,
            mss: Some(1460),
        };
        let mut packet = vec![0; IPV4_HEADER + header.header_len() + 3];
        packet[IPV4_HEADER + header.header_len()..].copy_from_slice(b"abc");
        write_tcp(
            &mut packet[IPV4_HEADER..],
            &header,
            IpAddr::V4(INSIDE),
            IpAddr::V4(REMOTE),
        );
        let length = packet.len() - IPV4_HEADER;
        let ipw = |protocol, src, dst, length| Ipv4Write {
            src,
            dst,
            protocol,
            ttl: 64,
            id: 1,
            dont_fragment: true,
            more_fragments: false,
            fragment_offset: 0,
            payload_len: length,
        };
        write_ipv4(&mut packet, &ipw(PROTO_TCP, INSIDE, REMOTE, length));
        nat.outbound(&mut packet, 1, EXTERNAL, 0, free).unwrap();
        let ip = crate::net::wire::Ipv4::parse(&packet).unwrap();
        let tcp = Tcp::parse(ip.payload, IpAddr::V4(ip.src), IpAddr::V4(ip.dst)).expect("TCP's checksum");
        assert_eq!((ip.src, tcp.src_port), (EXTERNAL, 33000));

        let mut echo = vec![0; IPV4_HEADER + 8 + 4];
        echo[IPV4_HEADER + 8..].copy_from_slice(b"ping");
        write_icmp(&mut echo[IPV4_HEADER..], 8, 0, [0x12, 0x34, 0, 1], None);
        write_ipv4(&mut echo, &ipw(PROTO_ICMP, INSIDE, REMOTE, 12));
        nat.outbound(&mut echo, 1, EXTERNAL, 0, free).unwrap();
        let ip = crate::net::wire::Ipv4::parse(&echo).unwrap();
        assert_eq!(ip.src, EXTERNAL);
        Icmp::parse_v4(ip.payload).expect("ICMP's checksum");
        let mut reply = vec![0; IPV4_HEADER + 8 + 4];
        reply[IPV4_HEADER + 8..].copy_from_slice(b"ping");
        write_icmp(&mut reply[IPV4_HEADER..], 0, 0, [0x12, 0x34, 0, 1], None);
        write_ipv4(&mut reply, &ipw(PROTO_ICMP, REMOTE, EXTERNAL, 12));
        assert!(nat.inbound(&mut reply, 1, 1));
        let ip = crate::net::wire::Ipv4::parse(&reply).unwrap();
        assert_eq!(ip.dst, INSIDE);
        Icmp::parse_v4(ip.payload).expect("ICMP's checksum");
        // Not an echo request: nothing to go by.
        let mut other = reply.clone();
        other[12..16].copy_from_slice(&INSIDE.octets());
        assert_eq!(
            nat.outbound(&mut other, 1, EXTERNAL, 0, free),
            Err(NatError::Untranslatable)
        );
    }

    #[test]
    fn a_udp_checksum_of_none_stays_none_and_later_pieces_are_refused() {
        let mut nat = Nat::<2>::new();
        let mut packet = udp((INSIDE, 1500), (REMOTE, 53), b"x");
        packet[IPV4_HEADER + 6..IPV4_HEADER + 8].fill(0);
        nat.outbound(&mut packet, 1, EXTERNAL, 0, free).unwrap();
        assert_eq!(&packet[IPV4_HEADER + 6..IPV4_HEADER + 8], &[0, 0]);
        let mut piece = udp((INSIDE, 1500), (REMOTE, 53), b"x");
        piece[6..8].copy_from_slice(&0x0010u16.to_be_bytes());
        reseal_ipv4(&mut piece);
        assert_eq!(
            nat.outbound(&mut piece, 1, EXTERNAL, 0, free),
            Err(NatError::Untranslatable)
        );
    }

    #[test]
    fn incremental_checksums_agree_with_whole_ones_for_any_change() {
        let mut rng = crate::testutil::Rng::new(7);
        for _ in 0..2000 {
            let length = 8 + (rng.next() % 40) as usize * 2;
            let mut data: Vec<u8> = (0..length).map(|_| rng.next() as u8).collect();
            data[0..2].fill(0);
            let sum = checksum::of(&data);
            data[0..2].copy_from_slice(&sum.to_be_bytes());
            let at = 2 + (rng.next() as usize % (length / 2 - 2)) * 2;
            let old = [data[at], data[at + 1]];
            let new = [rng.next() as u8, rng.next() as u8];
            data[at..at + 2].copy_from_slice(&new);
            adjust(&mut data, 0, &old, &new, false);
            assert_eq!(checksum::of(&data), 0);
        }
    }

    #[test]
    fn no_errors_about_errors_or_later_pieces() {
        let packet = udp((INSIDE, 1), (REMOTE, 2), b"x");
        assert!(!no_error_about(&packet));
        let mut error = packet.clone();
        error[9] = PROTO_ICMP;
        error[IPV4_HEADER] = 3;
        assert!(no_error_about(&error));
        error[IPV4_HEADER] = 8;
        assert!(!no_error_about(&error));
        let mut piece = packet;
        piece[6..8].copy_from_slice(&0x0001u16.to_be_bytes());
        assert!(no_error_about(&piece));
    }
}
